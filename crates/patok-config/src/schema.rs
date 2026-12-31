//! JSON schema generation for the two config schemas (schemars). The generated schemas are
//! committed as `schemas/daemon.schema.json` and `schemas/tui.schema.json` at the repo
//! root; a unit test regenerates both and asserts they match, so they cannot drift.
//! Parsing stays manual (per-field fallback), so the schemas
//! are documentation only.

/// The daemon schema as pretty-printed JSON.
pub fn daemon_json_schema() -> String {
    use super::daemon::{DaemonSettings, PROFILE_KEYS};

    let mut schema: serde_json::Value = schemars::schema_for!(DaemonSettings).into();

    // Add the profiles property manually since it's not part of DaemonSettings
    // It's an object with additionalProperties that has the same properties as the profile keys

    // First, get the properties of the profile keys from the generated schema
    let mut profile_props = serde_json::Map::new();
    if let Some(serde_json::Value::Object(properties)) = schema.get("properties") {
        for key in PROFILE_KEYS {
            if let Some(prop) = properties.get(key).cloned() {
                profile_props.insert(key.to_string(), prop);
            }
        }
    }

    // Build the profiles property
    let profiles_schema = serde_json::json!({
        "type": "object",
        "description": "Named profiles that override the top-level settings. Each profile name maps to an object holding every role setting: the per-role model, provider and extra_agents, and the non-agent role settings (skip_research_for_simple, groupwise_research, plan_enabled, groupwise_plan, review_in_loop, skip_review_for_simple, review_confidence_threshold, groupwise_review, review_multipass_threshold, confidence_threshold, review_task_severity, review_fix_rounds, discovery_cooldown_secs, discovery_cooldown_cap_secs). Profile settings are merged with the top-level settings, with profile values taking precedence; an unset key falls back to the top-level value. The 'default' profile name is reserved and ignored.",
        "additionalProperties": {
            "type": "object",
            "properties": profile_props,
            "additionalProperties": false
        }
    });

    // Insert profiles property into the schema
    if let Some(props) = schema["properties"].as_object_mut() {
        props.insert("profiles".to_string(), profiles_schema);

        // Also add profile field
        if !props.contains_key("profile") {
            props.insert("profile".to_string(), serde_json::json!({
                "type": ["string", "null"],
                "description": "The active profile name. Unset, empty string or 'default' uses the default profile. A change applies at the next task start, or at the next group when a groupwise option is on."
            }));
        }
    }

    serde_json::to_string_pretty(&schema).expect("the daemon schema serializes")
}

/// The tui schema as pretty-printed JSON.
pub fn tui_json_schema() -> String {
    serde_json::to_string_pretty(&schemars::schema_for!(super::tui::TuiSettings))
        .expect("the tui schema serializes")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The committed schemas must match what schemars generates for the current
    /// settings structs, so they cannot drift.
    #[test]
    fn committed_schemas_are_fresh() {
        for (file, generated) in [
            ("daemon.schema.json", daemon_json_schema()),
            ("tui.schema.json", tui_json_schema()),
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../schemas")
                .join(file);
            let committed = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
            assert_eq!(
                committed,
                generated,
                "{} is stale; regenerate it from the config schemas",
                path.display()
            );
        }
    }

    /// The stages property, the `Stage` definition and the `StageId` definition stay
    /// in their committed shape: the id enumerates the five accepted spellings
    /// (including `implement`, the build stage's pre-enum spelling), derived from
    /// the same enum the parser reads, and the rename of the config struct cannot
    /// leak into the schema.
    #[test]
    fn the_stages_schema_stays_committed_byte_for_byte() {
        let json: serde_json::Value = serde_json::from_str(&daemon_json_schema()).unwrap();
        assert_eq!(
            json["properties"]["stages"],
            serde_json::json!({
                "type": "array",
                "items": { "$ref": "#/$defs/Stage" }
            })
        );
        assert_eq!(
            json["$defs"]["Stage"],
            serde_json::json!({
                "description": "One pipeline stage: id, label, enabled flag and an optional\nprompt override. A stage absent from the list is treated as disabled by the consumer;\norder is display-only.",
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "id": { "$ref": "#/$defs/StageId" },
                    "label": { "type": "string" },
                    "prompt": { "type": ["string", "null"] }
                },
                "required": ["id", "label", "enabled"]
            })
        );
        assert_eq!(
            json["$defs"]["StageId"],
            serde_json::json!({
                "description": "A stage id as written in a `[[daemon.stages]]` entry: the four pipeline\nstage spellings plus `implement`, the build stage's pre-enum spelling.",
                "type": "string",
                "enum": ["research", "plan", "build", "implement", "review"]
            })
        );
    }

    /// The provider name enumerates the canonical spelling and the alias, from the
    /// list the parser reads.
    #[test]
    fn the_provider_name_schema_lists_both_vibe_spellings() {
        let json: serde_json::Value = serde_json::from_str(&daemon_json_schema()).unwrap();
        assert_eq!(
            json["$defs"]["ProviderName"],
            serde_json::json!({
                "description": "A provider name as written in config files:\ntrimmed, case-insensitive, aliases accepted.",
                "type": "string",
                "enum": ["claude", "codex", "vibe", "mistral"]
            })
        );
    }

    #[test]
    fn schemas_parse_and_list_representative_properties() {
        for (schema, properties) in [
            (
                daemon_json_schema(),
                [
                    "builder_provider",
                    "builder_model",
                    "stages",
                    "agent_timeout_secs",
                    "history_dir",
                ]
                .as_slice(),
            ),
            (
                tui_json_schema(),
                [
                    "theme",
                    "truecolor",
                    "preview_wrap",
                    "agent_pane_split",
                    "update_channel",
                ]
                .as_slice(),
            ),
        ] {
            let json: serde_json::Value = serde_json::from_str(&schema).unwrap();
            for property in properties {
                assert!(
                    json["properties"][property].is_object(),
                    "{schema:?} lacks {property}"
                );
            }
        }
    }
}
