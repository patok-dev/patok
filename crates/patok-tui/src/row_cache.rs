//! The per-pane wrapped-row cache (D33.1): drawing the output frame costs
//! proportional to the visible rows rather than the whole pane. Each pane's
//! lines keep their wrapped row count as a running cumulative total, so a
//! frame only counts the lines appended or grown since the last one, finds
//! the first visible line by binary search and builds styled rows from there
//! on. A pane only evicts from the front, pushes to the back or grows its
//! last line while it is open (`patok_core::output::Pane`), and `evicted`
//! never decreases, so after a sync only the last cached entry can be stale.

use std::collections::{BTreeMap, VecDeque};

use patok_core::output::{OutLine, Pane};

use crate::geom::{clusters, wrap_widths};
use crate::selection::{PaneKey, part_runs};
use crate::theme::Theme;

/// The wrapped-row counts of every pane the output frame drew, keyed by the
/// pane (D33.1). `None` is the run's own output; a replaced tab group's keys
/// are dropped by [`RowCache::retain_group`].
#[derive(Default)]
pub(crate) struct RowCache {
    panes: BTreeMap<PaneKey, PaneRows>,
}

/// One pane's cached row counts: `lines[i]` describes `pane.lines[i]` after a
/// sync, and each entry's `end` is the cumulative row end including `base`.
pub(crate) struct PaneRows {
    width: usize,
    theme: Theme,
    /// `pane.evicted()` at the last sync.
    evicted: usize,
    /// The cumulative end of the rows already popped from the front.
    base: usize,
    lines: VecDeque<LineRows>,
    /// How many lines the last sync ran `row_count` on (D33.1 test proof
    /// of reuse).
    #[cfg(test)]
    counted: usize,
}

struct LineRows {
    /// The line's text length at the last sync; the open streaming line
    /// invalidates its entry by growing.
    len: usize,
    /// The cumulative row end, `base` included.
    end: usize,
}

impl RowCache {
    /// Brings `key`'s entry up to date with `pane` and returns it. Only new
    /// or grown lines are counted; a width or theme change rebuilds.
    pub(crate) fn sync(
        &mut self,
        key: PaneKey,
        pane: &Pane,
        width: usize,
        theme: Theme,
    ) -> &PaneRows {
        let rows = self
            .panes
            .entry(key)
            .or_insert_with(|| PaneRows::new(width, theme));
        rows.sync(pane, width, theme);
        rows
    }

    /// Drops the entries of every tab group but the current one (D33.1): a
    /// replaced group restarts line numbers, so its keys are dead weight. The
    /// `None` key -- the run's own output -- always stays.
    pub(crate) fn retain_group(&mut self, group: Option<u64>) {
        self.panes.retain(|key, _| match *key {
            None => true,
            Some((id, _)) => Some(id) == group,
        });
    }

    /// How many lines the last sync of `key` ran `row_count` on.
    #[cfg(test)]
    pub(crate) fn counted(&self, key: PaneKey) -> usize {
        self.panes.get(&key).map_or(0, |rows| rows.counted)
    }

    /// How many line entries `key`'s cache holds.
    #[cfg(test)]
    pub(crate) fn cached_len(&self, key: PaneKey) -> usize {
        self.panes.get(&key).map_or(0, |rows| rows.lines.len())
    }
}

impl PaneRows {
    fn new(width: usize, theme: Theme) -> Self {
        Self {
            width,
            theme,
            evicted: 0,
            base: 0,
            lines: VecDeque::new(),
            #[cfg(test)]
            counted: 0,
        }
    }

    /// Brings the entry up to date with `pane` (D33.1): drop a width or theme
    /// change, pop the lines the pane evicted since the last sync, drop a
    /// stale last entry (only the open streaming line can grow) and count the
    /// lines appended since.
    fn sync(&mut self, pane: &Pane, width: usize, theme: Theme) {
        #[cfg(test)]
        {
            self.counted = 0;
        }
        // The theme does not affect row counts; the cache still drops them on
        // a theme change because D33.1 asks for that invalidation.
        if width != self.width || theme != self.theme {
            self.lines.clear();
            self.base = 0;
            self.evicted = pane.evicted();
            self.width = width;
            self.theme = theme;
        }
        match pane.evicted().checked_sub(self.evicted) {
            Some(gone) => {
                for _ in 0..gone.min(self.lines.len()) {
                    if let Some(popped) = self.lines.pop_front() {
                        self.base = popped.end;
                    }
                }
            }
            // Defensive: `evicted` never decreases, so a pane that says
            // otherwise invalidates everything.
            None => {
                self.lines.clear();
                self.base = 0;
            }
        }
        self.evicted = pane.evicted();
        if self.lines.len() > pane.lines.len() {
            // Defensive: the cache holds more lines than the pane.
            self.lines.clear();
            self.base = 0;
        }
        // Only the pane's last line grows (the open streaming line), and a
        // line that is no longer last cannot become last again, so only the
        // last cached entry can be stale.
        if let Some(last) = self.lines.back()
            && last.len != pane.lines[self.lines.len() - 1].text.len()
        {
            self.lines.pop_back();
        }
        let first_new = self.lines.len();
        let mut end = self.lines.back().map_or(self.base, |last| last.end);
        for line in pane.lines.range(first_new..) {
            end += row_count(line, width);
            self.lines.push_back(LineRows {
                len: line.text.len(),
                end,
            });
            #[cfg(test)]
            {
                self.counted += 1;
            }
        }
    }

    /// The pane's whole wrapped row count.
    pub(crate) fn total(&self) -> usize {
        self.lines.back().map_or(0, |last| last.end - self.base)
    }

    /// The line index and the row offset inside that line of visual row
    /// `row`. `row == total()` -- a zero-height frame -- gives
    /// `(lines.len(), 0)` without panicking.
    pub(crate) fn line_at(&self, row: usize) -> (usize, usize) {
        let index = self
            .lines
            .partition_point(|line| line.end - self.base <= row);
        let previous = if index == 0 {
            self.base
        } else {
            self.lines[index - 1].end
        };
        (index, row - (previous - self.base))
    }
}

/// One line's wrapped row count at `width`: the same walk the output
/// frame's `row_refs` does -- each part's runs segment into grapheme
/// clusters and wrap by display columns -- without allocating output
/// strings or spans. An empty part counts as one row, matching the
/// renderers.
fn row_count(line: &OutLine, width: usize) -> usize {
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    part_runs(line)
        .iter()
        .map(|runs| {
            let mut widths: Vec<u16> = Vec::new();
            for run in runs {
                widths.extend(clusters(run).map(|(_, w)| w));
            }
            wrap_widths(&widths, width).len()
        })
        .sum()
}
