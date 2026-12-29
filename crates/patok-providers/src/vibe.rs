//! The Mistral provider: drives the `vibe` CLI in programmatic mode and normalises its
//! newline-delimited JSON stream (`--output streaming`). A configured model is passed as
//! `--model <name>`; discovery provokes the unknown-model error and reads the `Available:`
//! list from it, because the CLI has no list command.

use async_trait::async_trait;
use patok_core::event::{AgentEvent, preview};
use serde_json::Value;

use crate::catalog::VIBE;
use crate::cli::{self, CliSpec};
use crate::process::{self, Parsed, ProcessSpec};
use crate::{
    DiscoveredModel, Provider, ProviderError, ProviderInfo, SessionRequest, SessionResult, Tool,
};

pub struct Vibe;

impl Vibe {
    /// The availability check against an explicit `PATH` value.
    pub fn check_available_in(path: Option<&std::ffi::OsStr>) -> Result<(), ProviderError> {
        cli::check_available_in(VIBE.binary, path)
    }
}

impl CliSpec for Vibe {
    const INFO: &'static ProviderInfo = &VIBE;
    type Parser = StreamParser;
    fn build_args(request: &SessionRequest) -> Vec<String> {
        build_args(request)
    }
}

#[async_trait]
impl Provider for Vibe {
    fn slug(&self) -> &'static str {
        VIBE.slug
    }

    fn supports_model_selection(&self) -> bool {
        VIBE.supports_model_selection
    }

    fn check_available(&self) -> Result<(), ProviderError> {
        cli::check_available::<Vibe>()
    }

    async fn run_session(&self, request: SessionRequest) -> Result<SessionResult, ProviderError> {
        cli::run_session::<Vibe>(request).await
    }

    async fn discover_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        discover_with(discovery_spec()).await
    }

    async fn harness_version(&self) -> Result<String, ProviderError> {
        cli::harness_version_with(cli::version_spec(&VIBE), VIBE.slug).await
    }
}

/// Vibe has no system-prompt flag and takes the prompt as the `-p` argument, so the system
/// prompt is prepended to it.
fn build_args(request: &SessionRequest) -> Vec<String> {
    let prompt = cli::prepend_system_prompt(request);
    let mut args: Vec<String> = vec![
        "-p".into(),
        prompt,
        "--output".into(),
        "streaming".into(),
        "--trust".into(),
        // No human answers approval prompts; the tool allowlist is the safety boundary.
        "--auto-approve".into(),
    ];
    if let Some(model) = request.model.as_deref().filter(|m| !m.is_empty()) {
        args.extend(["--model".into(), model.into()]);
    }
    // With `-p`, `--enabled-tools` disables every tool not listed.
    for tool in vibe_tools(&request.allowed_tools) {
        args.extend(["--enabled-tools".into(), tool.into()]);
    }
    args
}

/// The sentinel model name discovery passes to provoke the unknown-model error.
const UNKNOWN_MODEL: &str = "patok-nonexistent-model";

/// The discovery invocation (SPEC section 9): an unknown model makes the CLI print its
/// model list on stderr and exit 1. Vibe has no list command, so its error message is the
/// only way to ask it for its models; the internal `~/.vibe/model_catalog_cache.json` is
/// not used because it lists models that `--model` rejects.
fn discovery_spec() -> ProcessSpec {
    ProcessSpec {
        program: VIBE.binary.into(),
        args: vec![
            "-p".into(),
            "hi".into(),
            "--model".into(),
            UNKNOWN_MODEL.into(),
            "--max-turns".into(),
            "1".into(),
            "--trust".into(),
        ],
        env: vec![],
        stdin: String::new(),
    }
}

/// Runs `spec` as the discovery process; tests substitute the spec to mock the spawn.
async fn discover_with(spec: ProcessSpec) -> Result<Vec<DiscoveredModel>, ProviderError> {
    // A fresh empty private directory, not the shared temp dir: with `--trust` the CLI
    // would load config another user planted in a shared directory.
    let dir = tempfile::tempdir().map_err(|source| ProviderError::Discovery {
        provider: VIBE.slug.into(),
        reason: format!("cannot create a discovery directory: {source}"),
    })?;
    let (code, stderr) = process::exit_and_stderr(&spec, dir.path()).await?;
    parse_discovery(code, &stderr).ok_or_else(|| ProviderError::Discovery {
        provider: VIBE.slug.into(),
        reason: "the harness did not report its models".into(),
    })
}

/// The model list from the unknown-model error, when the outcome is the one discovery
/// expects: exit code 1 and a stderr line `Error: Unknown model: <name>. Available: a, b,
/// c` (lines before it are allowed). Every other outcome, an empty list included, is
/// `None` and becomes a discovery failure.
fn parse_discovery(code: Option<i32>, stderr: &[String]) -> Option<Vec<DiscoveredModel>> {
    if code != Some(1) {
        return None;
    }
    let list = stderr.iter().find_map(|line| {
        let rest = line.trim().strip_prefix("Error: Unknown model: ")?;
        rest.split_once(". Available: ").map(|(_, list)| list)
    })?;
    let mut models: Vec<DiscoveredModel> = vec![];
    for name in list.split(',') {
        let name = name.trim();
        if name.is_empty() || models.iter().any(|m| m.id == name) {
            continue;
        }
        models.push(DiscoveredModel {
            id: name.into(),
            display_name: None,
            listed: true,
        });
    }
    (!models.is_empty()).then_some(models)
}

/// Maps role allowlist tools to Vibe's built-in tool names.
fn vibe_tools(allowed: &[Tool]) -> Vec<&'static str> {
    cli::map_tools(allowed, |tool| match tool {
        Tool::Bash => &["bash"],
        Tool::Edit => &["edit", "search_replace"],
        Tool::Write => &["write_file"],
        Tool::Read => &["read_file"],
        Tool::Glob | Tool::Grep => &["grep"],
        Tool::WebFetch => &["web_fetch"],
        Tool::WebSearch => &["web_search"],
        // NotebookEdit has no Vibe equivalent.
        Tool::NotebookEdit => &[],
    })
}

/// Translates Vibe's streaming JSON entries into normalised events.
#[derive(Default)]
pub struct StreamParser;

crate::cli::forward_line_parser!(StreamParser);

impl StreamParser {
    pub fn parse(&mut self, line: &str) -> Parsed {
        cli::parse_line(line, events_for)
    }
}

fn events_for(value: &Value) -> Vec<AgentEvent> {
    match value["type"].as_str().unwrap_or_default() {
        "message" if value["role"] == "assistant" => {
            let text = content_text(&value["content"]);
            if text.is_empty() {
                vec![]
            } else {
                vec![AgentEvent::Text { text }]
            }
        }
        "effect" => effect(value),
        "error" => vec![AgentEvent::Stderr {
            text: cli::first_non_empty(value, &["message", "error", "text"])
                .unwrap_or("unknown error")
                .to_string(),
        }],
        // The agent's reasoning, normalised into the same thinking event the Claude
        // provider emits.
        "reasoning" => {
            let text = value["text"].as_str().unwrap_or_default();
            if text.is_empty() {
                vec![]
            } else {
                vec![AgentEvent::Thinking {
                    text: text.to_string(),
                }]
            }
        }
        // User echo and anything unknown are not shown.
        _ => vec![],
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// A tool call entry: the call itself plus, once settled, its result.
fn effect(value: &Value) -> Vec<AgentEvent> {
    let status = value["state"]["status"].as_str().unwrap_or("completed");
    if matches!(status, "pending" | "running" | "in_progress" | "streaming") {
        return vec![];
    }
    let name = value["detail"]["toolName"]
        .as_str()
        .or(value["title"].as_str())
        .unwrap_or("tool");
    let input = tool_preview(&value["detail"]["input"]);
    let state = &value["state"];
    let output = state["outputText"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| state["display"]["message"].as_str().map(str::to_string))
        .unwrap_or_default();
    let result = if status == "completed" {
        AgentEvent::ToolResult {
            output: preview(&output, cli::RESULT_PREVIEW),
        }
    } else {
        cli::failed_tool_stderr(name, status, &output)
    };
    vec![
        AgentEvent::ToolUse {
            name: name.to_string(),
            input,
        },
        result,
    ]
}

fn tool_preview(input: &Value) -> String {
    cli::preview_input(
        input,
        &[
            "filePath",
            "file_path",
            "path",
            "command",
            "pattern",
            "url",
            "query",
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn all_events(transcript: &str) -> Vec<AgentEvent> {
        let mut parser = StreamParser;
        transcript
            .lines()
            .flat_map(|line| parser.parse(line).events)
            .collect()
    }

    #[test]
    fn recorded_write_file_session_normalises() {
        let events = all_events(include_str!("../tests/fixtures/vibe-write-file.jsonl"));
        let [
            AgentEvent::Thinking { .. },
            AgentEvent::ToolUse { name, input },
            AgentEvent::ToolResult { .. },
            AgentEvent::Thinking { .. },
            AgentEvent::Text { text },
        ] = events.as_slice()
        else {
            panic!("unexpected events: {events:#?}");
        };
        assert_eq!(name, "write_file");
        assert!(input.ends_with("hello.txt"), "{input}");
        assert_eq!(text, "done");
    }

    #[test]
    fn failed_tool_becomes_stderr_and_successful_one_a_result() {
        let events = all_events(include_str!("../tests/fixtures/vibe-failed-tool.jsonl"));
        assert_eq!(
            events,
            [
                AgentEvent::Thinking {
                    text: "I will run ls.".into()
                },
                AgentEvent::ToolUse {
                    name: "bash".into(),
                    input: "ls /nope".into()
                },
                AgentEvent::Stderr {
                    text: "ls: cannot access '/nope': No such file or directory".into()
                },
                AgentEvent::ToolUse {
                    name: "grep".into(),
                    input: "fn main".into()
                },
                AgentEvent::ToolResult {
                    output: "src/main.rs:1:fn main() {}".into()
                },
                AgentEvent::Text {
                    text: "The directory does not exist.".into()
                },
            ]
        );
    }

    #[test]
    fn recorded_reasoning_normalises_to_the_same_markdown_thinking_event() {
        let events = all_events(include_str!("../tests/fixtures/vibe-thinking.jsonl"));
        assert_eq!(
            events,
            [
                // The user echo is not shown.
                AgentEvent::Thinking {
                    text: "## Plan\nRead the **task parser**, then:\n- parse the *task lines*\n- fix the `task.rs` fixture\n- run cargo test\nFinally:\n```rust\nlet tasks = parse(&text);\n```\n"
                        .into()
                },
                AgentEvent::Text {
                    text: "done".into()
                },
            ]
        );
    }

    #[test]
    fn non_json_error_and_unknown_lines() {
        let mut p = StreamParser;
        let plain = p.parse("Error: no API key");
        assert!(!plain.json);
        assert_eq!(
            plain.events,
            [AgentEvent::Stderr {
                text: "Error: no API key".into()
            }]
        );
        assert!(p.parse("").events.is_empty());
        let unknown = p.parse(r#"{"type":"mystery"}"#);
        assert!(unknown.json && unknown.events.is_empty());
        assert_eq!(
            p.parse(r#"{"type":"error","message":"boom"}"#).events,
            [AgentEvent::Stderr {
                text: "boom".into()
            }]
        );
        // A tool that is still running has not settled yet.
        assert!(
            p.parse(r#"{"type":"effect","title":"bash","state":{"status":"running"}}"#)
                .events
                .is_empty()
        );
    }

    #[test]
    fn args_map_role_tools_and_prepend_the_system_prompt() {
        let (mut request, _rx) =
            crate::test_util::request("do it", Some("sys"), crate::PLANNER_TOOLS);
        let args = build_args(&request);
        assert_eq!(args[..2], ["-p", "sys\n\ndo it"]);
        let tools: Vec<&str> = args
            .windows(2)
            .filter(|w| w[0] == "--enabled-tools")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(
            tools,
            ["read_file", "grep", "edit", "search_replace", "write_file"]
        );
        request.allowed_tools = crate::BUILDER_TOOLS.to_vec();
        let args = build_args(&request).join(" ");
        assert!(args.contains("--enabled-tools bash"));
        assert!(args.contains("--enabled-tools web_search"));
        assert!(!args.contains("Notebook"));
    }

    #[test]
    fn args_pass_the_model_only_when_one_is_configured() {
        let (mut request, _rx) = crate::test_util::request("do it", None, &[]);
        request.model = Some("mistral-small".into());
        let args = build_args(&request);
        let model = args.windows(2).find(|w| w[0] == "--model").unwrap();
        assert_eq!(model[1], "mistral-small");
        // An empty model or none passes no flag: the CLI picks its default.
        request.model = Some(String::new());
        assert!(!build_args(&request).contains(&"--model".to_string()));
        request.model = None;
        assert!(!build_args(&request).contains(&"--model".to_string()));
    }

    #[test]
    fn availability_check_uses_a_fake_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap();

        let missing = Vibe::check_available_in(Some(&path)).unwrap_err();
        assert!(matches!(&missing, ProviderError::CliNotFound { cli } if cli == "vibe"));
        assert!(missing.to_string().contains("`vibe`"), "{missing}");
        assert!(Vibe::check_available_in(None).is_err());

        let bin = dir.path().join("vibe");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        // Present but not executable still counts as missing.
        assert!(Vibe::check_available_in(Some(&path)).is_err());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Vibe::check_available_in(Some(&path)).unwrap();
    }

    fn fake_vibe(script: &'static str, output: &'static str) -> ProcessSpec {
        ProcessSpec {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![("OUTPUT", output)],
            ..discovery_spec()
        }
    }

    fn assert_discovery_failure(result: Result<Vec<DiscoveredModel>, ProviderError>) {
        match result {
            Err(ProviderError::Discovery { provider, .. }) => assert_eq!(provider, "vibe"),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn discovery_reads_the_models_from_the_unknown_model_error() {
        let spec = fake_vibe(
            r#"printf '%s\n' "$OUTPUT" >&2; exit 1"#,
            include_str!("../tests/fixtures/vibe-unknown-model.txt"),
        );
        let models = discover_with(spec).await.unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["mistral-large-mock", "mistral-small-mock", "codestral-mock"]
        );
        assert!(
            models.iter().all(|m| m.listed && m.display_name.is_none()),
            "{models:?}"
        );
    }

    #[tokio::test]
    async fn discovery_fails_without_the_expected_exit_code() {
        for script in [
            r#"printf '%s\n' "$OUTPUT" >&2; exit 0"#,
            r#"printf '%s\n' "$OUTPUT" >&2; exit 2"#,
        ] {
            let spec = fake_vibe(
                script,
                include_str!("../tests/fixtures/vibe-unknown-model.txt"),
            );
            assert_discovery_failure(discover_with(spec).await);
        }
    }

    #[tokio::test]
    async fn discovery_fails_when_the_list_is_on_stdout_only() {
        let spec = fake_vibe(
            r#"printf '%s\n' "$OUTPUT"; exit 1"#,
            include_str!("../tests/fixtures/vibe-unknown-model.txt"),
        );
        assert_discovery_failure(discover_with(spec).await);
    }

    #[tokio::test]
    async fn discovery_fails_without_the_list_line() {
        let spec = fake_vibe(r#"echo 'Error: something else' >&2; exit 1"#, "");
        assert_discovery_failure(discover_with(spec).await);
    }

    #[tokio::test]
    async fn discovery_fails_on_an_empty_available_list() {
        let spec = fake_vibe(
            r#"echo 'Error: Unknown model: x. Available: , ,' >&2; exit 1"#,
            "",
        );
        assert_discovery_failure(discover_with(spec).await);
    }

    #[tokio::test]
    async fn discovery_is_not_held_open_by_a_background_process() {
        // A grandchild that inherits stderr would keep the pipe open after the
        // CLI exits; killing the process group must close it.
        let spec = fake_vibe(
            r#"printf '%s\n' "$OUTPUT" >&2; sleep 30 & exit 1"#,
            include_str!("../tests/fixtures/vibe-unknown-model.txt"),
        );
        let models = tokio::time::timeout(std::time::Duration::from_secs(5), discover_with(spec))
            .await
            .expect("the process group was killed, not waited on")
            .unwrap();
        assert_eq!(models.len(), 3, "{models:?}");
    }

    #[tokio::test]
    async fn discovery_of_a_missing_cli_is_cli_not_found() {
        let spec = ProcessSpec {
            program: "patok-no-such-cli".into(),
            ..discovery_spec()
        };
        let err = discover_with(spec).await.unwrap_err();
        assert!(matches!(err, ProviderError::CliNotFound { .. }), "{err}");
    }

    #[test]
    fn the_discovery_spec_provokes_the_unknown_model_error() {
        let spec = discovery_spec();
        assert_eq!(spec.program, "vibe");
        assert_eq!(
            spec.args.join(" "),
            "-p hi --model patok-nonexistent-model --max-turns 1 --trust"
        );
        assert!(spec.stdin.is_empty());
        assert!(spec.env.is_empty());
    }

    #[tokio::test]
    async fn harness_version_reads_the_version_line() {
        let spec = ProcessSpec {
            program: "sh".into(),
            args: vec!["-c".into(), r#"echo "vibe 3.2.9""#.into()],
            env: vec![],
            stdin: String::new(),
        };
        let version = cli::harness_version_with(spec, VIBE.slug).await.unwrap();
        assert_eq!(version, "vibe 3.2.9");
    }
}
