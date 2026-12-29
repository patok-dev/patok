//! The Agents section's role table and the role dialog: the pure state and
//! key/mouse handling behind the settings overlay's per-role agent editing
//! (SPEC section 8). The overlay's row model carries one summary row per role
//! (`FieldKind::Role`); Enter, Space or a click on it opens this dialog, which
//! edits the role's whole agent list -- agent 1 (the `<role>_provider` /
//! `<role>_model` pair, marked "lead") followed by the `<role>_extra_agents`
//! entries -- as drafts, exactly like the overlay's own rows. Nothing is
//! applied or persisted until the overlay's close dialog saves.

use std::cell::Cell;
use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use patok_config::{AgentEntry, EnumSpelling, SettingValue};
use patok_providers::ProviderName;
use ratatui::layout::Rect;

use crate::app::{Action, App};
use crate::hit::{close_clicked, footer_button_code, settings_row_at};
use crate::modal::{Modal, ModalLayer};
use crate::overlay::{SettingsOverlay, scroll_offset};

/// One role of the Agents section: its display title and the config keys its
/// agents live under. The order is the section's display order.
pub(crate) struct RoleSpec {
    /// The summary row's label and the dialog's title word.
    pub title: &'static str,
    /// Agent 1's provider key.
    pub provider: &'static str,
    /// Agent 1's model key.
    pub model: &'static str,
    /// The extra-agents list key; `None` for the builder, which has no extras.
    pub extras: Option<&'static str>,
}

/// The five roles, in the Agents section's display order.
pub(crate) const ROLES: [RoleSpec; 5] = [
    RoleSpec {
        title: "Research",
        provider: "research_provider",
        model: "research_model",
        extras: Some("research_extra_agents"),
    },
    RoleSpec {
        title: "Planner",
        provider: "planner_provider",
        model: "planner_model",
        extras: Some("planner_extra_agents"),
    },
    RoleSpec {
        title: "Builder",
        provider: "builder_provider",
        model: "builder_model",
        extras: None,
    },
    RoleSpec {
        title: "Reviewer",
        provider: "reviewer_provider",
        model: "reviewer_model",
        extras: Some("reviewer_extra_agents"),
    },
    RoleSpec {
        title: "Discovery",
        provider: "discovery_provider",
        model: "discovery_model",
        extras: Some("discovery_extra_agents"),
    },
];

/// The explanation shown under the agent rows of every role but the builder's.
pub(crate) const PARALLEL_EXPLANATION: &str =
    "All agents run in parallel, then agent 1 merges the results.";

/// The role dialog's state (SPEC section 8): which role it edits, the focused
/// agent, its status line, the custom-model text buffer (while "Custom..." is
/// open) and the rects its mouse hit-testing reads. Whether it is open lives
/// on the modal stack; the overlay owns this state.
pub struct RoleDialog {
    /// The role index into [`ROLES`].
    pub role: usize,
    /// The focused agent: 0 is agent 1, 1 and up are the extras entries.
    pub focus: usize,
    /// A one-line message in the dialog's status line.
    pub status: Option<String>,
    /// The custom-model buffer while the picker's "Custom..." entry is open;
    /// it edits the focused agent's model. The overlay's own inline editor
    /// cannot serve here: it is keyed by a `&'static str` field and drawn on
    /// an overlay row, and a list entry has neither.
    pub custom: Option<String>,
    /// The agent rows' scroll offset; the renderer clamps it into range.
    pub scroll: Cell<usize>,
    /// The agent rows' area rect at the last render; the row hit-test and the
    /// viewport height read it.
    pub list: Cell<Rect>,
    /// The dialog's close button rect at the last render; a click on it runs
    /// the dialog's Esc key.
    pub close: Cell<Rect>,
    /// The dialog's bottom line rect at the last render; the Done button's
    /// mouse hit-testing reads it.
    pub footer: Cell<Rect>,
}

impl RoleDialog {
    /// A fresh dialog for `role`, focused on agent 1.
    fn new(role: usize) -> Self {
        Self {
            role,
            focus: 0,
            status: None,
            custom: None,
            scroll: Cell::new(0),
            list: Cell::new(Rect::default()),
            close: Cell::new(Rect::default()),
            footer: Cell::new(Rect::default()),
        }
    }
}

/// The role's agent list as the dialog shows it: agent 1 from the
/// `<role>_provider` / `<role>_model` keys, then the `<role>_extra_agents`
/// entries, each value taken from the draft first and then the engine
/// readout. The readout is deduplicated by the engine, so the list can be
/// shorter than what the config files hold.
pub(crate) fn role_agents(overlay: &SettingsOverlay, role: usize) -> Vec<AgentEntry> {
    let spec = &ROLES[role];
    let text = |key: &str| {
        overlay
            .drafts
            .get(key)
            .or_else(|| overlay.readout.get(key))
            .and_then(SettingValue::as_str)
            .unwrap_or("")
            .to_string()
    };
    let mut agents = vec![AgentEntry {
        provider: text(spec.provider),
        model: text(spec.model),
    }];
    if let Some(key) = spec.extras {
        let extras = match overlay.drafts.get(key).or_else(|| overlay.readout.get(key)) {
            Some(SettingValue::Agents(list)) => list.clone(),
            _ => Vec::new(),
        };
        agents.extend(extras);
    }
    agents
}

/// The override source that makes an agent row read-only, if any: agent 1 is
/// read-only when its provider **or** model key is overridden, agents 2 and up
/// when the extras list key is.
pub(crate) fn agent_override_source(
    overrides: &BTreeMap<String, String>,
    role: usize,
    index: usize,
) -> Option<&str> {
    let spec = &ROLES[role];
    if index == 0 {
        overrides
            .get(spec.provider)
            .or_else(|| overrides.get(spec.model))
            .map(String::as_str)
    } else {
        spec.extras
            .and_then(|key| overrides.get(key).map(String::as_str))
    }
}

/// The one write path every dialog edit goes through: it takes the role's
/// whole agent list as the dialog now shows it and writes the drafts. Agent
/// 1's pair goes to the `<role>_provider` / `<role>_model` keys when agent 1
/// itself was edited (`agent1_edited`); the extras go to the list key whenever
/// the list is writable.
///
/// The extras are drafted even when only agent 1 changed, and even unchanged
/// or empty: the engine's readout is deduplicated, but the config files may
/// still hold a hidden duplicate that a changed agent 1 would bring back, so
/// the files must match what the dialog showed. This can copy a list inherited
/// from `config.toml` into `config.local.toml`; that is intended.
pub(crate) fn write_role_agents(
    overlay: &mut SettingsOverlay,
    overrides: &BTreeMap<String, String>,
    role: usize,
    agents: &[AgentEntry],
    agent1_edited: bool,
) {
    let spec = &ROLES[role];
    if agent1_edited {
        overlay.drafts.insert(
            spec.provider.to_string(),
            SettingValue::Str(agents[0].provider.clone()),
        );
        overlay.drafts.insert(
            spec.model.to_string(),
            SettingValue::Str(agents[0].model.clone()),
        );
    }
    if let Some(key) = spec.extras
        && !overrides.contains_key(key)
    {
        overlay
            .drafts
            .insert(key.to_string(), SettingValue::Agents(agents[1..].to_vec()));
    }
}

/// Opens the role dialog for `role` over the settings overlay. A refused push
/// (another modal already open) is a no-op. Overridden roles still open: the
/// dialog's read-only rows name their source.
pub(crate) fn open_role_dialog(app: &mut App, role: usize) -> Action {
    if !app.modals.push(Modal::RoleDialog) {
        return Action::None;
    }
    app.overlay.role_dialog = Some(RoleDialog::new(role));
    Action::None
}

/// Closes the role dialog, keeping the drafts: Esc, q, the Done button and the
/// title row's [x] all run this path.
pub(crate) fn close_role_dialog(app: &mut App) -> Action {
    app.modals.pop(Modal::RoleDialog);
    app.overlay.role_dialog = None;
    Action::None
}

/// A bare key press of `code`, the form the mouse handlers forward to the key
/// path with.
fn bare(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The dialog's `(role, focus)` while it is open.
fn dialog_target(app: &App) -> Option<(usize, usize)> {
    app.overlay
        .role_dialog
        .as_ref()
        .map(|dialog| (dialog.role, dialog.focus))
}

/// Moves the focused agent by `delta`, clamped into the list, and scrolls the
/// rows viewport to keep it visible with the overlay's margin band.
fn move_focus(app: &mut App, delta: isize) -> Action {
    let Some((role, focus)) = dialog_target(app) else {
        return Action::None;
    };
    let len = role_agents(&app.overlay, role).len();
    let focus = focus
        .saturating_add_signed(delta)
        .min(len.saturating_sub(1));
    focus_agent(app, focus);
    Action::None
}

/// Puts the focus on agent `index` and follows it with the scroll offset.
fn focus_agent(app: &mut App, index: usize) {
    let Some(dialog) = app.overlay.role_dialog.as_ref() else {
        return;
    };
    let role = dialog.role;
    let len = role_agents(&app.overlay, role).len();
    let height = usize::from(dialog.list.get().height);
    let current = dialog.scroll.get();
    if let Some(dialog) = app.overlay.role_dialog.as_mut() {
        dialog.focus = index.min(len.saturating_sub(1));
        dialog
            .scroll
            .set(scroll_offset(dialog.focus, len, height, current));
    }
}

/// Left/Right (and h/l): cycle the focused agent's provider through
/// [`ProviderName::SPELLINGS`]. The cycle compares [`ProviderKind`]s, not
/// spellings, so an alias such as `mistral` counts as `vibe` and cycles from
/// its kind's position; a change of kind resets the model to `""`, the new
/// provider's default (a model id belongs to the provider it was picked for).
/// Read-only rows ignore the edit.
fn cycle_provider(app: &mut App, step: isize) -> Action {
    let Some((role, index)) = dialog_target(app) else {
        return Action::None;
    };
    if agent_override_source(&app.daemon_overrides, role, index).is_some() {
        return Action::None;
    }
    let agents = role_agents(&app.overlay, role);
    let Some(agent) = agents.get(index) else {
        return Action::None;
    };
    let current_kind = ProviderName::parse(&agent.provider).and_then(ProviderName::kind);
    let spellings = ProviderName::SPELLINGS;
    let now = spellings
        .iter()
        .position(|spelling| {
            ProviderName::parse(spelling).and_then(ProviderName::kind) == current_kind
        })
        .unwrap_or(0);
    let next = spellings[((now as isize + step).rem_euclid(spellings.len() as isize)) as usize];
    let next_kind = ProviderName::parse(next).and_then(ProviderName::kind);
    let mut agents = agents;
    agents[index].provider = next.to_string();
    if next_kind != current_kind {
        agents[index].model = String::new();
    }
    write_role_agents(
        &mut app.overlay,
        &app.daemon_overrides,
        role,
        &agents,
        index == 0,
    );
    Action::None
}

/// Enter: open the model picker for the focused agent. A provider without
/// model selection shows `—` in the dialog and has no picker; an unknown
/// provider has none either. Read-only rows ignore the edit.
fn open_picker_for_focused(app: &mut App) -> Action {
    let Some((role, index)) = dialog_target(app) else {
        return Action::None;
    };
    if agent_override_source(&app.daemon_overrides, role, index).is_some() {
        return Action::None;
    }
    let agents = role_agents(&app.overlay, role);
    let Some(agent) = agents.get(index) else {
        return Action::None;
    };
    let Some(kind) = ProviderName::parse(&agent.provider).and_then(ProviderName::kind) else {
        return Action::None;
    };
    if !kind.info().supports_model_selection {
        return Action::None;
    }
    app.open_model_picker(role, index, kind.info().slug, &agent.model)
}

/// The custom-model buffer's keys, while it is open: typing edits, Backspace
/// and Ctrl+U work, Enter commits the trimmed value as a draft, Esc cancels,
/// and everything else is swallowed.
fn custom_buffer_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Action {
    match key.code {
        KeyCode::Esc => {
            if let Some(dialog) = app.overlay.role_dialog.as_mut() {
                dialog.custom = None;
                dialog.status = None;
            }
        }
        KeyCode::Enter => {
            let Some((role, index)) = dialog_target(app) else {
                return Action::None;
            };
            let value = app
                .overlay
                .role_dialog
                .as_ref()
                .and_then(|dialog| dialog.custom.as_deref())
                .unwrap_or("")
                .trim()
                .to_string();
            // An override can have arrived while the buffer was open.
            if agent_override_source(&app.daemon_overrides, role, index).is_none() {
                let mut agents = role_agents(&app.overlay, role);
                if let Some(agent) = agents.get_mut(index) {
                    agent.model = value;
                    write_role_agents(
                        &mut app.overlay,
                        &app.daemon_overrides,
                        role,
                        &agents,
                        index == 0,
                    );
                }
            }
            if let Some(dialog) = app.overlay.role_dialog.as_mut() {
                dialog.custom = None;
                dialog.status = None;
            }
        }
        KeyCode::Backspace => {
            if let Some(buffer) = app
                .overlay
                .role_dialog
                .as_mut()
                .and_then(|dialog| dialog.custom.as_mut())
            {
                buffer.pop();
            }
        }
        KeyCode::Char('u') if ctrl => {
            if let Some(buffer) = app
                .overlay
                .role_dialog
                .as_mut()
                .and_then(|dialog| dialog.custom.as_mut())
            {
                buffer.clear();
            }
        }
        KeyCode::Char(c) if !ctrl => {
            if let Some(buffer) = app
                .overlay
                .role_dialog
                .as_mut()
                .and_then(|dialog| dialog.custom.as_mut())
            {
                buffer.push(c);
            }
        }
        _ => {}
    }
    Action::None
}

/// The role dialog's keys: Up/Down and j/k move, Left/Right and h/l cycle the
/// focused agent's provider, Enter opens the model picker, Esc (also q) pops
/// the dialog and keeps the drafts. While the custom-model buffer is open it
/// is modal like the overlay's inline editor and takes every key first.
pub(crate) fn role_dialog_key(app: &mut App, key: KeyEvent) -> Action {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if app
        .overlay
        .role_dialog
        .as_ref()
        .is_some_and(|dialog| dialog.custom.is_some())
    {
        return custom_buffer_key(app, key, ctrl);
    }
    // hjkl alias the arrows, the overlay's convention.
    let code = match key.code {
        KeyCode::Char('h') if !ctrl => KeyCode::Left,
        KeyCode::Char('j') if !ctrl => KeyCode::Down,
        KeyCode::Char('k') if !ctrl => KeyCode::Up,
        KeyCode::Char('l') if !ctrl => KeyCode::Right,
        code => code,
    };
    match code {
        KeyCode::Up => move_focus(app, -1),
        KeyCode::Down => move_focus(app, 1),
        KeyCode::Left => cycle_provider(app, -1),
        KeyCode::Right => cycle_provider(app, 1),
        KeyCode::Enter => open_picker_for_focused(app),
        KeyCode::Esc | KeyCode::Char('q') if !ctrl => close_role_dialog(app),
        _ => Action::None,
    }
}

/// The role dialog's mouse handling: the title row's [x] and the Done button
/// run the dialog's Esc key (keeping the drafts), a pointer move or a left
/// click on an agent row focuses it -- a click does **not** open the picker --
/// and the wheel scrolls the rows. While the custom-model buffer is open, row
/// actions are swallowed. Everything else is swallowed.
pub(crate) fn role_dialog_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let Some(dialog) = app.overlay.role_dialog.as_ref() else {
        return Action::None;
    };
    if close_clicked(&mouse, dialog.close.get()) {
        return role_dialog_key(app, bare(KeyCode::Esc));
    }
    let buttons = Modal::RoleDialog.buttons(app);
    if let Some(code) = footer_button_code(&mouse, dialog.footer.get(), &buttons) {
        return role_dialog_key(app, bare(code));
    }
    if dialog.custom.is_some() {
        return Action::None;
    }
    let position = ratatui::layout::Position::new(mouse.column, mouse.row);
    let len = role_agents(&app.overlay, dialog.role).len();
    let row = settings_row_at(position, dialog.list.get(), dialog.scroll.get(), len);
    match mouse.kind {
        MouseEventKind::Moved => {
            if let Some(index) = row {
                focus_agent(app, index);
            }
        }
        MouseEventKind::ScrollUp => {
            if let Some(dialog) = app.overlay.role_dialog.as_mut() {
                let height = usize::from(dialog.list.get().height);
                let max = len.saturating_sub(height);
                dialog
                    .scroll
                    .set(dialog.scroll.get().saturating_sub(1).min(max));
            }
        }
        MouseEventKind::ScrollDown => {
            if let Some(dialog) = app.overlay.role_dialog.as_mut() {
                let height = usize::from(dialog.list.get().height);
                let max = len.saturating_sub(height);
                dialog
                    .scroll
                    .set(dialog.scroll.get().saturating_add(1).min(max));
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(index) = row {
                // A click focuses the row only; Enter opens the picker.
                focus_agent(app, index);
            }
        }
        _ => {}
    }
    Action::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::{Entry, FieldKind};
    use patok_core::event::{Phase, Snapshot};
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
                recent: vec![],
            },
            "0.1.0".into(),
        )
    }

    /// An app with the settings overlay open over a readout of every role's
    /// provider and model, plus `extras` lists for the roles that have them.
    fn open_app(settings: &[(&str, SettingValue)]) -> App {
        let mut app = app();
        for (key, value) in settings {
            app.settings.insert((*key).into(), value.clone());
        }
        app.open_settings();
        app
    }

    fn str(value: &str) -> SettingValue {
        SettingValue::Str(value.into())
    }

    fn agents(entries: &[(&str, &str)]) -> SettingValue {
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

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.on_key(bare(code))
    }

    /// Opens the role dialog from the summary row of `provider_key`.
    fn open_dialog(app: &mut App, provider_key: &str) {
        let index = app
            .overlay
            .visible()
            .iter()
            .position(|entry| matches!(entry, Entry::Row(row) if row.key == provider_key))
            .unwrap_or_else(|| panic!("`{provider_key}` is not visible"));
        app.overlay.focus = index;
        assert_eq!(press(app, KeyCode::Enter), Action::None);
        assert!(app.modals.contains(Modal::RoleDialog));
    }

    fn draft(app: &App, key: &str) -> Option<SettingValue> {
        app.overlay.drafts.get(key).cloned()
    }

    #[test]
    fn the_role_table_is_the_sections_order_with_the_builder_lacking_extras() {
        let titles: Vec<&str> = ROLES.iter().map(|role| role.title).collect();
        assert_eq!(
            titles,
            ["Research", "Planner", "Builder", "Reviewer", "Discovery"]
        );
        for (index, role) in ROLES.iter().enumerate() {
            let name = role.title.to_lowercase();
            assert_eq!(role.provider, format!("{name}_provider"));
            assert_eq!(role.model, format!("{name}_model"));
            match role.extras {
                Some(key) => assert_eq!(key, format!("{name}_extra_agents"), "{index}"),
                None => assert_eq!(index, 2, "only the builder lacks extras"),
            }
        }
    }

    #[test]
    fn the_dialog_lists_agent_1_then_the_extras_draft_first() {
        let app = open_app(&[
            ("reviewer_provider", str("claude")),
            ("reviewer_model", str("opus")),
            (
                "reviewer_extra_agents",
                agents(&[("codex", "gpt-5"), ("vibe", "")]),
            ),
        ]);
        let list = role_agents(&app.overlay, 3);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].provider, "claude");
        assert_eq!(list[0].model, "opus");
        assert_eq!(list[1].provider, "codex");
        assert_eq!(list[2].provider, "vibe");
        // A draft wins over the readout, entry by entry.
        let mut app = open_app(&[
            ("reviewer_provider", str("claude")),
            ("reviewer_model", str("opus")),
            ("reviewer_extra_agents", agents(&[("codex", "gpt-5")])),
        ]);
        app.overlay
            .drafts
            .insert("reviewer_model".into(), str("sonnet"));
        app.overlay.drafts.insert(
            "reviewer_extra_agents".into(),
            agents(&[("codex", "gpt-5"), ("claude", "haiku")]),
        );
        let list = role_agents(&app.overlay, 3);
        assert_eq!(list[0].model, "sonnet");
        assert_eq!(list.len(), 3);
        assert_eq!(list[2].model, "haiku");
        // The builder has no extras, whatever the readout holds.
        let app = open_app(&[("builder_extra_agents", agents(&[("codex", "")]))]);
        assert_eq!(role_agents(&app.overlay, 2).len(), 1);
    }

    #[test]
    fn enter_and_space_on_a_role_row_open_the_dialog_overridden_or_not() {
        let mut app = open_app(&[("builder_provider", str("claude"))]);
        app.daemon_overrides
            .insert("builder_provider".into(), "project".into());
        open_dialog(&mut app, "builder_provider");
        assert_eq!(
            app.open_modals(),
            vec![Modal::Overlay, Modal::RoleDialog],
            "an overridden role still opens"
        );
        // Left and Right do nothing on the summary row.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        let index = app
            .overlay
            .visible()
            .iter()
            .position(|entry| matches!(entry, Entry::Row(row) if row.key == "builder_provider"))
            .unwrap();
        app.overlay.focus = index;
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert_eq!(press(&mut app, KeyCode::Left), Action::None);
        assert!(app.overlay.drafts.is_empty());
        assert!(!app.modals.contains(Modal::RoleDialog));
        // Space opens it too.
        assert_eq!(press(&mut app, KeyCode::Char(' ')), Action::None);
        assert!(app.modals.contains(Modal::RoleDialog));
    }

    #[test]
    fn cycling_resets_only_the_focused_agents_model() {
        let mut app = open_app(&[
            ("reviewer_provider", str("claude")),
            ("reviewer_model", str("opus")),
            (
                "reviewer_extra_agents",
                agents(&[("codex", "gpt-5"), ("claude", "sonnet")]),
            ),
        ]);
        open_dialog(&mut app, "reviewer_provider");
        // Focus agent 2 (index 1) and cycle its provider codex -> vibe.
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        // Only the extras list is drafted; agent 1's keys are untouched, and
        // the other extra is unchanged.
        assert_eq!(draft(&app, "reviewer_provider"), None);
        assert_eq!(draft(&app, "reviewer_model"), None);
        assert_eq!(
            draft(&app, "reviewer_extra_agents"),
            Some(agents(&[("vibe", ""), ("claude", "sonnet")]))
        );
        // Cycling agent 1 resets its model and also drafts the shown list.
        press(&mut app, KeyCode::Up);
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert_eq!(draft(&app, "reviewer_provider"), Some(str("codex")));
        assert_eq!(draft(&app, "reviewer_model"), Some(str("")));
        assert_eq!(
            draft(&app, "reviewer_extra_agents"),
            Some(agents(&[("vibe", ""), ("claude", "sonnet")]))
        );
    }

    #[test]
    fn cycling_from_an_alias_starts_at_its_kinds_position() {
        // `mistral` is the alias of `vibe`: the kind comparison finds vibe's
        // position, so Right wraps to claude instead of stepping to codex.
        let mut app = open_app(&[
            ("builder_provider", str("mistral")),
            ("builder_model", str("x")),
        ]);
        open_dialog(&mut app, "builder_provider");
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert_eq!(draft(&app, "builder_provider"), Some(str("claude")));
        // The kind changed (vibe -> claude), so the model resets.
        assert_eq!(draft(&app, "builder_model"), Some(str("")));
        // Left from claude wraps to vibe, the alias's canonical spelling.
        assert_eq!(press(&mut app, KeyCode::Left), Action::None);
        assert_eq!(draft(&app, "builder_provider"), Some(str("vibe")));
    }

    #[test]
    fn read_only_rows_ignore_edits() {
        let mut app = open_app(&[
            ("reviewer_provider", str("claude")),
            ("reviewer_model", str("opus")),
            ("reviewer_extra_agents", agents(&[("codex", "gpt-5")])),
        ]);
        // Agent 1 is read-only when its model key is overridden.
        app.daemon_overrides
            .insert("reviewer_model".into(), "project".into());
        open_dialog(&mut app, "reviewer_provider");
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(app.overlay.drafts.is_empty());
        assert!(!app.model_picker_open());
        // Agents 2 and up are read-only when the list key is overridden.
        let mut app = open_app(&[
            ("reviewer_provider", str("claude")),
            ("reviewer_extra_agents", agents(&[("codex", "gpt-5")])),
        ]);
        app.daemon_overrides
            .insert("reviewer_extra_agents".into(), "project".into());
        open_dialog(&mut app, "reviewer_provider");
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert!(app.overlay.drafts.is_empty());
        // Agent 1 stays editable while only the list is overridden.
        press(&mut app, KeyCode::Up);
        assert_eq!(press(&mut app, KeyCode::Right), Action::None);
        assert_eq!(draft(&app, "reviewer_provider"), Some(str("codex")));
        assert_eq!(
            draft(&app, "reviewer_extra_agents"),
            None,
            "the list is read-only"
        );
    }

    #[test]
    fn esc_and_done_keep_the_drafts_and_discard_drops_them() {
        let mut app = open_app(&[
            ("builder_provider", str("claude")),
            ("builder_model", str("opus")),
        ]);
        open_dialog(&mut app, "builder_provider");
        press(&mut app, KeyCode::Right);
        assert!(app.overlay.dirty());
        // Esc pops the dialog, drafts kept.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.open_modals(), vec![Modal::Overlay]);
        assert!(app.overlay.dirty());
        // The overlay's own Esc now asks about the drafts; Discard drops them.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.confirm_open());
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::CloseSettings);
        assert!(app.overlay.drafts.is_empty());
        // Save emits the provider and model changes through the role row.
        let mut app = open_app(&[
            ("builder_provider", str("claude")),
            ("builder_model", str("opus")),
        ]);
        open_dialog(&mut app, "builder_provider");
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Esc);
        let pending: Vec<(String, SettingValue)> = app
            .overlay
            .pending()
            .into_iter()
            .map(|(_, key, value)| (key, value))
            .collect();
        assert_eq!(
            pending,
            vec![
                ("builder_provider".to_string(), str("codex")),
                ("builder_model".to_string(), str("")),
            ]
        );
    }

    #[test]
    fn a_provider_without_model_selection_has_no_picker() {
        let mut app = open_app(&[("builder_provider", str("vibe"))]);
        open_dialog(&mut app, "builder_provider");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(!app.model_picker_open());
        assert!(app.overlay.drafts.is_empty());
        // An unknown provider has no picker either.
        let mut app = open_app(&[("builder_provider", str("bogus"))]);
        open_dialog(&mut app, "builder_provider");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(!app.model_picker_open());
    }

    #[test]
    fn writing_agent_1_also_drafts_the_shown_list_even_when_empty() {
        // The files must match what the dialog showed: changing agent 1 drafts
        // the extras list as shown, even when it is empty.
        let mut app = open_app(&[("research_provider", str("claude"))]);
        open_dialog(&mut app, "research_provider");
        press(&mut app, KeyCode::Right);
        assert_eq!(
            draft(&app, "research_extra_agents"),
            Some(SettingValue::Agents(vec![]))
        );
        // The builder never drafts a list: it has no extras key.
        let mut app = open_app(&[("builder_provider", str("claude"))]);
        open_dialog(&mut app, "builder_provider");
        press(&mut app, KeyCode::Right);
        assert_eq!(draft(&app, "builder_extra_agents"), None);
    }

    #[test]
    fn the_custom_buffer_commits_the_trimmed_value_to_the_focused_agent() {
        let mut app = open_app(&[
            ("reviewer_provider", str("claude")),
            ("reviewer_extra_agents", agents(&[("codex", "gpt-5")])),
        ]);
        open_dialog(&mut app, "reviewer_provider");
        press(&mut app, KeyCode::Down);
        // Open the buffer the way the picker's Custom entry does.
        {
            let dialog = app.overlay.role_dialog.as_mut().unwrap();
            dialog.custom = Some("gpt-5".to_string());
            dialog.status = Some("Custom model -- Enter commits, Esc cancels".to_string());
        }
        // Typing edits; Backspace and Ctrl+U work.
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(
            app.overlay.role_dialog.as_ref().unwrap().custom.as_deref(),
            Some("gpt-5x")
        );
        press(&mut app, KeyCode::Backspace);
        assert_eq!(
            app.overlay.role_dialog.as_ref().unwrap().custom.as_deref(),
            Some("gpt-5")
        );
        // Esc cancels without a draft.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.overlay.role_dialog.as_ref().unwrap().custom.is_none());
        assert!(app.overlay.drafts.is_empty());
        assert!(app.modals.contains(Modal::RoleDialog));
        // Reopen and commit: the trimmed value lands on agent 2 only.
        {
            let dialog = app.overlay.role_dialog.as_mut().unwrap();
            dialog.custom = Some("  gpt-5-mini  ".to_string());
        }
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(
            draft(&app, "reviewer_extra_agents"),
            Some(agents(&[("codex", "gpt-5-mini")]))
        );
        assert_eq!(draft(&app, "reviewer_provider"), None);
        assert_eq!(draft(&app, "reviewer_model"), None);
    }

    #[test]
    fn the_summary_row_expands_into_its_three_keys_in_pending() {
        let mut app = open_app(&[]);
        app.overlay
            .drafts
            .insert("research_model".into(), str("opus"));
        app.overlay
            .drafts
            .insert("research_extra_agents".into(), agents(&[("codex", "")]));
        app.overlay
            .drafts
            .insert("plan_enabled".into(), SettingValue::Bool(true));
        let keys: Vec<String> = app
            .overlay
            .pending()
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        assert_eq!(
            keys,
            ["research_model", "research_extra_agents", "plan_enabled",]
        );
        // A role row's own key is the provider key; a draft on it is found too.
        let mut app = open_app(&[]);
        app.overlay
            .drafts
            .insert("builder_provider".into(), str("vibe"));
        let keys: Vec<String> = app
            .overlay
            .pending()
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        assert_eq!(keys, ["builder_provider"]);
        // The row kind is Role, and the section carries five role rows.
        let rows: Vec<&crate::overlay::Row> = crate::overlay::SECTIONS[0].rows.iter().collect();
        assert_eq!(rows.len(), 5);
        assert!(
            rows.iter()
                .all(|row| matches!(row.kind, FieldKind::Role(_)))
        );
    }
}
