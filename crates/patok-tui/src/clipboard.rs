//! The clipboard write behind a completed mouse drag selection over the
//! agent output (T23.1): an OSC 52 sequence straight to the terminal, plus
//! the first available helper tool (`wl-copy`, `xclip`, `xsel`, `pbcopy`)
//! fed through a pipe. Both routes are best-effort: a terminal without
//! OSC 52 and a machine without any helper still leave the UI running, and
//! the helper chain runs on a spawned task so a hung tool never blocks the
//! event loop or delays the runtime's shutdown.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// How long one helper tool may take before the chain moves on.
const HELPER_TIMEOUT: Duration = Duration::from_secs(2);

/// An OSC 52 clipboard write: `\x1b]52;c;<base64>\x07` sets the terminal's
/// clipboard (the `c` selection) to the base64 payload. Terminals that do
/// not know OSC 52 ignore the sequence; tmux needs `set-clipboard on` to
/// forward it.
pub(crate) struct Osc52<'a>(pub &'a str);

impl crossterm::Command for Osc52<'_> {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        write!(f, "\x1b]52;c;{}\x07", STANDARD.encode(self.0))
    }

    // The ANSI path needs no WinAPI work; modern Windows terminals read OSC 52.
    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The clipboard helper tools in try order, each with its arguments.
const CANDIDATES: &[&[&str]] = &[
    &["wl-copy"],
    &["xclip", "-selection", "clipboard"],
    &["xsel", "--clipboard", "--input"],
    &["pbcopy"],
];

/// Pipes `text` to the first candidate that exits successfully; every spawn
/// failure, write failure, non-zero exit and timeout is ignored and the chain
/// moves on, so a machine with no helper completes silently. Each attempt
/// runs under [`HELPER_TIMEOUT`] with `kill_on_drop`, so a hung tool is
/// killed when the timeout drops its future.
async fn pipe_to_first(candidates: &[&[&str]], text: &str) {
    for candidate in candidates {
        let Some((program, args)) = candidate.split_first() else {
            continue;
        };
        let Ok(mut child) = tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            continue;
        };
        let attempt = async {
            use tokio::io::AsyncWriteExt;
            let Some(mut stdin) = child.stdin.take() else {
                return false;
            };
            if stdin.write_all(text.as_bytes()).await.is_err() {
                return false;
            }
            // Close the pipe so the tool sees the end of the text.
            drop(stdin);
            matches!(child.wait().await, Ok(status) if status.success())
        };
        if matches!(
            tokio::time::timeout(HELPER_TIMEOUT, attempt).await,
            Ok(true)
        ) {
            return;
        }
    }
}

/// Copies `text` to the clipboard: the OSC 52 sequence goes to the terminal
/// at once (its result is ignored -- a terminal that rejects it changes
/// nothing), and the helper chain runs on a spawned task so neither route
/// blocks the UI.
pub(crate) fn copy(text: String) {
    let _ = crossterm::execute!(std::io::stdout(), Osc52(&text));
    tokio::spawn(async move {
        pipe_to_first(CANDIDATES, &text).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::Command;

    fn written(command: &Osc52) -> String {
        let mut out = String::new();
        command.write_ansi(&mut out).unwrap();
        out
    }

    #[test]
    fn osc52_writes_the_base64_payload() {
        assert_eq!(written(&Osc52("hello")), "\x1b]52;c;aGVsbG8=\x07");
    }

    #[test]
    fn osc52_encodes_non_ascii_and_multi_line_text() {
        assert_eq!(
            written(&Osc52("héllo\nwörld")),
            "\x1b]52;c;aMOpbGxvCnfDtnJsZA==\x07"
        );
    }

    #[tokio::test]
    async fn pipe_to_first_skips_missing_and_failing_tools() {
        // A missing program, then `false` (exits non-zero), then `cat`
        // (exits successfully): the chain completes without error.
        let candidates: &[&[&str]] = &[&["patok-no-such-helper"], &["false"], &["cat"]];
        tokio::time::timeout(Duration::from_secs(10), pipe_to_first(candidates, "hello"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn pipe_to_first_completes_when_every_tool_is_missing() {
        let candidates: &[&[&str]] = &[&["patok-no-such-helper-a"], &["patok-no-such-helper-b"]];
        tokio::time::timeout(Duration::from_secs(10), pipe_to_first(candidates, "hello"))
            .await
            .unwrap();
    }
}
