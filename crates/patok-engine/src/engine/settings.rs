use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use patok_config::{
    ApplyTiming, DaemonSettings, SettingValue, create_daemon_profile, daemon_apply_timing,
    daemon_changed_fields, daemon_field_value, delete_daemon_profile, load_daemon,
    load_daemon_with_profile, rename_daemon_profile, select_daemon_profile, set_daemon_field,
};
use patok_core::event::EngineEvent;
use patok_core::settings::validate_profile_name;
use patok_providers::ProviderKind;
use tokio_util::sync::CancellationToken;

use super::Engine;
use super::models::role_providers;
use super::state::resolve_or_reject;
use crate::context::SessionContext;

/// How often the config files' modification times are checked.
const CONFIG_FILE_POLL: Duration = Duration::from_secs(2);

/// The providers supporting model selection that a role's provider setting changed to
/// from `old` to `new`, without duplicates.
///
/// This runs on every swap (a saved overlay change or a file reload) (T4.5),
/// so a role switched to a new provider gets a catalog the TUI model picker
/// can list. Providers without model selection are skipped because they are
/// never discovered.
fn newly_assigned_kinds(old: &DaemonSettings, new: &DaemonSettings) -> Vec<ProviderKind> {
    let mut kinds = vec![];
    for (before, after) in role_providers(old).into_iter().zip(role_providers(new)) {
        if before == after {
            continue;
        }
        if let Some(kind) = after.kind()
            && kind.info().supports_model_selection
            && !kinds.contains(&kind)
        {
            kinds.push(kind);
        }
    }
    // Also check extra agents lists: add kinds for providers that appear in new lists
    // but not in old ones
    let old_extra_providers: std::collections::HashSet<_> = [
        &old.research_extra_agents[..],
        &old.planner_extra_agents[..],
        &old.reviewer_extra_agents[..],
        &old.discovery_extra_agents[..],
    ]
    .iter()
    .flat_map(|agents| agents.iter())
    .map(|a| a.provider)
    .collect();

    let new_extra_providers: std::collections::HashSet<_> = [
        &new.research_extra_agents[..],
        &new.planner_extra_agents[..],
        &new.reviewer_extra_agents[..],
        &new.discovery_extra_agents[..],
    ]
    .iter()
    .flat_map(|agents| agents.iter())
    .map(|a| a.provider)
    .collect();

    for provider in new_extra_providers.difference(&old_extra_providers) {
        if let Some(kind) = provider.kind()
            && kind.info().supports_model_selection
            && !kinds.contains(&kind)
        {
            kinds.push(kind);
        }
    }
    kinds
}

impl Engine {
    /// The central in-memory daemon settings: every consumer
    /// reads through this rather than holding an independent copy.
    pub fn settings(&self) -> DaemonSettings {
        self.central().settings.clone()
    }

    /// The session context the starting commands validate and run with: the
    /// unit-of-work snapshot -- the fixed provider on `Engine::new` engines,
    /// else the central settings re-resolved through the resolver -- plus the
    /// run's cancel token. Errors are user-facing rejection reasons, exactly
    /// like a startup resolution failure.
    pub(crate) fn session_context(
        &self,
        cancel: CancellationToken,
    ) -> Result<SessionContext, String> {
        let central = self.central();
        let provider = match self.inner.resolver.as_ref() {
            Some(resolver) => {
                // The startup load's hard errors (an unrecognized provider value) refuse
                // runs; a healthy config re-resolves from the current settings.
                if let Err(error) = self.inner.provider.as_ref() {
                    return Err(error.clone());
                }
                resolve_or_reject(resolver, &central.settings.builder_provider)?
            }
            None => self.inner.provider.clone()?,
        };
        Ok(SessionContext::new(
            self.inner.clone(),
            provider,
            central.settings.clone(),
            cancel,
        ))
    }

    /// The session context of one build session running on an explicitly
    /// selected profile (a headless `--profile` run): a fresh config merge
    /// with `profile` forced in place of the configured one, resolved through
    /// the resolver, pinned so the between-task profile switch never reverts
    /// it. Nothing is written and the central settings stay untouched. An
    /// unknown or empty name is rejected before any task starts, listing the
    /// available profiles. Errors are user-facing rejection reasons.
    pub(crate) fn profile_session_context(
        &self,
        profile: &str,
        cancel: CancellationToken,
    ) -> Result<SessionContext, String> {
        let Some(resolver) = self.inner.resolver.as_ref() else {
            return Err("profiles are unavailable on an engine with a fixed provider".to_string());
        };
        let loaded = load_daemon_with_profile(
            &self.inner.config.config_files,
            &self.inner.config.project_dir,
            &self.inner.config.data_dir,
            &self.inner.env,
            Some(profile),
        );
        let name = profile.trim();
        if !name.eq_ignore_ascii_case("default") && !loaded.profiles.contains_key(name) {
            let mut available = vec!["default".to_string()];
            available.extend(loaded.profiles.keys().cloned());
            return Err(format!(
                "profile \"{name}\" does not exist; available profiles: {}",
                available.join(", ")
            ));
        }
        if let Some(error) = loaded.errors.first() {
            return Err(error.clone());
        }
        for warning in &loaded.warnings {
            tracing::warn!("{warning}");
        }
        // The profile's own builder provider resolves; the centrally
        // configured provider is never consulted, so a broken central
        // provider must not block a working profile.
        let provider = resolve_or_reject(resolver, &loaded.settings.builder_provider)?;
        Ok(
            SessionContext::new(self.inner.clone(), provider, loaded.settings, cancel)
                .with_pinned_profile(),
        )
    }

    /// Applies one settings-overlay change to a daemon-schema field: validated exactly as
    /// an on-disk field, persisted to the user-local `config.local.toml`, re-merged into the
    /// central config and broadcast back field by field. Returns when the change takes effect; errors are user-facing rejection
    /// reasons.
    pub fn apply_settings_change(
        &self,
        field: &str,
        value: SettingValue,
    ) -> Result<ApplyTiming, String> {
        // Capture the profile name before holding the lock, so the guard drops at the end of the statement
        let profile = { self.central().settings.profile.clone() };

        if profile.as_ref().is_some_and(|p| !p.is_empty()) && patok_config::is_profile_key(field) {
            // Save to the active profile
            patok_config::set_daemon_profile_field(
                &self.inner.config.config_files,
                &profile.unwrap(),
                field,
                value,
            )
            .map_err(|error| error.message)?;
        } else {
            // Save to top-level daemon table
            set_daemon_field(&self.inner.config.config_files, field, value)
                .map_err(|error| error.message)?;
        }
        let timing = daemon_apply_timing(field).unwrap_or(ApplyTiming::NextUnitOfWork);
        self.reload_config();
        Ok(timing)
    }

    /// Applies a profile management action: select, add, rename or delete.
    /// Rules:
    /// - Reject if the daemon layer has a `profile` override (overrides contain "profile")
    /// - Reject if overlay is dirty (has unsaved changes)
    /// - For add: create a new profile with the current profile's effective settings
    /// - For rename/delete: reject if the profile is defined in a file patok does not write
    /// - Selecting a non-existent profile is accepted (the config will warn on reload)
    pub fn apply_profile_action(
        &self,
        action: patok_core::settings::ProfileAction,
    ) -> Result<(), String> {
        use patok_core::settings::ProfileAction::*;

        // Check dirty and override state in a block so the guard drops before reload
        let (dirty, has_override) = {
            let central = self.central();
            (central.dirty, central.overrides.contains_key("profile"))
        };

        // Reject if overlay has dirty changes
        if dirty {
            return Err("Save or discard the drafted changes first".to_string());
        }

        // Reject if profile is overridden
        if has_override {
            return Err("profile is set by an override and cannot be changed".to_string());
        }

        // Load fresh daemon config to get current state
        let loaded = load_daemon(
            &self.inner.config.config_files,
            &self.inner.config.project_dir,
            &self.inner.config.data_dir,
            &self.inner.env,
        );

        match action {
            Select(profile_name) => {
                // Validate the profile name if provided
                if let Some(ref name) = profile_name {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("default") {
                        // Check if the profile exists
                        if !loaded.profiles.contains_key(trimmed) {
                            return Err(format!("profile \"{}\" does not exist", trimmed));
                        }
                    }
                }
                // Set the profile field
                select_daemon_profile(&self.inner.config.config_files, profile_name.as_deref())
                    .map_err(|error| error.message)?;
            }
            Add(name) => {
                // Validate the profile name
                let existing_profiles: Vec<String> = loaded.profiles.keys().cloned().collect();
                let validated_name = validate_profile_name(&name, &existing_profiles)?;

                // Get the current profile's keys and values
                // If there's an active profile, use its keys; otherwise use default_keys
                let source_settings = if let Some(ref active_profile) = loaded.settings.profile {
                    // Get the profile's settings from the loaded config
                    // We need to extract the profile keys from the merged settings
                    let mut profile_entries = Vec::new();
                    for key in &loaded.default_keys {
                        if let Some(value) = daemon_field_value(&loaded.settings, key) {
                            profile_entries.push((key.as_str(), value));
                        }
                    }
                    // Also add any keys the active profile sets
                    if let Some(profile_info) = loaded.profiles.get(active_profile) {
                        for key in &profile_info.keys {
                            if let Some(value) = daemon_field_value(&loaded.settings, key) {
                                // Only add if not already present
                                if !profile_entries.iter().any(|(k, _)| *k == key.as_str()) {
                                    profile_entries.push((key.as_str(), value));
                                }
                            }
                        }
                    }
                    profile_entries
                } else {
                    // Use default_keys
                    let mut default_entries = Vec::new();
                    for key in &loaded.default_keys {
                        if let Some(value) = daemon_field_value(&loaded.settings, key) {
                            default_entries.push((key.as_str(), value));
                        }
                    }
                    default_entries
                };

                // Create the new profile
                create_daemon_profile(
                    &self.inner.config.config_files,
                    &validated_name,
                    &source_settings,
                )
                .map_err(|error| error.message)?;
            }
            Rename { from, to } => {
                // Validate the new name
                let existing_profiles: Vec<String> = loaded.profiles.keys().cloned().collect();
                let validated_to = validate_profile_name(&to, &existing_profiles)?;

                // Check if the profile exists
                let trimmed_from = from.trim();
                if !loaded.profiles.contains_key(trimmed_from) {
                    return Err(format!("profile \"{}\" does not exist", trimmed_from));
                }

                // Check if the profile is defined in an override file
                if let Some(profile_info) = loaded.profiles.get(trimmed_from)
                    && !profile_info.override_files.is_empty()
                {
                    return Err(format!(
                        "profile \"{}\" is defined in {} and cannot be renamed",
                        trimmed_from,
                        profile_info.override_files.join(", ")
                    ));
                }

                rename_daemon_profile(&self.inner.config.config_files, &from, &validated_to)
                    .map_err(|error| error.message)?;
            }
            Delete(name) => {
                let trimmed = name.trim();

                // Check if the profile exists
                if !loaded.profiles.contains_key(trimmed) {
                    return Err(format!("profile \"{}\" does not exist", trimmed));
                }

                // Check if the profile is defined in an override file
                if let Some(profile_info) = loaded.profiles.get(trimmed)
                    && !profile_info.override_files.is_empty()
                {
                    return Err(format!(
                        "profile \"{}\" is defined in {} and cannot be deleted",
                        trimmed,
                        profile_info.override_files.join(", ")
                    ));
                }

                // Check if this is the active profile
                if let Some(ref active) = loaded.settings.profile
                    && active.trim() == trimmed
                {
                    // Delete will also clear the profile selection
                    // This is allowed per the plan
                }

                delete_daemon_profile(&self.inner.config.config_files, &name)
                    .map_err(|error| error.message)?;
            }
        }

        // Reload config after any change
        self.reload_config();
        Ok(())
    }

    /// Re-merges the config files and the environment into the central settings and
    /// swaps the result in: the same merge and normalization as at startup, field by
    /// field, with the same fallback warnings. Used after the engine persists a change
    /// and when a file changes on disk.
    fn reload_config(&self) {
        let loaded = load_daemon(
            &self.inner.config.config_files,
            &self.inner.config.project_dir,
            &self.inner.config.data_dir,
            &self.inner.env,
        );
        self.swap_settings(
            loaded.settings,
            loaded.overrides,
            loaded.profiles.keys().cloned().collect(),
            &loaded.warnings,
        );
    }

    /// Swaps `new` in as the central settings: logs the reload `warnings`, refreshes the
    /// display fields, reconfigures the discovery schedule, updates the override sources
    /// and broadcasts one `ConfigChanged` per changed field, carrying the field's effective
    /// (post-merge, post-normalization) value and apply timing. An empty diff emits nothing.
    /// A provider newly assigned to a role that does not have a `Ready` (or running)
    /// model discovery gets a background one.
    fn swap_settings(
        &self,
        new: DaemonSettings,
        overrides: BTreeMap<String, String>,
        profiles: Vec<String>,
        warnings: &[String],
    ) {
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        let (
            changed,
            overrides_changed,
            assigned,
            profiles_changed,
            active_profile,
            old_active_profile,
        ) = {
            let mut central = self.central();
            let old_settings = std::mem::replace(&mut central.settings, new.clone());
            let old_overrides = std::mem::replace(&mut central.overrides, overrides.clone());
            let old_profiles = std::mem::replace(&mut central.profiles, profiles.clone());
            let old_active_profile = old_settings.profile.clone();
            if self.inner.resolver.is_some() {
                central.provider_name = new.builder_provider.to_string();
                central.model = new.builder_model.clone().filter(|m| !m.is_empty());
            }
            (
                daemon_changed_fields(&old_settings, &new),
                old_overrides != overrides,
                newly_assigned_kinds(&old_settings, &new),
                old_profiles != profiles || old_active_profile != new.profile,
                new.profile.clone(),
                old_active_profile,
            )
        };
        let mut state = self.state();
        // The discovery schedule follows the hold rule (T15.2): while a build
        // session runs and the central profile differs from the one the
        // session started with, the schedule is left alone -- the switch
        // applies at the session's task or group boundary through
        // `apply_profile_switch`, which calls `apply_profile` there. With no
        // build running, or when the profile did not change, the schedule
        // follows the new limits at once: `apply_profile` when the active
        // profile changed (a profile can carry its own cooldown limits),
        // `reconfigure` for an ordinary settings edit.
        let held_profile = state.build_profile.clone();
        let profile_changed = old_active_profile != new.profile;
        let default = Duration::from_secs(new.discovery_cooldown_secs);
        let cap = Duration::from_secs(new.discovery_cooldown_cap_secs);
        match held_profile {
            Some(held) if held != new.profile => {
                // A build runs on a different profile: hold the schedule.
            }
            _ if profile_changed => {
                state.schedule.apply_profile(default, cap);
            }
            _ => {
                state.schedule.reconfigure(default, cap);
            }
        }
        // A sprint <-> continuous change re-mutes or unmutes the DISCOVER tile
        // live, so the rail follows the central mode; the running loop still
        // honors the mode from its session snapshot and picks the change up at
        // the next build-loop start.
        // Emit OverridesChanged first if the override map changed
        if overrides_changed {
            self.emit_locked(
                &mut state,
                EngineEvent::OverridesChanged {
                    overrides: overrides.clone(),
                },
            );
        }
        // Emit ProfilesChanged if profiles or active profile changed
        if profiles_changed {
            self.emit_locked(
                &mut state,
                EngineEvent::ProfilesChanged {
                    profiles: profiles.clone(),
                    active: active_profile.clone(),
                },
            );
        }
        let run_mode_changed = changed.iter().any(|field| field == "run_mode");
        for field in changed {
            let Some(value) = daemon_field_value(&new, &field) else {
                continue;
            };
            let timing = daemon_apply_timing(&field).unwrap_or(ApplyTiming::NextUnitOfWork);
            self.emit_locked(
                &mut state,
                EngineEvent::ConfigChanged {
                    field,
                    value,
                    timing,
                },
            );
        }
        if run_mode_changed {
            self.refresh_pipeline_locked(&mut state);
        }
        // The claim rule (missing/NotDiscovered/Failed only) lives in `discover_unclaimed`.
        self.discover_unclaimed(state, assigned);
    }

    /// Polls the config files' modification times and reloads the central settings when
    /// one changes. Runs until the engine
    /// shuts down.
    pub fn spawn_config_watch(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let paths: Vec<PathBuf> = [
                engine.inner.config.config_files.user_global.clone(),
                engine.inner.config.config_files.user_local.clone(),
                Some(patok_config::project_file(&engine.inner.config.data_dir)),
            ]
            .into_iter()
            .flatten()
            .collect();
            let mtimes = || -> Vec<_> {
                paths
                    .iter()
                    .map(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
                    .collect()
            };
            let mut last = mtimes();
            let mut tick = tokio::time::interval(CONFIG_FILE_POLL);
            loop {
                tokio::select! {
                    () = engine.inner.shutdown.cancelled() => return,
                    _ = tick.tick() => {}
                }
                let now = mtimes();
                if now != last {
                    last = now;
                    engine.reload_config();
                }
            }
        });
    }
}
