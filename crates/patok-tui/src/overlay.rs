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
//!
//! The role sections (SPEC section 11) are the one part of the row model that
//! is not one row per registry key: the General section carries the Agent
//! profile row ([`FieldKind::Profile`], a selector that switches at once
//! through the engine's profile command rather than drafting) and each role
//! section carries one summary row per role ([`FieldKind::Role`]), and the
//! role's dialog ([`crate::agents`]) edits the role's whole agent list as
//! drafts on the `<role>_provider`, `<role>_model` and
//! `<role>_extra_agents` keys. [`SettingsOverlay::pending`] expands a role
//! row back into those keys, so a draft with no row of its own is still saved.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use patok_config::{
    EnumSpelling, FieldKind as CoreFieldKind, SettingValue, Theme, UpdateChannel, daemon_field,
    daemon_help, daemon_label, tui_help,
};
use patok_providers::ProviderName;
use ratatui::layout::Rect;

use crate::agents::{ROLES, RoleDialog};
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
    /// A whole number greater than zero, at most `u32::MAX`; the zero
    /// rejection names seconds for the `_secs` keys and stays unit-neutral
    /// for the others (T31.1).
    PositiveUint,
    /// A number in 0.0..=1.0.
    Float,
}

/// A row's field kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A checkbox toggled with Enter or Space.
    Bool,
    /// An enumerated field cycled with Left, Right or Enter; the accepted spellings in
    /// cycle order.
    Enum(&'static [&'static str]),
    /// A number edited inline with Enter to save and Ctrl+U to clear.
    Number(Number),
    /// Free text edited inline; the empty string clears an optional field.
    Text,
    /// A role summary row of a role section (SPEC section 11): Enter, Space
    /// or a click opens the role's dialog, which edits the role's agents. The
    /// index addresses [`ROLES`]; the row's key is the role's provider key.
    Role(usize),
    /// The Profile row of the General section (T8.3): it shows the selected
    /// profile and Left/Right (h/l) switch it at once through the engine's
    /// profile command -- a selector, never a draft, so it is absent from
    /// [`SettingsOverlay::pending`]. Its key is `profile`, which is a
    /// selector field and not a `DAEMON_FIELDS` key, so the drift test
    /// ignores the row.
    Profile,
}

/// One editable (or read-only) field of the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: &'static str,
    pub label: &'static str,
    pub schema: Schema,
    pub kind: FieldKind,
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
// editor) and `agent_pane_split` (the TUI has a fixed split and no dragging).
// The role sections are the exception to one-row-per-key: the General
// section's Profile row is the `profile` selector (not a
// `DAEMON_FIELDS` key, so the drift test ignores it) and the five role rows
// stand for the fifteen `<role>_provider` / `<role>_model` /
// `<role>_extra_agents` keys (the builder has no extras), which the drift
// test and [`SettingsOverlay::pending`] expand back out of each role row.
// The engine and shell versions left the sections: they render as a muted
// line in the overlay's status line while no status message shows.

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
        // The agent-list keys have no row of their own since the role
        // sections became one summary row per role; the role rows expand into
        // them (see [`SettingsOverlay::pending`]), so no `daemon_row` is ever
        // built from an Agents key.
        CoreFieldKind::Agents => {
            unreachable!("agent list keys are covered by the role rows, not a row of their own")
        }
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
    }
}

/// One role summary row of a role section (SPEC section 11): the row that
/// opens the role's dialog. Its key is the role's provider key (its help text
/// and its draft lookups route through it) and it stands for all three of the
/// role's keys; its label is `agents` -- the section header and the dialog's
/// title carry the role's name.
fn role_row(index: usize) -> Row {
    Row {
        key: ROLES[index].provider,
        label: "agents",
        schema: Schema::Daemon,
        kind: FieldKind::Role(index),
    }
}

/// The General section (SPEC section 11): how a run proceeds, then the Profile
/// row -- the `profile` selector field whose help the row routes
/// through.
static GENERAL_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        daemon_row("run_mode"),
        Row {
            key: "profile",
            label: "Profile",
            schema: Schema::Daemon,
            kind: FieldKind::Profile,
        },
    ]
});

static RESEARCH_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        role_row(0),
        daemon_row("skip_research_for_simple"),
        daemon_row("groupwise_research"),
    ]
});

static PLANNER_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        role_row(1),
        daemon_row("plan_enabled"),
        daemon_row("groupwise_plan"),
    ]
});

static BUILDER_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| vec![role_row(2)]);

static REVIEWER_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        role_row(3),
        daemon_row("review_in_loop"),
        daemon_row("skip_review_for_simple"),
        daemon_row("review_confidence_threshold"),
        daemon_row("groupwise_review"),
        daemon_row("review_multipass_threshold"),
        daemon_row("confidence_threshold"),
        daemon_row("review_task_severity"),
        daemon_row("review_fix_rounds"),
    ]
});

static DISCOVERY_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        role_row(4),
        daemon_row("discovery_cooldown_secs"),
        daemon_row("discovery_cooldown_cap_secs"),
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
        daemon_row("output_line_limit"),
    ]
});

static DISPLAY_SECTION: LazyLock<Vec<Row>> = LazyLock::new(|| {
    vec![
        Row {
            key: "theme",
            label: "theme",
            schema: Schema::Tui,
            kind: FieldKind::Enum(Theme::SPELLINGS),
        },
        Row {
            key: "truecolor",
            label: "truecolor",
            schema: Schema::Tui,
            kind: FieldKind::Enum(&["auto", "on", "off"]),
        },
        Row {
            key: "preview_wrap",
            label: "preview wrap",
            schema: Schema::Tui,
            kind: FieldKind::Bool,
        },
        Row {
            key: "update_channel",
            label: "update channel",
            schema: Schema::Tui,
            kind: FieldKind::Enum(UpdateChannel::SPELLINGS),
        },
    ]
});

/// The overlay's sections in display order (SPEC section 11).
pub(crate) static SECTIONS: &[Section] = &[
    Section {
        title: "General",
        expanded: true,
        group: "general",
        rows: &GENERAL_SECTION,
    },
    Section {
        title: "Research",
        expanded: true,
        group: "research",
        rows: &RESEARCH_SECTION,
    },
    Section {
        title: "Planner",
        expanded: true,
        group: "planner",
        rows: &PLANNER_SECTION,
    },
    Section {
        title: "Builder",
        expanded: true,
        group: "builder",
        rows: &BUILDER_SECTION,
    },
    Section {
        title: "Reviewer",
        expanded: true,
        group: "reviewer",
        rows: &REVIEWER_SECTION,
    },
    Section {
        title: "Discovery",
        expanded: true,
        group: "discovery",
        rows: &DISCOVERY_SECTION,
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
/// of its rows. The settings overlay uses `Entry<Row>` over its sections; the
/// theme picker (T116.1) uses `Entry<&'static str>` over its Dark/Light theme
/// groups.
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

/// What the profile name dialog confirms (T8.4): adding a new profile, or
/// renaming the profile captured when the dialog opened -- the target name is
/// captured at open time, not read at confirm time, because the selected
/// profile can change while the dialog is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileNameKind {
    /// Add a new profile with the buffer's name.
    Add,
    /// Rename the profile `from` to the buffer's name.
    Rename { from: String },
}

/// The profile name dialog's state (T8.4): what confirming does, the name
/// buffer (a rename pre-fills the current name), a one-line error message and
/// the rects its mouse hit-testing reads. Whether it is open lives on the
/// modal stack (`Modal::ProfileName`); the overlay owns this state, like the
/// role dialog's.
pub struct ProfileNameDialog {
    /// What Enter confirms.
    pub kind: ProfileNameKind,
    /// The name buffer being edited.
    pub buffer: String,
    /// A one-line message inside the dialog (a validation error); the dialog
    /// stays open while it shows.
    pub status: Option<String>,
    /// The dialog's close button rect at the last render; a click on it runs
    /// the dialog's Esc key.
    pub close: Cell<Rect>,
    /// The dialog's bottom line rect at the last render; its buttons' mouse
    /// hit-testing reads it.
    pub footer: Cell<Rect>,
}

/// The profile delete confirmation's choices (T8.4), in render order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileDeleteChoice {
    /// Delete the captured profile through the engine's profile command.
    Delete,
    /// Close the dialog; the profile stays.
    Cancel,
}

impl ProfileDeleteChoice {
    pub fn label(self) -> &'static str {
        match self {
            ProfileDeleteChoice::Delete => "Delete",
            ProfileDeleteChoice::Cancel => "Cancel",
        }
    }

    /// The one-line explanation rendered after the label.
    pub fn detail(self) -> &'static str {
        match self {
            ProfileDeleteChoice::Delete => "remove the profile from the config file",
            ProfileDeleteChoice::Cancel => "keep the profile",
        }
    }
}

/// The dialog's rows through the shared choice-dialog component; the trait
/// only forwards to the inherent methods above.
impl Choice for ProfileDeleteChoice {
    fn label(&self) -> &'static str {
        (*self).label()
    }

    fn detail(&self) -> &'static str {
        (*self).detail()
    }
}

/// The dialog's rows, top to bottom; the delete dialog's `selected` indexes
/// this list. The default selection is the first row, Delete, like the
/// delete-task dialog's.
pub const PROFILE_DELETE_CHOICES: [ProfileDeleteChoice; 2] =
    [ProfileDeleteChoice::Delete, ProfileDeleteChoice::Cancel];

/// The profile delete confirmation's state (T8.4): the profile name captured
/// when the dialog opened, the selected row and the rects its mouse
/// hit-testing reads. Whether it is open lives on the modal stack
/// (`Modal::ProfileDelete`); the overlay owns this state.
pub struct ProfileDeleteDialog {
    /// The profile Enter on Delete deletes, captured when the dialog opened.
    pub name: String,
    /// The selected row; indexes [`PROFILE_DELETE_CHOICES`].
    pub selected: usize,
    /// The dialog's close button rect at the last render; a click on it runs
    /// the dialog's Esc key.
    pub close: Cell<Rect>,
    /// The dialog's choice rows' area rect at the last render; the row
    /// hit-test splits it by row.
    pub body: Cell<Rect>,
    /// The dialog's bottom line rect at the last render; its buttons' mouse
    /// hit-testing reads it.
    pub footer: Cell<Rect>,
}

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
    pub drafts: BTreeMap<String, SettingValue>,
    /// The engine readout of the role keys (`_provider`, `_model`,
    /// `_extra_agents`), mirrored by the app at open, on `ConfigChanged` and on
    /// each applied save; the role dialog and the summary rows read it.
    pub(crate) readout: BTreeMap<String, SettingValue>,
    /// The open role dialog's state (SPEC section 8); whether it is open lives
    /// on the modal stack (`Modal::RoleDialog`).
    pub role_dialog: Option<RoleDialog>,
    /// The open profile name dialog's state (T8.4); whether it is open lives
    /// on the modal stack (`Modal::ProfileName`).
    pub profile_name: Option<ProfileNameDialog>,
    /// The open profile delete confirmation's state (T8.4); whether it is open
    /// lives on the modal stack (`Modal::ProfileDelete`).
    pub profile_delete: Option<ProfileDeleteDialog>,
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
        self.role_dialog = None;
        self.profile_name = None;
        self.profile_delete = None;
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
        self.role_dialog = None;
        self.profile_name = None;
        self.profile_delete = None;
        self.confirm_selected = 0;
        self.status = None;
    }

    /// Whether drafted changes exist that no save has applied yet.
    pub fn dirty(&self) -> bool {
        !self.drafts.is_empty()
    }

    /// The drafted changes in row-model order, for the driver's save flow to apply
    /// and persist one by one. A role row expands into its provider, model and
    /// extras keys (in that order): the dialog drafts those keys, and a draft
    /// with no row of its own behind it is still saved through the role row.
    /// The Profile row never appears: it switches at once through the engine's
    /// profile command and is never drafted (T8.3).
    pub fn pending(&self) -> Vec<(Schema, String, SettingValue)> {
        let mut pending = Vec::new();
        for section in SECTIONS {
            for row in section.rows.iter() {
                match row.kind {
                    FieldKind::Role(role) => {
                        let spec = &ROLES[role];
                        let mut keys = vec![spec.provider, spec.model];
                        if let Some(extras) = spec.extras {
                            keys.push(extras);
                        }
                        for key in keys {
                            if let Some(value) = self.drafts.get(key) {
                                pending.push((row.schema, key.to_string(), value.clone()));
                            }
                        }
                    }
                    // The Profile row is a selector that acts at once through
                    // the engine's profile command; it is never drafted.
                    FieldKind::Profile => {}
                    _ => {
                        if let Some(value) = self.drafts.get(row.key) {
                            pending.push((row.schema, row.key.to_string(), value.clone()));
                        }
                    }
                }
            }
        }
        pending
    }

    /// The focusable entries in display order: each section header and its rows
    /// when the section is expanded.
    pub fn visible(&self) -> Vec<Entry<Row>> {
        let mut entries = Vec::new();
        for (index, section) in SECTIONS.iter().enumerate() {
            entries.push(Entry::Header(index));
            if self.expanded.get(index).copied().unwrap_or(false) {
                entries.extend(section.rows.iter().map(|row| Entry::Row(*row)));
            }
        }
        entries
    }

    /// Drafts `value` for `key`. Editing only updates the draft map; the close
    /// dialog's save choice is what applies and persists it. The provider-to-model
    /// reset lives in the role dialog's own editing logic ([`crate::agents`]).
    fn draft(&mut self, key: &str, value: SettingValue) {
        self.drafts.insert(key.to_string(), value);
    }

    /// The label as named away from its row: a role section's short labels rely
    /// on the header, so the message carries the section title.
    fn qualified_label(row: Row) -> String {
        for section in SECTIONS {
            if !section
                .rows
                .iter()
                .any(|candidate| candidate.key == row.key && candidate.schema == row.schema)
            {
                continue;
            }
            if section
                .rows
                .iter()
                .any(|candidate| matches!(candidate.kind, FieldKind::Role(_)))
            {
                return format!("{} {}", section.title, row.label);
            }
            return row.label.to_string();
        }
        row.label.to_string()
    }

    /// What a validation error calls `field`: a role section's row is named by
    /// its section title and label, any other row by its config key.
    fn error_subject(field: &str) -> String {
        SECTIONS
            .iter()
            .filter(|section| {
                section
                    .rows
                    .iter()
                    .any(|row| matches!(row.kind, FieldKind::Role(_)))
            })
            .find_map(|section| {
                section
                    .rows
                    .iter()
                    .find(|row| row.key == field)
                    .map(|row| format!("{} {}", section.title, row.label))
            })
            .unwrap_or_else(|| field.to_string())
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
                Self::qualified_label(row)
            ),
            StatusLevel::Info,
        ));
    }

    /// Mirrors the engine's role-key readout for the role dialog and the summary
    /// rows (the app calls this at open and on `ConfigChanged`).
    pub(crate) fn sync_readout(&mut self, settings: &BTreeMap<String, SettingValue>) {
        self.copy_readout(settings);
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
        self.drafts.retain(|key, _| !locked.contains_key(key));
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| locked.contains_key(editor.field))
        {
            self.editor = None;
            self.status = None;
        }
    }

    /// Spends the draft of an applied field while the readout follows, in one step so
    /// a provider's draft and readout never show a flicker in between.
    pub(crate) fn settle_draft(&mut self, field: &str, settings: &BTreeMap<String, SettingValue>) {
        self.drafts.remove(field);
        self.copy_readout(settings);
    }

    fn copy_readout(&mut self, settings: &BTreeMap<String, SettingValue>) {
        self.readout = settings
            .iter()
            .filter(|(key, _)| {
                key.ends_with("_provider")
                    || key.ends_with("_model")
                    || key.ends_with("_extra_agents")
            })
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
            // Enter and Space on a role row open the role's dialog in
            // `overlay_key` (modal.rs), before the override guard, so they
            // never reach here; Left and Right do nothing on a role row.
            FieldKind::Role(_) => Action::None,
            // The Profile row's Left/Right (h/l) switching is handled in
            // `overlay_key` (modal.rs), which reads the app's profile list;
            // every key that reaches here does nothing on it.
            FieldKind::Profile => Action::None,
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
        self.draft(row.key, enum_submit_value(row.key, next));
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
        // The error names the row the way the editing status does (SPEC
        // section 11): a role section's row by its section title and label,
        // any other row by its config key.
        let subject = Self::error_subject(editor.field);
        match editor.kind {
            FieldKind::Number(Number::Uint) => {
                let secs: u32 = editor
                    .buffer
                    .parse()
                    .map_err(|_| format!("{} must be a whole number", subject))?;
                Ok(SettingValue::Uint(u64::from(secs)))
            }
            FieldKind::Number(Number::PositiveUint) => {
                let secs: u32 = editor
                    .buffer
                    .parse()
                    .map_err(|_| format!("{} must be a whole number", subject))?;
                if secs == 0 {
                    // The unit noun follows the row's key: the `_secs` fields
                    // count seconds, every other positive whole number (the
                    // output line limit, T31.1) is unit-neutral.
                    let expect = if editor.field.ends_with("_secs") {
                        "a whole number of seconds greater than zero"
                    } else {
                        "a whole number greater than zero"
                    };
                    return Err(format!("{subject} must be {expect}"));
                }
                Ok(SettingValue::Uint(u64::from(secs)))
            }
            FieldKind::Number(Number::Float) => {
                let value: f64 = editor
                    .buffer
                    .parse()
                    .map_err(|_| format!("{} must be a number", subject))?;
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
                        subject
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
                + GENERAL_SECTION.len()
                + RESEARCH_SECTION.len()
                + PLANNER_SECTION.len()
                + BUILDER_SECTION.len()
                + REVIEWER_SECTION.len()
                + DISCOVERY_SECTION.len()
                + TIMEOUTS_SECTION.len()
                + GIT_SECTION.len()
                + HISTORY_SECTION.len()
                + DISPLAY_SECTION.len()
        );
        assert_eq!(entries[0], Entry::Header(0));
        // The list ends on the last real entry row, with no button after it.
        assert_eq!(*entries.last().unwrap(), Entry::Row(DISPLAY_SECTION[3]));
        assert!(entries.contains(&Entry::Row(GENERAL_SECTION[0])));
        assert!(entries.contains(&Entry::Row(GIT_SECTION[0])));
        assert!(entries.contains(&Entry::Row(DISPLAY_SECTION[0])));
        // A folded section contributes only its header.
        let mut overlay = overlay();
        overlay.toggle_section(9);
        assert!(
            overlay
                .visible()
                .iter()
                .all(|entry| !matches!(entry, Entry::Row(row) if row.schema == Schema::Tui))
        );
    }

    #[test]
    fn the_sections_match_the_spec_layout() {
        let titles: Vec<&str> = SECTIONS.iter().map(|section| section.title).collect();
        assert_eq!(
            titles,
            [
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
            ]
        );
        let groups: Vec<&str> = SECTIONS.iter().map(|section| section.group).collect();
        assert_eq!(
            groups,
            [
                "general",
                "research",
                "planner",
                "builder",
                "reviewer",
                "discovery",
                "timeouts_and_pauses",
                "git",
                "learnings_history",
                "display_and_theme",
            ]
        );
        let keys = |index: usize| -> Vec<&str> {
            SECTIONS[index].rows.iter().map(|row| row.key).collect()
        };
        assert_eq!(keys(0), ["run_mode", "profile"]);
        assert_eq!(
            keys(1),
            [
                "research_provider",
                "skip_research_for_simple",
                "groupwise_research"
            ]
        );
        assert_eq!(
            keys(2),
            ["planner_provider", "plan_enabled", "groupwise_plan"]
        );
        assert_eq!(keys(3), ["builder_provider"]);
        assert_eq!(
            keys(4),
            [
                "reviewer_provider",
                "review_in_loop",
                "skip_review_for_simple",
                "review_confidence_threshold",
                "groupwise_review",
                "review_multipass_threshold",
                "confidence_threshold",
                "review_task_severity",
                "review_fix_rounds",
            ]
        );
        assert_eq!(
            keys(5),
            [
                "discovery_provider",
                "discovery_cooldown_secs",
                "discovery_cooldown_cap_secs"
            ]
        );
        assert_eq!(
            keys(6),
            [
                "agent_timeout_secs",
                "pause_between_tasks_secs",
                "pause_between_agents_secs",
                "pause_between_cycles_secs",
                "engine_idle_timeout_secs",
                "adaptive_pauses",
            ]
        );
        // The role sections' short labels (SPEC section 11): each relies on
        // its section header, so the same label repeats across sections.
        let labels = |index: usize| -> Vec<&str> {
            SECTIONS[index].rows.iter().map(|row| row.label).collect()
        };
        assert_eq!(labels(1), ["agents", "skip for simple tasks", "groupwise"]);
        assert_eq!(labels(2), ["agents", "enabled", "groupwise"]);
        assert_eq!(labels(3), ["agents"]);
        assert_eq!(
            labels(4),
            [
                "agents",
                "enabled",
                "skip for simple tasks",
                "skip after N passes",
                "groupwise",
                "multipass threshold",
                "finding confidence",
                "task severity",
                "fix rounds",
            ]
        );
        assert_eq!(labels(5), ["agents", "cooldown", "cooldown cap"]);
        // The General section's second row is the profile selector, labelled
        // "Profile"; each role section opens with its summary row,
        // labelled "agents" (the header and the dialog title carry the role).
        assert!(matches!(SECTIONS[0].rows[1].kind, FieldKind::Profile));
        assert_eq!(SECTIONS[0].rows[1].label, "Profile");
        for (index, section) in SECTIONS[1..=5].iter().enumerate() {
            let row = section.rows[0];
            assert!(matches!(row.kind, FieldKind::Role(role) if role == index));
            assert_eq!(row.label, "agents");
            assert_eq!(row.key, ROLES[index].provider);
            assert_eq!(row.schema, Schema::Daemon);
        }
        // No version rows anywhere in the model.
        assert!(
            SECTIONS
                .iter()
                .flat_map(|section| section.rows.iter())
                .all(|row| row.key != "engine_version" && row.key != "shell_version")
        );
    }

    #[test]
    fn the_editing_status_names_the_role_behind_a_short_label() {
        // A role section's short label relies on its header, so the status
        // line shown away from the row qualifies it with the section title
        // (SPEC section 11); a row outside the role sections keeps its bare
        // label.
        let row = |key: &str| {
            SECTIONS
                .iter()
                .flat_map(|section| section.rows.iter())
                .find(|row| row.key == key)
                .copied()
                .unwrap_or_else(|| panic!("`{key}` has no row"))
        };
        fn status_text(overlay: &SettingsOverlay) -> &str {
            overlay
                .status
                .as_ref()
                .map(|(text, _)| text.as_str())
                .unwrap_or("")
        }
        let mut subject = overlay();
        subject.open_editor(row("review_fix_rounds"), None);
        assert_eq!(
            status_text(&subject),
            "Editing Reviewer fix rounds -- Enter confirms, Ctrl+U clears, Esc cancels"
        );
        subject.open_editor(row("discovery_cooldown_secs"), None);
        assert_eq!(
            status_text(&subject),
            "Editing Discovery cooldown -- Enter confirms, Ctrl+U clears, Esc cancels"
        );
        subject.open_editor(row("discovery_cooldown_cap_secs"), None);
        assert_eq!(
            status_text(&subject),
            "Editing Discovery cooldown cap -- Enter confirms, Ctrl+U clears, Esc cancels"
        );
        subject.open_editor(row("agent_timeout_secs"), None);
        assert_eq!(
            status_text(&subject),
            "Editing agent timeout -- Enter confirms, Ctrl+U clears, Esc cancels"
        );
    }

    #[test]
    fn a_validation_error_names_the_role_behind_a_short_label() {
        // A local validation error names the row the way the editing status
        // does: a role section's short label relies on its header, so the
        // message carries the section title (SPEC section 11); a row outside
        // the role sections keeps its config key.
        let row = |key: &str| {
            SECTIONS
                .iter()
                .flat_map(|section| section.rows.iter())
                .find(|row| row.key == key)
                .copied()
                .unwrap_or_else(|| panic!("`{key}` has no row"))
        };
        let cases = [
            (
                "confidence_threshold",
                "",
                "Reviewer finding confidence must be a number",
            ),
            (
                "confidence_threshold",
                "1.5",
                "Reviewer finding confidence must be a number between 0.0 and 1.0",
            ),
            (
                "review_fix_rounds",
                "",
                "Reviewer fix rounds must be a whole number",
            ),
            (
                "discovery_cooldown_secs",
                "",
                "Discovery cooldown must be a whole number",
            ),
            (
                "discovery_cooldown_cap_secs",
                "0",
                "Discovery cooldown cap must be a whole number of seconds greater than zero",
            ),
            (
                "agent_timeout_secs",
                "0",
                "agent_timeout_secs must be a whole number of seconds greater than zero",
            ),
        ];
        for (field, input, expected) in cases {
            let mut subject = overlay();
            let mut modals = stack();
            subject.open_editor(row(field), None);
            for c in input.chars() {
                subject.on_key(&mut modals, key(KeyCode::Char(c)), None);
            }
            subject.on_key(&mut modals, key(KeyCode::Enter), None);
            assert_eq!(
                subject.status,
                Some((expected.to_string(), StatusLevel::Error)),
                "field `{field}` with input `{input}`"
            );
            assert!(
                subject.editor.is_some(),
                "field `{field}` with input `{input}` keeps the editor open"
            );
        }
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
        // carries its own label and description. A role row uses its provider
        // key's help and is labelled `agents`.
        let mut subject = overlay();
        assert_eq!(
            subject.focused_help().map(|(label, _)| label),
            Some("General")
        );
        assert!(
            subject
                .focused_help()
                .is_some_and(|(_, text)| text.contains("which profile is selected"))
        );
        focus_field(&mut subject, "research_provider");
        assert_eq!(
            subject.focused_help().map(|(label, _)| label),
            Some("agents")
        );
        assert!(
            subject
                .focused_help()
                .is_some_and(|(_, text)| text.contains("research role"))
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
        assert_eq!(entries.len(), full - RESEARCH_SECTION.len());
        // Focus clamps into range and never lands on a hidden row.
        overlay.focus = usize::MAX / 2;
        assert!(overlay.focus >= entries.len());
        assert_eq!(overlay.focused(), Entry::Row(DISPLAY_SECTION[3]));
        assert!(!entries.contains(&Entry::Row(RESEARCH_SECTION[0])));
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
        assert_eq!(overlay.visible().len(), full - RESEARCH_SECTION.len());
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
        assert_eq!(subject.visible().len(), full - RESEARCH_SECTION.len());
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
        focus_field(&mut subject, "auto_push_remote");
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
        // Past that point the offset decreases one row per Up press, keeping the
        // cursor at viewport row 4.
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
    /// against it.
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

    #[test]
    fn a_role_rows_drafts_are_pending_through_the_row_expansion() {
        // The dialog drafts the role's three keys; pending() finds them through
        // the one role row, in provider, model, extras order.
        let mut subject = overlay();
        subject
            .drafts
            .insert("reviewer_model".into(), SettingValue::Str("opus".into()));
        subject
            .drafts
            .insert("reviewer_extra_agents".into(), SettingValue::Agents(vec![]));
        subject.drafts.insert(
            "reviewer_provider".into(),
            SettingValue::Str("codex".into()),
        );
        let pending: Vec<(Schema, String, SettingValue)> = subject.pending();
        let keys: Vec<&str> = pending.iter().map(|(_, key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "reviewer_provider",
                "reviewer_model",
                "reviewer_extra_agents",
            ]
        );
        // The builder row expands into only its two keys.
        let mut subject = overlay();
        subject
            .drafts
            .insert("builder_model".into(), SettingValue::Str(String::new()));
        let keys: Vec<String> = subject.pending().into_iter().map(|(_, k, _)| k).collect();
        assert_eq!(keys, ["builder_model"]);
    }

    #[test]
    fn copy_readout_keeps_the_role_keys() {
        let mut subject = overlay();
        let settings: BTreeMap<String, SettingValue> = [
            (
                "research_provider".to_string(),
                SettingValue::Str("claude".into()),
            ),
            (
                "research_model".to_string(),
                SettingValue::Str("opus".into()),
            ),
            (
                "research_extra_agents".to_string(),
                SettingValue::Agents(vec![]),
            ),
            ("run_mode".to_string(), SettingValue::Str("sprint".into())),
        ]
        .into_iter()
        .collect();
        subject.copy_readout(&settings);
        assert_eq!(subject.readout.len(), 3);
        assert!(subject.readout.contains_key("research_provider"));
        assert!(subject.readout.contains_key("research_model"));
        assert!(subject.readout.contains_key("research_extra_agents"));
        assert!(!subject.readout.contains_key("run_mode"));
    }
}
