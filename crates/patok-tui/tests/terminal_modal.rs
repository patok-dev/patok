//! T2.3, T2.4, T4.1, T13.1: the embedded terminal -- the picker's Enter opens a PTY-backed
//! modal in the project dir, keys, paste and mouse reach the child, the modal
//! spans the full width, the size follows the screen, and Ctrl+] closes it.
//! T26.1 adds the Ctrl+\ hotkey (both its kitty and legacy 0x1C forms), which
//! minimizes the window without reaching the child. An exited child keeps its screen
//! with a close hint, the running footer hints that Esc reaches the child and
//! names the minimize chord, and closing or dropping the app kills the child's whole
//! process group. T13.1 adds the minimizable window: the title row's `[ ↓ ]`
//! button hides it into a one-line `Interactive | <provider>` bar above the
//! status bar without ending the session, a left click anywhere on the line
//! (T26.2) -- the `[ ↑ ]` button included -- or `I` or the menu entry
//! restores the same session, and while minimized every
//! input goes to the main view. The children are `sh` stubs
//! on a tempdir search path, so no result depends on the host.

mod support;

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use patok_engine::Engine;
use patok_proto::{AttachRequest, ShutdownRequest, shutdown_request};
use patok_providers::mock::MockProvider;
use patok_tui::{Action, App, FrameFocus, Modal, PtyEvent, close_button_rect, terminal_area};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tempfile::TempDir;
use tokio::sync::mpsc::Receiver;

use support::{connect_retrying, draw, mouse, press, setup};

const TASKS: &str = "## Group 1\n- [ ] T1.1: scaffold the workspace\n";

struct Fixture {
    app: App,
    rx: Receiver<PtyEvent>,
    project: TempDir,
    _stubs: TempDir,
}

fn app_in(project: &str) -> App {
    App::new(
        support::snapshot(TASKS)
            .project_dir(project)
            .provider("claude")
            .build(),
        "0.1.0".into(),
    )
}

fn stub_dir(app: &mut App, name: &str, body: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(name);
    std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
    let path: OsString =
        std::env::join_paths([dir.path(), "/usr/bin".as_ref(), "/bin".as_ref()]).unwrap();
    app.interactive.search_path = Some(path);
    dir
}

/// Opens the terminal on a `claude` stub running `body`.
fn open(body: &str) -> Fixture {
    let project = tempfile::tempdir().unwrap();
    let mut app = app_in(project.path().to_str().unwrap());
    let stubs = stub_dir(&mut app, "claude", body);
    draw(&app, 100, 30);
    press(&mut app, KeyCode::Char('I'));
    press(&mut app, KeyCode::Enter);
    let rx = app.take_terminal_events().expect("the terminal opened");
    Fixture {
        app,
        rx,
        project,
        _stubs: stubs,
    }
}

async fn wait_for(app: &App, rx: &mut Receiver<PtyEvent>, pred: impl Fn(&str) -> bool) {
    loop {
        let contents = app.terminal_contents().unwrap_or_default();
        if pred(&contents) {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(_)) => {}
            _ => panic!("timed out; screen: {contents:?}"),
        }
    }
}

async fn wait_exited(app: &mut App, rx: &mut Receiver<PtyEvent>) {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(PtyEvent::Exited(status))) => {
                app.on_terminal_exited(status.exit_code());
                return;
            }
            Ok(Some(_)) => {}
            other => panic!("no exit event: {other:?}"),
        }
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn type_str(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[tokio::test]
async fn enter_opens_the_terminal_in_the_project_dir() {
    let mut f = open(r#"printf 'cwd=%s term=%s\n' "$PWD" "$TERM"; exec cat"#);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    assert!(!f.app.picker_open());
    let want = std::fs::canonicalize(f.project.path()).unwrap();
    let line = format!("cwd={} term=xterm-256color", want.display());
    wait_for(&f.app, &mut f.rx, |c| c.contains(&line)).await;
    let screen = draw(&f.app, 100, 30);
    assert!(screen.contains(&line), "{screen}");
    assert!(screen.contains(" Claude Code "), "{screen}");
}

#[tokio::test]
async fn keys_reach_the_child() {
    let mut f = open("exec cat");
    type_str(&mut f.app, "ping");
    press(&mut f.app, KeyCode::Enter);
    wait_for(&f.app, &mut f.rx, |c| c.matches("ping").count() >= 2).await;
}

#[tokio::test]
async fn ctrl_c_goes_to_the_child_not_detach() {
    let mut f = open("exec cat");
    assert_eq!(support::ctrl(&mut f.app, 'c'), Action::None);
    wait_exited(&mut f.app, &mut f.rx).await;
    assert!(f.app.terminal_exited());
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
}

#[tokio::test]
async fn ctrl_bracket_closes_and_kills_in_both_forms() {
    for ctrl_key in [
        key(KeyCode::Char(']'), KeyModifiers::CONTROL),
        key(KeyCode::Char('5'), KeyModifiers::CONTROL),
    ] {
        let mut f = open("exec cat");
        // Esc is the child's, not an exit.
        press(&mut f.app, KeyCode::Esc);
        assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
        assert_eq!(f.app.on_key(ctrl_key), Action::None);
        assert!(f.app.open_modals().is_empty());
        assert!(!f.app.terminal_open());
        let end = tokio::time::timeout(Duration::from_secs(5), async {
            while f.rx.recv().await.is_some() {}
        })
        .await;
        assert!(end.is_ok(), "the child is gone and the channel closed");
    }
}

#[tokio::test]
async fn ctrl_backslash_minimizes_without_reaching_the_child() {
    // Both forms of the chord (T26.1): `Char('\\')` + CONTROL from kitty or
    // modifyOtherKeys terminals, and the legacy byte 0x1C, which crossterm
    // reports as `Char('4')` + CONTROL.
    for chord in [
        key(KeyCode::Char('\\'), KeyModifiers::CONTROL),
        key(KeyCode::Char('4'), KeyModifiers::CONTROL),
    ] {
        let mut f = open(r#"echo "pid=$$"; exec cat"#);
        wait_for(&f.app, &mut f.rx, |c| c.contains("pid=")).await;
        let pid = printed_pid(&f.app, "pid=");
        assert!(alive(&pid));

        assert_eq!(f.app.on_key(chord), Action::None);
        assert!(f.app.open_modals().is_empty(), "the window is minimized");
        assert!(f.app.terminal_open(), "the session survives");

        // A forwarded 0x1C would SIGQUIT `cat` in its cooked tty; the chord
        // must be swallowed by the app, not written to the child.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(alive(&pid), "the chord reached the child");

        // `I` restores the same session, like the button does.
        press(&mut f.app, KeyCode::Char('I'));
        assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
        assert!(
            f.app
                .terminal_contents()
                .unwrap()
                .contains(&format!("pid={pid}")),
            "the same session comes back"
        );
        assert!(alive(&pid));
    }
}

#[tokio::test]
async fn size_follows_the_area() {
    let mut f = open("stty size; exec cat");
    let body = |w, h| {
        let inner = terminal_area(Rect::new(0, 0, w, h));
        (inner.height - 3, inner.width - 2)
    };
    let (rows, cols) = body(100, 30);
    // Before any draw the fallback size applies only without a screen; here
    // the screen was drawn first.
    let want = format!("{rows} {cols}");
    wait_for(&f.app, &mut f.rx, |c| c.contains(&want)).await;
    assert_eq!(f.app.terminal_size(), Some((rows, cols)));

    f.app.fit_terminal(Rect::new(0, 0, 80, 24));
    assert_eq!(f.app.terminal_size(), Some(body(80, 24)));
}

#[tokio::test]
async fn the_modal_spans_the_full_width() {
    // Full width, one row off the top and bottom; tiny screens get it all.
    assert_eq!(
        terminal_area(Rect::new(0, 0, 80, 24)),
        Rect::new(0, 1, 80, 22)
    );
    assert_eq!(
        terminal_area(Rect::new(0, 0, 20, 6)),
        Rect::new(0, 0, 20, 6)
    );

    let mut f = open("exec cat");
    f.app.fit_terminal(Rect::new(0, 0, 80, 24));
    // The border's inner less the footer row: 22 - 3 rows, 80 - 2 columns.
    assert_eq!(f.app.terminal_size(), Some((19, 78)));
}

#[tokio::test]
async fn mouse_is_forwarded_when_the_child_tracks_it() {
    let mut f = open(r"printf '\033[?1000h\033[?1006h'; exec cat");
    // Wait for the mode switch to be parsed, then draw to record the rects.
    tokio::time::sleep(Duration::from_millis(300)).await;
    while f.rx.try_recv().is_ok() {}
    draw(&f.app, 100, 30);
    f.app
        .on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 5));
    wait_for(&f.app, &mut f.rx, |c| c.contains("[<0;")).await;
    assert!(f.app.terminal_open());

    let close = patok_tui::close_button_rect(terminal_area(Rect::new(0, 0, 100, 30)));
    f.app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x,
        close.y,
    ));
    assert!(!f.app.terminal_open());
    assert!(f.app.open_modals().is_empty());
}

#[tokio::test]
async fn paste_reaches_the_child() {
    let mut f = open("exec cat");
    f.app.on_paste("hello");
    wait_for(&f.app, &mut f.rx, |c| c.contains("hello")).await;
}

#[tokio::test]
async fn a_failed_spawn_sets_the_status() {
    let mut app = app_in("/home/user/demo");
    let _stubs = stub_dir(&mut app, "claude", "exec cat");
    press(&mut app, KeyCode::Char('I'));
    // The program vanishes from the search path after the picker saw it, so
    // the spawn cannot resolve it.
    let empty = tempfile::tempdir().unwrap();
    app.interactive.search_path = Some(empty.path().into());
    press(&mut app, KeyCode::Enter);
    assert!(!app.terminal_open());
    assert!(app.open_modals().is_empty());
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("could not start Claude Code"),
        "{:?}",
        app.status
    );
}

#[tokio::test]
async fn a_running_child_hints_that_esc_reaches_it() {
    let f = open("exec cat");
    let screen = draw(&f.app, 100, 30);
    assert!(screen.contains("Esc goes to the session"), "{screen}");
    assert!(screen.contains("Ctrl+]"), "{screen}");
    assert!(screen.contains("Ctrl+\\"), "{screen}");
}

#[tokio::test]
async fn the_exited_child_is_flagged_in_the_footer() {
    let mut f = open("echo done");
    wait_exited(&mut f.app, &mut f.rx).await;
    let screen = draw(&f.app, 100, 30);
    assert!(!screen.contains("Esc goes to the session"), "{screen}");
    assert!(screen.contains("done"), "{screen}");
    assert!(
        screen.contains("[process exited (code 0)] — Ctrl+] to close"),
        "{screen}"
    );
}

fn ctrl_bracket() -> KeyEvent {
    key(KeyCode::Char(']'), KeyModifiers::CONTROL)
}

/// The digits following `tag` in `contents`.
fn value(contents: &str, tag: &str) -> String {
    let rest = &contents[contents.find(tag).expect("tag on screen") + tag.len()..];
    rest.chars().take_while(char::is_ascii_digit).collect()
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

async fn gone(pid: &str) -> bool {
    for _ in 0..200 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// A stub whose background `sleep` ignores HUP, so it outlives the first
/// signal and only the SIGKILL escalation reaches it.
const GROUP_STUB: &str = r#"trap '' HUP; sleep 30 & echo "leader=$$ bg=$!"; exec cat"#;

/// Waits for the stub's pid line and returns (leader, bg).
async fn group_pids(f: &mut Fixture) -> (String, String) {
    wait_for(&f.app, &mut f.rx, |c| {
        c.lines().any(|l| {
            l.starts_with("leader=")
                && l.contains(" bg=")
                && l.ends_with(|c: char| c.is_ascii_digit())
        })
    })
    .await;
    let contents = f.app.terminal_contents().unwrap();
    let line = contents.lines().find(|l| l.starts_with("leader=")).unwrap();
    (value(line, "leader="), value(line, "bg="))
}

#[tokio::test]
async fn closing_kills_the_whole_process_group() {
    let mut f = open(GROUP_STUB);
    let (leader, bg) = group_pids(&mut f).await;
    assert!(alive(&bg));
    assert_eq!(f.app.on_key(ctrl_bracket()), Action::None);
    assert!(!f.app.terminal_open());
    assert!(f.app.open_modals().is_empty());
    assert!(gone(&leader).await, "leader {leader} survived");
    assert!(gone(&bg).await, "background {bg} survived");
}

#[tokio::test]
async fn an_exited_child_keeps_its_screen_and_closing_reaps_survivors() {
    let mut f = open(r#"trap '' HUP; sleep 30 & echo "bg=$!"; echo done; exit 3"#);
    // `Exited` can arrive before the reader thread has parsed the last output,
    // so wait for the exit first (`wait_for` would swallow it) and then poll
    // the screen.
    wait_exited(&mut f.app, &mut f.rx).await;
    let mut contents = f.app.terminal_contents().unwrap_or_default();
    for _ in 0..100 {
        if contents.contains("bg=") && contents.contains("done") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        contents = f.app.terminal_contents().unwrap_or_default();
    }
    let bg = value(&contents, "bg=");
    assert!(f.app.terminal_exited());
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    assert!(alive(&bg), "the survivor outlives the leader");
    let screen = draw(&f.app, 100, 30);
    assert!(screen.contains("done"), "{screen}");
    assert!(
        screen.contains("[process exited (code 3)] — Ctrl+] to close"),
        "{screen}"
    );

    type_str(&mut f.app, "x");
    press(&mut f.app, KeyCode::Enter);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    assert!(draw(&f.app, 100, 30).contains("done"));

    f.app.on_key(ctrl_bracket());
    assert!(!f.app.terminal_open());
    assert!(f.app.open_modals().is_empty());
    assert!(gone(&bg).await, "background {bg} survived");
}

#[tokio::test]
async fn dropping_the_app_kills_the_process_group() {
    // The quit, detach and engine-stop path: `run()` closes the terminal
    // explicitly before restoring the host terminal, and dropping the app is
    // the backstop. `event_loop` needs a real tty and engine, so the drop is
    // what a test can drive.
    let mut f = open(GROUP_STUB);
    let (leader, bg) = group_pids(&mut f).await;
    assert!(alive(&bg));
    let Fixture { app, rx: _rx, .. } = f;
    drop(app);
    assert!(gone(&leader).await, "leader {leader} survived");
    assert!(gone(&bg).await, "background {bg} survived");
}

/// Minimizes the open terminal through its title-row `[ ↓ ]` button (T13.1):
/// draws so the screen rect is recorded, then clicks the seven columns
/// immediately left of the close button.
fn minimize(app: &mut App, width: u16, height: u16) {
    draw(app, width, height);
    let close = close_button_rect(terminal_area(Rect::new(0, 0, width, height)));
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x.saturating_sub(7),
        close.y,
    ));
}

/// Restores a minimized terminal through its line's `[ ↑ ]` button (T13.1):
/// draws so the button's rect is recorded, then clicks it. The line sits on
/// row `height - 2` and the button at the line's right end.
fn maximize(app: &mut App, width: u16, height: u16) {
    draw(app, width, height);
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        width.saturating_sub(6),
        height.saturating_sub(2),
    ));
}

/// The pid a stub printed after `tag=` on its own line.
fn printed_pid(app: &App, tag: &str) -> String {
    let contents = app.terminal_contents().unwrap();
    let line = contents
        .lines()
        .find(|l| l.starts_with(tag))
        .unwrap_or_else(|| panic!("no {tag} line in {contents:?}"));
    value(line, tag)
}

#[tokio::test]
async fn minimize_and_maximize_keep_the_same_session() {
    let mut f = open(r#"echo "pid=$$"; exec cat"#);
    wait_for(&f.app, &mut f.rx, |c| c.contains("pid=")).await;
    let pid = printed_pid(&f.app, "pid=");
    assert!(alive(&pid));

    minimize(&mut f.app, 100, 30);
    assert!(f.app.open_modals().is_empty(), "the window is not a modal");
    assert!(f.app.terminal_open(), "the session survives");
    assert!(alive(&pid), "the child is not killed by the minimize");

    maximize(&mut f.app, 100, 30);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    let contents = f.app.terminal_contents().unwrap();
    assert!(
        contents.contains(&format!("pid={pid}")),
        "the same session comes back: {contents:?}"
    );
    assert!(alive(&pid));
}

#[tokio::test]
async fn output_keeps_arriving_while_minimized_and_restore_resizes() {
    let mut f = open("sleep 0.3; echo late; exec cat");
    minimize(&mut f.app, 100, 30);
    // Printed after the minimize: the hidden session's output is still
    // processed.
    wait_for(&f.app, &mut f.rx, |c| c.contains("late")).await;
    assert!(f.app.open_modals().is_empty());

    draw(&f.app, 80, 24);
    maximize(&mut f.app, 80, 24);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    // Resized to the current terminal size on the restore.
    assert_eq!(f.app.terminal_size(), Some((19, 78)));
}

#[tokio::test]
async fn the_minimized_line_is_exactly_one_row_at_every_size() {
    let mut f = open("exec cat");
    minimize(&mut f.app, 100, 30);
    for height in 1..=40u16 {
        for width in [1u16, 6, 9, 20, 100] {
            for focus in [FrameFocus::Output, FrameFocus::Tasks] {
                f.app.focus = focus;
                // No panic at any size is itself the assertion for the
                // narrow widths.
                let screen = draw(&f.app, width, height);
                let rows: Vec<&str> = screen.split('\n').collect();
                assert_eq!(rows.len(), usize::from(height));
                if width != 100 {
                    continue;
                }
                let titled: Vec<usize> = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.contains("Interactive | Claude"))
                    .map(|(index, _)| index)
                    .collect();
                assert_eq!(titled.len(), 1, "h={height} {focus:?}: {screen}");
                let line_row = if height == 1 { 0 } else { height - 2 };
                assert_eq!(
                    titled[0],
                    usize::from(line_row),
                    "h={height} {focus:?}: {screen}"
                );
                let line = rows[usize::from(line_row)];
                assert!(line.contains("[ ↑ ]"), "h={height}: {line:?}");
                // The short name, never the harness name.
                assert!(!line.contains("Claude Code"), "h={height}: {line:?}");
                if height >= 3 {
                    // The rail, the line and the status bar take three rows;
                    // the two frames share what remains.
                    assert_eq!(
                        f.app.layout.output_area.get().height
                            + f.app.layout.tasks_area.get().height,
                        height - 3,
                        "h={height} {focus:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn the_unfocused_frame_collapses_from_the_height_left_beside_the_line() {
    // No session at 80x21: the frames keep the full height and the unfocused
    // one shrinks to its 7 rows.
    let mut plain = app_in("/home/user/demo");
    plain.focus = FrameFocus::Output;
    draw(&plain, 80, 21);
    assert_eq!(plain.layout.tasks_area.get().height, 7);

    // Minimized, the line takes one more row and the remaining height
    // collapses the unfocused frame to a single line.
    let mut f = open("exec cat");
    minimize(&mut f.app, 100, 30);
    f.app.focus = FrameFocus::Output;
    draw(&f.app, 80, 21);
    assert_eq!(f.app.layout.tasks_area.get().height, 1);
    assert!(f.app.open_modals().is_empty());
    assert!(f.app.terminal_open());
}

/// The message frame sits below the task list and directly above the
/// minimized session's line, which keeps its row directly above the button
/// bar (SPEC section 14, T20.1): the message takes its rows out of the
/// frames, never out of the line or the bar.
#[tokio::test]
async fn the_message_frame_sits_above_the_minimized_session_line() {
    let mut f = open("exec cat");
    minimize(&mut f.app, 100, 30);
    f.app.status = Some("A transient notice.".into());
    let screen = draw(&f.app, 100, 30);
    let area = f.app.layout.message_area.get();
    assert_ne!(area, Rect::default(), "the message frame is drawn");
    // The minimized line keeps row 28 (height - 2) and the button bar row
    // 29; the message frame ends directly above the line and starts
    // directly below the task list.
    assert_eq!(area.bottom(), 28, "{area:?}");
    assert_eq!(f.app.layout.tasks_area.get().bottom(), area.y, "{area:?}");
    assert!(screen.contains("Interactive | Claude"), "{screen}");
    assert!(screen.contains("A transient notice."), "{screen}");
    let rows: Vec<&str> = screen.split('\n').collect();
    assert!(rows[28].contains("Interactive | Claude"), "{screen}");
    assert!(rows[29].contains("[ m ] menu"), "{screen}");
}

#[tokio::test]
async fn input_goes_to_the_main_view_while_minimized() {
    let mut f = open(r"printf '\033[?1000h\033[?1006h'; exec cat");
    // Wait for the mouse-tracking mode switch to be parsed, then draw to
    // record the rects.
    tokio::time::sleep(Duration::from_millis(300)).await;
    while f.rx.try_recv().is_ok() {}
    minimize(&mut f.app, 100, 30);
    draw(&f.app, 100, 30);

    // Tab switches only between the two frames and never focuses or
    // restores the line.
    let before = f.app.focus;
    press(&mut f.app, KeyCode::Tab);
    assert_ne!(f.app.focus, before);
    press(&mut f.app, KeyCode::Tab);
    assert_eq!(f.app.focus, before);
    assert!(f.app.open_modals().is_empty());
    assert!(f.app.terminal_open());

    // Typed keys, paste, clicks and wheel steps outside the line reach the
    // main view, never the child -- even with the child tracking the mouse.
    type_str(&mut f.app, "ping");
    f.app.on_paste("pasted");
    f.app
        .on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 5));
    f.app.on_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));
    f.app.on_mouse(mouse(MouseEventKind::ScrollUp, 10, 5));
    tokio::time::sleep(Duration::from_millis(300)).await;
    while f.rx.try_recv().is_ok() {}
    let contents = f.app.terminal_contents().unwrap_or_default();
    assert!(!contents.contains("ping"), "{contents:?}");
    assert!(!contents.contains("pasted"), "{contents:?}");
    assert!(!contents.contains("[<"), "{contents:?}");
    assert!(f.app.terminal_open());

    // The other dialogs open and work as usual over the minimized line.
    press(&mut f.app, KeyCode::Char('m'));
    assert!(f.app.menu_open());
    press(&mut f.app, KeyCode::Esc);
    assert!(!f.app.menu_open());
    assert!(f.app.open_modals().is_empty());
    assert!(f.app.terminal_open());

    // Other mouse events on the line change nothing (T26.2): a right-button
    // press and a wheel step leave the window minimized and the focus
    // unchanged -- only a left press restores, as the next test shows.
    let focus = f.app.focus;
    f.app
        .on_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 10, 28));
    f.app.on_mouse(mouse(MouseEventKind::ScrollDown, 10, 28));
    assert_eq!(f.app.focus, focus);
    assert!(f.app.open_modals().is_empty());
    assert!(f.app.terminal_open());
}

/// T26.2: a left press anywhere on the minimized line restores the session,
/// not only on its `[ ↑ ]` button -- while presses on the rows directly
/// above and below the line do not.
#[tokio::test]
async fn a_click_anywhere_on_the_minimized_line_restores() {
    let mut f = open("exec cat");
    // Row 28 is the minimized line on a 100x30 screen; every column of it,
    // the `[ ↑ ]` button's included, restores the same session.
    for column in [0u16, 10, 50, 99] {
        minimize(&mut f.app, 100, 30);
        draw(&f.app, 100, 30);
        f.app
            .on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, 28));
        assert_eq!(
            f.app.open_modals(),
            vec![Modal::Terminal],
            "a press at column {column} restores"
        );
    }

    // The rows directly above and below the line do not restore it. Row 27
    // is the Tasks frame's bottom border and row 29 the status bar, where
    // column 10 sits left of every chip, so both presses hit nothing.
    minimize(&mut f.app, 100, 30);
    draw(&f.app, 100, 30);
    for (column, row) in [(10u16, 27u16), (10, 29)] {
        f.app
            .on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
        assert!(
            !f.app.open_modals().contains(&Modal::Terminal),
            "a press on row {row} does not restore"
        );
        assert!(f.app.terminal_open(), "the session survives row {row}");
    }
}

#[tokio::test]
async fn reopening_interactive_restores_the_minimized_session() {
    let mut f = open(r#"echo "pid=$$"; exec cat"#);
    wait_for(&f.app, &mut f.rx, |c| c.contains("pid=")).await;
    let pid = printed_pid(&f.app, "pid=");

    // The I key.
    minimize(&mut f.app, 100, 30);
    press(&mut f.app, KeyCode::Char('I'));
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    assert!(!f.app.picker_open(), "no second picker");
    assert!(
        f.app
            .terminal_contents()
            .unwrap()
            .contains(&format!("pid={pid}")),
        "the same session"
    );
    assert!(
        f.app.take_terminal_events().is_none(),
        "no second session was spawned"
    );

    // The m menu's Interactive entry.
    minimize(&mut f.app, 100, 30);
    press(&mut f.app, KeyCode::Char('m'));
    press(&mut f.app, KeyCode::Enter);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    assert!(!f.app.picker_open(), "no second picker");
    assert!(
        f.app
            .terminal_contents()
            .unwrap()
            .contains(&format!("pid={pid}")),
        "the same session"
    );
    assert!(
        f.app.take_terminal_events().is_none(),
        "no second session was spawned"
    );
    assert!(alive(&pid));
}

#[tokio::test]
async fn a_child_that_exits_while_minimized_keeps_its_final_screen() {
    let mut f = open("sleep 0.3; echo done; exit 3");
    minimize(&mut f.app, 100, 30);
    wait_exited(&mut f.app, &mut f.rx).await;
    // `Exited` can arrive before the reader thread has parsed the last
    // output, so poll the screen like the existing exited-child test does.
    let mut contents = f.app.terminal_contents().unwrap_or_default();
    for _ in 0..100 {
        if contents.contains("done") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        contents = f.app.terminal_contents().unwrap_or_default();
    }
    assert!(contents.contains("done"), "{contents:?}");
    assert!(f.app.terminal_exited());
    assert!(f.app.open_modals().is_empty());

    maximize(&mut f.app, 100, 30);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    let screen = draw(&f.app, 100, 30);
    assert!(screen.contains("done"), "{screen}");
    assert!(
        screen.contains("[process exited (code 3)] — Ctrl+] to close"),
        "{screen}"
    );
}

#[tokio::test]
async fn the_close_paths_still_end_the_session() {
    // Ctrl+] in the maximized window, as before.
    let mut f = open("exec cat");
    minimize(&mut f.app, 100, 30);
    maximize(&mut f.app, 100, 30);
    assert_eq!(f.app.on_key(ctrl_bracket()), Action::None);
    assert!(!f.app.terminal_open());
    assert!(f.app.open_modals().is_empty());

    // The close button in the maximized window, as before.
    let mut f = open("exec cat");
    minimize(&mut f.app, 100, 30);
    maximize(&mut f.app, 100, 30);
    draw(&f.app, 100, 30);
    let close = close_button_rect(terminal_area(Rect::new(0, 0, 100, 30)));
    f.app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x,
        close.y,
    ));
    assert!(!f.app.terminal_open());
    assert!(f.app.open_modals().is_empty());

    // Ctrl+C while minimized detaches, exactly as from the main view; the
    // driver ends the child, not the key handler.
    let mut f = open("exec cat");
    minimize(&mut f.app, 100, 30);
    assert_eq!(support::ctrl(&mut f.app, 'c'), Action::Detach);
    assert!(f.app.terminal_open());
    assert!(f.app.open_modals().is_empty());
}

#[tokio::test]
async fn dropping_the_app_with_a_minimized_session_kills_the_process_group() {
    let mut f = open(GROUP_STUB);
    let (leader, bg) = group_pids(&mut f).await;
    minimize(&mut f.app, 100, 30);
    assert!(alive(&bg));
    assert!(f.app.open_modals().is_empty());
    let Fixture { app, rx: _rx, .. } = f;
    drop(app);
    assert!(gone(&leader).await, "leader {leader} survived");
    assert!(gone(&bg).await, "background {bg} survived");
}

#[tokio::test]
async fn the_title_row_shows_both_buttons_on_a_narrow_terminal() {
    let mut f = open("exec cat");
    f.app.fit_terminal(Rect::new(0, 0, 30, 20));
    let screen = draw(&f.app, 30, 20);
    let title_row = screen.split('\n').nth(1).expect("the title row");
    assert!(title_row.contains("[ ↓ ]"), "{title_row:?}");
    assert!(title_row.contains("[ x ]"), "{title_row:?}");
}

#[tokio::test]
async fn the_title_row_and_the_minimized_line_render_their_buttons() {
    let mut f = open("exec cat");
    // The maximized window's title row: the harness name between the
    // minimize and close buttons. Only the row is snapshotted, so temp paths
    // and timers stay out.
    let screen = draw(&f.app, 100, 30);
    let title_row = screen
        .split('\n')
        .nth(1)
        .expect("the title row")
        .to_string();
    insta::assert_snapshot!("the_maximized_title_row", title_row);

    // The minimized line: the short-named title and the maximize button.
    minimize(&mut f.app, 100, 30);
    let screen = draw(&f.app, 100, 30);
    let line = screen
        .split('\n')
        .nth(28)
        .expect("the minimized line row")
        .to_string();
    insta::assert_snapshot!("the_minimized_line", line);
}

/// Restarts the engine the way the `r` key does (R13.2): sets the version
/// mismatch the key needs, presses it on the main view (the session is
/// minimized, so the key reaches it), and runs `patok_tui::restart` against a
/// real engine over its socket, with a spawner that waits for the old engine
/// to exit and starts a fresh one. The new engine is stopped again before the
/// helper returns; the session under test is independent of both engines.
async fn restart_engine(app: &mut App) {
    use futures::FutureExt;

    let setup = setup();
    std::fs::write(setup.config.project_dir.join("TASKS.md"), TASKS).unwrap();
    let socket = setup.config.socket_path();
    let first = Engine::new(setup.config.clone(), Arc::new(MockProvider::new(vec![])));
    let old_server = tokio::spawn(patok_engine::serve(first));

    let mut client = connect_retrying(&socket).await;
    let mut updates = client
        .attach(AttachRequest::default())
        .await
        .unwrap()
        .into_inner();
    // The first message is the engine info; the app under test already
    // exists, so the message is only drained here.
    updates.message().await.unwrap().unwrap();

    // The mismatch that offers the restart, and the key that reaches the main
    // view while the session is minimized.
    app.check_version("0.0.0-older-shell");
    assert!(app.version_mismatch);
    assert_eq!(press(app, KeyCode::Char('r')), Action::Restart);

    // The spawner waits for the old engine to exit, then starts a fresh one.
    let old_server = Arc::new(std::sync::Mutex::new(Some(old_server)));
    let new_server = Arc::new(std::sync::Mutex::new(None));
    let spawn: patok_tui::Spawner = {
        let (old_server, new_server) = (old_server.clone(), new_server.clone());
        let config = setup.config.clone();
        let socket = socket.clone();
        Arc::new(move || {
            let (old_server, new_server) = (old_server.clone(), new_server.clone());
            let config = config.clone();
            let socket = socket.clone();
            async move {
                let old = old_server.lock().unwrap().take().unwrap();
                old.await.unwrap().unwrap();
                let engine = Engine::new(config, Arc::new(MockProvider::new(vec![])));
                *new_server.lock().unwrap() = Some(tokio::spawn(patok_engine::serve(engine)));
                Ok(connect_retrying(&socket).await)
            }
            .boxed()
        })
    };

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    tokio::time::timeout(
        Duration::from_secs(20),
        patok_tui::restart(&mut terminal, app, &mut client, &mut updates, &spawn),
    )
    .await
    .expect("restart finishes")
    .unwrap();

    assert!(!app.version_mismatch);
    assert_eq!(app.status.as_deref(), Some("Engine restarted."));

    // Stop the new engine and await its server; the Setup stays alive until
    // this is done.
    let mut progress = client
        .shutdown(ShutdownRequest {
            scope: shutdown_request::Scope::Now as i32,
        })
        .await
        .unwrap()
        .into_inner();
    while progress.message().await.unwrap().is_some() {}
    let new = new_server.lock().unwrap().take().unwrap();
    tokio::time::timeout(Duration::from_secs(10), new)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn an_engine_restart_keeps_the_minimized_session_running() {
    let mut f = open(GROUP_STUB);
    let (leader, bg) = group_pids(&mut f).await;
    minimize(&mut f.app, 100, 30);
    restart_engine(&mut f.app).await;

    // The session moved into the fresh app: still open, still minimized, and
    // neither the leader nor the background child was killed.
    assert!(f.app.terminal_open());
    assert!(f.app.open_modals().is_empty(), "still minimized");
    assert!(alive(&leader), "leader {leader} survived the restart");
    assert!(alive(&bg), "background {bg} survived the restart");
    assert!(
        f.app.take_terminal_events().is_none(),
        "no new session was spawned; the original receiver stays in use"
    );

    // Input still reaches the same child and its output still arrives on the
    // original receiver.
    maximize(&mut f.app, 100, 30);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    type_str(&mut f.app, "ping");
    press(&mut f.app, KeyCode::Enter);
    wait_for(&f.app, &mut f.rx, |c| c.contains("ping")).await;

    // The close path still ends the session.
    f.app.on_key(ctrl_bracket());
    assert!(gone(&leader).await, "leader {leader} survived");
    assert!(gone(&bg).await, "background {bg} survived");
}

#[tokio::test]
async fn an_engine_restart_keeps_an_exited_sessions_final_screen() {
    let mut f = open("echo done; exit 3");
    minimize(&mut f.app, 100, 30);
    wait_exited(&mut f.app, &mut f.rx).await;
    // `Exited` can arrive before the reader thread has parsed the last
    // output, so poll the screen like the existing exited-child test does.
    let mut contents = f.app.terminal_contents().unwrap_or_default();
    for _ in 0..100 {
        if contents.contains("done") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        contents = f.app.terminal_contents().unwrap_or_default();
    }
    assert!(contents.contains("done"), "{contents:?}");

    restart_engine(&mut f.app).await;

    // The final screen moved into the fresh app, still minimized.
    assert!(f.app.terminal_exited());
    assert!(f.app.open_modals().is_empty(), "still minimized");

    maximize(&mut f.app, 100, 30);
    assert_eq!(f.app.open_modals(), vec![Modal::Terminal]);
    let screen = draw(&f.app, 100, 30);
    assert!(screen.contains("done"), "{screen}");
    assert!(
        screen.contains("[process exited (code 3)] — Ctrl+] to close"),
        "{screen}"
    );
}
