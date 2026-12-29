//! Heading-delimited markdown sections: the shared splitter behind the plan
//! gate's section entries and the review stage's claims parsing.
//!
//! Heading lines inside a closed ``` or ~~~ code fence are ignored, so a `#`
//! comment or an attribute inside a fenced block never starts or ends a
//! section. An opener with no closer is ordinary text and hides no headings.
//! A fence opened on a list-item line (`- ```sh`, `* ~~~`, `1. ```sh`) is
//! recognised too, but its closer must come before the item ends: before a
//! non-blank line indented no deeper than the marker line.

/// One heading-delimited section of a markdown text.
#[derive(Debug, PartialEq)]
pub(crate) struct Section<'a> {
    /// The heading line as it appears in the text, leading whitespace included.
    pub heading: &'a str,
    /// Byte offset of the heading line's start within the text.
    pub start: usize,
    /// Byte offset where the section ends: the start of the next heading
    /// line, or the end of the text for the last section.
    pub end: usize,
}

/// The first section whose heading matches `name` (case-insensitively, any
/// level). `None` when the text has no such heading. Headings inside closed
/// code fences are skipped; an unclosed fence is ordinary text.
pub(crate) fn section<'a>(text: &'a str, name: &str) -> Option<Section<'a>> {
    let mut found: Option<(&str, usize)> = None;
    let mut fenced_until = 0;
    for line in text.lines() {
        let offset = line.as_ptr() as usize - text.as_ptr() as usize;
        if offset < fenced_until {
            continue;
        }
        if let Some((fence, item_indent)) = fence_opener(line) {
            // The first item is the empty remainder of the opener line.
            let mut rest = text[offset + line.len()..]
                .lines()
                .skip(1)
                // A list-item fence cannot outlast its item.
                .take_while(|l| item_indent.is_none_or(|n| l.trim().is_empty() || indent(l) > n));
            if let Some(closer) = rest.find(|l| closes_fence(l, fence)) {
                fenced_until = closer.as_ptr() as usize - text.as_ptr() as usize + closer.len();
            }
            continue;
        }
        let Some(line_name) = heading_name(line) else {
            continue;
        };
        if let Some((heading, start)) = found {
            return Some(Section {
                heading,
                start,
                end: offset,
            });
        }
        if line_name.eq_ignore_ascii_case(name) {
            found = Some((line, offset));
        }
    }
    found.map(|(heading, start)| Section {
        heading,
        start,
        end: text.len(),
    })
}

/// The name of a markdown heading line (`#` through `######`), or `None` for any other
/// line. The name is the heading text with the hashes and surrounding space stripped.
fn heading_name(line: &str) -> Option<&str> {
    let after_hashes = line.trim_start().strip_prefix('#')?.trim_start_matches('#');
    let name = after_hashes.trim();
    if name.is_empty() { None } else { Some(name) }
}

/// The fence (marker character and run length) `line` can open, directly or
/// after list markers. The second value is the line's indentation when the
/// fence follows a list marker, and `None` otherwise.
fn fence_opener(line: &str) -> Option<((char, usize), Option<usize>)> {
    let mut trimmed = line.trim_start();
    let mut item_indent = None;
    while let Some(rest) = strip_list_marker(trimmed) {
        trimmed = rest;
        item_indent = Some(indent(line));
    }
    let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = trimmed.trim_start_matches(marker);
    let len = trimmed.len() - info.len();
    (len >= 3 && !(marker == '`' && info.contains('`'))).then_some(((marker, len), item_indent))
}

/// The width of the line's leading whitespace.
fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The text after one leading list marker (`-`, `*`, `+`, `N.` or `N)`,
/// followed by whitespace), or `None` when `text` does not start with one.
fn strip_list_marker(text: &str) -> Option<&str> {
    let after_digits = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = if after_digits.len() < text.len() {
        after_digits.strip_prefix(['.', ')'])?
    } else {
        text.strip_prefix(['-', '*', '+'])?
    };
    rest.starts_with(char::is_whitespace)
        .then(|| rest.trim_start())
}

/// Whether `line` closes a fence opened by `len` repetitions of `marker`.
fn closes_fence(line: &str, (marker, len): (char, usize)) -> bool {
    let run = line.trim();
    run.len() >= len && run.chars().all(|c| c == marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heading_matches_at_any_level_case_insensitively() {
        // Leading whitespace before the hashes, trailing whitespace in the name.
        let text = "  ## build claims   \nbody";
        let found = section(text, "Build Claims").unwrap();
        assert_eq!(found.heading, "  ## build claims   ");
        assert_eq!(found.start, 0);
        assert!(section("#### BUILD CLAIMS\nbody", "build claims").is_some());
        assert!(section("# Build Claims\nbody", "Build Claims").is_some());
    }

    #[test]
    fn a_missing_section_or_a_text_without_headings_is_none() {
        assert_eq!(section("## Other\nbody", "Build Claims"), None);
        assert_eq!(section("just prose, no headings", "Build Claims"), None);
    }

    #[test]
    fn a_repeated_heading_picks_the_first_occurrence() {
        let text = "## Claims\nfirst\n## Claims\nsecond\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(found.start, 0);
        assert_eq!(found.end, "## Claims\nfirst\n".len());
        assert_eq!(&text[found.start..found.end], "## Claims\nfirst\n");
    }

    #[test]
    fn the_last_section_runs_to_the_end_of_the_text() {
        let text = "intro\n## Claims\nbody without a trailing newline";
        let found = section(text, "Claims").unwrap();
        assert_eq!(found.end, text.len());
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\nbody without a trailing newline"
        );
    }

    #[test]
    fn a_bare_hash_line_is_body_not_a_boundary() {
        // A heading needs a name: bare hashes are ordinary section content.
        let text = "## Claims\n#\nbody\n###   \nmore\n## Other\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\n#\nbody\n###   \nmore\n"
        );
    }

    #[test]
    fn a_matching_heading_with_an_empty_body_is_still_a_section() {
        let text = "## File Operations\n## Verification\nrun cargo test";
        let found = section(text, "File Operations").unwrap();
        assert_eq!(&text[found.start..found.end], "## File Operations\n");
    }

    #[test]
    fn the_bounds_slice_the_heading_and_body_exactly() {
        // Multi-byte characters before and inside the section prove the offsets
        // are byte offsets; blank lines are retained raw in the slice.
        let text = "intro ünïcode\n## Claims\nbody ✓ with blanks\n \n\t\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(found.start, "intro ünïcode\n".len());
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\nbody ✓ with blanks\n \n\t\n"
        );
        assert!(text.is_char_boundary(found.start));
        assert!(text.is_char_boundary(found.end));
    }

    #[test]
    fn hash_lines_inside_a_fence_are_body_not_boundaries() {
        // A backtick fence with an info string and an indented tilde fence,
        // each holding lines that would otherwise read as headings.
        let text = "## Claims\n```rust\n# comment\n#[cfg(test)]\n```\nbody\n  ~~~\n# comment\n#[cfg(test)]\n  ~~~\nmore\n## Other\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\n```rust\n# comment\n#[cfg(test)]\n```\nbody\n  ~~~\n# comment\n#[cfg(test)]\n  ~~~\nmore\n"
        );
    }

    #[test]
    fn a_heading_inside_a_fence_does_not_start_a_section() {
        // The fenced copy of the heading is skipped; the real one is found.
        let text = "```\n## Claims\n```\nintro\n## Claims\nbody";
        let found = section(text, "Claims").unwrap();
        assert_eq!(found.start, "```\n## Claims\n```\nintro\n".len());
        assert_eq!(&text[found.start..found.end], "## Claims\nbody");
    }

    #[test]
    fn a_fence_closes_only_on_a_matching_marker() {
        // A four-backtick fence stays open through a three-backtick line, a
        // tilde line and a `#` comment until four backticks close it.
        let text = "## Claims\n````\n```\n~~~~\n# comment\n````\nbody\n## Other\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\n````\n```\n~~~~\n# comment\n````\nbody\n"
        );
    }

    #[test]
    fn an_unclosed_fence_hides_no_headings() {
        // An opener with no closer is ordinary text, so the next heading
        // still ends the section.
        let text = "## Claims\nbody\n```\nstill body\n## Other\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\nbody\n```\nstill body\n"
        );

        // A line starting with inline triple-backtick code is not an opener,
        // so the heading after it still ends the section even with a bare
        // fence line later in the text.
        let text = "## Claims\n```rust``` inline\n## Other\n```\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            "## Claims\n```rust``` inline\n"
        );
    }

    #[test]
    fn a_fence_opened_on_a_list_item_line_hides_its_hash_lines() {
        // Bullet and ordered-list openers, each with `#` lines and an
        // indented closer inside the item, then a fenced block under the
        // later `## Verification` heading.
        let text = "## File Operations\n- ```sh\n  # comment\n  ```\n* ~~~\n  # comment\n\n  ~~~\n1. ```sh\n   # comment\n   ```\n## Verification\n```sh\n# comment\ncargo test\n```\n";
        let found = section(text, "File Operations").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            &text[..text.find("## Verification").unwrap()]
        );
        let found = section(text, "Verification").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            &text[text.find("## Verification").unwrap()..]
        );
    }

    #[test]
    fn a_list_item_fence_does_not_close_past_its_item() {
        // A bullet whose backticks are prose, and an inline-code bullet:
        // neither opens a fence that could pair with a later block's closer
        // and hide `## Other`.
        let text =
            "## Claims\n- ``` fences are skipped\n- ```rust``` inline\n## Other\n```sh\nx\n```\n";
        let found = section(text, "Claims").unwrap();
        assert_eq!(
            &text[found.start..found.end],
            &text[..text.find("## Other").unwrap()]
        );
    }
}
