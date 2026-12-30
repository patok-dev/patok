//! The task reader popup's renderer (SPEC section 13, T18.1): a fixed-size
//! modal -- the shared dialog area, so its size does not depend on the text
//! -- titled with the task's ID, state and position, the full text
//! word-wrapped and scrollable with a scrollbar and a line-range readout on
//! overflow, and a footer of clickable buttons.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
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
/// footer shows the line-range readout and the scroll hint only while the
/// text overflows, then the buttons.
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
    // The readout leads the hints so clipping never hides it; both appear
    // only while the text overflows.
    let mut hints: Vec<String> = Vec::new();
    if max_scroll > 0 {
        let first = scroll + 1;
        let last = (scroll + height).min(lines.len());
        hints.push(format!("{first}-{last}/{}", lines.len()));
        hints.push("↑↓ scroll".to_string());
    }
    let hints: Vec<&str> = hints.iter().map(String::as_str).collect();
    render_modal_footer(frame, footer, &hints, &Modal::Reader.buttons(app), theme);
}
