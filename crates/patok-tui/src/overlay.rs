//! The settings overlay: a row model over the
//! configuration that exists after T13.1 and T14.1, whose daemon rows are built from
//! the core field registry (only the grouping and order are written here), plus the
//! pure interaction state --
//! focus, collapsible sections, the inline editor, the unsaved-changes dialog, the
//! draft map and the status line. Editing a value only updates the draft map in this
//! state; nothing is applied or persisted until the user picks save in the close
//! dialog, and the driver (`run.rs`) then runs every drafted change through the
//! settings-change flow (daemon-schema fields via the engine, tui-schema fields
//! directly by the shell). The help box (T85.1) carries no text of its own: it
//! routes the focused entry through the owning schema's registry in `patok-config`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use patok_config::{
    AgentEntry, EnumSpelling, FieldKind as CoreFieldKind, SettingValue, Theme, UpdateChannel,
    daemon_field, daemon_help, daemon_label, tui_help,
};
use patok_providers::{ProviderKind, ProviderName};
use ratatui::layout::Rect;

use crate::app::Action;
use crate::choice::{Choice, ChoiceKey, choice_key};
use crate::modal::{Modal, ModalStack};

/// Which schema a field belongs to, and so who applies a change to it: daemon fields go through the engine, tui fields are the shell's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    Daemon,
    Tui,
}

/// A numeric field's accepted shape (checked inline before a change is submitted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Number {
    /// A whole number, at most `u32::MAX` (the wire cases carry u32).
    Uint,
    /// A whole number of seconds greater than zero, at most `u32::MAX`.
    PositiveUint,
    /// A number in 0.0..=1.0.
    Float,
}

/// A row's field kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A report line; no editor.
    ReadOnly,
    /// A checkbox toggled with Enter or Space.
    Bool,
    /// An enumerated field cycled with Left, Right or Enter; the accepted spellings in
    /// cycle order.
    Enum(&'static [&'static str]),
    /// A number edited inline with Enter to save and Ctrl+U to clear.
    Number(Number),
    /// Free text edited inline; the empty string clears an optional field.
    Text,
    /// A list of agents for a role; Enter to add a new agent.
    Agents,
    /// The remove button for an agent entry.
    RemoveAgent,
}

/// One editable (or read-only) field of the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: &'static str,
    pub label: &'static str,
    pub schema: Schema,
    pub kind: FieldKind,
    /// When the row drops out of the visible list (T3.2); `None` keeps it always.
    pub hide: Option<HideWhen>,
    /// For agent sub-rows (provider, model, remove), the slot within the parent
    /// `<role>_extra_agents` list row. `None` for non-agent rows.
    pub agent: Option<AgentSlot>,
}

/// When a row drops out of the visible list (T3.2): evaluated against the
/// overlay's draft, falling back to the engine readout, on every `visible()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HideWhen {
    /// Hidden while the named provider row holds a provider whose catalog entry
    /// lacks `supports_model_selection` (a `<role>_model` row under its
    /// `<role>_provider`).
    ProviderLacksModelSelection(&'static str),
}

/// One agent slot for a role's extra agents list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentSlot {
    /// The index of the agent in the list (0-indexed).
    pub index: usize,
    /// Which part of the agent entry this row represents.
    pub part: AgentPart,
}

/// Which part of an agent entry a row represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPart {
    /// The provider of the agent.
    Provider,
    /// The model of the agent.
    Model,
    /// The remove button for the agent.
    Remove,
}

/// One collapsible section and its rows. The `group` id is the key the help
/// box (T85.1) looks the section's description up by in the owning schema's
/// registry -- stable and independent of the display `title`.
pub struct Section {
    pub title: &'static str,
    /// The section's fold state when the overlay opens.
    pub expanded: bool,
    /// The group id the section's help text is registered under (T85.1).
    pub group: &'static str,
    /// The section's rows, built once at first use: the daemon rows read the core
    /// field registry, which is not available in a `const` context.
    pub rows: &'static LazyLock<Vec<Row>>,
}

// The row model mirrors the core field table (`DAEMON_FIELDS` in `patok-config`, the
// single source of truth for the daemon settings): every daemon row below is built
// by `daemon_row` from the registry entry its key names -- the label and the editor
// kind come from the table, the help text routes through the registry in
// `help_for` -- so only the section grouping and the display order are written
// here, and the drift test in `crate::settings`
// (`every_daemon_field_has_an_overlay_row_and_round_trips_the_wire`) fails the
// build if a row, a mapper arm or an editor kind disagrees with the registry.
// Deliberate exclusions: the composite key (`stages` -- no single-value
// editor) and `agent_pane_split` (the TUI has a fixed split and no dragging). The two
// read-only report rows (`engine_version`, `shell_version`) report engine and shell
// state instead of a setting; the display section is the shell's own tui schema, so
// its rows stay literal. A `<role>_model` row carries a hide rule (T3.2): it stays in
// the section (so the drift test is unaffected) but drops out of the visible list while
// its role's provider cannot select a model.

/// The overlay editor kind the core registry kind calls for: the one mapping from
/// the field table's kind to the row model's editor, shared by [`daemon_row`] below
/// and the drift test in `crate::settings`, so the rows and the test cannot
/// disagree about what a kind edits.
pub(crate) fn overlay_kind(kind: &CoreFieldKind) -> FieldKind {
    match kind {
        CoreFieldKind::Bool => FieldKind::Bool,
        CoreFieldKind::Uint | CoreFieldKind::Range(..) => FieldKind::Number(Number::Uint),
        CoreFieldKind::PositiveUint => FieldKind::Number(Number::PositiveUint),
        CoreFieldKind::FloatRange(..) => FieldKind::Number(Number::Float),
        CoreFieldKind::Str | CoreFieldKind::OptStr | CoreFieldKind::FreeStr => FieldKind::Text,
        CoreFieldKind::Enum(accepted) => FieldKind::Enum(accepted),
        CoreFieldKind::Provider => FieldKind::Enum(ProviderName::SPELLINGS),
        CoreFieldKind::Composite | CoreFieldKind::Selector => {
            unreachable!("composite keys are not registry fields")
        }
        CoreFieldKind::Agents => FieldKind::Agents,
    }
}

/// One daemon-schema row, built from the core field registry: the key names the
/// entry, and its table entry supplies the label and the editor kind. A key with
/// no registry entry or label is a programming error caught by the registry tests
/// and the drift test, never reachable in a passing build.
fn daemon_row(key: &'static str) -> Row {
    let kind = daemon_field(key).unwrap_or_else(|| panic!("`{key}` has no registry entry"));
    let label = daemon_label(key).unwrap_or_else(|| panic!("`{key}` has no overlay label"));
    Row {
        key,
        label,
        schema: Schema::Daemon,
        kind: overlay_kind(&kind),
        hide: None,
        agent: None,
    }
}

/// A `<role>_model` row, hidden while its role's provider cannot select a model (T3.2).
fn model_row(key: &'static str, provider: &'static str) -> Row {
    Row {
        hide: Some(HideWhen::ProviderLacksModelSelection(provider)),
        agent: None,
        ..daemon_row(key)
    }
}

/// The `<role>_model` row paired with the provider row `provider_key`: the row
/// whose hide rule reads it. `None` for every non-provider key.
fn paired_model(provider_key: &str) -> Option<&'static str> {
    SECTIONS
        .iter()
        .flat_map(|section| section.rows.iter())
        .find_map(|row| match row.hide {
            Some(HideWhen::ProviderLacksModelSelection(provider)) if provider == provider_key => {
                Some(row.key)
            }
            _ => None,
        })
}

static PROVIDER_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        Row {
            key: "engine_version",
            label: "engine version",
            schema: Schema::Daemon,
            kind: FieldKind::ReadOnly,
            hide: None,
            agent: None,
        },
        Row {
            key: "shell_version",
            label: "shell version",
            schema: Schema::Daemon,
            kind: FieldKind::ReadOnly,
            hide: None,
            agent: None,
        },
        daemon_row("research_provider"),
        model_row("research_model", "research_provider"),
        daemon_row("research_extra_agents"),
        daemon_row("planner_provider"),
        model_row("planner_model", "planner_provider"),
        daemon_row("planner_extra_agents"),
        daemon_row("builder_provider"),
        model_row("builder_model", "builder_provider"),
        daemon_row("builder_extra_agents"),
        daemon_row("reviewer_provider"),
        model_row("reviewer_model", "reviewer_provider"),
        daemon_row("reviewer_extra_agents"),
        daemon_row("discovery_provider"),
        model_row("discovery_model", "discovery_provider"),
        daemon_row("discovery_extra_agents"),
    ]
});

static PIPELINE_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        daemon_row("run_mode"),
        daemon_row("plan_enabled"),
        daemon_row("skip_research_for_simple"),
        daemon_row("skip_review_for_simple"),
        daemon_row("review_confidence_threshold"),
        daemon_row("review_multipass_threshold"),
        daemon_row("groupwise_research"),
        daemon_row("groupwise_plan"),
        daemon_row("groupwise_review"),
        daemon_row("review_in_loop"),
        daemon_row("review_task_severity"),
        daemon_row("review_fix_rounds"),
        daemon_row("confidence_threshold"),
    ]
});

static TIMEOUTS_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        daemon_row("agent_timeout_secs"),
        daemon_row("pause_between_tasks_secs"),
        daemon_row("pause_between_agents_secs"),
        daemon_row("pause_between_cycles_secs"),
        daemon_row("engine_idle_timeout_secs"),
        daemon_row("adaptive_pauses"),
        daemon_row("discovery_cooldown_secs"),
        daemon_row("discovery_cooldown_cap_secs"),
    ]
});

static GIT_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        daemon_row("auto_push_enabled"),
        daemon_row("auto_push_remote"),
    ]
});

static HISTORY_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        daemon_row("history_dir"),
        daemon_row("history_retention_tasks"),
        daemon_row("history_retention_days"),
    ]
});

static DISPLAY_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        Row {
            key: "theme",
            label: "theme",
            schema: Schema::Tui,
            kind: FieldKind::Enum(Theme::SPELLINGS),
            hide: None,
            agent: None,
        },
        Row {
            key: "truecolor",
            label: "truecolor",
            schema: Schema::Tui,
            kind: FieldKind::Enum(&["auto", "on", "off"]),
            hide: None,
            agent: None,
        },
        Row {
            key: "preview_wrap",
            label: "preview wrap",
            schema: Schema::Tui,
            kind: FieldKind::Bool,
            hide: None,
            agent: None,
        },
        Row {
            key: "update_channel",
            label: "update channel",
            schema: Schema::Tui,
            kind: FieldKind::Enum(UpdateChannel::SPELLINGS),
            hide: None,
            agent: None,
        },
    ]
});

/// The overlay's sections in display order.
pub(crate) static SECTIONS: &[Section] = &[
    Section {
        title: "Provider and model",
        expanded: true,
        group: "provider_and_model",
        rows: &PROVIDER_SECTION,
    },
    Section {
        title: "Pipeline",
        expanded: true,
        group: "pipeline",
        rows: &PIPELINE_SECTION,
    },
    Section {
        title: "Timeouts and pauses",
        expanded: true,
        group: "timeouts_and_pauses",
        rows: &TIMEOUTS_SECTION,
    },
    Section {
        title: "Git",
        expanded: true,
        group: "git",
        rows: &GIT_SECTION,
    },
    Section {
        title: "History",
        expanded: true,
        group: "learnings_history",
        rows: &HISTORY_SECTION,
    },
    Section {
        title: "Display and theme",
        expanded: true,
        group: "display_and_theme",
        rows: &DISPLAY_SECTION,
    },
];

/// One focusable position of a collapsible group list: a group header or one
/// of its rows. The settings overlay uses `Entry<Row>` over its sections
/// (with dynamic agent sub-rows for Agents fields); the theme picker (T116.1) uses
/// `Entry<&'static str>` over its Dark/Light theme groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry<T> {
    Header(usize),
    Row(T),
}

impl<T> Entry<T> {
    /// The same entry with its row mapped through `f`; headers pass through.
    pub fn map_row<U, F: FnOnce(T) -> U>(self, f: F) -> Entry<U> {
        match self {
            Entry::Header(index) => Entry::Header(index),
            Entry::Row(row) => Entry::Row(f(row)),
        }
    }
}

/// The visible entries of a collapsible group list: every group's header
/// always, its rows (by reference) only while the group is expanded, in
/// group order -- the fold mechanism the theme picker's Dark/Light groups
/// (T116.1) use over their slices.
pub fn group_entries<'a, T>(groups: &'a [&'a [T]], expanded: &[bool]) -> Vec<Entry<&'a T>> {
    let mut entries = Vec::new();
    for (index, rows) in groups.iter().enumerate() {
        entries.push(Entry::Header(index));
        if expanded.get(index).copied().unwrap_or(false) {
            entries.extend(rows.iter().map(Entry::Row));
        }
    }
    entries
}

/// Whether `code` acts on a group header and to which state it asks the group
/// to fold: Enter and Space toggle, Left folds an expanded header, Right
/// unfolds a folded one; every other key -- and the guarded reverse
/// directions -- is `None`, a no-op. The settings overlay's header keys and
/// the theme picker's (T116.1) share this one rule.
pub fn header_fold(code: KeyCode, expanded: bool) -> Option<bool> {
    match code {
        KeyCode::Enter | KeyCode::Char(' ') => Some(!expanded),
        KeyCode::Left if expanded => Some(false),
        KeyCode::Right if !expanded => Some(true),
        _ => None,
    }
}

/// Focus clamped into a visible entry list. Headers always render, so a group
/// list is never empty and the clamp always lands on a real entry.
pub fn clamp_focus(focus: usize, len: usize) -> usize {
    focus.min(len.saturating_sub(1))
}

/// The sections' row groups in display order, read by
/// [`SettingsOverlay::visible`]; parallel to [`SECTIONS`].
static SECTION_ROWS: [&LazyLock<Vec<Row>>; 6] = [
    &PROVIDER_SECTION,
    &PIPELINE_SECTION,
    &TIMEOUTS_SECTION,
    &GIT_SECTION,
    &HISTORY_SECTION,
    &DISPLAY_SECTION,
];

/// The unsaved-changes dialog's choices (Esc or q on a dirty overlay): what the
/// three rows do, in the order they render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsChoice {
    /// Apply and persist every drafted change, then close the overlay.
    Save,
    /// Throw away every drafted change and close the overlay.
    Discard,
    /// Close the dialog; the overlay keeps its drafts.
    Cancel,
}

impl SettingsChoice {
    pub fn label(self) -> &'static str {
        match self {
            SettingsChoice::Save => "Save",
            SettingsChoice::Discard => "Discard",
            SettingsChoice::Cancel => "Cancel",
        }
    }

    /// The one-line explanation rendered after the label.
    pub fn detail(self) -> &'static str {
        match self {
            SettingsChoice::Save => "apply every drafted change and close",
            SettingsChoice::Discard => "throw away the drafted changes and close",
            SettingsChoice::Cancel => "back to the settings",
        }
    }
}

/// The dialog's rows through the shared choice-dialog component
/// (finding 6): the inherent `label` and `detail` above stay the public
/// surface; the trait only forwards to them.
impl Choice for SettingsChoice {
    fn label(&self) -> &'static str {
        (*self).label()
    }

    fn detail(&self) -> &'static str {
        (*self).detail()
    }
}

/// The dialog's rows, top to bottom; `confirm_selected` indexes this list.
pub const SETTINGS_CHOICES: [SettingsChoice; 3] = [
    SettingsChoice::Save,
    SettingsChoice::Discard,
    SettingsChoice::Cancel,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusLevel {
    Info,
    Error,
}

/// An open inline editor on one field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub field: &'static str,
    pub kind: FieldKind,
    pub buffer: String,
}

/// The overlay body scrolls to follow the cursor only once it comes this many rows
/// from an edge of the viewport, and then keeps that distance.
pub const SCROLL_MARGIN: usize = 4;

/// The scroll offset that keeps `cursor` (an index into the `len` visible rows)
/// inside a `height`-row viewport, moving `current` as little as possible: nothing
/// moves while the cursor sits at least [`SCROLL_MARGIN`] rows from either edge;
/// scrolling down starts only once the cursor would come closer than the margin to
/// the bottom edge, scrolling up only once it would come closer than the margin to
/// the top edge, and the offset then follows keeping exactly that margin. The
/// result always lies in `0..=len - height` with the cursor visible.
pub fn scroll_offset(cursor: usize, len: usize, height: usize, current: usize) -> usize {
    if len == 0 || height == 0 {
        return 0;
    }
    let cursor = cursor.min(len - 1);
    let max = len.saturating_sub(height);
    // A viewport too short to honour the margin at both edges shrinks it, so the
    // band below never inverts.
    let margin = SCROLL_MARGIN.min(height.saturating_sub(1) / 2);
    // Offsets keeping the cursor at least `margin` rows below the top edge ...
    let upper = cursor.saturating_sub(margin).min(max);
    // ... and at least `margin` rows above the bottom edge.
    let lower = (cursor + margin + 1).saturating_sub(height).min(max);
    current.clamp(lower, upper)
}

/// The overlay's interaction state; values live in [`crate::app::App`].
#[derive(Default)]
pub struct SettingsOverlay {
    /// Per-section expanded flag, parallel to [`SECTIONS`].
    expanded: Vec<bool>,
    /// Index into the visible-row list.
    pub focus: usize,
    pub editor: Option<Editor>,
    /// The drafted, not yet applied changes, keyed by field: editing a value only
    /// updates this map; the save choice in the close dialog applies and persists
    /// every entry through the settings-change flow.
    ///
    /// A draft on a row a hide rule hides stays here and is still saved
    /// ([`Self::pending`]): the engine ignores the model for such a provider, and
    /// cycling the provider back reveals the row with its draft (T3.2).
    pub drafts: BTreeMap<String, SettingValue>,
    /// The engine readout of the provider rows the hide rules read (T3.2), mirrored
    /// by the app at open, on `ConfigChanged` and on each applied save.
    readout: BTreeMap<String, SettingValue>,
    /// The dialog's selected row; indexes [`SETTINGS_CHOICES`].
    pub confirm_selected: usize,
    pub status: Option<(String, StatusLevel)>,
    /// The body's scroll offset: `move_focus` follows the cursor through
    /// [`scroll_offset`] after every navigation key, the pointer's row hover
    /// follows the same way (T145.1), the wheel moves it freely through
    /// [`Self::scroll_by`], and the renderer clamps it into the scrollable
    /// range at each render.
    pub scroll: Cell<usize>,
    /// The list area's rect at the last render; the row hit-test and the
    /// viewport height (its height) read it.
    pub list: Cell<Rect>,
    /// The overlay's bottom line rect at the last render; the Close button's
    /// mouse hit-testing reads it (T59.1).
    pub footer: Cell<Rect>,
    /// The unsaved-changes dialog's bottom line rect at the last render; its
    /// buttons' mouse hit-testing reads it (T59.1).
    pub confirm_footer: Cell<Rect>,
    /// The unsaved-changes dialog's choice rows' area rect at the last render
    /// (T146.1); the row hit-test splits it by row.
    pub confirm_body: Cell<Rect>,
    /// The overlay's close button rect at the last render (T66.1); a click on
    /// it runs the overlay's Esc key.
    pub close: Cell<Rect>,
    /// The unsaved-changes dialog's close button rect at the last render
    /// (T66.1); a click on it returns to the overlay like its Esc key.
    pub confirm_close: Cell<Rect>,
}

impl SettingsOverlay {
    /// Resets the overlay with fresh per-open state; the caller pushes it
    /// onto the modal stack ([`crate::modal::ModalStack`]), which is what
    /// being open now means.
    pub fn reset(&mut self) {
        self.expanded = SECTIONS.iter().map(|section| section.expanded).collect();
        self.focus = 0;
        self.editor = None;
        self.drafts.clear();
        self.confirm_selected = 0;
        self.status = None;
        self.scroll.set(0);
    }

    /// Throws the overlay's interaction state away, whatever state it is
    /// in; the caller pops it from the modal stack, which dismisses the
    /// unsaved-changes dialog stacked on it with it.
    pub fn discard(&mut self) {
        self.editor = None;
        self.drafts.clear();
        self.confirm_selected = 0;
        self.status = None;
    }

    /// Whether drafted changes exist that no save has applied yet.
    pub fn dirty(&self) -> bool {
        !self.drafts.is_empty()
    }

    /// The drafted changes in row-model order, for the driver's save flow to apply
    /// and persist one by one.
    pub fn pending(&self) -> Vec<(Schema, String, SettingValue)> {
        SECTIONS
            .iter()
            .flat_map(|section| section.rows.iter())
            .filter_map(|row| {
                self.drafts
                    .get(row.key)
                    .map(|value| (row.schema, row.key.to_string(), value.clone()))
            })
            .collect()
    }

    /// The focusable entries in display order: each section header and its rows when
    /// the section is expanded and the row's hide rule does not hide it.
    pub fn visible(&self) -> Vec<Entry<Row>> {
        let mut entries = Vec::new();
        for (index, rows) in SECTION_ROWS.iter().enumerate() {
            entries.push(Entry::Header(index));
            if self.expanded.get(index).copied().unwrap_or(false) {
                let mut section_entries = Vec::new();
                for row in rows.iter().filter(|row| !self.hidden(row)) {
                    section_entries.push(Entry::Row(*row));
                    // Add agent sub-rows for Agents fields
                    if row.kind == FieldKind::Agents {
                        self.push_agent_sub_rows(&mut section_entries, row);
                    }
                }
                entries.extend(section_entries);
            }
        }
        entries
    }

    /// Whether the row's hide rule hides it now: the draft of the provider row it
    /// reads, else the readout. A missing or unknown provider keeps the row shown.
    fn hidden(&self, row: &Row) -> bool {
        match row.hide {
            None => false,
            Some(HideWhen::ProviderLacksModelSelection(provider)) => self
                .role_provider(provider)
                .is_some_and(|kind| !kind.info().supports_model_selection),
        }
    }

    /// Adds agent sub-rows (provider, model, remove) for each agent in the list.
    fn push_agent_sub_rows(&self, entries: &mut Vec<Entry<Row>>, parent_row: &'static Row) {
        // Get the current agents from draft or readout
        let agents = match self.drafts.get(parent_row.key) {
            Some(SettingValue::Agents(list)) => list.clone(),
            _ => match self.readout.get(parent_row.key) {
                Some(SettingValue::Agents(list)) => list.clone(),
                _ => vec![],
            },
        };

        for (index, agent) in agents.iter().enumerate() {
            // Provider row
            let provider_row = Row {
                key: parent_row.key,
                label: parent_row.label,
                schema: parent_row.schema,
                kind: FieldKind::Enum(ProviderName::SPELLINGS),
                hide: None,
                agent: Some(AgentSlot {
                    index,
                    part: AgentPart::Provider,
                }),
            };
            entries.push(Entry::Row(provider_row));

            // Model row (if provider supports model selection)
            if let Some(provider_name) = ProviderName::parse(&agent.provider)
                && let Some(provider_kind) = provider_name.kind()
                && provider_kind.info().supports_model_selection
            {
                let model_row = Row {
                    key: parent_row.key,
                    label: parent_row.label,
                    schema: parent_row.schema,
                    kind: FieldKind::Text,
                    hide: None,
                    agent: Some(AgentSlot {
                        index,
                        part: AgentPart::Model,
                    }),
                };
                entries.push(Entry::Row(model_row));
            }

            // Remove row
            let remove_row = Row {
                key: parent_row.key,
                label: parent_row.label,
                schema: parent_row.schema,
                kind: FieldKind::RemoveAgent,
                hide: None,
                agent: Some(AgentSlot {
                    index,
                    part: AgentPart::Remove,
                }),
            };
            entries.push(Entry::Row(remove_row));
        }
    }

    /// Drafts `value` for `key`. A model id belongs to the provider it was picked
    /// for (an `opus` means nothing to codex), so a provider change also drafts
    /// its role's model empty, which is the provider's default. Both drafts are
    /// saved or discarded together by the close dialog, so the old provider's
    /// model never reaches the new harness. Comparing `ProviderKind`s keeps the
    /// model when the value names the same provider again, including an alias
    /// such as `mistral` for `vibe`.
    fn draft(&mut self, key: &str, value: SettingValue) {
        if let Some(model) = paired_model(key) {
            let before = self.role_provider(key);
            let after = value
                .as_str()
                .and_then(ProviderName::parse)
                .and_then(ProviderName::kind);
            if before != after {
                self.drafts
                    .insert(model.to_string(), SettingValue::Str(String::new()));
            }
        }
        self.drafts.insert(key.to_string(), value);
    }

    /// The provider kind of the provider row `provider_key`: its draft, else
    /// the readout; `None` when missing or unknown.
    fn role_provider(&self, provider_key: &str) -> Option<ProviderKind> {
        self.drafts
            .get(provider_key)
            .or_else(|| self.readout.get(provider_key))
            .and_then(SettingValue::as_str)
            .and_then(ProviderName::parse)
            .and_then(ProviderName::kind)
    }

    /// The provider slug the model picker opens for on `row`: the role's draft
    /// provider, else the readout (T4.4). `None` for non-model rows and for a
    /// missing or unknown provider, which keep the inline editor.
    ///
    /// The draft provider wins (T4.5) so the picker matches the provider that
    /// will be saved together with the model; a model chosen for the old
    /// provider would be wrong after the save. The daemon discovers only on a
    /// settings swap, so the drafted provider's catalog may be missing until
    /// the change is saved; the picker then shows its status note.
    pub(crate) fn model_provider(&self, row: &Row) -> Option<&'static str> {
        match row.hide {
            Some(HideWhen::ProviderLacksModelSelection(provider)) => {
                self.role_provider(provider).map(|kind| kind.info().slug)
            }
            None => None,
        }
    }

    /// Opens the inline editor on `row`, prefilled from `current`.
    pub(crate) fn open_editor(&mut self, row: Row, current: Option<SettingValue>) {
        let prefill = current.map(|value| value.to_string()).unwrap_or_default();
        self.editor = Some(Editor {
            field: row.key,
            kind: row.kind,
            buffer: prefill,
        });
        self.status = Some((
            format!(
                "Editing {} -- Enter confirms, Ctrl+U clears, Esc cancels",
                row.label
            ),
            StatusLevel::Info,
        ));
    }

    /// Runs a change that may hide or reveal rows (T3.2) and keeps the focus on the
    /// same entry, or on the nearest earlier one still visible (headers always are);
    /// an open editor whose row disappeared closes; the offset follows like a fold.
    fn keep_focus_across(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.visible();
        let focus = self.focus.min(before.len() - 1);
        change(self);
        let after = self.visible();
        self.focus = before[..=focus]
            .iter()
            .rev()
            .find_map(|entry| after.iter().position(|e| e == entry))
            .unwrap_or(0);
        if self.editor.as_ref().is_some_and(|editor| {
            !after
                .iter()
                .any(|e| matches!(e, Entry::Row(row) if row.key == editor.field))
        }) {
            self.editor = None;
            self.status = None;
        }
        self.follow_focus(after.len());
    }

    /// Mirrors the engine's provider readout for the hide rules (the app calls this
    /// at open and on `ConfigChanged`).
    pub(crate) fn sync_readout(&mut self, settings: &BTreeMap<String, SettingValue>) {
        self.keep_focus_across(|overlay| overlay.copy_readout(settings));
    }

    /// Drops the drafts and closes the editor of fields that an override made
    /// read-only, so nothing is drafted (or later saved) for them.
    pub(crate) fn lock_fields(&mut self, locked: &BTreeMap<String, String>) {
        let edited = self.editor.as_ref().map(|editor| editor.field);
        // Nothing to drop: leave the focus and scroll offset alone.
        if !self
            .drafts
            .keys()
            .map(String::as_str)
            .chain(edited)
            .any(|key| locked.contains_key(key))
        {
            return;
        }
        self.keep_focus_across(|overlay| {
            overlay.drafts.retain(|key, _| !locked.contains_key(key));
            if overlay
                .editor
                .as_ref()
                .is_some_and(|editor| locked.contains_key(editor.field))
            {
                overlay.editor = None;
                overlay.status = None;
            }
        });
    }

    /// Spends the draft of an applied field while the readout follows, in one step so
    /// a provider's draft and readout never show a flicker in between.
    pub(crate) fn settle_draft(&mut self, field: &str, settings: &BTreeMap<String, SettingValue>) {
        self.keep_focus_across(|overlay| {
            overlay.drafts.remove(field);
            overlay.copy_readout(settings);
        });
    }

    fn copy_readout(&mut self, settings: &BTreeMap<String, SettingValue>) {
        self.readout = settings
            .iter()
            .filter(|(key, _)| key.ends_with("_provider"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    }

    pub(crate) fn expanded(&self, index: usize) -> bool {
        self.expanded.get(index).copied().unwrap_or(false)
    }

    /// The focused entry. The visible list is never empty -- every section always
    /// renders its header -- so this never fails.
    pub fn focused(&self) -> Entry<Row> {
        let entries = self.visible();
        entries
            .get(self.focus.min(entries.len() - 1))
            .copied()
            .expect("the visible list is never empty")
    }

    /// The focused editable row, if any.
    #[cfg(any(test, feature = "test-support"))]
    pub fn focused_row(&self) -> Option<Row> {
        match self.focused() {
            Entry::Row(row) => Some(row),
            _ => None,
        }
    }

    /// The help box's content for the focused entry (T85.1): the focused row's
    /// label and description, or the section's title and its group description
    /// on a header. The description comes from the owning schema's registry.
    pub fn focused_help(&self) -> Option<(&'static str, &'static str)> {
        match self.focused() {
            Entry::Row(row) => help_for(row.schema, row.key).map(|text| (row.label, text)),
            Entry::Header(index) => {
                let section = SECTIONS.get(index)?;
                // Sections are schema-homogeneous, so the first row's schema
                // is the section's.
                help_for(section.rows[0].schema, section.group).map(|text| (section.title, text))
            }
        }
    }

    fn toggle_section(&mut self, index: usize) {
        if let Some(flag) = self.expanded.get_mut(index) {
            *flag = !*flag;
        }
        // Headers always render, so folding the focused header never hides the focus:
        // focus only needs clamping into the (possibly shortened) visible list.
        let len = self.visible().len();
        self.focus = clamp_focus(self.focus, len);
        // Folding shortens the list under the cursor, so the offset follows
        // the still-focused entry like a navigation key does.
        self.follow_focus(len);
    }

    fn move_focus(&mut self, delta: isize) {
        let len = self.visible().len();
        self.focus = (self.focus.saturating_add_signed(delta)).min(len - 1);
        self.follow_focus(len);
    }

    /// Moves the focus to `index` -- an absolute visible-row index, as the
    /// mouse hit-test returns -- and scrolls the viewport to keep it
    /// visible, the same follow the navigation keys run. The pointer's row
    /// hover (T145.1) is the only caller: it never activates the row, and
    /// a move that misses every row never reaches this.
    pub fn hover_focus(&mut self, index: usize) {
        let len = self.visible().len();
        self.focus = index.min(len.saturating_sub(1));
        self.follow_focus(len);
    }

    /// Moves the scroll offset so the focus stays inside the recorded
    /// viewport with the margin band -- the same follow the renderer used to
    /// run at render time. No viewport recorded yet (a zero-height rect
    /// before the first render) keeps the offset untouched: the renderer
    /// clamps it instead, so pure-state callers are unaffected.
    fn follow_focus(&mut self, len: usize) {
        let height = usize::from(self.list.get().height);
        self.scroll
            .set(scroll_offset(self.focus, len, height, self.scroll.get()));
    }

    /// Scrolls the list by `delta` rows without moving the focus, clamped at
    /// both ends: 0 and the last offset that still fills the viewport.
    pub fn scroll_by(&mut self, delta: isize) {
        let len = self.visible().len();
        let height = usize::from(self.list.get().height);
        let max = len.saturating_sub(height);
        self.scroll
            .set(self.scroll.get().saturating_add_signed(delta).min(max));
    }

    /// Handles one key. `current` is the focused row's current value -- the draft
    /// when one exists, otherwise the engine-reported readout or the shell's tui
    /// mirror; edits only update [`Self::drafts`], and the close dialog's save
    /// choice is what asks the driver to apply and persist them.
    pub(crate) fn on_key(
        &mut self,
        modals: &mut ModalStack,
        key: KeyEvent,
        current: Option<SettingValue>,
    ) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // The unsaved-changes dialog's keys never reach this path: the
        // modal stack routes them to `on_confirm_key` while it is on top.
        if self.editor.is_some() {
            return self.on_editor_key(key, ctrl);
        }
        // hjkl alias the arrows everywhere the arrows act on the overlay (T25.1):
        // this is never reached while an editor is open (the letters keep typing
        // there) and the close dialog above treats j/k like the arrows too.
        let code = match key.code {
            KeyCode::Char('h') if !ctrl => KeyCode::Left,
            KeyCode::Char('j') if !ctrl => KeyCode::Down,
            KeyCode::Char('k') if !ctrl => KeyCode::Up,
            KeyCode::Char('l') if !ctrl => KeyCode::Right,
            code => code,
        };
        match code {
            KeyCode::Up => {
                self.move_focus(-1);
                Action::None
            }
            KeyCode::Down => {
                self.move_focus(1);
                Action::None
            }
            KeyCode::PageUp => {
                self.move_focus(-10);
                Action::None
            }
            KeyCode::PageDown => {
                self.move_focus(10);
                Action::None
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                self.on_row_key(code, current)
            }
            // q and Esc share the same close path: direct on a clean overlay,
            // the unsaved-changes dialog on a dirty one.
            KeyCode::Esc | KeyCode::Char('q') if !ctrl => self.begin_close(modals),
            _ => Action::None,
        }
    }

    /// The unsaved-changes dialog's keys: Up and k move the selection up,
    /// Down and j move it down, Enter confirms it, Esc cancels back to the
    /// overlay, and everything else is swallowed. Ctrl+C is handled before this
    /// runs (it detaches from anywhere). The shared choice-dialog key
    /// handling moves the selection (finding 6); this owns only the Enter
    /// dispatch.
    pub(crate) fn on_confirm_key(&mut self, modals: &mut ModalStack, code: KeyCode) -> Action {
        match choice_key(
            code,
            true,
            SETTINGS_CHOICES.len(),
            &mut self.confirm_selected,
        ) {
            ChoiceKey::Close => modals.pop(Modal::Confirm),
            ChoiceKey::Enter(index) => {
                modals.pop(Modal::Confirm);
                return match SETTINGS_CHOICES[index] {
                    // Save: the driver applies and persists every drafted change
                    // through the settings-change flow, then closes the overlay
                    // (which dismisses the whole stack).
                    SettingsChoice::Save => Action::SaveSettings,
                    SettingsChoice::Discard => {
                        self.drafts.clear();
                        modals.pop(Modal::Overlay);
                        self.discard();
                        Action::CloseSettings
                    }
                    SettingsChoice::Cancel => Action::None,
                };
            }
            ChoiceKey::Swallowed => {}
        }
        Action::None
    }

    fn on_editor_key(&mut self, key: KeyEvent, ctrl: bool) -> Action {
        match key.code {
            // Esc closes the editor first; the buffer is discarded, not drafted.
            KeyCode::Esc => {
                self.editor = None;
                self.status = None;
                Action::None
            }
            KeyCode::Enter => {
                let Some(editor) = self.editor.take() else {
                    return Action::None;
                };
                match Self::parse_editor_buffer(&editor) {
                    // A valid buffer commits as a draft: no change is sent, applied
                    // or persisted until the close dialog's save choice.
                    Ok(value) => {
                        self.draft(editor.field, value);
                        self.status = None;
                        Action::None
                    }
                    Err(error) => {
                        self.editor = Some(editor);
                        self.status = Some((error, StatusLevel::Error));
                        Action::None
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.buffer.pop();
                }
                Action::None
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.buffer.clear();
                }
                Action::None
            }
            KeyCode::Char(c) if !ctrl => {
                if let Some(editor) = self.editor.as_mut()
                    && Self::char_allowed(&editor.kind, c)
                {
                    editor.buffer.push(c);
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    fn on_row_key(&mut self, code: KeyCode, current: Option<SettingValue>) -> Action {
        match self.focused() {
            Entry::Header(index) => {
                // Enter/Space toggle, Left folds an expanded section, Right
                // unfolds a folded one; the guards make the reverse
                // directions no-ops (the shared header key rule).
                if header_fold(code, self.expanded(index)).is_some() {
                    self.toggle_section(index);
                }
                Action::None
            }
            Entry::Row(row) => self.on_field_key(&row, code, current),
        }
    }

    fn on_field_key(&mut self, row: &Row, code: KeyCode, current: Option<SettingValue>) -> Action {
        match row.kind {
            FieldKind::ReadOnly => Action::None,
            FieldKind::Bool => {
                if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) {
                    self.drafts.insert(
                        row.key.to_string(),
                        SettingValue::Bool(
                            !current.and_then(|value| value.as_bool()).unwrap_or(false),
                        ),
                    );
                }
                Action::None
            }
            FieldKind::Enum(values) => match code {
                KeyCode::Left => self.cycle_enum(row, values, current, -1),
                KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ') => {
                    self.cycle_enum(row, values, current, 1)
                }
                _ => Action::None,
            },
            FieldKind::Number(_) | FieldKind::Text => {
                if code == KeyCode::Enter {
                    self.open_editor(*row, current);
                }
                Action::None
            }
            FieldKind::Agents => {
                if code == KeyCode::Enter {
                    self.add_agent(row);
                }
                Action::None
            }
            FieldKind::RemoveAgent => {
                if code == KeyCode::Enter {
                    self.remove_agent(row);
                }
                Action::None
            }
        }
    }

    /// Adds a new agent to the list for this role's extra agents field.
    fn add_agent(&mut self, row: &Row) {
        // TODO: Implement according to plan
        // Pick the first provider whose default pair is unused by agent 1 and the list.
        // If all are used, append claude with the default model.
        // Move focus to the new provider row.
        // For now, just add an empty claude agent
        let mut agents = match self.readout.get(row.key).cloned() {
            Some(SettingValue::Agents(list)) => list,
            _ => vec![],
        };
        agents.push(AgentEntry {
            provider: "claude".to_string(),
            model: "".to_string(),
        });
        self.draft(row.key, SettingValue::Agents(agents));
    }

    /// Removes an agent from the list for this role's extra agents field.
    fn remove_agent(&mut self, row: &Row) {
        // TODO: Implement according to plan
        // Remove the agent at the given index
        if let Some(agent) = row.agent {
            let mut agents = match self.readout.get(row.key).cloned() {
                Some(SettingValue::Agents(list)) => list,
                _ => vec![],
            };
            if agent.index < agents.len() {
                agents.remove(agent.index);
                self.draft(row.key, SettingValue::Agents(agents));
            }
        }
    }

    /// Cycles the enum one step (wrapping) and drafts the new choice; nothing is
    /// submitted until the close dialog's save choice.
    fn cycle_enum(
        &mut self,
        row: &Row,
        values: &'static [&'static str],
        current: Option<SettingValue>,
        step: isize,
    ) -> Action {
        let now = match &current {
            Some(SettingValue::Str(choice)) => choice.as_str(),
            _ => values[0],
        };
        let index = values.iter().position(|value| *value == now).unwrap_or(0);
        let next = values[((index as isize + step).rem_euclid(values.len() as isize)) as usize];
        self.keep_focus_across(|overlay| {
            overlay.draft(row.key, enum_submit_value(row.key, next));
        });
        Action::None
    }

    /// Esc/q: nothing drafted closes directly -- popping the overlay from
    /// the stack and discarding its drafts; a dirty overlay stacks the
    /// unsaved-changes dialog on top instead, asking what to do with the
    /// drafted changes. The one legitimate co-open pair; see
    /// [`crate::modal::ModalStack`].
    pub(crate) fn begin_close(&mut self, modals: &mut ModalStack) -> Action {
        if !self.dirty() {
            modals.pop(Modal::Overlay);
            self.discard();
            return Action::CloseSettings;
        }
        if modals.push(Modal::Confirm) {
            self.confirm_selected = 0;
        }
        Action::None
    }

    /// What the inline editor accepts, per field kind.
    fn char_allowed(kind: &FieldKind, c: char) -> bool {
        match kind {
            FieldKind::Number(Number::Uint) | FieldKind::Number(Number::PositiveUint) => {
                c.is_ascii_digit()
            }
            FieldKind::Number(Number::Float) => c.is_ascii_digit() || c == '.' || c == '-',
            _ => !c.is_control(),
        }
    }

    /// Validates the inline editor's buffer locally (the engine and the shell re-check
    /// on apply); a violation keeps the editor open with the reason in the status line.
    fn parse_editor_buffer(editor: &Editor) -> Result<SettingValue, String> {
        match editor.kind {
            FieldKind::Number(Number::Uint) => {
                let secs: u32 = editor
                    .buffer
                    .parse()
                    .map_err(|_| format!("{} must be a whole number", editor.field))?;
                Ok(SettingValue::Uint(u64::from(secs)))
            }
            FieldKind::Number(Number::PositiveUint) => {
                let secs: u32 = editor
                    .buffer
                    .parse()
                    .map_err(|_| format!("{} must be a whole number", editor.field))?;
                if secs == 0 {
                    return Err(format!(
                        "{} must be a whole number of seconds greater than zero",
                        editor.field
                    ));
                }
                Ok(SettingValue::Uint(u64::from(secs)))
            }
            FieldKind::Number(Number::Float) => {
                let value: f64 = editor
                    .buffer
                    .parse()
                    .map_err(|_| format!("{} must be a number", editor.field))?;
                // The bounds come from the field's registry entry (only the
                // confidence threshold is a float today); a missing entry falls
                // back to the 0.0..=1.0 range.
                let (min, max) = match daemon_field(editor.field) {
                    Some(CoreFieldKind::FloatRange(min, max)) => (min, max),
                    _ => (0.0, 1.0),
                };
                if !(min..=max).contains(&value) {
                    return Err(format!(
                        "{} must be a number between {min:?} and {max:?}",
                        editor.field
                    ));
                }
                Ok(SettingValue::Float(value))
            }
            // Free text: the empty string clears an optional field on the apply side.
            _ => Ok(SettingValue::Str(editor.buffer.trim().to_string())),
        }
    }
}

/// The description of one entry of the row model (T85.1), routed to the registry
/// of the schema that owns the key: the daemon fields' and groups' text lives
/// with the daemon schema, the tui fields' with the tui schema -- both in
/// `patok-config`, where the settings live. The shell never hardcodes a
/// description itself.
fn help_for(schema: Schema, key: &str) -> Option<&'static str> {
    match schema {
        Schema::Daemon => daemon_help(key),
        Schema::Tui => tui_help(key),
    }
}

/// The value submitted for an enum choice. `truecolor` is the one enum stored as
/// `Option<bool>`: "auto" removes the key so the lower layers (and finally the
/// auto-detection) apply again, which needs [`SettingValue::Unset`].
fn enum_submit_value(field: &str, choice: &str) -> SettingValue {
    if field == "truecolor" {
        return truecolor_value(choice);
    }
    SettingValue::Str(choice.to_string())
}

/// The truecolor tri-state's stored shape for an enum choice: "on"/"off"
/// submit as the `Bool` the setting is stored as; "auto" removes the key
/// ([`SettingValue::Unset`]) so the lower layers (and finally the
/// auto-detection) apply again. The display direction is
/// [`truecolor_choice`]; the two are one mapping.
fn truecolor_value(choice: &str) -> SettingValue {
    match choice {
        "on" => SettingValue::Bool(true),
        "off" => SettingValue::Bool(false),
        _ => SettingValue::Unset,
    }
}

/// The truecolor tri-state's display choice: the shell mirror's
/// `Option<bool>` -- and the drafted `Bool`/`Unset` shape through
/// [`SettingValue::as_bool`] -- as the auto/on/off string the overlay
/// renders and cycles. The submit direction is [`truecolor_value`]; the
/// two are one mapping.
pub(crate) fn truecolor_choice(value: Option<bool>) -> &'static str {
    match value {
        None => "auto",
        Some(true) => "on",
        Some(false) => "off",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay() -> SettingsOverlay {
        let mut overlay = SettingsOverlay::default();
        overlay.reset();
        overlay
    }

    /// The modal stack with the overlay open on it, the state the overlay's
    /// key path runs against.
    fn stack() -> ModalStack {
        let mut modals = ModalStack::new();
        assert!(modals.push(Modal::Overlay));
        modals
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn str(value: &str) -> Option<SettingValue> {
        Some(SettingValue::Str(value.into()))
    }

    /// Puts focus on the (visible) row of `field`.
    fn focus_field(overlay: &mut SettingsOverlay, field: &str) {
        let index = overlay
            .visible()
            .iter()
            .position(|entry| matches!(entry, Entry::Row(row) if row.key == field))
            .unwrap_or_else(|| panic!("`{field}` is not visible"));
        overlay.focus = index;
    }

    /// Puts focus on a section header.
    fn focus_header(overlay: &mut SettingsOverlay, index: usize) {
        let header = overlay
            .visible()
            .iter()
            .position(|entry| *entry == Entry::Header(index))
            .expect("the header is visible");
        overlay.focus = header;
    }

    /// Puts focus on a section header and toggles it.
    fn toggle_section(overlay: &mut SettingsOverlay, modals: &mut ModalStack, index: usize) {
        focus_header(overlay, index);
        overlay.on_key(modals, key(KeyCode::Enter), None);
    }

    #[test]
    fn the_row_model_covers_the_documented_sections() {
        let subject = overlay();
        let entries = subject.visible();
        // Every section opens expanded: one header per section plus all of their rows.
        assert_eq!(
            entries.len(),
            SECTIONS.len()
                + PROVIDER_SECTION.len()
                + PIPELINE_SECTION.len()
                + TIMEOUTS_SECTION.len()
                + GIT_SECTION.len()
                + HISTORY_SECTION.len()
                + DISPLAY_SECTION.len()
        );
        assert_eq!(entries[0], Entry::Header(0));
        // The list ends on the last real entry row, with no button after it.
        assert_eq!(*entries.last().unwrap(), Entry::Row(DISPLAY_SECTION[3]));
        assert!(entries.contains(&Entry::Row(PROVIDER_SECTION[0])));
        assert!(entries.contains(&Entry::Row(GIT_SECTION[0])));
        assert!(entries.contains(&Entry::Row(DISPLAY_SECTION[0])));
        // A folded section contributes only its header.
        let mut overlay = overlay();
        overlay.toggle_section(5);
        assert!(
            overlay
                .visible()
                .iter()
                .all(|entry| !matches!(entry, Entry::Row(row) if row.schema == Schema::Tui))
        );
    }

    #[test]
    fn every_row_and_group_resolves_through_its_owning_registry() {
        // Every section's group id and every row's key must resolve to
        // non-empty help text through the registry of the row's declared
        // schema (T85.1) -- nothing on the overlay is without a description.
        for section in SECTIONS {
            let group = help_for(section.rows[0].schema, section.group)
                .unwrap_or_else(|| panic!("`{}` has no group help", section.group));
            assert!(!group.is_empty());
            for row in section.rows.iter() {
                let help = help_for(row.schema, row.key)
                    .unwrap_or_else(|| panic!("`{}` has no help text", row.key));
                assert!(!help.is_empty());
            }
        }
        // The overlay routes the focused entry through the same registries: a
        // fresh overlay focuses the first section's header, and a focused row
        // carries its own label and description.
        let mut subject = overlay();
        assert_eq!(
            subject.focused_help().map(|(label, _)| label),
            Some("Provider and model")
        );
        assert!(
            subject
                .focused_help()
                .is_some_and(|(_, text)| text.starts_with("Which CLI provider"))
        );
        focus_field(&mut subject, "run_mode");
        assert_eq!(
            subject.focused_help(),
            Some((
                "run mode",
                "sprint (default) or continuous. The running loop keeps the mode it started with; a change applies at the next run."
            ))
        );
    }

    #[test]
    fn collapsing_and_focus_stay_consistent() {
        let mut modals = stack();
        let mut overlay = overlay();
        let full = overlay.visible().len();
        assert_eq!(overlay.focused(), Entry::Header(0));
        toggle_section(&mut overlay, &mut modals, 1);
        let entries = overlay.visible();
        assert_eq!(entries.len(), full - PIPELINE_SECTION.len());
        // Focus clamps into range and never lands on a hidden row.
        overlay.focus = usize::MAX / 2;
        assert!(overlay.focus >= entries.len());
        assert_eq!(overlay.focused(), Entry::Row(DISPLAY_SECTION[3]));
        assert!(!entries.contains(&Entry::Row(PIPELINE_SECTION[0])));
        // Expanding brings the rows back.
        toggle_section(&mut overlay, &mut modals, 1);
        assert_eq!(overlay.visible().len(), full);
    }

    #[test]
    fn left_folds_a_header_and_right_unfolds_it() {
        let mut modals = stack();
        let mut overlay = overlay();
        focus_header(&mut overlay, 1);
        let full = overlay.visible().len();
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Left), None),
            Action::None
        );
        assert!(!overlay.expanded(1));
        assert_eq!(overlay.visible().len(), full - PIPELINE_SECTION.len());
        // Folding the focused header keeps focus on it (the header never hides).
        assert_eq!(overlay.focused(), Entry::Header(1));
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Right), None),
            Action::None
        );
        assert!(overlay.expanded(1));
        assert_eq!(overlay.visible().len(), full);
    }

    #[test]
    fn left_on_a_folded_header_and_right_on_an_expanded_one_are_noops() {
        let mut modals = stack();
        let mut overlay = overlay();
        focus_header(&mut overlay, 1);
        overlay.toggle_section(1);
        let folded = overlay.visible();
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Left), None),
            Action::None
        );
        assert!(!overlay.expanded(1));
        assert_eq!(overlay.visible(), folded);
        focus_header(&mut overlay, 0);
        let expanded = overlay.visible();
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Right), None),
            Action::None
        );
        assert!(overlay.expanded(0));
        assert_eq!(overlay.visible(), expanded);
    }

    #[test]
    fn hjkl_alias_the_arrows() {
        let mut modals = stack();
        // j/k move the cursor exactly like Down/Up.
        let mut hjkl = overlay();
        let mut arrows = overlay();
        for _ in 0..5 {
            assert_eq!(
                hjkl.on_key(&mut modals, key(KeyCode::Char('j')), None),
                arrows.on_key(&mut modals, key(KeyCode::Down), None)
            );
            assert_eq!(hjkl.focus, arrows.focus);
        }
        for _ in 0..3 {
            assert_eq!(
                hjkl.on_key(&mut modals, key(KeyCode::Char('k')), None),
                arrows.on_key(&mut modals, key(KeyCode::Up), None)
            );
            assert_eq!(hjkl.focus, arrows.focus);
        }

        // h/l fold and unfold headers like Left/Right, with the same ignore rules.
        let mut subject = overlay();
        focus_header(&mut subject, 1);
        let full = subject.visible().len();
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Char('h')), None),
            Action::None
        );
        assert!(!subject.expanded(1));
        assert_eq!(subject.visible().len(), full - PIPELINE_SECTION.len());
        // h on a folded header is a no-op, like Left.
        let folded = subject.visible();
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Char('h')), None),
            Action::None
        );
        assert_eq!(subject.visible(), folded);
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Char('l')), None),
            Action::None
        );
        assert!(subject.expanded(1));
        assert_eq!(subject.visible().len(), full);
        // l on an expanded header is a no-op, like Right.
        let expanded = subject.visible();
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Char('l')), None),
            Action::None
        );
        assert_eq!(subject.visible(), expanded);

        // h/l cycle enum fields like Left/Right, drafting the new choice.
        focus_field(&mut subject, "run_mode");
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Char('l')), str("sprint")),
            Action::None
        );
        assert_eq!(
            subject.drafts.get("run_mode"),
            Some(&SettingValue::Str("continuous".into()))
        );
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Char('h')), str("continuous")),
            Action::None
        );
        assert_eq!(
            subject.drafts.get("run_mode"),
            Some(&SettingValue::Str("sprint".into()))
        );

        // Inside an open text editor the four letters keep typing as characters.
        focus_field(&mut subject, "builder_model");
        subject.on_key(
            &mut modals,
            key(KeyCode::Enter),
            Some(SettingValue::Str(String::new())),
        );
        let before = subject.expanded.clone();
        for c in ['h', 'j', 'k', 'l'] {
            assert_eq!(
                subject.on_key(&mut modals, key(KeyCode::Char(c)), None),
                Action::None
            );
        }
        assert_eq!(subject.editor.as_ref().unwrap().buffer, "hjkl");
        assert!(subject.editor.is_some());
        assert_eq!(subject.expanded, before);

        // Ctrl-modified hjkl are not aliased.
        let mut ctrl_overlay = overlay();
        let focus = ctrl_overlay.focus;
        ctrl_overlay.on_key(
            &mut modals,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            None,
        );
        assert_eq!(ctrl_overlay.focus, focus);
    }

    #[test]
    fn left_and_right_keep_going_to_the_open_editor() {
        let mut modals = stack();
        let mut overlay = overlay();
        focus_field(&mut overlay, "agent_timeout_secs");
        overlay.on_key(
            &mut modals,
            key(KeyCode::Enter),
            Some(SettingValue::Uint(600)),
        );
        assert!(overlay.editor.is_some());
        let before = overlay.expanded.clone();
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Left), None),
            Action::None
        );
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Right), None),
            Action::None
        );
        // The editor stays open with its buffer untouched, and nothing folded.
        assert!(overlay.editor.is_some());
        assert_eq!(overlay.editor.as_ref().unwrap().buffer, "600");
        assert_eq!(overlay.expanded, before);
    }

    #[test]
    fn enums_cycle_wrapping_and_truecolor_maps_to_unset() {
        let mut modals = stack();
        let mut overlay = overlay();
        focus_field(&mut overlay, "run_mode");
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Right), str("sprint")),
            Action::None
        );
        assert_eq!(
            overlay.drafts.get("run_mode"),
            Some(&SettingValue::Str("continuous".into()))
        );
        // Enter cycles forward too, Left backward, both wrapping; each step drafts
        // (the caller passes the drafted value as `current`, as the app does).
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Enter), str("continuous")),
            Action::None
        );
        assert_eq!(
            overlay.drafts.get("run_mode"),
            Some(&SettingValue::Str("sprint".into()))
        );
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Left), str("sprint")),
            Action::None
        );
        assert_eq!(
            overlay.drafts.get("run_mode"),
            Some(&SettingValue::Str("continuous".into()))
        );

        // truecolor: auto -> on -> off -> auto, drafted as Unset/Bool(true)/Bool(false).
        focus_field(&mut overlay, "truecolor");
        for (current, expected) in [
            (str("auto"), SettingValue::Bool(true)),
            (str("on"), SettingValue::Bool(false)),
            (str("off"), SettingValue::Unset),
            (str("auto"), SettingValue::Bool(true)),
        ] {
            assert_eq!(
                overlay.on_key(&mut modals, key(KeyCode::Enter), current),
                Action::None
            );
            assert_eq!(overlay.drafts.get("truecolor"), Some(&expected));
        }
    }

    #[test]
    fn the_editor_validates_before_submitting() {
        let mut modals = stack();
        let mut overlay = overlay();
        focus_field(&mut overlay, "agent_timeout_secs");
        assert_eq!(
            overlay.on_key(
                &mut modals,
                key(KeyCode::Enter),
                Some(SettingValue::Uint(600))
            ),
            Action::None
        );
        assert_eq!(overlay.editor.as_ref().unwrap().buffer, "600");
        // Digits type, letters do not, Ctrl+U clears.
        overlay.on_key(&mut modals, key(KeyCode::Char('2')), None);
        assert_eq!(overlay.editor.as_ref().unwrap().buffer, "6002");
        overlay.on_key(&mut modals, key(KeyCode::Char('x')), None);
        assert_eq!(overlay.editor.as_ref().unwrap().buffer, "6002");
        overlay.on_key(
            &mut modals,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            None,
        );
        assert_eq!(overlay.editor.as_ref().unwrap().buffer, "");
        // Zero is a local violation: the editor stays open with the reason.
        overlay.on_key(&mut modals, key(KeyCode::Char('0')), None);
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Enter), None),
            Action::None
        );
        assert!(overlay.editor.is_some());
        assert_eq!(overlay.status.as_ref().unwrap().1, StatusLevel::Error);
        assert!(
            overlay
                .status
                .as_ref()
                .unwrap()
                .0
                .contains("greater than zero")
        );
        // A valid value commits as a draft and closes the editor.
        overlay.on_key(
            &mut modals,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            None,
        );
        for c in "120".chars() {
            overlay.on_key(&mut modals, key(KeyCode::Char(c)), None);
        }
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Enter), None),
            Action::None
        );
        assert!(overlay.editor.is_none());
        assert_eq!(
            overlay.drafts.get("agent_timeout_secs"),
            Some(&SettingValue::Uint(120))
        );
        // Esc discards the edit instead.
        overlay.on_key(
            &mut modals,
            key(KeyCode::Enter),
            Some(SettingValue::Uint(120)),
        );
        assert!(overlay.editor.is_some());
        assert_eq!(
            overlay.on_key(&mut modals, key(KeyCode::Esc), None),
            Action::None
        );
        assert!(overlay.editor.is_none());
    }

    #[test]
    fn the_close_dialog_saves_discards_or_cancels() {
        // Clean: closes directly, popping the overlay off the stack.
        let mut modals = stack();
        let mut subject = overlay();
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Esc), None),
            Action::CloseSettings
        );
        assert!(modals.is_empty());

        // Dirty: Esc stacks the three-choice dialog on the overlay.
        let mut modals = stack();
        let mut subject = overlay();
        subject
            .drafts
            .insert("plan_enabled".into(), SettingValue::Bool(true));
        assert!(subject.dirty());
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Esc), None),
            Action::None
        );
        assert_eq!(modals.top(), Some(Modal::Confirm));
        assert_eq!(subject.confirm_selected, 0);
        // Up clamps at the first row; Down walks to the last and clamps there.
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Up),
            Action::None
        );
        assert_eq!(subject.confirm_selected, 0);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        assert_eq!(subject.confirm_selected, 1);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        assert_eq!(subject.confirm_selected, 2);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        assert_eq!(subject.confirm_selected, 2);
        // Everything else is swallowed while the dialog is on top.
        let before = (subject.confirm_selected, subject.drafts.clone());
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Char('x')),
            Action::None
        );
        assert_eq!((subject.confirm_selected, subject.drafts.clone()), before);
        // Esc cancels: back to the overlay with the drafts intact.
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Esc),
            Action::None
        );
        assert!(!modals.contains(Modal::Confirm));
        assert!(subject.dirty());

        // Save asks the driver to apply every draft; the overlay stays open until
        // the driver finishes.
        subject.on_key(&mut modals, key(KeyCode::Esc), None);
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Enter),
            Action::SaveSettings
        );
        assert_eq!(modals.top(), Some(Modal::Overlay));
        assert_eq!(
            subject.pending(),
            vec![(
                Schema::Daemon,
                "plan_enabled".to_string(),
                SettingValue::Bool(true)
            )]
        );

        // Discard throws the drafts away and closes.
        let mut modals = stack();
        let mut subject = overlay();
        subject
            .drafts
            .insert("plan_enabled".into(), SettingValue::Bool(true));
        subject.on_key(&mut modals, key(KeyCode::Esc), None);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Enter),
            Action::CloseSettings
        );
        assert!(modals.is_empty());
        assert!(subject.drafts.is_empty());

        // Cancel (the third row) leaves the overlay open with the drafts intact.
        let mut modals = stack();
        let mut subject = overlay();
        subject
            .drafts
            .insert("plan_enabled".into(), SettingValue::Bool(true));
        subject.on_key(&mut modals, key(KeyCode::Esc), None);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Enter),
            Action::None
        );
        assert_eq!(modals.top(), Some(Modal::Overlay));
        assert!(subject.dirty());
    }

    #[test]
    fn the_close_dialog_moves_with_j_and_k() {
        // Dirty: Esc stacks the dialog with Save selected.
        let mut modals = stack();
        let mut subject = overlay();
        subject
            .drafts
            .insert("plan_enabled".into(), SettingValue::Bool(true));
        assert!(subject.dirty());
        assert_eq!(
            subject.on_key(&mut modals, key(KeyCode::Esc), None),
            Action::None
        );
        assert_eq!(modals.top(), Some(Modal::Confirm));
        assert_eq!(subject.confirm_selected, 0);
        // k clamps at the first row; j walks to the last and clamps there.
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Char('k')),
            Action::None
        );
        assert_eq!(subject.confirm_selected, 0);
        subject.on_confirm_key(&mut modals, KeyCode::Char('j'));
        assert_eq!(subject.confirm_selected, 1);
        subject.on_confirm_key(&mut modals, KeyCode::Char('j'));
        assert_eq!(subject.confirm_selected, 2);
        subject.on_confirm_key(&mut modals, KeyCode::Char('j'));
        assert_eq!(subject.confirm_selected, 2);
        // Enter on Cancel (row 2) leaves the overlay open with drafts intact.
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Enter),
            Action::None
        );
        assert_eq!(modals.top(), Some(Modal::Overlay));
        assert!(subject.dirty());

        // Reopening resets to Save; a j move selects Discard, which closes and
        // throws the drafts away.
        subject.on_key(&mut modals, key(KeyCode::Esc), None);
        assert_eq!(modals.top(), Some(Modal::Confirm));
        assert_eq!(subject.confirm_selected, 0);
        subject.on_confirm_key(&mut modals, KeyCode::Char('j'));
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Enter),
            Action::CloseSettings
        );
        assert!(modals.is_empty());
        assert!(subject.drafts.is_empty());
    }

    #[test]
    fn down_scrolling_holds_then_advances_keeping_the_margin() {
        // len=40, height=20: the margin band keeps the cursor at viewport rows
        // 4..=15; the view stays put until the cursor would pass row 15.
        for cursor in 0..=15 {
            assert_eq!(scroll_offset(cursor, 40, 20, 0), 0, "cursor {cursor}");
        }
        // Chained Down presses: once scrolling starts the cursor keeps the 4-row
        // margin above the bottom edge (cursor - offset == 15), until the
        // list-end clamp stops the offset at max = 20 and the cursor rides the
        // last rows to the bottom edge.
        let mut current = 0;
        for cursor in 0..40 {
            current = scroll_offset(cursor, 40, 20, current);
            assert!(current <= 20);
            if (16..=35).contains(&cursor) {
                assert_eq!(cursor - current, 15, "cursor {cursor}");
            }
        }
        assert_eq!(current, 20);
    }

    #[test]
    fn up_scrolling_is_symmetric_with_the_same_margin() {
        // From the bottom (offset at max = 20) the view stays put while the cursor
        // climbs to viewport row 4 -- 4 rows below the top edge.
        for cursor in (24..=39).rev() {
            assert_eq!(scroll_offset(cursor, 40, 20, 20), 20, "cursor {cursor}");
        }
        // Past that point the offset decreases one row per Up press, keeping
        // the cursor at viewport row 4.
        for (cursor, expected) in [(23, 19), (22, 18), (21, 17), (20, 16)] {
            assert_eq!(
                scroll_offset(cursor, 40, 20, 20),
                expected,
                "cursor {cursor}"
            );
            assert_eq!(cursor - expected, 4);
        }
        let mut current = 20;
        for cursor in (0..40).rev() {
            current = scroll_offset(cursor, 40, 20, current);
            assert!(current <= cursor && cursor - current <= 19);
        }
        assert_eq!(current, 0);
    }

    #[test]
    fn the_offset_never_hides_the_cursor() {
        // A stale offset self-heals: any result keeps the cursor inside the
        // viewport and within the list's scrollable range.
        for (cursor, len, height, current) in [
            (39, 40, 20, 0),
            (0, 40, 20, 39),
            (15, 33, 28, 0),
            (32, 33, 28, 0),
            (22, 23, 20, 0),
        ] {
            let offset = scroll_offset(cursor, len, height, current);
            assert!(offset <= len.saturating_sub(height), "cursor {cursor}");
            assert!(offset <= cursor, "cursor {cursor}");
            assert!(cursor - offset < height, "cursor {cursor}, offset {offset}");
        }
    }

    #[test]
    fn degenerate_inputs_are_tolerated() {
        assert_eq!(scroll_offset(0, 0, 20, 7), 0);
        assert_eq!(scroll_offset(0, 15, 20, 7), 0);
        assert_eq!(scroll_offset(5, 15, 20, 7), 0);
        assert_eq!(scroll_offset(0, 40, 0, 7), 0);
        // A cursor past the end clamps to the last row.
        assert_eq!(scroll_offset(usize::MAX / 2, 40, 20, 35), 20);
    }

    #[test]
    fn a_short_viewport_shrinks_the_margin_without_panicking() {
        // height=6 shrinks the margin to 2 (band [2, 3]); height=2 and height=1
        // drop it to 0, leaving the smallest offset that still shows the cursor.
        for (height, expected) in [(6, 2), (2, 4), (1, 5)] {
            assert_eq!(scroll_offset(5, 40, height, 0), expected, "height {height}");
        }
        for height in 1..=12 {
            for cursor in 0..40 {
                let offset = scroll_offset(cursor, 40, height, 0);
                assert!(offset <= cursor && cursor - offset < height);
            }
        }
    }

    /// A viewport the renderer recorded; the wiring tests hit-test and scroll
    /// against it. Height 10 with the full 70-entry list leaves 60 rows to
    /// scroll through.
    fn viewport(height: u16) -> Rect {
        Rect::new(0, 0, 60, height)
    }

    #[test]
    fn the_scroll_offset_follows_the_selection_down_past_the_edge() {
        let mut modals = stack();
        let mut subject = overlay();
        let len = subject.visible().len();
        subject.list.set(viewport(10));
        // The cursor starts at the top: the margin band holds the offset at 0.
        for _ in 0..5 {
            subject.on_key(&mut modals, key(KeyCode::Down), None);
        }
        assert_eq!(subject.focus, 5);
        assert_eq!(subject.scroll.get(), 0);
        // Past the band the offset follows (j aliases Down here), keeping the
        // cursor visible, and lands on the last scrollable offset at the
        // last row.
        for _ in 0..(len - 6) {
            subject.on_key(&mut modals, key(KeyCode::Char('j')), None);
        }
        assert_eq!(subject.focus, len - 1);
        assert_eq!(subject.scroll.get(), len - 10);
        assert!(subject.focus - subject.scroll.get() < 10);
        // Extra Down presses clamp at the last row and the last offset.
        subject.on_key(&mut modals, key(KeyCode::Down), None);
        assert_eq!(subject.focus, len - 1);
        assert_eq!(subject.scroll.get(), len - 10);
    }

    #[test]
    fn the_scroll_offset_follows_the_selection_back_up_to_the_top() {
        let mut modals = stack();
        let mut subject = overlay();
        let len = subject.visible().len();
        subject.list.set(viewport(10));
        // Start at the last row, the offset the down walk ends on.
        subject.focus = len - 1;
        subject.on_key(&mut modals, key(KeyCode::Char('k')), None);
        assert!(subject.scroll.get() > 0);
        // Walking back up with k (the Up alias) keeps the cursor visible and
        // the offset walks back with it ...
        for _ in 0..(len - 1) {
            subject.on_key(&mut modals, key(KeyCode::Char('k')), None);
            assert!(
                subject.focus - subject.scroll.get() < 10,
                "focus {} offset {}",
                subject.focus,
                subject.scroll.get()
            );
        }
        // ... until both clamp at the first row, and extra Up presses stay
        // clamped there.
        assert_eq!(subject.focus, 0);
        assert_eq!(subject.scroll.get(), 0);
        subject.on_key(&mut modals, key(KeyCode::Up), None);
        assert_eq!(subject.focus, 0);
        assert_eq!(subject.scroll.get(), 0);
    }

    /// A readout of every role's provider, `overrides` replacing the claude default.
    fn providers(overrides: &[(&str, &str)]) -> BTreeMap<String, SettingValue> {
        let mut readout: BTreeMap<String, SettingValue> = ROLES
            .iter()
            .map(|role| {
                (
                    format!("{role}_provider"),
                    SettingValue::Str("claude".into()),
                )
            })
            .collect();
        for (key, value) in overrides {
            readout.insert((*key).into(), SettingValue::Str((*value).into()));
        }
        readout
    }

    const ROLES: [&str; 5] = ["research", "planner", "builder", "reviewer", "discovery"];

    fn shown(overlay: &SettingsOverlay, field: &str) -> bool {
        overlay
            .visible()
            .iter()
            .any(|entry| matches!(entry, Entry::Row(row) if row.key == field))
    }

    #[test]
    fn model_rows_hide_when_their_provider_lacks_model_selection() {
        let mut subject = overlay();
        let full = subject.visible().len();
        subject.sync_readout(&providers(&[("builder_provider", "vibe")]));
        assert!(!shown(&subject, "builder_model"));
        for role in ROLES {
            assert!(shown(&subject, &format!("{role}_provider")));
            if role != "builder" {
                assert!(shown(&subject, &format!("{role}_model")));
            }
        }
        assert_eq!(subject.visible().len(), full - 1);

        subject.sync_readout(&providers(&[("builder_provider", "codex")]));
        assert!(shown(&subject, "builder_model"));
        subject.sync_readout(&providers(&[("builder_provider", "mistral")]));
        assert!(!shown(&subject, "builder_model"));
        subject.sync_readout(&providers(&[("builder_provider", "garbage")]));
        assert!(shown(&subject, "builder_model"));
        subject.sync_readout(&BTreeMap::new());
        assert!(shown(&subject, "builder_model"));
    }

    #[test]
    fn a_draft_provider_overrides_the_readout_for_visibility() {
        let mut subject = overlay();
        subject.sync_readout(&providers(&[("builder_provider", "vibe")]));
        subject.drafts.insert(
            "builder_provider".into(),
            SettingValue::Str("claude".into()),
        );
        assert!(shown(&subject, "builder_model"));

        subject.drafts.clear();
        subject.sync_readout(&providers(&[]));
        subject
            .drafts
            .insert("builder_provider".into(), SettingValue::Str("vibe".into()));
        assert!(!shown(&subject, "builder_model"));
    }

    #[test]
    fn cycling_a_provider_keeps_focus_on_it_and_shifts_later_rows() {
        let mut subject = overlay();
        let mut modals = stack();
        subject.sync_readout(&providers(&[]));
        focus_field(&mut subject, "builder_provider");
        // claude -> codex -> vibe
        subject.on_key(&mut modals, key(KeyCode::Right), str("claude"));
        let draft = subject.drafts.get("builder_provider").cloned();
        subject.on_key(&mut modals, key(KeyCode::Right), draft);
        assert_eq!(
            subject.drafts.get("builder_provider"),
            Some(&SettingValue::Str("vibe".into()))
        );
        assert!(!shown(&subject, "builder_model"));
        assert_eq!(subject.focused_row().unwrap().key, "builder_provider");

        // Cycling back from a later row keeps that row focused.
        focus_field(&mut subject, "run_mode");
        subject.settle_draft("builder_provider", &providers(&[]));
        assert!(shown(&subject, "builder_model"));
        assert_eq!(subject.focused_row().unwrap().key, "run_mode");
    }

    #[test]
    fn hiding_the_focused_model_row_moves_focus_to_the_previous_entry_and_closes_its_editor() {
        let mut subject = overlay();
        let mut modals = stack();
        subject.sync_readout(&providers(&[]));
        focus_field(&mut subject, "builder_model");
        subject.on_key(&mut modals, key(KeyCode::Enter), None);
        assert!(subject.editor.is_some());
        subject.sync_readout(&providers(&[("builder_provider", "vibe")]));
        assert_eq!(subject.focused_row().unwrap().key, "builder_provider");
        assert!(subject.editor.is_none());
        assert!(subject.status.is_none());
    }

    #[test]
    fn a_hidden_rows_draft_is_still_pending() {
        let mut subject = overlay();
        subject
            .drafts
            .insert("builder_model".into(), SettingValue::Str("opus".into()));
        subject.sync_readout(&providers(&[("builder_provider", "vibe")]));
        assert!(!shown(&subject, "builder_model"));
        assert!(
            subject
                .pending()
                .iter()
                .any(|(_, key, _)| key == "builder_model")
        );
    }

    fn cycle(subject: &mut SettingsOverlay, field: &str, current: &str, code: KeyCode) {
        focus_field(subject, field);
        subject.on_key(&mut stack(), key(code), str(current));
    }

    fn model_draft(subject: &SettingsOverlay, role: &str) -> Option<SettingValue> {
        subject.drafts.get(&format!("{role}_model")).cloned()
    }

    #[test]
    fn changing_a_provider_resets_its_model_to_the_provider_default() {
        let mut subject = overlay();
        subject.sync_readout(&providers(&[]));
        subject
            .drafts
            .insert("builder_model".into(), SettingValue::Str("opus".into()));
        cycle(&mut subject, "builder_provider", "claude", KeyCode::Right);
        assert_eq!(
            subject.drafts.get("builder_provider"),
            Some(&SettingValue::Str("codex".into()))
        );
        assert_eq!(
            model_draft(&subject, "builder"),
            Some(SettingValue::Str(String::new()))
        );
        let keys: Vec<String> = subject.pending().into_iter().map(|(_, k, _)| k).collect();
        let provider = keys.iter().position(|k| k == "builder_provider").unwrap();
        let model = keys.iter().position(|k| k == "builder_model").unwrap();
        assert!(provider < model);
    }

    #[test]
    fn drafting_the_same_provider_keeps_the_model() {
        let mut subject = overlay();
        subject.sync_readout(&providers(&[]));
        subject
            .drafts
            .insert("builder_model".into(), SettingValue::Str("opus".into()));
        // codex -> claude, which is the readout's provider.
        cycle(&mut subject, "builder_provider", "codex", KeyCode::Left);
        assert_eq!(
            subject.drafts.get("builder_provider"),
            Some(&SettingValue::Str("claude".into()))
        );
        assert_eq!(
            model_draft(&subject, "builder"),
            Some(SettingValue::Str("opus".into()))
        );
    }

    #[test]
    fn an_alias_of_the_same_provider_keeps_the_model() {
        let mut subject = overlay();
        subject.sync_readout(&providers(&[("builder_provider", "vibe")]));
        subject
            .drafts
            .insert("builder_model".into(), SettingValue::Str("opus".into()));
        // Cycling never lands on the alias, but the editor path can write it.
        subject.draft("builder_provider", SettingValue::Str("mistral".into()));
        assert_eq!(
            subject.drafts.get("builder_provider"),
            Some(&SettingValue::Str("mistral".into()))
        );
        assert_eq!(
            model_draft(&subject, "builder"),
            Some(SettingValue::Str("opus".into()))
        );
    }

    #[test]
    fn cancel_restores_the_provider_and_model() {
        let mut subject = overlay();
        let mut modals = stack();
        subject.sync_readout(&providers(&[]));
        cycle(&mut subject, "builder_provider", "claude", KeyCode::Right);
        assert_eq!(subject.drafts.len(), 2);
        subject.begin_close(&mut modals);
        assert_eq!(modals.top(), Some(Modal::Confirm));
        // Cancel (third row) keeps both drafts.
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        subject.on_confirm_key(&mut modals, KeyCode::Down);
        subject.on_confirm_key(&mut modals, KeyCode::Enter);
        assert_eq!(subject.drafts.len(), 2);
        // Discard drops both.
        subject.begin_close(&mut modals);
        subject.confirm_selected = 1;
        assert_eq!(
            subject.on_confirm_key(&mut modals, KeyCode::Enter),
            Action::CloseSettings
        );
        assert!(subject.drafts.is_empty());
        assert!(subject.pending().is_empty());
    }

    #[test]
    fn a_reset_leaves_other_roles_models_untouched() {
        let mut subject = overlay();
        subject.sync_readout(&providers(&[]));
        for role in ROLES {
            subject
                .drafts
                .insert(format!("{role}_model"), SettingValue::Str("opus".into()));
        }
        cycle(&mut subject, "builder_provider", "claude", KeyCode::Right);
        for role in ROLES {
            let expected = if role == "builder" { "" } else { "opus" };
            assert_eq!(
                model_draft(&subject, role),
                Some(SettingValue::Str(expected.into())),
                "{role}"
            );
            let provider = subject.drafts.contains_key(&format!("{role}_provider"));
            assert_eq!(provider, role == "builder", "{role}");
        }
    }

    #[test]
    fn follow_focus_clamps_after_rows_hide() {
        let mut subject = overlay();
        subject.list.set(Rect::new(0, 0, 40, 10));
        subject.focus = subject.visible().len() - 1;
        subject.follow_focus(subject.visible().len());
        let all_vibe: Vec<(String, &str)> = ROLES
            .iter()
            .map(|role| (format!("{role}_provider"), "vibe"))
            .collect();
        let overrides: Vec<(&str, &str)> = all_vibe.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        subject.sync_readout(&providers(&overrides));
        let len = subject.visible().len();
        assert!(subject.focus < len);
        assert_eq!(subject.focused(), *subject.visible().last().unwrap());
        assert!(subject.scroll.get() <= len - 10);
    }
}
