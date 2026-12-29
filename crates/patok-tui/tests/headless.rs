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
) -> (patok_tui::HeadlessOutcome, String) {
    let mut buffer = Vec::new();
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        patok_tui::run_until(client, &mut buffer, CancellationToken::new(), color),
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
    let (outcome, buffer) = run_headless(client, false).await;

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
    let (outcome, buffer) = run_headless(client, true).await;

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
    let (outcome, buffer) = run_headless(client, false).await;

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
    let (outcome, buffer) = run_headless(client, false).await;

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
    let (outcome, _buffer) = run_headless(client, false).await;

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
        patok_tui::run_until(client, &mut buffer, token, false),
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
    let (outcome, _buffer) = run_headless(client, false).await;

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
    let (outcome, buffer) = run_headless(client, false).await;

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
