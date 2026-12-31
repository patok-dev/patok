//! The pure geometry the renderers, the dialog editor and the choice dialog
//! share (finding 19, the rest, in docs/private/structure-review-followup.md):
//! the hard-wrap boundary walks and the centred-rect computation. Imports
//! nothing from `app`, so nothing that reaches it can layer-cycle through it.

use ratatui::buffer::CellWidth;
use ratatui::layout::Rect;
use unicode_segmentation::UnicodeSegmentation;

/// One hard-wrap implementation: the character ranges of a `len`-long
/// sequence cut at `width` columns -- the boundary walk behind the dialog
/// editor's [`crate::dialog_editor::DialogEditor::rows`]. The output renderer
/// wraps by display columns over grapheme clusters instead (T23.3, see
/// [`wrap_widths`]). The caller resolves its own zero width first: a zero
/// step is an error, exactly like the slice `chunks` it replaces.
pub(crate) fn wrap_chunks(
    len: usize,
    width: usize,
) -> impl Iterator<Item = std::ops::Range<usize>> {
    (0..len)
        .step_by(width)
        .map(move |start| start..(start + width).min(len))
}

/// The grapheme clusters of `text` the way ratatui segments and draws them
/// (T23.3), each with the display width ratatui gives it: `graphemes(true)`,
/// and the width `ratatui::buffer::CellWidth` reports for the cluster.
/// A cluster containing a control char gets width 0 -- ratatui filters such
/// clusters out entirely, so they occupy no columns -- but the cluster stays
/// in the text so the char offsets are unaffected; `selection::extract`
/// drops the control chars (except `\n` and `\t`) from the copy. The control
/// check comes first: `cell_width` debug-asserts on a lone ASCII control
/// char.
pub(crate) fn clusters(text: &str) -> impl Iterator<Item = (&str, u16)> + '_ {
    text.graphemes(true).map(|cluster| {
        let width = if cluster.contains(char::is_control) {
            0
        } else {
            cluster.cell_width()
        };
        (cluster, width)
    })
}

/// The greedy column wrap of a segmented line (T23.3): the cluster-index
/// ranges of `widths` filled by display columns up to `width`, so a cluster
/// never splits across two rows and a row never holds more columns than
/// ratatui draws. A cluster wider than `width` counts as zero columns --
/// ratatui skips it rather than drawing it -- so it stays on its row and in
/// the copied text. Empty input is one empty range, like the char walk.
pub(crate) fn wrap_widths(widths: &[u16], width: u16) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut col = 0u16;
    for (index, &w) in widths.iter().enumerate() {
        let w = if w > width { 0 } else { w };
        // `col <= width` holds throughout, so this cannot underflow; a
        // cluster never overflows a fresh row because `w <= width` here.
        if w > width - col {
            ranges.push(start..index);
            start = index;
            col = 0;
        }
        col += w;
    }
    ranges.push(start..widths.len());
    ranges
}

/// A modal's centred rect: the one area computation every modal's `*_area`
/// function repeated (finding 20). The caller computes and clamps the width
/// and height first, exactly as before.
pub(crate) fn centered(screen: Rect, width: u16, height: u16) -> Rect {
    Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    )
}
