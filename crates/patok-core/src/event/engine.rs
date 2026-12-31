//! The events the engine pushes to the shell after the initial snapshot.

use serde::{Deserialize, Serialize};

use std::collections::BTreeMap;

use crate::pipeline::PipelineState;
use crate::settings::{ApplyTiming, SettingValue};
use crate::task::Task;

use super::agent::{AgentEvent, AgentSlot};

/// Engine phases. Planning arrives with a later MVP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Startup,
    Running,
}

/// How a task or an agent session ended. The two vocabularies share
/// `failed` and `cancelled` and differ only in the success spelling:
/// [`EngineEvent::TaskFinished`] carries `Done`, [`EngineEvent::AgentFinished`]
/// carries `Finished` (the wire spellings are pinned by the tests below).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// A task completed; ticked and committed as `feat`.
    Done,
    /// A session ran to completion.
    Finished,
    /// Agent failed; progress committed as `WIP`, task stays pending.
    Failed,
    /// The agent was cancelled; nothing was committed.
    Cancelled,
}

pub type TaskOutcome = Outcome;
pub type SessionOutcome = Outcome;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

/// Everything the engine pushes to attached shells after the initial snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EngineEvent {
    PhaseChanged {
        phase: Phase,
    },
    TaskStarted {
        id: String,
        description: String,
    },
    Agent {
        event: AgentEvent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<AgentSlot>,
    },
    /// The engine's active agent changed: the plan stage's planner session, or the
    /// builder session running after it (T11.1). Replayed with the recent events so
    /// a reattaching shell shows the right agent. `started_ms` is the session's
    /// engine-recorded start as epoch milliseconds (T42.1); `0` means unknown, and
    /// a shell anchors its running timer on the value when it is set.
    AgentChanged {
        agent: String,
        #[serde(default)]
        started_ms: u64,
    },
    /// One agent session began (T78.1): the agent type name, the provider it runs
    /// on and the configured model when one exists. Emitted before the session is
    /// created, so a run that later fails or is interrupted still leaves its
    /// starting line. Replayed with the recent events, so the pair with
    /// [`EngineEvent::AgentFinished`] survives a reattach. `prompt` (T12.1) is
    /// the exact user prompt the session is sent: the shell prints it in the
    /// notice colour directly after the started line, so the operator sees what
    /// the agent was asked.
    AgentStarted {
        agent: String,
        provider: String,
        model: Option<String>,
        #[serde(default)]
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<AgentSlot>,
    },
    /// One agent session ended (T42.1): the agent type name, how it ended and the
    /// session's total duration. Replayed with the recent events, so a shell that
    /// attached late still shows the finished line.
    AgentFinished {
        agent: String,
        outcome: SessionOutcome,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<AgentSlot>,
    },
    /// One fan-out member finished all its sessions (T29.1): emitted once per
    /// member after its last session, so a shell can tell a new fan-out from
    /// a multipass reviewer's next pass and close the tab group once every
    /// member has reported. A blank or missing result counts as `Failed`.
    /// Never emitted for the orchestrator or a single agent.
    MemberFinished {
        member: u32,
        outcome: SessionOutcome,
    },
    /// The members of a multi-agent step have been announced and the engine
    /// waits for them (T29.3, SPEC section 7): emitted once per fan-out,
    /// after the members' started lines, with the member count. Maps to one
    /// status line in the main output stream, headless output and
    /// `orchestrator.log`; never shown on the agent member tabs. Never
    /// emitted for a single-agent step.
    AwaitingMembers {
        count: u32,
    },
    /// The task list as read from disk after the engine changed it.
    TasksChanged {
        tasks: Vec<Task>,
    },
    /// The planner started or finished.
    PlanningChanged {
        planning: bool,
    },
    /// A discovery round started or finished.
    DiscoveryChanged {
        discovering: bool,
    },
    /// A soft stop started or ended (D22.1): `pending` is true while the
    /// engine holds a cancellable soft stop. Emitted only when the soft-stop
    /// state flips, so a shell that attached mid-stop -- or a second shell
    /// while another requested the stop -- shows the same pending message
    /// and soft-stop buttons as the requester, and clears them when the stop
    /// is cancelled or completes. Replayed with the recent events; the
    /// attach snapshot's `soft_stop_pending` field carries the current state
    /// and wins over the replay.
    SoftStopChanged {
        pending: bool,
    },
    TaskFinished {
        id: String,
        outcome: TaskOutcome,
        commit: Option<String>,
    },
    /// A daemon-schema field's effective value changed: a
    /// settings change persisted by the engine, or a hand-edited config file picked up by
    /// the reload. Carries the field's post-merge, post-normalization value and when it
    /// takes effect, so the shell stays in sync without re-deriving either.
    ConfigChanged {
        field: String,
        value: SettingValue,
        timing: ApplyTiming,
    },
    /// The pipeline rail changed: the full state
    /// replaces the previous one. Replayed with the recent events so a
    /// reattaching shell shows the right rail.
    PipelineChanged {
        state: PipelineState,
    },
    /// One provider's model discovery state changed; it replaces that provider's
    /// previous state. The provider slug is `catalog.provider`.
    ModelCatalogChanged {
        catalog: ProviderCatalog,
    },
    /// The override source map changed: carries the full map of daemon field keys
    /// to their override source names. Emitted when override sources change (e.g.,
    /// when a config file is reloaded or environment variables change), even if
    /// the effective values are unchanged. Replayed with recent events so a
    /// reattaching shell sees the current override state.
    OverridesChanged {
        #[serde(default)]
        overrides: BTreeMap<String, String>,
    },
    /// The profile list or active profile changed: emitted when profiles are
    /// added, renamed, deleted, or the active profile is selected. Replayed
    /// with recent events so a reattaching shell sees the current profile state.
    ProfilesChanged {
        /// All profile names, sorted.
        #[serde(default)]
        profiles: Vec<String>,
        /// The currently active profile name, or `None` for the default profile.
        #[serde(default)]
        active: Option<String>,
    },
    Notice {
        level: NoticeLevel,
        text: String,
    },
}

impl EngineEvent {
    /// The event name carried in the proto's `Event.kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::PhaseChanged { .. } => "phase_changed",
            Self::TaskStarted { .. } => "task_started",
            Self::Agent { .. } => "agent",
            Self::AgentChanged { .. } => "agent_changed",
            Self::AgentStarted { .. } => "agent_started",
            Self::AgentFinished { .. } => "agent_finished",
            Self::MemberFinished { .. } => "member_finished",
            Self::AwaitingMembers { .. } => "awaiting_members",
            Self::TasksChanged { .. } => "tasks_changed",
            Self::PlanningChanged { .. } => "planning_changed",
            Self::DiscoveryChanged { .. } => "discovery_changed",
            Self::SoftStopChanged { .. } => "soft_stop_changed",
            Self::TaskFinished { .. } => "task_finished",
            Self::ConfigChanged { .. } => "config_changed",
            Self::PipelineChanged { .. } => "pipeline_changed",
            Self::ModelCatalogChanged { .. } => "model_catalog_changed",
            Self::OverridesChanged { .. } => "overrides_changed",
            Self::ProfilesChanged { .. } => "profiles_changed",
            Self::Notice { .. } => "notice",
        }
    }

    pub fn to_payload(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("engine events always serialise")
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(payload)
    }
}

/// A provider's model discovery status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCatalogStatus {
    #[default]
    NotDiscovered,
    Pending,
    Ready,
    Failed,
}

/// One discovered model. Mirrors `patok_providers::DiscoveredModel`, which core
/// cannot name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub listed: bool,
}

/// One provider's model discovery state. `provider` is the canonical slug
/// (`claude`, `codex`, `vibe`), because core cannot name `ProviderName`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCatalog {
    pub provider: String,
    #[serde(default)]
    pub status: ModelCatalogStatus,
    /// Why discovery failed; empty unless `Failed`.
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub models: Vec<CatalogModel>,
}

/// Full engine state at attach time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub project_dir: String,
    pub phase: Phase,
    pub tasks: Vec<Task>,
    pub current_task: Option<String>,
    /// A planning run is active.
    #[serde(default)]
    pub planning: bool,
    /// A discovery round is active.
    #[serde(default)]
    pub discovering: bool,
    /// Name of the active provider (empty when the engine has none).
    #[serde(default)]
    pub provider: String,
    /// The configured model name (empty when the provider picks its own default).
    #[serde(default)]
    pub model: String,
    /// The engine-reported daemon readout: every registry field with its effective value
    /// (T15.1's settings overlay renders its rows from this map, and updates them from
    /// `ConfigChanged` events).
    #[serde(default)]
    pub settings: BTreeMap<String, SettingValue>,
    /// Override sources for daemon settings: maps field keys to the source name
    /// (the project's "patok.config.toml" or an environment variable name; the user
    /// files `config.toml` and `config.local.toml` are never override sources).
    #[serde(default)]
    pub overrides: BTreeMap<String, String>,
    /// All profile names defined across config files, sorted. Empty if no profiles exist.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// The currently active profile name, or `None` for the default profile.
    #[serde(default)]
    pub profile: Option<String>,
    /// The pipeline rail: the enabled stage tiles in order
    /// plus the three standalone tiles, as the engine computed it at attach time.
    #[serde(default)]
    pub pipeline: PipelineState,
    /// Every provider's discovery state at attach time; later changes arrive as
    /// `ModelCatalogChanged`.
    #[serde(default)]
    pub model_catalog: Vec<ProviderCatalog>,
    /// A soft stop is pending (D22.1): no new unit of work starts once the
    /// running one ends, and the stop is cancellable. An attaching shell
    /// shows the pending message and the soft-stop buttons from this flag,
    /// so it sees the same state as the shell that requested the stop.
    #[serde(default)]
    pub soft_stop_pending: bool,
    /// Recent events (bounded), replayed so a reattaching shell sees the running agent's output.
    pub recent: Vec<EngineEvent>,
}

impl Snapshot {
    pub fn to_state(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("snapshots always serialise")
    }

    pub fn from_state(state: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{Stage, Tile, TileStatus};

    #[test]
    fn engine_event_payload_round_trips() {
        let event = EngineEvent::Agent {
            event: AgentEvent::ToolUse {
                name: "Bash".into(),
                input: "ls".into(),
            },
            slot: None,
        };
        assert_eq!(event.kind(), "agent");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn config_changed_round_trips_with_kind() {
        let event = EngineEvent::ConfigChanged {
            field: "agent_timeout_secs".into(),
            value: SettingValue::Uint(120),
            timing: ApplyTiming::NextUnitOfWork,
        };
        assert_eq!(event.kind(), "config_changed");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn agent_finished_round_trips_with_kind() {
        let event = EngineEvent::AgentFinished {
            agent: "builder".into(),
            outcome: SessionOutcome::Failed,
            duration_ms: 125_000,
            slot: None,
        };
        assert_eq!(event.kind(), "agent_finished");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn member_finished_round_trips_with_kind() {
        let event = EngineEvent::MemberFinished {
            member: 2,
            outcome: SessionOutcome::Failed,
        };
        assert_eq!(event.kind(), "member_finished");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
        let json = String::from_utf8(event.to_payload()).unwrap();
        assert!(json.contains(r#""kind":"member_finished""#), "{json}");
        assert!(json.contains(r#""member":2"#), "{json}");
    }

    #[test]
    fn awaiting_members_round_trips_with_kind() {
        let event = EngineEvent::AwaitingMembers { count: 3 };
        assert_eq!(event.kind(), "awaiting_members");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
        let json = String::from_utf8(event.to_payload()).unwrap();
        assert!(json.contains(r#""kind":"awaiting_members""#), "{json}");
        assert!(json.contains(r#""count":3"#), "{json}");
    }

    #[test]
    fn the_outcome_wire_spellings_stay_pinned() {
        let task = EngineEvent::TaskFinished {
            id: "T1.1".into(),
            outcome: TaskOutcome::Done,
            commit: None,
        };
        let json = String::from_utf8(task.to_payload()).unwrap();
        assert!(json.contains(r#""outcome":"done""#), "{json}");
        let agent = EngineEvent::AgentFinished {
            agent: "builder".into(),
            outcome: SessionOutcome::Finished,
            duration_ms: 1,
            slot: None,
        };
        let json = String::from_utf8(agent.to_payload()).unwrap();
        assert!(json.contains(r#""outcome":"finished""#), "{json}");
    }

    #[test]
    fn an_agent_changed_without_started_ms_decodes_as_unknown() {
        let legacy = r#"{"kind":"agent_changed","agent":"planner"}"#;
        let event = EngineEvent::from_payload(legacy.as_bytes()).unwrap();
        assert_eq!(
            event,
            EngineEvent::AgentChanged {
                agent: "planner".into(),
                started_ms: 0,
            }
        );
    }

    #[test]
    fn an_agent_changed_carries_the_session_start() {
        let event = EngineEvent::AgentChanged {
            agent: "builder".into(),
            started_ms: 1_700_000_000_000,
        };
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn snapshot_round_trips_with_the_settings_readout() {
        let snapshot = Snapshot {
            project_dir: "/p".into(),
            phase: Phase::Startup,
            tasks: vec![],
            current_task: None,
            planning: false,
            discovering: false,
            provider: "claude".into(),
            model: String::new(),
            settings: [("run_mode".to_string(), SettingValue::Str("sprint".into()))]
                .into_iter()
                .collect(),
            overrides: BTreeMap::new(),
            profiles: vec![],
            profile: None,
            pipeline: PipelineState::today(),
            model_catalog: vec![ProviderCatalog {
                provider: "codex".into(),
                status: ModelCatalogStatus::Ready,
                error: String::new(),
                models: vec![CatalogModel {
                    id: "gpt".into(),
                    display_name: None,
                    listed: true,
                }],
            }],
            soft_stop_pending: false,
            recent: vec![],
        };
        let decoded = Snapshot::from_state(&snapshot.to_state()).unwrap();
        assert_eq!(decoded, snapshot);
        assert_eq!(
            decoded.settings.get("run_mode"),
            Some(&SettingValue::Str("sprint".into()))
        );
        assert_eq!(decoded.model_catalog.len(), 1);
    }

    #[test]
    fn pipeline_changed_round_trips_with_kind() {
        let event = EngineEvent::PipelineChanged {
            state: PipelineState {
                stages: vec![Tile {
                    stage: Stage::Build,
                    status: TileStatus::Active,
                }],
                ..PipelineState::today()
            },
        };
        assert_eq!(event.kind(), "pipeline_changed");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn an_old_snapshot_without_the_settings_field_still_decodes() {
        let legacy = concat!(
            r#"{"project_dir":"/p","phase":"startup","tasks":[],"current_task":null,"#,
            r#""recent":[]}"#
        );
        let snapshot = Snapshot::from_state(legacy.as_bytes()).unwrap();
        assert_eq!(snapshot.project_dir, "/p");
        assert!(snapshot.settings.is_empty());
        assert!(snapshot.model_catalog.is_empty());
        assert!(!snapshot.soft_stop_pending);
    }

    #[test]
    fn soft_stop_changed_round_trips_with_kind() {
        for pending in [true, false] {
            let event = EngineEvent::SoftStopChanged { pending };
            assert_eq!(event.kind(), "soft_stop_changed");
            assert_eq!(
                EngineEvent::from_payload(&event.to_payload()).unwrap(),
                event
            );
        }
        let json =
            String::from_utf8(EngineEvent::SoftStopChanged { pending: true }.to_payload()).unwrap();
        assert!(json.contains(r#""kind":"soft_stop_changed""#), "{json}");
        assert!(json.contains(r#""pending":true"#), "{json}");

        // The snapshot field round-trips too, so an attach during a pending
        // soft stop carries the state.
        let snapshot = Snapshot {
            project_dir: "/p".into(),
            phase: Phase::Running,
            tasks: vec![],
            current_task: None,
            planning: false,
            discovering: false,
            provider: String::new(),
            model: String::new(),
            settings: BTreeMap::new(),
            overrides: BTreeMap::new(),
            profiles: vec![],
            profile: None,
            pipeline: PipelineState::today(),
            model_catalog: vec![],
            soft_stop_pending: true,
            recent: vec![],
        };
        let decoded = Snapshot::from_state(&snapshot.to_state()).unwrap();
        assert!(decoded.soft_stop_pending);
    }

    #[test]
    fn model_catalog_changed_round_trips_with_kind() {
        let failed = EngineEvent::ModelCatalogChanged {
            catalog: ProviderCatalog {
                provider: "claude".into(),
                status: ModelCatalogStatus::Failed,
                error: "binary missing".into(),
                models: vec![],
            },
        };
        let ready = EngineEvent::ModelCatalogChanged {
            catalog: ProviderCatalog {
                provider: "codex".into(),
                status: ModelCatalogStatus::Ready,
                error: String::new(),
                models: vec![
                    CatalogModel {
                        id: "a".into(),
                        display_name: Some("A".into()),
                        listed: true,
                    },
                    CatalogModel {
                        id: "b".into(),
                        display_name: None,
                        listed: false,
                    },
                ],
            },
        };
        for event in [failed, ready] {
            assert_eq!(event.kind(), "model_catalog_changed");
            assert_eq!(
                EngineEvent::from_payload(&event.to_payload()).unwrap(),
                event
            );
        }
    }

    #[test]
    fn the_model_catalog_status_wire_spellings_stay_pinned() {
        for (status, spelling) in [
            (ModelCatalogStatus::NotDiscovered, "not_discovered"),
            (ModelCatalogStatus::Pending, "pending"),
            (ModelCatalogStatus::Ready, "ready"),
            (ModelCatalogStatus::Failed, "failed"),
        ] {
            let event = EngineEvent::ModelCatalogChanged {
                catalog: ProviderCatalog {
                    provider: "claude".into(),
                    status,
                    ..ProviderCatalog::default()
                },
            };
            let json = String::from_utf8(event.to_payload()).unwrap();
            assert!(
                json.contains(&format!(r#""status":"{spelling}""#)),
                "{json}"
            );
        }
    }

    #[test]
    fn profiles_changed_round_trips_with_kind() {
        let event = EngineEvent::ProfilesChanged {
            profiles: vec!["alpha".into(), "beta".into()],
            active: Some("beta".into()),
        };
        assert_eq!(event.kind(), "profiles_changed");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn profiles_changed_with_empty_list_round_trips() {
        let event = EngineEvent::ProfilesChanged {
            profiles: vec![],
            active: None,
        };
        assert_eq!(event.kind(), "profiles_changed");
        assert_eq!(
            EngineEvent::from_payload(&event.to_payload()).unwrap(),
            event
        );
    }

    #[test]
    fn snapshot_round_trips_with_profile_fields() {
        let snapshot = Snapshot {
            project_dir: "/p".into(),
            phase: Phase::Startup,
            tasks: vec![],
            current_task: None,
            planning: false,
            discovering: false,
            provider: "claude".into(),
            model: String::new(),
            settings: [("run_mode".to_string(), SettingValue::Str("sprint".into()))]
                .into_iter()
                .collect(),
            overrides: BTreeMap::new(),
            profiles: vec!["alpha".into(), "beta".into()],
            profile: Some("beta".into()),
            pipeline: PipelineState::today(),
            model_catalog: vec![],
            soft_stop_pending: false,
            recent: vec![],
        };
        let decoded = Snapshot::from_state(&snapshot.to_state()).unwrap();
        assert_eq!(decoded.profiles, snapshot.profiles);
        assert_eq!(decoded.profile, snapshot.profile);
    }
}
