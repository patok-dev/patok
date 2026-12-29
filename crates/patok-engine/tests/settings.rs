//! The settings-change flow over the engine: a submitted
//! change validated and persisted, an invalid change rejected, a hand-edited config
//! file picked up by the reload, and the apply-timing rule, all against the mock provider.

mod support;

use std::sync::Arc;
use std::time::Duration;

use patok_config::{ApplyTiming, DaemonEnv, RunMode, SettingValue};
use patok_core::event::{AgentEvent, EngineEvent, TaskOutcome};
use patok_engine::{Engine, EngineConfig};
use patok_providers::ProviderKind;
use patok_providers::mock::{MockProvider, Step};
use support::{Fixture, collect_until, is_phase_startup};

const TASKS: &str = "# Tasks\n\n## Group 1\n- [ ] T1.1: add the greeting file\n";

/// The (value, timing) the engine broadcast for `field`, if it did.
fn config_change(events: &[EngineEvent], field: &str) -> Option<(SettingValue, ApplyTiming)> {
    events.iter().find_map(|event| match event {
        EngineEvent::ConfigChanged {
            field: changed,
            value,
            timing,
        } if changed == field => Some((value.clone(), *timing)),
        _ => None,
    })
}

fn local_config(fixture: &Fixture) -> String {
    std::fs::read_to_string(fixture.local_config()).unwrap()
}

/// A config whose values match the file defaults, so a submitted change is the only diff
/// the reload reports.
fn defaults_config(fixture: &Fixture) -> EngineConfig {
    let mut config = fixture.config_for(true);
    config.agent_timeout = EngineConfig::DEFAULT_AGENT_TIMEOUT;
    config.idle_shutdown = EngineConfig::DEFAULT_IDLE_SHUTDOWN;
    config.pause_between_tasks = EngineConfig::DEFAULT_PAUSE_BETWEEN_TASKS;
    config.pause_between_agents = EngineConfig::DEFAULT_PAUSE_BETWEEN_AGENTS;
    config.pause_between_cycles = EngineConfig::DEFAULT_PAUSE_BETWEEN_CYCLES;
    // The file default for the run mode is sprint (the fixture's continuous
    // default is for the scheduled-round tests, T103.1).
    config.run_mode = RunMode::Sprint;
    config
}

#[tokio::test]
async fn a_valid_settings_change_updates_the_config_the_file_and_broadcasts() {
    let fixture = Fixture::new(TASKS);
    let engine = Engine::new(
        defaults_config(&fixture),
        Arc::new(MockProvider::new(vec![])),
    );
    let mut attachment = engine.attach().unwrap();

    let timing = engine
        .apply_settings_change("agent_timeout_secs", SettingValue::Uint(120))
        .unwrap();
    assert_eq!(timing, ApplyTiming::NextUnitOfWork);

    // The central config and the user-local file carry the new value.
    assert_eq!(engine.settings().agent_timeout_secs, 120);
    let text = local_config(&fixture);
    assert!(text.contains("[daemon]"), "{text}");
    assert!(text.contains("agent_timeout_secs = 120"), "{text}");

    // The change is broadcast back with the field's effective value and apply timing.
    let events = collect_until(&mut attachment.events, |event| {
        matches!(event, EngineEvent::ConfigChanged { field, .. } if field == "agent_timeout_secs")
    })
    .await;
    assert_eq!(
        config_change(&events, "agent_timeout_secs"),
        Some((SettingValue::Uint(120), ApplyTiming::NextUnitOfWork)),
        "{events:#?}"
    );
    assert!(
        config_change(&events, "builder_provider").is_none(),
        "only the changed field is reported"
    );
}

/// An empty role model is valid (the provider's default): it clears the model.
#[tokio::test]
async fn an_empty_builder_model_change_clears_the_model() {
    let fixture = Fixture::new(TASKS);
    let engine = Engine::new(
        defaults_config(&fixture),
        Arc::new(MockProvider::new(vec![])),
    );
    let mut attachment = engine.attach().unwrap();

    engine
        .apply_settings_change("builder_model", SettingValue::Str("sonnet".into()))
        .unwrap();
    assert_eq!(engine.settings().builder_model.as_deref(), Some("sonnet"));
    assert!(local_config(&fixture).contains("builder_model = \"sonnet\""));

    engine
        .apply_settings_change("builder_model", SettingValue::Str(String::new()))
        .unwrap();
    assert_eq!(engine.settings().builder_model, None);
    let text = local_config(&fixture);
    assert!(!text.contains("builder_model"), "{text}");

    let events = collect_until(&mut attachment.events, |event| {
        matches!(event, EngineEvent::ConfigChanged { field, value, .. }
            if field == "builder_model" && *value == SettingValue::Str(String::new()))
    })
    .await;
    assert_eq!(
        config_change(&events, "builder_model").map(|(value, _)| value),
        Some(SettingValue::Str("sonnet".into())),
        "{events:#?}"
    );
}

/// S-Tab's run-mode flip (T60.1): the same flow as any other field, through the
/// daemon registry's run-mode key.
#[tokio::test]
async fn a_run_mode_settings_change_updates_the_config_the_file_and_broadcasts() {
    let fixture = Fixture::new(TASKS);
    let engine = Engine::new(
        defaults_config(&fixture),
        Arc::new(MockProvider::new(vec![])),
    );
    let mut attachment = engine.attach().unwrap();

    let timing = engine
        .apply_settings_change("run_mode", SettingValue::Str("continuous".into()))
        .unwrap();
    assert_eq!(timing, ApplyTiming::NextUnitOfWork);

    // The central config and the user-local file carry the new mode.
    assert_eq!(engine.settings().run_mode, RunMode::Continuous);
    let text = local_config(&fixture);
    assert!(text.contains("[daemon]"), "{text}");
    assert!(text.contains("run_mode = \"continuous\""), "{text}");

    // The change is broadcast back with the field's effective value and apply
    // timing, so the shell's readout (and its run-mode chip) follows.
    let events = collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::ConfigChanged { field, .. } if field == "run_mode"),
    )
    .await;
    assert_eq!(
        config_change(&events, "run_mode"),
        Some((
            SettingValue::Str("continuous".into()),
            ApplyTiming::NextUnitOfWork
        )),
        "{events:#?}"
    );
    assert!(
        config_change(&events, "builder_provider").is_none(),
        "only the changed field is reported"
    );
}

#[tokio::test]
async fn a_settings_change_never_writes_config_toml_or_the_project_file() {
    let fixture = Fixture::new(TASKS);
    let global = fixture.user_config();
    let global_text = "# mine\n[daemon]\nagent_timeout_secs = 45\n";
    let project_text = "[daemon]\nrun_mode = \"continuous\" # here\n";
    std::fs::create_dir_all(global.parent().unwrap()).unwrap();
    std::fs::write(&global, global_text).unwrap();
    std::fs::write(fixture.project_config(), project_text).unwrap();
    let engine = Engine::new(fixture.config(), Arc::new(MockProvider::new(vec![])));

    engine
        .apply_settings_change("agent_timeout_secs", SettingValue::Uint(120))
        .unwrap();
    engine
        .apply_settings_change("run_mode", SettingValue::Str("sprint".into()))
        .unwrap();

    // The lower user file and the project file are byte-identical.
    assert_eq!(std::fs::read_to_string(&global).unwrap(), global_text);
    assert_eq!(
        std::fs::read_to_string(fixture.project_config()).unwrap(),
        project_text
    );
    // The changes are saved to the user-local file.
    let saved = local_config(&fixture);
    assert!(saved.contains("agent_timeout_secs = 120"), "{saved}");
    assert!(saved.contains("run_mode = \"sprint\""), "{saved}");
    // The saved value wins over the config.toml baseline; the project override
    // stays in effect.
    assert_eq!(engine.settings().agent_timeout_secs, 120);
    assert_eq!(engine.settings().run_mode, RunMode::Continuous);
}

#[tokio::test]
async fn an_invalid_settings_change_is_rejected_and_changes_nothing() {
    let fixture = Fixture::new(TASKS);
    let engine = Engine::new(fixture.config(), Arc::new(MockProvider::new(vec![])));
    let mut attachment = engine.attach().unwrap();

    // Wrong type, with the same message the on-disk validation produces.
    let error = engine
        .apply_settings_change("agent_timeout_secs", SettingValue::Bool(true))
        .unwrap_err();
    assert!(error.contains("must be a whole number"), "{error}");
    let error = engine
        .apply_settings_change("plan_enabled", SettingValue::Str("yes".into()))
        .unwrap_err();
    assert!(error.contains("must be a boolean"), "{error}");
    // Unknown names are rejected, including the orchestrator seats.
    let error = engine
        .apply_settings_change("no_such_key", SettingValue::Uint(1))
        .unwrap_err();
    assert!(error.contains("unknown daemon setting"), "{error}");
    let error = engine
        .apply_settings_change("orchestrator_proposer_model", SettingValue::Str("m".into()))
        .unwrap_err();
    assert!(error.contains("unknown daemon setting"), "{error}");
    // Zero is rejected where the on-disk parser requires a positive value.
    let error = engine
        .apply_settings_change("agent_timeout_secs", SettingValue::Uint(0))
        .unwrap_err();
    assert!(error.contains("greater than zero"), "{error}");

    // Nothing was written, nothing changed, nothing was broadcast.
    assert!(!fixture.local_config().exists());
    assert!(!fixture.user_config().exists());
    assert_eq!(engine.settings().agent_timeout_secs, 30);
    // No event was broadcast.
    assert!(matches!(
        attachment.events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn a_hand_edited_config_file_is_picked_up_by_the_reload() {
    let fixture = Fixture::new(TASKS);
    let engine = Engine::new(
        fixture.config_for(true),
        Arc::new(MockProvider::new(vec![])),
    );
    let mut attachment = engine.attach().unwrap();
    engine.spawn_config_watch();
    // Let the watch capture the initial modification times first.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // One hand edit with a valid field and a wrong-typed one: the valid field applies,
    // the wrong-typed one falls back to its default with a warning, and both are reported
    // through the same reload as a submitted change.
    std::fs::write(
        fixture.project_config(),
        "[daemon]\nplan_enabled = false\nagent_timeout_secs = \"soon\"\n",
    )
    .unwrap();
    // Both changed fields are reported by one reload, so wait for the pair.
    let mut saw_plan_enabled = false;
    let events = collect_until(&mut attachment.events, |event| match event {
        EngineEvent::ConfigChanged { field, .. } if field == "plan_enabled" => {
            saw_plan_enabled = true;
            false
        }
        EngineEvent::ConfigChanged { field, .. } if field == "agent_timeout_secs" => {
            saw_plan_enabled
        }
        _ => false,
    })
    .await;

    assert!(!engine.settings().plan_enabled);
    assert_eq!(
        config_change(&events, "plan_enabled"),
        Some((SettingValue::Bool(false), ApplyTiming::NextUnitOfWork)),
        "{events:#?}"
    );
    // The wrong-typed field fell back to its default (600), not to the config's 30.
    assert_eq!(engine.settings().agent_timeout_secs, 600);
    assert_eq!(
        config_change(&events, "agent_timeout_secs"),
        Some((SettingValue::Uint(600), ApplyTiming::NextUnitOfWork)),
        "{events:#?}"
    );

    engine.shutdown_token().cancel();
}

#[tokio::test]
async fn a_mid_run_change_takes_effect_at_the_next_build_start() {
    let fixture = Fixture::new("- [ ] T1.1: fix the first\n");
    // The plan stage off, so the build sessions stay plain builder sessions;
    // continuous mode so the session's empty end still runs the scheduled
    // discovery round on the old unit (T103.1).
    std::fs::write(
        fixture.project_config(),
        "[daemon]\nplan_enabled = false\nrun_mode = \"continuous\"\n",
    )
    .unwrap();
    let claude = MockProvider::per_session(vec![
        // The first builder session is still running when the settings change lands.
        vec![
            Step::Sleep(Duration::from_millis(1500)),
            Step::WriteFile {
                path: "one.txt".into(),
                contents: "one\n".into(),
            },
        ],
        // The scheduled discovery round at the session's empty end.
        vec![Step::Event(AgentEvent::Result {
            text: "nothing worth doing".into(),
        })],
    ]);
    let claude_recorded = claude.clone();
    let claude = Arc::new(claude);
    // The mock stands in for a provider that runs the role's model.
    let codex = MockProvider::new(vec![Step::WriteFile {
        path: "two.txt".into(),
        contents: "two\n".into(),
    }])
    .with_model_selection(true);
    let codex_recorded = codex.clone();
    let codex = Arc::new(codex);
    let engine = Engine::configured_with_env(
        fixture.config(),
        &DaemonEnv::default(),
        move |kind| match kind {
            ProviderKind::Claude => Ok(claude.clone()),
            ProviderKind::Codex | ProviderKind::Vibe => Ok(codex.clone()),
        },
    );
    let mut attachment = engine.attach().unwrap();
    assert_eq!(attachment.snapshot.provider, "claude");

    engine.start_build().unwrap();
    collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::TaskStarted { id, .. } if id == "T1.1"),
    )
    .await;

    // The change lands mid-run: the running session keeps the snapshot it started with,
    // and the new values apply at the next build start.
    engine
        .apply_settings_change("builder_model", SettingValue::Str("sonnet".into()))
        .unwrap();
    engine
        .apply_settings_change("builder_provider", SettingValue::Str("codex".into()))
        .unwrap();
    let events = collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::ConfigChanged { field, .. } if field == "builder_provider"),
    )
    .await;
    assert_eq!(
        config_change(&events, "builder_provider"),
        Some((
            SettingValue::Str("codex".into()),
            ApplyTiming::NextUnitOfWork
        )),
        "{events:#?}"
    );

    collect_until(&mut attachment.events, is_phase_startup).await;
    let sessions = claude_recorded.sessions();
    assert_eq!(
        sessions.len(),
        2,
        "the builder and the scheduled discovery ran on the old unit"
    );
    for session in &sessions {
        assert_eq!(
            session.model, None,
            "the old unit's sessions keep its snapshot"
        );
    }
    assert!(
        codex_recorded.sessions().is_empty(),
        "the running unit was untouched"
    );
    assert_eq!(engine.settings().builder_model.as_deref(), Some("sonnet"));

    // The next build start takes the new routing.
    std::fs::write(
        fixture.path().join("TASKS.md"),
        "- [x] T1.1: fix the first\n- [ ] T1.2: fix the second\n",
    )
    .unwrap();
    engine.start_build().unwrap();
    collect_until(&mut attachment.events, |event| {
        matches!(event, EngineEvent::TaskFinished { id, outcome: TaskOutcome::Done, .. } if id == "T1.2")
    })
    .await;
    let sessions = codex_recorded.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].model.as_deref(), Some("sonnet"));
    assert_eq!(
        claude_recorded.sessions().len(),
        2,
        "the old unit's provider was untouched"
    );
}

#[tokio::test]
async fn attach_reports_the_daemon_settings_readout() {
    let fixture = Fixture::new(TASKS);
    let mut config = fixture.config_for(false);
    config.agent_timeout = Duration::from_secs(45);
    let engine = Engine::new(config, Arc::new(MockProvider::new(vec![])));
    let attachment = engine.attach().unwrap();

    // Every registry field is reported with its effective value, not the file defaults:
    // the engine was seeded from its config here -- the fixture seeds continuous
    // (T103.1), while the file default is sprint.
    let readout = &attachment.snapshot.settings;
    assert!(!readout.is_empty());
    assert_eq!(
        readout.get("run_mode"),
        Some(&SettingValue::Str("continuous".into()))
    );
    assert_eq!(
        readout.get("agent_timeout_secs"),
        Some(&SettingValue::Uint(45))
    );
    assert_eq!(
        readout.get("discovery_cooldown_secs"),
        Some(&SettingValue::Uint(300))
    );
    assert_eq!(
        readout.get("plan_enabled"),
        Some(&SettingValue::Bool(false))
    );

    // A settings change is reflected in a fresh attach's readout.
    engine
        .apply_settings_change("plan_enabled", SettingValue::Bool(true))
        .unwrap();
    drop(attachment);
    let attachment = engine.attach().unwrap();
    assert_eq!(
        attachment.snapshot.settings.get("plan_enabled"),
        Some(&SettingValue::Bool(true))
    );
}

/// A legacy `patok.config.toml` in the project root (the pre-T92.1 location) is
/// picked up and migrated on the first load: the values are effective, the file
/// is copied byte-for-byte into the project's slot of the projects dir, and the
/// legacy file is left in place, untouched.
#[tokio::test]
async fn a_legacy_project_root_config_is_migrated_on_the_first_load() {
    let fixture = Fixture::new(TASKS);
    let legacy = "[daemon]\nplan_enabled = false\n";
    std::fs::write(fixture.path().join("patok.config.toml"), legacy).unwrap();
    let provider = MockProvider::new(vec![]);
    let engine = Engine::configured(fixture.config(), move |_| Ok(Arc::new(provider.clone())));

    assert!(!engine.settings().plan_enabled);
    assert_eq!(
        std::fs::read_to_string(fixture.project_config()).unwrap(),
        legacy,
        "the config was copied into the data dir"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.path().join("patok.config.toml")).unwrap(),
        legacy,
        "the legacy file is untouched"
    );
}

/// A profile selection emits ProfilesChanged and does not deadlock.
#[tokio::test]
async fn a_profile_selection_emits_profiles_changed() {
    let fixture = Fixture::new(TASKS);
    // Create the parent directory for the user config
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();

    // Write a config with two profiles
    let config_content = r#"
[daemon.profiles.a]
builder_provider = "mock"

[daemon.profiles.b]
builder_provider = "mock"
"#;
    std::fs::write(fixture.user_config(), config_content).unwrap();

    let engine = Engine::new(
        defaults_config(&fixture),
        Arc::new(MockProvider::new(vec![])),
    );
    let mut attachment = engine.attach().unwrap();

    // Select profile "a" - should emit ProfilesChanged with active: Some("a")
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "a".into(),
        )))
        .unwrap();

    let events = collect_until(&mut attachment.events, |event| {
        matches!(event, EngineEvent::ProfilesChanged { active: Some(name), .. } if name == "a")
    })
    .await;

    // Find the ProfilesChanged event
    let profiles_changed = events.iter().find_map(|event| match event {
        EngineEvent::ProfilesChanged { profiles, active } => {
            Some((profiles.clone(), active.clone()))
        }
        _ => None,
    });
    assert!(
        profiles_changed.is_some(),
        "No ProfilesChanged event emitted: {events:#?}"
    );
    let (profiles, active) = profiles_changed.unwrap();
    assert_eq!(active, Some("a".into()));
    assert!(profiles.contains(&"a".into()));
    assert!(profiles.contains(&"b".into()));

    // Select profile "b" - should emit another ProfilesChanged
    let mut attachment2 = engine.attach().unwrap();
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "b".into(),
        )))
        .unwrap();

    let events2 = collect_until(&mut attachment2.events, |event| {
        matches!(event, EngineEvent::ProfilesChanged { active: Some(name), .. } if name == "b")
    })
    .await;

    let profiles_changed2 = events2.iter().find_map(|event| match event {
        EngineEvent::ProfilesChanged { profiles, active } => {
            Some((profiles.clone(), active.clone()))
        }
        _ => None,
    });
    assert!(
        profiles_changed2.is_some(),
        "No ProfilesChanged event emitted for second selection: {events2:#?}"
    );
    let (_, active2) = profiles_changed2.unwrap();
    assert_eq!(active2, Some("b".into()));

    // Select None (default profile) - should emit ProfilesChanged with active: None
    let mut attachment3 = engine.attach().unwrap();
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(None))
        .unwrap();

    let events3 = collect_until(&mut attachment3.events, |event| {
        matches!(event, EngineEvent::ProfilesChanged { active: None, .. })
    })
    .await;

    let profiles_changed3 = events3.iter().find_map(|event| match event {
        EngineEvent::ProfilesChanged {
            profiles: _,
            active,
        } => Some(active.clone()),
        _ => None,
    });
    assert!(
        profiles_changed3.is_some(),
        "No ProfilesChanged event emitted for None selection: {events3:#?}"
    );
    let active3 = profiles_changed3.unwrap();
    assert_eq!(active3, None);
}

/// A profile defined in `config.toml` -- a file patok does not write -- cannot be
/// renamed or deleted, and the refusal names the file. The same actions work for a
/// profile defined only in the local save target.
#[tokio::test]
async fn a_config_toml_profile_cannot_be_renamed_or_deleted_but_a_local_one_can() {
    let fixture = Fixture::new(TASKS);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon.profiles.global]\nbuilder_provider = \"claude\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.local_config(),
        "[daemon.profiles.local]\nbuilder_provider = \"claude\"\n",
    )
    .unwrap();
    let engine = Engine::new(
        defaults_config(&fixture),
        Arc::new(MockProvider::new(vec![])),
    );

    let error = engine
        .apply_profile_action(patok_core::settings::ProfileAction::Rename {
            from: "global".into(),
            to: "renamed".into(),
        })
        .unwrap_err();
    assert!(error.contains("cannot be renamed"), "{error}");
    assert!(error.contains("config.toml"), "{error}");

    let error = engine
        .apply_profile_action(patok_core::settings::ProfileAction::Delete("global".into()))
        .unwrap_err();
    assert!(error.contains("cannot be deleted"), "{error}");
    assert!(error.contains("config.toml"), "{error}");

    // The same actions work for a profile defined only in the local file.
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Rename {
            from: "local".into(),
            to: "renamed".into(),
        })
        .unwrap();
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Delete(
            "renamed".into(),
        ))
        .unwrap();
    let text = local_config(&fixture);
    assert!(!text.contains("profiles"), "{text}");
    // The config.toml profile is untouched.
    assert!(
        std::fs::read_to_string(fixture.user_config())
            .unwrap()
            .contains("global")
    );
}

/// With `config.toml` setting a model, an agent list and a profile, clearing each
/// through the settings flow takes effect on reload -- the lower value does not come
/// back -- and the reload warns about nothing.
#[tokio::test]
async fn clearing_a_config_toml_value_through_the_menu_takes_effect() {
    let fixture = Fixture::new(TASKS);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    let global_text = "[daemon]\nbuilder_model = \"opus\"\nprofile = \"cheap\"\n\
         \n[daemon.profiles.cheap]\nbuilder_provider = \"claude\"\n\
         \n[[daemon.research_extra_agents]]\nprovider = \"codex\"\n";
    std::fs::write(fixture.user_config(), global_text).unwrap();
    let config = defaults_config(&fixture);
    let engine = Engine::new(config.clone(), Arc::new(MockProvider::new(vec![])));

    // Select the default profile: the config.toml selection must not come back.
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(None))
        .unwrap();
    assert_eq!(engine.settings().profile, None);
    assert!(local_config(&fixture).contains("profile = \"\""));

    // Clear the model and the agent list at the top level.
    engine
        .apply_settings_change("builder_model", SettingValue::Str(String::new()))
        .unwrap();
    assert_eq!(engine.settings().builder_model, None);
    engine
        .apply_settings_change("research_extra_agents", SettingValue::Agents(vec![]))
        .unwrap();
    assert!(engine.settings().research_extra_agents.is_empty());

    let saved = local_config(&fixture);
    assert!(saved.contains("builder_model = \"\""), "{saved}");
    assert!(saved.contains("research_extra_agents = []"), "{saved}");
    // The lower file is byte-identical.
    assert_eq!(
        std::fs::read_to_string(fixture.user_config()).unwrap(),
        global_text
    );
    // A fresh load of the same files takes the cleared values with no warnings.
    let loaded = patok_config::load_daemon(
        &config.config_files,
        &config.project_dir,
        &config.data_dir,
        &DaemonEnv::default(),
    );
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.settings.builder_model, None);
    assert!(loaded.settings.research_extra_agents.is_empty());
    assert_eq!(loaded.settings.profile, None);
}

/// T15.1: with a profile selected, a non-agent role setting saves into
/// `[daemon.profiles.<name>]` and leaves the top level unchanged -- the
/// engine's save routing follows `is_profile_key`.
#[tokio::test]
async fn a_role_setting_saves_into_the_selected_profile() {
    let fixture = Fixture::new(TASKS);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon.profiles.x]\nbuilder_provider = \"codex\"\n",
    )
    .unwrap();
    let config = defaults_config(&fixture);
    let engine = Engine::new(config.clone(), Arc::new(MockProvider::new(vec![])));

    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "x".into(),
        )))
        .unwrap();
    assert_eq!(engine.settings().profile.as_deref(), Some("x"));

    engine
        .apply_settings_change("plan_enabled", SettingValue::Bool(false))
        .unwrap();
    assert!(!engine.settings().plan_enabled);

    // The value lands in the profile table; the top level keeps only the
    // selection key.
    let saved = local_config(&fixture);
    let profiles_at = saved.find("[daemon.profiles.x]").expect("{saved}");
    let (top, profiles) = saved.split_at(profiles_at);
    assert!(profiles.contains("plan_enabled = false"), "{saved}");
    assert!(!top.contains("plan_enabled"), "{saved}");

    // A fresh load agrees: the profile sets the key, the top level does not.
    let loaded = patok_config::load_daemon(
        &config.config_files,
        &config.project_dir,
        &config.data_dir,
        &DaemonEnv::default(),
    );
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert!(
        loaded.profiles["x"]
            .keys
            .iter()
            .any(|k| k == "plan_enabled"),
        "{:?}",
        loaded.profiles["x"].keys
    );
    assert!(!loaded.default_keys.iter().any(|k| k == "plan_enabled"));
    assert!(!loaded.settings.plan_enabled);
}

/// T15.1: `run_mode` stays outside profiles: with a profile selected it still
/// saves to the top-level `[daemon]` table, while a role setting saves into
/// the profile.
#[tokio::test]
async fn run_mode_still_saves_to_the_top_level_with_a_profile_selected() {
    let fixture = Fixture::new(TASKS);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon.profiles.x]\nbuilder_provider = \"codex\"\n",
    )
    .unwrap();
    let config = defaults_config(&fixture);
    let engine = Engine::new(config.clone(), Arc::new(MockProvider::new(vec![])));

    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "x".into(),
        )))
        .unwrap();

    // A role setting first, so the local file carries a profile table to
    // compare the top level against.
    engine
        .apply_settings_change("plan_enabled", SettingValue::Bool(false))
        .unwrap();
    engine
        .apply_settings_change("run_mode", SettingValue::Str("continuous".into()))
        .unwrap();
    assert_eq!(engine.settings().run_mode, RunMode::Continuous);

    let saved = local_config(&fixture);
    let profiles_at = saved.find("[daemon.profiles.x]").expect("{saved}");
    let (top, profiles) = saved.split_at(profiles_at);
    assert!(top.contains("run_mode = \"continuous\""), "{saved}");
    assert!(!top.contains("plan_enabled"), "{saved}");
    assert!(profiles.contains("plan_enabled = false"), "{saved}");
    assert!(!profiles.contains("run_mode"), "{saved}");

    let loaded = patok_config::load_daemon(
        &config.config_files,
        &config.project_dir,
        &config.data_dir,
        &DaemonEnv::default(),
    );
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.settings.run_mode, RunMode::Continuous);
    assert!(!loaded.settings.plan_enabled);
}

/// T15.1: adding a profile copies the non-agent role settings too -- from the
/// top-level values when no profile is active, and from the active profile
/// plus the top-level values when one is.
#[tokio::test]
async fn adding_a_profile_copies_the_role_settings() {
    // From the top-level values: no profile is active.
    let fixture = Fixture::new(TASKS);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon]\nplan_enabled = false\ndiscovery_cooldown_secs = 600\n",
    )
    .unwrap();
    let config = defaults_config(&fixture);
    let engine = Engine::new(config.clone(), Arc::new(MockProvider::new(vec![])));

    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Add("copied".into()))
        .unwrap();

    let saved = local_config(&fixture);
    let profiles_at = saved.find("[daemon.profiles.copied]").expect("{saved}");
    let profiles = &saved[profiles_at..];
    assert!(profiles.contains("plan_enabled = false"), "{saved}");
    assert!(
        profiles.contains("discovery_cooldown_secs = 600"),
        "{saved}"
    );

    let loaded = patok_config::load_daemon(
        &config.config_files,
        &config.project_dir,
        &config.data_dir,
        &DaemonEnv::default(),
    );
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    for key in ["plan_enabled", "discovery_cooldown_secs"] {
        assert!(
            loaded.profiles["copied"].keys.iter().any(|k| k == key),
            "{key}: {:?}",
            loaded.profiles["copied"].keys
        );
    }

    // From an active profile: the profile's own keys plus the top-level ones.
    let fixture = Fixture::new(TASKS);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon]\nprofile = \"x\"\nreview_fix_rounds = 5\n\n[daemon.profiles.x]\nplan_enabled = false\n",
    )
    .unwrap();
    let config = defaults_config(&fixture);
    let engine = Engine::new(config.clone(), Arc::new(MockProvider::new(vec![])));

    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Add("copied".into()))
        .unwrap();

    let saved = local_config(&fixture);
    let profiles_at = saved.find("[daemon.profiles.copied]").expect("{saved}");
    let profiles = &saved[profiles_at..];
    assert!(profiles.contains("plan_enabled = false"), "{saved}");
    assert!(profiles.contains("review_fix_rounds = 5"), "{saved}");

    let loaded = patok_config::load_daemon(
        &config.config_files,
        &config.project_dir,
        &config.data_dir,
        &DaemonEnv::default(),
    );
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    for key in ["plan_enabled", "review_fix_rounds"] {
        assert!(
            loaded.profiles["copied"].keys.iter().any(|k| k == key),
            "{key}: {:?}",
            loaded.profiles["copied"].keys
        );
    }
}

// ============================================================================
// T15.2: a profile switch applies at the task or group boundary
// ============================================================================

/// The config text for the profile-switch tests: two profiles with different
/// builder models, the given groupwise settings, sprint mode, no plan or
/// review, and zero pauses. `groupwise` goes at the top level and
/// `old_profile` holds extra keys for the `old` profile. `groupwise_review`
/// is set explicitly (it defaults to on, which would defer every switch).
fn profile_switch_config(groupwise: &str, old_profile: &str) -> String {
    format!(
        "[daemon]\nprofile = \"old\"\nplan_enabled = false\nreview_in_loop = false\nrun_mode = \"sprint\"\npause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\n{groupwise}\n\
         [daemon.profiles.old]\nbuilder_model = \"old-model\"\n{old_profile}\
         [daemon.profiles.new]\nbuilder_model = \"new-model\"\n"
    )
}

/// A builder script that sleeps first (so the test can switch profiles
/// mid-session) and then writes its file.
fn sleeping_builder(path: &str, sleep_ms: u64) -> Vec<Step> {
    vec![
        Step::Sleep(Duration::from_millis(sleep_ms)),
        Step::WriteFile {
            path: path.into(),
            contents: format!("{path}\n"),
        },
        Step::Event(AgentEvent::Result {
            text: "Done.\n\n## Build Claims\n## Files Changed\n## Verification Results\n\n## Claims\n- [ ] done\n\n## Wire-Up Evidence\nN/A\n\n## Gaps and Assumptions\nnone\n".into(),
        }),
    ]
}

/// A plain builder script that writes its file.
fn plain_builder(path: &str) -> Vec<Step> {
    vec![
        Step::WriteFile {
            path: path.into(),
            contents: format!("{path}\n"),
        },
        Step::Event(AgentEvent::Result {
            text: "Done.\n\n## Build Claims\n## Files Changed\n## Verification Results\n\n## Claims\n- [ ] done\n\n## Wire-Up Evidence\nN/A\n\n## Gaps and Assumptions\nnone\n".into(),
        }),
    ]
}

/// Runs the profile-switch scenario: tasks T1.1, T1.2 (group 1) and T2.1
/// (group 2), a build on profile "old" whose first builder sleeps, a switch
/// to profile "new" mid-sleep, and the recorded builder models. The mock
/// provider reports model selection, so each session records its model.
/// Research sessions (the tasks are not classified Simple) are filtered out.
async fn run_profile_switch_scenario(groupwise: &str, old_profile: &str) -> Vec<Option<String>> {
    let tasks = "- [ ] T1.1: first\n- [ ] T1.2: second\n- [ ] T2.1: third\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        profile_switch_config(groupwise, old_profile),
    )
    .unwrap();

    let provider = MockProvider::per_session(vec![
        // T1.1 research (skipped for simple tasks; these descriptions are not).
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        sleeping_builder("one.txt", 1500),
        // T1.2 research.
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("two.txt"),
        // T2.1 research.
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("three.txt"),
    ])
    .with_model_selection(true);
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });
    let mut attachment = engine.attach().unwrap();

    engine.start_build().unwrap();
    // Wait until T1.1's builder is running (and sleeping).
    collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::TaskStarted { id, .. } if id == "T1.1"),
    )
    .await;
    // Give the builder a moment to enter its sleep.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Switch the profile mid-build.
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "new".into(),
        )))
        .unwrap();

    // Wait for the whole build to finish.
    collect_until(&mut attachment.events, is_phase_startup).await;

    // Only the builder sessions (labels T1.1, T1.2, T2.1) carry the model.
    recorded
        .sessions()
        .iter()
        .filter(|s| s.label.starts_with('T'))
        .map(|s| s.model.clone())
        .collect()
}

/// T15.2: with a groupwise option on only in the running settings (all three
/// off at the top level, `groupwise_review` on only in the `old` profile), a
/// profile switch mid-group waits for the next group: T1.2 (same group as
/// T1.1) still runs on the old profile, T2.1 (a new group) on the new one.
#[tokio::test]
async fn a_profile_switch_waits_for_the_next_group_when_the_running_settings_are_groupwise() {
    let models = run_profile_switch_scenario(
        "groupwise_review = false\ngroupwise_research = false\ngroupwise_plan = false\n",
        "groupwise_review = true\n",
    )
    .await;
    assert_eq!(
        models,
        vec![
            Some("old-model".to_string()),
            Some("old-model".to_string()),
            Some("new-model".to_string()),
        ]
    );
}

/// T15.2: with a groupwise option on only in the new settings, the switch
/// still waits for the next group.
#[tokio::test]
async fn a_profile_switch_waits_for_the_next_group_when_the_new_settings_are_groupwise() {
    // The running profile "old" has all groupwise off; the new profile "new"
    // turns groupwise_review on. The config text puts the groupwise keys at
    // the top level for "old" and inside the profile for "new".
    let tasks = "- [ ] T1.1: first\n- [ ] T1.2: second\n- [ ] T2.1: third\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon]\nprofile = \"old\"\nplan_enabled = false\nreview_in_loop = false\nrun_mode = \"sprint\"\npause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\ngroupwise_review = false\ngroupwise_research = false\ngroupwise_plan = false\n\
         [daemon.profiles.old]\nbuilder_model = \"old-model\"\n\
         [daemon.profiles.new]\nbuilder_model = \"new-model\"\ngroupwise_review = true\n",
    )
    .unwrap();

    let provider = MockProvider::per_session(vec![
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        sleeping_builder("one.txt", 1500),
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("two.txt"),
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("three.txt"),
    ])
    .with_model_selection(true);
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });
    let mut attachment = engine.attach().unwrap();

    engine.start_build().unwrap();
    collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::TaskStarted { id, .. } if id == "T1.1"),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "new".into(),
        )))
        .unwrap();

    collect_until(&mut attachment.events, is_phase_startup).await;

    let models: Vec<_> = recorded
        .sessions()
        .iter()
        .filter(|s| s.label.starts_with('T'))
        .map(|s| s.model.clone())
        .collect();
    assert_eq!(
        models,
        vec![
            Some("old-model".to_string()),
            Some("old-model".to_string()),
            Some("new-model".to_string()),
        ]
    );
}

/// T15.2: with all three groupwise options off in both the running and the
/// new settings, the switch applies at the very next task boundary.
#[tokio::test]
async fn a_profile_switch_applies_at_the_next_task_when_no_groupwise_option_is_on() {
    let models = run_profile_switch_scenario(
        "groupwise_review = false\ngroupwise_research = false\ngroupwise_plan = false\n",
        "",
    )
    .await;
    assert_eq!(
        models,
        vec![
            Some("old-model".to_string()),
            Some("new-model".to_string()),
            Some("new-model".to_string()),
        ]
    );
}

/// T15.2: a switched profile's role settings take effect at the boundary, and
/// a `run_mode` edit saved before the switch does not leak into the running
/// session -- `apply_profile_settings` copies only the profile keys.
#[tokio::test]
async fn a_switched_profiles_role_settings_apply_and_run_mode_does_not_leak() {
    let tasks = "- [ ] T1.1: first\n- [ ] T1.2: second\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    // Profile "old" runs with the review on; profile "new" turns it off.
    // The top level runs continuous, so a run_mode leak would end the session
    // after the queue empties instead of running the scheduled discovery.
    std::fs::write(
        fixture.user_config(),
        "[daemon]\nprofile = \"old\"\nplan_enabled = false\nrun_mode = \"continuous\"\npause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\ngroupwise_review = false\ngroupwise_research = false\ngroupwise_plan = false\n\
         [daemon.profiles.old]\nreview_in_loop = true\nskip_review_for_simple = false\n\
         [daemon.profiles.new]\nreview_in_loop = false\n",
    )
    .unwrap();

    let provider = MockProvider::per_session(vec![
        // T1.1 research.
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        sleeping_builder("one.txt", 1500),
        // T1.1's review (old profile: review on).
        vec![Step::Event(AgentEvent::Result {
            text: "Verdict: PASS\n\n{\"high\": [], \"medium\": [], \"low\": []}\n".into(),
        })],
        // T1.2 research.
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        // T1.2's builder (new profile: review off, so no review session follows).
        plain_builder("two.txt"),
        // The scheduled discovery round at the empty end (continuous mode
        // from the session snapshot, not the edited central run_mode).
        vec![Step::Event(AgentEvent::Result {
            text: "nothing worth doing".into(),
        })],
    ]);
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });
    let mut attachment = engine.attach().unwrap();

    engine.start_build().unwrap();
    collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::TaskStarted { id, .. } if id == "T1.1"),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Edit run_mode to sprint (a top-level, non-profile key) and switch the
    // profile, both mid-build.
    engine
        .apply_settings_change("run_mode", SettingValue::Str("sprint".into()))
        .unwrap();
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "new".into(),
        )))
        .unwrap();

    collect_until(&mut attachment.events, is_phase_startup).await;

    let sessions = recorded.sessions();
    let labels: Vec<_> = sessions.iter().map(|s| s.label.as_str()).collect();
    // T1.1 researches, builds and is reviewed (old profile); T1.2 researches
    // and builds without a review (new profile: review_in_loop = false took
    // effect at the boundary); the scheduled discovery round still runs, so
    // the session kept its snapshotted continuous run_mode -- the sprint edit
    // did not leak in.
    assert_eq!(
        labels,
        [
            "research",
            "T1.1",
            "review",
            "research",
            "T1.2",
            "discovery"
        ]
    );
}

/// T16.1: the config of a headless `--profile` scenario: the central profile
/// is `old`, all groupwise options are off, and the `new` profile carries
/// both the builder and the research model, so every session of a pinned
/// run records `new-model`.
fn pinned_profile_config() -> &'static str {
    "[daemon]\nprofile = \"old\"\nplan_enabled = false\nreview_in_loop = false\nrun_mode = \"sprint\"\npause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\ngroupwise_review = false\ngroupwise_research = false\ngroupwise_plan = false\n\
     [daemon.profiles.old]\nbuilder_model = \"old-model\"\n\
     [daemon.profiles.new]\nbuilder_model = \"new-model\"\nresearch_model = \"new-model\"\n"
}

/// The mock of a pinned-profile scenario: research and builder sessions for
/// the three tasks, then research and builder for one injected task (the
/// following unpinned build). Model selection is on, so every session
/// records the model the engine routed it to.
fn pinned_profile_provider() -> MockProvider {
    MockProvider::per_session(vec![
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("one.txt"),
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("two.txt"),
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("three.txt"),
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("four.txt"),
    ])
    .with_model_selection(true)
}

/// T16.1: a `--profile` session runs every task and role on the named
/// profile -- three tasks, research and builder sessions all record the new
/// profile's model, so the between-task `apply_profile_switch` never
/// reverted the session to the central profile. The central settings and
/// the config files stay untouched, and a following build without the
/// option runs on the central profile again.
#[tokio::test]
async fn a_pinned_profile_session_keeps_its_profile_across_tasks_and_persists_nothing() {
    let tasks = "- [ ] T1.1: first\n- [ ] T1.2: second\n- [ ] T2.1: third\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(fixture.user_config(), pinned_profile_config()).unwrap();
    // The project file selects the central profile too; the forced profile
    // must beat this config-file override.
    std::fs::write(fixture.project_config(), "[daemon]\nprofile = \"old\"\n").unwrap();
    let user_before = std::fs::read_to_string(fixture.user_config()).unwrap();
    let project_before = std::fs::read_to_string(fixture.project_config()).unwrap();

    let provider = pinned_profile_provider();
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });
    let mut attachment = engine.attach().unwrap();

    engine.start_sprint_build(Some("new")).unwrap();
    collect_until(&mut attachment.events, is_phase_startup).await;

    // Every research and builder session of the three tasks ran on the new
    // profile's model.
    let models: Vec<_> = recorded
        .sessions()
        .iter()
        .map(|s| s.model.clone())
        .collect();
    assert_eq!(models, vec![Some("new-model".to_string()); 6], "{models:?}");

    // The central settings, both config files and the local save target are
    // untouched: the profile applied to this session only.
    assert_eq!(engine.settings().profile.as_deref(), Some("old"));
    assert_eq!(
        std::fs::read_to_string(fixture.user_config()).unwrap(),
        user_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.project_config()).unwrap(),
        project_before
    );
    assert!(!fixture.local_config().exists());

    // A following build without the option runs on the central profile.
    engine.inject_task("fourth").await.unwrap();
    engine.start_sprint_build(None).unwrap();
    collect_until(&mut attachment.events, is_phase_startup).await;
    let models: Vec<_> = recorded
        .sessions()
        .iter()
        .skip(6)
        .map(|s| s.model.clone())
        .collect();
    // The central `old` profile sets no research model; its builder model
    // applies again.
    assert_eq!(
        models,
        vec![None, Some("old-model".to_string())],
        "{models:?}"
    );
}

/// T16.1: `default` as the forced profile means no profile: the session runs
/// on the top-level values, not on the centrally selected profile.
#[tokio::test]
async fn a_pinned_default_profile_runs_on_the_top_level_values() {
    let tasks = "- [ ] T1.1: first\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        "[daemon]\nprofile = \"old\"\nbuilder_model = \"top-model\"\nplan_enabled = false\nreview_in_loop = false\nrun_mode = \"sprint\"\npause_between_tasks_secs = 0\npause_between_agents_secs = 0\npause_between_cycles_secs = 0\n\
         [daemon.profiles.old]\nbuilder_model = \"old-model\"\n",
    )
    .unwrap();

    let provider =
        MockProvider::per_session(vec![plain_builder("one.txt")]).with_model_selection(true);
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });
    let mut attachment = engine.attach().unwrap();

    engine.start_sprint_build(Some("default")).unwrap();
    collect_until(&mut attachment.events, is_phase_startup).await;

    let models: Vec<_> = recorded
        .sessions()
        .iter()
        .map(|s| s.model.clone())
        .collect();
    // The research session (no top-level research model) then the builder on
    // the top-level model, not the central profile's.
    assert_eq!(
        models,
        vec![None, Some("top-model".to_string())],
        "{models:?}"
    );
    assert_eq!(engine.settings().profile.as_deref(), Some("old"));
}

/// T16.1: a central profile switch during a pinned session changes nothing
/// about the session: the between-task switch is skipped, so every task
/// still runs on the pinned profile's model even though the central profile
/// moved to a third one mid-build.
#[tokio::test]
async fn a_central_profile_switch_does_not_change_a_pinned_session() {
    let tasks = "- [ ] T1.1: first\n- [ ] T1.2: second\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.user_config(),
        format!(
            "{}\n[daemon.profiles.other]\nbuilder_model = \"other-model\"\nresearch_model = \"other-model\"\n",
            pinned_profile_config()
        ),
    )
    .unwrap();

    let provider = MockProvider::per_session(vec![
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        sleeping_builder("one.txt", 1500),
        vec![Step::Event(AgentEvent::Result {
            text: "research".into(),
        })],
        plain_builder("two.txt"),
    ])
    .with_model_selection(true);
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });
    let mut attachment = engine.attach().unwrap();

    engine.start_sprint_build(Some("new")).unwrap();
    collect_until(
        &mut attachment.events,
        |event| matches!(event, EngineEvent::TaskStarted { id, .. } if id == "T1.1"),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Switch the central profile to a third one mid-build; the pinned
    // session ignores it at the task boundary.
    engine
        .apply_profile_action(patok_core::settings::ProfileAction::Select(Some(
            "other".into(),
        )))
        .unwrap();

    collect_until(&mut attachment.events, is_phase_startup).await;

    let models: Vec<_> = recorded
        .sessions()
        .iter()
        .map(|s| s.model.clone())
        .collect();
    assert_eq!(models, vec![Some("new-model".to_string()); 4], "{models:?}");
}

/// T16.1: an unknown or empty profile name is rejected before any task
/// starts, the error lists the available profiles, no session is recorded
/// and the engine stays at its startup phase.
#[tokio::test]
async fn an_unknown_or_empty_profile_name_is_rejected_before_any_task() {
    let tasks = "- [ ] T1.1: first\n";
    let fixture = Fixture::new(tasks);
    std::fs::create_dir_all(fixture.user_config().parent().unwrap()).unwrap();
    std::fs::write(fixture.user_config(), pinned_profile_config()).unwrap();

    let provider = pinned_profile_provider();
    let recorded = provider.clone();
    let provider = Arc::new(provider);
    let config = fixture.config_review();
    let engine = Engine::configured_with_env(config, &DaemonEnv::default(), move |_kind| {
        Ok(provider.clone())
    });

    for name in ["nope", ""] {
        let error = engine
            .start_sprint_build(Some(name))
            .expect_err("an unknown profile name must be rejected");
        assert!(
            error.contains(&format!("profile \"{name}\" does not exist")),
            "the error names the profile: {error}"
        );
        assert!(
            error.contains("available profiles: default, new, old"),
            "the error lists the available profiles: {error}"
        );
    }
    assert!(
        recorded.sessions().is_empty(),
        "no session may run: {:?}",
        recorded.sessions()
    );
    // The engine never left its startup phase.
    let attachment = engine.attach().unwrap();
    assert_eq!(attachment.snapshot.phase, patok_core::event::Phase::Startup);
}
