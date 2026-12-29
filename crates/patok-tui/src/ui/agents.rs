//! The role dialog's renderer (SPEC section 8): a centered modal titled
//! `<Role> agents` with the column headers, one numbered row per agent
//! (agent 1 marked `lead`), the parallel-run explanation under the rows
//! (every role but the builder), a status line and the two-zone bottom line
//! with the key hints left and the Done button right. The rows scroll when
//! they do not fit; the rects the mouse hit-testing reads are recorded in the
//! dialog state.

use patok_providers::ProviderName;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::common::{base_style, render_modal_footer, selected_row_style};
use super::modal::{ModalTitle, render_modal_frame};
use crate::agents::{PARALLEL_EXPLANATION, ROLES, agent_override_source, role_agents};
use crate::app::App;
use crate::modal::{Modal, ModalLayer};

/// The role dialog's rect: centered, three fifths of the width (at least 54
/// columns), tall enough for the header, the agent rows, the explanation, the
/// status line and the footer, clamped to the screen.
pub(crate) fn role_dialog_area(app: &App, screen: Rect) -> Rect {
    let Some(dialog) = app.overlay.role_dialog.as_ref() else {
        return Rect::default();
    };
    let rows = role_agents(&app.overlay, dialog.role).len();
    let explanation = ROLES[dialog.role].extras.is_some();
    let width = (screen.width * 3 / 5).max(54).min(screen.width);
    // Borders (2) + column header (1) + rows + explanation (blank + wrapped
    // lines) + status line (1) + footer (1).
    let inner = 1 + rows + explanation_height(width.saturating_sub(2), explanation) + 2;
    let height = u16::try_from(inner + 2)
        .unwrap_or(u16::MAX)
        .min(screen.height)
        .max(7);
    crate::geom::centered(screen, width, height.min(screen.height))
}

/// The explanation block's height: a blank line plus the wrapped text, or 0
/// for the builder (which has no extra agents to explain).
fn explanation_height(width: u16, present: bool) -> usize {
    if !present {
        return 0;
    }
    1 + wrap_text(PARALLEL_EXPLANATION, usize::from(width.max(1))).len()
}

/// A plain word wrap of `text` at `width` columns, for the explanation block.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        let next = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if next.chars().count() > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current = word.to_string();
        } else {
            current = next;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// The model cell's text for one agent: the model, "Provider default" when
/// empty, or `—` for a provider without model selection (which has no picker).
fn model_cell(provider: &str, model: &str) -> String {
    let supports = ProviderName::parse(provider)
        .and_then(ProviderName::kind)
        .map(|kind| kind.info().supports_model_selection)
        .unwrap_or(true);
    if !supports {
        return "—".to_string();
    }
    if model.is_empty() {
        "Provider default".to_string()
    } else {
        model.to_string()
    }
}

/// The role dialog (SPEC section 8). Rendered only while
/// `app.overlay.role_dialog` is `Some`; the modal stack decides whether the
/// dialog is open.
pub(crate) fn render_role_dialog(frame: &mut Frame, app: &App) {
    let Some(dialog) = app.overlay.role_dialog.as_ref() else {
        return;
    };
    let theme = app.theme();
    let spec = &ROLES[dialog.role];
    let agents = role_agents(&app.overlay, dialog.role);
    let area = Modal::RoleDialog.area(app, frame.area());
    let title = format!(" {} agents ", spec.title);
    let chrome = render_modal_frame(frame, theme, area, ModalTitle::Centered(&title));
    dialog.close.set(chrome.close);
    let inner = chrome.inner;
    let explanation = spec.extras.is_some();
    let [header, rows, expl, status, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(
            u16::try_from(explanation_height(inner.width, explanation)).unwrap_or(0),
        ),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    // The column headers, aligned with the rows below.
    let provider_width = agents
        .iter()
        .map(|agent| agent.provider.chars().count())
        .max()
        .unwrap_or(0)
        .max("provider".len());
    let model_width = agents
        .iter()
        .map(|agent| model_cell(&agent.provider, &agent.model).chars().count())
        .max()
        .unwrap_or(0)
        .max("model".len());
    frame.render_widget(
        Paragraph::new(Line::from(format!(
            "    {:<provider_width$}  {:<model_width$}",
            "provider", "model"
        ))),
        header,
    );

    // The numbered agent rows, scrolled to keep the focus visible.
    let height = usize::from(rows.height.max(1));
    let start = dialog.scroll.get().min(agents.len().saturating_sub(height));
    dialog.scroll.set(start);
    dialog.list.set(rows);
    let lines: Vec<Line> = agents
        .iter()
        .enumerate()
        .map(|(index, agent)| {
            agent_row_line(app, dialog, index, agent, provider_width, model_width)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines[start..].to_vec()), rows);
    super::common::render_scrollbar(frame, theme, rows, start, lines.len());

    // The explanation under the rows, every role but the builder: a blank
    // line, then the wrapped text.
    if explanation {
        let mut lines: Vec<Line> = vec![Line::default()];
        lines.extend(
            wrap_text(PARALLEL_EXPLANATION, usize::from(inner.width.max(1)))
                .into_iter()
                .map(|line| Line::styled(line, Style::new().fg(theme.muted_text))),
        );
        frame.render_widget(Paragraph::new(lines), expl);
    }

    // The status line: the dialog's message, or the custom buffer's hint.
    if let Some(text) = &dialog.status {
        frame.render_widget(
            Paragraph::new(Line::styled(
                text.clone(),
                Style::new().fg(theme.highlighted_text),
            )),
            status,
        );
    }

    // The bottom line's two zones: the key hints left, Done right.
    dialog.footer.set(footer);
    render_modal_footer(
        frame,
        footer,
        &["↑↓ move", "←→ provider", "Enter model"],
        &Modal::RoleDialog.buttons(app),
        theme,
    );
}

/// One agent row: the focus marker, the 1-based number, the provider and model
/// columns, `lead` on agent 1, and the override source on a read-only row.
/// While the custom-model buffer is open, the focused row's model cell renders
/// the buffer with the block cursor.
fn agent_row_line(
    app: &App,
    dialog: &crate::agents::RoleDialog,
    index: usize,
    agent: &patok_config::AgentEntry,
    provider_width: usize,
    model_width: usize,
) -> Line<'static> {
    let theme = app.theme();
    let focused = index == dialog.focus;
    let marker = if focused { "▶ " } else { "  " };
    let source = agent_override_source(&app.daemon_overrides, dialog.role, index);
    let custom_open = focused && dialog.custom.is_some();
    let model = if custom_open {
        dialog.custom.clone().unwrap_or_default()
    } else {
        model_cell(&agent.provider, &agent.model)
    };
    let lead = if index == 0 { "  lead" } else { "" };
    let read_only = source
        .map(|source| format!("  [set by {source}]"))
        .unwrap_or_default();
    let mut spans = vec![
        Span::raw(format!(
            "{marker}{:>2}  {:<provider_width$}  ",
            index + 1,
            agent.provider
        )),
        Span::raw(format!("{model:<model_width$}")),
    ];
    if custom_open {
        // The block cursor at the end of the buffer, the overlay editor's
        // cursor style (T138.1).
        spans.push(Span::styled(
            " ",
            Style::new()
                .fg(theme.highlighted_text)
                .add_modifier(Modifier::REVERSED),
        ));
    }
    spans.push(Span::raw(format!("{lead}{read_only}")));
    let mut line = Line::from(spans).style(base_style(theme));
    if focused {
        line = line.style(selected_row_style(theme));
    } else if source.is_some() {
        // A read-only row reads as low-emphasis next to the editable ones.
        line = line.style(Style::new().fg(theme.muted_text));
    }
    line
}
