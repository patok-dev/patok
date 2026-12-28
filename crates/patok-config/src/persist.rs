//! Persistence of a settings change: read-modify-write on the user-wide `config.toml`,
//! editing only the changed key of the `[daemon]` or `[tui]` table so comments, layout
//! and the other settings survive. The override files are never written. Writes
//! validate types and reject unknown field names;
//! optional-string fields written as the empty string become null (the key is removed).
//! The daemon field registry itself (`daemon_field`, `DAEMON_FIELDS`,
//! `IMMEDIATE_DAEMON_FIELDS`, `daemon_field_value`) is generated from the field table
//! in `daemon.rs`; this module keeps the write path and the readout built on top of it.

use super::ConfigFiles;
use super::daemon::{
    DAEMON_FIELDS, DaemonSettings, FieldKind, IMMEDIATE_DAEMON_FIELDS, OLD_GROUPWISE_REVIEW_KEY,
    daemon_field, daemon_field_value,
};
use super::tui::Theme;
use patok_core::settings::{AgentEntry, ApplyTiming, EnumSpelling, SettingValue};
use patok_core::update::UpdateChannel;
use patok_core::utils::atomic_write::write_atomic;
use patok_providers::ProviderName;
use toml_edit::{ImDocument, Item, Table, Value};

/// A persistence failure; `message` is user-facing.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct PersistError {
    pub message: String,
}

impl PersistError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// The tui field registry: every `[tui]` key and what it accepts.
fn tui_field(name: &str) -> Option<FieldKind> {
    Some(match name {
        "theme" => FieldKind::Enum(Theme::SPELLINGS),
        "truecolor" | "preview_wrap" => FieldKind::Bool,
        "agent_pane_split" => FieldKind::Range(
            super::tui::AGENT_PANE_SPLIT_MIN,
            super::tui::AGENT_PANE_SPLIT_MAX,
        ),
        "update_channel" => FieldKind::Enum(UpdateChannel::SPELLINGS),
        _ => return None,
    })
}

/// When a change to `field` takes effect; `None` for a name
/// outside the daemon registry (including composite keys).
pub fn daemon_apply_timing(field: &str) -> Option<ApplyTiming> {
    if !DAEMON_FIELDS.contains(&field) {
        return None;
    }
    Some(if IMMEDIATE_DAEMON_FIELDS.contains(&field) {
        ApplyTiming::Immediate
    } else {
        ApplyTiming::NextUnitOfWork
    })
}

/// The registry fields whose effective value differs between two settings, in registry
/// order -- the broadcast of one settings swap, one event per changed field.
pub fn daemon_changed_fields(old: &DaemonSettings, new: &DaemonSettings) -> Vec<String> {
    DAEMON_FIELDS
        .iter()
        .filter(|field| daemon_field_value(old, field) != daemon_field_value(new, field))
        .map(|field| (*field).to_string())
        .collect()
}

/// Every registered daemon field with its effective (post-merge, post-normalization)
/// value, in registry order -- the engine-reported readout the settings overlay renders
/// its rows from (T15.1).
pub fn daemon_readout(
    settings: &DaemonSettings,
) -> std::collections::BTreeMap<String, SettingValue> {
    DAEMON_FIELDS
        .iter()
        .filter_map(|field| {
            daemon_field_value(settings, field).map(|value| ((*field).to_string(), value))
        })
        .collect()
}

/// Validates `value` against `kind`, mapping it onto the TOML value to store; `None`
/// means the key must be removed. `schema` and `name` only appear in error messages.
fn validate(
    schema: &str,
    name: &str,
    kind: &FieldKind,
    value: SettingValue,
) -> Result<Option<Value>, PersistError> {
    let got = type_name(&value);
    let reject = |expect: &str| {
        Err(PersistError::new(format!(
            "{schema}.{name} must be {expect}, got {got}"
        )))
    };
    match (kind, value) {
        (FieldKind::Composite | FieldKind::Agents | FieldKind::Selector, _) => {
            Err(PersistError::new(format!(
                "{schema}.{name} cannot be changed as a single value through the settings change flow"
            )))
        }
        // Unset is accepted for every registered field: it removes the key.
        (_, SettingValue::Unset) => Ok(None),
        (FieldKind::Bool, SettingValue::Bool(b)) => Ok(Some(b.into())),
        (FieldKind::Bool, _) => reject("a boolean"),
        (FieldKind::Uint, SettingValue::Uint(u)) => integer(u).map(Some).map_err(|_| {
            PersistError::new(format!("{schema}.{name} must be a whole number, got {u}"))
        }),
        (FieldKind::Uint, _) => reject("a whole number"),
        (FieldKind::PositiveUint, SettingValue::Uint(u)) if u > 0 => {
            integer(u).map(Some).map_err(|_| {
                PersistError::new(format!("{schema}.{name} must be a whole number, got {u}"))
            })
        }
        (FieldKind::PositiveUint, _) => reject("a whole number of seconds greater than zero"),
        (FieldKind::FloatRange(min, max), SettingValue::Float(f)) if (*min..=*max).contains(&f) => {
            Ok(Some(f.into()))
        }
        (FieldKind::FloatRange(min, max), SettingValue::Float(f)) => Err(PersistError::new(
            format!("{schema}.{name} must be a number between {min} and {max}, got {f}"),
        )),
        (FieldKind::FloatRange(..), _) => reject("a number"),
        (FieldKind::Str, SettingValue::Str(s)) if !s.trim().is_empty() => Ok(Some(s.into())),
        (FieldKind::Str, _) => Err(PersistError::new(format!(
            "{schema}.{name} must be a non-empty string, got {got}"
        ))),
        (FieldKind::OptStr, SettingValue::Str(s)) if s.trim().is_empty() => Ok(None),
        (FieldKind::OptStr, SettingValue::Str(s)) => Ok(Some(s.into())),
        (FieldKind::OptStr, _) => reject("a string"),
        (FieldKind::FreeStr, SettingValue::Str(s)) => Ok(Some(s.into())),
        (FieldKind::FreeStr, _) => reject("a string"),
        (FieldKind::Range(min, max), SettingValue::Uint(u)) if (*min..=*max).contains(&u) => {
            integer(u).map(Some).map_err(|_| {
                PersistError::new(format!("{schema}.{name} must be between {min} and {max}"))
            })
        }
        (FieldKind::Range(min, max), SettingValue::Uint(u)) => Err(PersistError::new(format!(
            "{schema}.{name} must be between {min} and {max}, got {u}"
        ))),
        (FieldKind::Range(..), _) => reject("a whole number"),
        (FieldKind::Enum(accepted), SettingValue::Str(s)) => {
            let normalized = s.trim().to_lowercase();
            if accepted.contains(&normalized.as_str()) {
                Ok(Some(normalized.into()))
            } else {
                Err(PersistError::new(format!(
                    "{schema}.{name} must be one of {}, got {s:?}",
                    accepted
                        .iter()
                        .map(|a| format!("`{a}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        }
        (FieldKind::Enum(..), _) => reject("one of the documented values"),
        (FieldKind::Provider, SettingValue::Str(s)) => {
            let normalized = s.trim().to_lowercase();
            if ProviderName::parse(&normalized).is_some() {
                Ok(Some(normalized.into()))
            } else {
                Err(PersistError::new(format!(
                    "{schema}.{name} must be one of {}, got {s:?}",
                    ProviderName::accepted()
                        .map(|a| format!("`{a}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        }
        (FieldKind::Provider, _) => reject("one of the documented values"),
    }
}

/// The submitted value's type, as named in a rejection message. A free function, since
/// `SettingValue` is defined in patok-core and cannot take an inherent impl here.
fn type_name(value: &SettingValue) -> String {
    match value {
        SettingValue::Bool(_) => "a boolean".into(),
        SettingValue::Uint(_) => "a whole number".into(),
        SettingValue::Float(_) => "a number".into(),
        SettingValue::Str(_) => "a string".into(),
        SettingValue::Agents(_) => "a list of agents".into(),
        SettingValue::Unset => "unset".into(),
    }
}

/// A non-negative whole number as a TOML value; the checked fields never exceed i64.
fn integer(u: u64) -> Result<Value, std::num::TryFromIntError> {
    Ok(Value::from(i64::try_from(u)?))
}

/// Writes `value` to the daemon field `name` in the user-wide `config.toml`, touching
/// only that key of its `[daemon]` table. The override files (`config.local.toml`, the
/// project's `patok.config.toml`) are never written.
pub fn set_daemon_field(
    files: &ConfigFiles,
    name: &str,
    value: SettingValue,
) -> Result<(), PersistError> {
    let kind = daemon_field(name)
        .ok_or_else(|| PersistError::new(format!("unknown daemon setting `{name}`")))?;

    // Special handling for Agents fields
    if let FieldKind::Agents = kind {
        return write_agents_field(files, name, value);
    }

    let value = validate("daemon", name, &kind, value)?;
    // When unsetting groupwise_review, also remove the old batch_review key.
    if name == "groupwise_review" && value.is_none() {
        write_field(files, "daemon", OLD_GROUPWISE_REVIEW_KEY, None)?;
    }
    write_field(files, "daemon", name, value)
}

/// Validates and writes an agents list field.
fn write_agents_field(
    files: &ConfigFiles,
    name: &str,
    value: SettingValue,
) -> Result<(), PersistError> {
    // Validate the agents list
    let agents = match value {
        SettingValue::Unset => {
            // Treat unset as empty list - remove the key
            return remove_agents_field(files, name);
        }
        SettingValue::Agents(agents) => agents,
        _ => {
            return Err(PersistError::new(format!(
                "daemon.{name} must be a list of agents"
            )));
        }
    };

    // Validate each agent entry
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    for entry in &agents {
        // Validate provider
        if ProviderName::parse(&entry.provider).is_none() {
            return Err(PersistError::new(format!(
                "daemon.{name}: invalid provider `{}` in agent list",
                entry.provider
            )));
        }
        // Normalize and validate the pair
        let normalized_model = entry.model.trim().to_string();
        let pair = (entry.provider.to_lowercase(), normalized_model.clone());
        if !seen.insert(pair) {
            return Err(PersistError::new(format!(
                "daemon.{name}: duplicate (provider, model) pair ({}, {}) in agent list",
                entry.provider,
                if normalized_model.is_empty() {
                    "(default)".to_string()
                } else {
                    format!("\"{}\"", normalized_model)
                }
            )));
        }
    }

    // Write as inline array of tables
    if agents.is_empty() {
        // Empty list - remove the key
        remove_agents_field(files, name)
    } else {
        // Build the TOML array-of-tables value directly
        let edit_value = agents_to_toml_array(&agents);
        write_field(files, "daemon", name, Some(edit_value))
    }
}

/// Remove an agents field from the config file.
fn remove_agents_field(files: &ConfigFiles, name: &str) -> Result<(), PersistError> {
    write_field(files, "daemon", name, None)
}

/// Convert a list of AgentEntry to a TOML array-of-tables Value.
fn agents_to_toml_array(agents: &[AgentEntry]) -> toml_edit::Value {
    use toml_edit::{Array, InlineTable, Value};

    let mut arr = Array::new();
    for entry in agents {
        let mut table = InlineTable::new();
        // Provider is required
        table.insert("provider", Value::from(entry.provider.clone()));
        // Model is optional - only include if non-empty
        let trimmed_model = entry.model.trim();
        if !trimmed_model.is_empty() {
            table.insert("model", Value::from(trimmed_model.to_string()));
        }
        arr.push(Value::InlineTable(table));
    }
    Value::Array(arr)
}

/// Writes `value` to the tui field `name` in the user-wide `config.toml`, touching only
/// that key of its `[tui]` table. The override files are never written.
pub fn set_tui_field(
    files: &ConfigFiles,
    name: &str,
    value: SettingValue,
) -> Result<(), PersistError> {
    let kind = tui_field(name)
        .ok_or_else(|| PersistError::new(format!("unknown tui setting `{name}`")))?;
    let value = validate("tui", name, &kind, value)?;
    write_field(files, "tui", name, value)
}

/// Read-modify-write on the user-wide config file: only `table`'s `name` key is set (or
/// removed for `None`), comments and layout are kept, and the result is written back
/// atomically. A missing file is an empty document; a file that cannot be read or edited
/// safely is left untouched and reported.
fn write_field(
    files: &ConfigFiles,
    table: &str,
    name: &str,
    value: Option<Value>,
) -> Result<(), PersistError> {
    let path = files.user_global.as_deref().ok_or_else(|| {
        PersistError::new(
            "cannot resolve the user config file: neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(PersistError::new(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let edited = edit_document(&text, table, name, value)
        .map_err(|reason| PersistError::new(format!("cannot edit {}: {reason}", path.display())))?;
    let Some(edited) = edited else {
        return Ok(());
    };
    // Write through a symlink (a dotfile managed elsewhere) instead of replacing it.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    write_atomic(&target, &edited)
        .map_err(|e| PersistError::new(format!("cannot write {}: {e}", path.display())))
}

/// The text of `text` with `table.name` set to `value`, or removed for `None`;
/// `Ok(None)` when there is nothing to remove.
fn edit_document(
    text: &str,
    table: &str,
    name: &str,
    value: Option<Value>,
) -> Result<Option<String>, String> {
    let parsed = ImDocument::parse(text).map_err(|e| e.to_string().trim_end().to_string())?;
    let existing = match parsed.get(table) {
        Some(item) => Some(
            item.as_table_like()
                .ok_or_else(|| format!("`{table}` must be a table"))?,
        ),
        None => None,
    };
    let entry = existing.and_then(|t| t.get_key_value(name));
    if entry.is_some_and(|(_, item)| !item.is_value()) {
        return Err(format!("`{table}.{name}` is a table, not a value"));
    }
    let Some(value) = value else {
        let Some((key, item)) = entry else {
            return Ok(None);
        };
        if parsed.get(table).is_some_and(Item::is_value) {
            // An inline table: its entries share one line.
            let mut doc = parsed.into_mut();
            if let Some(owned) = doc.get_mut(table).and_then(Item::as_inline_table_mut) {
                let was_last = owned.iter().last().is_some_and(|(key, _)| key == name);
                // The last entry holds the space before the closing brace.
                if let Some(removed) = owned.remove(name)
                    && was_last
                    && let Some((_, last)) = owned.iter_mut().last()
                    && let Some(suffix) = removed.decor().suffix()
                {
                    last.decor_mut().set_suffix(suffix.clone());
                }
            }
            return Ok(Some(keep_line_endings(text, doc.to_string())));
        }
        // Cut the entry's own lines out of the original text: removing the key from the
        // document would take the comment lines above it along.
        let (Some(key), Some(value)) = (key.span(), item.span()) else {
            return Err(format!("cannot locate `{table}.{name}`"));
        };
        let start = text[..key.start].rfind('\n').map_or(0, |i| i + 1);
        let end = text[value.end..]
            .find('\n')
            .map_or(text.len(), |i| value.end + i + 1);
        return Ok(Some(format!("{}{}", &text[..start], &text[end..])));
    };
    let mut doc = parsed.into_mut();
    match doc.get_mut(table).and_then(Item::as_table_like_mut) {
        Some(owned) => match owned.get_mut(name).and_then(Item::as_value_mut) {
            Some(old) => {
                // The decor holds the spacing and the trailing comment.
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            None => {
                owned.insert(name, Item::Value(value));
            }
        },
        None => {
            let mut added = Table::new();
            added.insert(name, Item::Value(value));
            // Comments at the end of the file stay above the new table.
            let trailing = doc.trailing().as_str().unwrap_or_default().trim_end();
            if !trailing.is_empty() {
                let prefix = format!("{trailing}\n\n");
                added.decor_mut().set_prefix(prefix);
                doc.set_trailing("");
            }
            doc.insert(table, Item::Table(added));
        }
    }
    Ok(Some(keep_line_endings(text, doc.to_string())))
}

/// `toml_edit` writes LF line endings; a CRLF file stays CRLF.
fn keep_line_endings(original: &str, edited: String) -> String {
    if original.contains("\r\n") {
        edited.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        edited
    }
}

/// Writes `value` to a profile field `[daemon.profiles.<profile>.<name>]` in the user-wide
/// `config.toml`. Rejects non-profile keys. Validates exactly as `set_daemon_field` does.
/// Empty model strings are written as `""` and empty agents lists as `[]`.
pub fn set_daemon_profile_field(
    files: &ConfigFiles,
    profile: &str,
    name: &str,
    value: SettingValue,
) -> Result<(), PersistError> {
    // Validate that this is a profile key
    if !crate::daemon::is_profile_key(name) {
        return Err(PersistError::new(format!(
            "cannot set non-profile key \"{}\" in a profile; only the 15 role keys are allowed",
            name
        )));
    }

    // Get the field kind
    let kind = crate::daemon::daemon_field(name)
        .ok_or_else(|| PersistError::new(format!("unknown daemon setting `{name}`")))?;

    // Special handling for Agents fields
    if let FieldKind::Agents = kind {
        // Validate the agents list
        let agents = match value {
            SettingValue::Unset => {
                // Treat unset as removal - write FieldKind::OptStr with None to remove
                return write_profile_field(files, profile, name, None);
            }
            SettingValue::Agents(agents) => agents,
            _ => {
                return Err(PersistError::new(format!(
                    "daemon.profiles.{}.{} must be a list of agents",
                    profile, name
                )));
            }
        };

        // Validate each agent entry (similar to write_agents_field)
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for entry in &agents {
            // Validate provider
            if ProviderName::parse(&entry.provider).is_none() {
                return Err(PersistError::new(format!(
                    "daemon.profiles.{}.{}: invalid provider `{}` in agent list",
                    profile, name, entry.provider
                )));
            }
            // Normalize and validate the pair
            let normalized_model = entry.model.trim().to_string();
            let pair = (entry.provider.to_lowercase(), normalized_model.clone());
            if !seen.insert(pair) {
                return Err(PersistError::new(format!(
                    "daemon.profiles.{}.{}: duplicate (provider, model) pair ({}, {}) in agent list",
                    profile,
                    name,
                    entry.provider,
                    if normalized_model.is_empty() {
                        "(default)".to_string()
                    } else {
                        format!("\"{}\"", normalized_model)
                    }
                )));
            }
        }

        // Write as inline array of tables or empty array
        if agents.is_empty() {
            // Empty list - write as []
            return write_profile_field(
                files,
                profile,
                name,
                Some(Value::Array(toml_edit::Array::new())),
            );
        } else {
            // Build the TOML array-of-tables value directly
            let edit_value = agents_to_toml_array(&agents);
            return write_profile_field(files, profile, name, Some(edit_value));
        }
    }

    // Validate and convert the value
    let toml_value = validate("daemon.profiles", name, &kind, value.clone())?;

    // For OptStr fields, handle unset and empty string specially
    // Empty string should be written as "" to preserve the explicit empty
    if let FieldKind::OptStr = kind {
        match value {
            SettingValue::Unset => {
                return write_profile_field(files, profile, name, None);
            }
            SettingValue::Str(ref s) if s.trim().is_empty() => {
                // Write empty string explicitly
                return write_profile_field(files, profile, name, Some(Value::from(String::new())));
            }
            _ => {}
        }
    }

    write_profile_field(files, profile, name, toml_value)
}

/// Helper to write a profile field using the existing write_field infrastructure.
/// This creates a temporary modified table path.
fn write_profile_field(
    files: &ConfigFiles,
    profile: &str,
    name: &str,
    value: Option<toml_edit::Value>,
) -> Result<(), PersistError> {
    let file_path = files.user_global.as_deref().ok_or_else(|| {
        PersistError::new(
            "cannot resolve the user config file: neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    let text = match std::fs::read_to_string(file_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(PersistError::new(format!(
                "cannot read {}: {e}",
                file_path.display()
            )));
        }
    };

    let doc = ImDocument::parse(&text)
        .map_err(|e| PersistError::new(e.to_string().trim_end().to_string()))?;
    let mut doc = doc.into_mut();

    // Ensure daemon table exists
    let daemon_table = doc
        .entry("daemon")
        .or_insert_with(|| Item::Table(Table::new()));
    if !daemon_table.is_table() {
        return Err(PersistError::new("daemon must be a table"));
    }
    let daemon_table = daemon_table.as_table_mut().unwrap();

    // Ensure profiles table exists
    let profiles_table = daemon_table
        .entry("profiles")
        .or_insert_with(|| Item::Table(Table::new()));
    if !profiles_table.is_table() {
        return Err(PersistError::new("daemon.profiles must be a table"));
    }
    let profiles_table = profiles_table.as_table_mut().unwrap();

    // Ensure the profile table exists
    let profile_table = profiles_table
        .entry(profile)
        .or_insert_with(|| Item::Table(Table::new()));
    if !profile_table.is_table() {
        return Err(PersistError::new(format!(
            "daemon.profiles.{} must be a table",
            profile
        )));
    }
    let profile_table = profile_table.as_table_mut().unwrap();

    if let Some(value) = value {
        // Set the value
        profile_table.insert(name, Item::Value(value));
    } else {
        // Remove the key
        profile_table.remove(name);
        // Keep empty profile tables: a user-created profile must not vanish on a field unset
    }

    let edited = doc.to_string();
    let edited = keep_line_endings(&text, edited);

    // Write atomically
    let target = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    write_atomic(&target, &edited)
        .map_err(|e| PersistError::new(format!("cannot write {}: {e}", file_path.display())))
}

/// Selects a daemon profile by setting the `profile` field in the user-wide config.
/// `None` means use the default profile (removes the key if present).
pub fn select_daemon_profile(
    files: &ConfigFiles,
    profile: Option<&str>,
) -> Result<(), PersistError> {
    let file_path = files.user_global.as_deref().ok_or_else(|| {
        PersistError::new(
            "cannot resolve the user config file: neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    let text = match std::fs::read_to_string(file_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(PersistError::new(format!(
                "cannot read {}: {e}",
                file_path.display()
            )));
        }
    };

    let doc = ImDocument::parse(&text)
        .map_err(|e| PersistError::new(e.to_string().trim_end().to_string()))?;
    let mut doc = doc.into_mut();

    // Ensure daemon table exists
    let daemon_table = doc
        .entry("daemon")
        .or_insert_with(|| Item::Table(Table::new()));
    if !daemon_table.is_table() {
        return Err(PersistError::new("daemon must be a table"));
    }
    let daemon_table = daemon_table.as_table_mut().unwrap();

    // Set or remove the profile key
    if let Some(profile_name) = profile {
        // Trim the profile name
        let trimmed = profile_name.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("default") {
            daemon_table.insert("profile", Item::Value(Value::from(trimmed.to_string())));
        } else {
            // default or empty - remove the key
            daemon_table.remove("profile");
        }
    } else {
        // None means default profile - remove the key
        daemon_table.remove("profile");
    }

    // Clean up: if daemon table is now empty, remove it
    if daemon_table.is_empty() {
        doc.remove("daemon");
    }

    let edited = doc.to_string();
    let edited = keep_line_endings(&text, edited);

    // Write atomically
    let target = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    write_atomic(&target, &edited)
        .map_err(|e| PersistError::new(format!("cannot write {}: {e}", file_path.display())))
}

/// Creates a new daemon profile with the given name and settings.
/// The profile table is created even when empty, and `profile` is set to the new name.
pub fn create_daemon_profile(
    files: &ConfigFiles,
    name: &str,
    entries: &[(&str, SettingValue)],
) -> Result<(), PersistError> {
    // Validate the profile name
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return Err(PersistError::new(
            "profile name cannot be empty or 'default'",
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(PersistError::new(
            "profile name cannot contain control characters",
        ));
    }

    let file_path = files.user_global.as_deref().ok_or_else(|| {
        PersistError::new(
            "cannot resolve the user config file: neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    let text = match std::fs::read_to_string(file_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(PersistError::new(format!(
                "cannot read {}: {e}",
                file_path.display()
            )));
        }
    };

    let doc = ImDocument::parse(&text)
        .map_err(|e| PersistError::new(e.to_string().trim_end().to_string()))?;
    let mut doc = doc.into_mut();

    // Ensure daemon table exists
    let daemon_table = doc
        .entry("daemon")
        .or_insert_with(|| Item::Table(Table::new()));
    if !daemon_table.is_table() {
        return Err(PersistError::new("daemon must be a table"));
    }
    let daemon_table = daemon_table.as_table_mut().unwrap();

    // Ensure profiles table exists
    let profiles_table = daemon_table
        .entry("profiles")
        .or_insert_with(|| Item::Table(Table::new()));
    if !profiles_table.is_table() {
        return Err(PersistError::new("daemon.profiles must be a table"));
    }
    let profiles_table = profiles_table.as_table_mut().unwrap();

    // Create the profile table
    let profile_table = profiles_table
        .entry(trimmed)
        .or_insert_with(|| Item::Table(Table::new()));
    if !profile_table.is_table() {
        return Err(PersistError::new(format!(
            "daemon.profiles.{} must be a table",
            trimmed
        )));
    }
    let profile_table = profile_table.as_table_mut().unwrap();

    // Add all entries to the profile table
    for (field_name, value) in entries {
        // Validate that this is a profile key
        if !crate::daemon::is_profile_key(field_name) {
            return Err(PersistError::new(format!(
                "cannot set non-profile key \"{}\" in profile \"{}\"; only the 15 role keys are allowed",
                field_name, trimmed
            )));
        }

        // Get the field kind
        let kind = crate::daemon::daemon_field(field_name)
            .ok_or_else(|| PersistError::new(format!("unknown daemon setting `{}`", field_name)))?;

        // Convert SettingValue to TOML Value
        let toml_value = match validate_and_convert_to_toml(
            "daemon.profiles",
            field_name,
            &kind,
            value.clone(),
        )? {
            Some(v) => v,
            None => continue, // Skip unset
        };

        profile_table.insert(field_name, Item::Value(toml_value));
    }

    // Set the profile field
    daemon_table.insert("profile", Item::Value(Value::from(trimmed.to_string())));

    let edited = doc.to_string();
    let edited = keep_line_endings(&text, edited);

    // Write atomically
    let target = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    write_atomic(&target, &edited)
        .map_err(|e| PersistError::new(format!("cannot write {}: {e}", file_path.display())))
}

/// Renames a daemon profile from `from` to `to`.
/// Uses `remove_entry` then `insert` to preserve header position and comments.
/// Also updates the `profile` field if it names the old profile.
pub fn rename_daemon_profile(
    files: &ConfigFiles,
    from: &str,
    to: &str,
) -> Result<(), PersistError> {
    // Validate the new name
    let trimmed_to = to.trim();
    if trimmed_to.is_empty() || trimmed_to.eq_ignore_ascii_case("default") {
        return Err(PersistError::new(
            "profile name cannot be empty or 'default'",
        ));
    }
    if trimmed_to.chars().any(char::is_control) {
        return Err(PersistError::new(
            "profile name cannot contain control characters",
        ));
    }

    // Trim the from name for matching
    let trimmed_from = from.trim();
    if trimmed_from.is_empty() || trimmed_from.eq_ignore_ascii_case("default") {
        return Err(PersistError::new(
            "cannot rename from empty or 'default' profile",
        ));
    }

    let file_path = files.user_global.as_deref().ok_or_else(|| {
        PersistError::new(
            "cannot resolve the user config file: neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    let text = match std::fs::read_to_string(file_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(PersistError::new(format!(
                "cannot read {}: {e}",
                file_path.display()
            )));
        }
    };

    let doc = ImDocument::parse(&text)
        .map_err(|e| PersistError::new(e.to_string().trim_end().to_string()))?;
    let mut doc = doc.into_mut();

    // Get daemon table
    let daemon_table = doc.get_mut("daemon").and_then(|d| d.as_table_mut());
    let Some(daemon_table) = daemon_table else {
        return Err(PersistError::new("daemon table not found"));
    };

    // Get profiles table
    let profiles_table = daemon_table
        .get_mut("profiles")
        .and_then(|p| p.as_table_mut());
    let Some(profiles_table) = profiles_table else {
        return Err(PersistError::new("daemon.profiles table not found"));
    };

    // Find and rename all matching profile tables (match by trimmed key)
    let mut profile_item: Option<Item> = None;
    let mut profile_key: Option<String> = None;

    for (key, item) in profiles_table.iter() {
        if key.trim() == trimmed_from {
            profile_key = Some(key.to_string());
            profile_item = Some(item.clone());
            break;
        }
    }

    let Some(from_key) = profile_key else {
        return Err(PersistError::new(format!(
            "profile \"{}\" not found",
            trimmed_from
        )));
    };
    let Some(item) = profile_item else {
        return Err(PersistError::new(format!(
            "profile \"{}\" has no content",
            trimmed_from
        )));
    };

    // Remove the old entry
    profiles_table.remove(&from_key);

    // Insert with the new name
    profiles_table.insert(trimmed_to, item);

    // Update the profile field if it points to the old name
    if let Some(profile_item) = daemon_table.get_mut("profile")
        && let Some(profile_value) = profile_item.as_value().and_then(|v| v.as_str())
        && profile_value.trim() == trimmed_from
    {
        // Preserve any trailing comment by reconstructing the item
        // For now, just replace the value
        *profile_item = Item::Value(Value::from(trimmed_to.to_string()));
    }

    // Clean up: if profiles table is now empty, we keep it (it might have other profiles)

    let edited = doc.to_string();
    let edited = keep_line_endings(&text, edited);

    // Write atomically
    let target = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    write_atomic(&target, &edited)
        .map_err(|e| PersistError::new(format!("cannot write {}: {e}", file_path.display())))
}

/// Deletes a daemon profile by name.
/// Removes the profile table, and also removes the `profile` field if it names this profile.
pub fn delete_daemon_profile(files: &ConfigFiles, name: &str) -> Result<(), PersistError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return Err(PersistError::new("cannot delete the default profile"));
    }

    let file_path = files.user_global.as_deref().ok_or_else(|| {
        PersistError::new(
            "cannot resolve the user config file: neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    let text = match std::fs::read_to_string(file_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(PersistError::new(format!(
                "cannot read {}: {e}",
                file_path.display()
            )));
        }
    };

    let doc = ImDocument::parse(&text)
        .map_err(|e| PersistError::new(e.to_string().trim_end().to_string()))?;
    let mut doc = doc.into_mut();

    // Get daemon table
    let daemon_table = doc.get_mut("daemon").and_then(|d| d.as_table_mut());
    let Some(daemon_table) = daemon_table else {
        return Err(PersistError::new("daemon table not found"));
    };

    // Get profiles table
    let profiles_table = daemon_table
        .get_mut("profiles")
        .and_then(|p| p.as_table_mut());
    let Some(profiles_table) = profiles_table else {
        return Err(PersistError::new("daemon.profiles table not found"));
    };

    // Find and remove all matching profile tables (match by trimmed key)
    let mut found = false;
    let mut keys_to_remove: Vec<String> = Vec::new();

    for (key, _) in profiles_table.iter() {
        if key.trim() == trimmed {
            keys_to_remove.push(key.to_string());
            found = true;
        }
    }

    if !found {
        return Err(PersistError::new(format!(
            "profile \"{}\" not found",
            trimmed
        )));
    }

    for key in keys_to_remove {
        profiles_table.remove(&key);
    }

    // Remove profiles table if it's now empty
    if profiles_table.is_empty() {
        daemon_table.remove("profiles");
    }

    // Update the profile field if it points to the deleted profile
    if let Some(profile_item) = daemon_table.get_mut("profile")
        && let Some(profile_value) = profile_item.as_value().and_then(|v| v.as_str())
        && profile_value.trim() == trimmed
    {
        daemon_table.remove("profile");
    }

    let edited = doc.to_string();
    let edited = keep_line_endings(&text, edited);

    // Write atomically
    let target = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    write_atomic(&target, &edited)
        .map_err(|e| PersistError::new(format!("cannot write {}: {e}", file_path.display())))
}

/// Helper function that validates and converts a SettingValue to a TOML Value.
/// Returns None for unset values, Some(Value) for valid values, or Err for invalid.
fn validate_and_convert_to_toml(
    schema: &str,
    name: &str,
    kind: &FieldKind,
    value: SettingValue,
) -> Result<Option<Value>, PersistError> {
    use patok_core::settings::SettingValue::*;

    // For OptStr fields, handle empty string specially
    match kind {
        FieldKind::OptStr => {
            match value {
                Str(s) => {
                    if s.trim().is_empty() {
                        // Empty string is meaningful for opt_str
                        Ok(Some(Value::from(String::new())))
                    } else {
                        Ok(Some(Value::from(s)))
                    }
                }
                Unset => Ok(None),
                _ => validate(schema, name, kind, value),
            }
        }
        FieldKind::Agents => {
            match value {
                Agents(agents) => {
                    if agents.is_empty() {
                        // Empty list stays as []
                        Ok(Some(Value::Array(toml_edit::Array::new())))
                    } else {
                        // Convert to TOML array of tables
                        let edit_value = agents_to_toml_array(&agents);
                        Ok(Some(edit_value))
                    }
                }
                Unset => Ok(None),
                _ => validate(schema, name, kind, value),
            }
        }
        _ => validate(schema, name, kind, value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use patok_providers::ProviderName;

    /// Config files under `dir`: the user-wide file plus a user-local override path.
    pub(super) fn files_in(dir: &std::path::Path) -> ConfigFiles {
        ConfigFiles {
            user_global: Some(dir.join("config.toml")),
            user_local: Some(dir.join("config.local.toml")),
        }
    }

    #[test]
    fn apply_timing_follows_the_registry() {
        // Point-of-use fields apply immediately.
        assert_eq!(
            daemon_apply_timing("auto_push_remote"),
            Some(ApplyTiming::Immediate)
        );
        assert_eq!(
            daemon_apply_timing("auto_push_enabled"),
            Some(ApplyTiming::Immediate)
        );
        // Unit-of-work fields wait for the next start.
        for field in [
            "builder_provider",
            "builder_model",
            "run_mode",
            "plan_enabled",
            "agent_timeout_secs",
            "history_dir",
            "history_retention_tasks",
            "history_retention_days",
        ] {
            assert_eq!(
                daemon_apply_timing(field),
                Some(ApplyTiming::NextUnitOfWork),
                "{field}"
            );
        }
        // Unknown and composite names carry no timing.
        assert_eq!(daemon_apply_timing("stages"), None);
        assert_eq!(daemon_apply_timing("no_such_key"), None);
    }

    #[test]
    fn changed_fields_report_only_what_differs() {
        let mut new = DaemonSettings::default();
        assert!(daemon_changed_fields(&DaemonSettings::default(), &new).is_empty());
        new.agent_timeout_secs = 120;
        new.builder_provider = ProviderName::Vibe;
        let changed = daemon_changed_fields(&DaemonSettings::default(), &new);
        assert_eq!(changed.len(), 2);
        assert!(changed.iter().any(|f| f == "agent_timeout_secs"));
        assert!(changed.iter().any(|f| f == "builder_provider"));
        // Role-specific model changes are independent.
        new.builder_model = Some("mistral-small".into());
        let changed = daemon_changed_fields(&DaemonSettings::default(), &new);
        assert_eq!(changed.len(), 3);
        assert!(changed.iter().any(|f| f == "agent_timeout_secs"));
        assert!(changed.iter().any(|f| f == "builder_model"));
        assert!(changed.iter().any(|f| f == "builder_provider"));
        // A reload re-materializes role-specific settings.
        let materialized = {
            let raw = crate::daemon::DaemonLayer {
                builder_model: Some("mistral-small".into()),
                ..Default::default()
            };
            crate::daemon::materialize(raw)
        };
        assert_eq!(
            daemon_changed_fields(&DaemonSettings::default(), &materialized),
            ["builder_model"]
        );
    }

    #[test]
    fn field_value_reports_effective_values() {
        let settings = DaemonSettings::default();
        assert_eq!(
            daemon_field_value(&settings, "builder_provider").unwrap(),
            SettingValue::Str("claude".into())
        );
        assert_eq!(
            daemon_field_value(&settings, "run_mode").unwrap(),
            SettingValue::Str("sprint".into())
        );
        assert_eq!(
            daemon_field_value(&settings, "review_multipass_threshold").unwrap(),
            SettingValue::Uint(0)
        );
        // An unset optional string reads back as cleared, not as a missing value.
        assert_eq!(
            daemon_field_value(&settings, "history_dir").unwrap(),
            SettingValue::Str("".into())
        );
        assert_eq!(daemon_field_value(&settings, "stages"), None);
        assert_eq!(daemon_field_value(&settings, "no_such_key"), None);
    }

    /// The provider fields accept the same spellings as the on-disk parser,
    /// including every alias; the rejection message names them all, and an
    /// alias persists normalized as submitted, exactly as before.
    #[test]
    fn provider_fields_validate_like_the_disk_parser() {
        let dir = tempfile::tempdir().unwrap();
        let error = set_daemon_field(
            &files_in(dir.path()),
            "builder_provider",
            SettingValue::Str("bogus".into()),
        )
        .unwrap_err();
        assert_eq!(
            error.message,
            "daemon.builder_provider must be one of `claude`, `codex`, `vibe`, `mistral`, \
             got \"bogus\""
        );
        let error = set_daemon_field(
            &files_in(dir.path()),
            "research_provider",
            SettingValue::Str("copilot".into()),
        )
        .unwrap_err();
        assert_eq!(
            error.message,
            "daemon.research_provider must be one of `claude`, `codex`, `vibe`, `mistral`, \
             got \"copilot\""
        );
        assert!(!dir.path().join("config.toml").exists());
        // Aliases persist normalized, as submitted.
        set_daemon_field(
            &files_in(dir.path()),
            "builder_provider",
            SettingValue::Str("vibe".into()),
        )
        .unwrap();
        set_daemon_field(
            &files_in(dir.path()),
            "research_provider",
            SettingValue::Str(" Codex ".into()),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(text.contains("builder_provider = \"vibe\""), "{text}");
        assert!(text.contains("research_provider = \"codex\""), "{text}");
    }

    #[test]
    fn a_positive_uint_field_rejects_zero_like_the_disk_parser() {
        let dir = tempfile::tempdir().unwrap();
        for field in [
            "agent_timeout_secs",
            "discovery_cooldown_secs",
            "discovery_cooldown_cap_secs",
        ] {
            let error =
                set_daemon_field(&files_in(dir.path()), field, SettingValue::Uint(0)).unwrap_err();
            assert!(
                error.message.contains("greater than zero"),
                "{field}: {}",
                error.message
            );
            assert!(
                error.message.contains("must be a whole number"),
                "{field}: {}",
                error.message
            );
        }
        assert!(!dir.path().join("config.toml").exists());
        set_daemon_field(
            &files_in(dir.path()),
            "agent_timeout_secs",
            SettingValue::Uint(120),
        )
        .unwrap();
    }

    #[test]
    fn an_empty_or_blank_role_model_removes_the_key_and_a_model_is_still_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[daemon]\nbuilder_model = \"opus\"\nagent_timeout_secs = 120\n",
        )
        .unwrap();
        set_daemon_field(
            &files_in(dir.path()),
            "builder_model",
            SettingValue::Str(String::new()),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("builder_model"), "{text}");
        assert!(text.contains("agent_timeout_secs = 120"), "{text}");

        set_daemon_field(
            &files_in(dir.path()),
            "builder_model",
            SettingValue::Str("sonnet".into()),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("builder_model = \"sonnet\""), "{text}");

        set_daemon_field(
            &files_in(dir.path()),
            "builder_model",
            SettingValue::Str("   ".into()),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("builder_model"), "{text}");
        assert!(text.contains("agent_timeout_secs = 120"), "{text}");
    }

    #[test]
    fn unset_removes_the_key_and_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[daemon]\nagent_timeout_secs = 120\nrun_mode = \"continuous\"\n",
        )
        .unwrap();
        set_daemon_field(
            &files_in(dir.path()),
            "agent_timeout_secs",
            SettingValue::Unset,
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(!text.contains("agent_timeout_secs"), "{text}");
        assert!(text.contains("run_mode = \"continuous\""), "{text}");

        // An unknown name is rejected before the value is even looked at.
        let error = set_daemon_field(&files_in(dir.path()), "no_such_key", SettingValue::Unset)
            .unwrap_err();
        assert!(
            error.message.contains("unknown daemon setting"),
            "{}",
            error.message
        );

        // The tui schema behaves the same: unset restores the "auto" state of truecolor.
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[tui]\ntruecolor = false\n").unwrap();
        set_tui_field(&files_in(dir.path()), "truecolor", SettingValue::Unset).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("truecolor"), "{text}");
    }

    #[test]
    fn the_readout_reports_every_registry_field() {
        let readout = daemon_readout(&DaemonSettings::default());
        assert_eq!(readout.len(), DAEMON_FIELDS.len());
        assert_eq!(
            readout.get("builder_provider"),
            Some(&SettingValue::Str("claude".into()))
        );
        assert_eq!(
            readout.get("run_mode"),
            Some(&SettingValue::Str("sprint".into()))
        );
        assert_eq!(
            readout.get("agent_timeout_secs"),
            Some(&SettingValue::Uint(600))
        );
        assert_eq!(
            readout.get("discovery_cooldown_secs"),
            Some(&SettingValue::Uint(crate::DEFAULT_DISCOVERY_COOLDOWN_SECS))
        );
        // Role-specific model is independent.
        let materialized = {
            let raw = crate::daemon::DaemonLayer {
                builder_model: Some("mistral-small".into()),
                ..Default::default()
            };
            crate::daemon::materialize(raw)
        };
        let readout = daemon_readout(&materialized);
        assert_eq!(
            readout.get("builder_model"),
            Some(&SettingValue::Str("mistral-small".into()))
        );
    }
}

#[cfg(test)]
mod research_key_tests {
    use super::tests::files_in;
    use super::*;

    #[test]
    fn the_renamed_research_key_persists_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        set_daemon_field(
            &files_in(dir.path()),
            "skip_research_for_simple",
            SettingValue::Bool(false),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(text.contains("skip_research_for_simple = false"), "{text}");
        // The readout and the diff see the renamed field.
        let settings = DaemonSettings {
            skip_research_for_simple: false,
            ..DaemonSettings::default()
        };
        assert_eq!(
            daemon_field_value(&settings, "skip_research_for_simple"),
            Some(SettingValue::Bool(false))
        );
        assert_eq!(
            daemon_changed_fields(&DaemonSettings::default(), &settings),
            ["skip_research_for_simple"]
        );
    }
}

/// The user-wide file is edited in place: whole file contents are compared.
#[cfg(test)]
mod layout_tests {
    use super::tests::files_in;
    use super::*;

    const HAND_WRITTEN: &str = "\
# patok settings

# how long an agent may stay silent
[daemon] # engine side
agent_timeout_secs   = 120 # two minutes
# keep going
run_mode = \"continuous\"

# looks
[tui]
theme = 'dark'
";

    /// The user-wide file after `edit`, starting from `before`.
    fn edited(before: &str, edit: impl FnOnce(&ConfigFiles)) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, before).unwrap();
        edit(&files_in(dir.path()));
        std::fs::read_to_string(path).unwrap()
    }

    fn daemon(before: &str, name: &str, value: SettingValue) -> String {
        edited(before, |files| {
            set_daemon_field(files, name, value).unwrap()
        })
    }

    #[test]
    fn changing_a_value_keeps_comments_blank_lines_and_order() {
        assert_eq!(
            daemon(HAND_WRITTEN, "agent_timeout_secs", SettingValue::Uint(300)),
            HAND_WRITTEN.replace("= 120 #", "= 300 #")
        );
    }

    #[test]
    fn adding_a_key_keeps_the_existing_text() {
        assert_eq!(
            daemon(HAND_WRITTEN, "plan_enabled", SettingValue::Bool(true)),
            HAND_WRITTEN.replace("\"continuous\"\n", "\"continuous\"\nplan_enabled = true\n")
        );
    }

    #[test]
    fn adding_a_missing_table_keeps_the_existing_text() {
        let set = |before| daemon(before, "plan_enabled", SettingValue::Bool(true));
        assert_eq!(
            set("[tui]\ntheme = \"dark\" # mine\n"),
            "[tui]\ntheme = \"dark\" # mine\n\n[daemon]\nplan_enabled = true\n"
        );
        assert_eq!(
            set("# only a comment\n"),
            "# only a comment\n\n[daemon]\nplan_enabled = true\n"
        );
        assert_eq!(set(""), "[daemon]\nplan_enabled = true\n");
    }

    #[test]
    fn dotted_inline_and_implicit_tables_are_edited_in_place() {
        let set = |before| daemon(before, "plan_enabled", SettingValue::Bool(true));
        assert_eq!(
            set("daemon.run_mode = \"sprint\"\n"),
            "daemon.run_mode = \"sprint\"\ndaemon.plan_enabled = true\n"
        );
        assert_eq!(
            set("daemon = { plan_enabled = false }\n"),
            "daemon = { plan_enabled = true }\n"
        );
        let text = set("[daemon.profiles.cheap]\nbuilder_model = \"haiku\"\n");
        let doc: toml::Table = text.parse().unwrap();
        assert_eq!(
            doc["daemon"]["plan_enabled"].as_bool(),
            Some(true),
            "{text}"
        );
        assert!(text.contains("[daemon.profiles.cheap]\nbuilder_model = \"haiku\"\n"));
    }

    #[test]
    fn crlf_line_endings_are_kept() {
        assert_eq!(
            daemon(
                "# c\r\n[daemon]\r\nplan_enabled = false\r\n",
                "plan_enabled",
                SettingValue::Bool(true)
            ),
            "# c\r\n[daemon]\r\nplan_enabled = true\r\n"
        );
    }

    #[test]
    fn unset_keeps_the_comments_above_the_removed_key() {
        let unset = |before, name| daemon(before, name, SettingValue::Unset);
        assert_eq!(
            unset(HAND_WRITTEN, "run_mode"),
            HAND_WRITTEN.replace("run_mode = \"continuous\"\n", "")
        );
        assert_eq!(
            unset(HAND_WRITTEN, "agent_timeout_secs"),
            HAND_WRITTEN.replace("agent_timeout_secs   = 120 # two minutes\n", "")
        );
        assert_eq!(
            unset("[daemon]\n# last\nplan_enabled = true", "plan_enabled"),
            "[daemon]\n# last\n"
        );
        assert_eq!(
            unset(
                "daemon = { run_mode = \"sprint\", plan_enabled = true }\n",
                "plan_enabled"
            ),
            "daemon = { run_mode = \"sprint\" }\n"
        );
    }

    #[test]
    fn unset_of_an_absent_key_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        set_daemon_field(&files_in(dir.path()), "run_mode", SettingValue::Unset).unwrap();
        assert!(!dir.path().join("config.toml").exists());
    }

    #[test]
    fn a_file_that_cannot_be_edited_safely_is_left_untouched() {
        for before in [
            "[daemon\nrun_mode = 1\n",
            "daemon = 3 # oops\n",
            "[[daemon]]\n",
            "[daemon.run_mode]\na = 1\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, before).unwrap();
            for value in [SettingValue::Str("sprint".into()), SettingValue::Unset] {
                let error = set_daemon_field(&files_in(dir.path()), "run_mode", value).unwrap_err();
                assert!(
                    error.message.contains(path.to_string_lossy().as_ref()),
                    "{}",
                    error.message
                );
                assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            }
        }
    }

    #[test]
    fn without_a_user_wide_file_the_save_fails_instead_of_using_an_override() {
        let dir = tempfile::tempdir().unwrap();
        let files = ConfigFiles {
            user_global: None,
            ..files_in(dir.path())
        };
        let error = set_tui_field(&files, "theme", SettingValue::Str("dark".into())).unwrap_err();
        assert!(
            error.message.contains("XDG_CONFIG_HOME"),
            "{}",
            error.message
        );
        assert!(!dir.path().join("config.local.toml").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_file_stays_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles.toml");
        std::fs::write(&real, "# mine\n").unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        set_tui_field(
            &files_in(dir.path()),
            "preview_wrap",
            SettingValue::Bool(false),
        )
        .unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(
            std::fs::read_to_string(real).unwrap(),
            "# mine\n\n[tui]\npreview_wrap = false\n"
        );
    }

    #[test]
    fn unset_of_groupwise_review_also_removes_batch_review() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[daemon]\ngroupwise_review = false\nbatch_review = false\n",
        )
        .unwrap();
        set_daemon_field(
            &files_in(dir.path()),
            "groupwise_review",
            SettingValue::Unset,
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(!text.contains("groupwise_review"), "{text}");
        assert!(!text.contains("batch_review"), "{text}");
    }

    #[test]
    fn set_groupwise_review_true_after_batch_review_false_gives_true() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[daemon]\nbatch_review = false\n",
        )
        .unwrap();
        set_daemon_field(
            &files_in(dir.path()),
            "groupwise_review",
            SettingValue::Bool(true),
        )
        .unwrap();
        let loaded = crate::daemon::load_daemon(
            &ConfigFiles {
                user_global: Some(dir.path().join("config.toml")),
                user_local: None,
            },
            data.path(),
            data.path(),
            &crate::daemon::DaemonEnv::default(),
        );
        assert!(loaded.settings.groupwise_review);
    }
}
