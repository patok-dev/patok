//! The settings overlay, its help box and the unsaved-changes dialog.

use patok_config::SettingValue;
use patok_providers::ProviderName;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use super::common::{
    ENTRY_INDENT, base_style, group_header_line, render_modal_footer, render_scrollbar,
    selected_row_style,
};
use super::modal::{ModalTitle, render_modal_frame};
use crate::agents::{ROLES, role_agents};
use crate::app::App;
use crate::modal::{Modal, ModalLayer};
use crate::overlay::{
    Entry, FieldKind, PROFILE_DELETE_CHOICES, ProfileNameKind, Row, SECTIONS, SETTINGS_CHOICES,
    StatusLevel,
};
use crate::theme::Theme;

/// The settings overlay rect: Large --
/// 90% of the width and 80% of the height, at least 80x24, clamped to the screen and
/// centered.
pub fn settings_area(screen: Rect) -> Rect {
    let width = (screen.width * 9 / 10).max(80).min(screen.width);
    let height = (screen.height * 4 / 5).max(24).min(screen.height);
    crate::geom::centered(screen, width, height)
}

/// The settings body width from which the help box (T85.1) fits beside the
/// settings list instead of under it.
pub const SETTINGS_HELP_BESIDE_WIDTH: u16 = 96;
/// The help box's (T85.1) width in the beside placement.
pub const SETTINGS_HELP_PANEL_WIDTH: u16 = 40;
/// The help box's (T85.1) height in the under placement.
pub const SETTINGS_HELP_PANEL_HEIGHT: u16 = 8;

/// The settings body's two areas (T85.1): the settings list and the help box --
/// side by side once the body is wide enough for both, the help box under the
/// list otherwise.
pub fn settings_body_areas(body: Rect) -> (Rect, Rect) {
    if body.width >= SETTINGS_HELP_BESIDE_WIDTH {
        let [list, help] = Layout::horizontal([
            Constraint::Min(1),
            Constraint::Length(SETTINGS_HELP_PANEL_WIDTH),
        ])
        .areas(body);
        (list, help)
    } else {
        let [list, help] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(SETTINGS_HELP_PANEL_HEIGHT),
        ])
        .areas(body);
        (list, help)
    }
}

/// The settings overlay: a Large modal titled "Settings --
/// Patok" with an accent-coloured [ X ] close button top right, a scrollable body of collapsible
/// sections, a status line and a bottom line of key hints left, Close button right (T59.1).
/// The body splits into the list and a help box describing the focused entry (T85.1):
/// beside the list on a wide body, under it on a narrow one. Edits show as drafted values;
/// nothing is applied until the close dialog's save choice.
pub(crate) fn render_settings_overlay(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let area = Modal::Overlay.area(app, frame.area());
    let chrome = render_modal_frame(
        frame,
        theme,
        area,
        ModalTitle::Centered(" Settings -- Patok "),
    );
    app.overlay.close.set(chrome.close);
    let inner = chrome.inner;
    let [body, status_line, footer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let (list, help) = settings_body_areas(body);

    let entries = app.overlay.visible();
    let lines: Vec<Line> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| settings_row_line(app, index, entry, usize::from(list.width)))
        .collect();
    // The offset follows the cursor from the key path (`move_focus`) and the
    // wheel moves it freely (`scroll_by`); the render only records the list
    // rect and clamps the offset into the scrollable range, so folds and
    // resizes self-heal without pulling the wheel's free offset back into
    // the cursor's margin band.
    let height = usize::from(list.height.max(1));
    let start = app
        .overlay
        .scroll
        .get()
        .min(lines.len().saturating_sub(height));
    app.overlay.list.set(list);
    app.overlay.scroll.set(start);
    frame.render_widget(Paragraph::new(lines[start..].to_vec()), list);
    render_scrollbar(frame, theme, list, start, lines.len());
    render_settings_help(frame, help, app, theme);

    match &app.overlay.status {
        Some((text, StatusLevel::Error)) => frame.render_widget(
            Paragraph::new(Line::styled(
                text.clone(),
                Style::new().fg(theme.highlighted_text),
            )),
            status_line,
        ),
        Some((text, StatusLevel::Info)) => frame.render_widget(
            Paragraph::new(Line::styled(
                text.clone(),
                Style::new().fg(theme.highlighted_text),
            )),
            status_line,
        ),
        // The engine and shell versions left the Agents section: while no
        // status message shows, they render as a muted line here, at the
        // bottom of the window (SPEC section 8).
        None => frame.render_widget(
            Paragraph::new(Line::styled(
                format!(
                    "engine {} · shell {}",
                    app.engine_version,
                    env!("CARGO_PKG_VERSION")
                ),
                Style::new().fg(theme.muted_text),
            )),
            status_line,
        ),
    }
    // The bottom line's two zones (T59.1): the content key hints on the left,
    // the Close button on the right, in the shared footer renderer.
    app.overlay.footer.set(footer);
    // A role row opens its dialog; overridden rows are read-only; the
    // Profile row switches the selected profile with Left/Right (T8.3) and
    // creates, renames and deletes profiles with n/r/d (T8.4).
    let profile_hint;
    let edit = match app.overlay.focused() {
        Entry::Row(row) if matches!(row.kind, FieldKind::Role(_)) => "Enter/Space agents",
        Entry::Row(row) if app.override_source(row.schema, row.key).is_some() => "read-only",
        Entry::Row(row) if matches!(row.kind, FieldKind::Profile) => {
            // `r` and `d` act on the selected profile, so they are offered
            // only while one is selected; `default` is fixed (T8.4).
            profile_hint = if app.profile.is_some() {
                "←→ switch profile · n new · r rename · d delete"
            } else {
                "←→ switch profile · n new"
            };
            profile_hint
        }
        _ => "Enter/Space edit",
    };
    // Hints that do not fit the zone left of the buttons are dropped whole
    // (the shared tail-drop), never clipped mid-word -- the same fitting the
    // role dialog's footer applies.
    let buttons = Modal::Overlay.buttons(app);
    let used: u16 = crate::hit::footer_button_rects(footer, &buttons)
        .iter()
        .map(|rect| rect.width)
        .sum();
    let hint_width = usize::from(footer.width.saturating_sub(used + 2));
    let hints = super::common::fitted_hints(&["↑↓ move", edit, "←→ fold/cycle"], hint_width);
    render_modal_footer(frame, footer, &hints, &buttons, theme);
}

/// The settings overlay's help box (T85.1): a bordered box titled with the
/// focused entry's label -- the section's title on a header -- holding the
/// focused entry's description from the owning schema's registry, wrapped to
/// the box's width in the theme's help colour. No focused entry (unreachable
/// while every section renders its header) renders the empty box.
pub(super) fn render_settings_help(frame: &mut Frame, help: Rect, app: &App, theme: Theme) {
    frame.render_widget(Clear, help);
    let (label, text) = app.overlay.focused_help().unwrap_or(("", ""));
    let block = Block::default()
        .borders(Borders::ALL)
        .style(base_style(theme))
        .title_top(Line::from(format!(" {label} ")).centered());
    frame.render_widget(
        Paragraph::new(Line::styled(text, Style::new().fg(theme.muted_text)))
            .wrap(Wrap { trim: true }),
        block.inner(help),
    );
    frame.render_widget(block, help);
}

/// The unsaved-changes dialog's rect: a small centered modal, at least 54 columns
/// wide and 9 rows tall, clamped to the screen -- the shared choice-dialog
/// rect (finding 6).
#[cfg(any(test, feature = "test-support"))]
pub fn settings_confirm_area(screen: Rect) -> Rect {
    crate::choice::choice_area(screen)
}

/// The unsaved-changes dialog (Esc or q on a dirty overlay): a centered
/// " Unsaved changes " modal with the three choices as a vertical list --
/// the selected choice in the shared selected-row style (T118.1) -- and a
/// two-zone bottom line of hints left, buttons right (T59.1), styled like
/// the stop dialog. Rendered on top of everything else. The shared
/// choice-dialog renderer draws it (finding 6); this records the rects its
/// mouse hit-testing reads.
pub(crate) fn render_settings_confirm(frame: &mut Frame, app: &App) {
    let rects = super::choice::render_choice_dialog(
        frame,
        app.theme(),
        " Unsaved changes ",
        &SETTINGS_CHOICES,
        app.overlay.confirm_selected,
        Modal::Confirm.area(app, frame.area()),
        &Modal::Confirm.buttons(app),
    );
    app.overlay.confirm_close.set(rects.close);
    app.overlay.confirm_body.set(rects.body);
    app.overlay.confirm_footer.set(rects.footer);
}

/// The profile name dialog's rect (T8.4): a small centered modal, at least 54
/// columns wide and 7 rows tall (the border, the Name label, the input line,
/// the status line and the footer), clamped to the screen.
pub(crate) fn profile_name_area(screen: Rect) -> Rect {
    let width = (screen.width * 3 / 5).max(54).min(screen.width);
    let height = 7.min(screen.height);
    crate::geom::centered(screen, width, height)
}

/// The profile name dialog (T8.4): a centered modal titled "New profile" or
/// "Rename profile <name>", a Name label, the text buffer with the block
/// cursor (its head clipped on a narrow modal so the cursor stays inside),
/// the dialog's status line (a validation error) and the bottom line's
/// Confirm and Cancel buttons. Records the rects its mouse hit-testing reads.
pub(crate) fn render_profile_name(frame: &mut Frame, app: &App) {
    let Some(dialog) = app.overlay.profile_name.as_ref() else {
        return;
    };
    let theme = app.theme();
    let area = Modal::ProfileName.area(app, frame.area());
    let title = match &dialog.kind {
        ProfileNameKind::Add => " New profile ".to_string(),
        ProfileNameKind::Rename { from } => format!(" Rename profile {from} "),
    };
    let chrome = render_modal_frame(frame, theme, area, ModalTitle::Centered(&title));
    dialog.close.set(chrome.close);
    let inner = chrome.inner;
    let [label, input, status, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(Line::styled("Name", Style::new().fg(theme.muted_text))),
        label,
    );
    // The buffer with the block cursor at its end, the overlay editor's
    // cursor style (T138.1); a narrow modal clips the buffer's head so the
    // cursor stays inside the right edge.
    let avail = usize::from(input.width).saturating_sub(2).max(1);
    let skip = dialog.buffer.chars().count().saturating_sub(avail);
    let shown: String = dialog.buffer.chars().skip(skip).collect();
    let spans = vec![
        Span::raw("› "),
        Span::raw(shown),
        Span::styled(
            " ",
            Style::new()
                .fg(theme.highlighted_text)
                .add_modifier(Modifier::REVERSED),
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(spans)), input);
    if let Some(text) = &dialog.status {
        frame.render_widget(
            Paragraph::new(Line::styled(
                text.clone(),
                Style::new().fg(theme.highlighted_text),
            )),
            status,
        );
    }
    dialog.footer.set(footer);
    render_modal_footer(frame, footer, &[], &Modal::ProfileName.buttons(app), theme);
}

/// The profile delete confirmation (T8.4): a centered "Delete profile <name>"
/// choice dialog over the shared renderer, like the delete-task dialog;
/// records the rects its mouse hit-testing reads.
pub(crate) fn render_profile_delete(frame: &mut Frame, app: &App) {
    let Some(dialog) = app.overlay.profile_delete.as_ref() else {
        return;
    };
    let title = format!(" Delete profile {} ", dialog.name);
    let rects = super::choice::render_choice_dialog(
        frame,
        app.theme(),
        &title,
        &PROFILE_DELETE_CHOICES,
        dialog.selected,
        Modal::ProfileDelete.area(app, frame.area()),
        &Modal::ProfileDelete.buttons(app),
    );
    dialog.close.set(rects.close);
    dialog.body.set(rects.body);
    dialog.footer.set(rects.footer);
}

/// One overlay row as a rendered line: section headers carry the collapse marker,
/// booleans a checkbox, enums their current choice in cycle markers, numbers and text
/// their value (or the live editor buffer while it is open), and role rows their
/// agents summary (SPEC section 8). Entry rows render indented past the focus marker so
/// they nest under their
/// section header; headers keep the bare marker margin. The
/// focused row carries a cursor marker and renders in the shared selected-row
/// style (T118.1): the highlighted-text foreground on the normal modal
/// background, bold.
pub(super) fn settings_row_line(
    app: &App,
    index: usize,
    entry: &Entry<Row>,
    width: usize,
) -> Line<'static> {
    let theme = app.theme();
    let focused = index == app.overlay.focus;
    let marker = if focused { "▶ " } else { "  " };
    let row_marker = format!("{marker}{}", " ".repeat(ENTRY_INDENT));
    let mut line = match entry {
        Entry::Header(section) => {
            let expanded = app.overlay.expanded(*section);
            let title = SECTIONS
                .get(*section)
                .map(|section| section.title)
                .unwrap_or_default();
            group_header_line(marker, expanded, title)
        }
        Entry::Row(row) => {
            let editor = app
                .overlay
                .editor
                .as_ref()
                .filter(|editor| editor.field == row.key);
            let is_overridden = override_source(app, row).is_some();
            let suffix = override_suffix(app, row);
            let suffix_len = suffix.chars().count();

            match row.kind {
                FieldKind::Role(role) => role_row_line(app, row, role, &row_marker, width),
                FieldKind::Profile => {
                    // The Profile row (T8.3): the selected profile in cycle
                    // markers, `default` when unset, in the section's aligned
                    // label column. Overridden, it drops the markers and names
                    // its source, like the other read-only rows.
                    let name = app.profile.as_deref().unwrap_or("default");
                    let label_width = agents_label_width();
                    let prefix = format!("{row_marker}{:<label_width$}  ", row.label);
                    let label = if is_overridden {
                        format!("{prefix}{name}{suffix}")
                    } else {
                        format!("{prefix}‹ {name} ›")
                    };
                    Line::from(label)
                }
                FieldKind::Bool => {
                    let checked = setting_display_value(app, row.key)
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    let checkbox = if checked { "[x]" } else { "[ ]" };
                    let label = if is_overridden {
                        format!("{row_marker}{} {}{}", checkbox, row.label, suffix)
                    } else {
                        format!("{row_marker}{} {}", checkbox, row.label)
                    };
                    Line::from(label)
                }
                FieldKind::Enum(values) => {
                    let value = enum_display(app, row.key, values);
                    // For overridden enum rows, drop the cycle markers
                    let label = if is_overridden {
                        format!("{row_marker}{}  {}{}", row.label, value, suffix)
                    } else {
                        format!("{row_marker}{}  ‹ {value} ›", row.label)
                    };
                    Line::from(label)
                }
                FieldKind::Number(_) | FieldKind::Text => {
                    // A field whose editor is open renders the buffer (mid-edit
                    // protection: a reload cannot clobber an in-flight edit).
                    let unset = "(not set)";
                    let value = match editor {
                        Some(editor) => editor.buffer.clone(),
                        None => match setting_display_value(app, row.key) {
                            Some(SettingValue::Str(text)) if text.is_empty() => unset.to_string(),
                            Some(value) => value.to_string(),
                            None => unset.to_string(),
                        },
                    };
                    let prefix = format!("{row_marker}{}  ", row.label);
                    // A narrow body clips the value's head so the tail — where the
                    // block cursor sits when the editor is open — stays inside the
                    // modal's right edge instead of being pushed off screen.
                    // For overridden rows, subtract the suffix length from available width.
                    let effective_width = if is_overridden {
                        width.saturating_sub(suffix_len).max(1)
                    } else {
                        width
                    };
                    let avail = effective_width
                        .saturating_sub(prefix.chars().count() + usize::from(editor.is_some()))
                        .max(1);
                    let skip = value.chars().count().saturating_sub(avail);
                    let shown: String = value.chars().skip(skip).collect();
                    let mut spans = vec![Span::raw(prefix), Span::raw(shown)];
                    if is_overridden {
                        spans.push(Span::raw(suffix));
                    }
                    if editor.is_some() {
                        // The block cursor at the end of the buffer, wearing
                        // the highlighted-text foreground (T138.1), the colour
                        // selected rows and the scrollbar thumb already share.
                        spans.push(Span::styled(
                            " ",
                            Style::new()
                                .fg(theme.highlighted_text)
                                .add_modifier(Modifier::REVERSED),
                        ));
                    }
                    Line::from(spans)
                }
            }
        }
    };
    if focused {
        line = line.style(selected_row_style(theme));
    }
    line
}

/// One agent's summary text: `provider/model`, or just `provider` for the
/// default model or a provider without model selection (SPEC section 8).
fn agent_summary(agent: &patok_config::AgentEntry) -> String {
    let supports_model_selection = ProviderName::parse(&agent.provider)
        .and_then(ProviderName::kind)
        .map(|kind| kind.info().supports_model_selection)
        // An unknown provider is shown with its model when it has one: the
        // summary cannot know better.
        .unwrap_or(true);
    if !agent.model.is_empty() && supports_model_selection {
        format!("{}/{}", agent.provider, agent.model)
    } else {
        agent.provider.clone()
    }
}

/// The summary text of a role row that fits `avail` columns: every agent
/// joined with ` · `, or -- when too long -- the whole agents from the start
/// that fit, ending in `+N` with N the number left out (SPEC section 8).
fn fitted_summary(parts: &[String], avail: usize) -> String {
    let full = parts.join(" · ");
    if full.chars().count() <= avail {
        return full;
    }
    for kept in (0..parts.len()).rev() {
        let left_out = parts.len() - kept;
        let candidate = if kept == 0 {
            format!("+{left_out}")
        } else {
            format!("{} · +{left_out}", parts[..kept].join(" · "))
        };
        if candidate.chars().count() <= avail {
            return candidate;
        }
    }
    format!("+{}", parts.len()).chars().take(avail).collect()
}

/// The Agents section's aligned label column width: the widest of the role
/// titles and the Profile row's label, so every row of the section lines up
/// as in the SPEC mock.
fn agents_label_width() -> usize {
    ROLES
        .iter()
        .map(|role| role.title.chars().count())
        .chain(std::iter::once("Profile".chars().count()))
        .max()
        .unwrap_or(0)
}

/// One role summary row of the Agents section (SPEC section 8): the role
/// title in the section's aligned label column, then every agent's
/// `provider/model` summary joined with ` · ` (drafted values first), truncated
/// to end in `+N` when too long. When any of the role's three keys is
/// overridden, a `[set by <source>]` suffix names each distinct source once,
/// and its width is reserved before the summary is truncated.
fn role_row_line(
    app: &App,
    row: &Row,
    role: usize,
    row_marker: &str,
    width: usize,
) -> Line<'static> {
    let spec = &ROLES[role];
    // The labels align in one column, as in the SPEC mock.
    let label_width = agents_label_width();
    let prefix = format!("{row_marker}{:<label_width$}  ", row.label);
    // The override sources of the role's three keys, each distinct source once.
    let mut sources: Vec<&str> = Vec::new();
    for key in [Some(spec.provider), Some(spec.model), spec.extras]
        .into_iter()
        .flatten()
    {
        if let Some(source) = app.daemon_overrides.get(key)
            && !sources.contains(&source.as_str())
        {
            sources.push(source.as_str());
        }
    }
    let suffix = if sources.is_empty() {
        String::new()
    } else {
        format!("  [set by {}]", sources.join(", "))
    };
    let avail = width
        .saturating_sub(prefix.chars().count() + suffix.chars().count())
        .max(1);
    let agents = role_agents(&app.overlay, role);
    let parts: Vec<String> = agents.iter().map(agent_summary).collect();
    let summary = fitted_summary(&parts, avail);
    Line::from(format!("{prefix}{summary}{suffix}"))
}

/// Returns the override source for a row, if any.
fn override_source<'a>(app: &'a App, row: &Row) -> Option<&'a str> {
    app.override_source(row.schema, row.key)
}

/// Formats the override suffix for a row.
fn override_suffix(app: &App, row: &Row) -> String {
    override_source(app, row)
        .map(|source| format!("  [set by {}]", source))
        .unwrap_or_default()
}

/// One entry's current display value: the engine-reported readout for daemon fields,
/// the shell's tui mirror for tui fields (rendering reads the same data the overlay's
/// key handling does).
pub(super) fn setting_display_value(app: &App, key: &str) -> Option<SettingValue> {
    let row = SECTIONS
        .iter()
        .flat_map(|section| section.rows.iter())
        .find(|row| row.key == key)?;
    app.setting_value(Entry::Row(*row))
}

/// An enum row's current choice, defaulting to the cycle's first value.
pub(super) fn enum_display(app: &App, key: &str, values: &[&str]) -> String {
    let current =
        setting_display_value(app, key).and_then(|value| value.as_str().map(str::to_string));
    match current {
        Some(choice) if values.contains(&choice.as_str()) => choice,
        _ => values.first().copied().unwrap_or_default().to_string(),
    }
}
