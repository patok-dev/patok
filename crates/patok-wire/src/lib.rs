//! The settings-change wire mapping, in both directions, generated from one list
//! (finding 10 of the structure review).
//!
//! `from_proto` (the engine direction: a wire change onto its `[daemon]` key and
//! value) and `to_proto` (the shell direction: a key and value onto the typed wire
//! case) used to be two hand-maintained matches in two crates, so every setting
//! needed a hand-written arm in each and the two could drift apart. Both are
//! generated here from a single key-to-case list, the `daemon_wire_table!`
//! invocation below: the `from_proto` match is exhaustive over the proto oneof, so a
//! proto case without a list line fails the build; the cross-crate drift test in
//! `patok-tui` (`every_daemon_field_has_an_overlay_row_and_round_trips_the_wire`)
//! closes the other side, asserting every core registry field round-trips its key
//! and value through both mappers. The agent-role table and the proto/core enum
//! bridges (provider, run mode, accept policy) live here too, in one place instead
//! of mirrored across the engine and the shell.
//!
//! The model catalog (proto <-> core) for the attach snapshot and its change event
//! lives here too, and so does the `DiscoverModels` command mapping (T8.1).
//!
//! Adding a daemon setting is the `daemon_table!` entry in `patok-config`, the proto
//! oneof field, and one line in the list below -- nothing else on the wire.

use patok_config::{
    AcceptPolicy as CoreAcceptPolicy, AgentEntry, EnumSpelling, RunMode as CoreRunMode,
    SettingValue,
};
use patok_core::event::{CatalogModel, ModelCatalogStatus, ProviderCatalog, SessionOutcome};
use patok_proto::command_request;
use patok_proto::settings_change::Change;
use patok_proto::{
    AcceptPolicy, CatalogModel as ProtoCatalogModel, DiscoverModels, ExtraAgentEntry,
    MemberFinished as ProtoMemberFinished, MemberOutcome,
    ModelCatalogStatus as ProtoModelCatalogStatus, Provider, ProviderModelCatalog, Role,
    RoleExtraAgents, RoleModel, RoleProvider, RunMode,
};
use patok_providers::ProviderName;

/// The agent-role table, generated from one list: the config spelling of every proto
/// role (`role_name`, the `<role>_model` / `<role>_provider` key prefix direction)
/// and its inverse `role_of`. All nine roles carry a name so the orchestrator seats
/// and `Unspecified` flow through `from_proto` onto unregistered keys and the
/// persist layer rejects them uniformly; `role_of` answers only the prefixes the
/// registry keys slice off, so the extra spellings are unobservable there.
macro_rules! wire_roles {
    (name [$($name_acc:tt)*] of [$($of_acc:tt)*]) => {
        /// The config spelling of a pipeline role, as the `<role>_model` /
        /// `<role>_provider` keys are written on disk.
        fn role_name(role: Role) -> &'static str {
            match role {
                $($name_acc)*
            }
        }

        /// The proto role of a config role spelling, the prefix of a
        /// `<role>_model` / `<role>_provider` key.
        fn role_of(name: &str) -> Result<Role, String> {
            match name {
                $($of_acc)*
                _ => Err(format!("unknown agent role `{name}`")),
            }
        }
    };
    (
        name [$($name_acc:tt)*] of [$($of_acc:tt)*]
        [$variant:ident $spelling:literal]
        $($rest:tt)*
    ) => {
        wire_roles! {
            name [$($name_acc)* Role::$variant => $spelling,]
            of [$($of_acc)* $spelling => Ok(Role::$variant),]
            $($rest)*
        }
    };
}

wire_roles! {
    name [] of []
    [Unspecified "unspecified"]
    [Research "research"]
    [Planner "planner"]
    [Builder "builder"]
    [Reviewer "reviewer"]
    [Discovery "discovery"]
    [LearningExtraction "learning_extraction"]
    [Orchestrator "orchestrator"]
    [OrchestratorProposer "orchestrator_proposer"]
    [OrchestratorReviewer "orchestrator_reviewer"]
}

/// The enum value of a raw wire number; the zero value when the number is outside the
/// enum (only possible from a mismatched client, since this is an internal protocol).
fn of<T>(raw: i32) -> T
where
    T: Default + TryFrom<i32>,
{
    T::try_from(raw).unwrap_or_default()
}

/// The core config enum of a wire provider, whose `as_str` supplies the spelling.
fn core_provider(provider: Provider) -> ProviderName {
    match provider {
        Provider::Claude => ProviderName::Claude,
        Provider::Codex => ProviderName::Codex,
        Provider::Vibe => ProviderName::Vibe,
    }
}

/// The canonical config spelling of a provider.
fn provider_name(provider: Provider) -> &'static str {
    core_provider(provider).as_str()
}

/// The core config enum of a wire run mode, whose `as_str` supplies the spelling.
fn core_run_mode(mode: RunMode) -> CoreRunMode {
    match mode {
        RunMode::Sprint => CoreRunMode::Sprint,
        RunMode::Continuous => CoreRunMode::Continuous,
    }
}

fn run_mode_name(mode: RunMode) -> &'static str {
    core_run_mode(mode).as_str()
}

/// The core config enum of a wire accept policy, whose `as_str` supplies the
/// spelling.
fn core_accept_policy(policy: AcceptPolicy) -> CoreAcceptPolicy {
    match policy {
        AcceptPolicy::NoHigh => CoreAcceptPolicy::NoHigh,
        AcceptPolicy::NoHighMedium => CoreAcceptPolicy::NoHighMedium,
        AcceptPolicy::NoFindings => CoreAcceptPolicy::NoFindings,
    }
}

fn accept_policy_name(policy: AcceptPolicy) -> &'static str {
    core_accept_policy(policy).as_str()
}

/// The wire enum of a core run mode.
fn proto_run_mode(mode: CoreRunMode) -> RunMode {
    match mode {
        CoreRunMode::Sprint => RunMode::Sprint,
        CoreRunMode::Continuous => RunMode::Continuous,
    }
}

/// The wire enum of a provider's canonical spelling; unknown text is a
/// user-facing rejection. Only canonical spellings travel the wire (aliases
/// are a TOML-only concern), so this uses the trait's canonical parse, not
/// the alias-aware `ProviderName::parse`.
fn provider_of(name: &str) -> Result<Provider, String> {
    <ProviderName as EnumSpelling>::parse(name)
        .map(proto_provider)
        .ok_or_else(|| format!("`provider` must be a provider name, got {name:?}"))
}

/// The wire enum of a core provider name.
fn proto_provider(name: ProviderName) -> Provider {
    match name {
        ProviderName::Claude => Provider::Claude,
        ProviderName::Codex => Provider::Codex,
        ProviderName::Vibe => Provider::Vibe,
    }
}

/// The `from_proto` match arms, accumulated one list entry at a time: each step
/// appends the entry's match arm (per-role entries contribute none -- the two role
/// arms carry no per-entry data and are written once in the base arm) and recurses;
/// the base arm emits the whole match, exhaustive over the proto oneof.
///
/// The entry shapes name what the wire case carries: `bool`, `uint`, `float`, `text`,
/// `provider`, `run_mode` and `accept_policy` (each with its key literal and proto
/// case), and the two per-role shapes `role_model` / `role_provider` with their key
/// literals. A proto case missing from the list is a non-exhaustive match: a compile
/// error, not a silent gap.
macro_rules! wire_from_proto {
    ($str:ident, $change:ident, arms [$($acc:tt)*]) => {
        match $change {
            Change::RoleModel(role) => (
                format!("{}_model", role_name(of(role.role))),
                $str(&role.model),
            ),
            Change::RoleProvider(role) => (
                format!("{}_provider", role_name(of(role.role))),
                $str(provider_name(of(role.provider))),
            ),
            Change::RoleExtraAgents(agents) => {
                let role_name = role_name(of(agents.role));
                let agents_list: Vec<AgentEntry> = agents
                    .agents
                    .iter()
                    .map(|a| AgentEntry {
                        provider: provider_name(of(a.provider)).to_string(),
                        model: a.model.clone(),
                    })
                    .collect();
                (format!("{}_extra_agents", role_name), SettingValue::Agents(agents_list))
            }
            $($acc)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [bool $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), SettingValue::Bool(*v)),]
            $($rest)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [uint $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), SettingValue::Uint(u64::from(*v))),]
            $($rest)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [float $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), SettingValue::Float(*v)),]
            $($rest)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [text $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), $str(v)),]
            $($rest)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [provider $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), $str(provider_name(of(*v)))),]
            $($rest)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [run_mode $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), $str(run_mode_name(of(*v)))),]
            $($rest)*
        }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [accept_policy $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_from_proto! {
            $str, $change,
            arms [$($acc)* Change::$case(v) => ($k.into(), $str(accept_policy_name(of(*v)))),]
            $($rest)*
        }
    };
    // The per-role entries carry no per-entry data: the arms above cover them.
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [role_model $k:literal] $($rest:tt)*
    ) => {
        wire_from_proto! { $str, $change, arms [$($acc)*] $($rest)* }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [role_provider $k:literal] $($rest:tt)*
    ) => {
        wire_from_proto! { $str, $change, arms [$($acc)*] $($rest)* }
    };
    (
        $str:ident, $change:ident, arms [$($acc:tt)*]
        [role_agents $k:literal] $($rest:tt)*
    ) => {
        wire_from_proto! { $str, $change, arms [$($acc)*] $($rest)* }
    };
}

/// The `to_proto` match arms, accumulated one list entry at a time: each step
/// appends the entry's key-matched arm (the per-role arms slice the role prefix off
/// the key, so the key and its role cannot disagree) and recurses; the base arm
/// emits the whole match with the catch-all rejection. Only the registered entries
/// reach this muncher, so the deliberately unregistered keys stay rejected with
/// "no settings-change case" exactly as before.
macro_rules! wire_to_proto {
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
    ) => {
        match $field {
            $($acc)*
            other => return Err(format!("no settings-change case for `{other}`")),
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [bool $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)* $k => Change::$case($boolean()?),]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [uint $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)* $k => Change::$case($uint()?),]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [float $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)*
                $k => Change::$case(match $value {
                    SettingValue::Float(f) => f,
                    _ => return $wrong("a number"),
                }),
            ]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [text $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)* $k => Change::$case($string()?),]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [provider $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)* $k => Change::$case(provider_of(&$string()?)? as i32),]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [run_mode $k:literal $case:ident] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)*
                $k => {
                    let mode = CoreRunMode::parse(&$string()?).ok_or_else(|| {
                        format!("`{}` must be one of {}", $k, CoreRunMode::accepted_spellings())
                    })?;
                    Change::$case(proto_run_mode(mode) as i32)
                },
            ]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [role_model $k:literal] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)*
                $k => Change::RoleModel(RoleModel {
                    role: role_of(&$field[..$field.len() - 6])? as i32,
                    model: $string()?,
                }),
            ]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [role_provider $k:literal] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)*
                $k => Change::RoleProvider(RoleProvider {
                    role: role_of(&$field[..$field.len() - 9])? as i32,
                    provider: provider_of(&$string()?)? as i32,
                }),
            ]
            $($rest)*
        }
    };
    (
        $field:ident, $value:ident, $boolean:ident, $uint:ident, $string:ident, $wrong:ident,
        arms [$($acc:tt)*]
        [role_agents $k:literal] $($rest:tt)*
    ) => {
        wire_to_proto! {
            $field, $value, $boolean, $uint, $string, $wrong,
            arms [$($acc)*
                $k => {
                    // Extract the role name from the field name by removing "_extra_agents" suffix
                    let role_str = &$field[..$field.len() - 13];
                    let agents = match $value {
                        SettingValue::Agents(list) => list,
                        _ => return $wrong("a list of agents"),
                    };
                    let mut proto_agents = Vec::with_capacity(agents.len());
                    for a in agents {
                        match provider_of(&a.provider) {
                            Ok(provider) => {
                                proto_agents.push(ExtraAgentEntry {
                                    provider: provider.into(),
                                    model: a.model,
                                });
                            }
                            Err(_) => return $wrong("a valid provider"),
                        }
                    }
                    let role = role_of(role_str)?;
                    Change::RoleExtraAgents(RoleExtraAgents {
                        role: role as i32,
                        agents: proto_agents,
                    })
                },
            ]
            $($rest)*
        }
    };
}

/// The settings-change wire table: the one key-to-case list both directions are
/// generated from. The `registered` entries are exactly the core registry's
/// single-value keys, so the shell can commit every one of them; the
/// `unregistered` section lists the proto cases that deliberately name keys
/// outside the registry (the orchestrator seat, one of the unregistered roles),
/// which maps in `from_proto` -- the persist layer then rejects it with the same
/// "unknown daemon setting" error as any other unrecognized field -- but stays
/// rejected by `to_proto`, since the overlay has no row to submit it from.
macro_rules! daemon_wire_table {
    (
        registered { $($reg:tt)* }
        unregistered { $($un:tt)* }
    ) => {
        /// The on-disk `[daemon]` key and the submitted value of one settings change.
        /// Every case maps to its registry name; names absent from the registry (the
        /// orchestrator seats) flow on uniformly so the persist layer rejects them with
        /// the same "unknown daemon setting" error as any other unrecognized field. The
        /// match is exhaustive over the proto oneof, and the cross-crate drift test in
        /// `patok-tui` (`every_daemon_field_has_an_overlay_row_and_round_trips_the_wire`)
        /// asserts every core registry field round-trips its key and value through the
        /// shell's `to_proto` and this function, so the two mappers cannot drift apart
        /// silently.
        pub fn from_proto(change: &Change) -> (String, SettingValue) {
            let str = |value: &str| SettingValue::Str(value.to_string());
            wire_from_proto! { str, change, arms [] $($reg)* $($un)* }
        }

        /// Maps one daemon-schema settings change onto its typed wire case, the exact
        /// inverse of `from_proto`: every overlay row a shell can commit has a case
        /// here; names without one are a programming error on the shell side. The
        /// value's shape is checked against the case, not just the registry, so a
        /// mismatch is a user-facing rejection rather than a wire corruption.
        pub fn to_proto(field: &str, value: SettingValue) -> Result<Change, String> {
            let wrong = |expect: &str| Err(format!("`{field}` must be {expect}"));
            let boolean = || -> Result<bool, String> {
                value
                    .as_bool()
                    .ok_or_else(|| format!("`{field}` must be a boolean"))
            };
            let uint = || -> Result<u32, String> {
                let raw = value
                    .as_uint()
                    .ok_or_else(|| format!("`{field}` must be a whole number"))?;
                u32::try_from(raw).map_err(|_| format!("`{field}` must be at most {}", u32::MAX))
            };
            let string = || -> Result<String, String> {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("`{field}` must be a string"))
            };
            Ok(wire_to_proto! {
                field, value, boolean, uint, string, wrong,
                arms [] $($reg)*
            })
        }
    };
}

daemon_wire_table! {
    registered {
        // Model and provider routing (proto section 3.4).
        [role_model "research_model"]
        [role_model "planner_model"]
        [role_model "builder_model"]
        [role_model "reviewer_model"]
        [role_model "discovery_model"]
        [role_provider "research_provider"]
        [role_provider "planner_provider"]
        [role_provider "builder_provider"]
        [role_provider "reviewer_provider"]
        [role_provider "discovery_provider"]
        // Per-role extra agents (SPEC section 2).
        [role_agents "research_extra_agents"]
        [role_agents "planner_extra_agents"]
        [role_agents "builder_extra_agents"]
        [role_agents "reviewer_extra_agents"]
        [role_agents "discovery_extra_agents"]
        // Run modes and pipeline flow (proto section 3.5).
        [run_mode "run_mode" RunMode]
        [bool "skip_research_for_simple" SkipResearchForSimple]
        [bool "skip_review_for_simple" SkipReviewForSimple]
        [uint "review_confidence_threshold" ReviewConfidenceThreshold]
        [bool "groupwise_research" GroupwiseResearch]
        [bool "groupwise_plan" GroupwisePlan]
        [bool "groupwise_review" GroupwiseReview]
        [bool "review_in_loop" ReviewInLoop]
        [uint "review_multipass_threshold" ReviewMultipassThreshold]
        [float "confidence_threshold" ConfidenceThreshold]
        [text "review_task_severity" ReviewTaskSeverity]
        [uint "review_fix_rounds" ReviewFixRounds]
        [bool "plan_enabled" PlanEnabled]
        [uint "discovery_cooldown_secs" DiscoveryCooldownSecs]
        [uint "discovery_cooldown_cap_secs" DiscoveryCooldownCapSecs]
        // Timing (proto section 3.6).
        [uint "agent_timeout_secs" AgentTimeoutSecs]
        [uint "pause_between_tasks_secs" PauseBetweenTasksSecs]
        [uint "pause_between_agents_secs" PauseBetweenAgentsSecs]
        [uint "pause_between_cycles_secs" PauseBetweenCyclesSecs]
        [bool "adaptive_pauses" AdaptivePauses]
        [uint "engine_idle_timeout_secs" EngineIdleTimeoutSecs]
        // History (proto section 3.8).
        [text "history_dir" HistoryDir]
        [uint "history_retention_tasks" HistoryRetentionTasks]
        [uint "history_retention_days" HistoryRetentionDays]
        [uint "output_line_limit" OutputLineLimit]
        // Git.
        [bool "auto_push_enabled" AutoPushEnabled]
        [text "auto_push_remote" AutoPushRemote]
    }
    unregistered {
        // Removed global settings: proto cases for the removed global provider and model
        // fields; `from_proto` rejects them with a "no settings-change case" error.
        [provider "provider" Provider]
        [text "model" ModelOverride]
        // The orchestrator seats' settings: proto cases whose keys are deliberately
        // outside the core registry; `from_proto` maps them so the persist layer
        // rejects them uniformly, `to_proto` keeps rejecting the submit.
        [role_provider "orchestrator_provider"]
        [role_model "orchestrator_model"]
        [uint "orchestrator_max_iterations" OrchestratorMaxIterations]
        [accept_policy "orchestrator_accept_policy" OrchestratorAcceptPolicy]
    }
}

/// The wire enum of a core catalog status.
fn proto_catalog_status(status: ModelCatalogStatus) -> ProtoModelCatalogStatus {
    match status {
        ModelCatalogStatus::NotDiscovered => ProtoModelCatalogStatus::NotDiscovered,
        ModelCatalogStatus::Pending => ProtoModelCatalogStatus::Pending,
        ModelCatalogStatus::Ready => ProtoModelCatalogStatus::Ready,
        ModelCatalogStatus::Failed => ProtoModelCatalogStatus::Failed,
    }
}

/// The core enum of a wire catalog status.
fn core_catalog_status(status: ProtoModelCatalogStatus) -> ModelCatalogStatus {
    match status {
        ProtoModelCatalogStatus::NotDiscovered => ModelCatalogStatus::NotDiscovered,
        ProtoModelCatalogStatus::Pending => ModelCatalogStatus::Pending,
        ProtoModelCatalogStatus::Ready => ModelCatalogStatus::Ready,
        ProtoModelCatalogStatus::Failed => ModelCatalogStatus::Failed,
    }
}

/// The wire form of one provider's catalog; `None` for a slug that is not a
/// canonical provider.
pub fn catalog_to_proto(catalog: &ProviderCatalog) -> Option<ProviderModelCatalog> {
    let provider = provider_of(&catalog.provider).ok()?;
    Some(ProviderModelCatalog {
        provider: provider as i32,
        status: proto_catalog_status(catalog.status) as i32,
        error: catalog.error.clone(),
        models: catalog
            .models
            .iter()
            .map(|model| ProtoCatalogModel {
                id: model.id.clone(),
                display_name: model.display_name.clone(),
                listed: model.listed,
            })
            .collect(),
    })
}

/// The wire form of the attach snapshot's catalog, skipping unknown slugs.
pub fn catalogs_to_proto(catalogs: &[ProviderCatalog]) -> Vec<ProviderModelCatalog> {
    catalogs.iter().filter_map(catalog_to_proto).collect()
}

/// The core form of a wire catalog; the provider becomes its canonical slug.
pub fn catalog_from_proto(catalog: &ProviderModelCatalog) -> ProviderCatalog {
    ProviderCatalog {
        provider: provider_name(of::<Provider>(catalog.provider)).to_string(),
        status: core_catalog_status(of(catalog.status)),
        error: catalog.error.clone(),
        models: catalog
            .models
            .iter()
            .map(|model| CatalogModel {
                id: model.id.clone(),
                display_name: model.display_name.clone(),
                listed: model.listed,
            })
            .collect(),
    }
}

/// The wire form of one fan-out member's finish (T29.2), the engine
/// direction. Both success spellings of the core outcome (`Done` and
/// `Finished`) map to `DONE`: the shell only distinguishes done from not-done.
pub fn member_finished_to_proto(member: u32, outcome: SessionOutcome) -> ProtoMemberFinished {
    let outcome = match outcome {
        SessionOutcome::Done | SessionOutcome::Finished => MemberOutcome::Done,
        SessionOutcome::Failed => MemberOutcome::Failed,
        SessionOutcome::Cancelled => MemberOutcome::Cancelled,
    };
    ProtoMemberFinished {
        member,
        outcome: outcome as i32,
    }
}

/// The core form of a wire member finish (T29.2), the shell direction. An
/// `UNSPECIFIED` outcome decodes as `Failed`: an unset outcome never reads
/// as a success.
pub fn member_finished_from_proto(finished: &ProtoMemberFinished) -> (u32, SessionOutcome) {
    let outcome = match of::<MemberOutcome>(finished.outcome) {
        MemberOutcome::Done => SessionOutcome::Finished,
        MemberOutcome::Cancelled => SessionOutcome::Cancelled,
        MemberOutcome::Unspecified | MemberOutcome::Failed => SessionOutcome::Failed,
    };
    (finished.member, outcome)
}

/// The `DiscoverModels` command for `provider`'s config slug (T8.1), the shell direction.
pub fn discover_models_to_proto(provider: &str) -> command_request::Action {
    command_request::Action::DiscoverModels(DiscoverModels {
        provider: provider.to_string(),
    })
}
/// The provider slug a `DiscoverModels` command carries (T8.1), the engine direction.
/// Unknown slugs pass through: rejecting them is the engine's job.
pub fn discover_models_from_proto(command: &DiscoverModels) -> &str {
    command.provider.trim()
}

use patok_proto::{ProfileCommand, RenameProfile};

/// The `ProfileCommand` for the given action, the shell direction.
pub fn profile_to_proto(
    action: patok_core::settings::ProfileAction,
) -> Option<command_request::Action> {
    use patok_core::settings::ProfileAction::*;
    match action {
        Select(profile) => Some(command_request::Action::Profile(ProfileCommand {
            action: Some(patok_proto::profile_command::Action::Select(
                profile.unwrap_or_default(),
            )),
        })),
        Add(name) => Some(command_request::Action::Profile(ProfileCommand {
            action: Some(patok_proto::profile_command::Action::Add(name)),
        })),
        Rename { from, to } => Some(command_request::Action::Profile(ProfileCommand {
            action: Some(patok_proto::profile_command::Action::Rename(
                RenameProfile { from, to },
            )),
        })),
        Delete(name) => Some(command_request::Action::Profile(ProfileCommand {
            action: Some(patok_proto::profile_command::Action::Delete(name)),
        })),
    }
}

/// The `ProfileAction` a `ProfileCommand` carries, the engine direction.
/// Returns `None` for an empty oneof (no action set).
pub fn profile_from_proto(command: &ProfileCommand) -> Option<patok_core::settings::ProfileAction> {
    use patok_core::settings::ProfileAction::*;
    match &command.action {
        Some(patok_proto::profile_command::Action::Select(s)) => {
            let name = s.trim().to_string();
            Some(Select(
                if name.is_empty() || name.eq_ignore_ascii_case("default") {
                    None
                } else {
                    Some(name)
                },
            ))
        }
        Some(patok_proto::profile_command::Action::Add(s)) => Some(Add(s.trim().to_string())),
        Some(patok_proto::profile_command::Action::Rename(r)) => Some(Rename {
            from: r.from.trim().to_string(),
            to: r.to.trim().to_string(),
        }),
        Some(patok_proto::profile_command::Action::Delete(s)) => Some(Delete(s.trim().to_string())),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use patok_proto::{CommandRequest, EditTask, IndentTask, MoveTask, OutdentTask, move_task};
    use prost::Message;

    fn round_trip(action: command_request::Action) -> command_request::Action {
        let request = CommandRequest {
            action: Some(action),
        };
        CommandRequest::decode(request.encode_to_vec().as_slice())
            .unwrap()
            .action
            .unwrap()
    }

    #[test]
    fn task_edit_and_move_round_trip_the_wire() {
        let command_request::Action::EditTask(edit) =
            round_trip(command_request::Action::EditTask(EditTask {
                id: "T3.1".into(),
                description: "new text".into(),
            }))
        else {
            panic!("not an EditTask action");
        };
        assert_eq!(edit.id, "T3.1");
        assert_eq!(edit.description, "new text");

        let command_request::Action::MoveTask(mv) =
            round_trip(command_request::Action::MoveTask(MoveTask {
                id: "T2.1".into(),
                direction: move_task::Direction::Down as i32,
            }))
        else {
            panic!("not a MoveTask action");
        };
        assert_eq!(mv.id, "T2.1");
        assert_eq!(mv.direction(), move_task::Direction::Down);

        let command_request::Action::MoveTask(mv) =
            round_trip(command_request::Action::MoveTask(MoveTask {
                id: "T2.1".into(),
                direction: 0,
            }))
        else {
            panic!("not a MoveTask action");
        };
        assert_eq!(mv.direction(), move_task::Direction::Unspecified);
    }

    #[test]
    fn task_indent_and_outdent_round_trip_the_wire() {
        let command_request::Action::IndentTask(indent) =
            round_trip(command_request::Action::IndentTask(IndentTask {
                id: "T3.1".into(),
            }))
        else {
            panic!("not an IndentTask action");
        };
        assert_eq!(indent.id, "T3.1");

        let command_request::Action::OutdentTask(outdent) =
            round_trip(command_request::Action::OutdentTask(OutdentTask {
                id: "T3.2".into(),
            }))
        else {
            panic!("not an OutdentTask action");
        };
        assert_eq!(outdent.id, "T3.2");
    }

    #[test]
    fn member_finished_round_trips_the_wire() {
        use patok_proto::Event;

        for (member, outcome, wire_outcome) in [
            (1u32, SessionOutcome::Finished, MemberOutcome::Done),
            (2, SessionOutcome::Done, MemberOutcome::Done),
            (3, SessionOutcome::Failed, MemberOutcome::Failed),
            (4, SessionOutcome::Cancelled, MemberOutcome::Cancelled),
        ] {
            let finished = member_finished_to_proto(member, outcome);
            assert_eq!(finished.member, member);
            assert_eq!(finished.outcome, wire_outcome as i32);
            // The typed variant rides inside the Event oneof.
            let event = Event {
                kind: "member_finished".into(),
                payload: Vec::new(),
                typed: Some(patok_proto::event::Typed::MemberFinished(finished)),
            };
            let decoded = Event::decode(event.encode_to_vec().as_slice()).unwrap();
            let Some(patok_proto::event::Typed::MemberFinished(finished)) = decoded.typed else {
                panic!("not a MemberFinished typed event: {decoded:?}");
            };
            let (member, outcome) = member_finished_from_proto(&finished);
            let expected = match wire_outcome {
                MemberOutcome::Done => SessionOutcome::Finished,
                MemberOutcome::Cancelled => SessionOutcome::Cancelled,
                _ => SessionOutcome::Failed,
            };
            assert_eq!((member, outcome), (finished.member, expected));
        }
        // An unset outcome decodes as failed, never as a success.
        let unset = ProtoMemberFinished {
            member: 7,
            outcome: MemberOutcome::Unspecified as i32,
        };
        assert_eq!(
            member_finished_from_proto(&unset),
            (7, SessionOutcome::Failed)
        );
        // An out-of-range wire number decodes as failed too.
        let bogus = ProtoMemberFinished {
            member: 7,
            outcome: 99,
        };
        assert_eq!(
            member_finished_from_proto(&bogus),
            (7, SessionOutcome::Failed)
        );
    }

    #[test]
    fn discover_models_round_trips_the_wire() {
        for slug in ["codex", "vibe"] {
            let request = CommandRequest {
                action: Some(discover_models_to_proto(slug)),
            };
            let decoded = CommandRequest::decode(request.encode_to_vec().as_slice()).unwrap();
            let Some(command_request::Action::DiscoverModels(command)) = decoded.action else {
                panic!("not a DiscoverModels action: {decoded:?}");
            };
            assert_eq!(discover_models_from_proto(&command), slug);
        }
    }

    #[test]
    fn profile_command_round_trips_the_wire() {
        use patok_core::settings::ProfileAction::*;

        // Select with a profile name
        let action = Select(Some("alpha".to_string()));
        let wire = profile_to_proto(action.clone()).unwrap();
        let request = CommandRequest { action: Some(wire) };
        let decoded = CommandRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        let Some(command_request::Action::Profile(command)) = decoded.action else {
            panic!("not a Profile action");
        };
        let from_proto = profile_from_proto(&command).unwrap();
        assert_eq!(action, from_proto);

        // Select with default (None)
        let action = Select(None);
        let wire = profile_to_proto(action.clone()).unwrap();
        let request = CommandRequest { action: Some(wire) };
        let decoded = CommandRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        let Some(command_request::Action::Profile(command)) = decoded.action else {
            panic!("not a Profile action");
        };
        let from_proto = profile_from_proto(&command).unwrap();
        // Select(None) becomes Select(Some("")) in proto, which becomes Select(None) when parsed back
        match (action, from_proto) {
            (Select(None), Select(None)) => {}
            _ => panic!("Select(None) did not round-trip correctly"),
        }

        // Add
        let action = Add("beta".to_string());
        let wire = profile_to_proto(action.clone()).unwrap();
        let request = CommandRequest { action: Some(wire) };
        let decoded = CommandRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        let Some(command_request::Action::Profile(command)) = decoded.action else {
            panic!("not a Profile action");
        };
        let from_proto = profile_from_proto(&command).unwrap();
        assert_eq!(action, from_proto);

        // Rename
        let action = Rename {
            from: "old".to_string(),
            to: "new".to_string(),
        };
        let wire = profile_to_proto(action.clone()).unwrap();
        let request = CommandRequest { action: Some(wire) };
        let decoded = CommandRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        let Some(command_request::Action::Profile(command)) = decoded.action else {
            panic!("not a Profile action");
        };
        let from_proto = profile_from_proto(&command).unwrap();
        assert_eq!(action, from_proto);

        // Delete
        let action = Delete("gamma".to_string());
        let wire = profile_to_proto(action.clone()).unwrap();
        let request = CommandRequest { action: Some(wire) };
        let decoded = CommandRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        let Some(command_request::Action::Profile(command)) = decoded.action else {
            panic!("not a Profile action");
        };
        let from_proto = profile_from_proto(&command).unwrap();
        assert_eq!(action, from_proto);

        // Empty oneof returns None
        let command = ProfileCommand { action: None };
        assert!(profile_from_proto(&command).is_none());
    }

    use patok_proto::{RoleModel, RoleProvider};

    fn maps_to(change: Change, key: &str, value: SettingValue) {
        assert_eq!(from_proto(&change), (key.to_string(), value));
    }

    #[test]
    fn every_case_maps_to_its_registry_key() {
        let bool = |v| SettingValue::Bool(v);
        let uint = |v: u32| SettingValue::Uint(u64::from(v));
        let string = |v: &str| SettingValue::Str(v.into());
        maps_to(
            Change::RoleModel(RoleModel {
                role: Role::Research as i32,
                model: "sonnet".into(),
            }),
            "research_model",
            string("sonnet"),
        );
        maps_to(
            Change::RoleProvider(RoleProvider {
                role: Role::Orchestrator as i32,
                provider: Provider::Vibe as i32,
            }),
            "orchestrator_provider",
            string("vibe"),
        );
        // The orchestrator seats map to their names; the registry rejects them uniformly.
        maps_to(
            Change::RoleModel(RoleModel {
                role: Role::OrchestratorProposer as i32,
                model: "m".into(),
            }),
            "orchestrator_proposer_model",
            string("m"),
        );
        maps_to(
            Change::ModelOverride("opus".into()),
            "model",
            string("opus"),
        );
        assert_eq!(Provider::Vibe as i32, 4);
        maps_to(
            Change::Provider(Provider::Vibe as i32),
            "provider",
            string("vibe"),
        );
        maps_to(
            Change::RunMode(RunMode::Continuous as i32),
            "run_mode",
            string("continuous"),
        );
        maps_to(
            Change::SkipResearchForSimple(true),
            "skip_research_for_simple",
            bool(true),
        );
        maps_to(
            Change::SkipReviewForSimple(true),
            "skip_review_for_simple",
            bool(true),
        );
        maps_to(
            Change::ReviewConfidenceThreshold(5),
            "review_confidence_threshold",
            uint(5),
        );
        maps_to(
            Change::GroupwiseReview(false),
            "groupwise_review",
            bool(false),
        );
        maps_to(Change::GroupwisePlan(false), "groupwise_plan", bool(false));
        maps_to(
            Change::OrchestratorMaxIterations(3),
            "orchestrator_max_iterations",
            uint(3),
        );
        maps_to(
            Change::OrchestratorAcceptPolicy(AcceptPolicy::NoHigh as i32),
            "orchestrator_accept_policy",
            string("no-high"),
        );
        maps_to(Change::ReviewInLoop(true), "review_in_loop", bool(true));
        maps_to(
            Change::ReviewMultipassThreshold(8),
            "review_multipass_threshold",
            uint(8),
        );
        maps_to(
            Change::ConfidenceThreshold(0.5),
            "confidence_threshold",
            SettingValue::Float(0.5),
        );
        maps_to(
            Change::ReviewTaskSeverity("low".into()),
            "review_task_severity",
            string("low"),
        );
        maps_to(Change::ReviewFixRounds(3), "review_fix_rounds", uint(3));
        maps_to(
            Change::AutoPushEnabled(true),
            "auto_push_enabled",
            bool(true),
        );
        maps_to(
            Change::AutoPushRemote("origin".into()),
            "auto_push_remote",
            string("origin"),
        );
        maps_to(
            Change::DiscoveryCooldownSecs(300),
            "discovery_cooldown_secs",
            uint(300),
        );
        maps_to(
            Change::DiscoveryCooldownCapSecs(1800),
            "discovery_cooldown_cap_secs",
            uint(1800),
        );
        maps_to(Change::PlanEnabled(false), "plan_enabled", bool(false));
        maps_to(
            Change::AgentTimeoutSecs(120),
            "agent_timeout_secs",
            uint(120),
        );
        maps_to(
            Change::PauseBetweenTasksSecs(10),
            "pause_between_tasks_secs",
            uint(10),
        );
        maps_to(
            Change::PauseBetweenAgentsSecs(3),
            "pause_between_agents_secs",
            uint(3),
        );
        maps_to(
            Change::PauseBetweenCyclesSecs(30),
            "pause_between_cycles_secs",
            uint(30),
        );
        maps_to(Change::AdaptivePauses(true), "adaptive_pauses", bool(true));
        maps_to(
            Change::EngineIdleTimeoutSecs(600),
            "engine_idle_timeout_secs",
            uint(600),
        );
        maps_to(Change::HistoryDir("h".into()), "history_dir", string("h"));
        maps_to(
            Change::HistoryRetentionTasks(1000),
            "history_retention_tasks",
            uint(1000),
        );
        maps_to(
            Change::HistoryRetentionDays(30),
            "history_retention_days",
            uint(30),
        );
        maps_to(
            Change::OutputLineLimit(10000),
            "output_line_limit",
            uint(10000),
        );
        // Empty optional strings clear the key.
        maps_to(Change::ModelOverride(String::new()), "model", string(""));
        maps_to(Change::HistoryDir(String::new()), "history_dir", string(""));
    }

    /// The inverse of `from_proto`: every case this shell can produce maps
    /// back onto its registry key, so the two ends agree at compile time.
    #[test]
    fn to_proto_maps_every_overlay_field_onto_its_wire_case() {
        let str = |v: &str| SettingValue::Str(v.into());
        let uint = |v: u64| SettingValue::Uint(v);
        // The removed global keys have no overlay field, so the shell cannot submit them.
        assert!(to_proto("provider", str("vibe")).is_err());
        assert!(to_proto("model", str("opus")).is_err());
        // The per-role provider and model rows (T90.1) map onto their wire cases.
        for (role, model) in [
            ("research", "sonnet"),
            ("planner", "opus"),
            ("builder", "opus"),
            ("reviewer", "sonnet"),
            ("discovery", "opus"),
        ] {
            assert_eq!(
                to_proto(&format!("{role}_model"), str(model)).unwrap(),
                Change::RoleModel(RoleModel {
                    role: role_of(role).unwrap() as i32,
                    model: model.into(),
                }),
                "{role}_model"
            );
            assert_eq!(
                to_proto(&format!("{role}_provider"), str("vibe")).unwrap(),
                Change::RoleProvider(RoleProvider {
                    role: role_of(role).unwrap() as i32,
                    provider: Provider::Vibe as i32,
                }),
                "{role}_provider"
            );
        }
        assert_eq!(
            to_proto("run_mode", str("continuous")).unwrap(),
            Change::RunMode(RunMode::Continuous as i32)
        );
        for (field, change) in [
            ("plan_enabled", Change::PlanEnabled(false)),
            (
                "skip_research_for_simple",
                Change::SkipResearchForSimple(true),
            ),
            ("skip_review_for_simple", Change::SkipReviewForSimple(true)),
            ("groupwise_review", Change::GroupwiseReview(false)),
            ("groupwise_plan", Change::GroupwisePlan(false)),
            ("review_in_loop", Change::ReviewInLoop(true)),
            ("adaptive_pauses", Change::AdaptivePauses(false)),
            ("auto_push_enabled", Change::AutoPushEnabled(true)),
        ] {
            assert_eq!(
                to_proto(field, SettingValue::Bool(bool_of(&change))).unwrap(),
                change,
                "{field}"
            );
        }
        assert_eq!(
            to_proto("confidence_threshold", SettingValue::Float(0.75)).unwrap(),
            Change::ConfidenceThreshold(0.75)
        );
        assert_eq!(
            to_proto("review_confidence_threshold", uint(5)).unwrap(),
            Change::ReviewConfidenceThreshold(5)
        );
        assert_eq!(
            to_proto("review_multipass_threshold", uint(8)).unwrap(),
            Change::ReviewMultipassThreshold(8)
        );
        assert_eq!(
            to_proto("agent_timeout_secs", uint(120)).unwrap(),
            Change::AgentTimeoutSecs(120)
        );
        assert_eq!(
            to_proto("pause_between_tasks_secs", uint(10)).unwrap(),
            Change::PauseBetweenTasksSecs(10)
        );
        assert_eq!(
            to_proto("pause_between_agents_secs", uint(3)).unwrap(),
            Change::PauseBetweenAgentsSecs(3)
        );
        assert_eq!(
            to_proto("pause_between_cycles_secs", uint(30)).unwrap(),
            Change::PauseBetweenCyclesSecs(30)
        );
        assert_eq!(
            to_proto("engine_idle_timeout_secs", uint(1800)).unwrap(),
            Change::EngineIdleTimeoutSecs(1800)
        );
        assert_eq!(
            to_proto("discovery_cooldown_secs", uint(300)).unwrap(),
            Change::DiscoveryCooldownSecs(300)
        );
        assert_eq!(
            to_proto("discovery_cooldown_cap_secs", uint(1800)).unwrap(),
            Change::DiscoveryCooldownCapSecs(1800)
        );
        assert_eq!(
            to_proto("auto_push_remote", str("origin")).unwrap(),
            Change::AutoPushRemote("origin".into())
        );
        // An empty value switches the push off.
        assert_eq!(
            to_proto("auto_push_remote", str("")).unwrap(),
            Change::AutoPushRemote(String::new())
        );
    }

    /// The boolean carried by a `Change` case, for the round-trip assertion above.
    fn bool_of(change: &Change) -> bool {
        match change {
            Change::PlanEnabled(v)
            | Change::SkipResearchForSimple(v)
            | Change::SkipReviewForSimple(v)
            | Change::GroupwiseResearch(v)
            | Change::GroupwisePlan(v)
            | Change::GroupwiseReview(v)
            | Change::ReviewInLoop(v)
            | Change::AdaptivePauses(v)
            | Change::AutoPushEnabled(v) => *v,
            _ => panic!("not a boolean case"),
        }
    }

    #[test]
    fn to_proto_rejects_mismatched_shapes_and_unknown_fields() {
        let error = to_proto("plan_enabled", SettingValue::Str("yes".into())).unwrap_err();
        assert!(error.contains("must be a boolean"), "{error}");
        let error = to_proto("agent_timeout_secs", SettingValue::Str("x".into())).unwrap_err();
        assert!(error.contains("must be a whole number"), "{error}");
        // Wire numbers are u32: anything larger is rejected before it can wrap.
        let error = to_proto(
            "agent_timeout_secs",
            SettingValue::Uint(u64::from(u32::MAX) + 1),
        )
        .unwrap_err();
        assert!(error.contains("at most"), "{error}");
        let error = to_proto("run_mode", SettingValue::Str("fast".into())).unwrap_err();
        assert!(error.contains("`sprint`, `continuous`"), "{error}");
        let error = to_proto("no_such_key", SettingValue::Uint(1)).unwrap_err();
        assert!(error.contains("no settings-change case"), "{error}");
        let error = to_proto(
            "builder_provider",
            SettingValue::Str("not-a-provider".into()),
        )
        .unwrap_err();
        assert!(error.contains("provider name"), "{error}");
        // The alias is a TOML-only concern: only canonical spellings travel the wire.
        let error = to_proto("builder_provider", SettingValue::Str("mistral".into())).unwrap_err();
        assert!(error.contains("provider name"), "{error}");
        let error = to_proto("research_model", SettingValue::Bool(true)).unwrap_err();
        assert!(error.contains("must be a string"), "{error}");
        // The orchestrator keys are deliberately outside the registry: a submit of
        // one stays rejected with the catch-all message.
        let error = to_proto("orchestrator_max_iterations", SettingValue::Uint(1)).unwrap_err();
        assert!(error.contains("no settings-change case"), "{error}");
    }

    fn sample_catalog(provider: &str, status: ModelCatalogStatus) -> ProviderCatalog {
        ProviderCatalog {
            provider: provider.into(),
            status,
            error: "boom".into(),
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
        }
    }

    #[test]
    fn every_model_catalog_round_trips_the_wire() {
        for provider in ["claude", "codex", "vibe"] {
            for status in [
                ModelCatalogStatus::NotDiscovered,
                ModelCatalogStatus::Pending,
                ModelCatalogStatus::Ready,
                ModelCatalogStatus::Failed,
            ] {
                let catalog = sample_catalog(provider, status);
                let wire = catalog_to_proto(&catalog).unwrap();
                assert_eq!(catalog_from_proto(&wire), catalog);
            }
        }
    }

    #[test]
    fn an_unknown_catalog_provider_is_not_put_on_the_wire() {
        let unknown = sample_catalog("opencode", ModelCatalogStatus::Ready);
        assert!(catalog_to_proto(&unknown).is_none());
        let kept = sample_catalog("codex", ModelCatalogStatus::Ready);
        let wire = catalogs_to_proto(&[unknown, kept.clone()]);
        assert_eq!(wire.len(), 1);
        assert_eq!(catalog_from_proto(&wire[0]), kept);
    }

    #[test]
    fn an_unset_wire_catalog_decodes_as_not_discovered_claude() {
        let catalog = catalog_from_proto(&ProviderModelCatalog::default());
        assert_eq!(catalog.provider, "claude");
        assert_eq!(catalog.status, ModelCatalogStatus::NotDiscovered);
        assert!(catalog.error.is_empty());
        assert!(catalog.models.is_empty());
    }
}
