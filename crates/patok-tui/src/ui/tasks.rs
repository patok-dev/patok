//! The task list frame.

use std::borrow::Cow;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};

use super::common::{
    collapsed_title_width, render_collapsed, render_frame_scrollbar, render_hints_strip,
    selected_row_style, split_hints_row,
};
use super::text::ellipsize;
use crate::app::App;
use crate::view::FrameFocus;

/// The task list frame's key hints (T71.1, T4.4): the keys its focused state
/// owns, the most important leading so the trailing hints drop first on a
/// narrow frame. Every label matches what `App::on_key` does with the key
/// while no modal holds the keyboard and the task list frame has the focus:
/// `a` opens the add-task dialog (T74.1) -- during a pending soft stop too
/// (T27.1), where the dialog's agent checkbox stays disabled --, `e` edits
/// the selected pending task (T4.3), Space opens the task reader on the
/// selected task (SPEC section 13, T18.1), `d` deletes the selected task
/// (T4.2) -- during a pending soft stop too (T27.2), where detach lives in
/// the m menu instead --, Enter starts the build loop, bootstraps the queue
/// (NeedsQueue) or runs a discovery round while the engine is idle, the arrow
/// keys (and `j`/`k`) move the selection (T4.1), Shift+H/J/K/L move, indent or
/// outdent the selected task (T4.2), Tab moves the keys to the next frame in
/// the cycle -- the message frame while one is visible, the agent output
/// otherwise (T20.3). During a pending soft stop the add, edit, select and
/// move hints stay (D23.1, T27.1), the delete hint included (T27.2): those
/// keys behave exactly as during a normal run.
pub(super) fn task_hints(app: &App) -> Vec<&'static str> {
    let mut hints = vec!["a add", "e edit", "Space read"];
    if !app.run.stopping || app.soft_stop_shown() {
        hints.push("d delete");
    }
    if app.is_idle() {
        hints.push(match app.enter_label() {
            "start" => "Enter start",
            "create queue" => "Enter create queue",
            _ => "Enter run discovery",
        });
    }
    hints.push("↑↓ select");
    hints.push("HJKL move");
    hints.push(if app.status.is_some() {
        "Tab message"
    } else {
        "Tab output"
    });
    hints
}

/// The task list frame's title spans: ` Tasks | done/total - N left `, with
/// only the word `Tasks` in the frame's title colour; everything after it
/// -- the pipe separator, the three counts, the slash, the dash and the word
/// `left` -- wears the theme's low-emphasis detail colour (T67.1). A collapsed
/// frame passes the current task's id (` | T1.2 `) to append.
fn tasks_title(app: &App, current: Option<&str>) -> Vec<Span<'static>> {
    let detail = Style::new().fg(app.theme().muted_text);
    let done = app.run.tasks.iter().filter(|t| t.done).count();
    let total = app.run.tasks.len();
    let left = app.run.tasks.iter().filter(|t| !t.done).count();
    let mut spans = vec![
        Span::raw(" Tasks"),
        Span::styled(" | ", detail),
        Span::styled(done.to_string(), detail),
        Span::styled("/", detail),
        Span::styled(total.to_string(), detail),
        Span::styled(" - ", detail),
        Span::styled(left.to_string(), detail),
    ];
    match current {
        Some(id) => {
            spans.push(Span::styled(" left", detail));
            spans.push(Span::styled(format!(" | {id} "), detail));
        }
        None => spans.push(Span::styled(" left ", detail)),
    }
    spans
}

/// Renders the task list frame, or only its single line when `collapsed`.
pub(super) fn render_tasks(frame: &mut Frame, app: &App, area: Rect, collapsed: bool) {
    let theme = app.theme();
    if collapsed {
        // The title grows by the current task's id while it fits; a single
        // line has no list to scroll.
        let width = collapsed_title_width(area.width);
        let mut title = tasks_title(app, app.run.current_task.as_deref());
        if title
            .iter()
            .map(|s| s.content.chars().count())
            .sum::<usize>()
            > width
        {
            title = tasks_title(app, None);
        }
        app.layout.task_max_scroll.set(0);
        app.layout.task_below_max.set(0);
        // A collapsed frame has no rows to click (T18.2); the zero rect
        // contains no position, so a click on its single line misses.
        app.layout.task_rows.set(Rect::default());
        app.layout.task_offset.set(0);
        app.layout.task_bar.set(Rect::default());
        render_collapsed(frame, area, title, Vec::new(), "↑", theme);
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(tasks_title(app, None)));
    let inner = block.inner(area);
    // The focused frame reserves its bottom inner row for the key hints strip
    // (T71.1); the unfocused frame keeps the full inner area and no strip.
    // T23.2: `view_focus` keeps the pre-press row while a drag holds the
    // button down; the row highlight below still reads the real focus.
    let (content, hints_row) = split_hints_row(inner, app.view_focus() == FrameFocus::Tasks);

    // Keep the first pending task in view, a third of the way down; `task_scroll`
    // rows scrolled up from that auto view (toward earlier tasks).
    let rows = usize::from(content.height);
    let anchor = app
        .run
        .tasks
        .iter()
        .position(|t| !t.done)
        .unwrap_or(app.run.tasks.len());
    let auto = anchor.saturating_sub(rows / 3);
    let selected = app.selected_task_index();
    // The view follows the moved cursor with as little motion as it can (T4.1).
    let follow = match (app.task_cursor, selected) {
        (Some(_), Some(cursor)) => {
            let prev = app.layout.task_follow.get();
            if cursor < prev {
                cursor
            } else if cursor >= prev + rows.max(1) {
                cursor + 1 - rows.max(1)
            } else {
                prev
            }
        }
        _ => auto,
    };
    app.layout.task_follow.set(follow);
    app.layout.task_max_scroll.set(follow);
    // How far the view can scroll down past the follow view (T19.1): the
    // rows below the auto view the wheel alone never reaches, which a scroll
    // bar click jumps to. `follow` can exceed `len - rows` (earlier tasks
    // hidden, blank rows at the end), and the saturating subtraction keeps
    // the bar showing then.
    let max_below = app
        .run
        .tasks
        .len()
        .saturating_sub(rows)
        .saturating_sub(follow);
    app.layout.task_below_max.set(max_below);
    let offset = follow.saturating_sub(app.task_scroll.min(follow)) + app.task_below.min(max_below);
    // The row geometry the mouse hit-testing reads (T18.2): the content rect
    // and the first visible index after any wheel scroll, recorded at every
    // render so a click maps its row through the offset to the task index.
    app.layout.task_rows.set(content);
    app.layout.task_offset.set(offset);
    let items: Vec<ListItem> = app
        .run
        .tasks
        .iter()
        .enumerate()
        .skip(offset)
        .map(|(index, task)| {
            let running = app.run.current_task.as_deref() == Some(task.id.as_str());
            let (mark, style) = match (task.done, running) {
                (true, _) => ("✔", Style::new().fg(theme.muted_text)),
                (false, true) => ("▶", Style::new().fg(theme.success).bold()),
                (false, false) => ("○", Style::new()),
            };
            let style = if app.is_new_task(&task.id) {
                Style::new()
                    .fg(theme.highlighted_text)
                    .bold()
                    .add_modifier(Modifier::REVERSED)
            } else if app.focus == FrameFocus::Tasks && Some(index) == selected {
                selected_row_style(theme)
            } else {
                style
            };
            // A row whose text is wider than the frame ends in an ellipsis
            // (SPEC section 13, T18.3) instead of being cut off mid-word by
            // the list widget; the width is measured in display columns, so
            // wide characters count double. The reader still shows the full
            // text. A row that fits keeps its original string untouched.
            let text = format!("{mark} {}  {}", task.id, task.description);
            let row = match ellipsize(&text, usize::from(content.width)) {
                Cow::Borrowed(_) => text,
                Cow::Owned(short) => short,
            };
            ListItem::new(Line::styled(row, style))
        })
        .collect();
    frame.render_widget(block, area);
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "no tasks in TASKS.md",
                Style::new().fg(theme.muted_text),
            )),
            content,
        );
    } else {
        frame.render_widget(List::new(items), content);
    }
    render_hints_strip(frame, hints_row, &task_hints(app), theme);
    // The scroll bar on the frame's right border column (T19.1), drawn after
    // the block so the border does not overwrite it, over the content rows
    // only; recorded for the mouse hit-testing.
    let bar = render_frame_scrollbar(frame, theme, area, content, offset, follow + max_below);
    app.layout.task_bar.set(bar);
}
