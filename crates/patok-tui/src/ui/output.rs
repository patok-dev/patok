//! The agent output frame: its title, pane rendering and session lines. The
//! lifecycle status lines the event reducer appends (the started, finished
//! and human-duration formatters) live in the shared output module
//! ([`patok_core::output`]); the frame keeps the timer's `mm:ss` formatting.

use patok_core::event::AgentSlot;
use patok_core::output::{LineKind, OutLine, Pane, agent_display};
use patok_providers::ProviderKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::time::Duration;

use super::common::{
    collapsed_title_width, fitted_prefix, render_collapsed, render_frame_scrollbar,
    render_hints_strip, split_hints_row,
};
use crate::app::App;
use crate::geom::{clusters, wrap_widths};
use crate::markdown::markdown_lines;
use crate::row_cache::RowCache;
use crate::selection::{Glyph, PaneKey, RowRef, View, merge_runs, part_runs};
use crate::tabs::AgentTabs;
use crate::theme::Theme;
use crate::view::FrameFocus;

/// The agent output frame's key hints (T71.1): the keys its focused state
/// owns -- the scroll keys move the output, PageUp/PageDown page through it,
/// `End` resumes the live follow, and Tab moves the keys to the other frame.
/// T124.1 dropped the leading `v rail view` entry (as T75.1 did for the
/// idle `q quit` hint), and T125.1 removed the `v` binding itself.
pub(super) fn output_hints() -> Vec<&'static str> {
    vec!["↑↓ scroll", "PgUp/PgDn page", "End follow", "Tab tasks"]
}

/// The provider's harness name for the output frame title ("claude" -> "Claude Code");
/// a slug no engine provider spells (the unimplemented names, the mock) passes
/// through unchanged.
pub(super) fn provider_display_name(provider: &str) -> &str {
    match ProviderKind::parse(provider) {
        Some(kind) => kind.info().harness_name,
        None => provider,
    }
}

/// The output frame title: " Builder | Claude Code - claude-sonnet-5.5 ", dropping the
/// model first and then the provider when `width` is too narrow; the agent type
/// always stays, so the title is never empty.
#[cfg(any(test, feature = "test-support"))]
pub fn output_title(agent: &str, provider: &str, model: &str, width: usize) -> String {
    output_title_parts(agent, provider, model, None, width).0
}

/// What survives the width squeeze (T31.1): the agent type always stays; the
/// model drops first, then the provider, then the timer.
struct KeptTitle {
    provider: Option<String>,
    model: Option<String>,
    timer: Option<String>,
}

/// The output frame title's left side from its kept parts: `" {agent}"`, then
/// `" | {provider}"` and `" - {model}"` when they survived, closed by a
/// trailing space.
#[cfg(any(test, feature = "test-support"))]
fn left_title(agent: &str, provider: Option<&str>, model: Option<&str>) -> String {
    let mut left = format!(" {agent}");
    if let Some(provider) = provider {
        left.push_str(" | ");
        left.push_str(provider);
    }
    if let Some(model) = model {
        left.push_str(" - ");
        left.push_str(model);
    }
    left.push(' ');
    left
}

/// The shared T31.1 truncation decision: which of the provider, model and
/// timer survive `width` columns. The candidates drop the model first, then
/// the provider; each is tried with the timer (`left + right <= width`),
/// then without it. The agent type always stays, so the title is never
/// empty. The fit itself is the shared [`fitted_prefix`] tail-drop over the
/// parts' costs, with the always-kept agent (its two surrounding spaces) as
/// the base.
fn kept_title(
    agent: &str,
    provider: &str,
    model: &str,
    timer: Option<&str>,
    width: usize,
) -> KeptTitle {
    let timer = timer.map(|t| format!(" {t} "));
    // The left side's fixed cost (` {agent} `), then the optional parts'
    // costs in the order they drop: the provider with its ` | `, then the
    // model with its ` - ` (which never renders without the provider).
    let base = agent.chars().count() + 2;
    let mut costs = Vec::new();
    if !provider.is_empty() {
        costs.push(3 + provider.chars().count());
        if !model.is_empty() {
            costs.push(3 + model.chars().count());
        }
    }
    let right_len = timer.as_ref().map_or(0, |t| t.chars().count());
    // With the timer: the longest prefix that fits beside it (the timer
    // survives even beside a bare agent when the pair fits).
    let with_timer = width.saturating_sub(right_len);
    if base <= with_timer {
        let (kept, _) = fitted_prefix(costs.iter().copied(), base, 0, with_timer);
        return KeptTitle {
            provider: (kept >= 1).then(|| provider.to_string()),
            model: (kept >= 2).then(|| model.to_string()),
            timer,
        };
    }
    // The timer is the last element to disappear: without it, the left parts
    // try against the full width.
    if base <= width {
        let (kept, _) = fitted_prefix(costs.iter().copied(), base, 0, width);
        return KeptTitle {
            provider: (kept >= 1).then(|| provider.to_string()),
            model: (kept >= 2).then(|| model.to_string()),
            timer: None,
        };
    }
    KeptTitle {
        provider: None,
        model: None,
        timer: None,
    }
}

/// The output frame title in two parts: the agent type with provider and model
/// on the left, the running timer on the right. A narrow `width` drops the model
/// first, then the provider, and only then the timer; the agent type always
/// keeps its surrounding spaces, so the left side is never empty.
#[cfg(any(test, feature = "test-support"))]
pub fn output_title_parts(
    agent: &str,
    provider: &str,
    model: &str,
    timer: Option<&str>,
    width: usize,
) -> (String, String) {
    let kept = kept_title(agent, provider, model, timer, width);
    (
        left_title(agent, kept.provider.as_deref(), kept.model.as_deref()),
        kept.timer.unwrap_or_default(),
    )
}

/// The output frame title in per-segment spans (T37.1): the agent type name
/// keeps its agent colour and bold while the separator, provider, model and
/// timer carry the theme's low-emphasis `detail_colour`. Concatenated, the
/// spans are exactly [`output_title_parts`]'s strings, so the T31.1 truncation
/// behaviour is shared.
pub fn output_title_spans(
    agent: &str,
    provider: &str,
    model: &str,
    timer: Option<&str>,
    width: usize,
    agent_colour: Color,
    detail_colour: Color,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let kept = kept_title(agent, provider, model, timer, width);
    let agent_style = Style::new().fg(agent_colour).bold();
    let detail_style = Style::new().fg(detail_colour);
    // The agent span closes itself when nothing else survived the squeeze.
    let mut left = vec![Span::styled(
        if kept.provider.is_none() {
            format!(" {agent} ")
        } else {
            format!(" {agent}")
        },
        agent_style,
    )];
    if let Some(provider) = kept.provider.as_deref() {
        if let Some(model) = kept.model.as_deref() {
            left.push(Span::styled(format!(" | {provider}"), detail_style));
            left.push(Span::styled(format!(" - {model} "), detail_style));
        } else {
            left.push(Span::styled(format!(" | {provider} "), detail_style));
        }
    }
    let right = kept
        .timer
        .map(|timer| vec![Span::styled(timer, detail_style)])
        .unwrap_or_default();
    (left, right)
}

/// A session's elapsed time as `mm:ss` with zero-padded minutes.
pub fn format_elapsed(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    format!("{:02}:{:02}", total / 60, total % 60)
}

pub(super) fn render_output(frame: &mut Frame, app: &App, area: Rect, collapsed: bool) {
    let theme = app.theme();
    app.layout.tab_areas.borrow_mut().clear();
    let tabs = app.run.tabs.as_ref();
    let tab = tabs.and_then(|group| group.selected_tab());
    // T29.1: the pane and its key come from the selected member tab. The
    // orchestrator tab is the main stream itself, so it gives `None` and the
    // run's own output -- a mouse selection on the main stream survives tabs
    // appearing. T23.1: a replaced group restarts line numbers, so the
    // group's unique id is part of a member key.
    let member = tabs.and_then(|group| group.member_tab());
    let pane_key: PaneKey = match (tabs, member) {
        (Some(group), Some(tab)) => Some((group.id, tab.slot)),
        _ => None,
    };
    // D33.1: a replaced tab group restarts line numbers, so its cached row
    // counts are dropped; the main stream's key (`None`) always stays.
    app.layout
        .rows
        .borrow_mut()
        .retain_group(tabs.map(|group| group.id));
    // The title names the selected tab's agent; an orchestrator that has not
    // started yet has none, so agent 1's tab stands in (the orchestrator runs
    // as agent 1), which keeps the title from flickering with member events;
    // failing that, the run's readout stands in.
    let (provider, model) = match tab {
        Some(tab) if !tab.provider.is_empty() => (
            tab.provider.as_str(),
            tab.model.as_deref().unwrap_or_default(),
        ),
        Some(tab) if tab.slot == AgentSlot::Orchestrator => {
            match tabs.and_then(|group| group.tabs.iter().find(|t| t.slot == AgentSlot::Agent(1))) {
                Some(first) if !first.provider.is_empty() => (
                    first.provider.as_str(),
                    first.model.as_deref().unwrap_or_default(),
                ),
                _ => (app.run.provider.as_str(), app.run.model.as_str()),
            }
        }
        _ => (app.run.provider.as_str(), app.run.model.as_str()),
    };
    let timer = app.session_elapsed().map(format_elapsed);
    // The agent type name keeps its fixed agent colour in every theme (T11.1,
    // T24.1, T110.1); the frame title is the one surface that keeps the
    // fixated name colour (T117.1), and the separator, provider, model and
    // timer render in the theme's low-emphasis detail colour (T37.1).
    let title_colour = Theme::agent_name_color(theme, &app.run.agent);
    let title_width = if collapsed {
        collapsed_title_width(area.width)
    } else {
        usize::from(area.width.saturating_sub(2))
    };
    let (left, right) = output_title_spans(
        &agent_display(&app.run.agent),
        provider_display_name(provider),
        model,
        timer.as_deref(),
        title_width,
        title_colour,
        theme.muted_text,
    );
    if collapsed {
        // A single line has no pane: nothing to scroll while it is hidden.
        app.layout.max_scroll.set(0);
        app.layout.output_bar.set(Rect::default());
        // T23.1: a collapsed frame records an empty view.
        record_view(frame, app, theme, pane_key, Rect::default(), Vec::new());
        render_collapsed(frame, area, left, right, "↓", theme);
        return;
    }
    let mut block = Block::default()
        .borders(Borders::ALL)
        .title_top(Line::from(left));
    // The running session timer sits right-aligned on the same title line.
    if !right.is_empty() {
        block = block.title_top(Line::from(right).right_aligned());
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // The focused frame reserves its bottom inner row for the key hints strip
    // (T71.1); the unfocused frame keeps the full inner area and no strip.
    // T23.2: the focus read is `view_focus`, so a press-held drag keeps the
    // pre-press row -- a hints row appearing would shift the text by one row.
    let (mut content, hints_row) = split_hints_row(inner, app.view_focus() == FrameFocus::Output);
    if let Some(group) = tabs
        && content.height > 1
    {
        render_tabs(
            frame,
            app,
            group,
            Rect {
                height: 1,
                ..content
            },
        );
        content.y += 1;
        content.height -= 1;
    }
    let (max_scroll, rows) = render_pane(
        frame,
        theme,
        member.map_or(&app.run.output, |tab| &tab.pane),
        app.scroll,
        "no output yet",
        content,
        &mut app.layout.rows.borrow_mut(),
        pane_key,
    );
    app.layout.max_scroll.set(max_scroll);
    // T23.1: record the view the render drew, drop a stale selection and
    // paint the highlight of the one that survives.
    record_view(frame, app, theme, pane_key, content, rows);
    // The scroll bar on the frame's right border column (T19.1), over the
    // content rows only -- the tab row and the hints row keep the plain
    // border -- recorded for the mouse hit-testing.
    let start = max_scroll - app.scroll.min(max_scroll);
    let bar = render_frame_scrollbar(frame, theme, area, content, start, max_scroll);
    app.layout.output_bar.set(bar);
    let mut hints = output_hints();
    if tabs.is_some() {
        hints.insert(0, "←→ agents");
    }
    render_hints_strip(frame, hints_row, &hints, theme);
}

/// T23.1: records the output text the last render drew and drops a stored
/// selection whose pane or whole-screen rect no longer matches -- a tab
/// switch (by key, click or engine event) or a terminal resize. Frame rects
/// are deliberately not compared: the focus change and the "Copied" message
/// resize the frame, and the highlight has to survive them. Paints the
/// surviving selection's highlight over the drawn text.
fn record_view(
    frame: &mut Frame,
    app: &App,
    theme: Theme,
    pane_key: PaneKey,
    rect: Rect,
    rows: Vec<RowRef>,
) {
    let mut state = app.selection.borrow_mut();
    if let Some(selection) = state.selection.as_ref()
        && (selection.pane != pane_key || selection.screen != app.layout.screen.get())
    {
        state.selection = None;
    }
    state.view = View {
        rect,
        pane: pane_key,
        rows,
    };
    if let Some(range) = state
        .selection
        .as_ref()
        .and_then(|selection| selection.range())
    {
        // The existing "selected" look (ui/tasks.rs): the theme's
        // highlighted text on reversed cells.
        let style = Style::new()
            .fg(theme.highlighted_text)
            .add_modifier(Modifier::REVERSED);
        crate::selection::highlight(frame.buffer_mut(), &state.view, range, style);
    }
}

/// Draws the one-row tab strip and records each drawn tab's rect. Leading tabs
/// scroll off until the selected one fits.
fn render_tabs(frame: &mut Frame, app: &App, group: &AgentTabs, row: Rect) {
    let theme = app.theme();
    let labels: Vec<String> = group
        .tabs
        .iter()
        .map(|tab| format!(" {} ", tab.title()))
        .collect();
    let widths: Vec<usize> = labels.iter().map(|l| l.chars().count()).collect();
    let selected = group
        .tabs
        .iter()
        .position(|tab| tab.slot == group.selected)
        .unwrap_or(0);
    let mut first = 0;
    while first < selected && widths[first..=selected].iter().sum::<usize>() > row.width.into() {
        first += 1;
    }
    let mut x = row.x;
    for (tab, label) in group.tabs.iter().zip(labels).skip(first) {
        let left = row.right().saturating_sub(x);
        if left == 0 {
            break;
        }
        let width = u16::try_from(label.chars().count())
            .unwrap_or(u16::MAX)
            .min(left);
        let area = Rect { x, width, ..row };
        let style = if tab.slot == group.selected {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new().fg(theme.muted_text)
        };
        frame.render_widget(Paragraph::new(Line::styled(label, style)), area);
        app.layout.tab_areas.borrow_mut().push((tab.slot, area));
        x += width;
    }
}

/// Draws agent output scrolled up `scroll` visual lines from the bottom;
/// returns the largest useful scroll and the visible rows' content refs
/// (T23.1), which the mouse selection hit-tests and highlights against.
/// D33.1: the wrapped row counts come from `cache`, so only the visible
/// range's lines are wrapped and styled -- a frame costs proportional to
/// the visible rows, not the whole pane.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_pane(
    frame: &mut Frame,
    theme: Theme,
    pane: &Pane,
    scroll: usize,
    empty: &str,
    inner: Rect,
    cache: &mut RowCache,
    key: PaneKey,
) -> (usize, Vec<RowRef>) {
    if pane.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                empty.to_string(),
                Style::new().fg(theme.muted_text),
            )),
            inner,
        );
        return (0, Vec::new());
    }

    let width = usize::from(inner.width.max(1));
    let height = usize::from(inner.height);
    let cached = cache.sync(key, pane, width, theme);
    let total = cached.total();
    let max_scroll = total.saturating_sub(height);
    let end = total - scroll.min(max_scroll);
    let start = end.saturating_sub(height);
    let (first, skip) = cached.line_at(start);
    let visual: Vec<Line> = pane
        .lines
        .range(first..)
        .flat_map(|line| visual_lines(theme, line, width))
        .skip(skip)
        .take(end - start)
        .collect();
    frame.render_widget(Paragraph::new(visual), inner);
    let rows = row_refs(pane, width, first, skip, end - start);
    debug_assert_eq!(
        rows.len(),
        end - start,
        "the row walk matches the rendered rows"
    );
    (max_scroll, rows)
}

/// The [`RowRef`]s of `count` visual rows starting `skip` rows into line
/// `first`, in render order (T23.1, T23.3): one pass over the pane's lines
/// from `first` on, the parts computed once per line. Each part's runs
/// segment into grapheme clusters and wrap by display columns exactly like
/// [`wrap`] and [`wrap_line`], so a row's `start` is the summed char count of
/// the clusters before it and its `glyphs` the row's own clusters; an empty
/// part is one empty row, matching them.
fn row_refs(pane: &Pane, width: usize, first: usize, skip: usize, count: usize) -> Vec<RowRef> {
    let mut rows = Vec::new();
    let mut index = 0usize;
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    'lines: for (offset, line) in pane.lines.range(first..).enumerate() {
        let abs = pane.evicted() + first + offset;
        for (part, runs) in part_runs(line).iter().enumerate() {
            let mut glyphs: Vec<Glyph> = Vec::new();
            for run in runs {
                glyphs.extend(clusters(run).map(|(cluster, w)| Glyph {
                    chars: cluster.chars().count(),
                    width: w,
                }));
            }
            let widths: Vec<u16> = glyphs.iter().map(|glyph| glyph.width).collect();
            for chunk in wrap_widths(&widths, width) {
                if index >= skip + count {
                    break 'lines;
                }
                if index >= skip {
                    let start: usize = glyphs[..chunk.start].iter().map(|g| g.chars).sum();
                    rows.push(RowRef {
                        line: abs,
                        part,
                        start,
                        glyphs: glyphs[chunk].to_vec(),
                    });
                }
                index += 1;
            }
        }
    }
    rows
}

/// One logical output line as visual rows: plain text hard-wraps; thinking renders
/// as markdown first, so headings, emphasis, lists and code blocks show up styled.
/// Every line, the agent's name inside it included, wears its line kind's colour;
/// the fixated per-agent name colour reaches only the output frame title (T117.1).
pub(super) fn visual_lines(theme: Theme, line: &OutLine, width: usize) -> Vec<Line<'static>> {
    let style = style_of(theme, line.kind);
    if line.kind == LineKind::Thinking {
        markdown_lines(&line.text, style)
            .into_iter()
            .flat_map(|row| wrap_line(&row, width))
            .collect()
    } else {
        wrap(&line.text, width)
            .into_iter()
            .map(|piece| Line::styled(piece, style))
            .collect()
    }
}

/// Wraps a styled line at `width` display columns, keeping each span's style
/// (T23.3). Adjacent equal-style spans merge into one run first -- ratatui
/// never joins a grapheme cluster across spans -- and each run segments into
/// whole clusters that never split across two rows.
pub(super) fn wrap_line(line: &Line<'_>, width: usize) -> Vec<Line<'static>> {
    let runs = merge_runs(line);
    let cells: Vec<(&str, u16, Style)> = runs
        .iter()
        .flat_map(|(style, text)| clusters(text).map(move |(cluster, w)| (cluster, w, *style)))
        .collect();
    if cells.is_empty() {
        return vec![Line::default()];
    }
    let widths: Vec<u16> = cells.iter().map(|(_, w, _)| *w).collect();
    wrap_widths(&widths, u16::try_from(width).unwrap_or(u16::MAX))
        .into_iter()
        .map(|range| {
            let mut spans: Vec<Span> = Vec::new();
            for (cluster, _, style) in &cells[range] {
                match spans.last_mut() {
                    Some(last) if last.style == *style => last.content.to_mut().push_str(cluster),
                    _ => spans.push(Span::styled(cluster.to_string(), *style)),
                }
            }
            Line::from(spans)
        })
        .collect()
}

pub(super) fn style_of(theme: Theme, kind: LineKind) -> Style {
    // `Text` renders unstyled: no fg at all, so the line inherits the base
    // style's foreground instead of resetting it.
    if kind == LineKind::Text {
        return Style::new();
    }
    let style = Style::new().fg(Theme::line_color(theme, kind));
    if kind == LineKind::Heading {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

/// Hard-wraps at `width` display columns in whole grapheme clusters (T23.3),
/// the way ratatui draws them; an empty line stays one empty line.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let glyphs: Vec<(&str, u16)> = clusters(text).collect();
    if glyphs.is_empty() {
        return vec![String::new()];
    }
    let widths: Vec<u16> = glyphs.iter().map(|(_, w)| *w).collect();
    wrap_widths(&widths, u16::try_from(width).unwrap_or(u16::MAX))
        .into_iter()
        .map(|range| glyphs[range].iter().map(|(cluster, _)| *cluster).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row_cache::RowCache;
    use patok_core::output::{LineOrigin, OutLine};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    const WIDTH: u16 = 20;
    const HEIGHT: u16 = 6;

    fn text(line: &str) -> OutLine {
        OutLine {
            kind: LineKind::Text,
            origin: LineOrigin::Agent,
            text: line.into(),
        }
    }

    fn thinking(line: &str) -> OutLine {
        OutLine {
            kind: LineKind::Thinking,
            origin: LineOrigin::Agent,
            text: line.into(),
        }
    }

    /// The fixture pane (D33.1): an empty line, a long wrapping line, wide
    /// characters and emoji, and a multi-part Thinking line with a heading,
    /// a list and a fenced block, so scroll positions start partway through
    /// a line.
    fn fixture() -> Pane {
        let mut pane = Pane::with_limit(64);
        pane.push(text(""));
        pane.push(text("short"));
        pane.push(text(
            "the quick brown fox jumps over the lazy dog again and again",
        ));
        pane.push(text("wide 界 characters and emoji 🎉🎊 mixed in"));
        pane.push(thinking(
            "# Heading\n- a list item long enough to wrap around\n- second\n```\nlet x = 1;\n```",
        ));
        pane.push(text("tail"));
        pane
    }

    fn other_theme() -> Theme {
        Theme {
            muted_text: Color::Red,
            ..Theme::DARK
        }
    }

    /// Draws one frame through `render_pane` on a fresh backend with the
    /// persistent `cache` (D33.1).
    fn draw_pane(
        cache: &mut RowCache,
        key: PaneKey,
        pane: &Pane,
        theme: Theme,
        scroll: usize,
        inner: Rect,
    ) -> (Buffer, usize, Vec<RowRef>) {
        let mut terminal =
            Terminal::new(TestBackend::new(inner.width, inner.height.max(1))).unwrap();
        let mut drawn = None;
        terminal
            .draw(|frame| {
                drawn = Some(render_pane(
                    frame, theme, pane, scroll, "empty", inner, cache, key,
                ));
            })
            .unwrap();
        let (max_scroll, rows) = drawn.unwrap();
        (terminal.backend().buffer().clone(), max_scroll, rows)
    }

    /// The reference (D33.1): a full rebuild that ignores the cache -- every
    /// line wrapped and styled, the visible slice drawn, and the row refs
    /// walked over the whole pane with the pre-D33.1 range logic.
    fn draw_reference(
        pane: &Pane,
        theme: Theme,
        scroll: usize,
        inner: Rect,
    ) -> (Buffer, usize, Vec<RowRef>) {
        let width = usize::from(inner.width.max(1));
        let height = usize::from(inner.height);
        let mut terminal =
            Terminal::new(TestBackend::new(inner.width, inner.height.max(1))).unwrap();
        if pane.is_empty() {
            terminal
                .draw(|frame| {
                    frame.render_widget(
                        Paragraph::new(Line::styled(
                            "empty".to_string(),
                            Style::new().fg(theme.muted_text),
                        )),
                        inner,
                    );
                })
                .unwrap();
            return (terminal.backend().buffer().clone(), 0, Vec::new());
        }
        let visual: Vec<Line> = pane
            .lines
            .iter()
            .flat_map(|line| visual_lines(theme, line, width))
            .collect();
        let max_scroll = visual.len().saturating_sub(height);
        let end = visual.len() - scroll.min(max_scroll);
        let start = end.saturating_sub(height);
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new(visual[start..end].to_vec()), inner);
            })
            .unwrap();
        let rows = row_refs_range(pane, width, start..end);
        (terminal.backend().buffer().clone(), max_scroll, rows)
    }

    /// The pre-D33.1 `row_refs`: the refs of the visual rows in `range`,
    /// walked over the whole pane. The reference the cached walk is compared
    /// against.
    fn row_refs_range(pane: &Pane, width: usize, range: std::ops::Range<usize>) -> Vec<RowRef> {
        let mut rows = Vec::new();
        let mut index = 0usize;
        let width = u16::try_from(width).unwrap_or(u16::MAX);
        'lines: for (line_index, line) in pane.lines.iter().enumerate() {
            let abs = pane.evicted() + line_index;
            for (part, runs) in part_runs(line).iter().enumerate() {
                let mut glyphs: Vec<Glyph> = Vec::new();
                for run in runs {
                    glyphs.extend(clusters(run).map(|(cluster, w)| Glyph {
                        chars: cluster.chars().count(),
                        width: w,
                    }));
                }
                let widths: Vec<u16> = glyphs.iter().map(|glyph| glyph.width).collect();
                for chunk in wrap_widths(&widths, width) {
                    if index >= range.end {
                        break 'lines;
                    }
                    if index >= range.start {
                        let start: usize = glyphs[..chunk.start].iter().map(|g| g.chars).sum();
                        rows.push(RowRef {
                            line: abs,
                            part,
                            start,
                            glyphs: glyphs[chunk].to_vec(),
                        });
                    }
                    index += 1;
                }
            }
        }
        rows
    }

    /// Compares the cached draw against the full rebuild at scroll 0, a
    /// middle value, `max_scroll` and past it (D33.1).
    fn check(cache: &mut RowCache, key: PaneKey, pane: &Pane, theme: Theme, inner: Rect) {
        let width = usize::from(inner.width.max(1));
        let total: usize = pane
            .lines
            .iter()
            .map(|line| visual_lines(theme, line, width).len())
            .sum();
        let max_scroll = total.saturating_sub(usize::from(inner.height));
        for scroll in [0, max_scroll / 2, max_scroll, max_scroll + 5] {
            let (buffer, max_scroll, rows) = draw_pane(cache, key, pane, theme, scroll, inner);
            let (want_buffer, want_max_scroll, want_rows) =
                draw_reference(pane, theme, scroll, inner);
            assert_eq!(max_scroll, want_max_scroll, "max_scroll at scroll {scroll}");
            assert_eq!(buffer, want_buffer, "buffer at scroll {scroll}");
            assert_eq!(rows, want_rows, "rows at scroll {scroll}");
        }
    }

    /// D33.1: the cached frame matches a full rebuild after appends,
    /// streaming growth, eviction, a resize and a theme change, all on the
    /// same cache.
    #[test]
    fn cached_frames_match_a_full_rebuild() {
        let mut cache = RowCache::default();
        let key: PaneKey = None;
        let theme = Theme::DARK;
        let inner = Rect::new(0, 0, WIDTH, HEIGHT);

        // An empty pane draws the placeholder, cached or not.
        check(&mut cache, key, &Pane::default(), theme, inner);

        let mut pane = fixture();
        check(&mut cache, key, &pane, theme, inner);

        // Appends of new lines.
        pane.push(text("appended one"));
        pane.push(text("appended two"));
        check(&mut cache, key, &pane, theme, inner);

        // Streaming growth of the open line.
        pane.append(LineOrigin::Agent, "stream");
        check(&mut cache, key, &pane, theme, inner);
        pane.append(LineOrigin::Agent, "ing growth that wraps around the width");
        check(&mut cache, key, &pane, theme, inner);

        // Growth of the last line followed by new lines before the next draw.
        pane.append(LineOrigin::Agent, " and more");
        pane.push(text("after the growth"));
        pane.push(thinking("# Later\n- another thinking line"));
        check(&mut cache, key, &pane, theme, inner);

        // Eviction through the pane's limit, including more lines evicted
        // than were cached.
        pane.set_limit(3);
        check(&mut cache, key, &pane, theme, inner);
        for i in 0..10 {
            pane.push(text(&format!("evicting line {i}")));
        }
        check(&mut cache, key, &pane, theme, inner);

        // `set_limit` trimming again, then raising it.
        pane.set_limit(2);
        check(&mut cache, key, &pane, theme, inner);
        pane.set_limit(10);
        pane.push(text("back above the old limit"));
        check(&mut cache, key, &pane, theme, inner);

        // A width change and back.
        check(&mut cache, key, &pane, theme, Rect::new(0, 0, 40, HEIGHT));
        check(&mut cache, key, &pane, theme, inner);

        // A height change, including height 0.
        check(&mut cache, key, &pane, theme, Rect::new(0, 0, WIDTH, 12));
        check(&mut cache, key, &pane, theme, Rect::new(0, 0, WIDTH, 0));
        check(&mut cache, key, &pane, theme, inner);

        // A theme change and back.
        check(&mut cache, key, &pane, other_theme(), inner);
        check(&mut cache, key, &pane, theme, inner);
    }

    /// D33.1: two panes alternate on one cache, one changed while it is not
    /// drawn, and a replaced tab group drops its keys.
    #[test]
    fn two_panes_share_one_cache() {
        let mut cache = RowCache::default();
        let theme = Theme::DARK;
        let inner = Rect::new(0, 0, WIDTH, HEIGHT);
        let main: PaneKey = None;
        let member: PaneKey = Some((7, AgentSlot::Agent(1)));
        let main_pane = fixture();
        let mut member_pane = Pane::with_limit(8);
        member_pane.push(text("member one"));
        member_pane.push(text("member two"));

        check(&mut cache, main, &main_pane, theme, inner);
        check(&mut cache, member, &member_pane, theme, inner);

        // One pane changed while it is not drawn.
        member_pane.append(LineOrigin::Agent, " streamed");
        member_pane.push(text("member three"));
        check(&mut cache, main, &main_pane, theme, inner);
        check(&mut cache, member, &member_pane, theme, inner);

        // A replaced group drops its keys; the redrawn pane still matches,
        // and the main stream's entry survives.
        cache.retain_group(Some(8));
        check(&mut cache, member, &member_pane, theme, inner);
        check(&mut cache, main, &main_pane, theme, inner);
    }

    /// D33.1 proof of reuse: a second draw of an unchanged pane counts no
    /// line, and one pushed or grown line counts exactly that line.
    #[test]
    fn an_unchanged_pane_costs_no_row_counts() {
        let mut cache = RowCache::default();
        let key: PaneKey = None;
        let theme = Theme::DARK;
        let inner = Rect::new(0, 0, WIDTH, HEIGHT);
        let mut pane = fixture();

        draw_pane(&mut cache, key, &pane, theme, 0, inner);
        assert!(cache.counted(key) > 0, "the first draw counts every line");
        assert_eq!(cache.cached_len(key), pane.lines.len());

        // A second draw of the unchanged pane counts no line.
        draw_pane(&mut cache, key, &pane, theme, 0, inner);
        assert_eq!(cache.counted(key), 0);

        // One pushed line counts exactly that line; the earlier entries are
        // unchanged and the cache grew by one.
        let len = cache.cached_len(key);
        pane.push(text("one more"));
        draw_pane(&mut cache, key, &pane, theme, 0, inner);
        assert_eq!(cache.counted(key), 1);
        assert_eq!(cache.cached_len(key), len + 1);

        // Streaming growth recounts only the open line.
        pane.append(LineOrigin::Agent, "open");
        draw_pane(&mut cache, key, &pane, theme, 0, inner);
        assert_eq!(cache.counted(key), 1);
        pane.append(LineOrigin::Agent, " line grows");
        draw_pane(&mut cache, key, &pane, theme, 0, inner);
        assert_eq!(cache.counted(key), 1);
    }
}
