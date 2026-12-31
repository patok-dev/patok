//! The mouse drag selection over the agent output (T23.1): content-anchored
//! positions, the hit testing that maps screen cells onto them, the
//! highlight walk and the text extraction. A position is `(line, part, ch)`
//! -- the absolute line number, the logical row inside that line and the
//! char offset inside the row -- so none of it depends on the frame width,
//! the scroll or newly appended output: a selection keeps pointing at the
//! same text while the view moves around it.

use patok_core::event::AgentSlot;
use patok_core::output::{LineKind, OutLine, Pane};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Span as TextSpan;

use crate::markdown::markdown_lines;
use crate::view::FrameFocus;

/// Which pane a view or a selection belongs to: `None` is the run's own
/// output; `Some((group, slot))` is one tab of the agent tabs group `group`.
/// A replaced group restarts line numbers, so the group carries a unique id.
pub(crate) type PaneKey = Option<(u64, AgentSlot)>;

/// A position in the output content, ordered lexicographically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Pos {
    /// The absolute line number: `pane.evicted()` + the line's index.
    pub line: usize,
    /// The logical row inside the line: a plain line has one part, its whole
    /// text; a Thinking line has one part per rendered markdown row.
    pub part: usize,
    /// The char offset inside the part.
    pub ch: usize,
}

/// A half-open content span: on a character it is `(ch, ch + 1)`; past the
/// end of the text it is `(end, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub from: Pos,
    pub to: Pos,
}

/// One visible row of the output text at the last render: where its content
/// lives and the slice of the part actually on screen.
#[derive(Clone, Debug)]
pub(crate) struct RowRef {
    /// The absolute line number.
    pub line: usize,
    /// The part index inside the line.
    pub part: usize,
    /// The char offset inside the part where this visual row begins.
    pub start: usize,
    /// The visible slice: `width` chars of the part from `start`.
    pub text: String,
}

impl RowRef {
    /// The half-open span under the column: the pointed char as
    /// `(ch, ch + 1)`, or `(end, end)` past the text's last column.
    fn hit(&self, col: u16, width: u16) -> Span {
        for (offset, (start, end)) in column_walk(&self.text, width).iter().enumerate() {
            if col >= *start && col < *end {
                let ch = self.start + offset;
                let from = Pos {
                    line: self.line,
                    part: self.part,
                    ch,
                };
                return Span {
                    from,
                    to: Pos { ch: ch + 1, ..from },
                };
            }
        }
        self.end_span()
    }

    /// The span past the row's last character: `(end, end)`.
    fn end_span(&self) -> Span {
        let pos = Pos {
            line: self.line,
            part: self.part,
            ch: self.start + self.text.chars().count(),
        };
        Span { from: pos, to: pos }
    }
}

/// The output text as of the last render: the text rect, the pane it shows
/// and one [`RowRef`] per visible row.
#[derive(Clone, Debug, Default)]
pub(crate) struct View {
    pub rect: Rect,
    pub pane: PaneKey,
    pub rows: Vec<RowRef>,
}

impl View {
    /// The span under the pointer, clamped into the view: above the rect hits
    /// the first row, below the rows the end of the last row, left of the
    /// rect column 0 and right of it the last column. `None` when the view
    /// has no rows.
    pub(crate) fn hit(&self, position: Position) -> Option<Span> {
        if self.rows.is_empty() || self.rect.width == 0 {
            return None;
        }
        let last_y = self
            .rect
            .y
            .saturating_add(u16::try_from(self.rows.len() - 1).unwrap_or(u16::MAX));
        if position.y > last_y {
            return Some(self.rows.last()?.end_span());
        }
        let y = position.y.max(self.rect.y);
        let x = position
            .x
            .clamp(self.rect.x, self.rect.right().saturating_sub(1));
        let row = self.rows.get(usize::from(y - self.rect.y))?;
        Some(row.hit(x.saturating_sub(self.rect.x), self.rect.width))
    }
}

/// A stored drag selection over one pane.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Selection {
    /// The span under the button-down cell.
    pub anchor: Span,
    /// The span under the pointer's last moved cell; `None` while pressed
    /// but not yet dragged.
    pub head: Option<Span>,
    /// The pane the anchor was made in.
    pub pane: PaneKey,
    /// The whole screen's rect when the press happened; a resize drops the
    /// selection.
    pub screen: Rect,
    /// The screen cell the head was last resolved at.
    pub pointer: (u16, u16),
    /// T23.2: the focus the rendered layout keeps while the button is down --
    /// the pre-press focus, so the frame the press focuses grows only on the
    /// release and no text moves under the pointer mid-drag. `None` once the
    /// button is up.
    pub held_focus: Option<FrameFocus>,
}

impl Selection {
    /// The selected content range, both pointed cells included; `None` while
    /// the button is pressed but not yet dragged.
    pub(crate) fn range(&self) -> Option<(Pos, Pos)> {
        let head = self.head?;
        Some((self.anchor.from.min(head.from), self.anchor.to.max(head.to)))
    }
}

/// The render-side selection state, kept behind a `RefCell` on the app
/// because `render` takes `&App`.
#[derive(Default)]
pub(crate) struct SelectionState {
    /// The output text as of the last render.
    pub view: View,
    /// The stored drag selection, if any.
    pub selection: Option<Selection>,
}

/// The logical rows (parts) of one output line, shared by the row refs and
/// the extraction: a plain line is one part, its whole text; a Thinking line
/// is one part per rendered markdown row, markers stripped.
pub(crate) fn parts(line: &OutLine) -> Vec<String> {
    if line.kind == LineKind::Thinking {
        markdown_lines(&line.text, Style::new())
            .iter()
            .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
            .collect()
    } else {
        vec![line.text.clone()]
    }
}

/// The display-column interval of each char of `text`, relative to the text
/// rect's left edge and clipped to its `width`: control chars are zero
/// width, everything else is its rendered width, so a wide (CJK) char
/// occupies two columns and a char straddling the right edge ends at the
/// edge. Hit testing and the highlight walk share this one mapping.
fn column_walk(text: &str, width: u16) -> Vec<(u16, u16)> {
    let mut cols = Vec::new();
    let mut col = 0u16;
    for c in text.chars() {
        let w = if c.is_control() {
            0
        } else {
            u16::try_from(TextSpan::raw(c.to_string()).width()).unwrap_or(u16::MAX)
        };
        let start = col.min(width);
        col = col.saturating_add(w);
        cols.push((start, col.min(width)));
    }
    cols
}

/// Paints the selection's cells into the buffer: every visible char inside
/// the content range gets `style`, mapped to columns by display width and
/// clipped to the text rect -- so frame borders, the scroll bar and the task
/// list cells are never touched.
pub(crate) fn highlight(buf: &mut Buffer, view: &View, range: (Pos, Pos), style: Style) {
    let (from, to) = range;
    for (index, row) in view.rows.iter().enumerate() {
        let row_from = Pos {
            line: row.line,
            part: row.part,
            ch: row.start,
        };
        let row_to = Pos {
            ch: row.start + row.text.chars().count(),
            ..row_from
        };
        let lo = from.max(row_from);
        let hi = to.min(row_to);
        if lo >= hi {
            continue;
        }
        let y = view
            .rect
            .y
            .saturating_add(u16::try_from(index).unwrap_or(u16::MAX));
        for (offset, (start, end)) in column_walk(&row.text, view.rect.width).iter().enumerate() {
            if offset < lo.ch - row.start || offset >= hi.ch - row.start {
                continue;
            }
            for x in *start..*end {
                buf[(view.rect.x + x, y)].set_style(style);
            }
        }
    }
}

/// The text between two content positions, read from the pane itself: parts
/// and lines join with `\n`, wrapped rows never appear (a part is sliced, not
/// the screen rows), and every resulting line -- including the ones an
/// embedded `\n` splits a part into -- is `trim_end`ed. A start line that has
/// been evicted clamps to the oldest line; an end line that has been evicted
/// leaves nothing.
pub(crate) fn extract(pane: &Pane, from: Pos, to: Pos) -> String {
    let evicted = pane.evicted();
    if pane.lines.is_empty() || to.line < evicted {
        return String::new();
    }
    let last_index = pane.lines.len() - 1;
    let first = from.line.saturating_sub(evicted).min(last_index);
    let last = to.line.saturating_sub(evicted).min(last_index);
    if first > last {
        return String::new();
    }
    let mut slices: Vec<String> = Vec::new();
    for index in first..=last {
        let line_no = evicted + index;
        let line_parts = parts(&pane.lines[index]);
        let first_part = if line_no == from.line { from.part } else { 0 };
        let last_part = if line_no == to.line {
            to.part
        } else {
            line_parts.len().saturating_sub(1)
        };
        for (part_no, part) in line_parts.iter().enumerate() {
            if part_no < first_part || part_no > last_part {
                continue;
            }
            let chars: Vec<char> = part.chars().collect();
            let from_ch = if line_no == from.line && part_no == from.part {
                from.ch
            } else {
                0
            };
            let to_ch = if line_no == to.line && part_no == to.part {
                to.ch
            } else {
                chars.len()
            };
            let start = from_ch.min(chars.len());
            let end = to_ch.min(chars.len()).max(start);
            slices.push(chars[start..end].iter().collect());
        }
    }
    slices
        .join("\n")
        .split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}
