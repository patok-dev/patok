//! The mouse drag selection over the agent output (T23.1): content-anchored
//! positions, the hit testing that maps screen cells onto them, the
//! highlight walk and the text extraction. A position is `(line, part, ch)`
//! -- the absolute line number, the logical row inside that line and the
//! char offset inside the row -- so none of it depends on the frame width,
//! the scroll or newly appended output: a selection keeps pointing at the
//! same text while the view moves around it. T23.3: the offsets fall on
//! grapheme-cluster boundaries and the columns are the display widths
//! ratatui draws, so emoji, wide and combining characters hit, highlight
//! and copy as whole clusters.

use patok_core::event::AgentSlot;
use patok_core::output::{LineKind, OutLine, Pane};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use crate::geom::clusters;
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
    /// The char offset inside the part; T23.3: it only falls on grapheme
    /// cluster boundaries, so a position always covers whole clusters.
    pub ch: usize,
}

/// A half-open content span: on a character it is `(ch, ch + 1)`; past the
/// end of the text it is `(end, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub from: Pos,
    pub to: Pos,
}

/// One grapheme cluster of a visible row (T23.3): how many chars of the part
/// it covers and the display columns ratatui draws it at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Glyph {
    /// The chars of the part this cluster covers.
    pub chars: usize,
    /// The display columns ratatui draws the cluster at.
    pub width: u16,
}

/// One visible row of the output text at the last render: where its content
/// lives and the grapheme clusters actually on screen (T23.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowRef {
    /// The absolute line number.
    pub line: usize,
    /// The part index inside the line.
    pub part: usize,
    /// The char offset inside the part where this visual row begins.
    pub start: usize,
    /// The row's clusters, one [`Glyph`] per grapheme cluster.
    pub glyphs: Vec<Glyph>,
}

impl RowRef {
    /// The chars of the part this row covers.
    fn chars(&self) -> usize {
        self.glyphs.iter().map(|glyph| glyph.chars).sum()
    }

    /// The half-open span under the column: the pointed cluster as
    /// `(cluster start, cluster start + chars)` -- either column of a wide
    /// cluster hits it -- or `(end, end)` past the text's last column.
    fn hit(&self, col: u16, width: u16) -> Span {
        let mut ch = self.start;
        for (glyph, (start, end)) in self.glyphs.iter().zip(column_walk(&self.glyphs, width)) {
            if col >= start && col < end {
                let from = Pos {
                    line: self.line,
                    part: self.part,
                    ch,
                };
                return Span {
                    from,
                    to: Pos {
                        ch: ch + glyph.chars,
                        ..from
                    },
                };
            }
            ch += glyph.chars;
        }
        self.end_span()
    }

    /// The span past the row's last character: `(end, end)`.
    fn end_span(&self) -> Span {
        let pos = Pos {
            line: self.line,
            part: self.part,
            ch: self.start + self.chars(),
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

/// The styled runs of one rendered line (T23.3): adjacent spans of equal
/// style merged into one run. ratatui segments grapheme clusters per span
/// and never joins a cluster across spans, and the output renderer
/// re-merges equal-style neighbours into one span, so the runs are the
/// segmentation units drawing, hit testing and extraction must agree on.
pub(crate) fn merge_runs(line: &Line<'_>) -> Vec<(Style, String)> {
    let mut runs: Vec<(Style, String)> = Vec::new();
    for span in &line.spans {
        match runs.last_mut() {
            Some((style, text)) if *style == span.style => text.push_str(&span.content),
            _ => runs.push((span.style, span.content.to_string())),
        }
    }
    runs
}

/// The logical rows (parts) of one output line as runs of text (T23.3): a
/// plain line is one part of one run, its whole text; a Thinking line is one
/// part per rendered markdown row, markers stripped, each part split into
/// the row's runs (see [`merge_runs`]). The row refs, the hit testing and
/// the extraction all segment these runs into grapheme clusters.
pub(crate) fn part_runs(line: &OutLine) -> Vec<Vec<String>> {
    if line.kind == LineKind::Thinking {
        markdown_lines(&line.text, Style::new())
            .iter()
            .map(|row| merge_runs(row).into_iter().map(|(_, text)| text).collect())
            .collect()
    } else {
        vec![vec![line.text.clone()]]
    }
}

/// The logical rows (parts) of one output line as plain text: each part is
/// its [`part_runs`] concatenated. The extraction slices these texts and
/// snaps the slice to the runs' cluster boundaries.
pub(crate) fn parts(line: &OutLine) -> Vec<String> {
    part_runs(line)
        .into_iter()
        .map(|runs| runs.concat())
        .collect()
}

/// The display-column interval of each glyph of a row, relative to the text
/// rect's left edge and clipped to its `width`: a wide cluster occupies two
/// columns and a cluster straddling the right edge ends at the edge. A
/// cluster wider than the whole rect -- which ratatui skips rather than
/// drawing -- gets an empty interval and shifts nothing. Hit testing and the
/// highlight walk share this one mapping.
fn column_walk(glyphs: &[Glyph], width: u16) -> Vec<(u16, u16)> {
    let mut cols = Vec::new();
    let mut col = 0u16;
    for glyph in glyphs {
        let w = if glyph.width > width { 0 } else { glyph.width };
        let start = col.min(width);
        col = col.saturating_add(w);
        cols.push((start, col.min(width)));
    }
    cols
}

/// Paints the selection's cells into the buffer: every column of each
/// visible cluster that overlaps the content range gets `style`, mapped to
/// columns by display width and clipped to the text rect -- so frame
/// borders, the scroll bar and the task list cells are never touched.
pub(crate) fn highlight(buf: &mut Buffer, view: &View, range: (Pos, Pos), style: Style) {
    let (from, to) = range;
    for (index, row) in view.rows.iter().enumerate() {
        let row_from = Pos {
            line: row.line,
            part: row.part,
            ch: row.start,
        };
        let row_to = Pos {
            ch: row.start + row.chars(),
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
        let mut ch = row.start;
        for (glyph, (start, end)) in row
            .glyphs
            .iter()
            .zip(column_walk(&row.glyphs, view.rect.width))
        {
            // A cluster overlaps the range when any of its chars does.
            if ch < hi.ch && ch + glyph.chars > lo.ch {
                for x in start..end {
                    buf[(view.rect.x + x, y)].set_style(style);
                }
            }
            ch += glyph.chars;
        }
    }
}

/// The char range of a part's concatenated runs snapped outward to grapheme
/// cluster boundaries (T23.3): `start` rounds down to the boundary at or
/// before it and a non-empty `end` rounds up to the boundary at or after
/// it, so a selection never drops a cluster's combining marks or half of a
/// wide cluster -- including when a streamed delta extended the last cluster
/// after it was selected. An empty range stays empty. The segmentation is
/// per run, the same units the hit testing uses.
fn snap_range(runs: &[String], start: usize, end: usize) -> (usize, usize) {
    let total: usize = runs.iter().map(|run| run.chars().count()).sum();
    let start = start.min(total);
    let end = end.min(total).max(start);
    if start == end {
        return (start, end);
    }
    let mut lo = 0usize;
    let mut hi = total;
    let mut ch = 0usize;
    'runs: for run in runs {
        for (cluster, _) in clusters(run) {
            let next = ch + cluster.chars().count();
            if next <= start {
                lo = next;
            }
            if ch >= end {
                hi = ch;
                break 'runs;
            }
            ch = next;
        }
    }
    (lo, hi)
}

/// The text between two content positions, read from the pane itself: parts
/// and lines join with `\n`, wrapped rows never appear (a part is sliced, not
/// the screen rows), and every resulting line -- including the ones an
/// embedded `\n` splits a part into -- is `trim_end`ed. Before the trim,
/// every control character except `\n` and `\t` is dropped (R23.4): ratatui
/// never draws them, the pane text comes from untrusted agent, tool and
/// stderr output, and a pasted ESC or CR would be hidden terminal input.
/// Tabs are kept even though they are not drawn. A start line that has
/// been evicted clamps to the oldest line; an end line that has been evicted
/// leaves nothing. The slice snaps outward to whole grapheme clusters
/// ([`snap_range`]).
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
    for (index, line) in pane
        .lines
        .iter()
        .enumerate()
        .skip(first)
        .take(last - first + 1)
    {
        let line_no = evicted + index;
        let line_parts = parts(line);
        let line_runs = part_runs(line);
        let first_part = if line_no == from.line { from.part } else { 0 };
        let last_part = if line_no == to.line {
            to.part
        } else {
            line_parts.len().saturating_sub(1)
        };
        for (part_no, (part, runs)) in line_parts.iter().zip(&line_runs).enumerate() {
            if part_no < first_part || part_no > last_part {
                continue;
            }
            let from_ch = if line_no == from.line && part_no == from.part {
                from.ch
            } else {
                0
            };
            let to_ch = if line_no == to.line && part_no == to.part {
                to.ch
            } else {
                part.chars().count()
            };
            let (start, end) = snap_range(runs, from_ch, to_ch);
            slices.push(part.chars().skip(start).take(end - start).collect());
        }
    }
    let text: String = slices
        .join("\n")
        .chars()
        .filter(|&c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    text.split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}
