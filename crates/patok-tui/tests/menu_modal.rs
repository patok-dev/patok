//! The m menu modal (T128.1): the status bar's secondary key hints moved
//! behind one `m` chip, so this covers the modal's rendered rows (and the
//! stop row that joins only while a build runs), its key handling per
//! entry -- each entry runs exactly the action its direct key binding
//! triggers -- the rows' mouse handling -- a left click on a rendered row
//! moves the highlight there and runs that row exactly like `m` plus
//! Enter (T137.1), and a pointer move onto a rendered row moves only the
//! highlight, never the dispatch (T140.1) -- and the status bar's
//! slimmed-down hint strip. T2.1 adds the Interactive entry and the
//! `I` (Shift+i) direct key with its status-bar hint. T6.1 moves the
//! Interactive entry to the top, so the default selection opens the picker.

mod support;

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use patok_core::event::{EngineEvent, Phase};
use patok_tui::{Action, App, Modal};

use support::{draw, mouse, press};

const TASKS: &str = "## Group 1\n- [ ] T1.1: scaffold the workspace\n";

fn app() -> App {
    support::app(TASKS, "claude", BTreeMap::new(), Some(true))
}

/// A running engine, so the menu's stop entry joins the list.
fn running_app() -> App {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app
}

fn open() -> App {
    let mut app = app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    assert!(app.menu_open());
    app
}

/// Runs the menu's selected entry: `index` Down presses then Enter.
fn confirm_entry(app: &mut App, index: usize) -> Action {
    assert!(app.menu_open());
    for _ in 0..index {
        assert_eq!(press(app, KeyCode::Down), Action::None);
    }
    press(app, KeyCode::Enter)
}

/// The menu's rendered rows while the engine is idle: the five
/// entries in order, no stop row, the focus marker on the first row and
/// the Confirm/Close footer buttons.
#[test]
fn the_idle_menu_renders_its_five_entries() {
    let app = open();
    let screen = draw(&app, 80, 14);
    assert!(screen.contains(" Menu "), "{screen}");
    assert!(
        screen.contains("▶ Interactive -- open a provider CLI session"),
        "{screen}"
    );
    assert!(
        screen.contains("  Theme -- pick the colour theme"),
        "{screen}"
    );
    assert!(
        screen.contains("  Detach -- leave the engine running"),
        "{screen}"
    );
    assert!(screen.contains("  Quit -- stop the app"), "{screen}");
    assert!(
        screen.contains("  Settings -- open the settings overlay"),
        "{screen}"
    );
    assert!(!screen.contains("Stop --"), "{screen}");
    assert!(screen.contains("Enter"), "{screen}");
    assert!(screen.contains("Confirm"), "{screen}");
    assert!(screen.contains("Esc"), "{screen}");
    assert!(screen.contains("Close"), "{screen}");
    insta::assert_snapshot!(screen);
}

/// While a build runs the menu gains a sixth row: the stop entry that opens
/// the stop dialog joins directly above Quit -- the Esc binding's scope is
/// Running-only, so the menu mirrors it.
#[test]
fn the_running_menu_renders_the_stop_build_entry() {
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains("  Stop -- open the stop dialog"),
        "{screen}"
    );
    insta::assert_snapshot!(screen);
}

/// Esc closes the menu with no effect, Up/Down move the selection and Enter
/// runs the selected entry -- exactly the action its direct key binding
/// triggers, with the same side effects.
#[test]
fn the_menu_keys_run_the_entries_actions() {
    // Esc closes without acting.
    let mut app = open();
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(!app.menu_open());
    assert!(!app.settings_open());
    assert!(!app.theme_open());

    // Up clamps at the first row, Down walks the list and clamps at the last
    // (the settings overlay and the theme picker both stay closed).
    let mut app = open();
    assert_eq!(press(&mut app, KeyCode::Up), Action::None);
    assert_eq!(app.menu.selected, 0);
    for expected in 1..=4 {
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(app.menu.selected, expected);
    }
    assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    assert_eq!(app.menu.selected, 4);
    assert!(!app.settings_open());
    assert!(!app.theme_open());

    // Settings runs the `?` binding's action: the overlay opens, the menu
    // closes.
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 1), Action::None);
    assert!(!app.menu_open());
    assert!(app.settings_open());

    // Theme runs the `t` binding's action: the theme picker opens on the
    // active theme, the menu closes.
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 2), Action::None);
    assert!(!app.menu_open());
    assert!(app.theme_open());

    // Detach runs the `d` binding's action.
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 3), Action::Detach);
    assert!(!app.menu_open());

    // Quit while idle runs the `q` binding's idle action: the engine stops
    // now and the app exits.
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 4), Action::Interrupt);
    assert!(!app.menu_open());
    assert!(app.run.stopping);
    assert_eq!(app.status.as_deref(), Some("Stopping the engine..."));

    // Quit while a build runs runs the `q` binding's soft stop.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut app, 5), Action::Quit);
    assert!(!app.menu_open());
    assert!(app.run.stopping);
    assert_eq!(app.status.as_deref(), Some(patok_tui::SOFT_STOP_PENDING));

    // Quit while a soft stop is already pending runs the second-`q` action:
    // the current task is cancelled and the loop stops.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Quit);
    assert!(app.run.stopping);
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut app, 5), Action::Interrupt);

    // Stop (running only) runs the Esc binding's action: the stop
    // dialog opens on its first choice, the menu closes.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut app, 4), Action::None);
    assert!(!app.menu_open());
    assert!(app.stop_open());
    assert_eq!(app.stop.selected, 0);

    // Every other key is swallowed while the menu is open: nothing underneath
    // reacts, so the scroll and the focus stay put.
    let mut app = open();
    for code in [
        KeyCode::Char('a'),
        KeyCode::Char('i'),
        KeyCode::Char('I'),
        KeyCode::Char('d'),
        KeyCode::Char('t'),
        KeyCode::Char('q'),
        KeyCode::Char('?'),
        KeyCode::Tab,
    ] {
        assert_eq!(press(&mut app, code), Action::None, "{code:?}");
    }
    assert!(app.menu_open());
    assert!(!app.settings_open());
    assert!(!app.theme_open());
    assert!(!app.stop_open());
    assert!(!app.run.stopping);
}

/// The menu's Enter entries are replacements, not stacks (finding 20): the
/// menu closes first and the target opens on the emptied stack, so exactly
/// the one target modal is on the stack afterwards.
#[test]
fn the_menu_entries_replace_the_menu_on_the_stack() {
    // Settings replaces the menu.
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 1), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    // Theme replaces the menu.
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 2), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Theme]);
    // Stop (running only) replaces the menu.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut app, 4), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Stop]);
}

/// j and k alias Up and Down while the menu is open -- the theme picker's
/// convention -- so the highlight moves with them, clamps at both ends
/// exactly like the arrows, Enter still runs the highlighted entry and Esc
/// still closes without acting.
#[test]
fn the_menu_moves_with_j_and_k() {
    // k clamps at the first row, the menu staying open.
    let mut app = open();
    assert_eq!(press(&mut app, KeyCode::Char('k')), Action::None);
    assert_eq!(app.menu.selected, 0);
    assert!(app.menu_open());

    // j walks the idle list and clamps at the last row: five entries, so
    // the fifth press stays on Quit.
    let mut app = open();
    for expected in [1, 2, 3, 4, 4] {
        assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
        assert_eq!(app.menu.selected, expected);
    }
    assert!(!app.settings_open());
    assert!(!app.theme_open());
    assert!(!app.stop_open());

    // k moves back up one row.
    assert_eq!(press(&mut app, KeyCode::Char('k')), Action::None);
    assert_eq!(app.menu.selected, 3);

    // Enter runs the j-moved entry: three j presses land on Detach.
    let mut app = open();
    for _ in 0..3 {
        assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
    }
    assert_eq!(press(&mut app, KeyCode::Enter), Action::Detach);
    assert!(!app.menu_open());

    // Esc still closes without acting after a j press.
    let mut app = open();
    assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(!app.menu_open());
    assert!(!app.settings_open());
    assert!(!app.theme_open());
    assert!(!app.stop_open());

    // Running: six entries, so the j clamp reaches the quit row and k
    // walks back up.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    for _ in 0..6 {
        assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
    }
    assert_eq!(app.menu.selected, 5);
    assert_eq!(press(&mut app, KeyCode::Char('k')), Action::None);
    assert_eq!(app.menu.selected, 4);
    assert_eq!(press(&mut app, KeyCode::Char('k')), Action::None);
    assert_eq!(app.menu.selected, 3);

    // One j from row 3 lands on the stop row; Enter opens the stop dialog.
    assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
    assert_eq!(app.menu.selected, 4);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(!app.menu_open());
    assert!(app.stop_open());
    assert_eq!(app.stop.selected, 0);
}

/// The stop entry joins only while a build runs, so the Down clamp
/// stops one row earlier while idle: no stop row hides below the fold.
#[test]
fn the_stop_build_entry_is_running_only() {
    // Idle: five entries, so six Down presses stay on the last row.
    let mut idle = open();
    for _ in 0..6 {
        assert_eq!(press(&mut idle, KeyCode::Down), Action::None);
    }
    assert_eq!(idle.menu.selected, 4);
    let screen = draw(&idle, 80, 14);
    assert!(!screen.contains("Stop --"), "{screen}");

    // Running: six entries, so the clamp reaches the quit row, with the
    // stop row directly above it.
    let mut running = running_app();
    assert_eq!(press(&mut running, KeyCode::Char('m')), Action::None);
    for _ in 0..6 {
        assert_eq!(press(&mut running, KeyCode::Down), Action::None);
    }
    assert_eq!(running.menu.selected, 5);
    let screen = draw(&running, 80, 14);
    assert!(screen.contains("Stop -- open the stop dialog"), "{screen}");
    // The planning and discovery runs get no stop row either: the stop
    // entry keeps its build-only scope even though the Esc binding covers
    // these runs too (T142.1).
    let mut app = app();
    app.apply(EngineEvent::PlanningChanged { planning: true });
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    for _ in 0..6 {
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    }
    assert_eq!(app.menu.selected, 4);
}

/// The status bar's slimmed-down strip: the Enter hint leads while the engine
/// is idle, the Esc stop hint (T134.1) and the m menu chip follow while a
/// build runs, and none of the secondary chips the menu replaced survive --
/// while the direct `?`, `t`, `d`, `q` and Esc bindings keep working
/// unchanged.
#[test]
fn the_status_bar_keeps_the_enter_and_menu_hints() {
    // Idle: the Enter button and the menu button, none of the chips the menu
    // replaced.
    let idle = app();
    let screen = draw(&idle, 80, 14);
    let strip = screen.lines().last().unwrap();
    assert!(strip.contains(" [ Enter ] start "), "{strip}");
    assert!(strip.contains(" [ m ] menu"), "{strip}");
    assert!(!strip.contains("interactive"), "{strip}");
    assert!(strip.trim_end().ends_with(" [ m ] menu"), "{strip}");
    for gone in [
        " settings ",
        " theme ",
        " detach ",
        " quit ",
        " Esc ",
        " stop build ",
    ] {
        assert!(!strip.contains(gone), "{strip}");
    }

    // Running: the Enter button leaves, the Esc stop button (T134.1) joins
    // and the menu button stays.
    let running = running_app();
    let screen = draw(&running, 80, 14);
    let strip = screen.lines().last().unwrap();
    assert!(!strip.contains("Enter"), "{strip}");
    assert!(!strip.contains(" stop build "), "{strip}");
    assert!(strip.contains(" [ Esc ] stop "), "{strip}");
    assert!(strip.contains(" [ m ] menu"), "{strip}");
    assert!(!strip.contains("interactive"), "{strip}");
    assert!(strip.trim_end().ends_with(" [ m ] menu"), "{strip}");

    // The direct bindings still work: `?` opens the overlay, `t` the theme
    // picker, `d` detaches and `q` soft-stops a running build.
    let mut app = app();
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    assert!(app.settings_open());
    // A clean overlay's Esc closes it and reports the close to the driver.
    assert_eq!(press(&mut app, KeyCode::Esc), Action::CloseSettings);
    assert!(!app.settings_open());
    assert_eq!(press(&mut app, KeyCode::Char('t')), Action::None);
    assert!(app.theme_open());
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(!app.theme_open());
    // With the Tasks frame focused `d` deletes the selected task (T4.2), so
    // Tab moves the focus to the output frame, where `d` still detaches.
    assert_eq!(press(&mut app, KeyCode::Tab), Action::None);
    assert_eq!(press(&mut app, KeyCode::Char('d')), Action::Detach);

    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Quit);
    assert!(app.run.stopping);
    // Esc cancels the pending soft stop, the second `q` interrupts.
    assert_eq!(press(&mut app, KeyCode::Esc), Action::CancelSoftStop);
    assert!(!app.run.stopping);
    assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Quit);
    assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Interrupt);

    // Esc while a build runs still opens the stop dialog directly.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(app.stop_open());
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(!app.stop_open());
}

/// The menu swallows every mouse event while it is open: a click on the title
/// row's close button runs the menu's Esc key, a click on the footer's
/// Confirm button runs Enter, and everything else changes nothing.
#[test]
fn the_menu_handles_its_own_mouse_events() {
    let mut app = open();
    draw(&app, 80, 14);
    // A click on the shell behind the modal changes nothing.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 2)),
        Action::None
    );
    assert!(app.menu_open());
    // The close button runs the menu's Esc key.
    let close = app.menu.close.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            close.x + 1,
            close.y
        )),
        Action::None
    );
    assert!(!app.menu_open());

    // The footer's Confirm button runs Enter, so the selected entry acts: the
    // interactive entry (row 0) opens the picker.
    let mut app = open();
    draw(&app, 80, 14);
    let rects = patok_tui::footer_button_rects(
        app.menu.footer.get(),
        &[("Enter", "Confirm"), ("Esc", "Close")],
    );
    let confirm = rects[0];
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            confirm.x + 2,
            confirm.y
        )),
        Action::None
    );
    assert!(!app.menu_open());
    assert_eq!(app.open_modals(), vec![Modal::InteractivePicker]);
}

/// The status bar's m menu chip is a real button (T133.1, T141.1): a left
/// click anywhere inside its rect -- which covers the full ` [ m ] menu `
/// button text -- opens the menu with the m key's open path, the same click
/// while the menu is open closes it, Esc still closes it, and clicks outside
/// the rect -- the status row left of the strip and the column past the
/// strip's right edge -- leave the menu closed.
#[test]
fn the_menu_chip_click_opens_the_menu_and_the_second_click_closes_it() {
    // Idle with one pending task, so the strip is
    // " STOPPED  sprint  [ Enter ] start  [ m ] menu" on the 80-column row:
    // the m button is the twelve columns at x = 68.
    let mut app = app();
    draw(&app, 80, 14);
    let chip = app.layout.menu_chip.get();
    assert_eq!(chip, ratatui::layout::Rect::new(68, 13, 12, 1));

    // A click inside the chip opens the menu, the m key's action verbatim.
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            chip.x + 1,
            chip.y
        )),
        Action::None
    );
    assert!(app.menu_open());
    assert_eq!(app.menu.selected, 0);

    // The status bar renders behind the modal and re-records the chip, so
    // the same click closes it: the toggle.
    draw(&app, 80, 14);
    assert_eq!(app.layout.menu_chip.get(), chip);
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            chip.x + 1,
            chip.y
        )),
        Action::None
    );
    assert!(!app.menu_open());

    // Reopened by a click, the menu still closes with Esc.
    draw(&app, 80, 14);
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            chip.x + 1,
            chip.y
        )),
        Action::None
    );
    assert!(app.menu_open());
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(!app.menu_open());

    // Clicks outside the chip rect do not open the menu: the status row left
    // of the strip, and the column past the rect's right edge -- the strip's
    // last column, so the exact chip width is pinned.
    draw(&app, 80, 14);
    for (column, row) in [(0, 13), (chip.x + chip.width, chip.y)] {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row)),
            Action::None
        );
        assert!(
            !app.menu_open(),
            "a click at ({column}, {row}) must not open the menu"
        );
    }
}

/// The chip keeps its rect and its click while a status message shows
/// (T20.1): the message moved into its own frame above the button bar, so
/// the bar keeps its buttons -- but a narrow terminal still drops the hint
/// pairs, and the dropped chip leaves the zero rect, so clicks at the
/// chip's usual place leave the menu closed there.
#[test]
fn the_menu_chip_stays_live_while_a_status_message_shows() {
    let mut messaged = app();
    messaged.status = Some("The planner is already running.".into());
    draw(&messaged, 80, 14);
    assert_eq!(
        messaged.layout.menu_chip.get(),
        ratatui::layout::Rect::new(68, 13, 12, 1)
    );
    // A click inside the chip opens the menu, the m key's action verbatim.
    assert_eq!(
        messaged.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 72, 13)),
        Action::None
    );
    assert!(messaged.menu_open());

    // A narrow terminal fits no hint pair, so the dropped chip leaves the
    // zero rect too.
    let mut narrow = app();
    draw(&narrow, 10, 10);
    assert_eq!(
        narrow.layout.menu_chip.get(),
        ratatui::layout::Rect::default()
    );
    assert_eq!(
        narrow.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 9, 9)),
        Action::None
    );
    assert!(!narrow.menu_open());
}

/// Each rendered row is a real button (T137.1): a left click inside a
/// row's rect moves the selection highlight to that row and immediately
/// runs it -- exactly the `m` plus Enter path, with the same action and
/// side effects per entry.
#[test]
fn a_menu_row_click_runs_that_entry() {
    // The body rect the render records, pinned: the modal's inner area
    // below the title border, one row per idle entry.
    let probe = open();
    draw(&probe, 80, 14);
    assert_eq!(
        probe.menu.body.get(),
        ratatui::layout::Rect::new(14, 4, 52, 5)
    );

    // Row 0 (Interactive) runs the `I` binding's action: the picker opens,
    // the menu closes.
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y
        )),
        Action::None
    );
    assert_eq!(app.menu.selected, 0);
    assert!(!app.menu_open());
    assert_eq!(app.open_modals(), vec![Modal::InteractivePicker]);

    // Row 1 (Settings) runs the `?` binding's action: the overlay opens,
    // the menu closes.
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 1
        )),
        Action::None
    );
    assert_eq!(app.menu.selected, 1);
    assert!(!app.menu_open());
    assert!(app.settings_open());

    // Row 2 (Theme) runs the `t` binding's action: the theme picker opens,
    // the menu closes.
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 2
        )),
        Action::None
    );
    assert_eq!(app.menu.selected, 2);
    assert!(!app.menu_open());
    assert!(app.theme_open());

    // Row 3 (Detach) runs the `d` binding's action.
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 3
        )),
        Action::Detach
    );
    assert_eq!(app.menu.selected, 3);
    assert!(!app.menu_open());

    // Row 4 (Quit, idle) runs the `q` binding's idle action: the engine
    // stops now and the app exits.
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 4
        )),
        Action::Interrupt
    );
    assert_eq!(app.menu.selected, 4);
    assert!(!app.menu_open());
    assert!(app.run.stopping);
    assert_eq!(app.status.as_deref(), Some("Stopping the engine..."));
}

/// The shutdown rows' clicks match their keys in every engine state
/// (T143.1): the Detach and Quit rows' clicks return the same action,
/// stopping flag, status and selection the `m` plus Enter key path
/// returns, in the idle and the running state alike -- the driver's mouse
/// arm routes those actions through the same dispatch the key arm takes.
#[test]
fn a_menu_shutdown_row_click_matches_its_key_in_every_state() {
    // Detach while idle: the click runs the `d` binding's action and leaves
    // the same state the key path leaves.
    let mut clicked = open();
    draw(&clicked, 80, 14);
    let body = clicked.menu.body.get();
    assert_eq!(
        clicked.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 3
        )),
        Action::Detach
    );
    let mut keyed = open();
    assert_eq!(confirm_entry(&mut keyed, 3), Action::Detach);
    for app in [&mut clicked, &mut keyed] {
        assert!(!app.menu_open());
        assert_eq!(app.menu.selected, 3);
        assert!(!app.run.stopping);
    }

    // Detach while a build runs: the same parity.
    let mut clicked = running_app();
    assert_eq!(press(&mut clicked, KeyCode::Char('m')), Action::None);
    draw(&clicked, 80, 14);
    let body = clicked.menu.body.get();
    assert_eq!(
        clicked.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 3
        )),
        Action::Detach
    );
    let mut keyed = running_app();
    assert_eq!(press(&mut keyed, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut keyed, 3), Action::Detach);
    for app in [&mut clicked, &mut keyed] {
        assert!(!app.menu_open());
        assert_eq!(app.menu.selected, 3);
        assert!(!app.run.stopping);
    }

    // Quit while a build runs: the soft stop, with the pending-stop status
    // and the stopping flag -- the same state the key path reaches.
    let mut clicked = running_app();
    assert_eq!(press(&mut clicked, KeyCode::Char('m')), Action::None);
    draw(&clicked, 80, 14);
    let body = clicked.menu.body.get();
    assert_eq!(
        clicked.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 5
        )),
        Action::Quit
    );
    let mut keyed = running_app();
    assert_eq!(press(&mut keyed, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut keyed, 5), Action::Quit);
    for app in [&mut clicked, &mut keyed] {
        assert!(!app.menu_open());
        assert_eq!(app.menu.selected, 5);
        assert!(app.run.stopping);
        assert_eq!(app.status.as_deref(), Some(patok_tui::SOFT_STOP_PENDING));
    }

    // Quit while idle: the true quit (the NOW interrupt), the same state the
    // key path reaches.
    let mut clicked = open();
    draw(&clicked, 80, 14);
    let body = clicked.menu.body.get();
    assert_eq!(
        clicked.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 4
        )),
        Action::Interrupt
    );
    let mut keyed = open();
    assert_eq!(confirm_entry(&mut keyed, 4), Action::Interrupt);
    for app in [&mut clicked, &mut keyed] {
        assert!(!app.menu_open());
        assert_eq!(app.menu.selected, 4);
        assert!(app.run.stopping);
        assert_eq!(app.status.as_deref(), Some("Stopping the engine..."));
    }
}

/// While a build runs the stop row joins the body directly above Quit, and
/// a click on it runs the Esc binding's action -- the same state the key
/// path reaches with `m` plus Enter on that row.
#[test]
fn a_menu_row_click_runs_the_stop_build_entry_while_running() {
    // The running body rect, pinned: one row taller than the idle one.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    draw(&app, 80, 14);
    assert_eq!(
        app.menu.body.get(),
        ratatui::layout::Rect::new(14, 3, 52, 6)
    );
    let body = app.menu.body.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 3,
            body.y + 4
        )),
        Action::None
    );
    assert_eq!(app.menu.selected, 4);
    assert!(!app.menu_open());
    assert!(app.stop_open());
    assert_eq!(app.stop.selected, 0);

    // The key path gives the same state: `m` plus four Downs and Enter.
    let mut keyed = running_app();
    assert_eq!(press(&mut keyed, KeyCode::Char('m')), Action::None);
    assert_eq!(confirm_entry(&mut keyed, 4), Action::None);
    assert_eq!(keyed.menu.selected, 4);
    assert!(!keyed.menu_open());
    assert!(keyed.stop_open());
    assert_eq!(keyed.stop.selected, 0);
}

/// The stop entry joins only while a build runs, so the idle body ends at
/// the fifth row: a click on the line below it -- the footer's
/// non-button columns -- hits no entry and changes nothing.
#[test]
fn the_stop_build_entry_is_not_clickable_when_idle() {
    let mut app = open();
    draw(&app, 80, 14);
    assert_eq!(patok_tui::menu_entries(false).len(), 5);
    assert_eq!(app.menu.body.get().height, 5);
    // The footer line left of its buttons, where the selection hint
    // renders: outside every clickable rect.
    let footer = app.menu.footer.get();
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            footer.x + 1,
            footer.y
        )),
        Action::None
    );
    assert!(app.menu_open());
    assert_eq!(app.menu.selected, 0);
    assert!(!app.stop_open());
    assert!(!app.run.stopping);
}

/// A click inside the modal but outside any entry rect does nothing: the
/// border, the title row and the shell behind the modal are not buttons,
/// and a click while the menu is closed cannot open it through the row
/// path. The key bindings are unaffected: after the swallowed clicks,
/// Down and Enter still run the entry they always did.
#[test]
fn a_click_in_the_modal_padding_does_nothing() {
    // While the menu is closed a click anywhere leaves it closed: the row
    // branch runs only while the menu is open.
    let mut app = app();
    draw(&app, 80, 14);
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 17, 5)),
        Action::None
    );
    assert!(!app.menu_open());

    // Open, then click the top border line and the title row: both outside
    // the body, the close button and the footer buttons.
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    for (column, row) in [(body.x + 3, body.y - 1), (body.x + 10, body.y - 1), (2, 2)] {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row)),
            Action::None
        );
        assert!(app.menu_open());
        assert_eq!(app.menu.selected, 0);
        assert!(!app.settings_open());
        assert!(!app.theme_open());
        assert!(!app.stop_open());
    }

    // The key path is intact after the swallowed clicks: three Downs then
    // Enter run the entry at index 3.
    assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::Detach);
    assert!(!app.menu_open());
}

/// The pointer moving onto a rendered row moves only the highlight (T140.1):
/// each idle row follows the pointer without running anything, and a
/// subsequent Enter runs the hovered row, exactly like the click path.
#[test]
fn hovering_a_menu_row_moves_the_highlight_without_running_it() {
    // The body rect the render records, pinned: the modal's inner area
    // below the title border, one row per idle entry.
    let probe = open();
    draw(&probe, 80, 14);
    assert_eq!(
        probe.menu.body.get(),
        ratatui::layout::Rect::new(14, 4, 52, 5)
    );

    // Each of the five idle rows: the move lands on the row, the highlight
    // follows, and nothing runs -- the menu stays open and every modal
    // a row would open stays closed.
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    for (i, offset) in (0u16..5).enumerate() {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + offset)),
            Action::None
        );
        assert_eq!(app.menu.selected, i);
        assert!(app.menu_open());
        assert!(!app.settings_open());
        assert!(!app.theme_open());
        assert!(!app.stop_open());
        assert!(!app.picker_open());
    }

    // A subsequent Enter runs the hovered row: hover row 2 (Theme), then
    // Enter opens the theme picker, exactly the `m` plus Enter path.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + 2)),
        Action::None
    );
    assert_eq!(app.menu.selected, 2);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(!app.menu_open());
    assert!(app.theme_open());
}

/// A pointer move inside the modal but outside every row rect -- the border
/// above the body, the footer below it, the shell behind the modal and the
/// status bar's m chip -- leaves the selection alone (T140.1).
#[test]
fn hovering_the_menu_padding_or_outside_changes_nothing() {
    let mut app = open();
    draw(&app, 80, 14);
    let body = app.menu.body.get();
    // Hover row 2 (Theme) first, so every later miss is observable.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + 2)),
        Action::None
    );
    assert_eq!(app.menu.selected, 2);

    let chip = app.layout.menu_chip.get();
    for (column, row) in [
        (body.x + 3, body.y - 1),
        (body.x + 10, body.y + body.height),
        (0, 0),
        (chip.x + 1, chip.y),
    ] {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, column, row)),
            Action::None
        );
        assert_eq!(app.menu.selected, 2, "a move at ({column}, {row})");
        assert!(app.menu_open());
        assert!(!app.settings_open());
        assert!(!app.theme_open());
        assert!(!app.stop_open());
    }
}

/// While a build runs the stop row joins the body directly above Quit, and
/// a pointer move onto it moves the highlight there without opening the
/// stop dialog (T140.1) -- a subsequent Enter opens it, the same state the
/// click and key paths reach.
#[test]
fn hovering_the_stop_build_row_selects_it_without_running_it() {
    // The running body rect, pinned: one row taller than the idle one.
    let mut app = running_app();
    assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None);
    draw(&app, 80, 14);
    assert_eq!(
        app.menu.body.get(),
        ratatui::layout::Rect::new(14, 3, 52, 6)
    );
    let body = app.menu.body.get();

    // The hover selects the stop row but never runs it: the menu stays
    // open, the stop dialog stays closed.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + 4)),
        Action::None
    );
    assert_eq!(app.menu.selected, 4);
    assert!(app.menu_open());
    assert!(!app.stop_open());

    // Enter on the hovered row opens the stop dialog, the key path's state.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(!app.menu_open());
    assert!(app.stop_open());
    assert_eq!(app.stop.selected, 0);
}

/// Pointer moves never open the closed menu or disturb any other
/// selection (T140.1): the merged view's move handling stays inert, and
/// while the settings overlay is open a move outside its list rows keeps
/// the overlay's focus, while a move onto a row moves only the overlay's
/// own highlight (T145.1).
#[test]
fn pointer_moves_while_the_menu_is_closed_change_nothing() {
    // While the menu is closed a move over where the body would be and
    // over the m chip leaves it closed: the row hover runs only while
    // the menu is open.
    let mut app = app();
    draw(&app, 80, 14);
    let chip = app.layout.menu_chip.get();
    for (column, row) in [(17, 5), (chip.x + 1, chip.y)] {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, column, row)),
            Action::None
        );
        assert!(!app.menu_open());
    }

    // The same moves while the settings overlay is open land outside its
    // list rows -- the help box under the two-row list at this size and
    // the bottom line -- so the overlay's focus keeps its key-moved spot.
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    assert!(app.settings_open());
    assert_eq!(app.overlay.focus, 0);
    assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    assert_eq!(app.overlay.focus, 1);
    draw(&app, 80, 14);
    let list = app.overlay.list.get();
    for (column, row) in [(17, 5), (chip.x + 1, chip.y)] {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, column, row)),
            Action::None
        );
        assert_eq!(app.overlay.focus, 1);
        assert!(!app.menu_open());
    }

    // A move onto the list's first row moves the overlay's own highlight
    // only: the closed menu and its selection stay untouched.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Moved, list.x + 3, list.y)),
        Action::None
    );
    assert_eq!(app.overlay.focus, 0);
    assert!(!app.menu_open());
    assert_eq!(app.menu.selected, 0);
}

/// T6.1: Interactive is the first row of both menus, so the default
/// selection opens the picker.
#[test]
fn the_interactive_entry_leads_the_menu() {
    use patok_tui::MenuChoice;
    let idle = patok_tui::menu_entries(false);
    assert_eq!(idle.first(), Some(&MenuChoice::Interactive));
    assert_eq!(idle.last(), Some(&MenuChoice::Quit));
    let running = patok_tui::menu_entries(true);
    assert_eq!(running.first(), Some(&MenuChoice::Interactive));
    assert_eq!(running.last(), Some(&MenuChoice::Quit));

    // The default selection is the first row, so m plus Enter opens the picker.
    let mut app = open();
    assert_eq!(app.menu.selected, 0);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::InteractivePicker]);
}

/// T2.1, T2.2: the Interactive entry runs the `I` key's action -- the menu
/// closes and the interactive provider picker opens.
#[test]
fn the_interactive_entry_runs_the_i_key_action() {
    let mut app = open();
    assert_eq!(confirm_entry(&mut app, 0), Action::None);
    assert!(!app.menu_open());
    assert_eq!(app.open_modals(), vec![Modal::InteractivePicker]);
}

/// T2.1, T2.2: Shift+i opens the interactive picker with or without the
/// SHIFT modifier, also during a pending soft stop; the lowercase `i` (unbound since
/// T5.4) does not.
#[test]
fn the_shift_i_key_runs_the_interactive_action() {
    let mut app = app();
    assert_eq!(press(&mut app, KeyCode::Char('I')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::InteractivePicker]);

    let mut app = self::app();
    let key = KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT);
    assert_eq!(app.on_key(key), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::InteractivePicker]);

    let mut app = self::app();
    app.run.stopping = true;
    assert_eq!(press(&mut app, KeyCode::Char('I')), Action::None);
    assert!(app.picker_open());

    let mut app = self::app();
    assert_eq!(press(&mut app, KeyCode::Char('i')), Action::None);
    assert!(!app.picker_open());
}
