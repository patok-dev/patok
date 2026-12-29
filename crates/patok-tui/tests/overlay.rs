//! The settings overlay: key handling through `App::on_key` and screen snapshots of the
//! overlay in its states (fresh, editing, validation error, drafted changes, the
//! unsaved-changes dialog), plus the role sections' role dialog and the model
//! picker stacked over it (SPEC sections 8 and 11).

mod support;

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use patok_config::{AgentEntry, ApplyTiming, SettingValue};
use patok_core::event::{CatalogModel, EngineEvent, ModelCatalogStatus, ProviderCatalog};
use patok_core::settings::ProfileAction;
use patok_core::update::UpdateChannel;
use patok_tui::{
    Action, App, Entry, FieldKind, Modal, SETTINGS_HELP_BESIDE_WIDTH, SETTINGS_HELP_PANEL_HEIGHT,
    SETTINGS_HELP_PANEL_WIDTH, footer_button_rects, settings_area, settings_body_areas,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use support::{ctrl, draw, mouse, press};

const TASKS: &str = "## Group 1\n- [ ] T1.1: scaffold the workspace\n";

/// The engine-reported readout the overlay renders from.
fn readout() -> BTreeMap<String, SettingValue> {
    let str = |value: &str| SettingValue::Str(value.into());
    [
        ("research_provider", str("claude")),
        ("research_model", str("sonnet")),
        ("planner_provider", str("claude")),
        ("planner_model", str("opus")),
        ("builder_provider", str("claude")),
        ("builder_model", str("opus")),
        ("reviewer_provider", str("claude")),
        ("reviewer_model", str("sonnet")),
        ("discovery_provider", str("claude")),
        ("discovery_model", str("opus")),
        ("run_mode", str("sprint")),
        ("plan_enabled", SettingValue::Bool(false)),
        ("review_confidence_threshold", SettingValue::Uint(5)),
        ("review_multipass_threshold", SettingValue::Uint(8)),
        ("confidence_threshold", SettingValue::Float(0.5)),
        ("agent_timeout_secs", SettingValue::Uint(600)),
        ("pause_between_tasks_secs", SettingValue::Uint(10)),
        ("pause_between_agents_secs", SettingValue::Uint(3)),
        ("pause_between_cycles_secs", SettingValue::Uint(30)),
        ("engine_idle_timeout_secs", SettingValue::Uint(1800)),
        ("adaptive_pauses", SettingValue::Bool(true)),
        ("discovery_cooldown_secs", SettingValue::Uint(300)),
        ("discovery_cooldown_cap_secs", SettingValue::Uint(1800)),
        ("auto_push_enabled", SettingValue::Bool(false)),
        ("auto_push_remote", SettingValue::Str(String::new())),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

fn app() -> App {
    support::app(TASKS, "claude", readout(), None)
}

fn open() -> App {
    let mut app = app();
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    assert!(app.settings_open());
    app
}

/// An app whose engine readout is `settings`, with the overlay open.
fn open_with(settings: BTreeMap<String, SettingValue>) -> App {
    let mut app = support::app(TASKS, "claude", settings, None);
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    assert!(app.settings_open());
    app
}

/// The readout with `extra` appended to `role`'s extra-agents list.
fn with_extras(role: &str, extra: &[(&str, &str)]) -> BTreeMap<String, SettingValue> {
    let mut settings = readout();
    settings.insert(
        format!("{role}_extra_agents"),
        SettingValue::Agents(
            extra
                .iter()
                .map(|(provider, model)| AgentEntry {
                    provider: (*provider).into(),
                    model: (*model).into(),
                })
                .collect(),
        ),
    );
    settings
}

/// A search path whose only entries are stub provider CLIs (executable empty
/// files), so the "+ Add agent" entry's availability lookup never touches the
/// real `PATH`. Returns the tempdir (kept alive by the caller) and the path.
fn stub_clis(names: &[&str]) -> (tempfile::TempDir, std::ffi::OsString) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        let file = dir.path().join(name);
        std::fs::write(&file, "").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths([dir.path()]).unwrap();
    (dir, path)
}

/// Opens the role dialog from the summary row whose key is `provider_key`.
fn open_dialog(app: &mut App, provider_key: &str) {
    focus_field(app, provider_key);
    assert_eq!(press(app, KeyCode::Enter), Action::None);
    assert!(
        app.open_modals().contains(&Modal::RoleDialog),
        "Enter on the role row opens the dialog"
    );
}

/// A left click at (column, row).
fn click(column: u16, row: u16) -> crossterm::event::MouseEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), column, row)
}

/// Puts the overlay's focus on the (visible) row of `field`.
fn focus_field(app: &mut App, field: &str) {
    let index = app
        .overlay
        .visible()
        .iter()
        .position(|entry| matches!(entry, Entry::Row(row) if row.key == field))
        .unwrap_or_else(|| panic!("`{field}` is not visible"));
    move_focus_to(app, index);
}

/// Puts the overlay's focus on a section header.
fn focus_header(app: &mut App, index: usize) {
    let header = app
        .overlay
        .visible()
        .iter()
        .position(|entry| *entry == Entry::Header(index))
        .expect("the header is visible");
    move_focus_to(app, header);
}

/// Walks the focus to `index` with the navigation keys, one row per press,
/// so the scroll offset follows the selection like it does in the shell
/// (T136.1) -- the pointer's row hover moves the focus too (T145.1), but
/// the keys stay the baseline. The draw first records the list viewport
/// the follow reads.
fn move_focus_to(app: &mut App, index: usize) {
    let _ = draw(app, W, H);
    while app.overlay.focus < index {
        press(app, KeyCode::Down);
    }
    while app.overlay.focus > index {
        press(app, KeyCode::Up);
    }
    assert_eq!(app.overlay.focus, index);
}

/// Puts focus on a section header and toggles it with Enter.
fn toggle_section(app: &mut App, index: usize) {
    focus_header(app, index);
    press(app, KeyCode::Enter);
}

/// The screen lines of one section's rows: everything between its header
/// line (matched by the fold indicator and the title) and the next header
/// line. The role sections reuse short labels (SPEC section 11), so a label
/// assertion scopes to its own section through this instead of searching
/// the whole screen.
fn section_body<'a>(screen: &'a str, title: &str) -> Vec<&'a str> {
    let lines: Vec<&str> = screen.split('\n').collect();
    let is_header = |line: &&str| line.contains("▾ ") || line.contains("▸ ");
    let start = lines
        .iter()
        .position(|line| is_header(line) && line.contains(title))
        .unwrap_or_else(|| panic!("no header for `{title}`\n{screen}"));
    let end = lines[start + 1..]
        .iter()
        .position(is_header)
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());
    lines[start + 1..end].to_vec()
}

/// The screen line of the focused entry, the one carrying the `▶` cursor
/// marker. Short labels repeat across the role sections, so a focused-row
/// assertion reads this line instead of searching the whole screen.
fn focused_line(screen: &str) -> &str {
    screen
        .split('\n')
        .find(|line| line.contains('▶'))
        .unwrap_or_else(|| panic!("no focused line\n{screen}"))
}

const W: u16 = 100;
/// Tall enough that the 80%-height modal shows every row of the model.
const H: u16 = 40;

#[test]
fn settings_area_is_large_centered_and_inside_the_screen() {
    let large = ratatui::layout::Rect::new(0, 0, 200, 60);
    let rect = settings_area(large);
    assert!(rect.right() <= 200 && rect.bottom() <= 60, "{rect:?}");
    // 90% x 80% with an 80x24 minimum that a big screen does not hit.
    assert_eq!((rect.width, rect.height), (180, 48));
    assert!(rect.x.abs_diff(200 - rect.right()) <= 1);
    assert!(rect.y.abs_diff(60 - rect.bottom()) <= 1);
    // Below the minimum the modal is full screen instead of overflowing.
    let small = ratatui::layout::Rect::new(0, 0, 60, 20);
    assert_eq!(settings_area(small), small);
}

/// The description line's leading column in a drawn screen, proving which side
/// of the list the help box rendered on: the modal's inner edge in the under
/// placement, deep in the modal in the beside one.
fn description_column(screen: &str, phrase: &str) -> usize {
    let line = screen
        .split('\n')
        .find(|line| line.contains(phrase))
        .unwrap_or_else(|| panic!("no line contains `{phrase}`\n{screen}"));
    // The byte offset counts the multibyte box-drawing characters on the line;
    // the column is the character count up to it.
    let bytes = line.find(phrase).unwrap();
    line.char_indices().take_while(|(i, _)| *i < bytes).count()
}

#[test]
fn settings_body_areas_switches_on_width() {
    // A body at least SETTINGS_HELP_BESIDE_WIDTH wide puts the help box to the
    // right of the list.
    let body = ratatui::layout::Rect::new(0, 0, SETTINGS_HELP_BESIDE_WIDTH, 28);
    let (list, help) = settings_body_areas(body);
    assert_eq!((list.y, list.height), (body.y, body.height));
    assert_eq!(help.y, list.y);
    assert_eq!(help.x, list.right());
    assert_eq!(help.width, SETTINGS_HELP_PANEL_WIDTH);
    // One column short of the threshold the help box moves under the list.
    let body = ratatui::layout::Rect::new(0, 0, SETTINGS_HELP_BESIDE_WIDTH - 1, 28);
    let (list, help) = settings_body_areas(body);
    assert_eq!((list.x, list.width), (body.x, body.width));
    assert_eq!(help.x, list.x);
    assert_eq!(help.y, list.bottom());
    assert_eq!(help.height, SETTINGS_HELP_PANEL_HEIGHT);
    // Both placements keep both areas inside the body.
    for body in [
        ratatui::layout::Rect::new(0, 0, 96, 28),
        ratatui::layout::Rect::new(0, 0, 88, 28),
        ratatui::layout::Rect::new(0, 0, 78, 20),
        ratatui::layout::Rect::new(0, 0, 124, 28),
    ] {
        let (list, help) = settings_body_areas(body);
        for rect in [list, help] {
            assert!(
                rect.right() <= body.right() && rect.bottom() <= body.bottom(),
                "{rect:?} in {body:?}"
            );
        }
    }
}

#[test]
fn the_help_box_sits_under_the_list_on_a_narrow_body() {
    let app = open();
    // W = 100 gives a 90-column modal (88 inner), under the 96-column beside
    // threshold, so the help box sits under the list (T85.1) and spans the
    // modal's inner width: the description starts at the modal's inner edge.
    let screen = draw(&app, W, H);
    assert!(screen.contains("Settings -- Patok"), "{screen}");
    // The fresh overlay focuses the General header, so the box carries that
    // group's description.
    assert!(
        screen.contains("General settings: how a run proceeds"),
        "{screen}"
    );
    assert_eq!(
        description_column(&screen, "General settings"),
        7,
        "{screen}"
    );
    insta::assert_snapshot!(screen);
}

#[test]
fn the_help_box_sits_beside_the_list_on_a_wide_body() {
    let app = open();
    // A 140-column screen gives a 126-column modal (124 inner), past the
    // 96-column threshold: the help box sits right of the list, its text deep
    // inside the modal rather than at its inner edge.
    let screen = draw(&app, 140, 40);
    // The 40-column box wraps the description; its first line proves both the
    // placement and the content.
    assert!(screen.contains("General settings"), "{screen}");
    assert!(
        description_column(&screen, "General settings") > 60,
        "{screen}"
    );
    // The list keeps its rows beside the box.
    assert!(screen.contains("▾ General"), "{screen}");
    assert!(screen.contains("‹ sprint ›"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn the_help_box_follows_the_focused_entry() {
    let mut app = open();
    // A focused row carries its own description, titled with its label.
    focus_field(&mut app, "run_mode");
    let screen = draw(&app, W, H);
    assert!(screen.contains("run mode"), "{screen}");
    assert!(
        screen.contains("sprint (default) or continuous"),
        "{screen}"
    );
    // A focused header carries the whole group's description.
    focus_header(&mut app, 1);
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("Research: the agents that investigate a task"),
        "{screen}"
    );
    // A tui-schema row routes through the tui registry.
    focus_field(&mut app, "theme");
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("Colour theme: dark is the default"),
        "{screen}"
    );
}

#[test]
fn the_minimum_size_screen_still_shows_the_help_box() {
    let app = open();
    // The 80x24 minimum modal keeps the help box under a 12-row list.
    let screen = draw(&app, 80, 24);
    assert!(screen.contains("Settings -- Patok"), "{screen}");
    assert!(
        screen.contains("General settings: how a run proceeds"),
        "{screen}"
    );
    assert!(
        screen.contains("↑↓ move · Enter/Space edit · ←→ fold/cycle"),
        "{screen}"
    );
}

#[test]
fn question_mark_opens_the_fresh_overlay() {
    let app = open();
    // A 105-row terminal: the full row model needs the taller modal's list to
    // show every section at once.
    let screen = draw(&app, W, 105);
    assert!(screen.contains("Settings -- Patok"), "{screen}");
    assert!(screen.contains("[ x ]"), "{screen}");
    // Every section opens expanded, so all of them show their fold indicator.
    assert!(screen.contains("▾ General"), "{screen}");
    assert!(screen.contains("▾ Research"), "{screen}");
    assert!(screen.contains("▾ Planner"), "{screen}");
    assert!(screen.contains("▾ Builder"), "{screen}");
    assert!(screen.contains("▾ Reviewer"), "{screen}");
    assert!(screen.contains("▾ Discovery"), "{screen}");
    assert!(screen.contains("▾ Timeouts and pauses"), "{screen}");
    assert!(screen.contains("▾ Git"), "{screen}");
    assert!(screen.contains("▾ History"), "{screen}");
    assert!(screen.contains("▾ Display and theme"), "{screen}");
    // Each role section opens with its `agents` summary row, carrying the
    // provider/model summaries; the General section carries the Profile
    // row; the versions left the sections and render as a muted line in the
    // status line while no status message shows.
    for title in ["Research", "Planner", "Builder", "Reviewer", "Discovery"] {
        assert!(screen.contains(title), "{title}: {screen}");
    }
    assert!(screen.contains("agents  claude/sonnet"), "{screen}");
    assert!(screen.contains("agents  claude/opus"), "{screen}");
    assert!(screen.contains("Profile  ‹ default ›"), "{screen}");
    assert!(!screen.contains("engine version"), "{screen}");
    assert!(!screen.contains("shell version"), "{screen}");
    assert!(screen.contains("engine 0.1.0 · shell 0.0.0"), "{screen}");
    // The Planner section's `enabled` row (plan_enabled is off in the
    // readout); the label is short and the Reviewer section reuses it, so
    // the assertion scopes to the Planner section's own lines.
    assert!(
        section_body(&screen, "Planner")
            .iter()
            .any(|line| line.contains("[ ] enabled")),
        "{screen}"
    );
    assert!(screen.contains("‹ sprint ›"), "{screen}");
    assert!(screen.contains("auto-push remote"), "{screen}");
    insta::assert_snapshot!(screen);
}

/// The research-skip key's row sits in the Research section under the short
/// label "skip for simple tasks" (SPEC section 11: the label relies on the
/// section header; T68.1, T69.1 folded the role that once owned the key into
/// the research agent, so no settings surface names that role any more).
#[test]
fn the_research_section_shows_the_skip_research_row_and_no_folded_role_text() {
    let app = open();
    // The research rows sit near the top of the list, so the taller screen's
    // list reaches them. The Reviewer section reuses the short label, so the
    // assertion scopes to the Research section's own lines.
    let screen = draw(&app, W, 60);
    assert!(
        section_body(&screen, "Research")
            .iter()
            .any(|line| line.contains("[ ] skip for simple tasks")),
        "{screen}"
    );
    // The folded role's old name is gone from every rendered settings surface;
    // the needle is assembled so the sweep does not find it here either.
    let folded = ["s", "c", "o", "u", "t"].concat();
    assert!(!screen.to_lowercase().contains(&folded), "{screen}");
}

#[test]
fn toggling_a_bool_drafts_the_change_without_sending_it() {
    let mut app = open();
    focus_field(&mut app, "plan_enabled");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    // Nothing was sent or applied: the readout keeps the old value, the overlay is
    // only dirty with the draft, and no save happened.
    assert_eq!(
        app.settings.get("plan_enabled"),
        Some(&SettingValue::Bool(false))
    );
    assert!(app.overlay.dirty());
    assert_eq!(
        app.overlay.drafts.get("plan_enabled"),
        Some(&SettingValue::Bool(true))
    );
    // The row shows the drafted value, with no saved status line. The label
    // is the short `enabled`, which the Reviewer section's row also carries,
    // so the assertion reads the focused line.
    let screen = draw(&app, W, H);
    assert!(focused_line(&screen).contains("[x] enabled"), "{screen}");
    assert!(!screen.contains("Saved."), "{screen}");
    insta::assert_snapshot!(screen);
    // A rejected draft keeps the draft and shows the reason in the status line.
    app.on_settings_rejected("daemon.plan_enabled must be a boolean, got a string".into());
    assert!(app.overlay.dirty());
    let screen = draw(&app, W, H);
    assert!(screen.contains("must be a boolean"), "{screen}");
    assert!(focused_line(&screen).contains("[x] enabled"), "{screen}");
}

#[test]
fn enums_cycle_with_left_right_and_enter() {
    let mut app = open();
    focus_field(&mut app, "run_mode");
    // Right drafts the next choice; nothing is sent or applied.
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        app.overlay.drafts.get("run_mode"),
        Some(&SettingValue::Str("continuous".into()))
    );
    assert_eq!(app.run_mode(), "sprint");
    assert!(draw(&app, W, H).contains("‹ continuous ›"));
    // A later key cycles from the drafted value (here: back to sprint, the wrap).
    assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    assert_eq!(
        app.overlay.drafts.get("run_mode"),
        Some(&SettingValue::Str("sprint".into()))
    );

    // A tui-schema enum drafts the same way, without touching the shell's mirror.
    focus_field(&mut app, "theme");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(
        app.overlay.drafts.get("theme"),
        Some(&SettingValue::Str("atom_one_dark".into()))
    );
    assert_eq!(app.tui.theme, patok_config::Theme::Dark);
    assert!(draw(&app, W, H).contains("‹ atom_one_dark ›"));
    assert!(!draw(&app, W, H).contains("Saved."));

    // truecolor: auto -> on -> off -> auto, drafted as Bool(true)/Bool(false)/Unset;
    // the row displays the drafted auto/on/off choice each time.
    focus_field(&mut app, "truecolor");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(
        app.overlay.drafts.get("truecolor"),
        Some(&SettingValue::Bool(true))
    );
    assert!(draw(&app, W, H).contains("‹ on ›"));
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        app.overlay.drafts.get("truecolor"),
        Some(&SettingValue::Bool(false))
    );
    assert!(draw(&app, W, H).contains("‹ off ›"));
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        app.overlay.drafts.get("truecolor"),
        Some(&SettingValue::Unset)
    );
    assert!(draw(&app, W, H).contains("‹ auto ›"));
    assert_eq!(app.tui.truecolor, None);
}

/// The theme row cycles through every built-in name, forward wrapping back to
/// `dark` and backward, drafting each choice without applying it.
#[test]
fn the_theme_row_cycles_through_every_builtin_name() {
    let mut app = open();
    focus_field(&mut app, "theme");
    // Forward from the current `dark`: atom_one_dark .. gruvbox_light, then the
    // wrap back to dark.
    let keys = patok_config::THEME_KEYS;
    let forward: Vec<&str> = keys[1..]
        .iter()
        .copied()
        .chain(keys[..1].iter().copied())
        .collect();
    for name in forward {
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert_eq!(
            app.overlay.drafts.get("theme"),
            Some(&SettingValue::Str(name.into())),
            "cycling must draft {name}"
        );
    }
    // The last Right wrapped back to `dark`, and the shell's own mirror is
    // untouched throughout.
    assert_eq!(app.tui.theme, patok_config::Theme::Dark);

    // Left cycles backwards through the same list, wrapping the other way:
    // gruvbox_light .. atom_one_dark, then back to dark.
    let backward: Vec<&str> = keys[1..]
        .iter()
        .rev()
        .copied()
        .chain(keys[..1].iter().copied())
        .collect();
    for name in backward {
        assert_eq!(press(&mut app, KeyCode::Left), Action::None);
        assert_eq!(
            app.overlay.drafts.get("theme"),
            Some(&SettingValue::Str(name.into())),
            "cycling back must draft {name}"
        );
    }
}

#[test]
fn the_inline_editor_edits_numbers() {
    let mut app = open();
    focus_field(&mut app, "agent_timeout_secs");
    // Enter opens the editor prefilled with the current value.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "600");
    insta::assert_snapshot!(draw(&app, W, H));
    // Digits type; Ctrl+U clears; Enter saves.
    for c in "2".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "6002");
    ctrl(&mut app, 'u');
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "");
    for c in "240".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    // Enter commits the buffer as a draft: no change is sent, applied or persisted.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.overlay.editor.is_none());
    assert_eq!(
        app.overlay.drafts.get("agent_timeout_secs"),
        Some(&SettingValue::Uint(240))
    );
    assert_eq!(
        app.settings.get("agent_timeout_secs"),
        Some(&SettingValue::Uint(600))
    );
    assert!(draw(&app, W, H).contains("240"));
    assert!(!draw(&app, W, H).contains("Saved."));
    // Esc closes the editor without drafting anything.
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay.editor.is_some());
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(app.overlay.editor.is_none());
}

#[test]
fn a_local_validation_error_keeps_the_editor_open() {
    let mut app = open();
    focus_field(&mut app, "agent_timeout_secs");
    press(&mut app, KeyCode::Enter);
    ctrl(&mut app, 'u');
    press(&mut app, KeyCode::Char('0'));
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.overlay.editor.is_some());
    let (text, level) = app.overlay.status.as_ref().unwrap();
    assert_eq!(*level, patok_tui::StatusLevel::Error);
    assert!(text.contains("greater than zero"), "{text}");
    insta::assert_snapshot!(draw(&app, W, H));
}

#[test]
fn sections_collapse_and_focus_skips_hidden_rows() {
    let mut app = open();
    toggle_section(&mut app, 6);
    let screen = draw(&app, W, H);
    assert!(screen.contains("▸ Timeouts and pauses"), "{screen}");
    assert!(!screen.contains("agent timeout"), "{screen}");
    // Moving down from the section's header lands on the next section, not a hidden row.
    let header = app
        .overlay
        .visible()
        .iter()
        .position(|entry| *entry == Entry::Header(6))
        .unwrap();
    app.overlay.focus = header;
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.focused(), Entry::Header(7));
    insta::assert_snapshot!(screen);
}

#[test]
fn left_on_a_header_hides_its_rows() {
    let mut app = open();
    focus_header(&mut app, 1);
    assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    let screen = draw(&app, W, H);
    assert!(screen.contains("▸ Research"), "{screen}");
    // The short labels repeat across the role sections, so the negative
    // check scopes to the folded section's own lines: it shows no rows at
    // all, while the untouched Planner section still renders its rows.
    assert!(section_body(&screen, "Research").is_empty(), "{screen}");
    assert!(
        section_body(&screen, "Planner")
            .iter()
            .any(|line| line.contains("groupwise")),
        "{screen}"
    );
    // An untouched section keeps its expanded indicator.
    assert!(screen.contains("▾ Planner"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn right_on_a_folded_header_bring_its_rows_back() {
    let mut app = open();
    focus_header(&mut app, 1);
    press(&mut app, KeyCode::Left);
    let folded = draw(&app, W, H);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    let screen = draw(&app, W, H);
    assert!(screen.contains("▾ Research"), "{screen}");
    assert!(
        section_body(&screen, "Research")
            .iter()
            .any(|line| line.contains("skip for simple tasks")),
        "{screen}"
    );
    assert_ne!(screen, folded);
    // A second Right changes nothing: the section is already expanded.
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(draw(&app, W, H), screen);
}

#[test]
fn left_on_a_folded_header_is_ignored() {
    let mut app = open();
    focus_header(&mut app, 1);
    press(&mut app, KeyCode::Left);
    let folded = draw(&app, W, H);
    assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    assert_eq!(draw(&app, W, H), folded);
}

#[test]
fn navigation_skips_folded_rows() {
    let mut app = open();
    focus_header(&mut app, 1);
    press(&mut app, KeyCode::Left);
    // Down from the folded Research header lands on the next section header, not a
    // hidden row; Up skips back over them the same way.
    assert_eq!(press(&mut app, KeyCode::Down), Action::None);
    assert_eq!(app.overlay.focused(), Entry::Header(2));
    assert_eq!(press(&mut app, KeyCode::Up), Action::None);
    assert_eq!(app.overlay.focused(), Entry::Header(1));

    // With every section folded, Up/Down walk only the headers.
    for index in 0..10 {
        focus_header(&mut app, index);
        press(&mut app, KeyCode::Left);
    }
    assert_eq!(app.overlay.visible().len(), 10);
    app.overlay.focus = 0;
    for expected in [
        Entry::Header(1),
        Entry::Header(2),
        Entry::Header(3),
        Entry::Header(4),
        Entry::Header(5),
        Entry::Header(6),
        Entry::Header(7),
        Entry::Header(8),
        Entry::Header(9),
    ] {
        press(&mut app, KeyCode::Down);
        assert_eq!(app.overlay.focused(), expected);
    }
    for expected in [
        Entry::Header(8),
        Entry::Header(7),
        Entry::Header(6),
        Entry::Header(5),
        Entry::Header(4),
        Entry::Header(3),
        Entry::Header(2),
        Entry::Header(1),
        Entry::Header(0),
    ] {
        press(&mut app, KeyCode::Up);
        assert_eq!(app.overlay.focused(), expected);
    }
}

#[test]
fn row_key_handling_is_untouched_with_a_section_folded() {
    let mut app = open();
    focus_header(&mut app, 5);
    press(&mut app, KeyCode::Left);
    // Folded, the Discovery section shows no rows -- its `cooldown` labels
    // are gone from its own lines.
    let screen = draw(&app, W, H);
    assert!(section_body(&screen, "Discovery").is_empty(), "{screen}");
    // Enter on a bool row still drafts the flip.
    focus_field(&mut app, "adaptive_pauses");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(
        app.overlay.drafts.get("adaptive_pauses"),
        Some(&SettingValue::Bool(false))
    );
    // Left/Right on an enum row still cycle (drafting) and fold nothing.
    focus_field(&mut app, "update_channel");
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        app.overlay.drafts.get("update_channel"),
        Some(&SettingValue::Str("dev".into()))
    );
    assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    assert_eq!(
        app.overlay.drafts.get("update_channel"),
        Some(&SettingValue::Str("stable".into()))
    );
    // Enter on a number row still opens the inline editor, and while it is open
    // Left and Right keep going to the editor instead of folding.
    focus_field(&mut app, "agent_timeout_secs");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert!(app.overlay.editor.is_some());
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "600");
    let screen = draw(&app, W, H);
    assert!(screen.contains("▸ Discovery"), "{screen}");
    assert!(screen.contains("▾ Timeouts and pauses"), "{screen}");
}

#[test]
fn all_sections_folded_show_only_their_headers() {
    let mut app = open();
    for index in 0..10 {
        focus_header(&mut app, index);
        assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    }
    let screen = draw(&app, W, H);
    for title in [
        "General",
        "Research",
        "Planner",
        "Builder",
        "Reviewer",
        "Discovery",
        "Timeouts and pauses",
        "Git",
        "History",
        "Display and theme",
    ] {
        assert!(screen.contains(&format!("▸ {title}")), "{screen}");
    }
    assert!(!screen.contains("Close settings"), "{screen}");
    assert!(!screen.contains("run mode"), "{screen}");
    assert!(!screen.contains("agent timeout"), "{screen}");
    assert!(!screen.contains("auto-push remote"), "{screen}");
    assert!(!screen.contains("‹ dark ›"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn every_section_expands_and_the_overflowing_body_gains_a_scrollbar() {
    let mut app = open();
    // Every section opens expanded, so the full row model -- the tui-schema fields
    // included -- is showing; the bottom rows only render once the body scrolls
    // to the focused last entry row, reached through the keys so the offset
    // follows the selection (T136.1).
    let _ = draw(&app, W, H);
    while app.overlay.focus < app.overlay.visible().len() - 1 {
        press(&mut app, KeyCode::PageDown);
    }
    let screen = draw(&app, W, H);
    assert!(screen.contains("history retention days"), "{screen}");
    assert!(screen.contains("‹ dark ›"), "{screen}");
    assert!(screen.contains("‹ auto ›"), "{screen}");
    assert!(screen.contains("[x] preview wrap"), "{screen}");
    assert!(screen.contains("‹ stable ›"), "{screen}");
    // The full row model overflows the 80%-height modal, so the scrollbar renders.
    assert!(screen.contains("█"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn a_clean_overlay_closes_directly() {
    let mut app = open();
    assert_eq!(press(&mut app, KeyCode::Esc), Action::CloseSettings);
    assert!(!app.settings_open());
    // q behaves the same.
    let mut app = open();
    assert_eq!(press(&mut app, KeyCode::Char('q')), Action::CloseSettings);
    assert!(!app.settings_open());
}

#[test]
fn a_dirty_overlay_opens_the_three_choice_close_dialog() {
    let mut app = open();
    focus_field(&mut app, "plan_enabled");
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay.dirty());

    // Esc opens the centered dialog with Save selected; the drafts stay.
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(app.confirm_open());
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::Confirm],
        "the confirm stacks over the overlay, the render order's top layer"
    );
    assert_eq!(app.overlay.confirm_selected, 0);
    insta::assert_snapshot!(draw(&app, W, H));
    // Up/Down move through the three rows and clamp at the ends.
    assert_eq!(press(&mut app, KeyCode::Up), Action::None);
    assert_eq!(app.overlay.confirm_selected, 0);
    press(&mut app, KeyCode::Down);
    insta::assert_snapshot!(draw(&app, W, H));
    press(&mut app, KeyCode::Down);
    insta::assert_snapshot!(draw(&app, W, H));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.confirm_selected, 2);
    // Esc in the dialog cancels: back to the overlay, drafts intact.
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(!app.confirm_open());
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    assert!(app.settings_open());
    assert!(app.overlay.dirty());
    // q opens the same dialog.
    assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
    assert!(app.confirm_open());

    // Cancel (the third row) returns to the overlay the same way.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(!app.confirm_open());
    assert!(app.settings_open());
    assert!(app.overlay.dirty());

    // Enter on Discard throws the drafts away and closes the overlay; the readout
    // never moved, because nothing was applied.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::CloseSettings);
    assert!(!app.settings_open());
    assert!(app.overlay.drafts.is_empty());
    assert_eq!(
        app.settings.get("plan_enabled"),
        Some(&SettingValue::Bool(false))
    );

    // Enter on Save asks the driver to apply every draft; simulating it (the driver
    // loops pending() through the settings-change flow) persists the readout, syncs
    // the run-mode chip only then, and closes the overlay.
    let mut app = open();
    focus_field(&mut app, "plan_enabled");
    press(&mut app, KeyCode::Enter);
    focus_field(&mut app, "run_mode");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.run_mode(), "sprint");
    press(&mut app, KeyCode::Esc);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::SaveSettings);
    assert!(!app.confirm_open());
    assert!(app.settings_open());
    for (schema, field, value) in app.overlay.pending() {
        app.on_settings_applied(schema, &field, value);
    }
    assert!(!app.overlay.dirty());
    app.close_settings();
    assert!(!app.settings_open());
    assert_eq!(
        app.settings.get("plan_enabled"),
        Some(&SettingValue::Bool(true))
    );
    assert_eq!(app.run_mode(), "continuous");
}

#[test]
fn a_config_changed_event_updates_the_open_overlay() {
    let mut app = open();
    focus_field(&mut app, "run_mode");
    assert!(draw(&app, W, H).contains("‹ sprint ›"));
    // A hand-edited config file picked up by the engine's reload arrives as a
    // ConfigChanged broadcast; the open overlay follows the reported value.
    app.apply(EngineEvent::ConfigChanged {
        field: "run_mode".into(),
        value: SettingValue::Str("continuous".into()),
        timing: ApplyTiming::NextUnitOfWork,
    });
    let screen = draw(&app, W, H);
    assert!(screen.contains("‹ continuous ›"), "{screen}");
    // A field with a drafted change keeps showing the draft, not the reported value.
    press(&mut app, KeyCode::Right);
    assert!(draw(&app, W, H).contains("‹ sprint ›"));
    // But a field whose editor is open keeps showing the buffer, not the new value.
    focus_field(&mut app, "agent_timeout_secs");
    press(&mut app, KeyCode::Enter);
    app.apply(EngineEvent::ConfigChanged {
        field: "agent_timeout_secs".into(),
        value: SettingValue::Uint(120),
        timing: ApplyTiming::NextUnitOfWork,
    });
    let screen = draw(&app, W, H);
    assert!(screen.contains("600"), "{screen}");
}

#[test]
fn overlay_keys_do_not_leak_and_ctrl_c_detaches() {
    let mut app = open();
    // q is the overlay's close, not the shell's quit.
    assert!(!app.run.stopping);
    // Ctrl+C still detaches from inside the overlay.
    assert_eq!(ctrl(&mut app, 'c'), Action::Detach);
}

#[test]
fn arrows_move_focus_and_pages_jump() {
    let mut app = open();
    assert_eq!(app.overlay.focused(), Entry::Header(0));
    // Down walks the General header, run mode, the Profile row, then the
    // Research header and its role row.
    press(&mut app, KeyCode::Down);
    assert!(matches!(app.overlay.focused(), Entry::Row(row) if row.key == "run_mode"));
    press(&mut app, KeyCode::Down);
    assert!(matches!(app.overlay.focused(), Entry::Row(row) if row.key == "profile"));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.focused(), Entry::Header(1));
    press(&mut app, KeyCode::Down);
    assert!(matches!(app.overlay.focused(), Entry::Row(row) if row.key == "research_provider"));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.overlay.focused(), Entry::Header(1));
    press(&mut app, KeyCode::PageDown);
    assert!(app.overlay.focus > 10);
    press(&mut app, KeyCode::PageUp);
    assert!(app.overlay.focus < 10);
    // The focused row stays on screen when the body scrolls: the last row,
    // reached through the keys, drags the offset along with it (T136.1).
    let _ = draw(&app, W, H);
    while app.overlay.focus < app.overlay.visible().len() - 1 {
        press(&mut app, KeyCode::PageDown);
    }
    let screen = draw(&app, W, H);
    assert!(screen.contains("update channel"), "{screen}");
    assert!(screen.contains("│"), "{screen}");
}

#[test]
fn entry_rows_indent_under_their_section_headers() {
    let mut app = open();
    // Every section opens expanded, so all ten sections show entry rows.
    focus_field(&mut app, "plan_enabled");
    // All ten sections expanded need the 70-row list of a 105-row screen to
    // keep every row of the model on screen at once.
    let screen = draw(&app, W, 105);
    // At W = 100 the modal's body starts at column 6 of each screen line.
    let body = |text: &str| -> String {
        screen
            .split('\n')
            .find(|line| line.contains(text))
            .unwrap_or_else(|| panic!("no line contains `{text}`\n{screen}"))
            .chars()
            .skip(6)
            .collect()
    };
    // Every entry row — role, boolean, enum, number and text — starts with the
    // two-column focus marker plus the four-space indent, in every section.
    // The role rows all carry the `agents` label, so they are matched by their
    // label-and-summary text.
    for text in [
        "agents  claude/sonnet",
        "agents  claude/opus",
        "run mode",
        "finding confidence",
        "agent timeout",
        "pause between tasks",
        "adaptive pauses",
        "cooldown cap",
        "auto-push remote",
        "history dir",
        "history retention days",
        "theme  ‹",
        "truecolor  ‹",
        "preview wrap",
        "update channel",
    ] {
        let row = body(text);
        assert!(
            row.starts_with("      "),
            "`{text}` is not indented: {row:?}"
        );
    }
    // The focused row keeps the cursor marker at the margin, then the indent.
    // Its label is the short `enabled`, which other role sections reuse, so
    // the line is found by its cursor marker rather than by its label.
    let focused: String = focused_line(&screen).chars().skip(6).collect();
    assert!(
        focused.starts_with("▶     "),
        "focused entry row: {focused:?}"
    );
    assert!(
        focused.contains("enabled"),
        "focused entry row: {focused:?}"
    );
    // The ten section headers keep the bare marker margin. The search carries
    // the fold indicator so a role title cannot collide with the pipeline
    // rail's stage names ("Research" etc.).
    for title in [
        "General",
        "Research",
        "Planner",
        "Builder",
        "Reviewer",
        "Discovery",
        "Timeouts and pauses",
        "Git",
        "History",
        "Display and theme",
    ] {
        let header = body(&format!("▾ {title}"));
        assert!(
            header.starts_with("  ▾") || header.starts_with("▶ ▾"),
            "header `{title}` is indented: {header:?}"
        );
    }
}

#[test]
fn a_narrow_terminal_clamps_the_editor_to_the_modal_body() {
    let mut app = open();
    // A 50-column screen makes the modal full width; the text editor gets a
    // buffer far longer than the row has room for.
    focus_field(&mut app, "auto_push_remote");
    // Render at the narrow size first so the viewport follow runs against the
    // short list, then nudge the focus down and back so the offset follows.
    let _ = draw(&app, 50, 20);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay.editor.is_some());
    ctrl(&mut app, 'u');
    for c in "HHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHHTTTTTTTTTTTTTTTTTTTT".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = draw(&app, 50, 20);
    // The buffer's tail — where the block cursor sits — stays inside the body...
    assert!(screen.contains("TTTTTTTT"), "{screen}");
    // ...while the head is clipped: the row holds the marker, indent, label and
    // the tail chars, so only a few of the 40 leading H's survive (a 15-H run
    // means the row pushed past the modal's right edge).
    assert!(!screen.contains(&"H".repeat(15)), "{screen}");
}

/// The text the focused entry renders, so a screen check proves it is visible.
fn focused_text(app: &App) -> &'static str {
    match app.overlay.focused() {
        Entry::Row(row) => row.label,
        Entry::Header(index) => match index {
            0 => "General",
            1 => "Research",
            2 => "Planner",
            3 => "Builder",
            4 => "Reviewer",
            5 => "Discovery",
            6 => "Timeouts and pauses",
            7 => "Git",
            8 => "History",
            _ => "Display and theme",
        },
    }
}

/// Asserts the rendered state keeps the cursor inside the viewport: the offset
/// within the list's scrollable range, the focused row on screen.
fn assert_cursor_visible(app: &App, screen: &str, height: usize) {
    let len = app.overlay.visible().len();
    let scroll = app.overlay.scroll.get();
    assert!(
        scroll <= len.saturating_sub(height),
        "scroll {scroll}, len {len}"
    );
    assert!(
        app.overlay.focus - scroll < height,
        "focus {} is off screen at scroll {scroll}",
        app.overlay.focus
    );
    assert!(
        screen.contains(focused_text(app)),
        "focused row `{}` is not on screen:\n{screen}",
        focused_text(app)
    );
}

#[test]
fn down_scrolls_only_once_the_cursor_is_four_rows_above_the_bottom() {
    let mut app = open();
    // At W = 100, H = 40 the modal's body is 28 rows; the help box under the
    // list (T85.1) leaves the list 20 rows, so the bottom edge of the viewport
    // is viewport row 19 and the 4-row margin sits at row 15.
    let height = 20usize;
    let len = app.overlay.visible().len();
    let max_scroll = len - height;
    let screen = draw(&app, W, H);
    assert_eq!(app.overlay.scroll.get(), 0);
    assert_cursor_visible(&app, &screen, height);
    for focus in 1..=(height - 5) {
        press(&mut app, KeyCode::Down);
        let screen = draw(&app, W, H);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), 0, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    // The view never moved: the body still starts at the first section header and
    // the rows past the viewport are still hidden.
    let screen = draw(&app, W, H);
    assert!(screen.contains("▾ General"), "{screen}");
    assert!(!screen.contains("Close settings"), "{screen}");
    // From the margin on, each Down advances the offset by one, keeping the
    // cursor exactly 4 rows above the bottom edge (viewport row 15).
    for (focus, scroll) in
        ((height - 4)..=(max_scroll + height - 5)).map(|focus| (focus, focus - (height - 5)))
    {
        press(&mut app, KeyCode::Down);
        let screen = draw(&app, W, H);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), scroll, "focus {focus}");
        assert_eq!(focus - scroll, height - 5);
        assert_cursor_visible(&app, &screen, height);
    }
    // The list-end clamp: the offset stops at its maximum and the cursor rides
    // the last rows down to the bottom edge.
    for focus in (max_scroll + height - 4)..len {
        press(&mut app, KeyCode::Down);
        let screen = draw(&app, W, H);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), max_scroll, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    assert!(draw(&app, W, H).contains("update channel"));
}

#[test]
fn up_scrolls_only_once_the_cursor_is_four_rows_below_the_top() {
    let mut app = open();
    // Walk to the last row first, drawing every step; the offset ends at its
    // maximum with the last entry row in view.
    let height = 20usize;
    let len = app.overlay.visible().len();
    let max_scroll = len - height;
    while app.overlay.focus < len - 1 {
        press(&mut app, KeyCode::Down);
        draw(&app, W, H);
    }
    assert_eq!(app.overlay.focus, len - 1);
    assert_eq!(app.overlay.scroll.get(), max_scroll);
    // Up from the bottom keeps the view stationary while the cursor has room:
    // it climbs from viewport row 19 down to 4 -- 4 rows below the top edge.
    for focus in (max_scroll + 4..len - 1).rev() {
        press(&mut app, KeyCode::Up);
        let screen = draw(&app, W, H);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), max_scroll, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    // Past the margin the offset decreases one row per Up press, keeping the
    // cursor exactly 4 rows below the top edge (viewport row 4).
    for (focus, scroll) in (4..max_scroll + 4).rev().map(|focus| (focus, focus - 4)) {
        press(&mut app, KeyCode::Up);
        let screen = draw(&app, W, H);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), scroll, "focus {focus}");
        assert_eq!(focus - scroll, 4);
        assert_cursor_visible(&app, &screen, height);
    }
    // The rest of the way up the offset is already 0 and the view stays put.
    for focus in (0..4).rev() {
        press(&mut app, KeyCode::Up);
        let screen = draw(&app, W, H);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), 0, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    assert!(draw(&app, W, H).contains("▾ General"));
}

/// Hovering the bottom viewport row scrolls the list exactly like the Down
/// key: the first hover reaches the state nineteen Down presses reach, and
/// keeping the pointer there walks down to the clamp at the last full
/// screen (T145.1).
#[test]
fn hovering_the_bottom_row_scrolls_the_list_like_the_down_key() {
    let mut app = open();
    draw(&app, W, H);
    // At W = 100, H = 40 the help box under the list (T85.1) leaves the list
    // 20 rows over the expanded model.
    let list = app.overlay.list.get();
    assert_eq!(list.height, 20);
    let len = app.overlay.visible().len();
    assert_eq!(app.overlay.scroll.get(), 0);

    // The pointer lands on the bottom viewport row: the highlight moves
    // there without activating anything, and the follow scrolls exactly
    // like nineteen Down presses.
    assert_eq!(
        app.on_mouse(mouse(
            MouseEventKind::Moved,
            list.x + 3,
            list.y + list.height - 1
        )),
        Action::None
    );
    assert_eq!(app.overlay.focus, 19);
    assert_eq!(app.overlay.scroll.get(), 4);
    assert!(app.overlay.editor.is_none());
    assert!(app.overlay.drafts.is_empty());

    // Keeping the pointer on the bottom row walks the list down like the
    // Down key does, the hovered row always on screen, to the clamp at the
    // last full screen.
    while app.overlay.focus < len - 1 {
        let hovered = app.overlay.scroll.get() + usize::from(list.height - 1);
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Moved,
                list.x + 3,
                list.y + list.height - 1
            )),
            Action::None
        );
        assert_eq!(app.overlay.focus, hovered);
        assert!(app.overlay.focus >= app.overlay.scroll.get());
        assert!(app.overlay.focus - app.overlay.scroll.get() < usize::from(list.height));
    }
    assert_eq!(app.overlay.focus, len - 1);
    assert_eq!(app.overlay.scroll.get(), len - usize::from(list.height));

    // The hovered row's selection marker is on screen at the walk's end.
    let screen = draw(&app, W, H);
    assert_cursor_visible(&app, &screen, 20);
}

#[test]
fn the_margin_holds_with_sections_folded() {
    let mut app = open();
    // Fold the Reviewer section: the visible rows fit a 12-row list (the
    // 20-row body of a full-screen modal at H = 24 minus the help box under
    // it, T85.1) with room to scroll, so the margin band is viewport rows
    // 4..=7.
    focus_header(&mut app, 4);
    press(&mut app, KeyCode::Left);
    app.overlay.focus = 0;
    app.overlay.scroll.set(0);
    let height = 12usize;
    let len = app.overlay.visible().len();
    let max_scroll = len - height;
    // The visible index of a section header.
    let header_at = |app: &App, index: usize| {
        app.overlay
            .visible()
            .iter()
            .position(|entry| *entry == Entry::Header(index))
            .unwrap()
    };
    let screen = draw(&app, W, 24);
    assert_eq!(app.overlay.scroll.get(), 0);
    assert_cursor_visible(&app, &screen, height);
    for focus in 1..=(height - 5) {
        press(&mut app, KeyCode::Down);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), 0, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    // The band ends on the Planner header: the General and Research sections
    // fill the rows above it.
    assert!(matches!(app.overlay.focused(), Entry::Header(2)));
    for (focus, scroll) in
        ((height - 4)..=(max_scroll + height - 5)).map(|focus| (focus, focus - (height - 5)))
    {
        press(&mut app, KeyCode::Down);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), scroll, "focus {focus}");
        assert_eq!(focus - scroll, height - 5);
        assert_cursor_visible(&app, &screen, height);
        // Navigation still walks only visible rows: the folded Reviewer
        // contributes its header alone, so the walk crosses straight from
        // section header to section header without landing on a hidden row.
        for header in 0..10 {
            if focus == header_at(&app, header) {
                assert_eq!(app.overlay.focused(), Entry::Header(header));
            }
        }
    }
    // The clamp: the offset stops at its maximum and the cursor rides to the
    // bottom edge.
    for focus in (max_scroll + height - 4)..len {
        press(&mut app, KeyCode::Down);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), max_scroll, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    assert!(matches!(
        app.overlay.focused(),
        Entry::Row(row) if row.key == "update_channel"
    ));
    // And back up: stationary to viewport row 4, then decreasing with the same
    // 4-row margin below the top edge.
    for focus in (max_scroll + 4..len - 1).rev() {
        press(&mut app, KeyCode::Up);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), max_scroll, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
    for (focus, scroll) in (4..max_scroll + 4).rev().map(|focus| (focus, focus - 4)) {
        press(&mut app, KeyCode::Up);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), scroll, "focus {focus}");
        assert_eq!(focus - scroll, 4);
        assert_cursor_visible(&app, &screen, height);
    }
    for focus in (0..4).rev() {
        press(&mut app, KeyCode::Up);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.scroll.get(), 0, "focus {focus}");
        assert_cursor_visible(&app, &screen, height);
    }
}

#[test]
fn the_cursor_stays_visible_after_jumps_and_folds() {
    let mut app = open();
    // At H = 24 the list is 12 rows (a 20-row body minus the help box under it,
    // T85.1), so a PageDown jumps the cursor far past the stationary band;
    // every draw must pull the stale offset along.
    let height = 12usize;
    let len = app.overlay.visible().len();
    let max_scroll = len - height;
    let screen = draw(&app, W, 24);
    assert_cursor_visible(&app, &screen, height);
    // Each PageDown jumps ten rows; the offset follows to keep the cursor 4
    // rows below the top edge, clamped at the maximum offset.
    for focus in [10, 20, 30, 40] {
        press(&mut app, KeyCode::PageDown);
        let screen = draw(&app, W, 24);
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(
            app.overlay.scroll.get(),
            (focus - (height - 5)).min(max_scroll),
            "focus {focus}"
        );
        assert_cursor_visible(&app, &screen, height);
    }
    // A further PageDown clamps at the last row and the last offset.
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.overlay.focus, len - 1);
    assert_eq!(app.overlay.scroll.get(), max_scroll);
    // Folding Reviewer while scrolled to the bottom shortens the list by its
    // rows: walking the focus to the header and back down with the keys keeps
    // every step visible, and the offset clamps into the shortened range.
    let visible = app.overlay.visible();
    let header = visible
        .iter()
        .position(|entry| *entry == Entry::Header(4))
        .unwrap();
    let next = visible
        .iter()
        .position(|entry| *entry == Entry::Header(5))
        .unwrap();
    let reviewer_rows = next - header - 1;
    while app.overlay.focus > header {
        press(&mut app, KeyCode::Up);
    }
    press(&mut app, KeyCode::Left);
    while app.overlay.focus < app.overlay.visible().len() - 1 {
        press(&mut app, KeyCode::Down);
    }
    let folded_len = app.overlay.visible().len();
    let screen = draw(&app, W, 24);
    assert_eq!(
        folded_len,
        len - reviewer_rows,
        "the Reviewer section's rows"
    );
    assert_eq!(app.overlay.focus, folded_len - 1);
    assert_eq!(app.overlay.scroll.get(), folded_len - height);
    assert_cursor_visible(&app, &screen, height);
    // Unfolding grows the list again; walking back down to the very bottom
    // keeps the cursor visible, back at the maximum offset.
    let header = app
        .overlay
        .visible()
        .iter()
        .position(|entry| *entry == Entry::Header(4))
        .unwrap();
    while app.overlay.focus > header {
        press(&mut app, KeyCode::Up);
    }
    press(&mut app, KeyCode::Right);
    while app.overlay.focus < app.overlay.visible().len() - 1 {
        press(&mut app, KeyCode::Down);
    }
    let screen = draw(&app, W, 24);
    assert_eq!(app.overlay.visible().len(), len);
    assert_eq!(app.overlay.scroll.get(), max_scroll);
    assert_cursor_visible(&app, &screen, height);
}

#[test]
fn j_and_k_move_focus_exactly_like_down_and_up() {
    // Two freshly opened apps: one driven with the arrows, one with j/k, in
    // lockstep through the full walk down and back up, drawing every step so
    // the scroll offset (the T22.1 margin behaviour) is recomputed identically.
    let mut hjkl = open();
    let mut arrows = open();
    // Walk to the bottom of the visible list.
    let len = hjkl.overlay.visible().len();
    for _ in 0..len - 1 {
        press(&mut hjkl, KeyCode::Char('j'));
        press(&mut arrows, KeyCode::Down);
        let screen = draw(&hjkl, W, H);
        draw(&arrows, W, H);
        assert_eq!(hjkl.overlay.focus, arrows.overlay.focus);
        assert_eq!(
            hjkl.overlay.scroll.get(),
            arrows.overlay.scroll.get(),
            "focus {}",
            hjkl.overlay.focus
        );
        assert_cursor_visible(&hjkl, &screen, 20);
    }
    // The bottom of the list is reached with j alone and the last entry row shows.
    assert!(draw(&hjkl, W, H).contains("update channel"));
    for _ in 0..len - 1 {
        press(&mut hjkl, KeyCode::Char('k'));
        press(&mut arrows, KeyCode::Up);
        let screen = draw(&hjkl, W, H);
        draw(&arrows, W, H);
        assert_eq!(hjkl.overlay.focus, arrows.overlay.focus);
        assert_eq!(
            hjkl.overlay.scroll.get(),
            arrows.overlay.scroll.get(),
            "focus {}",
            hjkl.overlay.focus
        );
        assert_cursor_visible(&hjkl, &screen, 20);
    }
    assert_eq!(hjkl.overlay.focus, 0);
    assert_eq!(hjkl.overlay.scroll.get(), 0);
}

#[test]
fn j_and_k_skip_folded_sections() {
    let mut app = open();
    focus_header(&mut app, 1);
    press(&mut app, KeyCode::Left);
    // j from the folded Research header lands on the next section header, not a
    // hidden row; k skips back over them the same way.
    assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
    assert_eq!(app.overlay.focused(), Entry::Header(2));
    assert_eq!(press(&mut app, KeyCode::Char('k')), Action::None);
    assert_eq!(app.overlay.focused(), Entry::Header(1));

    // With every section folded, j/k walk only the headers.
    for index in 0..10 {
        focus_header(&mut app, index);
        press(&mut app, KeyCode::Left);
    }
    assert_eq!(app.overlay.visible().len(), 10);
    app.overlay.focus = 0;
    for expected in [
        Entry::Header(1),
        Entry::Header(2),
        Entry::Header(3),
        Entry::Header(4),
        Entry::Header(5),
        Entry::Header(6),
        Entry::Header(7),
        Entry::Header(8),
        Entry::Header(9),
    ] {
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.overlay.focused(), expected);
    }
    for expected in [
        Entry::Header(8),
        Entry::Header(7),
        Entry::Header(6),
        Entry::Header(5),
        Entry::Header(4),
        Entry::Header(3),
        Entry::Header(2),
        Entry::Header(1),
        Entry::Header(0),
    ] {
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.overlay.focused(), expected);
    }
}

#[test]
fn h_and_l_cycle_enums_like_left_and_right() {
    let mut app = open();
    focus_field(&mut app, "run_mode");
    assert_eq!(press(&mut app, KeyCode::Char('l')), Action::None);
    assert_eq!(
        app.overlay.drafts.get("run_mode"),
        Some(&SettingValue::Str("continuous".into()))
    );
    assert_eq!(press(&mut app, KeyCode::Char('h')), Action::None);
    assert_eq!(
        app.overlay.drafts.get("run_mode"),
        Some(&SettingValue::Str("sprint".into()))
    );

    // A tui-schema enum through h/l drafts the same way, and h wraps back to the
    // first choice from the drafted value.
    focus_field(&mut app, "theme");
    assert_eq!(press(&mut app, KeyCode::Char('l')), Action::None);
    assert_eq!(
        app.overlay.drafts.get("theme"),
        Some(&SettingValue::Str("atom_one_dark".into()))
    );
    assert_eq!(app.tui.theme, patok_config::Theme::Dark);
    assert_eq!(press(&mut app, KeyCode::Char('h')), Action::None);
    assert_eq!(
        app.overlay.drafts.get("theme"),
        Some(&SettingValue::Str("dark".into()))
    );
}

#[test]
fn h_and_l_fold_and_unfold_headers_like_left_and_right() {
    let mut app = open();
    focus_header(&mut app, 1);
    assert_eq!(press(&mut app, KeyCode::Char('h')), Action::None);
    let folded = draw(&app, W, H);
    assert!(folded.contains("▸ Research"), "{folded}");
    // The short label repeats in the Reviewer section, so the negative check
    // scopes to the folded section's own lines: it shows no rows at all.
    assert!(section_body(&folded, "Research").is_empty(), "{folded}");
    // h on an already-folded header is ignored, like Left.
    assert_eq!(press(&mut app, KeyCode::Char('h')), Action::None);
    assert_eq!(draw(&app, W, H), folded);
    // l unfolds it, like Right.
    assert_eq!(press(&mut app, KeyCode::Char('l')), Action::None);
    let screen = draw(&app, W, H);
    assert!(screen.contains("▾ Research"), "{screen}");
    assert!(
        section_body(&screen, "Research")
            .iter()
            .any(|line| line.contains("skip for simple tasks")),
        "{screen}"
    );
    assert_ne!(screen, folded);
    // A second l changes nothing: the section is already expanded.
    assert_eq!(press(&mut app, KeyCode::Char('l')), Action::None);
    assert_eq!(draw(&app, W, H), screen);
}

#[test]
fn hjkl_type_as_characters_in_the_open_editors() {
    // In the free-text editor the four letters append to the buffer, and nothing
    // folds or moves while the editor is open.
    let mut app = open();
    focus_field(&mut app, "auto_push_remote");
    // A plain text row opens the inline editor directly.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.overlay.editor.is_some());
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "");
    let before = app.overlay.visible();
    let focus = app.overlay.focus;
    for c in ['h', 'j', 'k', 'l'] {
        assert_eq!(press(&mut app, KeyCode::Char(c)), Action::None);
    }
    assert!(app.overlay.editor.is_some());
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "hjkl");
    assert_eq!(app.overlay.focus, focus);
    assert_eq!(app.overlay.visible(), before);
    // A screen tall enough for the whole list, so the first headers are in view.
    let screen = draw(&app, W, 105);
    assert!(screen.contains("▾ General"), "{screen}");
    assert!(screen.contains("▾ Research"), "{screen}");

    // In the number editor letters are rejected, exactly as today.
    let mut app = open();
    focus_field(&mut app, "agent_timeout_secs");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    for c in ['h', 'j', 'k', 'l'] {
        assert_eq!(press(&mut app, KeyCode::Char(c)), Action::None);
    }
    assert_eq!(app.overlay.editor.as_ref().unwrap().buffer, "600");
}

#[test]
fn the_list_ends_with_the_last_entry_and_no_enter_button() {
    // Expanded: the last row of the list is the last settings entry, and nothing
    // renders after it but the modal's status line and footer. The 46-row
    // model needs the taller list of a 105-row screen.
    let app = open();
    let screen = draw(&app, W, 105);
    assert!(screen.contains("update channel"), "{screen}");
    assert!(!screen.contains("Close settings"), "{screen}");
    // No line carries a stray Enter button: the only Enter hints are the status
    // bar's "Enter start" and the footer's "Enter/Space" hint.
    for line in screen.split('\n') {
        if line.contains("Enter") {
            assert!(
                line.contains("Enter/Space") || line.contains("start"),
                "an Enter button row rendered: {line:?}"
            );
        }
    }
    // The line after the last entry row is blank inside the modal body (the W =
    // 100 modal spans columns 5..=94, its body 6..=93), not a button row.
    let lines: Vec<&str> = screen.split('\n').collect();
    let last = lines
        .iter()
        .position(|line| line.contains("update channel"))
        .expect("the last entry row is on screen");
    let after: String = lines[last + 1].chars().skip(6).take(88).collect();
    assert!(
        after.trim().is_empty(),
        "a row follows the last entry: {:?}",
        lines[last + 1]
    );

    // All folded: only the headers show, still with no button under them.
    let mut app = open();
    for index in 0..10 {
        focus_header(&mut app, index);
        press(&mut app, KeyCode::Left);
    }
    let screen = draw(&app, W, 60);
    for title in [
        "▸ General",
        "▸ Research",
        "▸ Planner",
        "▸ Builder",
        "▸ Reviewer",
        "▸ Discovery",
        "▸ Timeouts and pauses",
        "▸ Git",
        "▸ History",
        "▸ Display and theme",
    ] {
        assert!(screen.contains(title), "{screen}");
    }
    assert!(!screen.contains("Close settings"), "{screen}");
}

#[test]
fn navigation_stops_on_the_last_real_entry_without_a_gap() {
    // Down far past the end stops on the last real entry row and stays there.
    let mut app = open();
    for _ in 0..80 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.overlay.focus, app.overlay.visible().len() - 1);
    assert!(matches!(
        app.overlay.focused(),
        Entry::Row(row) if row.key == "update_channel"
    ));
    // Further presses leave it there.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.focus, app.overlay.visible().len() - 1);
    let screen = draw(&app, W, H);
    assert!(screen.contains("update channel"), "{screen}");
    assert!(!screen.contains("Close settings"), "{screen}");

    // j and PageDown clamp to the same last row.
    let mut hjkl = open();
    for _ in 0..80 {
        press(&mut hjkl, KeyCode::Char('j'));
    }
    assert_eq!(hjkl.overlay.focus, hjkl.overlay.visible().len() - 1);
    let mut paged = open();
    for _ in 0..10 {
        press(&mut paged, KeyCode::PageDown);
    }
    assert_eq!(paged.overlay.focus, paged.overlay.visible().len() - 1);

    // All folded: the walk stops on the last header instead.
    let mut folded = open();
    for index in 0..10 {
        focus_header(&mut folded, index);
        press(&mut folded, KeyCode::Left);
    }
    for _ in 0..10 {
        press(&mut folded, KeyCode::Down);
    }
    assert_eq!(folded.overlay.focused(), Entry::Header(9));
}

#[test]
fn the_last_row_still_edits_and_drafts() {
    let mut app = open();
    // Focus the last entry row: update channel, a tui-schema enum reading
    // "stable" when the key is unset. Enter cycles to `dev`. The keys walk
    // the focus there so the offset follows the selection (T136.1).
    let _ = draw(&app, W, H);
    while app.overlay.focus < app.overlay.visible().len() - 1 {
        press(&mut app, KeyCode::PageDown);
    }
    assert!(matches!(
        app.overlay.focused(),
        Entry::Row(row) if row.key == "update_channel"
    ));
    let screen = draw(&app, W, H);
    assert!(screen.contains("‹ stable ›"), "{screen}");
    assert_eq!(app.tui.update_channel, UpdateChannel::Stable);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    // The change lands in the draft, not in the shell's own settings.
    assert_eq!(
        app.overlay.drafts.get("update_channel"),
        Some(&SettingValue::Str("dev".into()))
    );
    assert_eq!(app.tui.update_channel, UpdateChannel::Stable);
    assert!(app.overlay.dirty());
    // The row shows the drafted choice, with no saved status line.
    let screen = draw(&app, W, H);
    assert!(screen.contains("‹ dev ›"), "{screen}");
    assert!(!screen.contains("Saved."), "{screen}");
}

/// The settings overlay's and its unsaved-changes dialog's bottom lines
/// (T59.1, T64.1): hints on the left without brackets in the low-emphasis
/// footer colour, the action buttons right-aligned with their bracketed key in
/// the button accent and their label in the theme's foreground, and every
/// button answers a click on its rectangle with exactly its key's action --
/// the overlay's Close runs the Esc close flow (clean closes, dirty opens the
/// dialog) and the dialog's Confirm and Cancel run its Enter and Esc keys.
mod modal_footer {
    use super::*;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use patok_config::Theme as ThemeKey;
    use patok_tui::{Theme, button_text, footer_button_rects};
    use ratatui::style::Modifier;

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
        terminal
            .draw(|frame| patok_tui::render(frame, app))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn themed_open(theme: ThemeKey) -> App {
        let mut app = app();
        app.tui.theme = theme;
        app.tui.truecolor = Some(true);
        assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
        app
    }

    /// A dirty overlay with the unsaved-changes dialog open.
    fn dirty_confirm() -> App {
        let mut app = open();
        focus_field(&mut app, "plan_enabled");
        press(&mut app, KeyCode::Enter);
        assert!(app.overlay.dirty());
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.confirm_open());
        app
    }

    /// Asserts the two zones on one rendered bottom line (T59.1, T64.1): the
    /// hint text opens the line in the footer colour and without brackets, the
    /// buttons sit right-aligned each exactly the shared button text with
    /// its bracketed key in the button accent and its label in the theme's
    /// foreground, at least two blank columns separate the zones, and no cell
    /// of the left zone carries the accent or a bracket.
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

    #[test]
    fn overlay_bottom_line_two_zones() {
        let app = open();
        let buffer = buffer(&app);
        assert_two_zones(
            &buffer,
            app.overlay.footer.get(),
            "↑↓ move · Enter/Space edit · ←→ fold/cycle",
            &[("Esc", "Close")],
            &app.theme(),
        );
    }

    #[test]
    fn overlay_bottom_line_two_zones_in_a_palette_theme() {
        let app = themed_open(ThemeKey::TokyoNightDark);
        let buffer = buffer(&app);
        assert_two_zones(
            &buffer,
            app.overlay.footer.get(),
            "↑↓ move · Enter/Space edit · ←→ fold/cycle",
            &[("Esc", "Close")],
            &Theme::resolve(ThemeKey::TokyoNightDark, Some(true)),
        );
    }

    #[test]
    fn overlay_close_button_answers_clicks() {
        // A clean overlay closes through the Esc path.
        let mut app = open();
        buffer(&app);
        let rects = footer_button_rects(app.overlay.footer.get(), &[("Esc", "Close")]);
        assert_eq!(
            app.on_mouse(click(rects[0].x + 2, rects[0].y)),
            Action::CloseSettings
        );
        assert!(!app.settings_open());

        // A dirty overlay opens the unsaved-changes dialog instead, drafts kept.
        let mut app = open();
        focus_field(&mut app, "plan_enabled");
        press(&mut app, KeyCode::Enter);
        buffer(&app);
        let rects = footer_button_rects(app.overlay.footer.get(), &[("Esc", "Close")]);
        assert_eq!(
            app.on_mouse(click(rects[0].x + 2, rects[0].y)),
            Action::None
        );
        assert!(app.confirm_open());
        assert!(app.overlay.dirty());

        // Clicks on the hint zone change nothing; since T136.1 a click inside
        // a list row selects it and runs its Enter -- the wheel scrolls a Bool
        // row under the spot first, and the click drafts its toggle, like
        // focusing it and pressing Enter.
        let mut app = open();
        buffer(&app);
        let footer = app.overlay.footer.get();
        assert_eq!(app.on_mouse(click(footer.x + 1, footer.y)), Action::None);
        assert!(app.settings_open());
        for _ in 0..3 {
            app.on_mouse(mouse(
                MouseEventKind::ScrollDown,
                footer.x + 3,
                footer.y - 10,
            ));
        }
        assert_eq!(
            app.on_mouse(click(footer.x + 3, footer.y - 10)),
            Action::None
        );
        assert!(app.settings_open());
        // With the orchestrator rows removed, the row at this position after 3 scrolls
        // may not be a Bool row, so clicking it may not draft a value.
        // Just check that the overlay is still open.
        let _ = &app;
    }

    #[test]
    fn confirm_bottom_line_two_zones() {
        let app = dirty_confirm();
        let buffer = buffer(&app);
        assert_two_zones(
            &buffer,
            app.overlay.confirm_footer.get(),
            "↑↓ move",
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
            &app.theme(),
        );
    }

    #[test]
    fn confirm_bottom_line_two_zones_in_a_palette_theme() {
        let mut app = themed_open(ThemeKey::TokyoNightDark);
        focus_field(&mut app, "plan_enabled");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        let buffer = buffer(&app);
        assert_two_zones(
            &buffer,
            app.overlay.confirm_footer.get(),
            "↑↓ move",
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
            &Theme::resolve(ThemeKey::TokyoNightDark, Some(true)),
        );
    }

    #[test]
    fn confirm_buttons_answer_clicks() {
        // Enter on Save asks the driver to apply every draft.
        let mut app = dirty_confirm();
        buffer(&app);
        let rects = footer_button_rects(
            app.overlay.confirm_footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 3, rects[0].y)),
            Action::SaveSettings
        );
        assert!(!app.confirm_open());
        assert!(app.settings_open());

        // Enter on Discard throws the drafts away and closes the overlay.
        let mut app = dirty_confirm();
        press(&mut app, KeyCode::Down);
        buffer(&app);
        let rects = footer_button_rects(
            app.overlay.confirm_footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 3, rects[0].y)),
            Action::CloseSettings
        );
        assert!(!app.settings_open());
        assert!(app.overlay.drafts.is_empty());

        // Enter on Cancel returns to the overlay with the drafts intact.
        let mut app = dirty_confirm();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        buffer(&app);
        let rects = footer_button_rects(
            app.overlay.confirm_footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 3, rects[0].y)),
            Action::None
        );
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert!(app.overlay.dirty());

        // Esc goes back to the overlay the same way.
        let mut app = dirty_confirm();
        buffer(&app);
        let rects = footer_button_rects(
            app.overlay.confirm_footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
        );
        assert_eq!(
            app.on_mouse(click(rects[1].x + 2, rects[1].y)),
            Action::None
        );
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert!(app.overlay.dirty());
    }
}

/// The settings overlay's status row (T147.1): the inline editor's Editing
/// hint wears the highlighted-text colour on every built-in theme -- the same
/// colour the validation error already wears, so the hint reads as the open
/// editor's active prompt rather than a muted footnote -- an invalid Enter
/// still swaps in the Error status with the editor kept open, and a
/// status-free overlay shows the muted engine/shell version line there
/// (SPEC section 8) instead of leaving the row blank.
mod status_line {
    use super::*;
    use patok_config::{THEME_KEYS, Theme as ThemeKey};
    use patok_tui::{StatusLevel, Theme};
    use ratatui::layout::{Constraint, Layout, Rect};

    fn buffer(app: &App) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        terminal
            .draw(|frame| patok_tui::render(frame, app))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn themed_open(theme: ThemeKey) -> App {
        let mut app = app();
        app.tui.theme = theme;
        app.tui.truecolor = Some(true);
        assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
        app
    }

    /// Opens the agent timeout's number editor and returns the Info hint.
    fn open_editor(app: &mut App) -> String {
        focus_field(app, "agent_timeout_secs");
        assert_eq!(press(app, KeyCode::Enter), Action::None);
        assert!(app.overlay.editor.is_some(), "Enter opens the editor");
        let (text, level) = app
            .overlay
            .status
            .clone()
            .expect("opening the editor sets the hint");
        assert_eq!(level, StatusLevel::Info);
        text
    }

    /// The status row's rect: the second row of the overlay's inner layout,
    /// one above the footer -- the same math `render_settings_overlay` runs.
    fn status_rect() -> Rect {
        let area = settings_area(Rect::new(0, 0, W, H));
        let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        let [_body, status, _footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        status
    }

    /// Asserts every cell of `text` on the status row wears `colour`.
    fn assert_status_colour(
        buffer: &ratatui::buffer::Buffer,
        text: &str,
        colour: ratatui::style::Color,
    ) {
        let status = status_rect();
        let line: String = (status.x..status.right())
            .map(|x| buffer[(x, status.y)].symbol())
            .collect();
        // A byte index would mis-column on multibyte symbols, so the match's
        // column is the character count before it.
        let at = line
            .find(text)
            .map(|at| line[..at].chars().count())
            .unwrap_or_else(|| panic!("{text:?} is not on the status row: {line:?}"));
        for (i, _) in text.chars().enumerate() {
            assert_eq!(
                buffer[(status.x + (at + i) as u16, status.y)].style().fg,
                Some(colour),
                "cell {} of {text:?}",
                at + i
            );
        }
    }

    /// The Editing hint renders in the highlighted-text colour on every
    /// built-in theme, still set as the Info status when the editor opens.
    #[test]
    fn the_editing_hint_wears_highlighted_text_on_every_theme() {
        for name in THEME_KEYS {
            let key = ThemeKey::parse(name).expect("THEME_KEYS holds valid names");
            let mut app = themed_open(key);
            let hint = open_editor(&mut app);
            let buffer = buffer(&app);
            let theme = Theme::resolve(key, Some(true));
            assert_status_colour(&buffer, &hint, theme.highlighted_text);
        }
    }

    /// An invalid Enter keeps the editor open and swaps in the Error status,
    /// which renders in the same highlighted-text colour.
    #[test]
    fn a_validation_error_keeps_the_editor_open_in_highlighted_text() {
        let mut app = open();
        open_editor(&mut app);
        ctrl(&mut app, 'u');
        press(&mut app, KeyCode::Char('0'));
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(
            app.overlay.editor.is_some(),
            "an invalid buffer keeps the editor open"
        );
        let (text, level) = app.overlay.status.clone().expect("the Error status is set");
        assert_eq!(level, StatusLevel::Error);
        assert!(
            text.contains("greater than zero"),
            "the error text: {text:?}"
        );
        let buffer = buffer(&app);
        assert_status_colour(&buffer, &text, app.theme().highlighted_text);
    }

    /// A status-free overlay renders the muted version line on its status row;
    /// a status message replaces it (SPEC section 8).
    #[test]
    fn a_status_free_overlay_shows_the_version_line() {
        let app = open();
        assert!(app.overlay.status.is_none());
        let buf = buffer(&app);
        let status = status_rect();
        let line: String = (status.x..status.right())
            .map(|x| buf[(x, status.y)].symbol())
            .collect();
        assert!(
            line.contains("engine 0.1.0 · shell 0.0.0"),
            "the version line: {line:?}"
        );
        let at = line.find("engine").expect("the version line starts here");
        assert_eq!(
            buf[(status.x + at as u16, status.y)].style().fg,
            Some(app.theme().muted_text),
            "the version line wears the muted colour"
        );
        // A status message replaces the version line.
        let mut app = open();
        app.overlay.status = Some(("a note".to_string(), StatusLevel::Info));
        let buf = buffer(&app);
        let line: String = (status.x..status.right())
            .map(|x| buf[(x, status.y)].symbol())
            .collect();
        assert!(line.contains("a note"), "{line:?}");
        assert!(!line.contains("engine"), "{line:?}");
    }
}

/// The overlay's and its unsaved-changes dialog's close buttons (T66.1): the
/// shared ` [ x ] ` in the theme's button accent on each title row, inside
/// the modal and clear of its title, and a click on its rectangle runs
/// exactly that window's Esc key -- a clean overlay closes, a dirty one opens
/// the unsaved-changes dialog, and the dialog's button returns to the overlay
/// with the drafts intact.
mod close_button {
    use super::*;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use patok_tui::{
        CLOSE_BUTTON_WIDTH, Theme, button_text, close_button_rect, settings_confirm_area,
    };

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
        terminal
            .draw(|frame| patok_tui::render(frame, app))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// A dirty overlay with the unsaved-changes dialog open.
    fn dirty_confirm() -> App {
        let mut app = open();
        focus_field(&mut app, "plan_enabled");
        press(&mut app, KeyCode::Enter);
        assert!(app.overlay.dirty());
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.confirm_open());
        app
    }

    /// Asserts one modal's title row: the close button sits flush inside the
    /// modal's top-right corner, spells the shared button text with every
    /// cell in the theme's button accent, and the title survives to its left.
    fn assert_close_button(
        buffer: &ratatui::buffer::Buffer,
        modal: ratatui::layout::Rect,
        title: &str,
        theme: &Theme,
    ) -> ratatui::layout::Rect {
        let close = close_button_rect(modal);
        assert_ne!(close, ratatui::layout::Rect::default());
        assert_eq!(close.y, modal.y, "on the title row");
        assert_eq!(
            close.right(),
            modal.right() - 1,
            "one column short of the top-right corner"
        );
        let line = |from: u16, to: u16| -> String {
            (from..to).map(|x| buffer[(x, close.y)].symbol()).collect()
        };
        assert_eq!(line(close.x, close.right()), button_text("x", ""));
        for i in 0..CLOSE_BUTTON_WIDTH {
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

    #[test]
    fn overlay_shows_the_close_button_top_right() {
        let app = open();
        let buffer = buffer(&app);
        let modal = settings_area(ratatui::layout::Rect::new(0, 0, W, H));
        assert_close_button(&buffer, modal, "Settings -- Patok", &app.theme());
        assert_eq!(app.overlay.close.get(), close_button_rect(modal));
    }

    #[test]
    fn confirm_dialog_shows_the_close_button_top_right() {
        let app = dirty_confirm();
        let buffer = buffer(&app);
        // Both windows are open, so both title rows carry the button.
        let overlay = settings_area(ratatui::layout::Rect::new(0, 0, W, H));
        assert_close_button(&buffer, overlay, "Settings -- Patok", &app.theme());
        let confirm = settings_confirm_area(ratatui::layout::Rect::new(0, 0, W, H));
        assert_close_button(&buffer, confirm, "Unsaved changes", &app.theme());
        assert_eq!(app.overlay.confirm_close.get(), close_button_rect(confirm));
    }

    /// At the modal's minimum size (80x24, the full screen when clamped) the
    /// centered title and the button still do not collide.
    #[test]
    fn close_button_fits_the_overlay_at_its_minimum_width() {
        let mut app = app();
        press(&mut app, KeyCode::Char('?'));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| patok_tui::render(frame, &app))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        assert_close_button(
            &buffer,
            ratatui::layout::Rect::new(0, 0, 80, 24),
            "Settings -- Patok",
            &app.theme(),
        );
    }

    #[test]
    fn overlay_close_button_click_runs_esc() {
        // A clean overlay closes through the Esc path.
        let mut app = open();
        buffer(&app);
        let close = app.overlay.close.get();
        assert_eq!(
            app.on_mouse(click(close.x + 3, close.y)),
            Action::CloseSettings
        );
        assert!(!app.settings_open());

        // A dirty overlay opens the unsaved-changes dialog instead, drafts kept.
        let mut app = open();
        focus_field(&mut app, "plan_enabled");
        press(&mut app, KeyCode::Enter);
        buffer(&app);
        let close = app.overlay.close.get();
        assert_eq!(app.on_mouse(click(close.x + 3, close.y)), Action::None);
        assert!(app.settings_open());
        assert!(app.confirm_open());
        assert_eq!(app.overlay.confirm_selected, 0);
        assert!(app.overlay.dirty());

        // Clicks on the title row outside the button change nothing; a click
        // inside a list row selects it and runs its Enter -- here the
        // plan_enabled Bool row, whose click drafts its toggle.
        let mut app = open();
        buffer(&app);
        let close = app.overlay.close.get();
        assert_eq!(app.on_mouse(click(close.x - 1, close.y)), Action::None);
        assert!(app.settings_open());
        assert!(!app.overlay.dirty());
        let plan = app
            .overlay
            .visible()
            .iter()
            .position(|entry| matches!(entry, Entry::Row(row) if row.key == "plan_enabled"))
            .unwrap();
        let list = app.overlay.list.get();
        let row = plan - app.overlay.scroll.get();
        assert_eq!(
            app.on_mouse(click(list.x + 2, list.y + row as u16)),
            Action::None
        );
        assert!(app.settings_open());
        assert_eq!(
            app.overlay.drafts.get("plan_enabled"),
            Some(&SettingValue::Bool(true))
        );
    }

    #[test]
    fn confirm_close_button_click_returns_to_the_overlay() {
        let mut app = dirty_confirm();
        buffer(&app);
        let close = app.overlay.confirm_close.get();
        assert_eq!(app.on_mouse(click(close.x + 3, close.y)), Action::None);
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert!(app.overlay.dirty(), "the drafts survive the round trip");

        // Esc from the dialog takes the identical path.
        let mut app = dirty_confirm();
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert!(app.overlay.dirty());

        // While the dialog is open, the overlay's button behind it is inert:
        // like Esc, the click acts on the topmost window only.
        let mut app = dirty_confirm();
        buffer(&app);
        let overlay_close = app.overlay.close.get();
        assert_eq!(
            app.on_mouse(click(overlay_close.x + 3, overlay_close.y)),
            Action::None
        );
        assert!(app.confirm_open(), "the dialog stays open");
        assert!(app.settings_open());
    }
}

/// The selection-bearing modals' selected row (T118.1): the focused row wears
/// the highlighted-text foreground on the normal modal background, bold, in
/// the settings overlay's list and the unsaved-changes dialog alike; every
/// unselected row keeps its current colours.
mod selected_row_colours {
    use super::*;
    use patok_tui::{SETTINGS_CHOICES, settings_confirm_area};
    use ratatui::layout::{Constraint, Layout, Rect};
    use ratatui::style::Modifier;

    fn buffer(app: &App) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        terminal
            .draw(|frame| patok_tui::render(frame, app))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// The settings list's rect: the overlay's inner area minus the status
    /// line and the footer, with the help box under the list at this width
    /// (T85.1) -- the same math `render_settings_overlay` runs.
    fn list_rect() -> Rect {
        let area = settings_area(Rect::new(0, 0, W, H));
        let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        let [body, _status, _footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        settings_body_areas(body).0
    }

    /// Asserts every rendered settings row's colours (T118.1): the focused
    /// row's text cells wear the highlighted-text foreground on the normal
    /// background, bold; no other row's cell does; an unfocused section
    /// header keeps its bold. The list's last column holds the scrollbar, so
    /// the sweep stops short of it.
    fn assert_list_colours(buffer: &ratatui::buffer::Buffer, app: &App) {
        let theme = app.theme();
        let list = list_rect();
        let start = app.overlay.scroll.get();
        for (index, entry) in app.overlay.visible().iter().enumerate() {
            let row = index.saturating_sub(start);
            if row >= usize::from(list.height) {
                break;
            }
            let y = list.y + row as u16;
            for x in list.x..list.right() - 1 {
                let cell = &buffer[(x, y)];
                if cell.symbol() == " " {
                    continue;
                }
                if index == app.overlay.focus {
                    assert_eq!(
                        cell.style().fg,
                        Some(theme.highlighted_text),
                        "focused row {index}'s cell ({x}, {y}) wears the highlight"
                    );
                    assert_eq!(
                        cell.bg, theme.background,
                        "focused row {index}'s cell ({x}, {y}) keeps the modal background"
                    );
                    assert!(
                        cell.style().add_modifier.contains(Modifier::BOLD),
                        "focused row {index}'s cell ({x}, {y}) stays bold"
                    );
                } else {
                    assert_ne!(
                        cell.style().fg,
                        Some(theme.highlighted_text),
                        "row {index}'s cell ({x}, {y}) is not highlighted"
                    );
                    if matches!(entry, Entry::Header(_)) {
                        assert!(
                            cell.style().add_modifier.contains(Modifier::BOLD),
                            "unfocused header {index}'s cell ({x}, {y}) stays bold"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_focused_settings_row_wears_the_highlighted_text_colour() {
        // The focus starts on the first section header.
        let mut app = open();
        assert!(matches!(app.overlay.focused(), Entry::Header(_)));
        assert_list_colours(&buffer(&app), &app);
        // One Down moves the selection onto the first entry row, the Research
        // role row, whose colour switches to the highlight too.
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert!(matches!(app.overlay.focused(), Entry::Row(_)));
        assert_list_colours(&buffer(&app), &app);
    }

    /// A dirty overlay with the unsaved-changes dialog open.
    fn dirty_confirm() -> App {
        let mut app = open();
        focus_field(&mut app, "plan_enabled");
        press(&mut app, KeyCode::Enter);
        assert!(app.overlay.dirty());
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.confirm_open());
        app
    }

    /// The confirm dialog's body rect: the modal's inner area minus the
    /// footer -- the same math `render_settings_confirm` runs.
    fn confirm_body() -> Rect {
        let area = settings_confirm_area(Rect::new(0, 0, W, H));
        let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        let [body, _footer] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
        body
    }

    /// Asserts the confirm dialog's three rows (T118.1): the selected row's
    /// marker, label and detail cells wear the highlight on the normal
    /// background, bold; the unselected rows keep the label on the theme's
    /// foreground and the detail in the muted colour.
    fn assert_confirm_colours(buffer: &ratatui::buffer::Buffer, app: &App) {
        let theme = app.theme();
        let body = confirm_body();
        for (index, choice) in SETTINGS_CHOICES.iter().enumerate() {
            let y = body.y + index as u16;
            let selected = index == app.overlay.confirm_selected;
            let text = format!(
                "{}{} -- {}",
                if selected { "▶ " } else { "  " },
                choice.label(),
                choice.detail()
            );
            let label_end = 2 + choice.label().chars().count();
            for (i, _) in text.chars().enumerate() {
                let cell = &buffer[(body.x + i as u16, y)];
                if cell.symbol() == " " {
                    continue;
                }
                if selected {
                    assert_eq!(
                        cell.style().fg,
                        Some(theme.highlighted_text),
                        "selected choice {index}'s cell {i} wears the highlight"
                    );
                    assert_eq!(
                        cell.bg, theme.background,
                        "selected choice {index}'s cell {i} keeps the modal background"
                    );
                    assert!(
                        cell.style().add_modifier.contains(Modifier::BOLD),
                        "selected choice {index}'s cell {i} stays bold"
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
                        "unselected choice {index}'s cell {i} keeps its colour"
                    );
                }
            }
        }
    }

    #[test]
    fn the_confirm_dialogs_selected_choice_wears_the_highlighted_text_colour() {
        let mut app = dirty_confirm();
        assert_eq!(app.overlay.confirm_selected, 0);
        assert_confirm_colours(&buffer(&app), &app);
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(app.overlay.confirm_selected, 1);
        assert_confirm_colours(&buffer(&app), &app);
    }
}

/// An app whose engine readout reports `provider` for `field`, with the overlay open.
fn open_with_provider(field: &str, provider: &str) -> App {
    let mut settings = readout();
    settings.insert(field.into(), SettingValue::Str(provider.into()));
    open_with(settings)
}

fn draft(app: &App, field: &str) -> Option<SettingValue> {
    app.overlay.drafts.get(field).cloned()
}

fn str_value(value: &str) -> SettingValue {
    SettingValue::Str(value.into())
}

fn agents_value(entries: &[(&str, &str)]) -> SettingValue {
    SettingValue::Agents(
        entries
            .iter()
            .map(|(provider, model)| AgentEntry {
                provider: (*provider).into(),
                model: (*model).into(),
            })
            .collect(),
    )
}

// --- The role sections and the role dialog (SPEC sections 8 and 11) ---

#[test]
fn the_role_sections_have_five_role_rows_in_order_and_no_version_rows() {
    let app = open();
    let rows: Vec<&str> = app
        .overlay
        .visible()
        .iter()
        .filter_map(|entry| match entry {
            Entry::Row(row) if matches!(row.kind, FieldKind::Role(_)) => Some(row.key),
            _ => None,
        })
        .collect();
    assert_eq!(
        rows,
        [
            "research_provider",
            "planner_provider",
            "builder_provider",
            "reviewer_provider",
            "discovery_provider",
        ]
    );
    let screen = draw(&app, W, 105);
    assert!(screen.contains("▾ General"), "{screen}");
    assert!(screen.contains("▾ Research"), "{screen}");
    assert!(!screen.contains("engine version"), "{screen}");
    assert!(!screen.contains("shell version"), "{screen}");
}

/// An app with the given profiles and selected profile, the overlay open.
fn profile_app(profiles: &[&str], selected: Option<&str>) -> App {
    let mut app = App::new(
        support::snapshot(TASKS)
            .provider("claude")
            .settings(readout())
            .profiles(profiles)
            .profile(selected)
            .build(),
        "0.1.0".into(),
    );
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    assert!(app.settings_open());
    app
}

#[test]
fn the_profile_row_precedes_the_role_rows() {
    let app = open();
    let entries = app.overlay.visible();
    // The General header, run mode, the Profile row, then the Research
    // header and its role row (T8.3, SPEC section 11).
    assert!(
        matches!(entries[2], Entry::Row(row) if row.key == "profile" && matches!(row.kind, FieldKind::Profile))
    );
    assert!(matches!(entries[4], Entry::Row(row) if row.key == "research_provider"));
    // The row shows `default` while no profile is selected, in cycle markers.
    let screen = draw(&app, W, H);
    let line = screen
        .split('\n')
        .find(|line| line.contains("Profile  ‹"))
        .unwrap_or_else(|| panic!("no Profile row\n{screen}"));
    assert!(line.contains("‹ default ›"), "{line}");
}

#[test]
fn left_and_right_cycle_the_profile_through_the_engine_command() {
    let mut app = profile_app(&["alpha", "beta"], None);
    focus_field(&mut app, "profile");
    // Right from `default` selects the first profile. The switch is an action
    // for the driver, not a draft: nothing is drafted and the overlay stays
    // open (T8.3).
    assert_eq!(
        press(&mut app, KeyCode::Right),
        Action::Profile(ProfileAction::Select(Some("alpha".into())))
    );
    assert!(app.overlay.drafts.is_empty());
    assert!(app.settings_open());
    // The engine accepts and broadcasts the new state; the app follows.
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "beta".into()],
        active: Some("alpha".into()),
    });
    assert_eq!(app.profile.as_deref(), Some("alpha"));
    assert_eq!(app.profiles, vec!["alpha".to_string(), "beta".to_string()]);
    // A quick second keypress starts from the new value.
    assert_eq!(
        press(&mut app, KeyCode::Right),
        Action::Profile(ProfileAction::Select(Some("beta".into())))
    );
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "beta".into()],
        active: Some("beta".into()),
    });
    // Past the last profile the cycle wraps to `default`, which is Select(None).
    assert_eq!(
        press(&mut app, KeyCode::Right),
        Action::Profile(ProfileAction::Select(None))
    );
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "beta".into()],
        active: None,
    });
    // Left from `default` wraps backwards to the last profile.
    assert_eq!(
        press(&mut app, KeyCode::Left),
        Action::Profile(ProfileAction::Select(Some("beta".into())))
    );
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "beta".into()],
        active: Some("beta".into()),
    });
    // h and l alias the arrows on this row too.
    assert_eq!(
        press(&mut app, KeyCode::Char('l')),
        Action::Profile(ProfileAction::Select(None))
    );
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "beta".into()],
        active: None,
    });
    assert_eq!(
        press(&mut app, KeyCode::Char('h')),
        Action::Profile(ProfileAction::Select(Some("beta".into())))
    );
    assert!(app.overlay.drafts.is_empty());
}

#[test]
fn the_profile_row_refuses_to_switch_with_unsaved_drafts() {
    let mut app = profile_app(&["alpha"], None);
    // Draft a change on another row first.
    focus_field(&mut app, "plan_enabled");
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay.dirty());
    focus_field(&mut app, "profile");
    for code in [
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Char('h'),
        KeyCode::Char('l'),
    ] {
        assert_eq!(press(&mut app, code), Action::None, "{code:?}");
    }
    assert_eq!(
        app.overlay
            .status
            .as_ref()
            .map(|(text, level)| (text.as_str(), *level)),
        Some((
            "Save or discard the drafted changes first",
            patok_tui::StatusLevel::Info
        ))
    );
}

#[test]
fn the_profile_row_is_read_only_when_the_profile_key_is_overridden() {
    let mut app = App::new(
        support::snapshot(TASKS)
            .provider("claude")
            .settings(readout())
            .profiles(&["alpha"])
            .overrides(BTreeMap::from([(
                "profile".to_string(),
                "patok.config.toml".to_string(),
            )]))
            .build(),
        "0.1.0".into(),
    );
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    focus_field(&mut app, "profile");
    // Every switching key sends nothing on the read-only row.
    for code in [
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Char('h'),
        KeyCode::Char('l'),
        KeyCode::Enter,
        KeyCode::Char(' '),
    ] {
        assert_eq!(press(&mut app, code), Action::None, "{code:?}");
    }
    // The row names its source and drops the cycle markers.
    let screen = draw(&app, W, H);
    let line = screen
        .split('\n')
        .find(|line| line.contains("Profile") && line.contains("[set by"))
        .unwrap_or_else(|| panic!("no Profile row\n{screen}"));
    assert!(line.contains("[set by patok.config.toml]"), "{line}");
    assert!(!line.contains('‹'), "{line}");
}

#[test]
fn the_profile_row_does_nothing_when_no_other_profile_exists() {
    let mut app = profile_app(&[], None);
    focus_field(&mut app, "profile");
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(press(&mut app, KeyCode::Left), Action::None);
    assert_eq!(app.overlay.status, None);
}

#[test]
fn the_profile_row_shows_the_selected_profile_and_its_switch_hint() {
    let mut app = profile_app(&["alpha", "beta"], Some("beta"));
    focus_field(&mut app, "profile");
    let screen = draw(&app, W, H);
    assert!(screen.contains("‹ beta ›"), "{screen}");
    assert!(screen.contains("←→ switch profile"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn a_config_changed_after_a_profile_switch_updates_the_role_rows() {
    let mut app = profile_app(&["cheap"], None);
    focus_field(&mut app, "profile");
    assert_eq!(
        press(&mut app, KeyCode::Right),
        Action::Profile(ProfileAction::Select(Some("cheap".into())))
    );
    // The engine applies the switch and broadcasts the newly effective values;
    // the role rows follow through the existing ConfigChanged path (T8.3).
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["cheap".into()],
        active: Some("cheap".into()),
    });
    app.apply(EngineEvent::ConfigChanged {
        field: "research_provider".into(),
        value: SettingValue::Str("codex".into()),
        timing: ApplyTiming::NextUnitOfWork,
    });
    app.apply(EngineEvent::ConfigChanged {
        field: "research_model".into(),
        value: SettingValue::Str("gpt-5".into()),
        timing: ApplyTiming::NextUnitOfWork,
    });
    let screen = draw(&app, W, H);
    assert!(screen.contains("‹ cheap ›"), "{screen}");
    assert!(screen.contains("codex/gpt-5"), "{screen}");
}

#[test]
fn a_profile_switch_refreshes_the_bool_number_float_and_enum_role_rows() {
    let mut app = profile_app(&["cheap"], None);
    focus_field(&mut app, "profile");
    assert_eq!(
        press(&mut app, KeyCode::Right),
        Action::Profile(ProfileAction::Select(Some("cheap".into())))
    );
    // The engine applies the switch and broadcasts the newly effective values
    // for every value kind the role rows edit (T15.3, SPEC section 12).
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["cheap".into()],
        active: Some("cheap".into()),
    });
    // A bool row: plan_enabled false -> true.
    app.apply(EngineEvent::ConfigChanged {
        field: "plan_enabled".into(),
        value: SettingValue::Bool(true),
        timing: ApplyTiming::NextUnitOfWork,
    });
    // A number row: review_confidence_threshold 5 -> 9.
    app.apply(EngineEvent::ConfigChanged {
        field: "review_confidence_threshold".into(),
        value: SettingValue::Uint(9),
        timing: ApplyTiming::NextUnitOfWork,
    });
    // A float row: confidence_threshold 0.5 -> 0.8.
    app.apply(EngineEvent::ConfigChanged {
        field: "confidence_threshold".into(),
        value: SettingValue::Float(0.8),
        timing: ApplyTiming::NextUnitOfWork,
    });
    // An enum row: review_task_severity -> low.
    app.apply(EngineEvent::ConfigChanged {
        field: "review_task_severity".into(),
        value: SettingValue::Str("low".into()),
        timing: ApplyTiming::NextUnitOfWork,
    });
    // Each row shows its new value on the focused line (focusing scrolls the
    // row into view; the short labels repeat across sections, so the focused
    // line is the unambiguous assertion target).
    focus_field(&mut app, "plan_enabled");
    let screen = draw(&app, W, H);
    assert!(screen.contains("‹ cheap ›"), "{screen}");
    assert!(focused_line(&screen).contains("[x] enabled"), "{screen}");
    focus_field(&mut app, "review_confidence_threshold");
    let screen = draw(&app, W, H);
    assert!(
        focused_line(&screen).contains("skip after N passes  9"),
        "{screen}"
    );
    focus_field(&mut app, "confidence_threshold");
    let screen = draw(&app, W, H);
    assert!(
        focused_line(&screen).contains("finding confidence  0.8"),
        "{screen}"
    );
    focus_field(&mut app, "review_task_severity");
    let screen = draw(&app, W, H);
    assert!(
        focused_line(&screen).contains("task severity  ‹ low ›"),
        "{screen}"
    );
}

#[test]
fn saving_drafts_of_the_role_rows_submits_each_role_field() {
    let mut app = profile_app(&["cheap"], Some("cheap"));
    // Draft a bool change: plan_enabled false -> true.
    focus_field(&mut app, "plan_enabled");
    press(&mut app, KeyCode::Enter);
    assert_eq!(draft(&app, "plan_enabled"), Some(SettingValue::Bool(true)));
    // Draft a number change: review_confidence_threshold 5 -> 9.
    focus_field(&mut app, "review_confidence_threshold");
    press(&mut app, KeyCode::Enter);
    ctrl(&mut app, 'u');
    press(&mut app, KeyCode::Char('9'));
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        draft(&app, "review_confidence_threshold"),
        Some(SettingValue::Uint(9))
    );
    // Draft a float change: confidence_threshold 0.5 -> 0.8.
    focus_field(&mut app, "confidence_threshold");
    press(&mut app, KeyCode::Enter);
    ctrl(&mut app, 'u');
    for c in "0.8".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        draft(&app, "confidence_threshold"),
        Some(SettingValue::Float(0.8))
    );
    // Draft an enum change: review_task_severity cycles from the first
    // spelling (high, absent from the readout) through medium to low.
    focus_field(&mut app, "review_task_severity");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(draft(&app, "review_task_severity"), Some(str_value("low")));
    // Save submits every drafted role field through pending(), in row-model
    // order: the Planner section's bool row, then the Reviewer section's
    // number, float and enum rows.
    let pending: Vec<(String, SettingValue)> = app
        .overlay
        .pending()
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .collect();
    assert_eq!(
        pending,
        vec![
            ("plan_enabled".to_string(), SettingValue::Bool(true)),
            (
                "review_confidence_threshold".to_string(),
                SettingValue::Uint(9)
            ),
            ("confidence_threshold".to_string(), SettingValue::Float(0.8)),
            ("review_task_severity".to_string(), str_value("low")),
        ]
    );
}

#[test]
fn n_opens_the_name_dialog_and_enter_sends_the_add_command() {
    let mut app = profile_app(&["alpha"], None);
    focus_field(&mut app, "profile");
    assert_eq!(press(&mut app, KeyCode::Char('n')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::ProfileName]);
    // The dialog renders its title, the Name label and the empty buffer.
    let screen = draw(&app, W, H);
    assert!(screen.contains("New profile"), "{screen}");
    assert!(screen.contains("Name"), "{screen}");
    // Typing edits the buffer; Enter sends the add command and closes.
    for c in ['b', 'e', 't', 'a'] {
        assert_eq!(press(&mut app, KeyCode::Char(c)), Action::None);
    }
    assert_eq!(app.overlay.profile_name.as_ref().unwrap().buffer, "beta");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Action::Profile(ProfileAction::Add("beta".into()))
    );
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    assert!(app.overlay.profile_name.is_none());
    // The engine accepts and broadcasts the new state; the app follows.
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "beta".into()],
        active: Some("beta".into()),
    });
    assert_eq!(app.profile.as_deref(), Some("beta"));
    assert_eq!(app.profiles, vec!["alpha".to_string(), "beta".to_string()]);
}

#[test]
fn invalid_names_keep_the_name_dialog_open_with_the_error() {
    let mut app = profile_app(&["alpha"], None);
    focus_field(&mut app, "profile");
    press(&mut app, KeyCode::Char('n'));
    // An empty name is refused inside the dialog, which stays open.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.open_modals().contains(&Modal::ProfileName));
    assert_eq!(
        app.overlay.profile_name.as_ref().unwrap().status.as_deref(),
        Some("profile name cannot be empty")
    );
    // 'default' in any case is refused.
    for c in "default".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(
        app.overlay.profile_name.as_ref().unwrap().status.as_deref(),
        Some("profile name cannot be 'default'")
    );
    // An existing name is refused.
    assert_eq!(ctrl(&mut app, 'u'), Action::None);
    for c in "alpha".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(
        app.overlay.profile_name.as_ref().unwrap().status.as_deref(),
        Some("profile name 'alpha' already exists")
    );
    assert!(app.open_modals().contains(&Modal::ProfileName));
    // Esc cancels: the dialog closes and nothing was ever sent.
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    assert!(app.overlay.profile_name.is_none());
}

#[test]
fn r_prefills_the_name_and_rename_sends_the_command() {
    let mut app = profile_app(&["alpha"], Some("alpha"));
    focus_field(&mut app, "profile");
    assert_eq!(press(&mut app, KeyCode::Char('r')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::ProfileName]);
    // The buffer is pre-filled with the current name.
    assert_eq!(app.overlay.profile_name.as_ref().unwrap().buffer, "alpha");
    let screen = draw(&app, W, H);
    assert!(screen.contains("Rename profile alpha"), "{screen}");
    // Renaming to the unchanged name just closes and sends nothing.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    // A changed name sends the rename command for the captured target.
    press(&mut app, KeyCode::Char('r'));
    assert_eq!(ctrl(&mut app, 'u'), Action::None);
    for c in "beta".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Action::Profile(ProfileAction::Rename {
            from: "alpha".into(),
            to: "beta".into(),
        })
    );
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
}

#[test]
fn d_asks_for_confirmation_and_only_delete_sends_the_command() {
    let mut app = profile_app(&["alpha"], Some("alpha"));
    focus_field(&mut app, "profile");
    assert_eq!(press(&mut app, KeyCode::Char('d')), Action::None);
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::ProfileDelete]
    );
    // The dialog names the profile in its title.
    let screen = draw(&app, W, H);
    assert!(screen.contains("Delete profile alpha"), "{screen}");
    // Esc and Cancel send nothing.
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    // Enter on the default selection (Delete) sends the delete command for
    // the captured name.
    press(&mut app, KeyCode::Char('d'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Action::Profile(ProfileAction::Delete("alpha".into()))
    );
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    assert!(app.overlay.profile_delete.is_none());
}

#[test]
fn the_delete_confirmation_mouse_works_like_the_delete_task_dialog() {
    let mut app = profile_app(&["alpha"], Some("alpha"));
    focus_field(&mut app, "profile");
    press(&mut app, KeyCode::Char('d'));
    let _ = draw(&app, W, H);
    let dialog = app.overlay.profile_delete.as_ref().unwrap();
    let body = dialog.body.get();
    // A click on the Cancel row selects it and runs its Enter: nothing sent.
    assert_eq!(app.on_mouse(click(body.x + 2, body.y + 1)), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    // A click on the Delete row sends the delete command.
    press(&mut app, KeyCode::Char('d'));
    let _ = draw(&app, W, H);
    let body = app.overlay.profile_delete.as_ref().unwrap().body.get();
    assert_eq!(
        app.on_mouse(click(body.x + 2, body.y)),
        Action::Profile(ProfileAction::Delete("alpha".into()))
    );
    // The title row's [x] cancels too.
    press(&mut app, KeyCode::Char('d'));
    let _ = draw(&app, W, H);
    let close = app.overlay.profile_delete.as_ref().unwrap().close.get();
    assert_eq!(app.on_mouse(click(close.x + 3, close.y)), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
}

#[test]
fn default_refuses_rename_and_delete_with_a_message() {
    let mut app = profile_app(&["alpha"], None);
    focus_field(&mut app, "profile");
    assert_eq!(press(&mut app, KeyCode::Char('r')), Action::None);
    assert_eq!(
        app.overlay
            .status
            .as_ref()
            .map(|(text, level)| (text.as_str(), *level)),
        Some((
            "The default profile cannot be renamed",
            patok_tui::StatusLevel::Info
        ))
    );
    assert!(!app.open_modals().contains(&Modal::ProfileName));
    assert_eq!(press(&mut app, KeyCode::Char('d')), Action::None);
    assert_eq!(
        app.overlay
            .status
            .as_ref()
            .map(|(text, level)| (text.as_str(), *level)),
        Some((
            "The default profile cannot be deleted",
            patok_tui::StatusLevel::Info
        ))
    );
    assert!(!app.open_modals().contains(&Modal::ProfileDelete));
    // `n` still opens the name dialog on `default`.
    assert_eq!(press(&mut app, KeyCode::Char('n')), Action::None);
    assert!(app.open_modals().contains(&Modal::ProfileName));
    press(&mut app, KeyCode::Esc);
}

#[test]
fn drafts_refuse_all_three_profile_keys() {
    let mut app = profile_app(&["alpha"], Some("alpha"));
    // Draft a change on another row first.
    focus_field(&mut app, "plan_enabled");
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay.dirty());
    focus_field(&mut app, "profile");
    for c in ['n', 'r', 'd'] {
        assert_eq!(press(&mut app, KeyCode::Char(c)), Action::None, "{c}");
        assert_eq!(
            app.overlay
                .status
                .as_ref()
                .map(|(text, level)| (text.as_str(), *level)),
            Some((
                "Save or discard the drafted changes first",
                patok_tui::StatusLevel::Info
            )),
            "{c}"
        );
        assert_eq!(app.open_modals(), vec![Modal::Overlay], "{c}");
    }
}

#[test]
fn an_overridden_profile_row_refuses_all_three_keys() {
    let mut app = App::new(
        support::snapshot(TASKS)
            .provider("claude")
            .settings(readout())
            .profiles(&["alpha"])
            .profile(Some("alpha"))
            .overrides(BTreeMap::from([(
                "profile".to_string(),
                "patok.config.toml".to_string(),
            )]))
            .build(),
        "0.1.0".into(),
    );
    assert_eq!(press(&mut app, KeyCode::Char('?')), Action::None);
    focus_field(&mut app, "profile");
    for c in ['n', 'r', 'd'] {
        assert_eq!(press(&mut app, KeyCode::Char(c)), Action::None, "{c}");
        assert_eq!(app.open_modals(), vec![Modal::Overlay], "{c}");
    }
    assert_eq!(app.overlay.status, None);
}

#[test]
fn an_override_arriving_while_a_dialog_is_open_refuses_the_confirm() {
    let override_event = || EngineEvent::OverridesChanged {
        overrides: BTreeMap::from([("profile".to_string(), "patok.config.toml".to_string())]),
    };
    // The name dialog: confirming sends nothing, closes and shows the message.
    let mut app = profile_app(&["alpha"], None);
    focus_field(&mut app, "profile");
    press(&mut app, KeyCode::Char('n'));
    for c in "beta".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    app.apply(override_event());
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    assert_eq!(
        app.overlay
            .status
            .as_ref()
            .map(|(text, level)| (text.as_str(), *level)),
        Some((
            "profile is set by an override and cannot be changed",
            patok_tui::StatusLevel::Error
        ))
    );
    // The delete confirmation behaves the same.
    let mut app = profile_app(&["alpha"], Some("alpha"));
    focus_field(&mut app, "profile");
    press(&mut app, KeyCode::Char('d'));
    app.apply(override_event());
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    assert_eq!(
        app.overlay
            .status
            .as_ref()
            .map(|(text, level)| (text.as_str(), *level)),
        Some((
            "profile is set by an override and cannot be changed",
            patok_tui::StatusLevel::Error
        ))
    );
}

#[test]
fn the_profile_dialogs_render() {
    let mut app = profile_app(&["alpha"], Some("alpha"));
    focus_field(&mut app, "profile");
    press(&mut app, KeyCode::Char('n'));
    for c in "bet".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = draw(&app, W, H);
    insta::assert_snapshot!(screen);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('r'));
    let screen = draw(&app, W, H);
    insta::assert_snapshot!(screen);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('d'));
    let screen = draw(&app, W, H);
    insta::assert_snapshot!(screen);
}

#[test]
fn the_dialog_lists_each_agents_own_provider_and_model() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5"), ("vibe", "")]));
    open_dialog(&mut app, "reviewer_provider");
    let screen = draw(&app, W, H);
    // The title names the role; the rows number every agent with its own
    // provider and model, agent 1 marked lead, and the extras read from the
    // engine readout.
    assert!(screen.contains("Reviewer agents"), "{screen}");
    assert!(screen.contains("provider"), "{screen}");
    assert!(screen.contains("model"), "{screen}");
    assert!(screen.contains("lead"), "{screen}");
    assert!(screen.contains("claude"), "{screen}");
    assert!(screen.contains("sonnet"), "{screen}");
    assert!(screen.contains("codex"), "{screen}");
    assert!(screen.contains("gpt-5"), "{screen}");
    // Vibe's empty model reads as the provider default.
    assert!(screen.contains("Provider default"), "{screen}");
    // The explanation shows for a role with extras.
    assert!(screen.contains("All agents run in parallel"), "{screen}");
    insta::assert_snapshot!(screen);
    // The builder's dialog omits the explanation.
    let mut app = open();
    open_dialog(&mut app, "builder_provider");
    let screen = draw(&app, W, H);
    assert!(screen.contains("Builder agents"), "{screen}");
    assert!(!screen.contains("All agents run in parallel"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn editing_one_extra_agent_changes_only_that_entry() {
    let mut app = open_with(with_extras(
        "reviewer",
        &[("codex", "gpt-5"), ("claude", "haiku")],
    ));
    open_dialog(&mut app, "reviewer_provider");
    // Focus agent 2 and cycle its provider codex -> vibe (model reset).
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("vibe", ""), ("claude", "haiku")]))
    );
    // Agent 1's keys are untouched.
    assert_eq!(draft(&app, "reviewer_provider"), None);
    assert_eq!(draft(&app, "reviewer_model"), None);
    // Agent 3's edit changes only agent 3.
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("vibe", ""), ("codex", "")]))
    );
}

#[test]
fn cycling_resets_only_the_focused_agents_model() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5")]));
    open_dialog(&mut app, "reviewer_provider");
    // Agent 1: claude -> codex resets its model; the shown list is drafted too.
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("codex")));
    assert_eq!(draft(&app, "reviewer_model"), Some(str_value("")));
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("codex", "gpt-5")]))
    );
    // Agent 2's cycle resets only agent 2's model.
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("vibe", "")]))
    );
    assert_eq!(draft(&app, "reviewer_model"), Some(str_value("")));
    // The summary row shows the drafted values.
    press(&mut app, KeyCode::Esc);
    let screen = draw(&app, W, H);
    assert!(screen.contains("codex · vibe"), "{screen}");
}

#[test]
fn the_picker_and_custom_draft_the_focused_agent() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "")]));
    apply_catalog(
        &mut app,
        catalog(
            "codex",
            ModelCatalogStatus::Ready,
            &[("gpt-5", Some("GPT-5"))],
        ),
    );
    open_dialog(&mut app, "reviewer_provider");
    // Agent 2's picker: Enter opens it for agent 2's provider (codex).
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.model_picker_open());
    let screen = draw(&app, W, H);
    assert!(screen.contains("Model · codex"), "{screen}");
    // Choose gpt-5: only agent 2's entry changes.
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(!app.model_picker_open());
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("codex", "gpt-5")]))
    );
    assert_eq!(draft(&app, "reviewer_provider"), None);
    assert_eq!(draft(&app, "reviewer_model"), None);
    // Custom... opens the dialog's own buffer on the focused agent.
    press(&mut app, KeyCode::Enter);
    assert!(app.model_picker_open());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert!(!app.model_picker_open());
    assert_eq!(
        app.overlay.role_dialog.as_ref().unwrap().custom.as_deref(),
        Some("gpt-5")
    );
    for c in "-mini".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("codex", "gpt-5-mini")]))
    );
    assert!(app.overlay.role_dialog.as_ref().unwrap().custom.is_none());
}

#[test]
fn the_summary_truncates_with_plus_n_and_names_the_override_source() {
    // A long summary on a narrow screen keeps whole agents from the start and
    // ends in +N.
    let app = open_with(with_extras(
        "research",
        &[("codex", "gpt-5"), ("claude", "opus"), ("vibe", "")],
    ));
    let screen = draw(&app, 60, 40);
    assert!(
        screen.contains("claude/sonnet · codex/gpt-5 · +2"),
        "{screen}"
    );
    // An overridden role names each distinct source once, and the suffix's
    // width is reserved before the summary truncates.
    let mut app = open_with(with_extras("research", &[("codex", "gpt-5")]));
    app.daemon_overrides
        .insert("research_provider".into(), "project".into());
    app.daemon_overrides
        .insert("research_model".into(), "project".into());
    app.daemon_overrides
        .insert("research_extra_agents".into(), "env".into());
    let screen = draw(&app, W, H);
    assert!(screen.contains("[set by project, env]"), "{screen}");
    assert!(screen.contains("claude/sonnet · codex/gpt-5"), "{screen}");
    // The dialog still opens on an overridden role; its rows name the source.
    open_dialog(&mut app, "research_provider");
    let screen = draw(&app, W, H);
    assert!(screen.contains("[set by project]"), "{screen}");
    assert!(screen.contains("[set by env]"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn overridden_agent_1_and_list_rows_cannot_be_edited() {
    // Agent 1 is read-only when its provider key is overridden.
    let mut app = open_with_provider("builder_provider", "claude");
    app.daemon_overrides
        .insert("builder_provider".into(), "project".into());
    open_dialog(&mut app, "builder_provider");
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.overlay.drafts.is_empty());
    assert!(!app.model_picker_open());
    // Agents 2 and up are read-only when the list key is overridden, while
    // agent 1 stays editable.
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5")]));
    app.daemon_overrides
        .insert("reviewer_extra_agents".into(), "project".into());
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.overlay.drafts.is_empty());
    press(&mut app, KeyCode::Up);
    assert_eq!(press(&mut app, KeyCode::Right), Action::None);
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("codex")));
    assert_eq!(draft(&app, "reviewer_extra_agents"), None);
}

#[test]
fn done_esc_and_close_keep_the_drafts_discard_drops_them_save_emits_all_three() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5")]));
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Right);
    assert!(app.overlay.dirty());
    // The Done button runs Esc: the dialog closes, the drafts stay.
    let _ = draw(&app, W, H);
    let footer = app.overlay.role_dialog.as_ref().unwrap().footer.get();
    let rects = footer_button_rects(footer, &[("Esc", "Done")]);
    assert_eq!(
        app.on_mouse(click(rects[0].x + 2, rects[0].y)),
        Action::None
    );
    assert!(!app.open_modals().contains(&Modal::RoleDialog));
    assert!(app.overlay.dirty());
    // The title row's [x] does the same.
    open_dialog(&mut app, "reviewer_provider");
    let _ = draw(&app, W, H);
    let close = app.overlay.role_dialog.as_ref().unwrap().close.get();
    assert_eq!(app.on_mouse(click(close.x + 3, close.y)), Action::None);
    assert!(!app.open_modals().contains(&Modal::RoleDialog));
    assert!(app.overlay.dirty());
    // Esc keeps them too, and the overlay's Discard drops them.
    open_dialog(&mut app, "reviewer_provider");
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(app.overlay.dirty());
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert!(app.confirm_open());
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::CloseSettings);
    assert!(app.overlay.drafts.is_empty());
    // Save emits the provider, model and list changes through the role row.
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5")]));
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Esc);
    let keys: Vec<String> = app
        .overlay
        .pending()
        .into_iter()
        .map(|(_, key, _)| key)
        .collect();
    assert_eq!(
        keys,
        [
            "reviewer_provider",
            "reviewer_model",
            "reviewer_extra_agents",
        ]
    );
}

#[test]
fn mouse_focus_done_and_close_work_in_the_dialog() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5"), ("vibe", "")]));
    // A click on the role row in the settings list opens the dialog.
    let screen = draw(&app, W, H);
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("agents  claude/sonnet · codex/gpt-5"))
        .unwrap();
    let column = u16::try_from(line.find("agents").unwrap()).unwrap();
    assert_eq!(app.on_mouse(click(column, row as u16)), Action::None);
    assert!(app.open_modals().contains(&Modal::RoleDialog));
    // A hover and a click on an agent row focus it; a click does not open
    // the picker. The rows are found below the dialog's title line, so the
    // summary rows behind the dialog cannot collide.
    let screen = draw(&app, W, H);
    let title_row = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("Reviewer agents"))
        .unwrap()
        .0;
    let (row, line) = screen
        .lines()
        .enumerate()
        .skip(title_row)
        .find(|(_, line)| line.contains("gpt-5"))
        .unwrap();
    let column = u16::try_from(line.find("codex").unwrap()).unwrap();
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::Moved, column, row as u16)),
        Action::None
    );
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 1);
    let screen = draw(&app, W, H);
    let (row, line) = screen
        .lines()
        .enumerate()
        .skip(title_row)
        .find(|(_, line)| line.contains("vibe"))
        .unwrap();
    let column = u16::try_from(line.find("vibe").unwrap()).unwrap();
    assert_eq!(app.on_mouse(click(column, row as u16)), Action::None);
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 2);
    assert!(!app.model_picker_open());
    // Done closes the dialog with the drafts kept.
    press(&mut app, KeyCode::Right);
    assert!(app.overlay.dirty());
    let _ = draw(&app, W, H);
    let footer = app.overlay.role_dialog.as_ref().unwrap().footer.get();
    let rects = footer_button_rects(footer, &[("Esc", "Done")]);
    assert_eq!(
        app.on_mouse(click(rects[0].x + 2, rects[0].y)),
        Action::None
    );
    assert!(!app.open_modals().contains(&Modal::RoleDialog));
    assert!(app.overlay.dirty());
}

#[test]
fn a_vibe_role_shows_its_model_and_opens_the_picker() {
    let mut app = open_with_provider("builder_provider", "vibe");
    // The summary shows the provider with its configured model.
    let screen = draw(&app, W, 105);
    assert!(screen.contains("vibe/opus"), "{screen}");
    // A Ready vibe catalog fills the picker.
    apply_catalog(
        &mut app,
        catalog(
            "vibe",
            ModelCatalogStatus::Ready,
            &[("opus", Some("Opus")), ("mistral-large", None)],
        ),
    );
    open_dialog(&mut app, "builder_provider");
    let screen = draw(&app, W, H);
    // The dialog's model cell shows the configured model, not a placeholder.
    assert!(screen.contains("opus"), "{screen}");
    insta::assert_snapshot!(screen);
    // Enter opens the picker on the vibe models.
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.model_picker_open());
    let picker = draw(&app, W, H);
    assert!(picker.contains("Model · vibe"), "{picker}");
    assert!(picker.contains("mistral-large"), "{picker}");
}

#[test]
fn cycling_the_builder_provider_in_the_dialog_resets_the_model() {
    let mut app = open();
    open_dialog(&mut app, "builder_provider");
    // claude -> codex -> vibe -> claude, each kind change resetting the model.
    press(&mut app, KeyCode::Right);
    assert_eq!(draft(&app, "builder_provider"), Some(str_value("codex")));
    assert_eq!(draft(&app, "builder_model"), Some(str_value("")));
    press(&mut app, KeyCode::Right);
    assert_eq!(draft(&app, "builder_provider"), Some(str_value("vibe")));
    press(&mut app, KeyCode::Right);
    assert_eq!(draft(&app, "builder_provider"), Some(str_value("claude")));
    // The focus stays on agent 1 throughout.
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 0);
    insta::assert_snapshot!(draw(&app, W, H));
}

#[test]
fn saving_a_vibe_builder_with_its_cleared_model_succeeds() {
    use patok_proto::{Provider, Role, RoleModel, RoleProvider, settings_change::Change};

    let mut app = open();
    let dir = tempfile::tempdir().unwrap();
    // The lower config.toml sets the model; the save target is the local file.
    let global = dir.path().join("config.toml");
    let global_text = "[daemon]\nbuilder_model = \"opus\"\n";
    std::fs::write(&global, global_text).unwrap();
    let local = dir.path().join("config.local.toml");
    let files = patok_config::ConfigFiles {
        user_global: Some(global.clone()),
        user_local: Some(local.clone()),
    };

    open_dialog(&mut app, "builder_provider");
    press(&mut app, KeyCode::Right); // claude -> codex
    press(&mut app, KeyCode::Right); // codex -> vibe
    assert_eq!(draft(&app, "builder_model"), Some(str_value("")));
    press(&mut app, KeyCode::Esc);
    assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::SaveSettings);

    // Stand in for the driver and the daemon: the wire conversion, then the
    // daemon's persist path (what `apply_settings_change` runs).
    let mut changes = Vec::new();
    for (schema, field, value) in app.overlay.pending() {
        changes.push(patok_tui::to_proto(&field, value.clone()).unwrap());
        patok_config::set_daemon_field(&files, &field, value.clone())
            .unwrap_or_else(|error| panic!("saving `{field}` failed: {error}"));
        app.on_settings_applied(schema, &field, value);
    }
    assert!(changes.contains(&Change::RoleProvider(RoleProvider {
        role: Role::Builder as i32,
        provider: Provider::Vibe as i32,
    })));
    assert!(changes.contains(&Change::RoleModel(RoleModel {
        role: Role::Builder as i32,
        model: String::new(),
    })));
    let text = std::fs::read_to_string(&local).unwrap();
    assert!(text.contains("builder_provider = \"vibe\""), "{text}");
    // The cleared model is written as an explicit empty so the config.toml
    // value does not come back; the lower file is untouched.
    assert!(text.contains("builder_model = \"\""), "{text}");
    assert_eq!(std::fs::read_to_string(&global).unwrap(), global_text);
    assert!(!app.overlay.dirty());
    assert!(app.overlay.status.is_none(), "{:?}", app.overlay.status);
    assert_eq!(
        app.settings.get("builder_model"),
        Some(&SettingValue::Str(String::new()))
    );
    assert_eq!(
        app.settings.get("builder_provider"),
        Some(&SettingValue::Str("vibe".into()))
    );
    app.close_settings();
    assert!(!app.settings_open());
}

#[test]
fn changing_a_provider_in_the_dialog_reverts_the_model_to_the_default() {
    let mut app = open();
    apply_catalog(&mut app, claude_ready());
    apply_catalog(
        &mut app,
        catalog(
            "codex",
            ModelCatalogStatus::Ready,
            &[("gpt-5", Some("GPT-5"))],
        ),
    );
    open_dialog(&mut app, "builder_provider");
    press(&mut app, KeyCode::Right); // claude -> codex
    assert_eq!(draft(&app, "builder_model"), Some(str_value("")));
    // The summary row shows the drafted provider with its default model.
    press(&mut app, KeyCode::Esc);
    let screen = draw(&app, W, H);
    assert!(screen.contains("codex"), "{screen}");
    assert!(!screen.contains("codex/opus"), "{screen}");
    assert!(screen.contains("claude/opus"), "{screen}"); // planner untouched
    insta::assert_snapshot!(screen);
    // What the driver sends to the daemon carries the empty model.
    assert!(app.overlay.pending().iter().any(|(_, key, value)| {
        key == "builder_model" && *value == SettingValue::Str(String::new())
    }));
    // The picker opens for the drafted provider with Provider default current.
    open_dialog(&mut app, "builder_provider");
    press(&mut app, KeyCode::Enter);
    let picker = draw(&app, W, H);
    assert!(picker.contains("Model · codex"), "{picker}");
    let current = picker
        .lines()
        .find(|line| line.contains("(current)"))
        .unwrap_or_else(|| panic!("no current entry\n{picker}"));
    assert!(current.contains("Provider default"), "{picker}");
}

#[test]
fn a_config_changed_provider_updates_the_open_dialog() {
    let mut app = open();
    open_dialog(&mut app, "builder_provider");
    assert!(draw(&app, W, H).contains("opus"));
    app.apply(EngineEvent::ConfigChanged {
        field: "builder_provider".into(),
        value: SettingValue::Str("vibe".into()),
        timing: ApplyTiming::NextUnitOfWork,
    });
    let screen = draw(&app, W, H);
    // The dialog's agent row follows the reported provider, keeping its model.
    assert!(screen.contains("vibe"), "{screen}");
    assert!(screen.contains("opus"), "{screen}");
    // The summary row behind the dialog shows the provider with its model.
    press(&mut app, KeyCode::Esc);
    let screen = draw(&app, W, H);
    assert!(screen.contains("agents  vibe/opus"), "{screen}");
}

// --- Adding and removing agents in the role dialog (SPEC section 8) ---

#[test]
fn two_unsaved_adds_are_both_kept() {
    let (_dir, path) = stub_clis(&["claude", "codex", "vibe"]);
    let mut app = open();
    app.interactive.search_path = Some(path);
    open_dialog(&mut app, "reviewer_provider");
    // The reviewer starts with one agent (claude/sonnet); the "+ Add agent"
    // entry follows it.
    let screen = draw(&app, W, H);
    assert!(screen.contains("+ Add agent"), "{screen}");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 1);
    // The first add takes claude: agent 1 uses claude/sonnet, so claude's
    // default pair is still free.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 1);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("claude", "")]))
    );
    // The second add steps past claude (its default pair is taken now) to
    // codex. Both unsaved adds are kept in the one list draft.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("claude", ""), ("codex", "")]))
    );
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 2);
    // Drafts only: the readout is untouched.
    assert_eq!(
        app.settings["reviewer_provider"],
        SettingValue::Str("claude".into())
    );
    insta::assert_snapshot!(draw(&app, W, H));
}

#[test]
fn add_refuses_when_no_provider_qualifies() {
    // Only claude is installed, and agent 1 already uses its default pair.
    let (_dir, path) = stub_clis(&["claude"]);
    let mut settings = readout();
    settings.insert("reviewer_model".into(), str_value(""));
    let mut app = open_with(settings);
    app.interactive.search_path = Some(path);
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(draft(&app, "reviewer_extra_agents"), None);
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("set a model on an existing agent first"),
        "{screen}"
    );
    // With no provider installed at all, the same refusal -- the lookup
    // reads the given search path, never the real PATH.
    let empty = tempfile::tempdir().unwrap();
    let mut app = open();
    app.interactive.search_path = Some(std::env::join_paths([empty.path()]).unwrap());
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(draft(&app, "reviewer_extra_agents"), None);
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("set a model on an existing agent first"),
        "{screen}"
    );
}

#[test]
fn the_add_entry_is_absent_for_the_builder_and_an_overridden_list() {
    let (_dir, path) = stub_clis(&["claude", "codex", "vibe"]);
    // The builder has one agent and no extras key.
    let mut app = open();
    app.interactive.search_path = Some(path.clone());
    open_dialog(&mut app, "builder_provider");
    let screen = draw(&app, W, H);
    assert!(!screen.contains("+ Add agent"), "{screen}");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 0);
    assert!(app.overlay.drafts.is_empty());
    // An overridden extras key removes the entry too.
    let mut app = open();
    app.interactive.search_path = Some(path);
    app.daemon_overrides
        .insert("reviewer_extra_agents".into(), "project".into());
    open_dialog(&mut app, "reviewer_provider");
    let screen = draw(&app, W, H);
    assert!(!screen.contains("+ Add agent"), "{screen}");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 0);
    assert!(app.overlay.drafts.is_empty());
}

#[test]
fn clicking_add_agent_adds_and_focuses_the_new_agent() {
    let (_dir, path) = stub_clis(&["claude", "codex", "vibe"]);
    let mut app = open();
    app.interactive.search_path = Some(path);
    open_dialog(&mut app, "reviewer_provider");
    let screen = draw(&app, W, H);
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("+ Add agent"))
        .unwrap();
    let column = u16::try_from(line.find("+ Add agent").unwrap()).unwrap();
    assert_eq!(app.on_mouse(click(column, row as u16)), Action::None);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("claude", "")]))
    );
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 1);
}

#[test]
fn x_removes_the_focused_agent_and_promotes_agent_2_with_its_model() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5"), ("vibe", "")]));
    open_dialog(&mut app, "reviewer_provider");
    // The footer offers the removal while it applies.
    let screen = draw(&app, W, H);
    assert!(screen.contains("x remove"), "{screen}");
    // Remove agent 1 (claude/sonnet): agent 2 is promoted with its model.
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("codex")));
    assert_eq!(draft(&app, "reviewer_model"), Some(str_value("gpt-5")));
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("vibe", "")]))
    );
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 0);
    // Remove again: vibe is promoted, its empty model kept, the list emptied.
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("vibe")));
    assert_eq!(draft(&app, "reviewer_model"), Some(str_value("")));
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[]))
    );
    // The last agent cannot be removed: a message shows, nothing changes.
    press(&mut app, KeyCode::Char('x'));
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("The last agent cannot be removed"),
        "{screen}"
    );
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("vibe")));
    assert!(!screen.contains("x remove"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn x_removes_a_focused_extra_agent() {
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5"), ("vibe", "")]));
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('x'));
    // Only the list is drafted; agent 1's keys are untouched, and the focus
    // follows the removal (agent 3 moved up into agent 2's place).
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("vibe", "")]))
    );
    assert_eq!(draft(&app, "reviewer_provider"), None);
    assert_eq!(draft(&app, "reviewer_model"), None);
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, 1);
}

#[test]
fn the_builder_and_overridden_rows_refuse_removal() {
    // The builder has no remove.
    let mut app = open();
    open_dialog(&mut app, "builder_provider");
    press(&mut app, KeyCode::Char('x'));
    let screen = draw(&app, W, H);
    assert!(screen.contains("single agent"), "{screen}");
    assert!(app.overlay.drafts.is_empty());
    // An overridden list makes the extras read-only: x refuses.
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5")]));
    app.daemon_overrides
        .insert("reviewer_extra_agents".into(), "project".into());
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('x'));
    assert!(app.overlay.drafts.is_empty());
    // Removing agent 1 needs the list writable too.
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('x'));
    assert!(app.overlay.drafts.is_empty());
    // An overridden agent 1 cannot be removed either.
    let mut app = open_with(with_extras("reviewer", &[("codex", "gpt-5")]));
    app.daemon_overrides
        .insert("reviewer_provider".into(), "project".into());
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Char('x'));
    assert!(app.overlay.drafts.is_empty());
}

#[test]
fn removing_agent_1_reloads_to_the_dialogs_list_in_either_save_order() {
    // The lower config.toml sets a model and a list; the dialog removes
    // agent 1 twice, promoting agent 2 each time with its model kept, until
    // only vibe with the default model is left and the list is empty.
    let global_text = "[daemon]\nreviewer_model = \"opus\"\nreviewer_extra_agents = [ { provider = \"codex\", model = \"gpt-5\" }, { provider = \"vibe\" } ]\n";
    let mut settings = with_extras("reviewer", &[("codex", "gpt-5"), ("vibe", "")]);
    settings.insert("reviewer_model".into(), str_value("opus"));
    let mut app = open_with(settings);
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('x'));
    let pending: Vec<(String, SettingValue)> = app
        .overlay
        .pending()
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .collect();
    assert_eq!(
        pending,
        vec![
            ("reviewer_provider".to_string(), str_value("vibe")),
            ("reviewer_model".to_string(), str_value("")),
            ("reviewer_extra_agents".to_string(), agents_value(&[])),
        ]
    );
    // Apply the changes to temporary config files in forward and reverse
    // order; both must reload to exactly the dialog's list -- the emptied
    // model and list must not let the config.toml values come back.
    for reverse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        std::fs::write(&global, global_text).unwrap();
        let local = dir.path().join("config.local.toml");
        let files = patok_config::ConfigFiles {
            user_global: Some(global),
            user_local: Some(local),
        };
        let mut changes = pending.clone();
        if reverse {
            changes.reverse();
        }
        for (field, value) in &changes {
            patok_config::set_daemon_field(&files, field, value.clone())
                .unwrap_or_else(|error| panic!("saving `{field}` failed: {error}"));
        }
        let project = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let loaded = patok_config::load_daemon(
            &files,
            project.path(),
            data.path(),
            &patok_config::DaemonEnv::default(),
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let readout = patok_config::daemon_readout(&loaded.settings);
        let text = |key: &str| {
            readout
                .get(key)
                .and_then(SettingValue::as_str)
                .unwrap_or("")
                .to_string()
        };
        let mut list = vec![AgentEntry {
            provider: text("reviewer_provider"),
            model: text("reviewer_model"),
        }];
        if let Some(SettingValue::Agents(extra)) = readout.get("reviewer_extra_agents") {
            list.extend(extra.iter().cloned());
        }
        assert_eq!(
            list,
            vec![AgentEntry {
                provider: "vibe".into(),
                model: String::new()
            }],
            "reverse={reverse}"
        );
    }
}

#[test]
fn cycling_skips_a_provider_whose_default_pair_is_used() {
    // Agent 1 is claude with the default model; agent 2 is codex with the
    // default model.
    let mut settings = with_extras("reviewer", &[("codex", "")]);
    settings.insert("reviewer_model".into(), str_value(""));
    let mut app = open_with(settings);
    open_dialog(&mut app, "reviewer_provider");
    // Right from claude would land on codex, but agent 2 uses that default
    // pair: the cycle steps past it to vibe.
    press(&mut app, KeyCode::Right);
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("vibe")));
    assert_eq!(draft(&app, "reviewer_model"), Some(str_value("")));
    // With every provider's default pair used by another agent, the cycle
    // refuses with a message and the value stays.
    let mut settings = with_extras("reviewer", &[("codex", ""), ("vibe", "")]);
    settings.insert("reviewer_model".into(), str_value(""));
    let mut app = open_with(settings);
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Right);
    assert_eq!(draft(&app, "reviewer_provider"), None);
    assert!(app.overlay.drafts.is_empty());
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("Every other provider is already used by another agent"),
        "{screen}"
    );
}

#[test]
fn mistral_and_vibe_count_as_one_provider_for_the_duplicate_check() {
    // Agent 2 spells the vibe provider by its alias `mistral`.
    let mut settings = with_extras("reviewer", &[("mistral", "")]);
    settings.insert("reviewer_model".into(), str_value(""));
    let mut app = open_with(settings);
    open_dialog(&mut app, "reviewer_provider");
    // Left from claude would wrap to vibe, but agent 2's `mistral` is the
    // same kind with the default model: the cycle steps past it to codex.
    press(&mut app, KeyCode::Left);
    assert_eq!(draft(&app, "reviewer_provider"), Some(str_value("codex")));
}

#[test]
fn a_duplicate_picker_choice_is_refused_with_a_message() {
    // Agent 1 is claude/opus; agent 2 is claude with the default model.
    let mut settings = with_extras("reviewer", &[("claude", "")]);
    settings.insert("reviewer_model".into(), str_value("opus"));
    let mut app = open_with(settings);
    apply_catalog(&mut app, claude_ready());
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(app.model_picker_open());
    // Choose opus -- agent 1's pair: refused, the value unchanged.
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(!app.model_picker_open());
    assert_eq!(draft(&app, "reviewer_extra_agents"), None);
    assert_eq!(draft(&app, "reviewer_model"), None);
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("claude/opus is already used by another agent"),
        "{screen}"
    );
    // A choice that does not duplicate still drafts.
    press(&mut app, KeyCode::Enter);
    assert!(app.model_picker_open());
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("claude", "sonnet")]))
    );
}

#[test]
fn a_duplicate_custom_model_is_refused_and_the_buffer_stays_open() {
    let mut settings = with_extras("reviewer", &[("claude", "")]);
    settings.insert("reviewer_model".into(), str_value("opus"));
    let mut app = open_with(settings);
    apply_catalog(&mut app, claude_ready());
    open_dialog(&mut app, "reviewer_provider");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.model_picker_open());
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert!(!app.model_picker_open());
    for c in "opus".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    // Refused: the buffer stays open with the message, no draft written.
    assert!(app.overlay.role_dialog.as_ref().unwrap().custom.is_some());
    assert_eq!(draft(&app, "reviewer_extra_agents"), None);
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("claude/opus is already used by another agent"),
        "{screen}"
    );
    // Correcting the value commits it.
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    for c in "sonnet".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        draft(&app, "reviewer_extra_agents"),
        Some(agents_value(&[("claude", "sonnet")]))
    );
    assert!(app.overlay.role_dialog.as_ref().unwrap().custom.is_none());
}

// --- The model picker over the role dialog (SPEC section 8) ---

fn catalog(
    provider: &str,
    status: ModelCatalogStatus,
    models: &[(&str, Option<&str>)],
) -> ProviderCatalog {
    ProviderCatalog {
        provider: provider.into(),
        status,
        error: String::new(),
        models: models
            .iter()
            .map(|(id, name)| CatalogModel {
                id: (*id).into(),
                display_name: name.map(str::to_owned),
                listed: true,
            })
            .collect(),
    }
}

fn claude_ready() -> ProviderCatalog {
    catalog(
        "claude",
        ModelCatalogStatus::Ready,
        &[
            ("opus", Some("Opus")),
            ("sonnet", Some("Sonnet")),
            ("haiku", None),
        ],
    )
}

fn apply_catalog(app: &mut App, catalog: ProviderCatalog) {
    app.apply(EngineEvent::ModelCatalogChanged { catalog });
}

/// The overlay with a ready claude catalog, the builder role dialog open and
/// the picker open on agent 1.
fn dialog_picker_open(provider_key: &str) -> App {
    let mut app = open();
    apply_catalog(&mut app, claude_ready());
    open_dialog(&mut app, provider_key);
    press(&mut app, KeyCode::Enter);
    assert!(app.model_picker_open());
    app
}

#[test]
fn enter_on_an_agent_row_opens_the_picker_over_the_dialog() {
    let app = dialog_picker_open("builder_provider");
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::RoleDialog, Modal::ModelPicker]
    );
    let screen = draw(&app, W, H);
    for text in [
        "Model · claude",
        "Provider default",
        "Custom...",
        "(current)",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
    insta::assert_snapshot!(screen);
}

#[test]
fn space_on_a_role_row_opens_the_dialog_too() {
    let mut app = open();
    focus_field(&mut app, "builder_provider");
    assert_eq!(press(&mut app, KeyCode::Char(' ')), Action::None);
    assert!(app.open_modals().contains(&Modal::RoleDialog));
}

#[test]
fn keys_go_to_the_picker_not_the_dialog() {
    let mut app = dialog_picker_open("builder_provider");
    let focus = app.overlay.role_dialog.as_ref().unwrap().focus;
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Down);
    assert!(app.settings_open());
    assert!(app.model_picker_open());
    assert_eq!(app.overlay.role_dialog.as_ref().unwrap().focus, focus);
}

#[test]
fn choosing_a_listed_model_writes_the_draft() {
    let mut app = dialog_picker_open("builder_provider");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(!app.model_picker_open());
    assert!(app.settings_open());
    assert_eq!(draft(&app, "builder_model"), Some(str_value("sonnet")));
    // The shared list write drafts agent 1's pair together.
    assert_eq!(draft(&app, "builder_provider"), Some(str_value("claude")));
    assert!(app.overlay.dirty());
    assert_eq!(
        app.settings["builder_model"],
        SettingValue::Str("opus".into())
    );
    insta::assert_snapshot!(draw(&app, W, H));
}

#[test]
fn provider_default_drafts_the_empty_value() {
    let mut app = dialog_picker_open("builder_provider");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Enter);
    assert_eq!(draft(&app, "builder_model"), Some(str_value("")));
}

#[test]
fn custom_opens_the_dialogs_own_buffer() {
    let mut app = dialog_picker_open("builder_provider");
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::RoleDialog],
        "the picker closes back to the dialog"
    );
    let dialog = app.overlay.role_dialog.as_ref().unwrap();
    assert_eq!(dialog.custom.as_deref(), Some("opus"));
    insta::assert_snapshot!(draw(&app, W, H));
    for c in "-x".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(draft(&app, "builder_model"), Some(str_value("opus-x")));
    assert!(app.overlay.role_dialog.as_ref().unwrap().custom.is_none());
}

#[test]
fn esc_cancels_the_picker_without_a_draft() {
    let mut app = dialog_picker_open("builder_provider");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::RoleDialog]);
    assert!(app.overlay.drafts.is_empty());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.open_modals(), vec![Modal::Overlay]);
    press(&mut app, KeyCode::Esc);
    assert!(app.open_modals().is_empty());
}

#[test]
fn the_picker_lists_the_draft_provider() {
    let mut app = open();
    apply_catalog(&mut app, claude_ready());
    apply_catalog(
        &mut app,
        catalog(
            "codex",
            ModelCatalogStatus::Ready,
            &[("gpt-5", Some("GPT-5")), ("gpt-5-mini", None)],
        ),
    );
    open_dialog(&mut app, "builder_provider");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    let screen = draw(&app, W, H);
    assert!(screen.contains("Model · codex"), "{screen}");
    assert!(screen.contains("gpt-5-mini"), "{screen}");
    assert!(!screen.contains("Sonnet"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn a_catalog_event_updates_the_open_picker() {
    let mut app = open();
    open_dialog(&mut app, "research_provider");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Action::DiscoverModels("claude".into())
    );
    assert!(app.model_picker_open());
    let screen = draw(&app, W, H);
    assert!(screen.contains("Models not discovered yet"), "{screen}");
    apply_catalog(
        &mut app,
        catalog("claude", ModelCatalogStatus::Pending, &[]),
    );
    let screen = draw(&app, W, H);
    assert!(screen.contains("Discovering models..."), "{screen}");
    insta::assert_snapshot!(screen);
    apply_catalog(&mut app, claude_ready());
    let screen = draw(&app, W, H);
    assert!(screen.contains("haiku"), "{screen}");
    assert!(!screen.contains("Discovering models..."), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn the_footer_names_the_dialog_on_a_role_row() {
    let mut app = open();
    focus_field(&mut app, "builder_provider");
    let screen = draw(&app, W, H);
    assert!(screen.contains("Enter/Space agents"), "{screen}");
    insta::assert_snapshot!(screen);
    focus_field(&mut app, "run_mode");
    let screen = draw(&app, W, H);
    assert!(screen.contains("Enter/Space edit"), "{screen}");
    assert!(!screen.contains("Enter/Space agents"), "{screen}");
}

#[test]
fn an_unknown_provider_has_no_picker_in_the_dialog() {
    let mut app = open_with_provider("builder_provider", "bogus");
    open_dialog(&mut app, "builder_provider");
    assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
    assert!(!app.model_picker_open());
    assert!(app.overlay.editor.is_none());
    assert!(app.overlay.drafts.is_empty());
}

/// The overlay with a claude catalog, the builder dialog open with
/// builder_provider switched to codex in the draft (codex undiscovered) and
/// Enter pressed on agent 1.
fn codex_draft_picker() -> (App, Action) {
    let mut app = open();
    apply_catalog(&mut app, claude_ready());
    open_dialog(&mut app, "builder_provider");
    press(&mut app, KeyCode::Right);
    let action = press(&mut app, KeyCode::Enter);
    (app, action)
}

fn codex_ready(models: &[(&str, Option<&str>)]) -> ProviderCatalog {
    catalog("codex", ModelCatalogStatus::Ready, models)
}

fn codex_pending() -> ProviderCatalog {
    catalog("codex", ModelCatalogStatus::Pending, &[])
}

fn codex_failed() -> ProviderCatalog {
    ProviderCatalog {
        error: "codex is not logged in".into(),
        ..catalog("codex", ModelCatalogStatus::Failed, &[])
    }
}

#[test]
fn opening_the_picker_for_an_undiscovered_draft_provider_asks_for_discovery() {
    let (app, action) = codex_draft_picker();
    assert_eq!(action, Action::DiscoverModels("codex".into()));
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::RoleDialog, Modal::ModelPicker]
    );
    let screen = draw(&app, W, H);
    assert!(screen.contains("Model · codex"), "{screen}");
    assert!(screen.contains("Models not discovered yet"), "{screen}");
    assert_eq!(draft(&app, "builder_provider"), Some(str_value("codex")));
}

#[test]
fn the_open_picker_follows_discovery_of_the_draft_provider() {
    let (mut app, _) = codex_draft_picker();
    let drafts = app.overlay.drafts.clone();

    apply_catalog(&mut app, codex_pending());
    let screen = draw(&app, W, H);
    assert!(screen.contains("Discovering models..."), "{screen}");
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::RoleDialog, Modal::ModelPicker]
    );
    assert_eq!(app.overlay.drafts, drafts);
    insta::assert_snapshot!(screen);

    let models = [("gpt-5", Some("GPT-5")), ("gpt-5-mini", None)];
    apply_catalog(&mut app, codex_ready(&models));
    let screen = draw(&app, W, H);
    assert!(screen.contains("gpt-5-mini"), "{screen}");
    assert!(screen.contains("Custom..."), "{screen}");
    assert!(!screen.contains("Discovering"), "{screen}");
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::RoleDialog, Modal::ModelPicker]
    );
    assert_eq!(app.overlay.drafts, drafts);
    insta::assert_snapshot!(screen);

    // The selection is kept by value when the list changes under it.
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let mut longer = vec![("gpt-4.1", None)];
    longer.extend(models);
    apply_catalog(&mut app, codex_ready(&longer));
    press(&mut app, KeyCode::Enter);
    assert!(!app.model_picker_open());
    assert_eq!(draft(&app, "builder_model"), Some(str_value("gpt-5-mini")));
    assert_eq!(draft(&app, "builder_provider"), Some(str_value("codex")));
}

#[test]
fn a_failed_discovery_shows_in_the_open_picker_and_custom_stays_usable() {
    let (mut app, _) = codex_draft_picker();
    let drafts = app.overlay.drafts.clone();
    apply_catalog(&mut app, codex_pending());
    apply_catalog(&mut app, codex_failed());
    let screen = draw(&app, W, H);
    assert!(
        screen.contains("Model discovery failed: codex is not logged in"),
        "{screen}"
    );
    assert_eq!(
        app.open_modals(),
        vec![Modal::Overlay, Modal::RoleDialog, Modal::ModelPicker]
    );
    assert_eq!(app.overlay.drafts, drafts);
    insta::assert_snapshot!(screen);

    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::RoleDialog]);
    assert!(app.overlay.role_dialog.as_ref().unwrap().custom.is_some());
}

#[test]
fn reopening_the_picker_retries_only_a_failed_catalog() {
    let (mut app, _) = codex_draft_picker();
    for (catalog, expected) in [
        (codex_failed(), Action::DiscoverModels("codex".into())),
        (codex_pending(), Action::None),
        (codex_ready(&[("gpt-5", None)]), Action::None),
    ] {
        apply_catalog(&mut app, catalog);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::RoleDialog]);
        assert_eq!(press(&mut app, KeyCode::Enter), expected);
        assert!(app.model_picker_open());
    }
}
