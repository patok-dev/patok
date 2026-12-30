//! Word wrapping and display-width measurement for the task reader popup
//! (SPEC section 13, T18.1): the reader wraps a task's full text at the
//! modal's body width, measured in terminal columns so wide (CJK)
//! characters count double and combined graphemes count once. The
//! measurement uses ratatui's own grapheme iteration, so no new dependency
//! is needed.

use std::borrow::Cow;

use ratatui::style::Style;
use ratatui::text::Span;

/// The display width of `text` in terminal columns, summed per grapheme.
fn display_width(text: &str) -> usize {
    Span::raw(text)
        .styled_graphemes(Style::default())
        .map(|grapheme| Span::raw(grapheme.symbol).width())
        .sum()
}

/// The grapheme symbols of `text` with their display widths, owned so they
/// outlive the temporary span the iteration borrows.
fn grapheme_widths(text: &str) -> Vec<(String, usize)> {
    let span = Span::raw(text);
    span.styled_graphemes(Style::default())
        .map(|grapheme| {
            let width = Span::raw(grapheme.symbol).width();
            (grapheme.symbol.to_string(), width)
        })
        .collect()
}

/// Wraps `text` into lines of at most `width` columns, breaking on
/// whitespace (SPEC section 13). A word wider than `width` starts on a new
/// line and is broken into chunks of whole graphemes -- never cut off
/// mid-grapheme -- and its last chunk can take the following words. A
/// grapheme wider than `width` gets a line of its own, so the loop always
/// advances. Empty (or all-whitespace) text gives one empty line.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for word in text.split_whitespace() {
        let word_width = display_width(word);
        if word_width <= width {
            if current.is_empty() {
                current.push_str(word);
                current_width = word_width;
            } else if current_width + 1 + word_width <= width {
                current.push(' ');
                current.push_str(word);
                current_width += 1 + word_width;
            } else {
                lines.push(std::mem::take(&mut current));
                current.push_str(word);
                current_width = word_width;
            }
            continue;
        }
        // A word wider than the width starts on a new line and is broken
        // into chunks; the last chunk stays open for the following words.
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        let mut chunk = String::new();
        let mut chunk_width = 0usize;
        for (symbol, symbol_width) in grapheme_widths(word) {
            if symbol_width > width {
                // A grapheme wider than the width gets its own line, so the
                // loop always advances.
                if !chunk.is_empty() {
                    lines.push(std::mem::take(&mut chunk));
                    chunk_width = 0;
                }
                lines.push(symbol);
                continue;
            }
            if !chunk.is_empty() && chunk_width + symbol_width > width {
                lines.push(std::mem::take(&mut chunk));
                chunk_width = 0;
            }
            chunk.push_str(&symbol);
            chunk_width += symbol_width;
        }
        current = chunk;
        current_width = chunk_width;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// Shortens `text` to at most `width` columns, ending it in `…` when it does
/// not fit (SPEC section 13, T18.3): a task row whose text is wider than the
/// frame ends in an ellipsis instead of being cut off mid-word by the
/// widget. The measurement is the same per-grapheme display width
/// `wrap_words` uses, so wide (CJK) characters count double. Text that fits
/// is returned borrowed, byte-identical; otherwise whole graphemes are kept
/// up to `width - 1` columns and `…` is appended -- a wide character that
/// would cross the boundary is dropped whole, never half-drawn. A width of
/// zero gives an empty string.
pub(crate) fn ellipsize(text: &str, width: usize) -> Cow<'_, str> {
    if display_width(text) <= width {
        return Cow::Borrowed(text);
    }
    if width == 0 {
        return Cow::Owned(String::new());
    }
    let mut kept = String::new();
    let mut used = 0usize;
    for (symbol, symbol_width) in grapheme_widths(text) {
        if used + symbol_width > width - 1 {
            break;
        }
        kept.push_str(&symbol);
        used += symbol_width;
    }
    kept.push('…');
    Cow::Owned(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wrapped lines with every space removed must reproduce the input
    /// with every space removed, so no character is ever lost, wherever the
    /// breaks fall.
    fn squashed(lines: &[String]) -> String {
        lines.concat().replace(' ', "")
    }

    #[test]
    fn wraps_on_word_boundaries() {
        assert_eq!(wrap_words("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap_words("aaa bbb ccc", 11), vec!["aaa bbb ccc"]);
        assert_eq!(wrap_words("aaa bbb ccc", 3), vec!["aaa", "bbb", "ccc"]);
        // A word that exactly fills the remaining columns stays on the line.
        assert_eq!(wrap_words("aa bb cc", 5), vec!["aa bb", "cc"]);
    }

    #[test]
    fn a_long_word_is_broken_with_no_characters_lost() {
        let lines = wrap_words("abcdefghij", 4);
        assert_eq!(lines, vec!["abcd", "efgh", "ij"]);
        assert_eq!(squashed(&lines), "abcdefghij");
        // The last chunk takes the following words.
        let lines = wrap_words("abcdefghi xy", 4);
        assert_eq!(lines, vec!["abcd", "efgh", "i xy"]);
        assert_eq!(squashed(&lines), "abcdefghixy");
        // A word broken across lines keeps every character, spaces included.
        let text = "one supercalifragilistic two";
        let lines = wrap_words(text, 10);
        assert_eq!(squashed(&lines), text.replace(' ', ""));
        assert!(lines.iter().all(|line| display_width(line) <= 10));
    }

    #[test]
    fn wide_characters_count_double() {
        // Each CJK character is two columns.
        assert_eq!(wrap_words("你好 世界", 4), vec!["你好", "世界"]);
        assert_eq!(wrap_words("你好世界", 4), vec!["你好", "世界"]);
        let lines = wrap_words("你好世界", 5);
        assert_eq!(lines, vec!["你好", "世界"]);
        assert!(lines.iter().all(|line| display_width(line) <= 5));
        // Mixed text wraps by columns, not characters.
        let lines = wrap_words("ab你好cd", 4);
        assert_eq!(squashed(&lines), "ab你好cd");
        assert!(lines.iter().all(|line| display_width(line) <= 4));
    }

    #[test]
    fn a_grapheme_wider_than_the_width_gets_its_own_line() {
        // The CJK character is two columns wide against a width of one, so
        // it takes a line of its own and the loop still advances.
        assert_eq!(wrap_words("a你b", 1), vec!["a", "你", "b"]);
    }

    #[test]
    fn empty_text_gives_one_empty_line() {
        assert_eq!(wrap_words("", 10), vec![""]);
        assert_eq!(wrap_words("   ", 10), vec![""]);
        assert_eq!(wrap_words("", 0), vec![""]);
    }

    #[test]
    fn a_zero_width_never_loops() {
        // Every grapheme is wider than zero columns, so each takes its own
        // line and the wrap still terminates.
        assert_eq!(wrap_words("ab", 0), vec!["a", "b"]);
    }

    #[test]
    fn ellipsize_returns_fitting_text_borrowed() {
        // An exact fit and a comfortable fit both stay byte-identical, so
        // fitting rows render exactly as before.
        assert!(matches!(ellipsize("abc", 3), Cow::Borrowed("abc")));
        assert!(matches!(ellipsize("abc", 10), Cow::Borrowed("abc")));
        assert!(matches!(ellipsize("", 0), Cow::Borrowed("")));
        assert!(matches!(ellipsize("你好", 4), Cow::Borrowed("你好")));
    }

    #[test]
    fn ellipsize_one_column_over_ends_in_an_ellipsis() {
        assert_eq!(ellipsize("abcd", 3), "ab…");
        assert_eq!(ellipsize("abcde", 4), "abc…");
        // The result never exceeds the width.
        assert!(display_width(&ellipsize("abcdefghij", 4)) <= 4);
    }

    #[test]
    fn ellipsize_drops_a_wide_character_whole() {
        // Width 4 keeps three columns: "ab" fits, the two-column 你 would
        // cross the boundary, so it is dropped whole rather than halved.
        assert_eq!(ellipsize("ab你好", 4), "ab…");
        // Width 5 keeps four columns, which "ab你" exactly fills.
        assert_eq!(ellipsize("ab你好", 5), "ab你…");
        assert!(display_width(&ellipsize("ab你好", 4)) <= 4);
        assert!(display_width(&ellipsize("ab你好", 5)) <= 5);
        // A wide character as the very first grapheme still leaves room for
        // the ellipsis itself.
        assert_eq!(ellipsize("你好", 1), "…");
        assert_eq!(ellipsize("你好", 2), "…");
        assert_eq!(ellipsize("你好", 3), "你…");
    }

    #[test]
    fn ellipsize_handles_widths_zero_and_one() {
        assert_eq!(ellipsize("abc", 0), "");
        assert_eq!(ellipsize("abc", 1), "…");
        assert_eq!(ellipsize("", 0), "");
    }
}
