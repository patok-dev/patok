//! The headless mode's process-level contract: build output on stdout, no TUI, exit
//! 0 once the store is done, 1 when the build cannot run, engine stopped either way.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use patok_providers::mock::{MockProvider, Step};

/// Spawns `patok headless` for `dir` with the XDG directories isolated in `data`
/// (the engine reads its project-local config from the data dir's projects slot),
/// with the extra `args` appended after the subcommand. Returns the child and the
/// two log paths under `logs`.
fn spawn_headless(dir: &Path, data: &Path, logs: &Path, args: &[&str]) -> std::process::Child {
    let stdout = logs.join("headless.out");
    let stderr = logs.join("headless.err");
    Command::new(env!("CARGO_BIN_EXE_patok"))
        .args(["-d", dir.to_str().unwrap(), "headless"])
        .args(args)
        .env("XDG_DATA_HOME", data)
        // No user config layers: the test's project-local config is the only one.
        .env("XDG_CONFIG_HOME", data.join("config"))
        // No provider CLI is reachable, so the run never depends on what the host has installed.
        .env("PATH", data.join("empty-path"))
        .stdout(Stdio::from(std::fs::File::create(&stdout).unwrap()))
        .stderr(Stdio::from(std::fs::File::create(&stderr).unwrap()))
        .spawn()
        .unwrap()
}

/// The engine socket for this project, resolved exactly as the CLI does: the project
/// dir canonicalized (main.rs `project_dir`), then the runtime-dir rules from `patok-core`.
fn socket(dir: &Path) -> PathBuf {
    let project = dir.canonicalize().unwrap();
    patok_core::paths::socket_path(&patok_core::paths::runtime_dir_from_env(&project))
}

/// One probe of the engine over the same channel the TUI client connects through.
async fn reachable(dir: &Path) -> bool {
    patok_proto::client::connect(&socket(dir)).await.is_ok()
}

fn read_log(logs: &Path, name: &str) -> String {
    std::fs::read_to_string(logs.join(name)).unwrap_or_default()
}

/// Waits for the child to exit on its own, the way a supervisor would.
async fn wait_for_exit(child: &mut std::process::Child, logs: &Path) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "the headless process did not exit; stdout: {}",
            read_log(logs, "headless.out")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The project-local config file's path, in the project's slot of the isolated data dir.
fn project_config_path(data: &Path, dir: &Path) -> PathBuf {
    let project = dir.canonicalize().unwrap();
    patok_core::paths::project_data_dir(Some(data.to_str().unwrap()), None, &project)
        .unwrap()
        .join("patok.config.toml")
}

/// The project-local config file, in the project's slot of the isolated data dir.
fn project_config(data: &Path, dir: &Path, daemon_toml: &str) {
    let config_file = project_config_path(data, dir);
    std::fs::create_dir_all(config_file.parent().unwrap()).unwrap();
    std::fs::write(config_file, format!("[daemon]\n{daemon_toml}")).unwrap();
}

#[tokio::test]
async fn headless_completes_and_stops_the_engine_when_nothing_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let mut child = spawn_headless(dir.path(), data.path(), logs.path(), &[]);

    let status = wait_for_exit(&mut child, logs.path()).await;
    assert_eq!(status.code(), Some(0), "headless exit status: {status}");

    let stdout = read_log(logs.path(), "headless.out");
    assert!(stdout.contains("Started the engine"), "stdout: {stdout}");
    assert!(stdout.contains("All tasks completed."), "stdout: {stdout}");
    assert!(
        !stdout.contains('\x1b'),
        "escape sequences were drawn on stdout: {stdout:?}"
    );
    let stderr = read_log(logs.path(), "headless.err");
    assert!(stderr.is_empty(), "stderr: {stderr}");

    // The headless exit stopped the engine it started.
    assert!(
        !reachable(dir.path()).await,
        "the engine is still running after the headless exit"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_patok"))
        .args(["-d", dir.path().to_str().unwrap(), "daemon", "stop"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("No engine is running for"),
        "stdout: {stdout}"
    );
}

#[tokio::test]
async fn headless_exits_1_when_the_build_cannot_start() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("TASKS.md"), "- [ ] T1.1: add hello\n").unwrap();
    // A supported non-default provider whose CLI is off the isolated PATH: the build
    // is refused with a deterministic error.
    project_config(data.path(), dir.path(), "builder_provider = \"codex\"\n");
    let mut child = spawn_headless(dir.path(), data.path(), logs.path(), &[]);

    let status = wait_for_exit(&mut child, logs.path()).await;
    assert_eq!(status.code(), Some(1), "headless exit status: {status}");

    let stdout = read_log(logs.path(), "headless.out");
    assert!(
        !stdout.contains('\x1b'),
        "escape sequences were drawn on stdout: {stdout:?}"
    );
    let stderr = read_log(logs.path(), "headless.err");
    assert!(stderr.contains("patok:"), "stderr: {stderr}");
    assert!(
        stderr.contains("the `codex` CLI was not found on PATH"),
        "the provider error reaches the operator: {stderr}"
    );

    // The failure path stops the engine too.
    assert!(
        !reachable(dir.path()).await,
        "the engine is still running after the failed headless run"
    );
}

#[tokio::test]
async fn headless_color_flag_parses_and_completes() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let mut child = spawn_headless(dir.path(), data.path(), logs.path(), &["--color"]);

    let status = wait_for_exit(&mut child, logs.path()).await;
    assert_eq!(status.code(), Some(0), "headless exit status: {status}");

    // An empty store streams nothing, so the flag's own effect (colored lines)
    // is covered at the protocol level; here it must at least parse and leave
    // the no-output path unchanged.
    let stdout = read_log(logs.path(), "headless.out");
    assert!(stdout.contains("All tasks completed."), "stdout: {stdout}");
    let stderr = read_log(logs.path(), "headless.err");
    assert!(stderr.is_empty(), "stderr: {stderr}");
}

/// T16.1: `headless --profile nope` with a pending task and a `cheap`
/// profile defined in the project config exits 1, the error names the
/// profile and lists the available ones, the engine the run spawned is
/// stopped, and the config file is unchanged.
#[tokio::test]
async fn headless_profile_with_an_unknown_name_exits_1_and_stops_the_spawned_engine() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("TASKS.md"), "- [ ] T1.1: add hello\n").unwrap();
    project_config(
        data.path(),
        dir.path(),
        "builder_model = \"top-model\"\n\n[daemon.profiles.cheap]\nbuilder_model = \"cheap-model\"\n",
    );
    let config_file = project_config_path(data.path(), dir.path());
    let before = std::fs::read(&config_file).unwrap();

    let mut child = spawn_headless(dir.path(), data.path(), logs.path(), &["--profile", "nope"]);

    let status = wait_for_exit(&mut child, logs.path()).await;
    assert_eq!(status.code(), Some(1), "headless exit status: {status}");

    let stderr = read_log(logs.path(), "headless.err");
    assert!(
        stderr.contains("profile \"nope\" does not exist"),
        "the error names the profile: {stderr}"
    );
    assert!(
        stderr.contains("available profiles: default, cheap"),
        "the error lists the available profiles: {stderr}"
    );
    // Nothing was written, and the engine this run spawned was stopped.
    assert_eq!(std::fs::read(&config_file).unwrap(), before);
    assert!(
        !reachable(dir.path()).await,
        "the spawned engine is still running after the refused run"
    );
}

/// T16.1: `headless --profile cheap` attaching to an engine that is already
/// running a build exits 1 saying the profile cannot be applied, and leaves
/// that build and the engine running.
#[tokio::test]
async fn headless_profile_with_a_build_already_running_exits_1_and_leaves_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("TASKS.md"), "- [ ] T1.1: add hello\n").unwrap();
    project_config(
        data.path(),
        dir.path(),
        "plan_enabled = false\nreview_in_loop = false\nrun_mode = \"sprint\"\n\
         pause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\n\n\
         [daemon.profiles.cheap]\nbuilder_model = \"cheap-model\"\n",
    );

    // An in-process engine on the same socket the spawned headless resolves:
    // the runtime dir comes from the inherited environment, the data dir and
    // the config files from the isolated directories the child gets.
    let project = dir.path().canonicalize().unwrap();
    let data_dir =
        patok_core::paths::project_data_dir(Some(data.path().to_str().unwrap()), None, &project)
            .unwrap();
    let config = patok_engine::EngineConfig {
        project_dir: project.clone(),
        runtime_dir: patok_core::paths::runtime_dir_from_env(&project),
        data_dir,
        agent_timeout: Duration::from_secs(30),
        idle_shutdown: Duration::from_secs(3600),
        discovery_cooldown: patok_engine::EngineConfig::DEFAULT_DISCOVERY_COOLDOWN,
        discovery_cooldown_cap: patok_engine::EngineConfig::DEFAULT_DISCOVERY_COOLDOWN_CAP,
        pause_between_tasks: Duration::ZERO,
        pause_between_agents: Duration::ZERO,
        pause_between_cycles: Duration::ZERO,
        plan_enabled: false,
        run_mode: patok_config::RunMode::Sprint,
        skip_research_for_simple: true,
        review_in_loop: false,
        review_confidence: data.path().join("review-history.json"),
        open_group: data.path().join("open-group.json"),
        config_files: patok_config::ConfigFiles {
            user_global: Some(data.path().join("config/patok/config.toml")),
            user_local: Some(data.path().join("config/patok/config.local.toml")),
        },
    };
    // A session that sleeps far past the run, so the build is still running
    // when the profile run attaches.
    let provider = MockProvider::new(vec![Step::Sleep(Duration::from_secs(60))]);
    let engine = patok_engine::Engine::configured_with_env(
        config,
        &patok_config::DaemonEnv::default(),
        move |_kind| Ok(Arc::new(provider.clone())),
    );
    let server = tokio::spawn(patok_engine::serve(engine.clone()));
    for _ in 0..100 {
        if reachable(dir.path()).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reachable(dir.path()).await, "the engine never listened");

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

    let mut child = spawn_headless(
        dir.path(),
        data.path(),
        logs.path(),
        &["--profile", "cheap"],
    );
    let status = wait_for_exit(&mut child, logs.path()).await;
    assert_eq!(status.code(), Some(1), "headless exit status: {status}");

    let stderr = read_log(logs.path(), "headless.err");
    assert!(
        stderr.contains("cannot apply profile"),
        "the error says the profile cannot be applied: {stderr}"
    );
    // The build and the engine are left running, not followed or stopped.
    assert!(
        reachable(dir.path()).await,
        "the engine is gone after the busy run"
    );
    let attachment = engine.attach().unwrap();
    assert_eq!(
        attachment.snapshot.phase,
        patok_core::event::Phase::Running,
        "the running build is left running"
    );
    assert_eq!(attachment.snapshot.current_task.as_deref(), Some("T1.1"));

    // Stop the engine at the end of the test.
    engine.request_stop(true);
    engine.wait_until_idle().await;
    engine.shutdown_token().cancel();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
