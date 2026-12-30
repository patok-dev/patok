//! The task reader popup's renderer (SPEC section 13, T18.1): a fixed-size
//! modal -- the shared dialog area, so its size does not depend on the text
//! -- titled with the task's ID, state and position, the full text
//! word-wrapped and scrollable with a scrollbar on overflow, a line-range
//! readout on the bottom border, and a footer of clickable buttons.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::common::{render_modal_footer, render_scrollbar};
use super::modal::{ModalTitle, render_modal_frame};
use super::text::wrap_words;
use crate::app::App;
use crate::modal::{Modal, ModalLayer};

/// Renders the task reader on the shown task (SPEC section 13). The title
/// carries the ID, the state (done, running or pending) and the position
/// (`3/7`); the body wraps the full text at the body's width less two
/// columns -- always, leaving room for a gap and the scrollbar -- and the
/// footer shows the scroll hint only while the text overflows, then the
/// buttons. The line-range readout sits on the modal's bottom border while
/// the text overflows, so the footer buttons can never clip it at narrow
/// widths.
pub(crate) fn render_reader(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let area = Modal::Reader.area(app, frame.area());
    let total = app.run.tasks.len();
    let Some(task) = app.run.tasks.get(app.reader.index) else {
        // Unreachable while the reader is open: `follow_task` keeps the
        // index on a live task and pops the reader when it is removed.
        return;
    };
    let state = if task.done {
        "done"
    } else if app.run.current_task.as_deref() == Some(task.id.as_str()) {
        "running"
    } else {
        "pending"
    };
    let title = format!(
        " {} · {} · {}/{} ",
        task.id,
        state,
        app.reader.index + 1,
        total
    );
    let chrome = render_modal_frame(frame, theme, area, ModalTitle::Left(&title));
    app.reader.close.set(chrome.close);
    let [body, footer] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(chrome.inner);
    app.reader.body.set(body);
    app.reader.footer.set(footer);
    // Wrap at the body's width less two columns, always: one gap column and
    // the scrollbar column stay clear of the text.
    let lines = wrap_words(&task.description, usize::from(body.width.saturating_sub(2)));
    let height = usize::from(body.height);
    let max_scroll = lines.len().saturating_sub(height);
    app.reader.max_scroll.set(max_scroll);
    app.reader.page.set(height.max(1));
    let scroll = app.reader.scroll.get().min(max_scroll);
    app.reader.scroll.set(scroll);
    let visible: Vec<Line> = lines
        .iter()
        .skip(scroll)
        .take(height)
        .map(|line| Line::raw(line.clone()))
        .collect();
    frame.render_widget(Paragraph::new(visible), body);
    render_scrollbar(frame, theme, body, scroll, lines.len());
    // The scroll hint shows only while the text overflows.
    let hints: Vec<&str> = if max_scroll > 0 {
        vec!["↑↓ scroll"]
    } else {
        Vec::new()
    };
    render_modal_footer(frame, footer, &hints, &Modal::Reader.buttons(app), theme);
    // The line-range readout sits on the modal's bottom border, right-aligned
    // against the inner edge so the corner and the rest of the border stay
    // intact, drawn after the frame so it covers the border line: the footer
    // buttons can never clip it at narrow widths (SPEC section 13).
    if max_scroll > 0 && area.height > 1 {
        let first = scroll + 1;
        let last = (scroll + height).min(lines.len());
        let text = format!(" {first}-{last}/{} ", lines.len());
        let width = u16::try_from(text.chars().count())
            .unwrap_or(u16::MAX)
            .min(chrome.inner.width);
        let readout = Rect::new(
            chrome.inner.right().saturating_sub(width),
            area.bottom() - 1,
            width,
            1,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(text, Style::new().fg(theme.muted_text))),
            readout,
        );
    }
}
