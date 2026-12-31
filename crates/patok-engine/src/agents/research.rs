//! The research agents: the per-task research agent that investigates a
//! task before it is planned (T68.1), and the two queue-creation runs
//! (T69.1), the Research agent's second duty of creating the project's
//! initial task queue.

use patok_core::event::{AgentEvent, AgentRole};
use patok_core::task::Task;
use patok_providers::{RESEARCH_TOOLS, Tool};

use super::{Agent, FanoutMode, SPEC_FILE, append_guidelines, captured_text, proposals_block};
use crate::TASK_FILE;

/// Appended to the CLI's own system prompt for per-task research sessions (T68.1).
const RESEARCH_SYSTEM: &str = "You are the Research agent in an autonomous build loop. \
You investigate a task before it is planned: you may read files, search the project and run \
read-only shell commands, but you must not edit any project files. \
Return your research report as your final message, opening with the investigation questions \
you pursued and then the answers to them.";

/// Appended to the CLI's own system prompt for queue-creation research proposer sessions.
const RESEARCH_QUEUE_PROPOSER_SYSTEM: &str = "You are one of several Research queue-creation proposing agents in an autonomous build loop. \
Your role is to investigate the project and return your proposals for the initial task queue. \
You may read files, search the project and use web tools, but you must not edit or write any file, including TASKS.md. \
Return your proposed task lines and research report as your final message. \
An orchestrator will review all proposals and decide what gets appended.";

/// Tools available to research queue proposers (no Write or Bash).
const RESEARCH_QUEUE_PROPOSER_TOOLS: &[Tool] = &[
    Tool::Read,
    Tool::Glob,
    Tool::Grep,
    Tool::WebFetch,
    Tool::WebSearch,
];

/// Appended to the CLI's own system prompt for per-task research proposer sessions.
const RESEARCH_PROPOSER_SYSTEM: &str = "You are one of several Research proposing agents in an autonomous build loop. \
You investigate a task before it is planned and return your research report as a proposal. \
You may read files, search the project and use web tools, but you must not edit or write any file. \
Do not edit or write any file, including TASKS.md. Return your research report as your final message, opening with the investigation questions you pursued and then the answers to them. \
An orchestrator will review all proposals and decide on the final report.";

/// Tools available to per-task research proposers (no Write, Bash, or Shell).
const RESEARCH_PROPOSER_TOOLS: &[Tool] = &[
    Tool::Read,
    Tool::Glob,
    Tool::Grep,
    Tool::WebFetch,
    Tool::WebSearch,
];

/// The solo question rule (item 1 of the report rules): 3 to 5 questions about
/// what the codebase does, not how to implement.
const QUESTION_RULE_SOLO: &str = "1. Open with a numbered list of 3 to 5 investigation questions you pursued -- \
questions about what the codebase currently does (existing conventions, the files and modules \
the task touches, test and build conventions), not about how to implement the task, and each \
answerable from this project alone.";

/// The shared tail of the report rules (items 2, 3 and the closing line):
/// answers with citations, additional findings, and the closing instruction.
const REPORT_TAIL: &str = "2. Answer every question with what exists today, citing the file paths and lines your \
answer rests on. Answer \"not found\" when the project has nothing to show; never speculate.\n\
3. End with a brief additional-findings section: anything worth knowing that no \
question captured.\n\n\
Report what exists, not what should exist. The report is your final message.";

/// The solo report rules: the solo question rule plus the shared tail.
/// Byte-identical to the pre-split `REPORT_RULES`.
fn report_rules_solo() -> String {
    format!("{QUESTION_RULE_SOLO}\n{REPORT_TAIL}")
}

/// The group question rule (item 1 for a group research prompt, SPEC section
/// 10): at least one question per task and at least `min_questions` in total,
/// every task investigated, and every question, answer and additional finding
/// labelled with the task ID(s) it applies to or `shared:`.
fn question_rule_group(min_questions: usize) -> String {
    format!(
        "1. Open with a numbered list of investigation questions you pursued -- at least one per \
task and at least {min_questions} in total. Questions are about what the codebase currently \
does (existing conventions, the files and modules the tasks touch, test and build \
conventions), not about how to implement the tasks, and each answerable from this project \
alone. Investigate every task listed above. Start every question, every answer and every \
additional finding with the task ID(s) it applies to, or with \"shared:\" when it applies to \
the whole group."
    )
}

pub(crate) fn research(task: &Task) -> String {
    format!(
        "Investigate the task below and return a research report for the planner who will plan it.\n\n\
         Task {id}: {description}\n\n\
         The full task list is in {TASK_FILE} for context; treat it as read-only.\n\n\
         Your report, returned as your final message:\n\n{rules}",
        id = task.id,
        description = task.description,
        rules = report_rules_solo(),
    )
}

/// The group research prompt: one report covering all pending tasks of the group.
/// Per SPEC section 10, the report labels findings by task ID (or `shared:`)
/// and investigates every task: at least one question per task and at least
/// `max(3, tasks.len())` in total.
pub(crate) fn group_research(tasks: &[Task]) -> String {
    let task_lines: String = tasks
        .iter()
        .map(|t| format!("{}: {}", t.id, t.description))
        .collect::<Vec<_>>()
        .join("\n");
    let min_questions = 3usize.max(tasks.len());
    let rules = format!("{}\n{}", question_rule_group(min_questions), REPORT_TAIL);
    format!(
        "Investigate the group of tasks below and return a research report for the planner.\n\n\
         Tasks:\n\
         {task_lines}\n\n\
         The full task list is in {TASK_FILE} for context; treat it as read-only.\n\n\
         Your report, returned as your final message, covers all tasks of the group at once,\n         for planners who will take them one at a time.\n\n{rules}",
        task_lines = task_lines,
        rules = rules,
    )
}

/// Appended to the CLI's own system prompt for the research queue-creation runs (T69.1):
/// the Research agent's second duty, creating the project's initial task queue.
const RESEARCH_QUEUE_SYSTEM: &str = "You are the Research agent in an autonomous build loop. \
Your two duties are investigating a task before it is planned and creating the project's \
initial task queue. In this run you investigate the project and create the queue: \
you may read files, search the project and run read-only shell commands, and you may \
only append new task lines at the end of the task list. \
Never modify, reorder, check off or delete existing tasks or any other existing text: \
only append new lines at the end of the task list. \
Return your research report as your final message, opening with the investigation \
questions you pursued and then the answers to them.";

/// The two queue-creation prompts' guidelines: the same rules plus the
/// honesty bullet and the research-report closing line.
fn queue_guidelines() -> String {
    append_guidelines(
        "work",
        Some("If you find nothing credible to add, add no task and say so."),
        "Finish with your research report as your final message, opening with the investigation questions you pursued and then the answers to them.",
    )
}

/// The shell's main-screen Enter in the NeedsQueue scenario (T5.5, T69.1):
/// the Research agent reads the
/// spec and creates the project's initial task queue.
fn research_queue_bootstrap() -> String {
    format!(
        "Investigate the project and create its initial task queue, appending the tasks to {TASK_FILE}.\n\n\
         Steps:\n\
         1. If {SPEC_FILE} exists in the project root, read it first: it is the plan, and the tasks you create implement what it describes.\n\
         2. Read the last 20 lines of {TASK_FILE} to find the highest task number in use, so you can pick the next number.\n\
         3. Investigate the project: detect the tech stack, read the source and note how the spec's work splits into independently verifiable tasks.\n\
         4. Append the new task lines at the end of {TASK_FILE}. Do not change anything above them.\n\n\
         Guidelines:\n\n{guidelines}",
        guidelines = queue_guidelines(),
    )
}

/// The `AddTasksScan` kind (T69.1; the shell no longer sends it since T5.5
/// dropped the add dialog's QueueComplete empty submit, but it stays part of
/// the protocol): the Research agent scans
/// for gaps and worthwhile follow-up work and appends it as tasks.
fn research_queue_scan() -> String {
    format!(
        "Investigate the project for gaps and worthwhile follow-up work, and append it as tasks to {TASK_FILE}.\n\n\
         Steps:\n\
         1. If {SPEC_FILE} exists in the project root, read it for context.\n\
         2. Read the last 20 lines of {TASK_FILE} to find the highest task number in use, so you can pick the next number.\n\
         3. Investigate the project for genuinely worthwhile follow-up work: bugs, missing pieces and rough edges left by the build work, not padding or nice-to-haves.\n\
         4. Append the new task lines at the end of {TASK_FILE}. Do not change anything above them.\n\n\
         Guidelines:\n\n{guidelines}",
        guidelines = queue_guidelines(),
    )
}

/// The per-task research agent: its session's final message is the research
/// report the planner receives as prior art (T68.1). The empty-report
/// warning stays in the stage, so this agent's own gate is trivial
/// acceptance.
#[derive(Clone)]
pub(crate) struct ResearchAgent {
    tasks: Vec<Task>,
    mode: FanoutMode,
}

impl ResearchAgent {
    pub(crate) fn new(task: &Task) -> Self {
        Self {
            tasks: vec![task.clone()],
            mode: FanoutMode::Solo,
        }
    }

    /// Creates a research agent for a group of tasks. The agent investigates
    /// all tasks together and produces one report covering all of them.
    pub(crate) fn group(tasks: Vec<Task>) -> Self {
        Self {
            tasks,
            mode: FanoutMode::Solo,
        }
    }

    /// Creates a research agent in proposer mode.
    pub(crate) fn proposing(self) -> Self {
        Self {
            tasks: self.tasks,
            mode: FanoutMode::Proposer,
        }
    }

    /// Creates a research agent in orchestrator mode with the given proposals.
    pub(crate) fn orchestrating(mut self, proposals: &[(u32, String)]) -> Self {
        self.mode = FanoutMode::Orchestrator(proposals_block(proposals));
        self
    }

    /// Returns a clone of this agent with Solo mode (for reuse in retry).
    pub(crate) fn clone_or_rebuild(&self) -> Self {
        Self {
            tasks: self.tasks.clone(),
            mode: FanoutMode::Solo,
        }
    }
}

impl Agent for ResearchAgent {
    type Session = String;

    fn role(&self) -> AgentRole {
        AgentRole::Research
    }

    fn system_prompt(&self) -> &'static str {
        match &self.mode {
            FanoutMode::Solo => RESEARCH_SYSTEM,
            FanoutMode::Proposer => RESEARCH_PROPOSER_SYSTEM,
            FanoutMode::Orchestrator(_) => RESEARCH_SYSTEM,
        }
    }

    fn user_prompt(&self) -> String {
        let base = if self.tasks.len() == 1 {
            research(&self.tasks[0])
        } else {
            group_research(&self.tasks)
        };
        match &self.mode {
            FanoutMode::Solo => base,
            FanoutMode::Proposer => {
                // Proposer mode: modify prompt to say not to edit files
                format!(
                    "{}\n\nDo not edit or write any file. Return your research report as your final message.",
                    base
                )
            }
            FanoutMode::Orchestrator(proposals) => {
                format!(
                    "{}\n\n{}\n\nMultiple agents have worked independently on this assignment. You are the orchestrator. Your final answer alone will take effect.",
                    base, proposals
                )
            }
        }
    }

    fn label(&self) -> String {
        "research".into()
    }

    fn tools(&self) -> &'static [Tool] {
        match &self.mode {
            FanoutMode::Proposer => RESEARCH_PROPOSER_TOOLS,
            _ => RESEARCH_TOOLS,
        }
    }

    fn read_only(&self) -> bool {
        matches!(self.mode, FanoutMode::Proposer)
    }

    fn validate(&self, events: &[AgentEvent]) -> Result<Self::Session, String> {
        Ok(captured_text(events))
    }
}

/// One of the two queue-creation runs (T69.1): the Research agent investigates
/// the project and appends the resulting tasks. The appended tasks pass the
/// file-based append validation engine-side; the session's own payload is the
/// research report saved on a pass.
/// The research queue agent's mode: Solo, Proposer or Orchestrator.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ResearchQueueMode {
    /// Single agent mode - byte-identical to today's behavior.
    Solo(bool), // true for bootstrap, false for scan
    /// Proposer mode - read-only, returns proposals as final message.
    Proposer(bool), // true for bootstrap, false for scan
    /// Orchestrator mode - receives proposals from multiple agents and makes final decision.
    Orchestrator(bool, String), // bootstrap flag, proposals block
}

pub(crate) struct ResearchQueueAgent {
    mode: ResearchQueueMode,
}

impl ResearchQueueAgent {
    /// The NeedsQueue bootstrap run (the shell's main-screen Enter, T5.5).
    pub(crate) fn bootstrap() -> Self {
        Self {
            mode: ResearchQueueMode::Solo(true),
        }
    }

    /// The QueueComplete scenario's queue-creation run.
    pub(crate) fn scan() -> Self {
        Self {
            mode: ResearchQueueMode::Solo(false),
        }
    }

    /// Creates a research queue agent in proposer mode.
    pub(crate) fn proposing(bootstrap: bool) -> Self {
        Self {
            mode: ResearchQueueMode::Proposer(bootstrap),
        }
    }

    /// Creates a research queue agent in orchestrator mode with the given proposals.
    pub(crate) fn orchestrating(bootstrap: bool, proposals: &[(u32, String)]) -> Self {
        Self {
            mode: ResearchQueueMode::Orchestrator(bootstrap, proposals_block(proposals)),
        }
    }
}

impl Agent for ResearchQueueAgent {
    type Session = String;

    fn role(&self) -> AgentRole {
        AgentRole::Research
    }

    fn system_prompt(&self) -> &'static str {
        match &self.mode {
            ResearchQueueMode::Solo(_) => RESEARCH_QUEUE_SYSTEM,
            ResearchQueueMode::Proposer(_) => RESEARCH_QUEUE_PROPOSER_SYSTEM,
            ResearchQueueMode::Orchestrator(_, _) => RESEARCH_QUEUE_SYSTEM,
        }
    }

    fn user_prompt(&self) -> String {
        match &self.mode {
            ResearchQueueMode::Solo(bootstrap) | ResearchQueueMode::Proposer(bootstrap) => {
                if *bootstrap {
                    research_queue_bootstrap()
                } else {
                    research_queue_scan()
                }
            }
            ResearchQueueMode::Orchestrator(bootstrap, proposals) => {
                let base_prompt = if *bootstrap {
                    research_queue_bootstrap()
                } else {
                    research_queue_scan()
                };
                format!(
                    "{}\n\n{}\n\nThe proposers' lines are not in {TASK_FILE} and their numbers are placeholders. Verify the proposals, merge duplicates, drop weak ones, number the tasks by the guidelines above and append them yourself. Only what you append takes effect.",
                    base_prompt, proposals
                )
            }
        }
    }

    fn label(&self) -> String {
        "research".into()
    }

    fn tools(&self) -> &'static [Tool] {
        match &self.mode {
            ResearchQueueMode::Proposer(_) => RESEARCH_QUEUE_PROPOSER_TOOLS,
            _ => RESEARCH_TOOLS,
        }
    }

    fn read_only(&self) -> bool {
        matches!(self.mode, ResearchQueueMode::Proposer(_))
    }

    fn validate(&self, events: &[AgentEvent]) -> Result<Self::Session, String> {
        Ok(captured_text(events))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::test_task;

    #[test]
    fn the_research_system_prompt_states_the_stage_rules() {
        assert!(RESEARCH_SYSTEM.contains("You are the Research agent"));
        // It investigates before the task is planned.
        assert!(RESEARCH_SYSTEM.contains("before it is planned"));
        // It may read, search and run read-only shell commands...
        assert!(RESEARCH_SYSTEM.contains("read files"));
        assert!(RESEARCH_SYSTEM.contains("search the project"));
        assert!(RESEARCH_SYSTEM.contains("read-only shell commands"));
        // ...but must not edit any project files.
        assert!(RESEARCH_SYSTEM.contains("must not edit any project files"));
        // The report is the final message, questions first then answers.
        assert!(RESEARCH_SYSTEM.contains("final message"));
        assert!(RESEARCH_SYSTEM.contains("investigation questions"));
        assert!(RESEARCH_SYSTEM.contains("then the answers"));
    }

    #[test]
    fn the_research_prompt_carries_the_task_and_the_report_rules() {
        let p = research(&test_task());
        assert!(p.contains("Task T8.1: Add the per-task plan stage"));
        assert!(p.contains(TASK_FILE));
        assert!(p.contains("treat it as read-only"));
        assert!(p.contains("3 to 5 investigation questions"));
        assert!(p.contains("what the codebase currently does"));
        assert!(p.contains("The report is your final message"));
        // The format rules are real newlines, not literal escape sequences.
        assert!(!p.contains("\\n"));
    }

    #[test]
    fn the_research_queue_system_prompt_states_the_two_duties_and_the_rules() {
        assert!(RESEARCH_QUEUE_SYSTEM.contains("You are the Research agent"));
        // The two duties: investigating a task, and creating the initial queue.
        assert!(RESEARCH_QUEUE_SYSTEM.contains("investigating a task before it is planned"));
        assert!(RESEARCH_QUEUE_SYSTEM.contains("creating the project's initial task queue"));
        // It may read, search and run read-only shell commands...
        assert!(RESEARCH_QUEUE_SYSTEM.contains("read files"));
        assert!(RESEARCH_QUEUE_SYSTEM.contains("search the project"));
        assert!(RESEARCH_QUEUE_SYSTEM.contains("read-only shell commands"));
        // ...but may only append new task lines, never modify existing text.
        assert!(RESEARCH_QUEUE_SYSTEM.contains("only append new task lines"));
        assert!(RESEARCH_QUEUE_SYSTEM.contains("Never modify, reorder, check off or delete"));
        // The report is the final message, questions first then answers.
        assert!(RESEARCH_QUEUE_SYSTEM.contains("final message"));
        assert!(RESEARCH_QUEUE_SYSTEM.contains("investigation questions"));
        assert!(RESEARCH_QUEUE_SYSTEM.contains("then the answers"));
    }

    #[test]
    fn the_queue_creation_prompts_carry_the_format_rules() {
        for p in [research_queue_bootstrap(), research_queue_scan()] {
            assert!(p.contains(TASK_FILE) && p.contains(SPEC_FILE));
            assert!(p.contains("last 20 lines"));
            assert!(p.contains("- [ ] T<N>.1: <description>"));
            assert!(p.contains("no markdown"));
            assert!(p.contains("Do not modify existing tasks"));
            assert!(p.contains("research report as your final message"));
            // The format rules are real newlines, not literal escape sequences.
            assert!(!p.contains("\\n"));
        }
        // Each prompt names its own run.
        assert!(research_queue_bootstrap().contains("initial task queue"));
        assert!(research_queue_scan().contains("gaps and worthwhile follow-up work"));
    }

    /// T1.1: the planner's own ID rule leaves the queue-creation guidelines
    /// byte-identical.
    #[test]
    fn queue_guidelines_are_unchanged() {
        let expected = "- Prefer fewer, larger tasks. Each task should deliver working software that a builder can implement and verify in one session, not scaffolding, stubs or documentation. Only split the work when the parts are truly independent.\n\
- Do not modify existing tasks, their text, their order or their checkbox state.\n\
- Each task is a single line in exactly this format: `- [ ] T<N>.1: <description>`, where <N> is the next unused number after the highest task group number in the task list, counting T, R and D tasks alike (for example `- [ ] T4.1: Add ...`). Use a new number for each task you append, always with the `.1` suffix, and always the `T` prefix, never an `H` or `D` prefix.\n\
- Write the description as plain text on one line: no markdown, no backticks, no bold or italics, no links, no nested lists and no line breaks inside a task line.\n\
- Make the description specific enough to implement without further questions: what to build, where it plugs in, and how to tell it works.\n\
- If you find nothing credible to add, add no task and say so.\n\
\n\
Finish with your research report as your final message, opening with the investigation questions you pursued and then the answers to them.";
        assert_eq!(queue_guidelines(), expected);
        for p in [research_queue_bootstrap(), research_queue_scan()] {
            assert!(p.contains(&queue_guidelines()));
            assert!(!p.contains("<M+1>"));
        }
    }

    #[test]
    fn the_group_research_prompt_lists_all_tasks_and_asks_for_one_report() {
        let tasks = vec![
            Task {
                id: "T1.1".into(),
                origin: Some('T'),
                description: "first description".into(),
                done: false,
                line: 1,
                raw: "- [ ] T1.1: first description".into(),
            },
            Task {
                id: "T1.2".into(),
                origin: Some('T'),
                description: "second description".into(),
                done: false,
                line: 2,
                raw: "- [ ] T1.2: second description".into(),
            },
        ];
        let p = group_research(&tasks);
        assert!(p.contains("Tasks:"));
        assert!(p.contains("T1.1: first description"));
        assert!(p.contains("T1.2: second description"));
        assert!(p.contains("covers all tasks of the group at once"));
        assert!(p.contains("for planners who will take them one at a time"));
        // SPEC section 10: at least one question per task, at least 3 total
        // (max(3, 2) = 3), every task investigated, findings labelled by ID.
        assert!(p.contains("at least one per task"));
        assert!(p.contains("at least 3 in total"));
        assert!(p.contains("Investigate every task"));
        assert!(p.contains("task ID(s) it applies to"));
        assert!(p.contains("\"shared:\""));
        // Keeps the "what the codebase does, not how to implement" wording.
        assert!(p.contains("what the codebase currently does"));
        assert!(p.contains("not about how to implement"));
        // Must not say "3 to 5" (that is the solo rule).
        assert!(!p.contains("3 to 5"));
        // The shared tail is still present.
        assert!(p.contains("citing the file paths and lines"));
        assert!(p.contains("additional-findings section"));
        assert!(!p.contains("\\n"));
        // Ensure no doubled T prefix
        assert!(!p.contains("TT1.1"));
        assert!(!p.contains("TT1.2"));
    }

    #[test]
    fn the_group_research_prompt_scales_the_question_minimum_with_task_count() {
        // Four tasks: at least max(3, 4) = 4 questions in total.
        let tasks: Vec<Task> = (1..=4)
            .map(|i| Task {
                id: format!("T1.{i}"),
                origin: Some('T'),
                description: format!("description {i}"),
                done: false,
                line: i,
                raw: format!("- [ ] T1.{i}: description {i}"),
            })
            .collect();
        let p = group_research(&tasks);
        assert!(p.contains("at least one per task"));
        assert!(p.contains("at least 4 in total"));
        assert!(!p.contains("3 to 5"));
        // Two tasks: at least max(3, 2) = 3 questions in total.
        let two_tasks: Vec<Task> = tasks.into_iter().take(2).collect();
        let p2 = group_research(&two_tasks);
        assert!(p2.contains("at least 3 in total"));
        assert!(!p2.contains("at least 4 in total"));
        // The solo prompt still says "3 to 5".
        let solo = research(&test_task());
        assert!(solo.contains("3 to 5 investigation questions"));
    }

    #[test]
    fn report_rules_are_shared() {
        // The solo rules keep the "3 to 5" question rule and the shared tail.
        let solo = report_rules_solo();
        assert!(solo.contains("3 to 5 investigation questions"));
        assert!(solo.contains("citing the file paths and lines"));
        assert!(solo.contains("additional-findings section"));
        // The shared tail is byte-identical between solo and group prompts.
        assert!(solo.contains(REPORT_TAIL));
        let group = format!("{}\n{}", question_rule_group(3), REPORT_TAIL);
        assert!(group.contains(REPORT_TAIL));
        // The solo prompt is byte-identical to the pre-split REPORT_RULES.
        let expected_solo = "1. Open with a numbered list of 3 to 5 investigation questions you pursued -- \
questions about what the codebase currently does (existing conventions, the files and modules \
the task touches, test and build conventions), not about how to implement the task, and each \
answerable from this project alone.\n\
2. Answer every question with what exists today, citing the file paths and lines your \
answer rests on. Answer \"not found\" when the project has nothing to show; never speculate.\n\
3. End with a brief additional-findings section: anything worth knowing that no \
question captured.\n\n\
Report what exists, not what should exist. The report is your final message.";
        assert_eq!(solo, expected_solo);
    }

    #[test]
    fn the_research_proposer_system_prompt_states_read_only() {
        // Proposer must not promise shell commands and must say to edit or write no files
        assert!(RESEARCH_PROPOSER_SYSTEM.contains("must not edit or write any file"));
        assert!(RESEARCH_PROPOSER_SYSTEM.contains("including TASKS.md"));
        assert!(
            RESEARCH_PROPOSER_SYSTEM.contains("Return your research report as your final message")
        );
        assert!(RESEARCH_PROPOSER_SYSTEM.contains("An orchestrator will review all proposals"));
    }

    #[test]
    fn the_research_proposer_tools_exclude_write_and_bash() {
        use patok_providers::Tool;
        // RESEARCH_PROPOSER_TOOLS should not include Write or Bash
        assert!(!RESEARCH_PROPOSER_TOOLS.contains(&Tool::Write));
        assert!(!RESEARCH_PROPOSER_TOOLS.contains(&Tool::Bash));
        // But should include read-only tools
        assert!(RESEARCH_PROPOSER_TOOLS.contains(&Tool::Read));
        assert!(RESEARCH_PROPOSER_TOOLS.contains(&Tool::Glob));
        assert!(RESEARCH_PROPOSER_TOOLS.contains(&Tool::Grep));
        assert!(RESEARCH_PROPOSER_TOOLS.contains(&Tool::WebFetch));
        assert!(RESEARCH_PROPOSER_TOOLS.contains(&Tool::WebSearch));
    }

    #[test]
    fn research_agent_proposing_mode_is_read_only() {
        let task = test_task();
        let agent = ResearchAgent::new(&task).proposing();
        assert!(agent.read_only());
        assert_eq!(agent.tools(), RESEARCH_PROPOSER_TOOLS);
    }

    #[test]
    fn research_agent_orchestrating_mode_carries_proposals() {
        let task = test_task();
        let proposals = vec![
            (1, "First proposal".to_string()),
            (2, "Second proposal".to_string()),
        ];
        let agent = ResearchAgent::new(&task).orchestrating(&proposals);
        let prompt = agent.user_prompt();
        assert!(prompt.contains("--- Agent 1 ---"));
        assert!(prompt.contains("First proposal"));
        assert!(prompt.contains("--- Agent 2 ---"));
        assert!(prompt.contains("Second proposal"));
        assert!(prompt.contains("Multiple agents have worked independently"));
        assert!(prompt.contains("Your final answer alone will take effect"));
    }

    #[test]
    fn research_agent_solo_mode_is_not_read_only() {
        let task = test_task();
        let agent = ResearchAgent::new(&task);
        assert!(!agent.read_only());
    }
}
