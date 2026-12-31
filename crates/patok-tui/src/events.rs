//! The event reducer (finding 19, the rest, in
//! docs/private/structure-review-followup.md): the one place engine events
//! fold into the shell -- the run state (the phase and run flags, the active
//! agent, provider and model, the task list) and the output pane's lines,
//! mapped by the shared [`event_lines`], plus the reducer's own focus and
//! session-timer helpers, split out of `app` so the state types and the
//! reducer each read as one thing. Pure: no I/O, so it is tested without a
//! terminal.

use patok_core::event::{AgentEvent, AgentSlot, EngineEvent, Phase, TaskOutcome};
use patok_core::output::{LineKind, LineOrigin, OutLine, event_lines};
use patok_core::settings::SettingValue;

use crate::app::{App, MainStream};
use crate::modal::Modal;
use crate::reader::follow_task;
use crate::view::FrameFocus;

impl App {
    /// The event reducer, wrapped (T20.3) so the focus reconcile runs after
    /// every event: an event that clears the message (the planning end)
    /// returns a focused message frame's focus.
    pub fn apply(&mut self, event: EngineEvent) {
        self.dispatch_event(event);
        self.settle_focus();
    }

    fn dispatch_event(&mut self, event: EngineEvent) {
        // The shared mapping owns the pane's lines; it reads only the pane's
        // open flag, captured here before the state match runs.
        let open = self.run.output.is_open();
        let out = event_lines(&event, open);
        // T29.1: the interactive shell's main stream keeps a member's own
        // output on its tab; headless keeps the labelled stream unchanged.
        let out = match self.main_stream {
            MainStream::Shell => out.for_main_stream(open),
            MainStream::Labelled => out,
        };

        // T31.1: the output line limit applies live to the main pane and every
        // tab pane, before this event's lines are folded in, so the change's
        // own notice lands under the new limit. The labelled stream keeps its
        // default scratch buffer.
        if let EngineEvent::ConfigChanged {
            field,
            value: SettingValue::Uint(limit),
            ..
        } = &event
            && field == "output_line_limit"
            && self.main_stream == MainStream::Shell
        {
            let limit = usize::try_from(*limit).unwrap_or(usize::MAX);
            self.run.output.set_limit(limit);
            if let Some(tabs) = self.run.tabs.as_mut() {
                tabs.set_line_limit(limit);
            }
        }

        // Update tabs before the existing match consumes the event. A scroll
        // position belongs to the pane it was made in (T29.1): it resets only
        // when the shown member pane changes, so tabs appearing or going
        // while the main stream is shown never move the view.
        fn shown_member(tabs: &Option<crate::tabs::AgentTabs>) -> Option<(u64, AgentSlot)> {
            tabs.as_ref()
                .and_then(|group| group.member_tab().map(|tab| (group.id, tab.slot)))
        }
        let before = shown_member(&self.run.tabs);
        crate::tabs::update_tabs(&mut self.run.tabs, &event, self.run.output.limit());
        if shown_member(&self.run.tabs) != before {
            self.scroll = 0;
        }

        match event {
            EngineEvent::PhaseChanged { phase } => {
                let was_idle = self.is_idle();
                if phase == Phase::Running {
                    self.run.new_tasks.clear();
                }
                self.run.phase = phase;
                // Leaving the idle state points the view at the run's output.
                self.sync_focus(was_idle);
                self.sync_session(was_idle);
            }
            EngineEvent::TaskStarted { id, .. } => {
                self.run.current_task = Some(id);
            }
            EngineEvent::Agent { event, .. } => {
                // Usage feeds the run state's readout, not the pane; every
                // other agent event is pure line mapping, applied below.
                if let AgentEvent::Usage(usage) = event
                    && !self.run.planning
                {
                    self.run.usage = Some(usage);
                }
            }
            // Replayed with the recent events, so a reattaching shell shows the right one.
            // The engine-recorded start anchors the running timer, so it and the
            // finished line derive from the same session timing (T42.1). The
            // engine announces the run's agent before the run's flag flips
            // (T24.1), so the anchor must not be gated on the busy
            // classification: `AgentChanged` lands while the shell still
            // classifies itself as idle, and the timer's visibility stays
            // handled by `session_elapsed`'s `is_idle` gate (T131.1). A
            // `started_ms` of 0 means unknown and is skipped.
            EngineEvent::AgentChanged { agent, started_ms } => {
                self.run.agent = agent;
                if started_ms > 0 {
                    let start = self.clock.anchored(started_ms);
                    self.clock.session_start = Some(start);
                    // Only the run's first agent anchors the overall timer.
                    self.clock.overall_start.get_or_insert(start);
                }
            }
            // The session's provider and model drive the output frame title
            // while it runs, so a reviewer on another provider (a `claude`
            // reviewer provider) is titled accordingly instead of silently
            // reusing the configured one (T81.1).
            EngineEvent::AgentStarted {
                provider, model, ..
            } => {
                self.run.provider = provider;
                self.run.model = model.unwrap_or_default();
            }
            // The frame title returns to the configured provider and model
            // (T81.1).
            EngineEvent::AgentFinished { .. } => {
                self.run.provider = self.run.config_provider.clone();
                self.run.model = self.run.config_model.clone();
            }
            // The running task (the pane's marker) is tracked by ID, so a replaced list keeps it.
            EngineEvent::TasksChanged { tasks } => {
                for task in &tasks {
                    if !self.run.tasks.iter().any(|t| t.id == task.id) {
                        self.run.new_tasks.push(task.id.clone());
                    }
                }
                // The open reader stays on its task while the list changes
                // underneath (SPEC section 13): follow it through edits,
                // moves and renumbering, and close it when the task was
                // removed.
                if self.modals.contains(Modal::Reader) {
                    match follow_task(&self.run.tasks, &tasks, self.reader.index) {
                        Some(index) => self.reader.index = index,
                        None => self.modals.pop(Modal::Reader),
                    }
                }
                self.run.tasks = tasks;
                // The cursor is an index: clamp it to the new list.
                let last = self.run.tasks.len().checked_sub(1);
                self.task_cursor = self.task_cursor.and_then(|c| last.map(|last| c.min(last)));
            }
            EngineEvent::PlanningChanged { planning } => {
                let was_idle = self.is_idle();
                // A status message set during the run (a busy refusal)
                // clears with it; the run's own outcome is the notice line
                // in the output pane, not the status bar (T29.1).
                if !planning && self.run.planning {
                    self.status = None;
                }
                self.run.planning = planning;
                self.sync_focus(was_idle);
                self.sync_session(was_idle);
            }
            EngineEvent::DiscoveryChanged { discovering } => {
                let was_idle = self.is_idle();
                self.run.discovering = discovering;
                self.sync_focus(was_idle);
                self.sync_session(was_idle);
            }
            // A pending soft stop started or ended on the engine (D22.1):
            // the shell shows or clears the pending message and the
            // soft-stop buttons, unless its own state already drives them.
            EngineEvent::SoftStopChanged { pending } => {
                self.soft_stop_changed(pending);
            }
            EngineEvent::TaskFinished { outcome, .. } => {
                self.run.current_task = None;
                if matches!(outcome, TaskOutcome::Done | TaskOutcome::Finished) {
                    self.run.completed += 1;
                }
            }
            // A daemon-schema field changed on the engine:
            // the readout the overlay renders from stays in sync, the routing fields
            // keep the display in sync, every other field's notice line came
            // from the shared mapping.
            EngineEvent::ConfigChanged { field, value, .. } => {
                self.settings.insert(field.clone(), value.clone());
                // The role keys feed the role sections' summary rows and the
                // open role dialog.
                if self.modals.contains(Modal::Overlay) {
                    self.overlay.sync_readout(&self.settings);
                }
                match field.as_str() {
                    "builder_provider" => {
                        self.run.config_provider = value.to_string();
                        self.run.provider = self.run.config_provider.clone();
                    }
                    "builder_model" => {
                        self.run.config_model = value.to_string();
                        self.run.model = self.run.config_model.clone();
                    }
                    _ => {}
                }
            }
            // The pipeline rail changed: the full state
            // replaces the previous one. Rendered by the pipeline rail of T50.1.
            EngineEvent::PipelineChanged { state } => self.pipeline = state,
            // One provider's discovery state replaces its previous state. The open
            // model picker reads `model_catalog` on every render and key, so this
            // insert alone updates it live; no overlay, draft or modal state is touched.
            EngineEvent::ModelCatalogChanged { catalog } => {
                self.model_catalog.insert(catalog.provider.clone(), catalog);
            }
            EngineEvent::OverridesChanged { overrides } => {
                self.set_overrides(crate::overlay::Schema::Daemon, overrides);
            }
            EngineEvent::ProfilesChanged { profiles, active } => {
                self.profiles = profiles;
                self.profile = active;
            }
            EngineEvent::Notice { .. } => {}
            // A member's outcome feeds the tab state (update_tabs), not the
            // run state or the pane (T29.1).
            EngineEvent::MemberFinished { .. } => {}
            // The waiting line is a main-stream status line the shared
            // mapping produces; it feeds no run state and no member tab
            // (T29.3).
            EngineEvent::AwaitingMembers { .. } => {}
        }
        // Use Pane::apply which handles per-slot buffering and labelling
        self.run.output.apply(out);
    }

    pub(crate) fn push(&mut self, origin: LineOrigin, kind: LineKind, text: String) {
        let line = OutLine { kind, origin, text };
        // The shell's own lines show on the member tabs; the orchestrator tab
        // is the main stream itself, which takes the line below (T29.1).
        for tab in self.run.tabs.iter_mut().flat_map(|group| &mut group.tabs) {
            if tab.slot != AgentSlot::Orchestrator {
                tab.pane.push(line.clone());
            }
        }
        self.run.output.push(line);
    }

    /// The frame focus the engine state implies: the task list while idle, the agent
    /// output while a build, planner or discovery run is active.
    pub(crate) fn state_focus(&self) -> FrameFocus {
        if self.is_idle() {
            FrameFocus::Tasks
        } else {
            FrameFocus::Output
        }
    }

    /// Restores the state-implied focus when the idle/busy classification flips; a
    /// manual Tab or mouse choice persists while the state stays. T20.3: a
    /// focused message frame keeps the focus across the flip while its message
    /// shows -- the frame the focus returns to follows the state instead, so a
    /// later disappearance lands on the current state's frame, not a stale
    /// one.
    fn sync_focus(&mut self, was_idle: bool) {
        if was_idle != self.is_idle() {
            if self.focus == FrameFocus::Message && self.status.is_some() {
                self.message_return = self.state_focus();
            } else {
                self.focus = self.state_focus();
            }
        }
    }

    /// Starts or stops the session timer when the idle/busy classification flips:
    /// the session runs from the idle→busy transition to the busy→idle one, so
    /// the timer hides while the engine is idle and restarts for the next session.
    /// The idle→busy flip fills a missing anchor only (a build start before the
    /// first announce, or a run whose `AgentChanged` carried `started_ms == 0`);
    /// an engine-recorded anchor always wins (T131.1, T42.1).
    fn sync_session(&mut self, was_idle: bool) {
        if was_idle != self.is_idle() {
            if was_idle {
                self.clock
                    .session_start
                    .get_or_insert_with(|| self.clock.now.get());
                self.clock
                    .overall_start
                    .get_or_insert_with(|| self.clock.now.get());
            } else {
                self.clock.session_start = None;
                self.clock.overall_start = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    use patok_core::event::Snapshot;
    use patok_core::pipeline::PipelineState;

    fn app() -> App {
        App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
                current_task: None,
                planning: false,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: BTreeMap::new(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![],
            },
            "0.1.0".into(),
        )
    }

    /// The current epoch in milliseconds, the unit `AgentChanged.started_ms`
    /// carries.
    fn epoch_ms() -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    /// A `started_ms` this many milliseconds before now.
    fn started_ms_ago(ms: u64) -> u64 {
        epoch_ms().saturating_sub(ms)
    }

    /// The engine announces the run's agent before the run's flag flips
    /// (T24.1), so `AgentChanged` lands while the shell still classifies
    /// itself as idle. The engine-recorded start anchors the timer anyway,
    /// and the flag flip that follows must not overwrite it with the local
    /// clock (T131.1).
    #[test]
    fn the_timer_anchors_at_the_engine_recorded_agent_start() {
        let mut app = app();
        app.apply(EngineEvent::AgentChanged {
            agent: "planner".into(),
            started_ms: started_ms_ago(10_000),
        });
        app.apply(EngineEvent::PlanningChanged { planning: true });
        let elapsed = app.session_elapsed().expect("the timer runs");
        assert!(
            elapsed >= Duration::from_secs(9) && elapsed <= Duration::from_secs(11),
            "elapsed {elapsed:?}"
        );

        // The run's end still hides the timer (T42.1's idle contract).
        app.apply(EngineEvent::PlanningChanged { planning: false });
        assert_eq!(app.session_elapsed(), None);
    }

    /// A build's flag flip with no prior `AgentChanged` still anchors the
    /// timer at the local clock: the anchor is only filled when missing.
    #[test]
    fn the_flag_flip_fills_only_a_missing_anchor() {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        let elapsed = app.session_elapsed().expect("the timer runs");
        assert!(elapsed < Duration::from_secs(1), "elapsed {elapsed:?}");
    }

    /// A shell attaching mid-run replays the `AgentChanged` that names the
    /// running agent; with the guard gone the replayed engine start anchors
    /// the timer, so the timer counts from the run's true start, not from the
    /// attach (T131.1).
    #[test]
    fn an_attach_mid_run_counts_from_the_engine_start() {
        let app = App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
                current_task: None,
                planning: true,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: BTreeMap::new(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![
                    EngineEvent::AgentChanged {
                        agent: "planner".into(),
                        started_ms: started_ms_ago(10_000),
                    },
                    EngineEvent::PlanningChanged { planning: true },
                ],
            },
            "0.1.0".into(),
        );
        let elapsed = app.session_elapsed().expect("the timer runs");
        assert!(
            elapsed >= Duration::from_secs(9) && elapsed <= Duration::from_secs(11),
            "elapsed {elapsed:?}"
        );
    }

    /// A snapshot that says the engine is idle clears any anchor a replayed
    /// `AgentChanged` from a finished session left behind, so the timer never
    /// shows a stale run's time and the next run starts fresh (T131.1).
    #[test]
    fn an_idle_attach_clears_a_stale_replayed_anchor() {
        let app = App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
                current_task: None,
                planning: false,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: BTreeMap::new(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![EngineEvent::AgentChanged {
                    agent: "planner".into(),
                    started_ms: started_ms_ago(10_000),
                }],
            },
            "0.1.0".into(),
        );
        assert_eq!(app.session_elapsed(), None);
    }

    /// A `started_ms` of 0 means the engine could not record the start; the
    /// run's flag flip then fills the missing anchor at the local clock.
    #[test]
    fn an_unknown_start_relies_on_the_flag_flip() {
        let mut app = app();
        app.apply(EngineEvent::AgentChanged {
            agent: "planner".into(),
            started_ms: 0,
        });
        app.apply(EngineEvent::PlanningChanged { planning: true });
        let elapsed = app.session_elapsed().expect("the timer runs");
        assert!(elapsed < Duration::from_secs(1), "elapsed {elapsed:?}");
    }

    /// The overall timer keeps the run's first agent start across a stage
    /// change, while the per-agent timer re-anchors on the new agent.
    #[test]
    fn the_overall_timer_survives_an_agent_change() {
        let mut app = app();
        app.apply(EngineEvent::AgentChanged {
            agent: "planner".into(),
            started_ms: started_ms_ago(60_000),
        });
        app.apply(EngineEvent::PlanningChanged { planning: true });
        app.apply(EngineEvent::AgentChanged {
            agent: "builder".into(),
            started_ms: started_ms_ago(5_000),
        });
        let agent = app.session_elapsed().expect("the timer runs");
        let overall = app.overall_elapsed().expect("the timer runs");
        assert!(agent <= Duration::from_secs(6), "agent {agent:?}");
        assert!(overall >= Duration::from_secs(59), "overall {overall:?}");

        app.apply(EngineEvent::PlanningChanged { planning: false });
        assert_eq!(app.overall_elapsed(), None);
    }

    #[test]
    fn the_model_catalog_is_seeded_from_the_snapshot_and_replaced_per_provider() {
        use patok_core::event::{CatalogModel, ModelCatalogStatus, ProviderCatalog};

        let pending = ProviderCatalog {
            provider: "claude".into(),
            status: ModelCatalogStatus::Pending,
            ..ProviderCatalog::default()
        };
        let mut app = App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
                current_task: None,
                planning: false,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: BTreeMap::new(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: vec![pending.clone()],
                soft_stop_pending: false,
                recent: vec![],
            },
            "0.1.0".into(),
        );
        assert_eq!(app.model_catalog.get("claude"), Some(&pending));

        let ready = ProviderCatalog {
            provider: "claude".into(),
            status: ModelCatalogStatus::Ready,
            error: String::new(),
            models: vec![CatalogModel {
                id: "sonnet".into(),
                display_name: Some("Sonnet".into()),
                listed: true,
            }],
        };
        app.apply(EngineEvent::ModelCatalogChanged {
            catalog: ready.clone(),
        });
        assert_eq!(app.model_catalog.get("claude"), Some(&ready));

        let failed = ProviderCatalog {
            provider: "codex".into(),
            status: ModelCatalogStatus::Failed,
            error: "no binary".into(),
            models: vec![],
        };
        app.apply(EngineEvent::ModelCatalogChanged {
            catalog: failed.clone(),
        });
        assert_eq!(app.model_catalog.len(), 2);
        assert_eq!(app.model_catalog.get("codex"), Some(&failed));
        assert_eq!(app.model_catalog.get("claude"), Some(&ready));
    }

    /// A snapshot with the given settings readout and recent events.
    fn snapshot_with(
        settings: BTreeMap<String, SettingValue>,
        recent: Vec<EngineEvent>,
    ) -> Snapshot {
        Snapshot {
            project_dir: "/home/user/demo".into(),
            phase: Phase::Startup,
            tasks: vec![],
            current_task: None,
            planning: false,
            discovering: false,
            provider: "claude".into(),
            model: String::new(),
            settings,
            overrides: Default::default(),
            profiles: vec![],
            profile: None,
            pipeline: PipelineState::today(),
            model_catalog: Vec::new(),
            soft_stop_pending: false,
            recent,
        }
    }

    fn notice(text: &str) -> EngineEvent {
        EngineEvent::Notice {
            level: patok_core::event::NoticeLevel::Info,
            text: text.into(),
        }
    }

    fn member_started(member: u32) -> EngineEvent {
        EngineEvent::AgentStarted {
            agent: "research".into(),
            provider: "mock".into(),
            model: None,
            prompt: String::new(),
            slot: Some(AgentSlot::Agent(member)),
        }
    }

    fn member_text(member: u32, text: &str) -> EngineEvent {
        EngineEvent::Agent {
            event: AgentEvent::Text { text: text.into() },
            slot: Some(AgentSlot::Agent(member)),
        }
    }

    fn limit_changed(limit: u64) -> EngineEvent {
        EngineEvent::ConfigChanged {
            field: "output_line_limit".into(),
            value: SettingValue::Uint(limit),
            timing: patok_core::settings::ApplyTiming::Immediate,
        }
    }

    /// The texts of the main pane's lines.
    fn main_texts(app: &App) -> Vec<&str> {
        app.run
            .output
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect()
    }

    /// The texts of one member tab's pane lines.
    fn tab_texts(app: &App, member: u32) -> Vec<&str> {
        app.run
            .tabs
            .as_ref()
            .and_then(|group| {
                group
                    .tabs
                    .iter()
                    .find(|tab| tab.slot == AgentSlot::Agent(member))
            })
            .map(|tab| {
                tab.pane
                    .lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// T31.1: a snapshot whose settings name `output_line_limit` bounds the
    /// replayed main stream and the member tabs the replay rebuilds.
    #[test]
    fn a_snapshot_line_limit_bounds_the_replayed_main_stream_and_member_tabs() {
        let app = App::new(
            snapshot_with(
                BTreeMap::from([("output_line_limit".to_string(), SettingValue::Uint(3))]),
                vec![
                    notice("line 1"),
                    notice("line 2"),
                    notice("line 3"),
                    notice("line 4"),
                    notice("line 5"),
                    member_started(1),
                    member_text(1, "m1"),
                    member_text(1, "m2"),
                    member_text(1, "m3"),
                    member_text(1, "m4"),
                    member_text(1, "m5"),
                ],
            ),
            "0.1.0".into(),
        );
        // The main stream keeps the newest three lines: the five notices
        // capped, then the member's started status line evicting the oldest.
        assert_eq!(app.run.output.limit(), 3);
        assert_eq!(
            main_texts(&app),
            ["line 4", "line 5", "Research 1 started (mock)"]
        );
        // The member tab keeps its own newest three lines.
        assert_eq!(tab_texts(&app, 1), ["m3", "m4", "m5"]);
    }

    /// T31.1: a live `ConfigChanged` for `output_line_limit` trims the main
    /// stream and every existing tab at once, and a tab created afterwards
    /// takes the new limit.
    #[test]
    fn a_live_line_limit_change_trims_the_main_stream_and_tabs() {
        let mut app = app();
        for i in 1..=5 {
            app.apply(notice(&format!("line {i}")));
        }
        app.apply(member_started(1));
        for text in ["m1", "m2", "m3", "m4", "m5"] {
            app.apply(member_text(1, text));
        }
        assert_eq!(app.run.output.lines.len(), 6);
        assert_eq!(tab_texts(&app, 1).len(), 6);

        app.apply(limit_changed(2));
        // Both panes trimmed at once; the change's own notice line lands
        // under the new limit.
        assert_eq!(app.run.output.limit(), 2);
        assert_eq!(
            main_texts(&app),
            [
                "Research 1 started (mock)",
                "Setting `output_line_limit` changed to `2`"
            ]
        );
        assert_eq!(
            tab_texts(&app, 1),
            ["m5", "Setting `output_line_limit` changed to `2`"]
        );

        // A tab created after the change takes the new limit.
        app.apply(member_started(2));
        for text in ["n1", "n2", "n3"] {
            app.apply(member_text(2, text));
        }
        assert_eq!(tab_texts(&app, 2), ["n2", "n3"]);
        // The first tab is untouched by the second member's events.
        assert_eq!(
            tab_texts(&app, 1),
            ["m5", "Setting `output_line_limit` changed to `2`"]
        );
    }

    /// R31.2: raising `output_line_limit` live takes effect before the
    /// change's own notice line lands, so full panes lose no line.
    #[test]
    fn a_live_line_limit_raise_keeps_every_line_of_full_panes() {
        let mut app = App::new(
            snapshot_with(
                BTreeMap::from([("output_line_limit".to_string(), SettingValue::Uint(3))]),
                vec![],
            ),
            "0.1.0".into(),
        );
        for i in 1..=3 {
            app.apply(notice(&format!("line {i}")));
        }
        app.apply(member_started(1));
        for text in ["m1", "m2", "m3"] {
            app.apply(member_text(1, text));
        }
        assert_eq!(tab_texts(&app, 1), ["m1", "m2", "m3"]);

        app.apply(limit_changed(5));
        assert_eq!(app.run.output.limit(), 5);
        assert_eq!(
            main_texts(&app),
            [
                "line 2",
                "line 3",
                "Research 1 started (mock)",
                "Setting `output_line_limit` changed to `5`"
            ]
        );
        assert_eq!(
            tab_texts(&app, 1),
            [
                "m1",
                "m2",
                "m3",
                "Setting `output_line_limit` changed to `5`"
            ]
        );
    }

    /// T31.1: the labelled stream (headless output, the history writer's
    /// shape) keeps the default limit and ignores the setting, live changes
    /// included.
    #[test]
    fn a_labelled_app_ignores_the_line_limit_setting() {
        use patok_core::output::DEFAULT_OUTPUT_LIMIT;

        let mut app = App::with_main_stream(
            snapshot_with(
                BTreeMap::from([("output_line_limit".to_string(), SettingValue::Uint(2))]),
                vec![
                    notice("line 1"),
                    notice("line 2"),
                    notice("line 3"),
                    notice("line 4"),
                    notice("line 5"),
                ],
            ),
            "0.1.0".into(),
            MainStream::Labelled,
        );
        assert_eq!(app.run.output.limit(), DEFAULT_OUTPUT_LIMIT);
        assert_eq!(app.run.output.lines.len(), 5);

        app.apply(limit_changed(2));
        assert_eq!(app.run.output.limit(), DEFAULT_OUTPUT_LIMIT);
        assert_eq!(app.run.output.lines.len(), 6);
    }
}
