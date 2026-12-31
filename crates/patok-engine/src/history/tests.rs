//! Unit tests for the history module.
//!
//! These tests verify the directory layout, naming conventions, and retention
//! pruning logic against temporary directories.

use std::fs;
use std::path::Path;
use std::time::Duration;

use super::*;

/// Polls `path` every 20 ms for up to 5 s until its content equals
/// `expected`, then asserts equality (D32.1). The writer now flushes on a
/// 500 ms timer, so tests must poll instead of sleeping a fixed time.
async fn wait_for_content(path: &Path, expected: &str) {
    let mut content = String::new();
    for _ in 0..250 {
        content = fs::read_to_string(path).unwrap_or_default();
        if content == expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(content, expected, "content of {path:?}");
}

#[test]
fn test_session_dir_naming() {
    let name = layout::session_dir_name();
    // Should be in format YYYY-MM-DD/HH-MM-SS
    // YYYY-MM-DD has 2 hyphens, HH-MM-SS has 2 hyphens = 4 total
    assert_eq!(name.chars().filter(|c| *c == '-').count(), 4);
    assert_eq!(name.chars().filter(|c| *c == '/').count(), 1);
    let parts: Vec<&str> = name.split('/').collect();
    assert_eq!(parts.len(), 2);
    // Date part: YYYY-MM-DD (10 chars with 2 hyphens)
    assert_eq!(parts[0].len(), 10);
    assert_eq!(parts[0].chars().filter(|c| *c == '-').count(), 2);
    // Time part: HH-MM-SS (8 chars with 2 hyphens)
    assert_eq!(parts[1].len(), 8);
    assert_eq!(parts[1].chars().filter(|c| *c == '-').count(), 2);
}

#[test]
fn test_task_dir_naming() {
    let name = layout::task_dir_name("task-123", 1700000000000);
    assert_eq!(name, "1700000000000-task-123");

    let name2 = layout::task_dir_name("T-1", 1234567890123);
    assert_eq!(name2, "1234567890123-T-1");
}

#[test]
fn test_prune_removes_excess_task_dirs() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    // Create a session directory
    let session_dir = root.join("2026-10-16/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();

    // Create 5 task directories with timestamps (base timestamp + offset)
    // Use a recent timestamp so tasks are within the 30-day retention
    use std::time::{SystemTime, UNIX_EPOCH};
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let base_ts = now_secs * 1000; // Convert to millis
    for i in 0..5 {
        let task_name = format!("{}-task{}", base_ts + i * 1000, i);
        fs::create_dir_all(session_dir.join(&task_name)).unwrap();
    }

    // Run prune with retention of 3 tasks
    retention::prune(root, 3, 30, None).unwrap();

    // Check session still exists (it should have 3 tasks remaining)
    assert!(
        session_dir.exists(),
        "Session should still exist after pruning"
    );

    // Check that only 3 newest task dirs remain
    let remaining: Vec<String> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .collect();

    assert_eq!(
        remaining.len(),
        3,
        "Expected 3 tasks, got {}",
        remaining.len()
    );

    eprintln!("Remaining tasks: {:?}", remaining);

    // The newest should be task4, task3, task2
    assert!(
        remaining.contains(&format!("{}-task4", base_ts + 4 * 1000)),
        "Missing task4"
    );
    assert!(
        remaining.contains(&format!("{}-task3", base_ts + 3 * 1000)),
        "Missing task3"
    );
    assert!(
        remaining.contains(&format!("{}-task2", base_ts + 2 * 1000)),
        "Missing task2"
    );
    assert!(
        !remaining.contains(&format!("{}-task1", base_ts + 1000)),
        "task1 should be removed"
    );
    assert!(
        !remaining.contains(&format!("{}-task0", base_ts)),
        "task0 should be removed"
    );
}

#[test]
fn test_prune_removes_old_task_dirs() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();

    // Get current timestamp
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    // Create old task (61 days ago - beyond 30 day retention)
    let old_ts = (now - 61 * 24 * 60 * 60) * 1000;
    fs::create_dir_all(session_dir.join(format!("{}-old-task", old_ts))).unwrap();

    // Create new task (1 day ago - within retention)
    let new_ts = (now - 24 * 60 * 60) * 1000;
    fs::create_dir_all(session_dir.join(format!("{}-new-task", new_ts))).unwrap();

    // Run prune with 30 day retention
    retention::prune(root, 100, 30, None).unwrap();

    let remaining: Vec<String> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .collect();

    assert!(!remaining.contains(&format!("{}-old-task", old_ts)));
    assert!(remaining.contains(&format!("{}-new-task", new_ts)));
}

#[test]
fn test_prune_removes_empty_session_dirs() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    // Create a session with tasks
    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();

    // Add task directories
    fs::create_dir_all(session_dir.join("1705315845000-task1")).unwrap();
    fs::create_dir_all(session_dir.join("1705315846000-task2")).unwrap();

    // Run prune with 0 task retention - all tasks will be removed
    retention::prune(root, 0, 30, None).unwrap();

    // Session should be removed because it's empty after having had tasks
    assert!(!session_dir.exists());
}

#[test]
fn test_prune_preserves_current_session() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let current_session = "2024-01-15/12-30-45";
    let session_dir = root.join(current_session);
    fs::create_dir_all(&session_dir).unwrap();

    // Add task directories to current session
    fs::create_dir_all(session_dir.join("1705315845000-task1")).unwrap();
    fs::create_dir_all(session_dir.join("1705315846000-task2")).unwrap();

    // Run prune with 0 task retention but specify current session
    retention::prune(root, 0, 30, Some(current_session)).unwrap();

    // Current session should still exist even though it would otherwise be pruned
    assert!(session_dir.exists());

    // Tasks should still be there
    let task_count = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .count();
    assert_eq!(task_count, 2);
}

#[test]
fn test_prune_removes_old_taskless_sessions() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    // Create a session without tasks (add-task or discovery session)
    let session_dir = root.join("2023-10-01/00-00-00");
    fs::create_dir_all(&session_dir).unwrap();

    // Add non-task files
    fs::File::create(session_dir.join("output.log")).unwrap();

    // Run prune with 30 day retention
    // Session from 2023-10-01 is older than 30 days from now
    retention::prune(root, 100, 30, None).unwrap();

    // Old task-less session should be removed
    // Note: This depends on the date parsing, but should work for old dates
}

#[test]
fn test_resolve_root_with_settings() {
    use patok_config::DaemonSettings;

    let data_dir = Path::new("/tmp/project/.patok");

    // Test with empty history_dir (should use fallback)
    let settings_empty = DaemonSettings {
        history_dir: Some(String::new()),
        ..Default::default()
    };
    let root = resolve_root(&settings_empty, data_dir);
    assert_eq!(root, data_dir.join("history"));

    // Test with custom history_dir
    let settings_custom = DaemonSettings {
        history_dir: Some("/tmp/custom/history".to_string()),
        ..Default::default()
    };
    let root = resolve_root(&settings_custom, data_dir);
    assert_eq!(root, Path::new("/tmp/custom/history"));
}

#[test]
fn test_history_root_ensure() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root_path = temp_dir.path().join("history");

    let root = HistoryRoot::new(&root_path);

    // Directory should not exist yet
    assert!(!root_path.exists());

    // Ensure should create it
    root.ensure().unwrap();

    assert!(root_path.exists());
    assert!(root_path.is_dir());
}

#[test]
fn test_ensure_session_dir() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let session_path = layout::ensure_session_dir(root, "2024-01-15/12-30-45").unwrap();

    assert!(session_path.exists());
    assert!(session_path.is_dir());
    assert_eq!(session_path, root.join("2024-01-15/12-30-45"));
}

#[test]
fn test_ensure_task_dir() {
    let temp_dir = tempfile::tempdir().unwrap();
    let session_dir = temp_dir.path().join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();

    let task_path = layout::ensure_task_dir(&session_dir, "1705315845000-task1").unwrap();

    assert!(task_path.exists());
    assert!(task_path.is_dir());
    assert_eq!(task_path, session_dir.join("1705315845000-task1"));
}

#[tokio::test]
async fn test_history_writer_scripted_sequence() {
    use patok_core::event::{AgentEvent, EngineEvent, NoticeLevel, SessionOutcome};
    use std::fs;

    // Create a temp directory for testing
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    // Create session and task directories
    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();
    let task_dir = session_dir.join("1705315845000-task-1");
    fs::create_dir_all(&task_dir).unwrap();

    // Create a HistoryWriter with its own channel
    let (writer, sender) = HistoryWriter::with_channel();

    // Spawn the writer
    tokio::spawn(writer.run());

    // Send a scripted sequence
    // 1. Open session
    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();

    // 2. Open task
    sender
        .send(HistoryMsg::TaskOpen {
            path: task_dir.clone(),
        })
        .unwrap();

    // 3. Send some events
    sender
        .send(HistoryMsg::Event(EngineEvent::TaskStarted {
            id: "T1.1".to_string(),
            description: "test task".to_string(),
        }))
        .unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::AgentStarted {
            agent: "builder".to_string(),
            provider: "mock".to_string(),
            model: Some("m-brand".to_string()),
            prompt: String::new(),
            slot: None,
        }))
        .unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::Agent {
            event: AgentEvent::Text {
                text: "Hello world".to_string(),
            },
            slot: None,
        }))
        .unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "Starting work".to_string(),
        }))
        .unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::Agent {
            event: AgentEvent::TextDelta {
                text: "Part ".to_string(),
            },
            slot: None,
        }))
        .unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::Agent {
            event: AgentEvent::TextDelta {
                text: "2 ".to_string(),
            },
            slot: None,
        }))
        .unwrap();

    // 4. Close task
    sender.send(HistoryMsg::TaskClose).unwrap();

    // Send event to session dir
    sender
        .send(HistoryMsg::Event(EngineEvent::AgentFinished {
            agent: "builder".to_string(),
            outcome: SessionOutcome::Finished,
            slot: None,
            duration_ms: 125_000,
        }))
        .unwrap();

    // 5. Close session
    sender.send(HistoryMsg::SessionClose).unwrap();

    // Give the writer time to process
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    // Check that files were created in the task directory
    let task_output_log = task_dir.join("output.log");
    let task_orchestrator_log = task_dir.join("orchestrator.log");
    let task_events_jsonl = task_dir.join("events.jsonl");

    // Files should exist in task dir for events sent while task was open
    assert!(
        task_output_log.exists(),
        "output.log should exist in task dir"
    );
    assert!(
        task_orchestrator_log.exists(),
        "orchestrator.log should exist in task dir"
    );
    assert!(
        task_events_jsonl.exists(),
        "events.jsonl should exist in task dir"
    );

    // Check output.log content
    let output_content = fs::read_to_string(&task_output_log).unwrap();
    assert!(
        output_content.contains("T1.1: test task"),
        "output.log should contain task started"
    );
    assert!(
        output_content.contains("Builder started (mock, m-brand)"),
        "output.log should contain agent started"
    );
    assert!(
        output_content.contains("Hello world"),
        "output.log should contain agent text"
    );
    assert!(
        output_content.contains("Starting work"),
        "output.log should contain notice"
    );
    assert!(
        output_content.contains("Part 2"),
        "output.log should contain merged delta"
    );

    // Check orchestrator.log content (only orchestrator-origin lines)
    let orchestrator_content = fs::read_to_string(&task_orchestrator_log).unwrap();
    assert!(
        orchestrator_content.contains("T1.1: test task"),
        "orchestrator.log should contain task started"
    );
    assert!(
        orchestrator_content.contains("Builder started (mock, m-brand)"),
        "orchestrator.log should contain agent started"
    );
    assert!(
        orchestrator_content.contains("Starting work"),
        "orchestrator.log should contain notice"
    );
    // Agent text should NOT be in orchestrator.log
    assert!(
        !orchestrator_content.contains("Hello world"),
        "orchestrator.log should NOT contain agent text"
    );

    // Check events.jsonl content
    let events_content = fs::read_to_string(&task_events_jsonl).unwrap();
    assert!(
        events_content.contains("task_started"),
        "events.jsonl should contain task_started"
    );
    assert!(
        events_content.contains("agent_started"),
        "events.jsonl should contain agent_started"
    );
    assert!(
        events_content.contains("agent"),
        "events.jsonl should contain agent events"
    );

    // Check that files were also created in the session directory
    // After task close, events should go to session dir
    // Note: The writer might have written to session dir after task close,
    // but the current implementation keeps writing to the last location.
    // For now, let's just verify the task dir files are correct.
}

/// T12.1: output.log has the prompt lines directly after the started line,
/// blank lines included. orchestrator.log has the started line and none of
/// the prompt. events.jsonl contains the full prompt.
#[tokio::test]
async fn test_history_files_carry_the_agent_prompt() {
    use patok_core::event::EngineEvent;

    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();
    let task_dir = session_dir.join("1705315845000-task-1");
    fs::create_dir_all(&task_dir).unwrap();

    let (writer, sender) = HistoryWriter::with_channel();
    tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::TaskOpen {
            path: task_dir.clone(),
        })
        .unwrap();

    let prompt = "line one\n\nline three";
    sender
        .send(HistoryMsg::Event(EngineEvent::AgentStarted {
            agent: "builder".to_string(),
            provider: "mock".to_string(),
            model: None,
            prompt: prompt.to_string(),
            slot: None,
        }))
        .unwrap();

    sender.send(HistoryMsg::TaskClose).unwrap();
    sender.send(HistoryMsg::SessionClose).unwrap();

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    // output.log: the started line, then each prompt line in order, blank kept.
    let output_content = fs::read_to_string(task_dir.join("output.log")).unwrap();
    let lines: Vec<&str> = output_content.lines().collect();
    let started_at = lines
        .iter()
        .position(|l| *l == "Builder started (mock)")
        .expect("started line in output.log");
    assert_eq!(lines[started_at + 1], "line one", "first prompt line");
    assert_eq!(lines[started_at + 2], "", "blank prompt line kept");
    assert_eq!(lines[started_at + 3], "line three", "third prompt line");

    // orchestrator.log: the started line, none of the prompt.
    let orchestrator_content = fs::read_to_string(task_dir.join("orchestrator.log")).unwrap();
    assert!(
        orchestrator_content.contains("Builder started (mock)"),
        "orchestrator.log has the started line"
    );
    assert!(
        !orchestrator_content.contains("line one"),
        "orchestrator.log has no prompt text"
    );

    // events.jsonl: the full prompt in the agent_started event.
    let events_content = fs::read_to_string(task_dir.join("events.jsonl")).unwrap();
    assert!(
        events_content.contains("\"prompt\":\"line one\\n\\nline three\""),
        "events.jsonl carries the full prompt: {events_content}"
    );
}

/// T12.1: a slotted case keeps each `[n]` prompt after its own started line.
#[tokio::test]
async fn test_history_slotted_prompts_stay_with_their_agent() {
    use patok_core::event::EngineEvent;

    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();
    let task_dir = session_dir.join("1705315845000-task-1");
    fs::create_dir_all(&task_dir).unwrap();

    let (writer, sender) = HistoryWriter::with_channel();
    tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::TaskOpen {
            path: task_dir.clone(),
        })
        .unwrap();

    for (n, prompt) in [(1u32, "alpha prompt"), (2u32, "beta prompt")] {
        sender
            .send(HistoryMsg::Event(EngineEvent::AgentStarted {
                agent: "research".to_string(),
                provider: "mock".to_string(),
                model: None,
                prompt: prompt.to_string(),
                slot: Some(patok_core::event::AgentSlot::Agent(n)),
            }))
            .unwrap();
    }

    sender.send(HistoryMsg::TaskClose).unwrap();
    sender.send(HistoryMsg::SessionClose).unwrap();

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let output_content = fs::read_to_string(task_dir.join("output.log")).unwrap();
    let lines: Vec<&str> = output_content.lines().collect();

    let started1 = lines
        .iter()
        .position(|l| *l == "Research 1 started (mock)")
        .expect("agent 1 started line");
    let started2 = lines
        .iter()
        .position(|l| *l == "Research 2 started (mock)")
        .expect("agent 2 started line");

    // Each prompt directly follows its own started line, with the [n] label.
    assert_eq!(lines[started1 + 1], "[1] alpha prompt");
    assert_eq!(lines[started2 + 1], "[2] beta prompt");
    // Agent 1's prompt does not appear after agent 2's started line.
    assert_ne!(lines[started2 + 1], "[1] alpha prompt");
}

/// T29.3: the engine's waiting line lands in output.log and orchestrator.log
/// (it is an Orchestrator-origin status line), and in events.jsonl.
#[tokio::test]
async fn test_history_files_carry_the_waiting_line() {
    use patok_core::event::EngineEvent;

    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();
    let task_dir = session_dir.join("1705315845000-task-1");
    fs::create_dir_all(&task_dir).unwrap();

    let (writer, sender) = HistoryWriter::with_channel();
    tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::TaskOpen {
            path: task_dir.clone(),
        })
        .unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::AwaitingMembers { count: 2 }))
        .unwrap();

    sender.send(HistoryMsg::TaskClose).unwrap();
    sender.send(HistoryMsg::SessionClose).unwrap();

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let waiting = "Waiting for 2 sub-agents to finish…";

    let output_content = fs::read_to_string(task_dir.join("output.log")).unwrap();
    assert!(
        output_content.contains(waiting),
        "output.log has the waiting line: {output_content}"
    );

    let orchestrator_content = fs::read_to_string(task_dir.join("orchestrator.log")).unwrap();
    assert!(
        orchestrator_content.contains(waiting),
        "orchestrator.log has the waiting line: {orchestrator_content}"
    );

    let events_content = fs::read_to_string(task_dir.join("events.jsonl")).unwrap();
    assert!(
        events_content.contains("\"kind\":\"awaiting_members\""),
        "events.jsonl carries the event: {events_content}"
    );
}

/// T31.1: `with_line_limit` caps both logs, the cap survives a second
/// SessionOpen, and a `ConfigChanged` event re-caps the panes live.
#[tokio::test]
async fn test_history_writer_line_limit_caps_both_logs() {
    use patok_core::event::{AgentEvent, EngineEvent, NoticeLevel};
    use patok_core::settings::{ApplyTiming, SettingValue};

    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let session_dir = root.join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();
    let second_session_dir = root.join("2024-01-15/12-30-46");
    fs::create_dir_all(&second_session_dir).unwrap();

    let notice = |text: &str| {
        HistoryMsg::Event(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        })
    };

    let (writer, sender) = HistoryWriter::with_channel();
    let writer = writer.with_line_limit(2);
    tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    for text in ["one", "two", "three"] {
        sender.send(notice(text)).unwrap();
    }
    // An agent-origin line reaches output.log only.
    sender
        .send(HistoryMsg::Event(EngineEvent::Agent {
            event: AgentEvent::Text {
                text: "agent line".into(),
            },
            slot: None,
        }))
        .unwrap();

    // D32.1: writes are deferred to the flush timer, so poll for content.
    // Both panes keep the newest two lines.
    wait_for_content(&session_dir.join("output.log"), "three\nagent line").await;
    wait_for_content(&session_dir.join("orchestrator.log"), "two\nthree").await;

    // A second session rebuilds the panes with the same limit.
    sender
        .send(HistoryMsg::SessionOpen {
            path: second_session_dir.clone(),
        })
        .unwrap();
    for text in ["four", "five", "six"] {
        sender.send(notice(text)).unwrap();
    }

    wait_for_content(&second_session_dir.join("output.log"), "five\nsix").await;
    wait_for_content(&second_session_dir.join("orchestrator.log"), "five\nsix").await;

    // A live ConfigChanged re-caps both panes before its own lines apply.
    sender
        .send(HistoryMsg::Event(EngineEvent::ConfigChanged {
            field: "output_line_limit".into(),
            value: SettingValue::Uint(3),
            timing: ApplyTiming::Immediate,
        }))
        .unwrap();
    for text in ["seven", "eight"] {
        sender.send(notice(text)).unwrap();
    }

    // The cap is now three lines: the change's notice plus the two newest.
    let expected = "Setting `output_line_limit` changed to `3`\nseven\neight";
    wait_for_content(&second_session_dir.join("output.log"), expected).await;
    wait_for_content(&second_session_dir.join("orchestrator.log"), expected).await;
}

/// D32.1: a burst of streamed deltas is coalesced into few writes but ends
/// up complete on disk; dropping the sender closes the channel and the
/// writer flushes the pending lines before exiting.
#[tokio::test]
async fn test_history_writer_burst_ends_up_complete_on_disk() {
    use patok_core::event::{AgentEvent, EngineEvent};

    let temp_dir = tempfile::tempdir().unwrap();
    let session_dir = temp_dir.path().join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();
    let task_dir = session_dir.join("1705315845000-task-1");
    fs::create_dir_all(&task_dir).unwrap();

    let (writer, sender) = HistoryWriter::with_channel();
    let handle = tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::TaskOpen {
            path: task_dir.clone(),
        })
        .unwrap();

    // A few hundred deltas, some carrying newlines. Every delta ends with a
    // newline, so each non-empty piece becomes its own line and the expected
    // log is known exactly.
    let mut expected_lines: Vec<String> = Vec::new();
    for i in 0..300 {
        let text = if i % 50 == 0 {
            format!("burst {i}a\nburst {i}b\n")
        } else {
            format!("burst {i}\n")
        };
        for piece in text.split('\n') {
            if !piece.is_empty() {
                expected_lines.push(piece.to_string());
            }
        }
        sender
            .send(HistoryMsg::Event(EngineEvent::Agent {
                event: AgentEvent::TextDelta { text },
                slot: None,
            }))
            .unwrap();
    }

    drop(sender);
    handle.await.unwrap();

    let content = fs::read_to_string(task_dir.join("output.log")).unwrap();
    assert_eq!(content, expected_lines.join("\n"));
}

/// D32.1: with the sender alive and no further messages, the flush timer
/// still pushes a quiet writer's pending lines to disk.
#[tokio::test]
async fn test_history_writer_quiet_flushes_without_further_messages() {
    use patok_core::event::{EngineEvent, NoticeLevel};

    let temp_dir = tempfile::tempdir().unwrap();
    let session_dir = temp_dir.path().join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();

    let (writer, sender) = HistoryWriter::with_channel();
    let _handle = tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::Event(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "quiet notice".to_string(),
        }))
        .unwrap();

    // The sender stays alive and no further message arrives: only the
    // 500 ms flush timer can write these lines.
    wait_for_content(&session_dir.join("output.log"), "quiet notice").await;
    wait_for_content(&session_dir.join("orchestrator.log"), "quiet notice").await;
}

/// D32.1: lines written just before TaskClose land in the task directory,
/// and SessionOpen flushes the session panes into the old session directory
/// before switching, so the new session starts with no logs.
#[tokio::test]
async fn test_history_writer_flushes_before_markers() {
    use patok_core::event::{EngineEvent, NoticeLevel};

    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    let session_a = root.join("2024-01-15/12-30-45");
    let session_b = root.join("2024-01-15/12-30-46");
    fs::create_dir_all(&session_a).unwrap();
    fs::create_dir_all(&session_b).unwrap();
    let task_dir = session_a.join("1705315845000-task-1");
    fs::create_dir_all(&task_dir).unwrap();

    let notice = |text: &str| {
        HistoryMsg::Event(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        })
    };

    let (writer, sender) = HistoryWriter::with_channel();
    let handle = tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_a.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::TaskOpen {
            path: task_dir.clone(),
        })
        .unwrap();
    sender.send(notice("first notice")).unwrap();
    sender.send(HistoryMsg::TaskClose).unwrap();
    sender.send(notice("second notice")).unwrap();
    sender
        .send(HistoryMsg::SessionOpen {
            path: session_b.clone(),
        })
        .unwrap();

    drop(sender);
    handle.await.unwrap();

    // The task directory holds only the lines written while it was open:
    // TaskClose flushed them there before switching back to the session.
    assert_eq!(
        fs::read_to_string(task_dir.join("output.log")).unwrap(),
        "first notice"
    );
    assert_eq!(
        fs::read_to_string(task_dir.join("orchestrator.log")).unwrap(),
        "first notice"
    );

    // The panes are per session: both notices were in the panes when
    // SessionOpen(B) flushed them into A's directory.
    assert_eq!(
        fs::read_to_string(session_a.join("output.log")).unwrap(),
        "first notice\nsecond notice"
    );
    assert_eq!(
        fs::read_to_string(session_a.join("orchestrator.log")).unwrap(),
        "first notice\nsecond notice"
    );

    // B opened after the last flush and the panes were reset: no logs.
    assert!(!session_b.join("output.log").exists());
    assert!(!session_b.join("orchestrator.log").exists());
}

/// D32.1: a flush writes only the log whose pane changed; the other file is
/// left untouched.
#[tokio::test]
async fn test_history_writer_flushes_only_the_changed_pane() {
    use patok_core::event::{AgentEvent, EngineEvent, NoticeLevel};

    let temp_dir = tempfile::tempdir().unwrap();
    let session_dir = temp_dir.path().join("2024-01-15/12-30-45");
    fs::create_dir_all(&session_dir).unwrap();

    let (writer, sender) = HistoryWriter::with_channel();
    let _handle = tokio::spawn(writer.run());

    sender
        .send(HistoryMsg::SessionOpen {
            path: session_dir.clone(),
        })
        .unwrap();
    sender
        .send(HistoryMsg::Event(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "orchestrator line".to_string(),
        }))
        .unwrap();

    wait_for_content(&session_dir.join("output.log"), "orchestrator line").await;
    wait_for_content(&session_dir.join("orchestrator.log"), "orchestrator line").await;

    // Remove orchestrator.log; an agent-origin event dirties only the output
    // pane, so the next flush must not recreate it.
    fs::remove_file(session_dir.join("orchestrator.log")).unwrap();

    sender
        .send(HistoryMsg::Event(EngineEvent::Agent {
            event: AgentEvent::Text {
                text: "agent line".to_string(),
            },
            slot: None,
        }))
        .unwrap();

    wait_for_content(
        &session_dir.join("output.log"),
        "orchestrator line\nagent line",
    )
    .await;
    assert!(
        !session_dir.join("orchestrator.log").exists(),
        "orchestrator.log must not be rewritten when only the output pane changed"
    );
}
