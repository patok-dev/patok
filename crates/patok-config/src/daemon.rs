//! The daemon schema: everything that parameterizes the
//! build loop, owned by the engine. The shell never reads this schema; it parses only the
//! `[daemon]` table of each config file.
//!
//! Every setting is declared once, in the `daemon_table!` invocation below: one entry
//! carries the key, type, default, overlay label, help text and validation, and the
//! macro derives every
//! table that used to be hand-listed beside it -- the settings struct with its defaults,
//! the raw option layer, the per-key parser, the layer merge, the materialization, the
//! persistence registry (field kind, key list, apply timing, effective values) and the
//! settings-overlay label and help. Adding a setting is one entry.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;

use patok_providers::{ProviderKind, ProviderName};

use super::{ConfigFiles, Fields, PROJECT_FILE, USER_FILE, migrate_project_file, project_file};
use crate::review::Severity;
use patok_core::settings::{AgentEntry, EnumSpelling, SettingValue, config_enum};

use patok_core::pipeline::Stage;

/// Information about a profile: which keys it sets and which files patok does not
/// write define it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileInfo {
    /// The profile keys this profile sets (subset of PROFILE_KEYS).
    pub keys: Vec<String>,
    /// The files patok does not write that define this profile (`config.toml`,
    /// `patok.config.toml`); empty when only the local save target defines it.
    pub override_files: Vec<String>,
}

/// One extra agent for a role: a provider and an optional model.
/// The model is `None` for the provider's default; empty string is stored
/// as `None` (both mean the same).
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct ExtraAgent {
    pub provider: ProviderName,
    pub model: Option<String>,
}

config_enum! {
    /// The run mode.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    pub enum RunMode {
        #[default]
        Sprint => "sprint",
        Continuous => "continuous",
    }
}

config_enum! {
    /// The plan self-review accept policy.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
    #[schemars(rename_all = "kebab-case")]
    pub enum AcceptPolicy {
        #[default]
        NoHigh => "no-high",
        NoHighMedium => "no-high-medium",
        NoFindings => "no-findings",
    }
}

/// One pipeline stage: id, label, enabled flag and an optional
/// prompt override. A stage absent from the list is treated as disabled by the consumer;
/// order is display-only.
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename = "Stage")]
pub struct StageConfig {
    #[schemars(rename = "id", schema_with = "stage_id_schema")]
    pub stage: Stage,
    pub label: String,
    pub enabled: bool,
    pub prompt: Option<String>,
}

/// The schema of the `id` property: the accepted stage-id spellings as the
/// [`StageId`] enum's schema, so the committed schema and the parser derive from the
/// same list and cannot drift.
fn stage_id_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    generator.subschema_for::<StageId>()
}

/// The accepted stage ids, as the unknown-id warning names them.
const ACCEPTED_STAGE_IDS: &str = "research, plan, build (alias implement), review";

/// The old spelling of the groupwise review key, still read for backwards compatibility.
pub(crate) const OLD_GROUPWISE_REVIEW_KEY: &str = "batch_review";

/// The 29 profile keys: the per-role model, provider and extra_agents settings plus
/// every non-agent role setting of SPEC section 12. A profile table may set any of
/// them; an unset key falls back to the top-level value.
pub const PROFILE_KEYS: [&str; 29] = [
    "research_model",
    "research_provider",
    "research_extra_agents",
    "planner_model",
    "planner_provider",
    "planner_extra_agents",
    "builder_model",
    "builder_provider",
    "builder_extra_agents",
    "reviewer_model",
    "reviewer_provider",
    "reviewer_extra_agents",
    "discovery_model",
    "discovery_provider",
    "discovery_extra_agents",
    "skip_research_for_simple",
    "groupwise_research",
    "plan_enabled",
    "groupwise_plan",
    "review_in_loop",
    "skip_review_for_simple",
    "review_confidence_threshold",
    "groupwise_review",
    "review_multipass_threshold",
    "confidence_threshold",
    "review_task_severity",
    "review_fix_rounds",
    "discovery_cooldown_secs",
    "discovery_cooldown_cap_secs",
];

/// Returns true if `name` is one of the profile keys.
pub fn is_profile_key(name: &str) -> bool {
    PROFILE_KEYS.contains(&name)
}

config_enum! {
    /// A stage id as written in a `[[daemon.stages]]` entry: the four pipeline
    /// stage spellings plus `implement`, the build stage's pre-enum spelling.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum StageId {
        Research => "research",
        Plan => "plan",
        Build => "build",
        Implement => "implement",
        Review => "review",
    }
}

impl StageId {
    /// The pipeline stage the id keys: `implement` is the build stage's
    /// pre-enum spelling, kept so existing config files keep loading.
    fn stage(self) -> Stage {
        match self {
            Self::Research => Stage::Research,
            Self::Plan => Stage::Plan,
            Self::Build | Self::Implement => Stage::Build,
            Self::Review => Stage::Review,
        }
    }
}

/// Parses a stage id: one of the accepted spellings, trimmed, case-insensitive;
/// `None` for anything unrecognized.
fn parse_stage_id(id: &str) -> Option<Stage> {
    StageId::parse(id).map(StageId::stage)
}

/// A pipeline stage as written in one layer, before merging: each field may be absent,
/// and a higher layer's entry overrides only the fields it sets.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RawStage {
    pub stage: Stage,
    pub label: Option<String>,
    pub enabled: Option<bool>,
    pub prompt: Option<String>,
}

/// An extra agent as written in one layer, before merging: each field may be absent,
/// and a higher layer's entry overrides the whole list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RawExtraAgent {
    pub provider: Option<ProviderName>,
    pub model: Option<String>,
}

/// What a field accepts; the persistence validator maps a submitted value onto the
/// field's expected type through it. Lives beside the field table, whose entries pick
/// each field's kind -- including the `FloatRange` bounds, read by both the on-disk
/// parser and the write-path validator so the two cannot drift apart again.
///
/// The cross-crate drift surface of finding 10: the settings overlay's row model and
/// both generated proto mappers (`patok-wire`'s `to_proto` and `from_proto`) read
/// the kind through [`daemon_field`], and the drift test in `patok-tui` fails the
/// build when a row's editor disagrees with the registry.
pub enum FieldKind {
    Bool,
    Uint,
    /// An unsigned integer that must be greater than zero, validated exactly like the
    /// on-disk parser of the same field ("a whole number of seconds greater than zero").
    PositiveUint,
    /// A float field with an inclusive range.
    FloatRange(f64, f64),
    /// A non-optional string; an empty string is rejected.
    Str,
    /// An optional string; the empty string removes the key so the default applies.
    OptStr,
    /// A string with a default whose empty value is meaningful (it switches the
    /// feature off), so the empty string is stored as written.
    FreeStr,
    /// An enumerated field and its accepted spellings (trimmed, lowercased).
    Enum(&'static [&'static str]),
    /// A provider field, accepted by `ProviderName::parse` (trimmed,
    /// lowercased, aliases accepted).
    Provider,
    /// An unsigned integer with an inclusive range.
    Range(u64, u64),
    /// A known key of the other (composite) shape that the settings-change flow cannot
    /// write as a single value.
    Composite,
    /// A list of extra agents for a role: `[{ provider = "codex" }, { provider = "claude", model = "opus" }]`.
    Agents,
    /// A selector field: a single-value string that selects from a set of named profiles.
    Selector,
}

// The one place a daemon setting is declared (finding 10 of the structure review): the
// `daemon_table!` invocation below lists every `[daemon]` field once, and the macros
// here derive from it every table that used to be hand-maintained beside it -- the
// settings struct with its `Default`, the raw `DaemonLayer`, the per-key parser
// `parse_layer`, the layer `merge`, the `materialize`d defaults plus the trailing
// normalization block, and the persistence registry -- `daemon_field` (what a key
// accepts), `DAEMON_FIELDS` (the single-value keys, in table order),
// `IMMEDIATE_DAEMON_FIELDS` (the `immediate`-marked keys), `daemon_field_value` (the
// effective value of each key) and `field_help` (the per-key overlay help). Every
// consumer reads the same entry, so the tables cannot disagree.
//
// Entry grammar, one bracketed item per field:
// `[kind field "key" (label "text")? (help "text")? (immediate)? <kind tail>]` with `bool`,
// `str` and `free_str` tail `default <expr>`, `uint` and `positive_uint` tail
// `expect "<warning noun>" default <expr>`, `float_range` tail
// `range <min> ..= <max> default <expr>`, `enum` its enum type right after the key,
// `selector` with no tail, and no tail for
// `opt_str`, `provider`, `stages` and `agents`. A leading `//` documents
// the settings-struct field (and so the JSON schema); `label` adds the settings-overlay
// row label; `help` adds the settings-overlay help text (absent means the overlay
// shows no label or help for the key); `immediate` marks a field read at the point of
// use.
//
// The derivation is split by expansion position (macro_rules cannot expand into struct
// fields or match arms): the two structs, the merged layer literal, the materialized
// settings literal and the two key lists are built by the recursive `daemon_settings!`,
// `daemon_layer!`, `daemon_merge!`, `daemon_materialize!`, `daemon_names!` and
// `daemon_immediate!` munchers, which accumulate one entry's fragment per step and
// emit the whole item at the end; the per-key runtime behaviour (parse, registry
// lookup, effective value, overlay help) comes from `daemon_entry!`, invoked once per
// entry at statement position.

/// The settings-struct field type of one table entry: the single per-kind type both
/// struct munchers read.
macro_rules! daemon_ty {
    (bool $($rest:tt)*) => (bool);
    (uint $($rest:tt)*) => (u64);
    (positive_uint $($rest:tt)*) => (u64);
    (float_range $($rest:tt)*) => (f64);
    (str $($rest:tt)*) => (String);
    (free_str $($rest:tt)*) => (String);
    (opt_str $($rest:tt)*) => (Option<String>);
    (enum $ty:ident $($rest:tt)*) => ($ty);
    (provider $($rest:tt)*) => (ProviderName);
    (stages $($rest:tt)*) => (Vec<StageConfig>);
    (agents $($rest:tt)*) => (Vec<ExtraAgent>);
    (selector $($rest:tt)*) => (Option<String>);
}

/// The settings struct, accumulated one table entry at a time: each step appends the
/// entry's documented field (its type through [`daemon_ty!`]) and recurses; the base
/// arm emits the whole struct.
macro_rules! daemon_settings {
    (docs [$($sdoc:tt)*] fields [$($acc:tt)*]) => {
        $($sdoc)*
        #[derive(Clone, Debug, PartialEq, JsonSchema)]
        pub struct DaemonSettings {
            $($acc)*
        }
    };
    (
        docs [$($sdoc:tt)*] fields [$($acc:tt)*]
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_settings! {
            docs [$($sdoc)*]
            fields [$($acc)* $(#[$doc])* pub $f: daemon_ty!($kind $($rest)*),]
            $($tail)*
        }
    };
}

/// The raw-layer field type of one table entry: every kind is the settings type
/// wrapped in `Option`, except `stages` (its layer holds [`RawStage`]) and `opt_str`
/// (its layer holds the same `Option<String>`; exactly `""` parses to `Some("")`,
/// which clears a lower layer's value).
macro_rules! daemon_layer_ty {
    (stages $($rest:tt)*) => (Option<Vec<RawStage>>);
    (agents $($rest:tt)*) => (Option<Vec<RawExtraAgent>>);
    (opt_str $($rest:tt)*) => (Option<String>);
    (selector $($rest:tt)*) => (Option<String>);
    ($($rest:tt)*) => (Option<daemon_ty!($($rest)*)>);
}

/// The raw option layer, accumulated one table entry at a time: each step appends the
/// entry's `Option` field and recurses; the base arm emits the whole struct.
macro_rules! daemon_layer {
    (fields [$($acc:tt)*]) => {
        /// One layer's `[daemon]` table; unset keys fall through to the layer below.
        #[derive(Clone, Debug, Default, PartialEq)]
        pub(crate) struct DaemonLayer {
            $($acc)*
        }
    };
    (
        fields [$($acc:tt)*]
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_layer! {
            fields [$($acc)* pub $f: daemon_layer_ty!($kind $($rest)*),]
            $($tail)*
        }
    };
}

/// The merged layer literal: each step appends one entry's merge rule (plain values
/// higher-wins; the structured kinds merge deeper) and recurses; the base arm emits the
/// whole literal.
macro_rules! daemon_merge {
    (merged [$($acc:tt)*] $lower:ident, $higher:ident,) => {
        DaemonLayer {
            $($acc)*
        }
    };
    (
        merged [$($acc:tt)*] $lower:ident, $higher:ident,
        [$(#[$doc:meta])* stages $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_merge! {
            merged [$($acc)* $f: merge_stages($lower.$f, $higher.$f),]
            $lower, $higher, $($tail)*
        }
    };
    (
        merged [$($acc:tt)*] $lower:ident, $higher:ident,
        [$(#[$doc:meta])* agents $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_merge! {
            merged [$($acc)* $f: $higher.$f.or($lower.$f),]
            $lower, $higher, $($tail)*
        }
    };
    (
        merged [$($acc:tt)*] $lower:ident, $higher:ident,
        [$(#[$doc:meta])* selector $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_merge! {
            merged [$($acc)* $f: $higher.$f.or($lower.$f),]
            $lower, $higher, $($tail)*
        }
    };
    (
        merged [$($acc:tt)*] $lower:ident, $higher:ident,
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_merge! {
            merged [$($acc)* $f: $higher.$f.or($lower.$f),]
            $lower, $higher, $($tail)*
        }
    };
}

/// The materialized settings literal: each step appends one entry's
/// default-or-override rule and recurses; the base arm emits the whole literal.
macro_rules! daemon_materialize {
    (settings [$($acc:tt)*] $layer:ident,) => {
        DaemonSettings {
            $($acc)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* bool $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? default $d:expr]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or($d),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* uint $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? expect $e:literal default $d:expr]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or($d),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* positive_uint $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? expect $e:literal default $d:expr]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or($d),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* float_range $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? range $min:literal ..= $max:literal default $d:expr]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or($d),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* str $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? default $d:expr]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or_else(|| $d),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* free_str $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? default $d:expr]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or_else(|| $d),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* opt_str $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)?]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f,]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident $(label $l:literal)? $(help $h:literal)? $(immediate)?]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or_default(),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* provider $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)?]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f.unwrap_or_default(),]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* stages $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)?]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)*
                $f: $layer
                    .$f
                    .map(|stages| {
                        stages
                            .into_iter()
                            .map(|stage| StageConfig {
                                label: stage
                                    .label
                                    .unwrap_or_else(|| stage.stage.as_str().into()),
                                enabled: stage.enabled.unwrap_or(true),
                                prompt: stage.prompt,
                                stage: stage.stage,
                            })
                            .collect()
                    })
                    .unwrap_or_else(default_stages),
            ]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* agents $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)?]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)*
                $f: $layer.$f.map(|agents| {
                    agents.into_iter().map(|a| ExtraAgent {
                        provider: a.provider.unwrap_or_default(),
                        model: a.model.filter(|m| !m.trim().is_empty()).map(|m| m.trim().to_string()),
                    }).collect()
                }).unwrap_or_default(),
            ]
            $layer, $($tail)*
        }
    };
    (
        settings [$($acc:tt)*] $layer:ident,
        [$(#[$doc:meta])* selector $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)?]
        $($tail:tt)*
    ) => {
        daemon_materialize! {
            settings [$($acc)* $f: $layer.$f,]
            $layer, $($tail)*
        }
    };
}

/// The single-value key list: each step appends one entry's key (composite entries
/// contribute none) and recurses; the base arm emits the whole slice literal.
macro_rules! daemon_names {
    (keys [$($acc:tt)*]) => {
        &[
            $($acc)*
        ]
    };
    (
        keys [$($acc:tt)*]
        [$(#[$doc:meta])* selector $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_names! {
            keys [$($acc)*]
            $($tail)*
        }
    };
    (
        keys [$($acc:tt)*]
        [$(#[$doc:meta])* stages $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_names! {
            keys [$($acc)*]
            $($tail)*
        }
    };
    (
        keys [$($acc:tt)*]
        [$(#[$doc:meta])* agents $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_names! {
            keys [$($acc)* $k,]
            $($tail)*
        }
    };
    (
        keys [$($acc:tt)*]
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_names! {
            keys [$($acc)* $k,]
            $($tail)*
        }
    };
}

/// The immediate-key list: each step appends the key of one `immediate`-marked entry
/// (everything else contributes nothing) and recurses; the base arm emits the whole
/// slice literal.
macro_rules! daemon_immediate {
    (keys [$($acc:tt)*]) => {
        &[
            $($acc)*
        ]
    };
    (
        keys [$($acc:tt)*]
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident $(label $l:literal)? $(help $h:literal)? immediate $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_immediate! {
            keys [$($acc)* $k,]
            $($tail)*
        }
    };
    (
        keys [$($acc:tt)*]
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? immediate $($rest:tt)*]
        $($tail:tt)*
    ) => {
        daemon_immediate! {
            keys [$($acc)* $k,]
            $($tail)*
        }
    };
    (
        keys [$($acc:tt)*]
        [$($skip:tt)*]
        $($tail:tt)*
    ) => {
        daemon_immediate! {
            keys [$($acc)*]
            $($tail)*
        }
    };
}

/// One table entry's per-key runtime behaviour, named by the first argument: the parse
/// statement (`parse`: one known-key check, ending the loop iteration so unknown keys
/// fall through to the warning), the registry lookup (`kind`), the effective value
/// (`value`), the overlay label (`label`) and the overlay help (`help`), each expanding
/// to one early-return
/// statement. The ident arguments name the runtime binding the expansion lands on
/// (`layer`, `f`, `key`, `value`, `errors`, `name`, `settings`, `field`), so hygiene
/// puts each inside the function that owns it.
macro_rules! daemon_entry {
    // The parse statement.
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* bool $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.boolean($key, $value);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* uint $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? expect $e:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.uint($key, $value, $e, false);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* positive_uint $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? expect $e:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.uint($key, $value, $e, true);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* float_range $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? range $min:literal ..= $max:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.float($key, $value, Some(($min, $max)));
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.string($key, $value);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* free_str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.free_string($key, $value);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* opt_str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            // Exactly "" is a real value: it clears a lower layer's setting.
            // Anything else goes through the plain string parser.
            $layer.$f = match $value.as_str() {
                Some("") => Some(String::new()),
                _ => $fields.string($key, $value),
            };
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident $(label $l:literal)? $(help $h:literal)? $(immediate)?]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.enumerated($key, $value, &$ty::accepted_spellings(), $ty::parse);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* provider $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.provider($key, $value, $errors);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* stages $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.stages($value);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* selector $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.free_string($key, $value);
            continue;
        }
    };
    (
        parse, $layer:ident, $fields:ident, $key:ident, $value:ident, $errors:ident,
        [$(#[$doc:meta])* agents $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $key.as_str() == $k {
            $layer.$f = $fields.extra_agents($key, $value, $errors);
            continue;
        }
    };
    // The registry lookup.
    (
        kind, $name:ident,
        [$(#[$doc:meta])* bool $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $name == $k {
            return Some(FieldKind::Bool);
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* uint $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::Uint);
        }
    };
    (
        kind, $name:ident,
        [$(#[$doc:meta])* positive_uint $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $name == $k {
            return Some(FieldKind::PositiveUint);
        }
    };
    (
        kind, $name:ident,
        [$(#[$doc:meta])* float_range $f:ident $k:literal $(label $l:literal)? $(help $h:literal)? $(immediate)? range $min:literal ..= $max:literal $($rest:tt)*]
    ) => {
        if $name == $k {
            return Some(FieldKind::FloatRange($min, $max));
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* str $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::Str);
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* free_str $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::FreeStr);
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* opt_str $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::OptStr);
        }
    };
    (
        kind, $name:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident $(label $l:literal)? $(help $h:literal)? $(immediate)?]
    ) => {
        if $name == $k {
            return Some(FieldKind::Enum($ty::SPELLINGS));
        }
    };
    (
        kind, $name:ident,
        [$(#[$doc:meta])* provider $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $name == $k {
            return Some(FieldKind::Provider);
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* selector $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::Composite);
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* stages $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::Composite);
        }
    };
    (kind, $name:ident, [$(#[$doc:meta])* agents $f:ident $k:literal $($rest:tt)*]) => {
        if $name == $k {
            return Some(FieldKind::Agents);
        }
    };
    // The effective value.
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* bool $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Bool($settings.$f));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* uint $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Uint($settings.$f));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* positive_uint $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Uint($settings.$f));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* float_range $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Float($settings.$f));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Str($settings.$f.clone()));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* free_str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Str($settings.$f.clone()));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* opt_str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Str($settings.$f.clone().unwrap_or_default()));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Str($settings.$f.as_str().into()));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* provider $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Str($settings.$f.as_str().into()));
        }
    };
    (
        value, $settings:ident, $field:ident,
        [$(#[$doc:meta])* agents $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return Some(SettingValue::Agents(
                $settings
                    .$f
                    .iter()
                    .map(|a| AgentEntry {
                        provider: a.provider.as_str().to_string(),
                        model: a.model.clone().unwrap_or_default(),
                    })
                    .collect(),
            ));
        }
    };
    // The effective value of a composite key cannot be a single value: skip.
    (value, $settings:ident, $field:ident, [$($rest:tt)*]) => {};
    // The overlay help.
    (
        help, $key:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident $(label $l:literal)? help $h:literal $($rest:tt)*]
    ) => {
        if $key == $k {
            return Some($h);
        }
    };
    (
        help, $key:ident,
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal $(label $l:literal)? help $h:literal $($rest:tt)*]
    ) => {
        if $key == $k {
            return Some($h);
        }
    };
    // A key with no help entry contributes nothing.
    (help, $key:ident, [$($rest:tt)*]) => {};
    // The overlay label.
    (
        label, $key:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident label $l:literal $($rest:tt)*]
    ) => {
        if $key == $k {
            return Some($l);
        }
    };
    (
        label, $key:ident,
        [$(#[$doc:meta])* $kind:ident $f:ident $k:literal label $l:literal $($rest:tt)*]
    ) => {
        if $key == $k {
            return Some($l);
        }
    };
    // A key with no label entry contributes nothing.
    (label, $key:ident, [$($rest:tt)*]) => {};
    // The layer sets check: whether a layer's field is `Some`.
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* bool $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* uint $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* positive_uint $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* float_range $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* free_str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* opt_str $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* enum $f:ident $k:literal $ty:ident $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* provider $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* selector $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* stages $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (
        set, $layer:ident, $field:ident,
        [$(#[$doc:meta])* agents $f:ident $k:literal $($rest:tt)*]
    ) => {
        if $field == $k {
            return $layer.$f.is_some();
        }
    };
    (set, $layer:ident, $field:ident, [$($rest:tt)*]) => {};
}

/// The table driver: takes the struct-level docs, the entries and the normalization
/// block, and emits every derived item.
macro_rules! daemon_table {
    (
        $(#[$sdoc:meta])*
        entries { $( $entry:tt ),* $(,)? }
        normalize $settings:ident { $($norm:tt)* }
    ) => {
        daemon_settings! {
            docs [ $(#[$sdoc])* ]
            fields []
            $( $entry )*
        }

        impl Default for DaemonSettings {
            fn default() -> Self {
                materialize(DaemonLayer::default())
            }
        }

        daemon_layer! {
            fields []
            $( $entry )*
        }

        /// Merges two daemon layers, `higher` winning per key: structured fields merge
        /// deeper (the stage list by stage), plain
        /// values are replaced wholesale.
        fn merge(lower: DaemonLayer, higher: DaemonLayer) -> DaemonLayer {
            daemon_merge! {
                merged []
                lower, higher,
                $( $entry )*
            }
        }

        /// Parses one table of daemon keys into a raw layer, warning against the schema
        /// name `schema`: the top-level `[daemon]` table and a profile's table share
        /// the per-key type rules through this one function, so the two cannot drift.
        /// Wrong types fall back to the field's default with a warning; unknown keys
        /// warn; unrecognized provider values push hard errors onto `errors` (the
        /// field still falls back to its default).
        pub(crate) fn parse_table(
            table: &toml::Table,
            path: &Path,
            schema: &str,
            warnings: &mut Vec<String>,
            errors: &mut Vec<String>,
        ) -> DaemonLayer {
            let mut layer = DaemonLayer::default();
            let mut f = Fields {
                path,
                schema,
                warnings,
            };
            for (key, value) in table {
                $(
                    daemon_entry! { parse, layer, f, key, value, errors, $entry }
                )*
                f.unknown(key);
            }
            layer
        }

        /// Parses one file's `[daemon]` table into a raw layer.
        pub(crate) fn parse_layer(
            table: &toml::Table,
            path: &Path,
            warnings: &mut Vec<String>,
            errors: &mut Vec<String>,
        ) -> DaemonLayer {
            parse_table(table, path, "daemon", warnings, errors)
        }

        /// Turns the merged raw layer into the final settings: hardcoded defaults for
        /// unset fields, then the table's normalization.
        pub(crate) fn materialize(layer: DaemonLayer) -> DaemonSettings {
            let $settings = daemon_materialize! {
                settings []
                layer,
                $( $entry )*
            };
            $settings
        }

        /// Every non-composite `[daemon]` key, in table order: exactly the fields the
        /// settings-change flow can carry as a single value. The composite key (`stages`)
        /// has no single-value shape, so the diff skips it. The `<role>_extra_agents` keys
        /// are list-valued and are carried as whole-list replacements.
        ///
        /// Part of the cross-crate drift surface of finding 10: iterating this list,
        /// `patok-tui`'s drift test asserts every registry key has an overlay row and
        /// a `to_proto` case, so a field missing anywhere fails that test instead of
        /// drifting silently.
        pub const DAEMON_FIELDS: &[&str] = daemon_names! {
            keys []
            $( $entry )*
        };

        /// Daemon fields read at the point of use, so a change applies immediately:
        /// everything else parameterizes a unit of work and takes effect at the next
        /// such start. A new field joins whichever list matches how it is actually
        /// consumed (the `immediate` marker of its table entry).
        pub(crate) const IMMEDIATE_DAEMON_FIELDS: &[&str] = daemon_immediate! {
            keys []
            $( $entry )*
        };

        /// The daemon field registry: every `[daemon]` key and what it accepts.
        ///
        /// Part of the cross-crate drift surface of finding 10: the settings overlay
        /// and both proto mappers read a key's kind through this lookup, and the
        /// drift test in `patok-tui` asserts their coverage of every
        /// [`DAEMON_FIELDS`] key.
        pub fn daemon_field(name: &str) -> Option<FieldKind> {
            $(
                daemon_entry! { kind, name, $entry }
            )*
            None
        }

        /// The field's effective (post-merge, post-normalization) value, as reported
        /// back with a [`crate::ApplyTiming`] broadcast; `None` for a name
        /// outside the registry or a composite key.
        pub fn daemon_field_value(
            settings: &DaemonSettings,
            field: &str,
        ) -> Option<SettingValue> {
            $(
                daemon_entry! { value, settings, field, $entry }
            )*
            None
        }

        /// The help text of one settings-overlay field key, from its table entry;
        /// `None` for a key with no help text.
        fn field_help(key: &str) -> Option<&'static str> {
            $(
                daemon_entry! { help, key, $entry }
            )*
            None
        }

        /// The settings-overlay row label of one daemon field key, from its table
        /// entry; `None` for a key with no label (the composite keys carry none).
        ///
        /// Part of the cross-crate drift surface of finding 10: the settings overlay
        /// builds each daemon row's label through this lookup, so the label lives
        /// with the field's kind, default and help instead of a hand-written row.
        pub fn daemon_label(key: &str) -> Option<&'static str> {
            $(
                daemon_entry! { label, key, $entry }
            )*
            None
        }

        /// Whether a layer has a non-`None` value for the field named `field`.
        pub fn layer_sets(layer: &DaemonLayer, field: &str) -> bool {
            $(
                daemon_entry! { set, layer, field, $entry }
            )*
            false
        }
    };
}
daemon_table! {
    /// The merged, normalized daemon settings. Every field here is read by the engine
    /// or shell; add a field only together with its consumer.
    entries {
        // Profile selection (section 3).
        [/// The selected profile; None is the default profile.
         selector profile "profile" label "profile" help "The active profile name. Unset, empty string or 'default' uses the default profile. A change applies at the next task start, or at the next group when a groupwise option is on."],
        // Routing (section 4).
        [opt_str research_model "research_model" label "research model" help "The model the research role runs on; empty uses the provider's default."],
        [opt_str planner_model "planner_model" label "planner model" help "The model the planner role runs on; empty uses the provider's default."],
        [opt_str builder_model "builder_model" label "builder model" help "The model the builder role runs on; empty uses the provider's default."],
        [opt_str reviewer_model "reviewer_model" label "reviewer model" help "The model the reviewer role runs on; empty uses the provider's default."],
        [opt_str discovery_model "discovery_model" label "discovery model" help "The model the discovery role runs on; empty uses the provider's default."],
        [provider research_provider "research_provider" label "research provider" help "The provider the research role runs on. Applies at the next research session start."],
        [provider planner_provider "planner_provider" label "planner provider" help "The provider the planner role runs on. Applies at the next planner session start."],
        [provider builder_provider "builder_provider" label "builder provider" help "The provider the builder role runs on. Applies at the next builder session start."],
        [provider reviewer_provider "reviewer_provider" label "reviewer provider" help "The provider the reviewer role runs on. Applies at the next reviewer session start."],
        [provider discovery_provider "discovery_provider" label "discovery provider" help "The provider the discovery role runs on. Applies at the next discovery session start."],
        // Per-role extra agents (SPEC section 2): an array-of-tables list of `{provider, model?}` entries.
        // Agent 1 is the `<role>_provider` / `<role>_model` pair above.
        [agents research_extra_agents "research_extra_agents" label "research extra agents" help "Extra agents for the research role. Each entry: { provider = \"codex\", model = \"gpt-5\" }. A higher layer replaces the whole list; [] clears it. Duplicate (provider, model) pairs are warned and dropped (agent 1 always wins)."],
        [agents planner_extra_agents "planner_extra_agents" label "planner extra agents" help "Extra agents for the planner role. Each entry: { provider = \"codex\", model = \"gpt-5\" }. A higher layer replaces the whole list; [] clears it. Duplicate (provider, model) pairs are warned and dropped (agent 1 always wins)."],
        [agents builder_extra_agents "builder_extra_agents" label "builder extra agents" help "Extra agents for the builder role. Each entry: { provider = \"codex\", model = \"gpt-5\" }. A higher layer replaces the whole list; [] clears it. Duplicate (provider, model) pairs are warned and dropped (agent 1 always wins)."],
        [agents reviewer_extra_agents "reviewer_extra_agents" label "reviewer extra agents" help "Extra agents for the reviewer role. Each entry: { provider = \"codex\", model = \"gpt-5\" }. A higher layer replaces the whole list; [] clears it. Duplicate (provider, model) pairs are warned and dropped (agent 1 always wins)."],
        [agents discovery_extra_agents "discovery_extra_agents" label "discovery extra agents" help "Extra agents for the discovery role. Each entry: { provider = \"codex\", model = \"gpt-5\" }. A higher layer replaces the whole list; [] clears it. Duplicate (provider, model) pairs are warned and dropped (agent 1 always wins)."],
        // Pipeline flow (section 5).
        [enum run_mode "run_mode" RunMode label "run mode" help "sprint (default) or continuous. The running loop keeps the mode it started with; a change applies at the next run."],
        [stages stages "stages" help "The pipeline stage list. Only the review stage can be disabled: enabled = false on research, plan or build is ignored with a warning, and those stages still run."],
        [/// Whether a Simple-classified task skips the research stage (T68.1).
         bool skip_research_for_simple "skip_research_for_simple" label "skip for simple tasks" help "Simple tasks skip the research stage (default on)." default true],
        [bool skip_review_for_simple "skip_review_for_simple" label "skip for simple tasks" help "Simple tasks skip the review stage, only when the builder's verification exited cleanly (default on)." default true],
        [uint review_confidence_threshold "review_confidence_threshold" label "skip after N passes" help "Consecutive review passes needed before learned confidence may skip the review for matching task shapes (simple and medium tasks only); 0 disables. Default 5." expect "a whole number" default 5],
        [bool groupwise_research "groupwise_research" label "groupwise" help "Research each group (tasks with the same number) once, before its first task, and reuse that report for the group's other tasks (default off)." default false],
        [bool groupwise_plan "groupwise_plan" label "groupwise" help "Plan each group (tasks with the same number) once, before its first task; each builder implements only its own task from that plan. Needs the planner enabled (default off)." default false],
        [bool groupwise_review "groupwise_review" label "groupwise" help "Skip the review for all but the last task of each group (consecutive tasks with the same number); that task's review covers every commit in the group (default on)." default true],
        [bool review_in_loop "review_in_loop" label "enabled" help "Run the reviewer stage; when off, a task counts as validated by the builder's verification alone (default on)." default true],
        [uint review_multipass_threshold "review_multipass_threshold" label "multipass threshold" help "Above this many changed files the reviewer splits into per-file passes plus one integration pass; 0 disables. Default 0." expect "a whole number" default 0],
        [float_range confidence_threshold "confidence_threshold" label "finding confidence" help "Lower-confidence findings are only recorded in the report. Range 0.0-1.0, default 0.5." range 0.0..=1.0 default 0.5],
        [enum review_task_severity "review_task_severity" Severity label "task severity" help "Minimum severity for a review finding to become an R task: high, medium (default) or low. Findings below this severity are only recorded in the report."],
        [uint review_fix_rounds "review_fix_rounds" label "fix rounds" help "Maximum rounds of R tasks per group. 0 adds none. Default 2." expect "a whole number" default 2],
        [bool auto_push_enabled "auto_push_enabled" label "auto-push enabled" help "When on, push HEAD to auto_push_remote (git push <remote> HEAD) after each completed task group (default off)." immediate default false],
        [free_str auto_push_remote "auto_push_remote" label "auto-push remote" help "The remote pushed to (git push <remote> HEAD) after each completed task group when auto-push is enabled; empty means no push. Default origin." immediate default "origin".into()],
        [positive_uint discovery_cooldown_secs "discovery_cooldown_secs" label "cooldown" help "Minimum time between discovery rounds, in seconds. Default 300 (5 minutes)." expect "a whole number of seconds greater than zero" default super::DEFAULT_DISCOVERY_COOLDOWN_SECS],
        [positive_uint discovery_cooldown_cap_secs "discovery_cooldown_cap_secs" label "cooldown cap" help "The discovery cooldown doubles after each round, up to this cap in seconds. Default 1800 (30 minutes)." expect "a whole number of seconds greater than zero" default super::DEFAULT_DISCOVERY_COOLDOWN_CAP_SECS],
        [/// Whether a plan session runs before each builder session (T10.1).
         bool plan_enabled "plan_enabled" label "enabled" help "Whether a plan session runs before each builder session." default true],
        // Timing (section 6).
        [positive_uint agent_timeout_secs "agent_timeout_secs" label "agent timeout" help "How long one agent invocation may idle, in seconds, before it is stopped; the hard timeout is four times this. Default 600." expect "a whole number of seconds greater than zero" default 600],
        [uint pause_between_tasks_secs "pause_between_tasks_secs" label "pause between tasks" help "Pause between two tasks, in seconds. Default 10." expect "a whole number of seconds" default 10],
        [uint pause_between_agents_secs "pause_between_agents_secs" label "pause between agents" help "Pause between two agent invocations, in seconds. Default 3." expect "a whole number of seconds" default 3],
        [uint pause_between_cycles_secs "pause_between_cycles_secs" label "pause between cycles" help "Pause between build cycles, in seconds. Default 30." expect "a whole number of seconds" default 30],
        [bool adaptive_pauses "adaptive_pauses" label "adaptive pauses" help "Shorten the pauses to about 500 ms when the last agent was not rate limited (default on)." default true],
        [uint engine_idle_timeout_secs "engine_idle_timeout_secs" label "engine idle timeout" help "When no shell is attached and the engine has been idle this long, it shuts itself down. Default 1800 (30 minutes)." expect "a whole number of seconds" default 1800],
        // History (section 8).
        [opt_str history_dir "history_dir" label "history dir" help "Root directory of the session history (per-session and per-task logs); empty uses history/ in the project data directory."],
        [uint history_retention_tasks "history_retention_tasks" label "history retention tasks" help "How many tasks the history keeps. Default 1000." expect "a whole number" default 1000],
        [uint history_retention_days "history_retention_days" label "history retention days" help "How many days the history keeps its task records. Default 30." expect "a whole number" default 30],
        [/// Output lines kept in each output pane and in the history's output.log and orchestrator.log (T31.1).
         positive_uint output_line_limit "output_line_limit" label "output line limit" help "Output lines kept in each output pane and in the history's output.log and orchestrator.log; older lines are dropped. Default 10000." immediate expect "a whole number of lines greater than zero" default patok_core::output::DEFAULT_OUTPUT_LIMIT as u64],
    }
    normalize settings {
    }
}

impl DaemonSettings {
    /// Copies the profile name and every profile key (the 29 entries of
    /// [`PROFILE_KEYS`]) from `from` into `self`, and nothing else: `run_mode`
    /// and the other non-profile settings stay as they are. A profile switch in
    /// the engine applies through this at the task or group boundary, so the
    /// running session picks up the new profile's role settings without
    /// leaking unrelated central edits (T15.2, SPEC section 12).
    pub fn apply_profile_settings(&mut self, from: &DaemonSettings) {
        self.profile = from.profile.clone();
        self.research_model = from.research_model.clone();
        self.research_provider = from.research_provider;
        self.research_extra_agents = from.research_extra_agents.clone();
        self.planner_model = from.planner_model.clone();
        self.planner_provider = from.planner_provider;
        self.planner_extra_agents = from.planner_extra_agents.clone();
        self.builder_model = from.builder_model.clone();
        self.builder_provider = from.builder_provider;
        self.builder_extra_agents = from.builder_extra_agents.clone();
        self.reviewer_model = from.reviewer_model.clone();
        self.reviewer_provider = from.reviewer_provider;
        self.reviewer_extra_agents = from.reviewer_extra_agents.clone();
        self.discovery_model = from.discovery_model.clone();
        self.discovery_provider = from.discovery_provider;
        self.discovery_extra_agents = from.discovery_extra_agents.clone();
        self.skip_research_for_simple = from.skip_research_for_simple;
        self.groupwise_research = from.groupwise_research;
        self.plan_enabled = from.plan_enabled;
        self.groupwise_plan = from.groupwise_plan;
        self.review_in_loop = from.review_in_loop;
        self.skip_review_for_simple = from.skip_review_for_simple;
        self.review_confidence_threshold = from.review_confidence_threshold;
        self.groupwise_review = from.groupwise_review;
        self.review_multipass_threshold = from.review_multipass_threshold;
        self.confidence_threshold = from.confidence_threshold;
        self.review_task_severity = from.review_task_severity;
        self.review_fix_rounds = from.review_fix_rounds;
        self.discovery_cooldown_secs = from.discovery_cooldown_secs;
        self.discovery_cooldown_cap_secs = from.discovery_cooldown_cap_secs;
    }

    /// Whether any groupwise option is on: a profile switch waits for the next
    /// group when one is on in either the running or the new settings (SPEC
    /// section 12).
    pub fn any_groupwise(&self) -> bool {
        self.groupwise_research || self.groupwise_plan || self.groupwise_review
    }
}

impl Fields<'_> {
    /// The pipeline stage list (`[[daemon.stages]]`): merged by stage across layers. An
    /// entry whose `id` is unusable or names no accepted stage id is skipped with a
    /// warning; each of its fields with a wrong type falls back to that field's
    /// default.
    fn stages(&mut self, value: &toml::Value) -> Option<Vec<RawStage>> {
        let Some(entries) = value.as_array() else {
            self.warnings.push(format!(
                "{}: {}.stages must be an array of stage tables, got {value}; using the default",
                self.path.display(),
                self.schema
            ));
            return None;
        };
        let mut stages = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let Some(table) = entry.as_table() else {
                self.warnings.push(format!(
                    "{}: {}.stages entry {index} must be a table, got {entry}; skipping it",
                    self.path.display(),
                    self.schema
                ));
                continue;
            };
            let Some(id) = table
                .get("id")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                self.warnings.push(format!(
                    "{}: {}.stages entry {index} must have a non-empty string `id`; skipping it",
                    self.path.display(),
                    self.schema
                ));
                continue;
            };
            let Some(stage) = parse_stage_id(id) else {
                self.warnings.push(format!(
                    "{}: {}.stages entry {index} must name a pipeline stage ({ACCEPTED_STAGE_IDS}), got {id}; skipping it",
                    self.path.display(),
                    self.schema
                ));
                continue;
            };
            let mut entry = RawStage {
                stage,
                label: None,
                enabled: None,
                prompt: None,
            };
            for (field, value) in table {
                match field.as_str() {
                    "id" => {}
                    "label" => {
                        entry.label = self.string(&format!("stages entry `{id}` label"), value)
                    }
                    "enabled" => {
                        entry.enabled = self.boolean(&format!("stages entry `{id}` enabled"), value)
                    }
                    "prompt" => {
                        entry.prompt = self.string(&format!("stages entry `{id}` prompt"), value)
                    }
                    other => self.unknown(&format!("stages entry `{id}` key `{other}`")),
                }
            }
            stages.push(entry);
        }
        Some(stages)
    }

    /// Parses a list of extra agents for a role (`[[daemon.<role>_extra_agents]]` or
    /// inline array of tables). Wrong types fall back to the default with a warning;
    /// unknown keys in an entry warn and are skipped; an entry missing a provider or
    /// with an unrecognized provider name is skipped with a warning (and a hard error
    /// for the unrecognized name). The caller (the `parse` arm of `daemon_entry!`)
    /// passes `errors` through so an invalid provider value blocks runs.
    fn extra_agents(
        &mut self,
        key: &str,
        value: &toml::Value,
        errors: &mut Vec<String>,
    ) -> Option<Vec<RawExtraAgent>> {
        let Some(entries) = value.as_array() else {
            self.warnings.push(format!(
                "{}: {}.{} must be an array of agent tables, got {}; using the default",
                self.path.display(),
                self.schema,
                key,
                value
            ));
            return None;
        };
        let mut agents = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let Some(table) = entry.as_table() else {
                self.warnings.push(format!(
                    "{}: {}.{} entry {} must be a table, got {}; skipping it",
                    self.path.display(),
                    self.schema,
                    key,
                    index,
                    entry
                ));
                continue;
            };
            let mut raw = RawExtraAgent {
                provider: None,
                model: None,
            };
            for (field, value) in table {
                match field.as_str() {
                    "provider" => {
                        let Some(name) = value.as_str() else {
                            self.warnings.push(format!(
                                "{}: {}.{} entry {}: `provider` must be a string, got {}; skipping it",
                                self.path.display(),
                                self.schema,
                                key,
                                index,
                                value
                            ));
                            continue;
                        };
                        match ProviderName::parse(name) {
                            Some(provider) => raw.provider = Some(provider),
                            None => {
                                errors.push(format!(
                                    "invalid config {}: {}.{}[{}].provider must be a provider name ({}), got {value}",
                                    self.path.display(),
                                    self.schema,
                                    key,
                                    index,
                                    ProviderName::ACCEPTED_SPELLINGS
                                ));
                                continue;
                            }
                        }
                    }
                    "model" => {
                        raw.model = self.free_string(
                            &format!("{}.{}[{}].model", self.schema, key, index),
                            value,
                        );
                    }
                    other => {
                        self.unknown(&format!("{}.{}[{}].key `{other}`", self.schema, key, index))
                    }
                }
            }
            // Skip entries without a provider
            if raw.provider.is_none() {
                self.warnings.push(format!(
                    "{}: {}.{} entry {}: missing or invalid `provider`; skipping it",
                    self.path.display(),
                    self.schema,
                    key,
                    index
                ));
                continue;
            }
            agents.push(raw);
        }
        Some(agents)
    }
}

/// The four default pipeline stages.
fn default_stages() -> Vec<StageConfig> {
    [
        (Stage::Research, "RESEARCH"),
        (Stage::Plan, "PLAN"),
        (Stage::Build, "BUILD"),
        (Stage::Review, "REVIEW"),
    ]
    .into_iter()
    .map(|(stage, label)| StageConfig {
        stage,
        label: label.into(),
        enabled: true,
        prompt: None,
    })
    .collect()
}

/// The stage list merges by stage: a higher entry
/// overrides only that stage's fields, a stage a file omits keeps the lower definition,
/// and a stage a higher layer introduces is appended after the lower list.
fn merge_stages(
    lower: Option<Vec<RawStage>>,
    higher: Option<Vec<RawStage>>,
) -> Option<Vec<RawStage>> {
    match (lower, higher) {
        (None, None) => None,
        (Some(lower), None) => Some(lower),
        (lower, Some(higher)) => {
            let mut merged = lower.unwrap_or_default();
            for stage in higher {
                if let Some(existing) = merged.iter_mut().find(|s| s.stage == stage.stage) {
                    existing.label = stage.label.or(existing.label.take());
                    existing.enabled = stage.enabled.or(existing.enabled.take());
                    existing.prompt = stage.prompt.or(existing.prompt.take());
                } else {
                    merged.push(stage);
                }
            }
            Some(merged)
        }
    }
}

/// The daemon-schema environment overrides: the agent
/// timeout, under two variable names (the first valid one wins).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonEnv {
    /// [`PATOK_AGENT_TIMEOUT_SECS`] and its alias [`PATOK_AGENT_TIMEOUT`].
    pub agent_timeout_secs: [Option<String>; 2],
}

impl DaemonEnv {
    pub const AGENT_TIMEOUT_VARS: [&'static str; 2] =
        ["PATOK_AGENT_TIMEOUT_SECS", "PATOK_AGENT_TIMEOUT"];

    pub fn from_process_env() -> Self {
        let var = |k: &str| std::env::var(k).ok();
        Self {
            agent_timeout_secs: [
                var(Self::AGENT_TIMEOUT_VARS[0]),
                var(Self::AGENT_TIMEOUT_VARS[1]),
            ],
        }
    }
}

/// The result of loading the daemon schema.
#[derive(Clone, Debug, Default)]
pub struct DaemonConfig {
    pub settings: DaemonSettings,
    /// Skip-and-fallback warnings; the caller logs them.
    pub warnings: Vec<String>,
    /// Hard errors that must refuse runs: unrecognized provider values.
    pub errors: Vec<String>,
    /// Override sources: for each daemon field that is set above the user files
    /// (patok reads `config.toml` and saves to `config.local.toml`; neither is an
    /// override), maps the key to the source name (the project's `patok.config.toml`
    /// or an environment variable name).
    pub overrides: BTreeMap<String, String>,
    /// All profiles defined across config files, mapped by name to their info.
    pub profiles: BTreeMap<String, ProfileInfo>,
    /// The keys set in the default profile (top-level [daemon] before active profile merge).
    pub default_keys: Vec<String>,
}

/// Parses a `[daemon.profiles]` table from a config file.
/// Returns a map from profile name to the profile's layer.
/// - Warns if `profiles` is not a table
/// - Warns for each profile entry that is not a table
/// - Trims profile names; skips empty names with a warning
/// - Warns and skips a profile named "default" (it's the top-level baseline)
/// - Warns about non-profile keys in profile tables and ignores them
/// - Handles `*_model = ""` or whitespace-only as explicit empty
/// - An empty table still defines the profile (it overrides nothing)
pub(crate) fn parse_profiles(
    value: Option<&toml::Value>,
    path: &Path,
    warnings: &mut Vec<String>,
    errors: &mut Vec<String>,
) -> BTreeMap<String, DaemonLayer> {
    let Some(toml::Value::Table(profiles_table)) = value else {
        if let Some(v) = value {
            warnings.push(format!(
                "{}: daemon.profiles must be a table, got {}; ignoring it",
                path.display(),
                v
            ));
        }
        return BTreeMap::new();
    };

    let mut result = BTreeMap::new();
    for (name, profile_value) in profiles_table {
        let name = name.trim();
        if name.is_empty() {
            warnings.push(format!(
                "{}: daemon.profiles has an empty name; skipping it",
                path.display()
            ));
            continue;
        }
        if name.eq_ignore_ascii_case("default") {
            warnings.push(format!(
                "{}: daemon.profiles.\"default\" is ignored; the default profile is the top-level [daemon] keys",
                path.display()
            ));
            continue;
        }

        let toml::Value::Table(profile_table) = profile_value else {
            warnings.push(format!(
                "{}: daemon.profiles.\"{}\" must be a table, got {}; skipping it",
                path.display(),
                name,
                profile_value
            ));
            continue;
        };

        // Parse the profile table as a daemon layer, but only for profile keys
        let mut layer = DaemonLayer::default();
        let schema_prefix = format!("daemon.profiles.\"{}\"", name);
        let mut f = Fields {
            path,
            schema: &schema_prefix,
            warnings,
        };

        // Process each key in the profile table
        for (key, value) in profile_table {
            if !is_profile_key(key.as_str()) {
                f.warnings.push(format!(
                    "{}: {} has an unknown key \"{}\"; only role settings are allowed in profiles",
                    path.display(),
                    schema_prefix,
                    key
                ));
                continue;
            }

            // Parse each profile key appropriately
            match key.as_str() {
                "research_model" | "planner_model" | "builder_model" | "reviewer_model"
                | "discovery_model" => {
                    // For model fields, empty string is meaningful
                    if let Some(s) = value.as_str() {
                        let trimmed = s.trim();
                        let field_value = if trimmed.is_empty() {
                            Some(String::new())
                        } else {
                            Some(trimmed.to_string())
                        };
                        match key.as_str() {
                            "research_model" => layer.research_model = field_value,
                            "planner_model" => layer.planner_model = field_value,
                            "builder_model" => layer.builder_model = field_value,
                            "reviewer_model" => layer.reviewer_model = field_value,
                            "discovery_model" => layer.discovery_model = field_value,
                            _ => {}
                        }
                    } else {
                        f.warnings.push(format!(
                            "{}: {}.{} must be a string, got {}; using default",
                            path.display(),
                            schema_prefix,
                            key,
                            value
                        ));
                    }
                }
                "research_provider" | "planner_provider" | "builder_provider"
                | "reviewer_provider" | "discovery_provider" => {
                    let provider = match key.as_str() {
                        "research_provider" => &mut layer.research_provider,
                        "planner_provider" => &mut layer.planner_provider,
                        "builder_provider" => &mut layer.builder_provider,
                        "reviewer_provider" => &mut layer.reviewer_provider,
                        "discovery_provider" => &mut layer.discovery_provider,
                        _ => unreachable!(),
                    };
                    *provider = f.provider(key, value, errors);
                }
                "research_extra_agents"
                | "planner_extra_agents"
                | "builder_extra_agents"
                | "reviewer_extra_agents"
                | "discovery_extra_agents" => {
                    let agents = match key.as_str() {
                        "research_extra_agents" => &mut layer.research_extra_agents,
                        "planner_extra_agents" => &mut layer.planner_extra_agents,
                        "builder_extra_agents" => &mut layer.builder_extra_agents,
                        "reviewer_extra_agents" => &mut layer.reviewer_extra_agents,
                        "discovery_extra_agents" => &mut layer.discovery_extra_agents,
                        _ => unreachable!(),
                    };
                    *agents = f.extra_agents(key, value, errors);
                }
                _ => {
                    // Every other profile key (the non-agent role settings) parses
                    // with exactly the top-level `[daemon]` type rules: a one-entry
                    // table through `parse_table`, so the profile layer and the
                    // top-level layer cannot drift apart.
                    let mut one = toml::Table::new();
                    one.insert(key.clone(), value.clone());
                    let parsed = parse_table(&one, path, f.schema, f.warnings, errors);
                    layer = merge(layer, parsed);
                }
            }
        }

        result.insert(name.to_string(), layer);
    }
    result
}

/// One file's definition of a profile inside [`load_daemon`]: the override source
/// name (only the project file has one -- both user files are the baseline), the
/// file's name when patok does not write it (every file but the local save target,
/// reported by the profile rename/delete refusal), and the parsed layer.
struct ProfilePart {
    source: Option<String>,
    read_only_file: Option<String>,
    layer: DaemonLayer,
}

/// Loads and merges the daemon schema across the four file layers and the environment.
/// The project layer lives in `data_dir` (the project's slot of the projects dir); a
/// legacy project-root config is migrated there first.
pub fn load_daemon(
    files: &ConfigFiles,
    project_dir: &Path,
    data_dir: &Path,
    env: &DaemonEnv,
) -> DaemonConfig {
    load_daemon_with_profile(files, project_dir, data_dir, env, None)
}

/// [`load_daemon`] with one profile forced into the merged top-level
/// `profile` before the active profile is determined: the named profile is
/// selected in place of the configured one, winning even over a profile a
/// config file sets (`default` normalizes to no profile, like a configured
/// `default`). Nothing is written; the central settings of a running engine
/// are untouched -- the caller uses the result for one session only (a
/// headless `--profile` run).
pub fn load_daemon_with_profile(
    files: &ConfigFiles,
    project_dir: &Path,
    data_dir: &Path,
    env: &DaemonEnv,
    profile: Option<&str>,
) -> DaemonConfig {
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    migrate_project_file(project_dir, data_dir, &mut warnings);

    // Track which layer sets which field for override source reporting.
    // Layers are processed from low to high, so later entries override earlier ones.
    let mut overrides = BTreeMap::new();
    let project_path = project_file(data_dir);

    let user_global = files.user_global.as_deref();
    let user_local = files.user_local.as_deref();

    let mut merged = DaemonLayer::default();

    // Collect profile definitions from all files, paired with their source and with
    // the name of the file when patok does not write it (every file but the local
    // save target), which profile rename/delete refusal reports.
    // Each file can define profiles in [daemon.profiles]
    let mut all_profiles: BTreeMap<String, Vec<ProfilePart>> = BTreeMap::new();

    // First pass: parse top-level layers and profiles from all files
    let mut top_level_layers: Vec<(Option<String>, DaemonLayer)> = Vec::new();

    for path in [user_global, user_local, Some(&project_path)]
        .into_iter()
        .flatten()
    {
        let Some(mut table) = crate::read_layer_table(path, "daemon", "tui", &mut warnings) else {
            continue;
        };

        // The setting's old spelling is still read; within one file the new key wins.
        if let Some(old) = table.remove(OLD_GROUPWISE_REVIEW_KEY) {
            table.entry("groupwise_review").or_insert(old);
        }

        // Extract profiles table before parsing the main layer
        let profiles_value = table.remove("profiles");
        // Only the project file is an override source: both user files are the
        // baseline -- patok reads `config.toml` and saves to `config.local.toml`.
        let source = if *path == project_path {
            Some(PROJECT_FILE.to_string())
        } else if user_local == Some(path) || user_global == Some(path) {
            None
        } else {
            Some(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
        };

        // The file's name for the profile rename/delete refusal: every file patok
        // does not write, so everything but the local save target.
        let read_only_file = if user_local == Some(path) {
            None
        } else if *path == project_path {
            Some(PROJECT_FILE.to_string())
        } else if user_global == Some(path) {
            Some(USER_FILE.to_string())
        } else {
            Some(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
        };

        // Parse profiles from this file
        let file_profiles =
            parse_profiles(profiles_value.as_ref(), path, &mut warnings, &mut errors);
        for (profile_name, profile_layer) in file_profiles {
            all_profiles
                .entry(profile_name.clone())
                .or_default()
                .push(ProfilePart {
                    source: source.clone(),
                    read_only_file: read_only_file.clone(),
                    layer: profile_layer,
                });
        }

        // Parse the top-level daemon layer
        let layer = parse_layer(&table, path, &mut warnings, &mut errors);
        top_level_layers.push((source.clone(), layer));
    }

    // Track override source for the profile field itself before consuming top_level_layers
    for (source, layer) in &top_level_layers {
        if layer.profile.is_some()
            && let Some(source_str) = source
        {
            overrides.insert("profile".to_string(), source_str.clone());
        }
    }

    // Merge top-level layers (without profiles)
    for (source, layer) in top_level_layers {
        if let Some(source) = source {
            for &field in DAEMON_FIELDS {
                if layer_sets(&layer, field) {
                    overrides.insert(field.to_string(), source.clone());
                }
            }
        }
        merged = merge(merged, layer);
    }

    // Save the merged top-level layer before profile application for default_keys
    let merged_before_profile = merged.clone();

    // Merge profiles by name across all files
    // For each profile, merge its layers from all files (lowest to highest)
    let mut merged_profiles: BTreeMap<String, DaemonLayer> = BTreeMap::new();
    for (profile_name, profile_parts) in &all_profiles {
        let mut profile_merged = DaemonLayer::default();
        for part in profile_parts {
            profile_merged = merge(profile_merged, part.layer.clone());
        }
        merged_profiles.insert(profile_name.clone(), profile_merged);
    }

    // A forced profile (a headless --profile run) is selected in place of
    // the configured one: set into the merged top level before the active
    // profile is determined, so it beats a profile any config file set. The
    // normalisation below turns `default` into no profile.
    if let Some(profile) = profile {
        merged.profile = Some(profile.to_string());
    }

    // Determine the active profile
    let mut active_profile_name: Option<String> = merged.profile.clone();

    // Normalize the profile name: trim, empty or "default" becomes None
    if let Some(name) = active_profile_name.as_ref() {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            active_profile_name = None;
        } else {
            active_profile_name = Some(trimmed.to_string());
        }
    }

    // Get the active profile layer, or None for default
    let mut active_profile_layer: Option<DaemonLayer> = None;
    if let Some(ref name) = active_profile_name {
        if let Some(layer) = merged_profiles.get(name) {
            active_profile_layer = Some(layer.clone());
        } else {
            // Unknown profile name: warn and fall back to default
            warnings.push(format!(
                "profile \"{}\" is not defined in any config file; falling back to the default profile",
                name
            ));
            active_profile_name = None;
            active_profile_layer = None;
        }
    }

    // Apply the active profile over the merged top-level
    if let Some(profile_layer) = active_profile_layer {
        merged = merge(merged, profile_layer);
        // Set the profile name in the merged layer
        merged.profile = active_profile_name.clone();
    } else {
        merged.profile = None;
    }

    // Track override sources for profile keys
    // For each profile key that the active profile sets, find the highest file that sets it
    if let Some(ref profile_name) = active_profile_name
        && let Some(profile_layer) = merged_profiles.get(profile_name)
    {
        // Check which keys the profile sets
        for &key in &PROFILE_KEYS {
            if layer_sets(profile_layer, key) {
                // Find the highest source file that has this profile and sets this key
                if let Some(profile_parts) = all_profiles.get(profile_name) {
                    // Iterate from highest to lowest to find the first (highest) source
                    for part in profile_parts.iter().rev() {
                        if layer_sets(&part.layer, key) {
                            if let Some(source_str) = &part.source {
                                // Profile key overrides any top-level override
                                overrides.insert(
                                    key.to_string(),
                                    format!("profile \"{}\" in {}", profile_name, source_str),
                                );
                            } else {
                                // A user file (config.toml or config.local.toml):
                                // remove any top-level override
                                overrides.remove(key);
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    let mut settings = materialize(merged);

    // After materializing, turn every Some("") role model into None
    // This handles explicit empty model strings in profiles
    if let Some(ref model) = settings.research_model
        && model.is_empty()
    {
        settings.research_model = None;
    }
    if let Some(ref model) = settings.planner_model
        && model.is_empty()
    {
        settings.planner_model = None;
    }
    if let Some(ref model) = settings.builder_model
        && model.is_empty()
    {
        settings.builder_model = None;
    }
    if let Some(ref model) = settings.reviewer_model
        && model.is_empty()
    {
        settings.reviewer_model = None;
    }
    if let Some(ref model) = settings.discovery_model
        && model.is_empty()
    {
        settings.discovery_model = None;
    }
    if let Some(ref dir) = settings.history_dir
        && dir.is_empty()
    {
        settings.history_dir = None;
    }

    // Apply environment overrides and track the winning variable
    let env_source = apply_env(&mut settings, env, &mut warnings);
    if let Some(var_name) = env_source {
        overrides.insert("agent_timeout_secs".to_string(), var_name.to_string());
    }

    // D2: only review enablement is consumed (`review_stage_enabled`), so a
    // disabled research, plan or build entry is inert; warn instead of silently
    // ignoring it.
    for entry in &settings.stages {
        if entry.stage != Stage::Review && !entry.enabled {
            let id = entry.stage.as_str();
            warnings.push(format!(
                "ignoring daemon.stages `{id}` enabled = false: only the review stage can be disabled; the {id} stage still runs"
            ));
        }
    }

    // Build profile information: for each profile, collect which keys it sets and which files define it
    let mut profiles_map: BTreeMap<String, ProfileInfo> = BTreeMap::new();
    for (profile_name, profile_parts) in &all_profiles {
        let mut keys = Vec::new();
        let mut override_files = Vec::new();

        // Merge the profile layers and collect keys
        let mut profile_merged = DaemonLayer::default();
        for part in profile_parts {
            // Collect the files patok does not write (every file but the local one)
            if let Some(file) = &part.read_only_file
                && !override_files.contains(file)
            {
                override_files.push(file.clone());
            }
            profile_merged = merge(profile_merged, part.layer.clone());
        }

        // Collect which keys this profile sets
        for &key in &PROFILE_KEYS {
            if layer_sets(&profile_merged, key) {
                keys.push(key.to_string());
            }
        }

        profiles_map.insert(
            profile_name.clone(),
            ProfileInfo {
                keys,
                override_files,
            },
        );
    }

    // Build default_keys: keys set in the top-level merged layer before profile application
    let mut default_keys = Vec::new();
    for &key in &PROFILE_KEYS {
        if layer_sets(&merged_before_profile, key) {
            default_keys.push(key.to_string());
        }
    }

    // Apply model selection warnings and dedup - these must run AFTER profile resolution
    model_selection_warnings(&settings, &mut warnings);
    dedup_extra_agents(&mut settings, &mut warnings);

    DaemonConfig {
        settings,
        warnings,
        errors,
        overrides,
        profiles: profiles_map,
        default_keys,
    }
}

/// A model for a harness without model selection is never passed on (the
/// engine's role routing drops it); say so instead of ignoring it silently.
fn model_selection_warnings(settings: &DaemonSettings, warnings: &mut Vec<String>) {
    for (field, provider, model) in [
        (
            "research_model",
            settings.research_provider,
            settings.research_model.as_deref().unwrap_or_default(),
        ),
        (
            "planner_model",
            settings.planner_provider,
            settings.planner_model.as_deref().unwrap_or_default(),
        ),
        (
            "builder_model",
            settings.builder_provider,
            settings.builder_model.as_deref().unwrap_or_default(),
        ),
        (
            "reviewer_model",
            settings.reviewer_provider,
            settings.reviewer_model.as_deref().unwrap_or_default(),
        ),
        (
            "discovery_model",
            settings.discovery_provider,
            settings.discovery_model.as_deref().unwrap_or_default(),
        ),
    ] {
        let Some(info) = provider.kind().map(ProviderKind::info) else {
            continue;
        };
        if !model.is_empty() && !info.supports_model_selection {
            warnings.push(format!(
                "`{field} = {model:?}` ignored: {} does not support model selection",
                info.harness_name
            ));
        }
    }
    // Also warn for extra agents with a model on a provider without model selection.
    for (key, agents) in [
        ("research_extra_agents", &settings.research_extra_agents),
        ("planner_extra_agents", &settings.planner_extra_agents),
        ("builder_extra_agents", &settings.builder_extra_agents),
        ("reviewer_extra_agents", &settings.reviewer_extra_agents),
        ("discovery_extra_agents", &settings.discovery_extra_agents),
    ] {
        for agent in agents {
            let Some(info) = agent.provider.kind().map(ProviderKind::info) else {
                continue;
            };
            if agent.model.as_deref().is_some_and(|m| !m.is_empty())
                && !info.supports_model_selection
            {
                let model = agent.model.as_deref().unwrap_or_default();
                warnings.push(format!(
                    "`{key}[]` entry with provider `{}` and model `{model}` ignored: {} does not support model selection",
                    agent.provider.as_str(),
                    info.harness_name
                ));
            }
        }
    }
}

/// Deduplicates extra agents across agent 1 and the list: a pair is defined by
/// (normalized_provider, normalized_model), where the normalized provider compares
/// after parsing (so `mistral` equals `vibe`) and the normalized model is the trimmed
/// string or absent/empty for the provider default. Agent 1 always wins (it is seeded
/// first), and later entries in the list with the same pair are dropped with a warning.
/// This runs after all layers are merged, so agent 1 and the list can come from
/// different files.
fn dedup_extra_agents(settings: &mut DaemonSettings, warnings: &mut Vec<String>) {
    for (key, agent1_provider, agent1_model, extras) in [
        (
            "research_extra_agents",
            settings.research_provider,
            settings.research_model.as_deref(),
            &mut settings.research_extra_agents,
        ),
        (
            "planner_extra_agents",
            settings.planner_provider,
            settings.planner_model.as_deref(),
            &mut settings.planner_extra_agents,
        ),
        (
            "reviewer_extra_agents",
            settings.reviewer_provider,
            settings.reviewer_model.as_deref(),
            &mut settings.reviewer_extra_agents,
        ),
        (
            "discovery_extra_agents",
            settings.discovery_provider,
            settings.discovery_model.as_deref(),
            &mut settings.discovery_extra_agents,
        ),
    ] {
        let mut seen: Vec<(ProviderName, Option<String>)> = Vec::new();
        // Seed with agent 1's effective pair: its provider and model (or None for default).
        // Both are already normalized by parsing.
        seen.push((
            agent1_provider,
            agent1_model
                .map(|m| m.to_string())
                .filter(|m| !m.is_empty()),
        ));
        // Retain only unseen extras.
        extras.retain(|agent| {
            let normalized_model = agent
                .model
                .as_deref()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty());
            let pair = (agent.provider, normalized_model.clone());
            if seen.contains(&pair) {
                warnings.push(format!(
                    "`{key}[]` entry with provider `{}` and model {} is a duplicate and is ignored",
                    agent.provider.as_str(),
                    normalized_model
                        .map(|m| format!("`{m}`"))
                        .unwrap_or_else(|| "(default)".into())
                ));
                false
            } else {
                seen.push(pair);
                true
            }
        });
    }
}

/// The help text for one settings-overlay key of the daemon schema (T85.1):
/// the description of a setting row, or of a whole overlay section when the
/// key is a section's group id (`general`, `research`, `planner`, `builder`,
/// `reviewer`, `discovery`, `timeouts_and_pauses`, `git`,
/// `learnings_history`). The per-field
/// texts come from the field table's `help` entries (a composite key such as
/// `stages` carries its help there even though the overlay shows no row for
/// it), the group ones are hardcoded here, on the side that owns the settings
/// it describes; the shell routes to it by the row's declared
/// schema. `None` for a key that carries no help anywhere.
pub fn daemon_help(key: &str) -> Option<&'static str> {
    if let Some(help) = field_help(key) {
        return Some(help);
    }
    Some(match key {
        "general" => "General settings: how a run proceeds, and which profile is selected.",
        "research" => {
            "Research: the agents that investigate a task before it is planned, and when that is skipped or shared by a group."
        }
        "planner" => {
            "Planner: the agents that plan a task before it is built, whether planning runs, and whether a group shares one plan."
        }
        "builder" => "Builder: the agent that implements each task.",
        "reviewer" => {
            "Reviewer: the agents that check the built work, when the review runs, and how its findings become fix tasks."
        }
        "discovery" => {
            "Discovery: the agents that look for new work, and how long to wait between discovery rounds."
        }
        "timeouts_and_pauses" => {
            "Timing: how long an agent may idle, the pauses between tasks, agents and cycles, and how long an engine with no shell attached waits before shutting down."
        }
        "git" => "How finished work reaches git.",
        "learnings_history" => {
            "History: where the per-session and per-task logs live and how long they are kept."
        }
        _ => return None,
    })
}

/// Applies the daemon-schema environment overrides: the agent
/// timeout, under two variable names (the first valid one winning); empty or invalid
/// values are ignored with a warning. Returns the name of the variable that was applied,
/// or `None` if no valid override was found.
pub(crate) fn apply_env(
    settings: &mut DaemonSettings,
    env: &DaemonEnv,
    warnings: &mut Vec<String>,
) -> Option<&'static str> {
    let warn = |warnings: &mut Vec<String>, name: &str, value: &str| {
        warnings.push(format!("ignoring invalid {name}={value:?}"));
    };
    for (name, value) in DaemonEnv::AGENT_TIMEOUT_VARS
        .iter()
        .zip(&env.agent_timeout_secs)
    {
        let Some(value) = value else { continue };
        match value.trim().parse::<u64>() {
            Ok(secs) if secs > 0 => {
                settings.agent_timeout_secs = secs;
                return Some(name);
            }
            _ => warn(warnings, name, value),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SettingValue, set_daemon_field};

    /// The daemon schema loaded from a project-local config file holding `text`,
    /// written into the project's slot of the projects dir.
    fn load_project(text: &str) -> DaemonConfig {
        load_project_with_profile(text, None)
    }

    /// [`load_project`] with a profile forced into the merge (a headless
    /// `--profile` run's load).
    fn load_project_with_profile(text: &str, profile: Option<&str>) -> DaemonConfig {
        let project = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("patok.config.toml"), text).unwrap();
        load_daemon_with_profile(
            &ConfigFiles {
                user_global: None,
                user_local: None,
            },
            project.path(),
            data.path(),
            &DaemonEnv::default(),
            profile,
        )
    }

    /// T16.1: a forced profile beats the profile a config file sets: the
    /// project file selects `a`, the forced `b` wins and its layer applies.
    #[test]
    fn a_forced_profile_beats_the_config_files_profile() {
        let text = "[daemon]\nprofile = \"a\"\nbuilder_model = \"top\"\n\
                    [daemon.profiles.a]\nbuilder_model = \"a-model\"\n\
                    [daemon.profiles.b]\nbuilder_model = \"b-model\"\n";
        let loaded = load_project_with_profile(text, Some("b"));
        assert_eq!(loaded.settings.profile.as_deref(), Some("b"));
        assert_eq!(loaded.settings.builder_model.as_deref(), Some("b-model"));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        // Without the forced profile the configured one applies, as today.
        let configured = load_project(text);
        assert_eq!(configured.settings.profile.as_deref(), Some("a"));
        assert_eq!(
            configured.settings.builder_model.as_deref(),
            Some("a-model")
        );
    }

    /// T16.1: a forced `default` normalizes to no profile: the top-level
    /// values apply, exactly like a configured `default`.
    #[test]
    fn a_forced_default_means_no_profile() {
        let text = "[daemon]\nprofile = \"a\"\nbuilder_model = \"top\"\n\
                    [daemon.profiles.a]\nbuilder_model = \"a-model\"\n";
        let loaded = load_project_with_profile(text, Some("default"));
        assert_eq!(loaded.settings.profile, None);
        assert_eq!(loaded.settings.builder_model.as_deref(), Some("top"));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    /// T16.1: `None` matches `load_daemon` exactly -- the plain load is the
    /// delegated case.
    #[test]
    fn no_forced_profile_matches_the_plain_load() {
        let text = "[daemon]\nprofile = \"a\"\nbuilder_model = \"top\"\n\
                    [daemon.profiles.a]\nbuilder_model = \"a-model\"\n";
        let forced = load_project_with_profile(text, None);
        let plain = load_project(text);
        assert_eq!(forced.settings.profile, plain.settings.profile);
        assert_eq!(forced.settings.builder_model, plain.settings.builder_model);
        assert_eq!(forced.warnings, plain.warnings);
        assert_eq!(forced.errors, plain.errors);
    }

    #[test]
    fn a_vibe_role_model_does_not_warn() {
        let loaded = load_project(
            "[daemon]\nbuilder_provider = \"vibe\"\nbuilder_model = \"mistral-small\"\n",
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn the_mistral_alias_does_not_warn_either() {
        let loaded =
            load_project("[daemon]\nreviewer_provider = \"mistral\"\nreviewer_model = \"x\"\n");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn model_capable_and_empty_models_do_not_warn() {
        let loaded = load_project(
            "[daemon]\nbuilder_provider = \"codex\"\nbuilder_model = \"gpt-5\"\n\
             planner_model = \"opus\"\nresearch_provider = \"vibe\"\n",
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn skip_research_for_simple_parses_and_defaults_true() {
        let loaded = load_project("[daemon]\nskip_research_for_simple = false\n");
        assert!(!loaded.settings.skip_research_for_simple);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(DaemonSettings::default().skip_research_for_simple);
    }

    #[test]
    fn auto_push_enabled_defaults_off_while_the_remote_stays_origin() {
        assert!(!DaemonSettings::default().auto_push_enabled);
        let loaded = load_project("[daemon]\nrun_mode = \"sprint\"\n");
        assert!(!loaded.settings.auto_push_enabled);
        assert_eq!(loaded.settings.auto_push_remote, "origin");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let loaded = load_project("[daemon]\nauto_push_enabled = true\n");
        assert!(loaded.settings.auto_push_enabled);
    }

    #[test]
    fn auto_push_remote_defaults_to_origin_and_keeps_an_empty_value() {
        assert_eq!(DaemonSettings::default().auto_push_remote, "origin");
        let loaded = load_project("[daemon]\nauto_push_remote = \"\"\n");
        assert_eq!(loaded.settings.auto_push_remote, "");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let loaded = load_project("[daemon]\nauto_push_remote = \"backup\"\n");
        assert_eq!(loaded.settings.auto_push_remote, "backup");
    }

    #[test]
    fn skip_review_for_simple_parses_and_defaults_true() {
        let loaded = load_project("[daemon]\nskip_review_for_simple = false\n");
        assert!(!loaded.settings.skip_review_for_simple);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(DaemonSettings::default().skip_review_for_simple);
    }

    #[test]
    fn review_multipass_threshold_defaults_to_zero_and_parses() {
        assert_eq!(DaemonSettings::default().review_multipass_threshold, 0);
        let loaded = load_project("[daemon]\n");
        assert_eq!(loaded.settings.review_multipass_threshold, 0);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let loaded = load_project("[daemon]\nreview_multipass_threshold = 8\n");
        assert_eq!(loaded.settings.review_multipass_threshold, 8);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn an_unknown_daemon_key_warns_without_refusing_runs() {
        // Keys removed from the schema (or simply mistyped) fall through to the
        // generic unknown-key arm: the config loads with defaults and a warning.
        let loaded = load_project("[daemon]\nreticulate_splines = true\n");
        assert_eq!(
            loaded.settings.reviewer_provider,
            DaemonSettings::default().reviewer_provider
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("ignoring unknown key daemon.")),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn builder_provider_codex_resolves_to_the_codex_kind() {
        let loaded = load_project("[daemon]\nbuilder_provider = \"codex\"\n");
        assert_eq!(loaded.settings.builder_provider, ProviderName::Codex);
        assert_eq!(
            loaded.settings.builder_provider.kind(),
            Some(ProviderKind::Codex)
        );
        assert_eq!(ProviderKind::Codex.as_str(), "codex");
    }

    /// The pre-rename `mistral` spelling still loads, as the `Vibe` harness.
    #[test]
    fn mistral_spelling_still_loads_as_vibe() {
        let loaded = load_project("[daemon]\nbuilder_provider = \"mistral\"\n");
        assert_eq!(loaded.settings.builder_provider, ProviderName::Vibe);
        assert_eq!(
            loaded.settings.builder_provider.kind(),
            Some(ProviderKind::Vibe)
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    /// The aliases parse to their variants exactly like the canonical spellings:
    /// trimmed and case-insensitive; anything else is rejected.
    #[test]
    fn provider_aliases_parse_to_their_variants() {
        assert_eq!(ProviderName::parse("vibe"), Some(ProviderName::Vibe));
        assert_eq!(ProviderName::parse("mistral"), Some(ProviderName::Vibe));
        assert_eq!(ProviderName::parse(" Mistral "), Some(ProviderName::Vibe));
        assert_eq!(ProviderName::parse("CLAUDE"), Some(ProviderName::Claude));
        for removed in [
            "opencode",
            "ghcopilot",
            "gh-copilot",
            "github-copilot",
            "copilot",
        ] {
            assert_eq!(ProviderName::parse(removed), None, "{removed}");
        }
        assert_eq!(ProviderName::parse("not-a-provider"), None);
        assert_eq!(ProviderName::parse(""), None);
    }

    /// The derived accepted list names every canonical spelling followed by its
    /// aliases, in the order the persistence validator's error message shows.
    #[test]
    fn accepted_spellings_list_every_alias_after_its_variant() {
        assert_eq!(
            ProviderName::accepted().collect::<Vec<_>>(),
            ["claude", "codex", "vibe", "mistral"]
        );
    }

    /// A config naming a removed provider is a load error listing only the
    /// supported spellings, and the field falls back to the default.
    #[test]
    fn removed_providers_are_rejected_on_load() {
        for s in [
            "opencode",
            "ghcopilot",
            "gh-copilot",
            "github-copilot",
            "copilot",
        ] {
            let loaded = load_project(&format!("[daemon]\nbuilder_provider = \"{s}\"\n"));
            assert_eq!(loaded.settings.builder_provider, ProviderName::Claude);
            assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
            let expected = format!(
                "must be a provider name (claude, codex, vibe (alias mistral)), got \"{s}\""
            );
            assert!(loaded.errors[0].contains(&expected), "{:?}", loaded.errors);
        }
    }

    /// The generated prose names every spelling once, each variant's aliases in
    /// parentheses after it, plural only when there are several.
    #[test]
    fn accepted_spellings_prose_names_every_spelling_and_alias() {
        assert_eq!(
            ProviderName::ACCEPTED_SPELLINGS,
            "claude, codex, vibe (alias mistral)"
        );
    }

    /// The stage-id parser accepts every pipeline spelling plus the `implement`
    /// alias, trimmed and case-insensitive; anything else is rejected.
    #[test]
    fn stage_ids_parse_through_spellings_and_the_implement_alias() {
        assert_eq!(parse_stage_id("research"), Some(Stage::Research));
        assert_eq!(parse_stage_id("plan"), Some(Stage::Plan));
        assert_eq!(parse_stage_id("build"), Some(Stage::Build));
        assert_eq!(parse_stage_id("implement"), Some(Stage::Build));
        assert_eq!(parse_stage_id(" BUILD "), Some(Stage::Build));
        assert_eq!(parse_stage_id("Implement"), Some(Stage::Build));
        assert_eq!(parse_stage_id("review"), Some(Stage::Review));
        assert_eq!(parse_stage_id("doubt"), None);
        assert_eq!(parse_stage_id(""), None);
    }

    /// A valid stages list parses into stage configs keyed by the pipeline enum:
    /// the `implement` alias keys the Build stage, an unlabelled entry takes the
    /// canonical spelling as its label, and an absent `enabled` defaults to true.
    #[test]
    fn a_valid_stages_list_parses_into_stage_configs() {
        let loaded = load_project(
            r#"[daemon]
[[daemon.stages]]
id = "research"
label = "The research stage"
prompt = "custom prompt"
[[daemon.stages]]
id = "implement"
[[daemon.stages]]
id = " REVIEW "
enabled = false
[[daemon.stages]]
id = "plan"
"#,
        );
        assert_eq!(
            loaded.settings.stages,
            vec![
                StageConfig {
                    stage: Stage::Research,
                    label: "The research stage".into(),
                    enabled: true,
                    prompt: Some("custom prompt".into()),
                },
                StageConfig {
                    stage: Stage::Build,
                    label: "build".into(),
                    enabled: true,
                    prompt: None,
                },
                StageConfig {
                    stage: Stage::Review,
                    label: "review".into(),
                    enabled: false,
                    prompt: None,
                },
                StageConfig {
                    stage: Stage::Plan,
                    label: "plan".into(),
                    enabled: true,
                    prompt: None,
                },
            ]
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

        // The default list is the four pipeline stages, all enabled.
        let defaults = DaemonSettings::default().stages;
        assert_eq!(
            defaults.iter().map(|stage| stage.stage).collect::<Vec<_>>(),
            [Stage::Research, Stage::Plan, Stage::Build, Stage::Review]
        );
        assert!(defaults.iter().all(|stage| stage.enabled));
        assert_eq!(
            defaults
                .iter()
                .map(|stage| stage.label.as_str())
                .collect::<Vec<_>>(),
            ["RESEARCH", "PLAN", "BUILD", "REVIEW"]
        );
    }

    /// A stage id naming no pipeline stage is skipped with a warning (D1): exactly
    /// one warning naming the file, the entry index, the accepted ids and the
    /// offending value; the valid sibling entries still parse -- `implement`
    /// materializes as the Build stage -- and the load carries no errors, so runs
    /// are not refused.
    #[test]
    fn an_unknown_stage_id_warns_and_the_entry_is_skipped() {
        let loaded = load_project(
            r#"[daemon]
[[daemon.stages]]
id = "review"
enabled = false
[[daemon.stages]]
id = "implement"
[[daemon.stages]]
id = "doubt"
"#,
        );
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        let warning = &loaded.warnings[0];
        assert!(warning.contains("patok.config.toml"), "{warning}");
        assert!(warning.contains("daemon.stages entry 2"), "{warning}");
        assert!(warning.contains(ACCEPTED_STAGE_IDS), "{warning}");
        assert!(warning.contains("doubt"), "{warning}");
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(
            loaded.settings.stages,
            vec![
                StageConfig {
                    stage: Stage::Review,
                    label: "review".into(),
                    enabled: false,
                    prompt: None,
                },
                StageConfig {
                    stage: Stage::Build,
                    label: "build".into(),
                    enabled: true,
                    prompt: None,
                },
            ]
        );
    }

    /// A disabled research, plan or build entry warns at load time (D2), one
    /// warning per disabled stage naming the stage and the limit: only the
    /// review stage can be disabled. The entries load unchanged -- the values
    /// are not rewritten and the load carries no errors, so runs are not
    /// refused and which stages run is unchanged.
    #[test]
    fn a_disabled_research_plan_or_build_stage_warns_that_only_review_can_be_disabled() {
        let loaded = load_project(
            r#"[daemon]
[[daemon.stages]]
id = "research"
enabled = false
[[daemon.stages]]
id = "plan"
enabled = false
[[daemon.stages]]
id = "build"
enabled = false
"#,
        );
        assert_eq!(loaded.warnings.len(), 3, "{:?}", loaded.warnings);
        for (warning, id) in loaded.warnings.iter().zip(["research", "plan", "build"]) {
            assert!(warning.contains(id), "{warning}");
            assert!(
                warning.contains("only the review stage can be disabled"),
                "{warning}"
            );
        }
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(
            loaded.settings.stages,
            vec![
                StageConfig {
                    stage: Stage::Research,
                    label: "research".into(),
                    enabled: false,
                    prompt: None,
                },
                StageConfig {
                    stage: Stage::Plan,
                    label: "plan".into(),
                    enabled: false,
                    prompt: None,
                },
                StageConfig {
                    stage: Stage::Build,
                    label: "build".into(),
                    enabled: false,
                    prompt: None,
                },
            ]
        );
    }

    /// A config disabling the review stage loads with no warning (D2): review
    /// enablement is the one stage setting the engine consumes, so the
    /// documented disable is accepted silently. A stage a configured list
    /// omits (research, plan, build here) stays its default enabled state and
    /// warns nothing either.
    #[test]
    fn disabling_the_review_stage_loads_without_a_warning() {
        let loaded = load_project(
            r#"[daemon]
[[daemon.stages]]
id = "review"
enabled = false
"#,
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(
            loaded.settings.stages,
            vec![StageConfig {
                stage: Stage::Review,
                label: "review".into(),
                enabled: false,
                prompt: None,
            }]
        );
    }

    /// The help registry (T85.1) answers every overlay key it owns with
    /// non-empty text, and nothing else.
    #[test]
    fn daemon_help_covers_its_keys_and_rejects_unknown_ones() {
        for key in [
            "builder_provider",
            "agent_timeout_secs",
            "auto_push_enabled",
            "auto_push_remote",
            "general",
            "research",
            "planner",
            "builder",
            "reviewer",
            "discovery",
            "stages",
        ] {
            let help = daemon_help(key).unwrap_or_else(|| panic!("`{key}` has no help text"));
            assert!(!help.is_empty());
        }
        // The composite `stages` key carries its field-table help even though
        // the overlay shows no row for it; groups of the other schema stay out.
        assert_eq!(daemon_help("theme"), None);
    }

    /// Finding 10: every single-value registry key carries the settings-overlay row
    /// label the overlay builds its row from, so a new setting without one fails here
    /// instead of surfacing as a missing overlay label; the composite `stages` key carries none.
    #[test]
    fn every_daemon_field_key_has_an_overlay_label() {
        for &key in DAEMON_FIELDS {
            let label = daemon_label(key).unwrap_or_else(|| panic!("`{key}` has no label"));
            assert!(!label.is_empty(), "`{key}` has an empty label");
        }
        assert_eq!(daemon_label("stages"), None, "`stages` must carry no label");
    }

    /// The per-field sample a round trip writes and reads back: valid for the field's
    /// kind, and different from both the field's default readout and the lower
    /// layer's value.
    fn sample_value(kind: &FieldKind, default: &SettingValue) -> SettingValue {
        match kind {
            FieldKind::Bool => SettingValue::Bool(!default.as_bool().expect("a boolean default")),
            FieldKind::Uint | FieldKind::PositiveUint | FieldKind::Range(..) => {
                SettingValue::Uint(default.as_uint().expect("a whole-number default") + 1)
            }
            FieldKind::FloatRange(min, max) => SettingValue::Float(min + (max - min) * 3.0 / 4.0),
            FieldKind::Str | FieldKind::OptStr | FieldKind::FreeStr => {
                SettingValue::Str("round-trip-sample".into())
            }
            FieldKind::Enum(accepted) => SettingValue::Str(accepted[accepted.len() - 1].into()),
            FieldKind::Provider => SettingValue::Str("codex".into()),
            FieldKind::Composite | FieldKind::Selector => {
                unreachable!("composite keys are not registry fields")
            }
            FieldKind::Agents => SettingValue::Agents(vec![
                AgentEntry {
                    provider: "codex".into(),
                    model: "gpt-5".into(),
                },
                AgentEntry {
                    provider: "vibe".into(),
                    model: "".into(),
                },
            ]),
        }
    }

    /// The lower layer's value for the same field: valid for the kind, different from
    /// the sample.
    fn lower_value(kind: &FieldKind, default: &SettingValue) -> SettingValue {
        match kind {
            FieldKind::Bool | FieldKind::Uint | FieldKind::PositiveUint | FieldKind::Range(..) => {
                default.clone()
            }
            FieldKind::FloatRange(min, max) => SettingValue::Float(min + (max - min) / 4.0),
            FieldKind::Str | FieldKind::OptStr | FieldKind::FreeStr => {
                SettingValue::Str("round-trip-lower".into())
            }
            FieldKind::Enum(accepted) => SettingValue::Str(accepted[0].into()),
            FieldKind::Provider => SettingValue::Str("claude".into()),
            FieldKind::Composite | FieldKind::Selector => {
                unreachable!("composite keys are not registry fields")
            }
            FieldKind::Agents => SettingValue::Agents(vec![AgentEntry {
                provider: "codex".into(),
                model: "".into(),
            }]),
        }
    }

    /// The TOML spelling of a submitted value, as the right-hand side of a config line.
    fn toml_value(value: &SettingValue) -> String {
        match value {
            SettingValue::Bool(b) => format!("{b}"),
            SettingValue::Uint(u) => format!("{u}"),
            SettingValue::Float(f) => format!("{f}"),
            SettingValue::Str(s) => format!("{s:?}"),
            SettingValue::Agents(agents) => {
                if agents.is_empty() {
                    "[]".into()
                } else {
                    let entries: Vec<_> = agents
                        .iter()
                        .map(|a| {
                            if a.model.is_empty() {
                                format!("{{ provider = {:?} }}", a.provider)
                            } else {
                                format!("{{ provider = {:?}, model = {:?} }}", a.provider, a.model)
                            }
                        })
                        .collect();
                    format!("[{}]", entries.join(", "))
                }
            }
            SettingValue::Unset => String::new(),
        }
    }

    #[test]
    fn every_daemon_field_parses_merges_and_persists_round_trip() {
        let defaults = DaemonSettings::default();
        for field in DAEMON_FIELDS {
            let kind = daemon_field(field).expect("every registry key has a kind");
            let default =
                daemon_field_value(&defaults, field).expect("every registry key has a value");
            let sample = sample_value(&kind, &default);
            assert_ne!(
                sample, default,
                "{field}: the sample must differ from the default"
            );

            // Persist: writing the sample through the settings-change flow and
            // reloading the file reports the sample back. The save target is the
            // user-local file.
            let project = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let saved = ConfigFiles {
                user_global: Some(data.path().join("config.toml")),
                user_local: Some(data.path().join("config.local.toml")),
            };
            set_daemon_field(&saved, field, sample.clone()).unwrap();
            let loaded = load_daemon(&saved, project.path(), data.path(), &DaemonEnv::default());
            assert!(loaded.warnings.is_empty(), "{field}: {:?}", loaded.warnings);
            assert!(loaded.errors.is_empty(), "{field}: {:?}", loaded.errors);
            assert_eq!(
                daemon_field_value(&loaded.settings, field),
                Some(sample.clone()),
                "{field}: the persisted sample round-trips"
            );

            // Merge: the user-local layer wins over the user-global one, and the
            // lower layer alone still carries its value.
            let user = tempfile::tempdir().unwrap();
            let lower = lower_value(&kind, &default);
            std::fs::write(
                user.path().join("config.toml"),
                format!("[daemon]\n{field} = {}\n", toml_value(&lower)),
            )
            .unwrap();
            std::fs::write(
                user.path().join("config.local.toml"),
                format!("[daemon]\n{field} = {}\n", toml_value(&sample)),
            )
            .unwrap();
            let files = ConfigFiles {
                user_global: Some(user.path().join("config.toml")),
                user_local: Some(user.path().join("config.local.toml")),
            };
            let loaded = load_daemon(
                &files,
                project.path(),
                tempfile::tempdir().unwrap().path(),
                &DaemonEnv::default(),
            );
            assert!(loaded.warnings.is_empty(), "{field}: {:?}", loaded.warnings);
            assert!(loaded.errors.is_empty(), "{field}: {:?}", loaded.errors);
            assert_eq!(
                daemon_field_value(&loaded.settings, field),
                Some(sample),
                "{field}: the higher layer wins"
            );
            let files = ConfigFiles {
                user_local: None,
                ..files
            };
            let loaded = load_daemon(
                &files,
                project.path(),
                tempfile::tempdir().unwrap().path(),
                &DaemonEnv::default(),
            );
            assert_eq!(
                daemon_field_value(&loaded.settings, field),
                Some(lower),
                "{field}: the lower layer survives alone"
            );
        }
    }

    /// The confidence-threshold range is enforced on the write path exactly like on
    /// the parse path, both reading the same bounds from the field table: the two
    /// messages name the same constraint.
    #[test]
    fn the_confidence_threshold_range_is_enforced_identically_on_both_paths() {
        let dir = tempfile::tempdir().unwrap();
        let files = ConfigFiles {
            user_global: Some(dir.path().join("config.toml")),
            user_local: Some(dir.path().join("config.local.toml")),
        };
        for rejected in [1.5, -0.5] {
            let error = set_daemon_field(
                &files,
                "confidence_threshold",
                SettingValue::Float(rejected),
            )
            .unwrap_err();
            assert_eq!(
                error.message,
                format!(
                    "daemon.confidence_threshold must be a number between 0 and 1, got {rejected}"
                )
            );
            assert!(
                !dir.path().join("config.local.toml").exists(),
                "the rejected value must not be written"
            );
        }
        // The inclusive bounds stay writable on the write path.
        for accepted in [0.0, 1.0] {
            set_daemon_field(
                &files,
                "confidence_threshold",
                SettingValue::Float(accepted),
            )
            .unwrap();
        }

        // The parse path warns with the same constraint wording and falls back to
        // the default.
        let loaded = load_project("[daemon]\nconfidence_threshold = 1.5\n");
        let shared = "daemon.confidence_threshold must be a number between 0 and 1";
        let warning = loaded
            .warnings
            .iter()
            .find(|w| w.contains(shared))
            .expect("a range warning on the parse path");
        assert!(
            warning.contains(&format!("{shared}, got 1.5; using the default")),
            "{warning}"
        );
        assert_eq!(loaded.settings.confidence_threshold, 0.5);
    }

    // ============ extra_agents tests ============

    #[test]
    fn both_toml_forms_parse_for_extra_agents() {
        // Array-of-tables form
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "codex"
[[daemon.research_extra_agents]]
provider = "claude"
model = "opus"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 2);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Codex
        );
        assert_eq!(loaded.settings.research_extra_agents[0].model, None);
        assert_eq!(
            loaded.settings.research_extra_agents[1].provider,
            ProviderName::Claude
        );
        assert_eq!(
            loaded.settings.research_extra_agents[1].model,
            Some("opus".to_string())
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

        // Inline array form
        let loaded = load_project(
            r#"[daemon]
research_extra_agents = [
  { provider = "codex" },
  { provider = "claude", model = "opus" },
]
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 2);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Codex
        );
        assert_eq!(loaded.settings.research_extra_agents[0].model, None);
        assert_eq!(
            loaded.settings.research_extra_agents[1].provider,
            ProviderName::Claude
        );
        assert_eq!(
            loaded.settings.research_extra_agents[1].model,
            Some("opus".to_string())
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn extra_agents_default_to_empty_and_blank_model_is_none() {
        let defaults = DaemonSettings::default();
        assert!(defaults.research_extra_agents.is_empty());
        assert!(defaults.planner_extra_agents.is_empty());
        assert!(defaults.reviewer_extra_agents.is_empty());
        assert!(defaults.discovery_extra_agents.is_empty());

        let loaded = load_project("[daemon]\n");
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        // blank or absent model is None
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "claude"
model = ""
[[daemon.research_extra_agents]]
provider = "codex"
"#,
        );
        // The first entry (claude with default model) is a duplicate of agent 1 (default is claude), so it's dropped
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Codex
        );
        assert_eq!(loaded.settings.research_extra_agents[0].model, None);
        // Only one warning for the duplicate
        assert_eq!(loaded.warnings.len(), 1, "warnings: {:?}", loaded.warnings);
        assert!(loaded.warnings[0].contains("is a duplicate"));
    }

    #[test]
    fn dedup_drops_extra_equal_to_agent1() {
        let loaded = load_project(
            r#"[daemon]
research_provider = "claude"
research_model = "sonnet"
[[daemon.research_extra_agents]]
provider = "claude"
model = "sonnet"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 0);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(
            loaded.warnings[0].contains("research_extra_agents[]"),
            "{}",
            loaded.warnings[0]
        );
        assert!(
            loaded.warnings[0].contains("claude"),
            "{}",
            loaded.warnings[0]
        );
        assert!(
            loaded.warnings[0].contains("is a duplicate"),
            "{}",
            loaded.warnings[0]
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn dedup_drops_repeated_extra() {
        let loaded = load_project(
            r#"[daemon]
research_provider = "claude"
[[daemon.research_extra_agents]]
provider = "codex"
[[daemon.research_extra_agents]]
provider = "codex"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Codex
        );
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(loaded.warnings[0].contains("research_extra_agents[]"));
        assert!(loaded.warnings[0].contains("is a duplicate"));
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn different_models_are_kept() {
        let loaded = load_project(
            r#"[daemon]
research_provider = "claude"
research_model = "sonnet"
[[daemon.research_extra_agents]]
provider = "claude"
model = "opus"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Claude
        );
        assert_eq!(
            loaded.settings.research_extra_agents[0].model,
            Some("opus".to_string())
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn same_pair_in_different_roles_is_kept() {
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "codex"
[[daemon.planner_extra_agents]]
provider = "codex"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert_eq!(loaded.settings.planner_extra_agents.len(), 1);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn mistral_and_vibe_are_duplicates() {
        let loaded = load_project(
            r#"[daemon]
research_provider = "vibe"
[[daemon.research_extra_agents]]
provider = "mistral"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 0);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(loaded.warnings[0].contains("research_extra_agents[]"));
        assert!(loaded.warnings[0].contains("is a duplicate"));
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn two_vibe_entries_are_duplicates() {
        let loaded = load_project(
            r#"[daemon]
research_provider = "claude"
[[daemon.research_extra_agents]]
provider = "vibe"
[[daemon.research_extra_agents]]
provider = "vibe"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Vibe
        );
        assert_eq!(loaded.settings.research_extra_agents[0].model, None);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("research_extra_agents[]") && w.contains("is a duplicate"))
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn empty_and_absent_model_are_duplicates() {
        let loaded = load_project(
            r#"[daemon]
research_provider = "claude"
research_model = ""
[[daemon.research_extra_agents]]
provider = "claude"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 0);
        // Exactly "" parses as an explicit empty (no warning); the duplicate
        // extra agent is the one warning.
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("research_extra_agents[]") && w.contains("is a duplicate"))
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn higher_layer_replaces_list() {
        let project = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        std::fs::write(
            user.path().join("config.toml"),
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "claude"
"#,
        )
        .unwrap();
        std::fs::write(
            user.path().join("config.local.toml"),
            r#"[daemon]
research_extra_agents = [
  { provider = "codex" },
]
"#,
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(user.path().join("config.toml")),
                user_local: Some(user.path().join("config.local.toml")),
            },
            project.path(),
            tempfile::tempdir().unwrap().path(),
            &DaemonEnv::default(),
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert_eq!(
            loaded.settings.research_extra_agents[0].provider,
            ProviderName::Codex
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn empty_array_clears_list() {
        let project = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        std::fs::write(
            user.path().join("config.toml"),
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "claude"
"#,
        )
        .unwrap();
        std::fs::write(
            user.path().join("config.local.toml"),
            r#"[daemon]
research_extra_agents = []
"#,
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(user.path().join("config.toml")),
                user_local: Some(user.path().join("config.local.toml")),
            },
            project.path(),
            tempfile::tempdir().unwrap().path(),
            &DaemonEnv::default(),
        );
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn agent1_in_higher_layer_dedups_list_from_lower() {
        let project = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        std::fs::write(
            user.path().join("config.toml"),
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "claude"
"#,
        )
        .unwrap();
        std::fs::write(
            user.path().join("config.local.toml"),
            r#"[daemon]
research_provider = "claude"
"#,
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(user.path().join("config.toml")),
                user_local: Some(user.path().join("config.local.toml")),
            },
            project.path(),
            tempfile::tempdir().unwrap().path(),
            &DaemonEnv::default(),
        );
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(loaded.warnings[0].contains("research_extra_agents[]"));
        assert!(loaded.warnings[0].contains("is a duplicate"));
    }

    #[test]
    fn bad_input_row_behaviors() {
        // value is not an array
        let loaded = load_project("[daemon]\nresearch_extra_agents = \"not an array\"\n");
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("must be an array"))
        );

        // entry is not a table
        let loaded = load_project(
            r#"[daemon]
research_extra_agents = ["not a table"]
"#,
        );
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("must be a table"))
        );

        // provider missing
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
model = "opus"
"#,
        );
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("missing or invalid `provider`"))
        );

        // provider has wrong type
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = 123
"#,
        );
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("must be a string"))
        );

        // unrecognized provider name
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "not-a-provider"
"#,
        );
        assert!(loaded.settings.research_extra_agents.is_empty());
        assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
        assert!(loaded.errors[0].contains("must be a provider name"));

        // unknown sub-key - use codex to avoid duplicate with default claude
        let loaded = load_project(
            r#"[daemon]
[[daemon.research_extra_agents]]
provider = "codex"
unknown = "value"
"#,
        );
        assert_eq!(loaded.settings.research_extra_agents.len(), 1);
        assert!(loaded.warnings.iter().any(|w| w.contains("unknown key")));
    }

    #[test]
    fn legacy_orchestrator_keys_load_with_unknown_key_warnings() {
        // builder_extra_agents is now a valid field, so it no longer generates
        // an unknown key warning.
        let loaded = load_project(
            "[daemon]\norchestrator_provider = \"copilot\"\norchestrator_model = \"x\"\n",
        );
        assert_eq!(loaded.warnings.len(), 2, "{:?}", loaded.warnings);
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("ignoring unknown key daemon.orchestrator_provider"))
        );
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("ignoring unknown key daemon.orchestrator_model"))
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }
    // ============ end extra_agents tests ============

    #[test]
    fn old_batch_review_key_still_reads_as_groupwise_review() {
        // `batch_review = false` alone gives `groupwise_review == false`, with no warnings.
        let loaded = load_project("[daemon]\nbatch_review = false\n");
        assert!(!loaded.settings.groupwise_review);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn both_batch_and_groupwise_review_keys_new_wins() {
        // Both keys in one file with opposite values: the new one wins, with no warnings.
        let loaded = load_project("[daemon]\nbatch_review = false\ngroupwise_review = true\n");
        assert!(loaded.settings.groupwise_review);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    #[test]
    fn old_batch_review_key_in_local_beats_new_key_in_global() {
        // Global `groupwise_review = true` plus local `batch_review = false` gives `false`.
        // The local file is the save target, not an override, so `overrides` has no
        // entry for the key.
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        // Write global config
        std::fs::write(
            dir.path().join("config.toml"),
            "[daemon]\ngroupwise_review = true\n",
        )
        .unwrap();
        // Write local config with old key
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[daemon]\nbatch_review = false\n",
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(dir.path().join("config.toml")),
                user_local: Some(dir.path().join("config.local.toml")),
            },
            data.path(),
            data.path(),
            &DaemonEnv::default(),
        );
        assert!(!loaded.settings.groupwise_review);
        assert_eq!(loaded.overrides.get("groupwise_review"), None);
    }

    /// A value in `config.local.toml` -- the save target -- produces no `overrides`
    /// entry: the settings page must not label it "set by config.local.toml" or make
    /// the row read-only. Only the project file and the environment are overrides.
    #[test]
    fn a_local_value_is_not_an_override() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[daemon]\nagent_timeout_secs = 100\nrun_mode = \"sprint\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[daemon]\nagent_timeout_secs = 200\n",
        )
        .unwrap();
        std::fs::write(
            data.path().join("patok.config.toml"),
            "[daemon]\nrun_mode = \"continuous\"\n",
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(dir.path().join("config.toml")),
                user_local: Some(dir.path().join("config.local.toml")),
            },
            data.path(),
            data.path(),
            &DaemonEnv::default(),
        );
        // The local value wins over the global one...
        assert_eq!(loaded.settings.agent_timeout_secs, 200);
        // ...but neither user file is reported as an override source.
        assert_eq!(loaded.overrides.get("agent_timeout_secs"), None);
        // The project file is.
        assert_eq!(
            loaded.overrides.get("run_mode"),
            Some(&"patok.config.toml".to_string())
        );
        assert_eq!(loaded.settings.run_mode, RunMode::Continuous);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    /// `ProfileInfo.override_files` lists the files patok does not write that define
    /// the profile: `config.toml` and the project file, but never the local save
    /// target. Rename/delete refusal reads this list.
    #[test]
    fn profile_override_files_name_the_files_patok_does_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[daemon.profiles.global]\nbuilder_provider = \"codex\"\n\
             [daemon.profiles.both]\nbuilder_provider = \"claude\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[daemon.profiles.local]\nbuilder_provider = \"codex\"\n\
             [daemon.profiles.both]\nbuilder_provider = \"codex\"\n",
        )
        .unwrap();
        std::fs::write(
            data.path().join("patok.config.toml"),
            "[daemon.profiles.project]\nbuilder_provider = \"codex\"\n\
             [daemon.profiles.both]\nbuilder_provider = \"vibe\"\n",
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(dir.path().join("config.toml")),
                user_local: Some(dir.path().join("config.local.toml")),
            },
            data.path(),
            data.path(),
            &DaemonEnv::default(),
        );
        assert_eq!(
            loaded.profiles["global"].override_files,
            vec!["config.toml".to_string()]
        );
        assert!(loaded.profiles["local"].override_files.is_empty());
        assert_eq!(
            loaded.profiles["project"].override_files,
            vec!["patok.config.toml".to_string()]
        );
        // Defined in config.toml, config.local.toml and the project file: the
        // read-only files are listed, the local save target is not.
        assert_eq!(
            loaded.profiles["both"].override_files,
            vec!["config.toml".to_string(), "patok.config.toml".to_string()]
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    /// T15.1: every profile key -- the agent keys and the non-agent role
    /// settings of SPEC section 12 -- parses inside a profile table without
    /// warnings, is listed in the profile's `ProfileInfo.keys` and takes effect
    /// when the profile is selected. A key added to `PROFILE_KEYS` but dropped
    /// by the profile parser fails here instead of drifting silently.
    #[test]
    fn every_profile_key_parses_takes_effect_and_is_listed() {
        let defaults = DaemonSettings::default();
        for key in PROFILE_KEYS {
            let kind = daemon_field(key).expect("every profile key is a registered field");
            let default =
                daemon_field_value(&defaults, key).expect("every profile key has a value");
            let sample = sample_value(&kind, &default);
            assert_ne!(
                sample, default,
                "{key}: the sample must differ from the default"
            );
            let loaded = load_project(&format!(
                "[daemon]\nprofile = \"x\"\n\n[daemon.profiles.x]\n{key} = {}\n",
                toml_value(&sample)
            ));
            assert!(loaded.warnings.is_empty(), "{key}: {:?}", loaded.warnings);
            assert!(loaded.errors.is_empty(), "{key}: {:?}", loaded.errors);
            assert!(
                loaded.profiles["x"].keys.iter().any(|k| k == key),
                "{key}: missing from ProfileInfo.keys: {:?}",
                loaded.profiles["x"].keys
            );
            assert_eq!(
                daemon_field_value(&loaded.settings, key),
                Some(sample),
                "{key}: the profile value takes effect when selected"
            );
        }
    }

    /// T15.1: a profile key the profile does not set falls back to the
    /// top-level value, so existing profiles behave as before.
    #[test]
    fn an_unset_profile_key_falls_back_to_the_top_level() {
        let loaded = load_project(
            "[daemon]\nprofile = \"x\"\nplan_enabled = false\nreview_fix_rounds = 5\n\n[daemon.profiles.x]\ndiscovery_cooldown_secs = 600\n",
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        // Set by the profile: takes effect.
        assert_eq!(loaded.settings.discovery_cooldown_secs, 600);
        // Unset in the profile: the top-level values hold.
        assert!(!loaded.settings.plan_enabled);
        assert_eq!(loaded.settings.review_fix_rounds, 5);
        // Set nowhere: the default holds.
        assert_eq!(
            loaded.settings.discovery_cooldown_cap_secs,
            crate::DEFAULT_DISCOVERY_COOLDOWN_CAP_SECS
        );
        assert!(
            loaded.profiles["x"]
                .keys
                .iter()
                .any(|k| k == "discovery_cooldown_secs")
        );
        assert!(
            !loaded.profiles["x"]
                .keys
                .iter()
                .any(|k| k == "plan_enabled"),
            "{:?}",
            loaded.profiles["x"].keys
        );
        assert!(loaded.default_keys.iter().any(|k| k == "plan_enabled"));
        assert!(
            !loaded
                .default_keys
                .iter()
                .any(|k| k == "discovery_cooldown_secs")
        );
    }

    /// T15.1: a wrong-typed or out-of-range profile value warns, naming
    /// `daemon.profiles."x".<key>`, and falls back exactly like a top-level
    /// wrong type.
    #[test]
    fn a_wrong_typed_profile_value_warns_and_falls_back() {
        let loaded = load_project(
            "[daemon]\nprofile = \"x\"\n\n[daemon.profiles.x]\nplan_enabled = \"yes\"\ndiscovery_cooldown_secs = 0\n",
        );
        assert_eq!(loaded.warnings.len(), 2, "{:?}", loaded.warnings);
        assert!(
            loaded.warnings.iter().any(|w| {
                w.contains("daemon.profiles.\"x\".plan_enabled") && w.contains("must be a boolean")
            }),
            "{:?}",
            loaded.warnings
        );
        assert!(
            loaded.warnings.iter().any(|w| {
                w.contains("daemon.profiles.\"x\".discovery_cooldown_secs")
                    && w.contains("greater than zero")
            }),
            "{:?}",
            loaded.warnings
        );
        // Both fall back to the defaults; the load carries no hard errors.
        assert!(loaded.settings.plan_enabled);
        assert_eq!(
            loaded.settings.discovery_cooldown_secs,
            crate::DEFAULT_DISCOVERY_COOLDOWN_SECS
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    }

    /// T15.1: a profile value from the project file records the profile as the
    /// override source, exactly like the agent keys.
    #[test]
    fn a_project_file_profile_value_records_the_profile_override() {
        let loaded = load_project(
            "[daemon]\nprofile = \"x\"\n\n[daemon.profiles.x]\nplan_enabled = false\nreview_fix_rounds = 4\n",
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        for key in ["plan_enabled", "review_fix_rounds"] {
            assert_eq!(
                loaded.overrides.get(key),
                Some(&format!("profile \"x\" in {}", super::PROJECT_FILE)),
                "{key}"
            );
        }
    }

    /// T15.1: a profile value from a user file beats a project-file top-level
    /// value: the profile layer merges over the whole top level, regardless of
    /// which file each comes from.
    #[test]
    fn a_user_file_profile_value_beats_a_project_top_level_value() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            user.path().join("config.toml"),
            "[daemon.profiles.x]\nplan_enabled = false\n",
        )
        .unwrap();
        std::fs::write(
            data.path().join(super::PROJECT_FILE),
            "[daemon]\nprofile = \"x\"\nplan_enabled = true\n",
        )
        .unwrap();
        let loaded = load_daemon(
            &ConfigFiles {
                user_global: Some(user.path().join("config.toml")),
                user_local: None,
            },
            project.path(),
            data.path(),
            &DaemonEnv::default(),
        );
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.settings.plan_enabled);
    }

    /// T15.1: `run_mode` and the other non-role settings stay outside
    /// profiles: a profile table setting one warns and the value is ignored.
    #[test]
    fn run_mode_in_a_profile_warns_and_is_ignored() {
        let loaded = load_project(
            "[daemon]\nprofile = \"x\"\n\n[daemon.profiles.x]\nrun_mode = \"continuous\"\n",
        );
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(
            loaded.warnings[0].contains("run_mode")
                && loaded.warnings[0].contains("only role settings"),
            "{:?}",
            loaded.warnings
        );
        assert_eq!(loaded.settings.run_mode, RunMode::Sprint);
        assert!(
            !loaded.profiles["x"].keys.iter().any(|k| k == "run_mode"),
            "{:?}",
            loaded.profiles["x"].keys
        );
    }

    /// T15.2: `apply_profile_settings` copies every profile key and nothing
    /// else. The test iterates `PROFILE_KEYS` with non-default values and
    /// compares them through `daemon_field_value`, so a hand-written copy that
    /// drifts from the key list fails here instead of silently dropping a key.
    #[test]
    fn apply_profile_settings_copies_every_profile_key_and_nothing_else() {
        let defaults = DaemonSettings::default();
        let mut from = defaults.clone();
        // Give every profile key a non-default value.
        for key in PROFILE_KEYS {
            let kind = daemon_field(key).expect("every profile key is a registered field");
            let default =
                daemon_field_value(&defaults, key).expect("every profile key has a value");
            let sample = sample_value(&kind, &default);
            assert_ne!(
                sample, default,
                "{key}: the sample must differ from the default"
            );
            set_field_value(&mut from, key, &sample);
        }
        from.profile = Some("new".into());

        let mut target = defaults.clone();
        // Non-profile fields carry sentinel values that must survive the copy.
        target.run_mode = RunMode::Continuous;
        target.agent_timeout_secs = 12345;
        target.pause_between_tasks_secs = 777;

        target.apply_profile_settings(&from);

        // Every profile key matches the source.
        for key in PROFILE_KEYS {
            assert_eq!(
                daemon_field_value(&target, key),
                daemon_field_value(&from, key),
                "{key}: the profile key must be copied"
            );
        }
        assert_eq!(target.profile, Some("new".into()));
        // Non-profile fields are untouched.
        assert_eq!(target.run_mode, RunMode::Continuous);
        assert_eq!(target.agent_timeout_secs, 12345);
        assert_eq!(target.pause_between_tasks_secs, 777);
    }

    /// T15.2: `any_groupwise` is true when any of the three groupwise options
    /// is on.
    #[test]
    fn any_groupwise_covers_all_three_options() {
        let mut s = DaemonSettings::default();
        // groupwise_review defaults to on.
        assert!(s.any_groupwise());
        s.groupwise_review = false;
        assert!(!s.any_groupwise());
        s.groupwise_research = true;
        assert!(s.any_groupwise());
        s.groupwise_research = false;
        s.groupwise_plan = true;
        assert!(s.any_groupwise());
    }

    /// Sets one field of `settings` from a `SettingValue`, for the drift test.
    fn set_field_value(settings: &mut DaemonSettings, key: &str, value: &SettingValue) {
        match (key, value) {
            ("research_model", SettingValue::Str(s)) => settings.research_model = Some(s.clone()),
            ("planner_model", SettingValue::Str(s)) => settings.planner_model = Some(s.clone()),
            ("builder_model", SettingValue::Str(s)) => settings.builder_model = Some(s.clone()),
            ("reviewer_model", SettingValue::Str(s)) => settings.reviewer_model = Some(s.clone()),
            ("discovery_model", SettingValue::Str(s)) => settings.discovery_model = Some(s.clone()),
            ("research_provider", SettingValue::Str(s)) => {
                settings.research_provider = ProviderName::parse(s).unwrap()
            }
            ("planner_provider", SettingValue::Str(s)) => {
                settings.planner_provider = ProviderName::parse(s).unwrap()
            }
            ("builder_provider", SettingValue::Str(s)) => {
                settings.builder_provider = ProviderName::parse(s).unwrap()
            }
            ("reviewer_provider", SettingValue::Str(s)) => {
                settings.reviewer_provider = ProviderName::parse(s).unwrap()
            }
            ("discovery_provider", SettingValue::Str(s)) => {
                settings.discovery_provider = ProviderName::parse(s).unwrap()
            }
            ("research_extra_agents", SettingValue::Agents(a)) => {
                settings.research_extra_agents = to_extra_agents(a)
            }
            ("planner_extra_agents", SettingValue::Agents(a)) => {
                settings.planner_extra_agents = to_extra_agents(a)
            }
            ("builder_extra_agents", SettingValue::Agents(a)) => {
                settings.builder_extra_agents = to_extra_agents(a)
            }
            ("reviewer_extra_agents", SettingValue::Agents(a)) => {
                settings.reviewer_extra_agents = to_extra_agents(a)
            }
            ("discovery_extra_agents", SettingValue::Agents(a)) => {
                settings.discovery_extra_agents = to_extra_agents(a)
            }
            ("skip_research_for_simple", SettingValue::Bool(b)) => {
                settings.skip_research_for_simple = *b
            }
            ("groupwise_research", SettingValue::Bool(b)) => settings.groupwise_research = *b,
            ("plan_enabled", SettingValue::Bool(b)) => settings.plan_enabled = *b,
            ("groupwise_plan", SettingValue::Bool(b)) => settings.groupwise_plan = *b,
            ("review_in_loop", SettingValue::Bool(b)) => settings.review_in_loop = *b,
            ("skip_review_for_simple", SettingValue::Bool(b)) => {
                settings.skip_review_for_simple = *b
            }
            ("review_confidence_threshold", SettingValue::Uint(u)) => {
                settings.review_confidence_threshold = *u
            }
            ("groupwise_review", SettingValue::Bool(b)) => settings.groupwise_review = *b,
            ("review_multipass_threshold", SettingValue::Uint(u)) => {
                settings.review_multipass_threshold = *u
            }
            ("confidence_threshold", SettingValue::Float(f)) => settings.confidence_threshold = *f,
            ("review_task_severity", SettingValue::Str(s)) => {
                settings.review_task_severity = Severity::parse(s).unwrap()
            }
            ("review_fix_rounds", SettingValue::Uint(u)) => settings.review_fix_rounds = *u,
            ("discovery_cooldown_secs", SettingValue::Uint(u)) => {
                settings.discovery_cooldown_secs = *u
            }
            ("discovery_cooldown_cap_secs", SettingValue::Uint(u)) => {
                settings.discovery_cooldown_cap_secs = *u
            }
            _ => panic!("{key}: unexpected value {value:?}"),
        }
    }

    fn to_extra_agents(entries: &[AgentEntry]) -> Vec<ExtraAgent> {
        entries
            .iter()
            .map(|a| ExtraAgent {
                provider: ProviderName::parse(&a.provider).unwrap(),
                model: if a.model.is_empty() {
                    None
                } else {
                    Some(a.model.clone())
                },
            })
            .collect()
    }
}
