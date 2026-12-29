//! The tui schema: display and interaction preferences, owned
//! by the shell. The engine never reads this schema; it parses only the `[tui]` table of
//! each config file. There are no environment overrides.

use std::path::Path;

use schemars::JsonSchema;

use super::{ConfigFiles, EnumSpelling, Fields, PROJECT_FILE, migrate_project_file, project_file};
use patok_core::settings::config_enum;
use std::collections::BTreeMap;

use patok_core::update::UpdateChannel;

config_enum! {
    /// The shell theme.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
    #[schemars(rename_all = "snake_case")]
    pub enum Theme {
        #[default]
        Dark => "dark",
        AtomOneDark => "atom_one_dark",
        AtomOneLight => "atom_one_light",
        TokyoNightDark => "tokyo_night_dark",
        TokyoNightDay => "tokyo_night_day",
        CatppuccinMocha => "catppuccin_mocha",
        CatppuccinLatte => "catppuccin_latte",
        SolarizedDark => "solarized_dark",
        SolarizedLight => "solarized_light",
        GruvboxDark => "gruvbox_dark",
        GruvboxLight => "gruvbox_light",
    }
}

/// Every theme name the `tui.theme` key accepts, in the settings overlay's cycle
/// order: the default first, then dark/light pairs per family. Emitted from the
/// same spelling list as [`EnumSpelling::VARIANTS`], so the config parser, the
/// persistence validator and the overlay row cannot drift apart.
pub const THEME_KEYS: &[&str] = Theme::SPELLINGS;

impl Theme {
    /// Whether the theme is a dark variant: the default `dark` built-in and the
    /// five dark palettes. The theme picker's modal groups on this (T114.1).
    pub fn is_dark(self) -> bool {
        matches!(
            self,
            Self::Dark
                | Self::AtomOneDark
                | Self::TokyoNightDark
                | Self::CatppuccinMocha
                | Self::SolarizedDark
                | Self::GruvboxDark
        )
    }
}

/// The agent pane split's valid range.
pub const AGENT_PANE_SPLIT_MIN: u64 = 20;
pub const AGENT_PANE_SPLIT_MAX: u64 = 80;

/// The merged tui settings.
#[derive(Clone, Debug, PartialEq, JsonSchema)]
pub struct TuiSettings {
    pub theme: Theme,
    /// `None` means auto-detect; `Some(true)` forces RGB, `Some(false)` forces 256-color.
    /// A config file may also write the string `"auto"` to override a lower file's
    /// forced value with an explicit auto-detect.
    #[schemars(transform = truecolor_schema)]
    pub truecolor: Option<bool>,
    pub preview_wrap: bool,
    /// The agent pane split, valid range 20-80.
    pub agent_pane_split: u64,
    pub update_channel: UpdateChannel,
}

/// The JSON schema of `tui.truecolor`: a boolean, the string `"auto"` (an explicit
/// auto-detect that overrides a lower file's forced value), or null.
fn truecolor_schema(schema: &mut schemars::Schema) {
    schema.insert(
        "type".to_string(),
        serde_json::json!(["boolean", "string", "null"]),
    );
    schema.insert(
        "enum".to_string(),
        serde_json::json!([true, false, "auto", null]),
    );
}

impl Default for TuiSettings {
    fn default() -> Self {
        TuiLayer::default().materialize()
    }
}

/// One layer's `[tui]` table; unset keys fall through to the layer below.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TuiLayer {
    pub theme: Option<Theme>,
    /// Tri-state: `None` means not set in this layer, `Some(None)` is an explicit
    /// `"auto"` that overrides a lower layer's forced value, `Some(Some(b))` forces.
    pub truecolor: Option<Option<bool>>,
    pub preview_wrap: Option<bool>,
    pub agent_pane_split: Option<u64>,
    pub update_channel: Option<UpdateChannel>,
}

impl TuiLayer {
    pub(crate) fn materialize(self) -> TuiSettings {
        TuiSettings {
            theme: self.theme.unwrap_or_default(),
            truecolor: self.truecolor.flatten(),
            preview_wrap: self.preview_wrap.unwrap_or(true),
            agent_pane_split: self.agent_pane_split.unwrap_or(50),
            update_channel: self.update_channel.unwrap_or_default(),
        }
    }

    /// Returns a list of keys that this layer has set (non-None values).
    pub(crate) fn set_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.theme.is_some() {
            keys.push("theme");
        }
        if self.truecolor.is_some() {
            keys.push("truecolor");
        }
        if self.preview_wrap.is_some() {
            keys.push("preview_wrap");
        }
        if self.agent_pane_split.is_some() {
            keys.push("agent_pane_split");
        }
        if self.update_channel.is_some() {
            keys.push("update_channel");
        }
        keys
    }
}

/// Loads and merges the tui schema across the three file layers. The project layer
/// lives in `data_dir` (the project's slot of the projects dir), and a legacy
/// project-root config is migrated there first; `None` skips the project layer.
pub fn load_tui(
    files: &ConfigFiles,
    project_dir: &Path,
    data_dir: Option<&Path>,
) -> (TuiSettings, Vec<String>) {
    let (settings, _, warnings) = load_tui_sourced(files, project_dir, data_dir);
    (settings, warnings)
}

/// Loads and merges the tui schema across the three file layers, returning
/// the settings, override sources map, and warnings. This is the full
/// implementation; `load_tui` delegates to it.
pub fn load_tui_sourced(
    files: &ConfigFiles,
    project_dir: &Path,
    data_dir: Option<&Path>,
) -> (TuiSettings, BTreeMap<String, String>, Vec<String>) {
    let mut warnings = Vec::new();
    let project_path = data_dir.map(|dir| {
        migrate_project_file(project_dir, dir, &mut warnings);
        project_file(dir)
    });

    // Track which layer sets which field for override source reporting.
    let mut overrides = BTreeMap::new();

    let user_global = files.user_global.as_deref();
    let user_local = files.user_local.as_deref();

    let mut merged = TuiLayer::default();
    for path in [user_global, user_local, project_path.as_deref()]
        .into_iter()
        .flatten()
    {
        let Some(table) = super::read_layer_table(path, "tui", "daemon", &mut warnings) else {
            continue;
        };
        let layer = parse_layer(&table, path, &mut warnings);

        // Record override sources for this layer. Only the project file is an
        // override source: both user files are the baseline -- patok reads
        // `config.toml` and saves to `config.local.toml`.
        let source = if project_path.as_deref() == Some(path) {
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

        if let Some(source) = source {
            for key in layer.set_keys() {
                overrides.insert(key.to_string(), source.clone());
            }
        }

        merged = super::merge::tui(merged, layer);
    }

    (merged.materialize(), overrides, warnings)
}

/// The help text for one settings-overlay key of the tui schema (T85.1):
/// the description of a setting row, or of the whole display section when the
/// key is its group id (`display_and_theme`). Hardcoded here, on the side that owns the settings it
/// describes; the shell routes to it by the row's declared schema. `None` for
/// a key that is not one of the overlay's tui rows or groups.
pub fn tui_help(key: &str) -> Option<&'static str> {
    Some(match key {
        "display_and_theme" => {
            "The shell's own display preferences. The shell applies and persists them itself -- no engine involved -- and each takes effect immediately."
        }
        "theme" => {
            "Colour theme: dark is the default; the other keys are published palettes in dark and light pairs. Applies immediately."
        }
        "truecolor" => {
            "auto detects the terminal's colour depth; on forces RGB, off forces the nearest 256-colour. Default auto."
        }
        "preview_wrap" => "Wrap long lines in the output preview (default on).",
        "update_channel" => {
            "Which GitHub releases self-update considers: stable (default) or dev. patok update uses this unless --channel is given."
        }
        _ => return None,
    })
}

/// Parses one file's `[tui]` table into a raw layer.
pub(crate) fn parse_layer(
    table: &toml::Table,
    path: &Path,
    warnings: &mut Vec<String>,
) -> TuiLayer {
    let mut layer = TuiLayer::default();
    let mut f = Fields {
        path,
        schema: "tui",
        warnings,
    };
    for (key, value) in table {
        match key.as_str() {
            "theme" => {
                layer.theme = f.enumerated(key, value, &Theme::accepted_spellings(), Theme::parse);
            }
            "truecolor" => layer.truecolor = f.truecolor(key, value),
            "preview_wrap" => layer.preview_wrap = f.boolean(key, value),
            "agent_pane_split" => layer.agent_pane_split = f.split(key, value),
            "update_channel" => {
                layer.update_channel = f.enumerated(
                    key,
                    value,
                    &UpdateChannel::accepted_spellings(),
                    UpdateChannel::parse,
                );
            }
            // The retired rail mode: the rail now picks its detail from the
            // terminal width, so a leftover key is ignored without a warning.
            "rail_mode" => {}
            other => f.unknown(other),
        }
    }
    layer
}

impl Fields<'_> {
    /// `tui.truecolor`: a boolean forces the colour depth; the string `"auto"`
    /// (trimmed, case-insensitive) is an explicit auto-detect that overrides a lower
    /// layer's forced value. Anything else warns and falls through to the lower layer.
    fn truecolor(&mut self, key: &str, value: &toml::Value) -> Option<Option<bool>> {
        if let Some(forced) = value.as_bool() {
            return Some(Some(forced));
        }
        if let Some(text) = value.as_str()
            && text.trim().eq_ignore_ascii_case("auto")
        {
            return Some(None);
        }
        self.wrong_type(key, "a boolean or \"auto\"", value);
        None
    }

    /// The agent pane split: a whole number clamped into the 20-80 range with a warning
    /// naming the field and the source file.
    fn split(&mut self, key: &str, value: &toml::Value) -> Option<u64> {
        let Some(split) = value.as_integer().and_then(|i| u64::try_from(i).ok()) else {
            self.warnings.push(format!(
                "{}: tui.{key} must be a whole number between {AGENT_PANE_SPLIT_MIN} and {AGENT_PANE_SPLIT_MAX}, got {value}; using the default",
                self.path.display()
            ));
            return None;
        };
        if (AGENT_PANE_SPLIT_MIN..=AGENT_PANE_SPLIT_MAX).contains(&split) {
            return Some(split);
        }
        let clamped = split.clamp(AGENT_PANE_SPLIT_MIN, AGENT_PANE_SPLIT_MAX);
        self.warnings.push(format!(
            "{}: tui.{key} must be between {AGENT_PANE_SPLIT_MIN} and {AGENT_PANE_SPLIT_MAX}, got {split}; clamping to {clamped}",
            self.path.display()
        ));
        Some(clamped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The help registry (T85.1) answers every overlay key it owns with
    /// non-empty text, and nothing else.
    #[test]
    fn tui_help_covers_its_keys_and_rejects_unknown_ones() {
        for key in ["theme", "display_and_theme"] {
            let help = tui_help(key).unwrap_or_else(|| panic!("`{key}` has no help text"));
            assert!(!help.is_empty());
        }
        // A field the overlay deliberately excludes stays out, as do keys of
        // the other schema.
        assert_eq!(tui_help("agent_pane_split"), None);
        assert_eq!(tui_help("run_mode"), None);
    }

    /// A value in `config.local.toml` -- the save target -- produces no `overrides`
    /// entry, so the settings page neither labels it "set by config.local.toml" nor
    /// makes the row read-only. Only the project file is an override.
    #[test]
    fn a_local_value_is_not_an_override() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[tui]\ntheme = \"solarized_dark\"\npreview_wrap = false\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[tui]\ntheme = \"gruvbox_dark\"\n",
        )
        .unwrap();
        std::fs::write(
            data.path().join("patok.config.toml"),
            "[tui]\npreview_wrap = true\n",
        )
        .unwrap();
        let files = ConfigFiles {
            user_global: Some(dir.path().join("config.toml")),
            user_local: Some(dir.path().join("config.local.toml")),
        };
        let (settings, overrides, warnings) =
            load_tui_sourced(&files, dir.path(), Some(data.path()));
        // The local value wins over the global one...
        assert_eq!(settings.theme, Theme::GruvboxDark);
        // ...but neither user file is reported as an override source.
        assert_eq!(overrides.get("theme"), None);
        // The project file is.
        assert_eq!(
            overrides.get("preview_wrap"),
            Some(&PROJECT_FILE.to_string())
        );
        assert!(settings.preview_wrap);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// An invalid `truecolor` string warns and leaves the lower layer's value in
    /// effect; the string `"auto"` is accepted as an explicit auto-detect that
    /// overrides a lower layer's forced boolean.
    #[test]
    fn truecolor_accepts_auto_and_warns_on_other_strings() {
        let dir = tempfile::tempdir().unwrap();
        let files = ConfigFiles {
            user_global: Some(dir.path().join("config.toml")),
            user_local: Some(dir.path().join("config.local.toml")),
        };
        std::fs::write(dir.path().join("config.toml"), "[tui]\ntruecolor = true\n").unwrap();

        // An unrecognized string warns and falls through to the lower value.
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[tui]\ntruecolor = \"yes\"\n",
        )
        .unwrap();
        let (settings, warnings) = load_tui(&files, dir.path(), None);
        assert_eq!(settings.truecolor, Some(true));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("tui.truecolor must be a boolean or \"auto\""),
            "{warnings:?}"
        );

        // "auto" (any case, trimmed) overrides the lower forced value.
        std::fs::write(
            dir.path().join("config.local.toml"),
            "[tui]\ntruecolor = \" Auto \"\n",
        )
        .unwrap();
        let (settings, warnings) = load_tui(&files, dir.path(), None);
        assert_eq!(settings.truecolor, None);
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}
