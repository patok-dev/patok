//! The message frame (SPEC section 14, T20.1): the app's transient status
//! message in its own frame below the task list, above the button bar and
//! the minimized session line, instead of replacing the status bar's
//! buttons. The frame exists only while a message is set; the output and
//! task frames give up its rows.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::text::{ellipsize, wrap_words};
use crate::app::App;
use crate::hit::{close_button_line, close_button_rect, maximize_button_rect};

/// The most text lines the unfocused message frame shows (SPEC section 14).
const MAX_TEXT_LINES: usize = 3;

/// The message text wrapped to `width` columns, at most `max` lines: when
/// the wrap produces more, the last kept line is the remaining lines joined
/// back together and ellipsized, so the frame ends in `…` instead of cutting
/// the text off mid-line. A zero width or a zero `max` gives no lines.
pub(crate) fn message_lines(text: &str, width: usize, max: usize) -> Vec<String> {
    if width == 0 || max == 0 {
        return Vec::new();
    }
    let lines = wrap_words(text, width);
    if lines.len() <= max {
        return lines;
    }
    let mut kept = lines[..max - 1].to_vec();
    kept.push(ellipsize(&lines[max - 1..].join(" "), width).into_owned());
    kept
}

/// The rows the message frame takes from the bottom of the frames rect:
/// zero without a message, otherwise the wrapped text capped at
/// [`MAX_TEXT_LINES`] lines plus its two border rows, never more than
/// `avail - 2` rows so the output and task frames keep at least two rows
/// between them. When that clamp would leave the frame shorter than three
/// rows (border, one text line, border), it collapses to a single
/// borderless line instead -- one row while `avail` allows it, none when it
/// does not. `width` is the text width inside the frame's borders and
/// `avail` the frames rect's height before the message is carved out.
pub(crate) fn message_height(app: &App, width: usize, avail: u16) -> u16 {
    let Some(message) = &app.status else {
        return 0;
    };
    let lines = wrap_words(message, width).len();
    let height = u16::try_from(lines.min(MAX_TEXT_LINES))
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(avail.saturating_sub(2));
    if height < 3 {
        return 1.min(avail.saturating_sub(2));
    }
    height
}

/// The rows the message frame takes while it holds the focus (SPEC section
/// 14, T20.3): the room for the whole text -- every wrapped line plus the two
/// border rows, capped at `avail - 2` so the output and task frames keep
/// their two rows between them -- but never fewer than the unfocused height
/// `unfocused`, so focusing never shrinks the frame. Text that still does not
/// fit ends in `…`: [`render_message`] ellipsizes the last visible line, and
/// the frame does not scroll. Zero without a message.
pub(crate) fn focused_message_height(app: &App, width: usize, avail: u16, unfocused: u16) -> u16 {
    let Some(message) = &app.status else {
        return 0;
    };
    let lines = wrap_words(message, width).len();
    let full = u16::try_from(lines)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(avail.saturating_sub(2));
    unfocused.max(full)
}

/// Draws the message frame into `area`: a bordered `Message` frame like the
/// task list and agent output frames, its text left-aligned in the
/// highlighted-text colour, with as many wrapped lines as the inner height
/// holds and the last one ellipsized when there is more. A one-row area is
/// a single borderless ellipsized line -- the tiny-terminal fallback
/// [`message_height`] can pick.
///
/// The frame's top-right corner carries the clickable `[x]` button (SPEC
/// section 14, T20.2) -- the shared [`close_button_line`] right-aligned on
/// the title row, hit-tested through [`close_button_rect`], exactly like
/// every modal's close button. The one-row fallback puts `[ x ]` at the
/// line's right end instead, in the columns [`maximize_button_rect`]
/// reserves there, with the text shortened so it never runs under the
/// button. Either way the drawn button's rect is recorded in
/// `app.layout.message_close` for the mouse hit-test; a frame too narrow
/// to hold the button draws none and records the zero rect, which no
/// position falls inside.
pub(crate) fn render_message(frame: &mut Frame, app: &App, area: Rect) {
    let Some(message) = &app.status else {
        return;
    };
    let style = Style::new().fg(app.theme().highlighted_text);
    let paragraph = |width: usize, max: usize| {
        Paragraph::new(
            message_lines(message, width, max)
                .into_iter()
                .map(|line| Line::from(Span::styled(line, style)))
                .collect::<Vec<_>>(),
        )
    };
    if area.height <= 1 {
        // The one-row fallback: no borders, one ellipsized line shortened
        // to the columns before the `[ x ]` button at the line's right end.
        let button = maximize_button_rect(area);
        app.layout.message_close.set(button);
        // The text keeps the columns before the button; with no button (a
        // line under five columns wide) it keeps the whole line.
        let text_cols = if button.width > 0 {
            button.x.saturating_sub(area.x)
        } else {
            area.width
        };
        frame.render_widget(
            paragraph(usize::from(text_cols), 1),
            Rect::new(area.x, area.y, text_cols, 1),
        );
        if button.width > 0 {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled("[ x ]", style))),
                button,
            );
        }
        return;
    }
    let close = close_button_rect(area);
    app.layout.message_close.set(close);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(" Message "));
    // The `[x]` button on the title row, skipped when the frame is too
    // narrow to hold it inside its borders (the zero rect).
    let block = if close.width > 0 {
        block.title_top(close_button_line(app.theme()).right_aligned())
    } else {
        block
    };
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        paragraph(usize::from(inner.width), usize::from(inner.height)),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use patok_core::event::{Phase, Snapshot};
    use patok_core::pipeline::PipelineState;
    use patok_core::task::Task;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// A minimal app with one pending task, in the idle phase.
    fn app_with_one_task() -> App {
        App::new(
            Snapshot {
                project_dir: String::new(),
                phase: Phase::Startup,
                tasks: vec![Task {
                    id: "T1.1".into(),
                    origin: Some('T'),
                    description: String::new(),
                    done: false,
                    line: 1,
                    raw: String::new(),
                }],
                current_task: None,
                planning: false,
                discovering: false,
                provider: String::new(),
                model: String::new(),
                settings: Default::default(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                recent: vec![],
            },
            "test".into(),
        )
    }

    fn app_with_message(message: &str) -> App {
        let mut app = app_with_one_task();
        app.status = Some(message.into());
        app
    }

    /// The rendered rows of `area` as strings.
    fn rows(terminal: &Terminal<TestBackend>, area: Rect) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn message_lines_keeps_fitting_text_whole() {
        assert_eq!(message_lines("hello world", 20, 3), vec!["hello world"]);
        assert_eq!(message_lines("aaa bbb ccc", 7, 3), vec!["aaa bbb", "ccc"]);
        // Exactly `max` wrapped lines stay untouched, without an ellipsis.
        assert_eq!(
            message_lines("aaa bbb ccc ddd eee", 7, 3),
            vec!["aaa bbb", "ccc ddd", "eee"]
        );
    }

    #[test]
    fn message_lines_ellipsizes_the_overflow() {
        // Five wrapped lines against a max of three: the first two stay, the
        // third becomes the rest joined back together and ellipsized.
        let lines = message_lines("aaa bbb ccc ddd eee", 5, 3);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "aaa");
        assert_eq!(lines[1], "bbb");
        assert!(lines[2].ends_with('…'), "{lines:?}");
        assert!(lines[2].starts_with("ccc"), "{lines:?}");
        // The ellipsized line still fits the width.
        assert!(lines[2].chars().count() <= 5, "{lines:?}");
    }

    #[test]
    fn message_lines_guards_zero_width_and_zero_max() {
        assert!(message_lines("abc", 0, 3).is_empty());
        assert!(message_lines("abc", 10, 0).is_empty());
    }

    #[test]
    fn message_height_is_zero_without_a_message() {
        let app = app_with_one_task();
        assert_eq!(message_height(&app, 78, 20), 0);
    }

    #[test]
    fn message_height_caps_the_text_at_three_lines_plus_borders() {
        let mut app = app_with_one_task();
        // One wrapped line: one text row plus the two border rows.
        app.status = Some("short".into());
        assert_eq!(message_height(&app, 78, 20), 3);
        // Four or more wrapped lines still give three text rows plus borders.
        app.status = Some("aaa bbb ccc ddd eee fff ggg hhh".into());
        assert_eq!(message_height(&app, 5, 20), 5);
    }

    #[test]
    fn message_height_leaves_two_rows_for_the_other_frames() {
        let mut app = app_with_one_task();
        app.status = Some("aaa bbb ccc ddd eee fff ggg hhh".into());
        // A five-row message against seven available rows keeps two.
        assert_eq!(message_height(&app, 5, 7), 5);
        // Below five available rows the frame collapses to one borderless
        // line, and to nothing when even that row is needed elsewhere.
        assert_eq!(message_height(&app, 5, 4), 1);
        assert_eq!(message_height(&app, 5, 3), 1);
        assert_eq!(message_height(&app, 5, 2), 0);
        assert_eq!(message_height(&app, 5, 0), 0);
    }

    #[test]
    fn render_message_draws_a_bordered_frame_with_the_text_inside() {
        let app = app_with_message("hello world");
        let area = Rect::new(0, 0, 30, 5);
        let mut terminal = Terminal::new(TestBackend::new(30, 5)).unwrap();
        terminal
            .draw(|frame| render_message(frame, &app, area))
            .unwrap();
        let rows = rows(&terminal, area);
        assert!(rows[0].starts_with("┌ Message "), "{rows:?}");
        assert!(rows[1].starts_with("│hello world"), "{rows:?}");
        assert!(rows[4].starts_with('└'), "{rows:?}");
    }

    #[test]
    fn render_message_ellipsizes_the_last_visible_line() {
        let app = app_with_message("aaa bbb ccc ddd eee fff ggg");
        let area = Rect::new(0, 0, 12, 5);
        let mut terminal = Terminal::new(TestBackend::new(12, 5)).unwrap();
        terminal
            .draw(|frame| render_message(frame, &app, area))
            .unwrap();
        let rows = rows(&terminal, area);
        // Three text rows inside the borders; only the last ends in the
        // ellipsis.
        assert!(rows[3].contains('…'), "{rows:?}");
        assert!(!rows[1].contains('…'), "{rows:?}");
        assert!(!rows[2].contains('…'), "{rows:?}");
    }

    #[test]
    fn render_message_one_row_is_a_borderless_ellipsized_line() {
        let app = app_with_message("aaa bbb ccc ddd eee");
        let area = Rect::new(0, 0, 10, 1);
        let mut terminal = Terminal::new(TestBackend::new(10, 1)).unwrap();
        terminal
            .draw(|frame| render_message(frame, &app, area))
            .unwrap();
        let rows = rows(&terminal, area);
        assert_eq!(rows.len(), 1);
        // The text is ellipsized into the columns before the `[ x ]`
        // button at the line's right end (T20.2).
        assert!(rows[0].starts_with("aa…"), "{rows:?}");
        assert!(rows[0].contains("[ x ]"), "{rows:?}");
        assert!(!rows[0].contains('│'), "{rows:?}");
    }

    #[test]
    fn render_message_draws_the_close_button_in_the_top_right_corner() {
        let app = app_with_message("hello world");
        let area = Rect::new(0, 0, 30, 5);
        let mut terminal = Terminal::new(TestBackend::new(30, 5)).unwrap();
        terminal
            .draw(|frame| render_message(frame, &app, area))
            .unwrap();
        // The recorded hit rect is the shared close-button rect, and the
        // drawn button fills exactly its columns on the title row.
        let close = app.layout.message_close.get();
        assert_eq!(close, close_button_rect(area));
        let rows = rows(&terminal, area);
        let drawn: String = (close.x..close.right())
            .map(|x| terminal.backend().buffer()[(x, close.y)].symbol())
            .collect();
        assert_eq!(drawn, " [ x ] ", "{drawn:?}");
        assert!(rows[0].ends_with("[ x ] ┐"), "{rows:?}");
        assert!(rows[0].starts_with("┌ Message "), "{rows:?}");
    }

    #[test]
    fn render_message_one_row_records_the_button_at_the_right_end() {
        let app = app_with_message("aaa bbb ccc ddd eee");
        let area = Rect::new(0, 0, 20, 1);
        let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
        terminal
            .draw(|frame| render_message(frame, &app, area))
            .unwrap();
        let close = app.layout.message_close.get();
        assert_eq!(close, maximize_button_rect(area));
        let rows = rows(&terminal, area);
        // The button sits at the line's right end, the text before it.
        assert!(rows[0].ends_with("[ x ]  "), "{rows:?}");
        let text: String = (area.x..close.x)
            .map(|x| terminal.backend().buffer()[(x, area.y)].symbol())
            .collect();
        assert!(!text.contains("[ x ]"), "{text:?}");
        assert!(text.ends_with('…'), "{text:?}");
    }

    #[test]
    fn render_message_too_narrow_for_the_button_records_the_zero_rect() {
        // Eight columns cannot hold the seven-column button inside the
        // borders: nothing is drawn and the zero rect lets every click
        // miss naturally.
        let app = app_with_message("hi");
        let area = Rect::new(0, 0, 8, 3);
        let mut terminal = Terminal::new(TestBackend::new(8, 3)).unwrap();
        terminal
            .draw(|frame| render_message(frame, &app, area))
            .unwrap();
        assert_eq!(app.layout.message_close.get(), Rect::default());
        let rows = rows(&terminal, area);
        assert!(!rows[0].contains("[ x ]"), "{rows:?}");
    }
}
