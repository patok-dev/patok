//! The headless driver over the real gRPC protocol: engine with a mock provider,
//! `run_until` streaming into a buffer.

mod support;

use std::sync::Arc;
use std::time::Duration;

use patok_core::event::AgentEvent;
use patok_engine::Engine;
use patok_providers::ProviderKind;
use patok_providers::mock::{MockProvider, Step};
use patok_providers::{ExitKind, Provider, ProviderError};
use tokio_util::sync::CancellationToken;

use support::{Setup, connect_retrying, setup};

/// Strips ANSI escape sequences (`\x1b[...m` colour wraps) from a buffer, so
/// substring and ordering assertions can run against the plain text the
/// escapes wrap (the colored run wraps pieces of a line, not whole lines).
fn strip_escapes(buffer: &str) -> String {
    let mut plain = String::with_capacity(buffer.len());
    let mut rest = buffer;
    while let Some(start) = rest.find('\x1b') {
        plain.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        // SGR sequences only: `\x1b[`, colour parameters, a final `m`.
        let Some(body) = after.strip_prefix('[') else {
            plain.push('\x1b');
            rest = after;
            continue;
        };
        match body.find('m') {
            Some(end) if body[..end].bytes().all(|b| b.is_ascii_digit() || b == b';') => {
                rest = &body[end + 1..];
            }
            _ => {
                plain.push_str("\x1b[");
                rest = body;
            }
        }
    }
    plain.push_str(rest);
    plain
}

/// Writes a project-local `patok.config.toml` (the project's slot of the projects dir)
/// with the given `[daemon]` table.
fn project_config(setup: &Setup, daemon_toml: &str) {
    std::fs::write(
        setup.config.data_dir.join("patok.config.toml"),
        format!("[daemon]\n{daemon_toml}"),
    )
    .unwrap();
}

/// Runs `run_until` with a fresh token, capturing the streamed output.
async fn run_headless(
    client: patok_proto::engine_client::EngineClient<tonic::transport::Channel>,
    color: bool,
    profile: Option<&str>,
) -> (patok_tui::HeadlessOutcome, String) {
    let mut buffer = Vec::new();
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        patok_tui::run_until(
            client,
            &mut buffer,
            CancellationToken::new(),
            color,
            profile.map(str::to_string),
        ),
    )
    .await
    .expect("the headless run finishes")
    .unwrap();
    (outcome, String::from_utf8(buffer).unwrap())
}

/// Ends the engine: stop any running work, then exit the server task.
async fn finish(server: tokio::task::JoinHandle<anyhow::Result<()>>, engine: &Engine) {
    engine.request_stop(true);
    engine.wait_until_idle().await;
    engine.shutdown_token().cancel();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn runs_to_completion_and_streams_the_frame_content() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![
        Step::Event(AgentEvent::Text {
            text: "hello from the agent".into(),
        }),
        Step::Event(AgentEvent::Result { text: "ok".into() }),
    ]);
    let engine = Engine::new(setup.config.clone(), Arc::new(provider));
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, buffer) = run_headless(client, false, None).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);
    // The frame's exact lines, in order: the task heading, the lifecycle status
    // lines, the agent text, the result and the task line.
    let heading = buffer.find("── T1.1: add hello").expect(&buffer);
    let started = buffer.find("Builder started (mock)").expect(&buffer);
    let text = buffer.find("hello from the agent").expect(&buffer);
    let result = buffer.find("result: ok").expect(&buffer);
    let finished = buffer.find("Builder finished in").expect(&buffer);
    let done = buffer.find("✔ T1.1 done").expect(&buffer);
    assert!(
        heading < started && started < text && text < result && result < finished,
        "buffer: {buffer}"
    );
    assert!(finished < done, "buffer: {buffer}");
    assert!(buffer.ends_with('\n'), "buffer: {buffer:?}");
    assert!(
        !buffer.contains('\x1b'),
        "escape sequences in the output: {buffer:?}"
    );

    finish(server, &engine).await;
}

#[tokio::test]
async fn colored_output_uses_escapes_and_keeps_the_lines() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![
        Step::Event(AgentEvent::Text {
            text: "hello from the agent".into(),
        }),
        Step::Event(AgentEvent::Result { text: "ok".into() }),
    ]);
    let engine = Engine::new(setup.config.clone(), Arc::new(provider));
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, buffer) = run_headless(client, true, None).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);
    assert!(
        buffer.contains("\x1b["),
        "the colored run must emit escape sequences: {buffer:?}"
    );
    // The escape sequences wrap whole lines (T117.1), so the ordering and
    // substring assertions run on the escape-stripped text.
    let plain = strip_escapes(&buffer);
    let heading = plain.find("── T1.1: add hello").expect(&plain);
    let started = plain.find("Builder started (mock)").expect(&plain);
    let text = plain.find("hello from the agent").expect(&plain);
    let result = plain.find("result: ok").expect(&plain);
    let finished = plain.find("Builder finished in").expect(&plain);
    let done = plain.find("✔ T1.1 done").expect(&plain);
    assert!(
        heading < started && started < text && text < result && result < finished,
        "buffer: {buffer}"
    );
    assert!(finished < done, "buffer: {buffer}");
    assert!(buffer.ends_with('\n'), "buffer: {buffer:?}");

    finish(server, &engine).await;
}

#[tokio::test]
async fn failed_task_exits_failed() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "no".into() })])
        .ending_with(ExitKind::Failed);
    let engine = Engine::new(setup.config.clone(), Arc::new(provider));
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, buffer) = run_headless(client, false, None).await;

    let patok_tui::HeadlessOutcome::Failed(error) = outcome else {
        panic!("a failed task must end the run as Failed")
    };
    assert!(error.contains("T1.1 failed"), "{error}");
    assert!(buffer.contains("✘ T1.1 failed"), "buffer: {buffer}");

    finish(server, &engine).await;
}

#[tokio::test]
async fn runs_in_sprint_without_saving_the_mode() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    // The project-local override keeps the configured mode continuous.
    project_config(
        &setup,
        "plan_enabled = false\nreview_in_loop = false\nrun_mode = \"continuous\"\n",
    );
    let project_file = setup.config.data_dir.join("patok.config.toml");
    let before = std::fs::read_to_string(&project_file).unwrap();
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let recorded = provider.clone();
    let engine = Engine::configured_with_env(
        setup.config.clone(),
        &patok_config::DaemonEnv::default(),
        move |_kind| Ok(Arc::new(provider.clone())),
    );
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, buffer) = run_headless(client, false, None).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);
    // The session's sprint mode skips the scheduled discovery round the continuous
    // mode would run on the emptied queue (T103.1): exactly the task's own
    // builder session ran, and no discovery line reached the output.
    let recorded_sessions = recorded.sessions();
    let labels: Vec<_> = recorded_sessions.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["T1.1"], "no discovery session may run: {labels:?}");
    assert!(
        !buffer.contains("Discovery started"),
        "no discovery lifecycle line: {buffer}"
    );
    assert!(buffer.contains("✔ T1.1 done"), "{buffer}");
    assert!(
        !buffer.contains("Setting `run_mode` changed"),
        "the setting is untouched: {buffer}"
    );
    assert_eq!(std::fs::read_to_string(project_file).unwrap(), before);
    assert!(
        !setup
            .config
            .data_dir
            .join("user/patok/config.local.toml")
            .exists()
    );

    finish(server, &engine).await;
}

#[tokio::test]
async fn nothing_pending_completes_without_a_build() {
    let setup = setup();
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let engine = Engine::new(setup.config.clone(), Arc::new(provider.clone()));
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, None).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);
    assert!(
        provider.sessions().is_empty(),
        "no agent session may run without pending tasks"
    );

    finish(server, &engine).await;
}

#[tokio::test]
async fn interrupt_cancels_to_interrupted() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    let socket = setup.config.socket_path();
    // A session that sleeps far past the run, so only the token can end it.
    let provider = MockProvider::new(vec![Step::Sleep(Duration::from_secs(60))]);
    let engine = Engine::new(setup.config.clone(), Arc::new(provider));
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let token = CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    });
    let mut buffer = Vec::new();
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        patok_tui::run_until(client, &mut buffer, token, false, None),
    )
    .await
    .expect("the interrupted run returns promptly")
    .unwrap();

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Interrupted);

    finish(server, &engine).await;
}

#[tokio::test]
async fn unavailable_provider_is_an_engine_error() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    // The codex builder's CLI is reported missing: every build command is refused
    // with a deterministic error.
    project_config(
        &setup,
        "plan_enabled = false\nreview_in_loop = false\nbuilder_provider = \"codex\"\n",
    );
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![]);
    let engine = Engine::configured_with_env(
        setup.config.clone(),
        &patok_config::DaemonEnv::default(),
        move |kind| -> Result<Arc<dyn Provider>, ProviderError> {
            match kind {
                ProviderKind::Codex => Err(ProviderError::CliNotFound {
                    cli: "codex".into(),
                }),
                _ => Ok(Arc::new(provider.clone())),
            }
        },
    );
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, None).await;

    let patok_tui::HeadlessOutcome::Failed(error) = outcome else {
        panic!("a refused build must end the run as Failed")
    };
    assert!(
        error.contains("the `codex` CLI was not found on PATH"),
        "the provider error reaches the operator: {error}"
    );

    finish(server, &engine).await;
}

/// T12.1: the headless output shows the prompt lines right after
/// `Builder started (mock)`.
#[tokio::test]
async fn headless_shows_the_prompt_after_the_started_line() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![
        Step::Event(AgentEvent::Text {
            text: "hello from the agent".into(),
        }),
        Step::Event(AgentEvent::Result { text: "ok".into() }),
    ]);
    let recorded = provider.clone();
    let engine = Engine::new(setup.config.clone(), Arc::new(provider));
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, buffer) = run_headless(client, false, None).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);

    // The sent prompt from the mock's record.
    let sent_prompt = &recorded.sessions()[0].prompt;
    assert!(!sent_prompt.is_empty(), "the builder was sent a prompt");

    // The started line is immediately followed by the prompt lines.
    let started = buffer.find("Builder started (mock)").expect(&buffer);
    let after_started = &buffer[started + "Builder started (mock)".len()..];
    // The very next line is the first prompt line.
    let first_prompt_line = sent_prompt.lines().next().unwrap();
    let prompt_at = after_started.find(first_prompt_line).expect(&buffer);
    // Nothing but a newline between the started line and the first prompt line.
    let between = &after_started[..prompt_at];
    assert!(
        between.trim().is_empty(),
        "only whitespace between started line and prompt: {between:?}"
    );

    finish(server, &engine).await;
}

/// The project config of the profile tests: a top-level builder model and a
/// `cheap` profile with its own, so a revert to the central settings at a
/// task boundary would show up as a different recorded model.
const PROFILE_PROJECT_CONFIG: &str = "plan_enabled = false\nreview_in_loop = false\nrun_mode = \"sprint\"\npause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\nbuilder_model = \"top-model\"\n\n[daemon.profiles.cheap]\nbuilder_model = \"cheap-model\"\n";

/// A configured engine on the setup's project config, resolving every
/// provider kind to the given mock; returns the engine and the mock's
/// session record.
fn configured_engine(setup: &Setup, provider: MockProvider) -> (Engine, MockProvider) {
    let recorded = provider.clone();
    let engine = Engine::configured_with_env(
        setup.config.clone(),
        &patok_config::DaemonEnv::default(),
        move |_kind| Ok(Arc::new(provider.clone())),
    );
    (engine, recorded)
}

/// T16.1: a valid profile runs every task of the headless session on it --
/// both builders record the profile's model, so the between-task profile
/// switch never reverted the session to the central settings -- and nothing
/// is persisted: the config file is byte-identical and no local save target
/// appears.
#[tokio::test]
async fn a_valid_profile_runs_every_task_on_it_and_persists_nothing() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n- [ ] T1.2: add world\n",
    )
    .unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let project_file = setup.config.data_dir.join("patok.config.toml");
    let before = std::fs::read_to_string(&project_file).unwrap();
    let socket = setup.config.socket_path();
    let provider = MockProvider::per_session(vec![
        vec![Step::Event(AgentEvent::Result { text: "ok".into() })],
        vec![Step::Event(AgentEvent::Result { text: "ok".into() })],
    ])
    .with_model_selection(true);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, buffer) = run_headless(client, false, Some("cheap")).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);
    let sessions = recorded.sessions();
    let labels: Vec<_> = sessions.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["T1.1", "T1.2"], "{labels:?}");
    let models: Vec<_> = sessions.iter().map(|s| s.model.clone()).collect();
    assert_eq!(
        models,
        vec![Some("cheap-model".to_string()); 2],
        "every task ran on the profile's model: {models:?}"
    );
    assert!(buffer.contains("✔ T1.1 done"), "{buffer}");
    assert!(buffer.contains("✔ T1.2 done"), "{buffer}");
    // Nothing was persisted and the central settings did not move.
    assert_eq!(std::fs::read_to_string(&project_file).unwrap(), before);
    assert!(
        !setup
            .config
            .data_dir
            .join("user/patok/config.local.toml")
            .exists()
    );
    assert_eq!(engine.settings().profile, None);

    finish(server, &engine).await;
}

/// T16.1: an unknown profile name is refused before any task starts, the
/// error names the profile and lists the available ones, and no session
/// runs -- with a pending task in the store.
#[tokio::test]
async fn an_unknown_profile_is_refused_before_any_task_starts() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, Some("nope")).await;

    let patok_tui::HeadlessOutcome::Refused(error) = outcome else {
        panic!("an unknown profile must end the run as Refused, got {outcome:?}")
    };
    assert!(
        error.contains("profile \"nope\" does not exist"),
        "the error names the profile: {error}"
    );
    assert!(
        error.contains("available profiles: default, cheap"),
        "the error lists the available profiles: {error}"
    );
    assert!(
        recorded.sessions().is_empty(),
        "no session may run: {:?}",
        recorded.sessions()
    );

    finish(server, &engine).await;
}

/// T16.1: an unknown profile name is refused even when the store is already
/// all done -- the engine validates the name before it looks for a pending
/// task, so the run must not read as Completed.
#[tokio::test]
async fn an_unknown_profile_is_refused_even_with_nothing_pending() {
    let setup = setup();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, Some("nope")).await;

    let patok_tui::HeadlessOutcome::Refused(error) = outcome else {
        panic!("an unknown profile must end the run as Refused, got {outcome:?}")
    };
    assert!(
        error.contains("profile \"nope\" does not exist"),
        "the error names the profile: {error}"
    );
    assert!(
        recorded.sessions().is_empty(),
        "no session may run: {:?}",
        recorded.sessions()
    );

    finish(server, &engine).await;
}

/// T16.1: a valid profile name -- and `default` -- with nothing pending
/// complete without a build: the engine validated the name and then found
/// no pending task.
#[tokio::test]
async fn a_valid_or_default_profile_with_nothing_pending_completes() {
    let setup = setup();
    // An existing store with no pending task: the engine reads it, validates
    // the profile name and then rejects the start with "no pending tasks",
    // which the driver reads as Completed.
    std::fs::write(setup.config.project_dir.join("TASKS.md"), "").unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    for name in ["cheap", "default"] {
        let client = connect_retrying(&socket).await;
        let (outcome, _buffer) = run_headless(client, false, Some(name)).await;
        assert_eq!(
            outcome,
            patok_tui::HeadlessOutcome::Completed,
            "profile {name:?} on an empty store"
        );
    }
    assert!(
        recorded.sessions().is_empty(),
        "no session may run without pending tasks"
    );

    finish(server, &engine).await;
}

/// R16.2: a valid profile name -- and `default` -- with no TASKS.md at all
/// complete without a build: the engine validated the name, and the missing
/// task file counts as nothing pending. The file is not created, and the
/// same start without the option still reports the unreadable file.
#[tokio::test]
async fn a_valid_or_default_profile_with_no_task_file_completes() {
    let setup = setup();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));
    let tasks_path = setup.config.project_dir.join("TASKS.md");

    for name in ["cheap", "default"] {
        let client = connect_retrying(&socket).await;
        let (outcome, _buffer) = run_headless(client, false, Some(name)).await;
        assert_eq!(
            outcome,
            patok_tui::HeadlessOutcome::Completed,
            "profile {name:?} with no TASKS.md"
        );
    }
    assert!(
        recorded.sessions().is_empty(),
        "no session may run without a task file"
    );
    assert!(!tasks_path.exists(), "the run must not create TASKS.md");
    // Without the option the behaviour is unchanged: the missing file is
    // still a read error.
    let error = engine.start_sprint_build(None).unwrap_err();
    assert!(
        error.starts_with("cannot read"),
        "a start without a profile still reports the missing file: {error}"
    );

    finish(server, &engine).await;
}

/// R16.3: an existing TASKS.md whose only unchecked line is malformed (no
/// task ID) holds nothing the engine can run, but the line is still an
/// unfinished entry in the attached snapshot: a profile run must fail
/// exactly like the run without the option, not read as Completed. No
/// session runs and the file is left byte-identical.
#[tokio::test]
async fn a_profile_run_with_only_a_malformed_line_fails_like_without_one() {
    let setup = setup();
    let tasks_path = setup.config.project_dir.join("TASKS.md");
    let contents = "- [x] T1.1: add hello\n- [ ] add feature\n";
    std::fs::write(&tasks_path, contents).unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    // Without the option and with a valid profile name alike: the engine
    // read the file and found nothing runnable, and the unfinished
    // malformed line in the snapshot keeps the run from reading as
    // Completed. run_headless does not stop the engine, so one server
    // serves all three runs.
    for profile in [None, Some("cheap"), Some("default")] {
        let client = connect_retrying(&socket).await;
        let (outcome, _buffer) = run_headless(client, false, profile).await;
        assert_eq!(
            outcome,
            patok_tui::HeadlessOutcome::Failed("no pending tasks in TASKS.md".into()),
            "profile {profile:?} on a file whose only unchecked line is malformed"
        );
    }
    assert!(
        recorded.sessions().is_empty(),
        "no session may run: {:?}",
        recorded.sessions()
    );
    assert_eq!(
        std::fs::read_to_string(&tasks_path).unwrap(),
        contents,
        "the run must not rewrite the task file"
    );

    finish(server, &engine).await;
}

/// R16.2: with the task file deleted under a live engine, the snapshot a
/// run attaches to still lists the stale pending task, but the engine
/// answers from the file as it is now: a profile run completes with no
/// session. The stale queue here also holds a malformed entry (an
/// unchecked line with no task ID), which must not turn the run into a
/// failure: the missing file is its own rejection, distinct from a file
/// that was read and holds nothing runnable (R16.3).
#[tokio::test]
async fn a_profile_run_completes_when_the_task_file_was_deleted() {
    let setup = setup();
    let tasks_path = setup.config.project_dir.join("TASKS.md");
    std::fs::write(&tasks_path, "- [ ] T1.1: add hello\n- [ ] add feature\n").unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    // The queue loads the pending task and the malformed line, then the
    // file is removed: the attach keeps the stale queue when the file
    // cannot be read.
    {
        let attachment = engine.attach().unwrap();
        assert_eq!(attachment.snapshot.tasks.len(), 2);
    }
    std::fs::remove_file(&tasks_path).unwrap();

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, Some("cheap")).await;

    assert_eq!(outcome, patok_tui::HeadlessOutcome::Completed);
    assert!(
        recorded.sessions().is_empty(),
        "no session may run without a task file"
    );

    finish(server, &engine).await;
}

/// R16.2: a task-file read error that is not a missing file still fails
/// the profile run -- the engine reports it and the driver refuses.
#[tokio::test]
async fn a_profile_run_with_an_unreadable_task_file_is_refused() {
    let setup = setup();
    // A directory where the task file should be: the read fails with an
    // error that is not NotFound.
    std::fs::create_dir(setup.config.project_dir.join("TASKS.md")).unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    let provider = MockProvider::new(vec![Step::Event(AgentEvent::Result { text: "ok".into() })]);
    let (engine, recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, Some("cheap")).await;

    let patok_tui::HeadlessOutcome::Refused(error) = outcome else {
        panic!("an unreadable task file must end the run as Refused, got {outcome:?}")
    };
    assert!(
        error.starts_with("cannot read"),
        "the error reports the unreadable file: {error}"
    );
    assert!(
        recorded.sessions().is_empty(),
        "no session may run: {:?}",
        recorded.sessions()
    );

    finish(server, &engine).await;
}

/// T16.1: a build already running on the engine when headless attaches with
/// a profile ends the run as Busy -- the profile cannot be applied to it --
/// and the build and the engine are left running.
#[tokio::test]
async fn an_already_running_build_ends_busy_and_is_left_running() {
    let setup = setup();
    std::fs::write(
        setup.config.project_dir.join("TASKS.md"),
        "- [ ] T1.1: add hello\n",
    )
    .unwrap();
    project_config(&setup, PROFILE_PROJECT_CONFIG);
    let socket = setup.config.socket_path();
    // A session that sleeps far past the run, so the build is still running
    // when the profile run attaches.
    let provider = MockProvider::new(vec![Step::Sleep(Duration::from_secs(60))]);
    let (engine, _recorded) = configured_engine(&setup, provider);
    let server = tokio::spawn(patok_engine::serve(engine.clone()));

    // Another client's build is already running.
    engine.start_build().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    {
        let attachment = engine.attach().unwrap();
        assert_eq!(
            attachment.snapshot.phase,
            patok_core::event::Phase::Running,
            "the other build must be running before the profile run attaches"
        );
    }

    let client = connect_retrying(&socket).await;
    let (outcome, _buffer) = run_headless(client, false, Some("cheap")).await;

    let patok_tui::HeadlessOutcome::Busy(message) = outcome else {
        panic!("an already running build must end the run as Busy, got {outcome:?}")
    };
    assert!(
        message.contains("cannot apply profile \"cheap\""),
        "the message names the profile: {message}"
    );
    assert!(
        message.contains("a build is already running"),
        "the message says why: {message}"
    );
    // The build and the engine are left running, not followed or stopped.
    let attachment = engine.attach().unwrap();
    assert_eq!(
        attachment.snapshot.phase,
        patok_core::event::Phase::Running,
        "the running build is left running"
    );
    assert_eq!(attachment.snapshot.current_task.as_deref(), Some("T1.1"));

    finish(server, &engine).await;
}
