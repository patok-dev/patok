use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use patok_config::{
    ApplyTiming, DaemonSettings, SettingValue, daemon_apply_timing, daemon_changed_fields,
    daemon_field_value, load_daemon, set_daemon_field,
};
use patok_core::event::EngineEvent;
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

    /// Applies one settings-overlay change to a daemon-schema field: validated exactly as
    /// an on-disk field, persisted to the user-wide `config.toml`, re-merged into the
    /// central config and broadcast back field by field. Returns when the change takes effect; errors are user-facing rejection
    /// reasons.
    pub fn apply_settings_change(
        &self,
        field: &str,
        value: SettingValue,
    ) -> Result<ApplyTiming, String> {
        let central = self.central();
        let profile = central.settings.profile.clone();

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
        self.swap_settings(loaded.settings, loaded.overrides, &loaded.warnings);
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
        warnings: &[String],
    ) {
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        let (changed, overrides_changed, assigned) = {
            let mut central = self.central();
            let old_settings = std::mem::replace(&mut central.settings, new.clone());
            let old_overrides = std::mem::replace(&mut central.overrides, overrides.clone());
            if self.inner.resolver.is_some() {
                central.provider_name = new.builder_provider.to_string();
                central.model = new.builder_model.clone().filter(|m| !m.is_empty());
            }
            (
                daemon_changed_fields(&old_settings, &new),
                old_overrides != overrides,
                newly_assigned_kinds(&old_settings, &new),
            )
        };
        let mut state = self.state();
        state.schedule.reconfigure(
            Duration::from_secs(new.discovery_cooldown_secs),
            Duration::from_secs(new.discovery_cooldown_cap_secs),
        );
        // A sprint <-> continuous change re-mutes or unmutes the DISCOVER tile
        // live, so the rail follows the central mode; the running loop still
        // honors the mode from its session snapshot and picks the change up at
        // the next build-loop start.
        // Emit OverridesChanged first if the override map changed
        if overrides_changed {
            self.emit_locked(&mut state, EngineEvent::OverridesChanged { overrides });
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
