//! The config primitives patok-core itself uses: the enum-spelling trait and
//! macros, and the settings-change value with its apply timing. The
//! `patok-config` crate re-exports them for its consumers.

mod spelling;
mod value;

pub use spelling::EnumSpelling;
// Public, so `patok-config` defines its enums with the same macro as the enums
// patok-core owns (the agent role, the pipeline stage, the update channel).
// `#[macro_export]` also places them at the crate root.
pub use crate::{config_enum, config_enum_aliased};
pub use value::{AgentEntry, ApplyTiming, SettingValue};

/// The profile actions that can be performed through the settings overlay.
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileAction {
    /// Select a profile by name. `None` means select the default profile.
    Select(Option<String>),
    /// Add a new profile with the given name.
    Add(String),
    /// Rename a profile from `from` to `to`.
    Rename { from: String, to: String },
    /// Delete a profile by name.
    Delete(String),
}

/// Validates a profile name and checks if it's unique across existing profiles.
/// Returns `Ok(())` if valid, or `Err(String)` with the reason if invalid.
///
/// Rules:
/// - Must be trimmed and non-empty
/// - Must not contain control characters
/// - Must not be "default" in any case
/// - Must be unique across all existing profiles (case-sensitive)
pub fn validate_profile_name(name: &str, existing: &[String]) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("profile name cannot be empty".to_string());
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Err("profile name cannot be 'default'".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("profile name cannot contain control characters".to_string());
    }
    if existing.iter().any(|n| n == trimmed) {
        return Err(format!("profile name '{}' already exists", trimmed));
    }
    Ok(trimmed.to_string())
}
