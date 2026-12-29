//! The shell's central tui-schema settings: loaded
//! once, applied and persisted by the shell itself -- no round trip through the engine,
//! since tui-schema settings are not build-loop state -- and reloaded when a config file
//! changes on disk. Rendering consumes the values in the settings overlay (T15.1).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use patok_config::{
    ConfigFiles, SettingValue, TuiSettings, load_tui_sourced, project_file, set_tui_field,
};

/// The shell's own central in-memory configuration: the merged,
/// normalized tui settings plus the state needed to detect a hand-edited config file.
#[derive(Debug)]
pub struct ShellSettings {
    settings: TuiSettings,
    files: ConfigFiles,
    project_dir: PathBuf,
    /// The project's slot of the projects dir, where the project-local config file
    /// lives; `None` (no `XDG_DATA_HOME`/`HOME`) skips the project layer.
    data_dir: Option<PathBuf>,
    /// Last-seen modification times of the config files, in layer order.
    mtimes: Vec<Option<SystemTime>>,
    /// Override sources for tui settings: maps field keys to their source names.
    overrides: BTreeMap<String, String>,
}

impl ShellSettings {
    /// Loads the tui schema across the layers from the process environment; the warnings
    /// are the caller's to show.
    pub fn load(project_dir: &Path) -> (Self, Vec<String>) {
        Self::with_files(
            ConfigFiles::from_env(),
            project_dir,
            patok_core::paths::project_data_dir_from_env(project_dir),
        )
    }

    /// [`ShellSettings::load`] with explicit user layers and data dir (testable).
    pub fn with_files(
        files: ConfigFiles,
        project_dir: &Path,
        data_dir: Option<PathBuf>,
    ) -> (Self, Vec<String>) {
        let (settings, overrides, warnings) =
            load_tui_sourced(&files, project_dir, data_dir.as_deref());
        let mtimes = mtimes(&files, data_dir.as_deref());
        (
            Self {
                settings,
                files,
                project_dir: project_dir.to_path_buf(),
                data_dir,
                mtimes,
                overrides,
            },
            warnings,
        )
    }

    /// Applies one tui-schema settings change: validated exactly as an on-disk field,
    /// persisted to the user-local `config.local.toml`, and effective immediately -- the
    /// tui schema has no unit-of-work boundary. A value set in an override file stays in
    /// effect. Returns the reload warnings; errors are user-facing rejection reasons.
    pub fn apply(&mut self, field: &str, value: SettingValue) -> Result<Vec<String>, String> {
        set_tui_field(&self.files, field, value).map_err(|e| e.message)?;
        let (_, warnings) = self.remerge();
        Ok(warnings)
    }

    /// Reloads when a config file changed on disk: the same re-merge and re-normalization as at startup, field by field,
    /// with the same fallback warnings. Returns the warnings when a reload happened,
    /// `None` when nothing changed.
    pub fn reload_if_changed(&mut self) -> Option<Vec<String>> {
        let now = mtimes(&self.files, self.data_dir.as_deref());
        if now == self.mtimes {
            return None;
        }
        self.mtimes = now;
        let (_, warnings) = self.remerge();
        Some(warnings)
    }

    /// Reloads all layers unconditionally (the shell itself just rewrote a file, so the
    /// mtime-based reload cannot be relied on); returns the re-merge warnings.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reload(&mut self) -> Vec<String> {
        let (_, warnings) = self.remerge();
        warnings
    }

    /// Re-merges all layers into the in-memory settings, refreshing the stored mtimes.
    fn remerge(&mut self) -> (TuiSettings, Vec<String>) {
        let (settings, overrides, warnings) =
            load_tui_sourced(&self.files, &self.project_dir, self.data_dir.as_deref());
        self.settings = settings.clone();
        self.overrides = overrides;
        // T15.1's overlay: a field the operator is mid-edit on is left alone by this
        // reconciliation until the edit is committed or discarded.
        self.mtimes = mtimes(&self.files, self.data_dir.as_deref());
        (settings, warnings)
    }

    pub fn settings(&self) -> &TuiSettings {
        &self.settings
    }

    /// The override sources for tui settings: maps field keys to their source names.
    pub fn overrides(&self) -> &BTreeMap<String, String> {
        &self.overrides
    }
}

/// The modification times of the config files the shell reads, in layer order.
fn mtimes(files: &ConfigFiles, data_dir: Option<&Path>) -> Vec<Option<SystemTime>> {
    [
        files.user_global.as_deref(),
        files.user_local.as_deref(),
        data_dir.map(project_file).as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
    .collect()
}

/// The shell direction of the settings-change wire mapping: the exact inverse of the
/// engine's `from_proto`, generated with it in `patok-wire` from one key-to-case list
/// (finding 10), so the two directions cannot disagree.
pub use patok_wire::to_proto;

#[cfg(test)]
mod tests {
    use super::*;
    use patok_config::{EnumSpelling, Theme};
    use patok_proto::settings_change::Change;
    use patok_providers::ProviderName;

    /// A value valid for the core registry kind, the sample the drift test sends
    /// through the wire and reads back.
    fn sample_value(kind: &patok_config::FieldKind) -> SettingValue {
        use patok_config::FieldKind as CoreFieldKind;
        match kind {
            CoreFieldKind::Bool => SettingValue::Bool(true),
            CoreFieldKind::Uint | CoreFieldKind::PositiveUint | CoreFieldKind::Range(..) => {
                SettingValue::Uint(7)
            }
            CoreFieldKind::FloatRange(min, max) => SettingValue::Float(min + (max - min) / 2.0),
            CoreFieldKind::Str | CoreFieldKind::OptStr | CoreFieldKind::FreeStr => {
                SettingValue::Str("sample".into())
            }
            CoreFieldKind::Enum(accepted) => SettingValue::Str(accepted[0].into()),
            CoreFieldKind::Provider => SettingValue::Str("claude".into()),
            CoreFieldKind::Composite | CoreFieldKind::Selector => {
                panic!("composite keys are not registry fields")
            }
            CoreFieldKind::Agents => {
                // Empty list for sample
                SettingValue::Agents(vec![])
            }
        }
    }

    /// Finding 10's cross-crate drift test: every core daemon field has an overlay
    /// row whose editor matches the registry kind, maps through `to_proto` onto a
    /// wire case, and the engine's `from_proto` maps that case back onto the same
    /// key and value; and every daemon row of the overlay names a registry key.
    /// The Agents section's role rows stand for their three keys each, so the
    /// test expands a role row into its provider, model and extras keys before
    /// looking them up. A setting missing from any of the three fails here
    /// instead of drifting silently.
    #[test]
    fn every_daemon_field_has_an_overlay_row_and_round_trips_the_wire() {
        use patok_config::{DAEMON_FIELDS, daemon_field};
        use patok_engine::from_proto;

        // The overlay's daemon rows by key, with each role row expanded into
        // the keys it stands for.
        let mut rows: std::collections::BTreeMap<&str, &crate::overlay::Row> =
            std::collections::BTreeMap::new();
        for row in crate::overlay::SECTIONS
            .iter()
            .flat_map(|section| section.rows.iter())
            .filter(|row| row.schema == crate::overlay::Schema::Daemon)
        {
            match row.kind {
                crate::overlay::FieldKind::Role(role) => {
                    let spec = &crate::agents::ROLES[role];
                    rows.insert(spec.provider, row);
                    rows.insert(spec.model, row);
                    if let Some(extras) = spec.extras {
                        rows.insert(extras, row);
                    }
                }
                // The Profile row's key is the `profile` selector, which is
                // not a `DAEMON_FIELDS` key (selectors are excluded from that
                // list): the row is ignored here, like the composite keys.
                crate::overlay::FieldKind::Profile => {}
                _ => {
                    rows.insert(row.key, row);
                }
            }
        }
        for &key in DAEMON_FIELDS {
            let kind = daemon_field(key).expect("every registry key has a kind");
            // The builder has no extra agents, so no role row expands into
            // `builder_extra_agents`: it is the drift test's one explicit
            // exclusion from the row check (its wire round-trip below still
            // runs). A role row's editor is the dialog, not the registry
            // kind's inline editor, so the kind check skips the role keys.
            if key != "builder_extra_agents" {
                let row = *rows
                    .get(key)
                    .unwrap_or_else(|| panic!("`{key}` has no overlay row"));
                if !matches!(row.kind, crate::overlay::FieldKind::Role(_)) {
                    assert_eq!(row.kind, crate::overlay::overlay_kind(&kind), "`{key}`");
                }
            }
            let sample = sample_value(&kind);
            let change = to_proto(key, sample.clone())
                .unwrap_or_else(|error| panic!("`{key}` has no to_proto case: {error}"));
            let (back, value) = from_proto(&change);
            assert_eq!(back, key, "`{key}` maps back onto the wrong key");
            assert_eq!(value, sample, "`{key}` does not round-trip the value");
        }
        for key in rows.keys() {
            assert!(
                DAEMON_FIELDS.contains(key),
                "`{key}` is not a daemon registry key"
            );
        }
    }

    /// Finding 11: every provider spelling traces back to the core enums. Each
    /// engine-implemented kind resolves to a provider whose slug is the enum's
    /// own spelling (or, when its CLI is not installed, names the missing CLI),
    /// and each config name round-trips its canonical spelling through both
    /// proto mappers, with distinct wire numbers, matching the kind it
    /// resolves to.
    #[test]
    fn every_provider_variant_resolves_and_round_trips_the_wire() {
        use patok_engine::from_proto;
        use patok_providers::ProviderKind;
        use patok_providers::{ProviderError, resolve};

        for &(kind, spelling) in ProviderKind::VARIANTS {
            match resolve(kind) {
                Ok(provider) => assert_eq!(provider.slug(), spelling),
                Err(ProviderError::CliNotFound { .. }) => {}
                Err(other) => panic!("unexpected error for `{spelling}`: {other}"),
            }
        }
        let mut wire_numbers = std::collections::HashSet::new();
        for &(name, spelling) in ProviderName::VARIANTS {
            let change = to_proto("builder_provider", SettingValue::Str(spelling.into())).unwrap();
            assert!(wire_numbers.insert(match change {
                Change::RoleProvider(rp) => rp.provider,
                other => panic!("`{spelling}` did not map to a wire provider: {other:?}"),
            }));
            let (key, value) = from_proto(&change);
            assert_eq!(key, "builder_provider");
            assert_eq!(value, SettingValue::Str(spelling.into()), "{spelling}");
            if let Some(kind) = name.kind() {
                assert_eq!(kind.as_str(), spelling);
            }
        }
    }

    /// A holder whose user layers are tempdir files, plus their directory.
    fn holder() -> (tempfile::TempDir, ShellSettings) {
        let dir = tempfile::tempdir().unwrap();
        let files = ConfigFiles {
            user_global: Some(dir.path().join("config.toml")),
            user_local: Some(dir.path().join("config.local.toml")),
        };
        let (settings, warnings) = ShellSettings::with_files(files, dir.path(), None);
        assert!(warnings.is_empty());
        (dir, settings)
    }

    fn local_config(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join("config.local.toml")).unwrap()
    }

    #[test]
    fn a_valid_change_updates_memory_and_persists() {
        let (dir, mut shell) = holder();
        shell
            .apply("theme", SettingValue::Str("solarized_dark".into()))
            .unwrap();
        assert_eq!(shell.settings().theme, Theme::SolarizedDark);
        shell
            .apply("agent_pane_split", SettingValue::Uint(70))
            .unwrap();
        assert_eq!(shell.settings().agent_pane_split, 70);
        let text = local_config(&dir);
        assert!(text.contains("theme = \"solarized_dark\""), "{text}");
        assert!(text.contains("agent_pane_split = 70"), "{text}");
    }

    /// The retired `rail_mode` key (the rail now follows the terminal width)
    /// is ignored without a warning, keeping the file's other fields, and it
    /// is no longer an applicable setting.
    #[test]
    fn a_leftover_rail_mode_key_is_ignored_silently() {
        let (dir, mut shell) = holder();
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[tui]\ntheme = \"solarized_dark\"\nrail_mode = \"compact\"\n",
        )
        .unwrap();
        let warnings = shell.reload_if_changed().expect("the change was picked up");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(shell.settings().theme, Theme::SolarizedDark);
        assert!(
            shell
                .apply("rail_mode", SettingValue::Str("compact".into()))
                .is_err()
        );
    }

    #[test]
    fn an_invalid_or_unknown_change_is_rejected_without_touching_anything() {
        let (dir, mut shell) = holder();
        let error = shell
            .apply("theme", SettingValue::Str("neon".into()))
            .unwrap_err();
        assert!(error.contains("must be one of"), "{error}");
        let error = shell
            .apply("agent_pane_split", SettingValue::Uint(10))
            .unwrap_err();
        assert!(error.contains("between 20 and 80"), "{error}");
        let error = shell
            .apply("no_such_key", SettingValue::Uint(1))
            .unwrap_err();
        assert!(error.contains("unknown tui setting"), "{error}");
        assert!(
            !dir.path().join("config.local.toml").exists(),
            "nothing was written"
        );
        assert_eq!(shell.settings().theme, Theme::Dark);
    }

    #[test]
    fn a_save_never_writes_config_toml_or_the_project_file() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let local = dir.path().join("config.local.toml");
        let project = dir.path().join("patok.config.toml");
        let global_text = "# mine\n[tui]\ntheme = \"solarized_dark\"\n";
        let project_text = "[tui]\npreview_wrap = false\n";
        std::fs::write(&global, global_text).unwrap();
        std::fs::write(&project, project_text).unwrap();
        let files = ConfigFiles {
            user_global: Some(global.clone()),
            user_local: Some(local.clone()),
        };
        let (mut shell, _) =
            ShellSettings::with_files(files, dir.path(), Some(dir.path().to_path_buf()));
        shell
            .apply("theme", SettingValue::Str("gruvbox_dark".into()))
            .unwrap();
        shell
            .apply("preview_wrap", SettingValue::Bool(true))
            .unwrap();
        // The lower user file and the project file are byte-identical.
        assert_eq!(std::fs::read_to_string(&global).unwrap(), global_text);
        assert_eq!(std::fs::read_to_string(&project).unwrap(), project_text);
        // The changes are saved to the user-local file.
        let saved = local_config(&dir);
        assert!(saved.contains("theme = \"gruvbox_dark\""), "{saved}");
        assert!(saved.contains("preview_wrap = true"), "{saved}");
        // The save target wins over the config.toml baseline; the project
        // override stays in effect.
        assert_eq!(shell.settings().theme, Theme::GruvboxDark);
        assert!(!shell.settings().preview_wrap);
    }

    #[test]
    fn a_hand_edited_file_is_picked_up_by_the_reload() {
        let (dir, mut shell) = holder();
        assert!(shell.reload_if_changed().is_none());
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[tui]\ntheme = \"catppuccin_mocha\"\n",
        )
        .unwrap();
        let warnings = shell.reload_if_changed().expect("the change was picked up");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(shell.settings().theme, Theme::CatppuccinMocha);
        // Nothing changed since: no reload.
        assert!(shell.reload_if_changed().is_none());

        // A wrong-typed field falls back to its default with a warning; the other
        // fields of the same file are kept.
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[tui]\ntheme = \"solarized_dark\"\npreview_wrap = \"yes\"\n",
        )
        .unwrap();
        let warnings = shell.reload_if_changed().expect("the change was picked up");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("preview_wrap"), "{warnings:?}");
        assert_eq!(shell.settings().theme, Theme::SolarizedDark);
        assert!(shell.settings().preview_wrap);
    }

    /// An invalid theme name in a config layer falls back to the default theme
    /// with a warning naming the field and the source file, so the app stays
    /// usable; this includes the pre-T36.1 placeholder names.
    #[test]
    fn an_invalid_theme_name_falls_back_with_a_warning() {
        let (dir, mut shell) = holder();
        let path = dir.path().join("config.local.toml");
        std::fs::write(&path, "[tui]\ntheme = \"neon\"\n").unwrap();
        let warnings = shell.reload_if_changed().expect("the change was picked up");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("tui.theme must be one of"),
            "{warnings:?}"
        );
        assert!(
            warnings[0].contains(path.to_string_lossy().as_ref()),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("neon"), "{warnings:?}");
        assert_eq!(shell.settings().theme, Theme::Dark);

        // The old placeholder spelling is no longer accepted either.
        std::fs::write(&path, "[tui]\ntheme = \"catppuccin\"\n").unwrap();
        let warnings = shell.reload_if_changed().expect("the change was picked up");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(shell.settings().theme, Theme::Dark);
    }
}
