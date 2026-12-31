//! The session context (section 8 of docs/private/engine-restructure.md):
//! the session's unit-of-work snapshot -- the resolved provider, the
//! model override, the merged settings and the cancel token -- plus a
//! private handle on the engine internals. It is the only bridge from
//! the sessions, pipelines and steps to the engine's bus, tile,
//! task-list and state paths, exposed through narrow methods.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use patok_config::{DaemonSettings, RunMode};
use patok_core::event::{
    AgentRole, AgentSlot, EngineEvent, NoticeLevel, SessionOutcome, TaskOutcome,
};
use patok_core::pipeline::Stage;
use patok_core::task::Task;
use patok_providers::Provider;
use tokio_util::sync::CancellationToken;

use crate::Engine;
use crate::engine::{Inner, Tiles, resolve_provider};
use crate::git::Git;
use crate::task_list::{AppendMode, AppendRejection};

/// Which configured pause the loop waits before the next unit of work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pause {
    Agent,
    Task,
    Cycle,
}

/// The adaptive pause: what a pause shrinks to when the last agent was not rate limited.
pub(crate) const ADAPTIVE_PAUSE: Duration = Duration::from_millis(500);

/// The pause of `kind` (`pause_between_*_secs`); with `adaptive_pauses` on and the last
/// agent not rate limited, it shrinks to at most [`ADAPTIVE_PAUSE`].
pub(crate) fn pause_duration(
    settings: &DaemonSettings,
    kind: Pause,
    rate_limited: bool,
) -> Duration {
    let full = Duration::from_secs(match kind {
        Pause::Agent => settings.pause_between_agents_secs,
        Pause::Task => settings.pause_between_tasks_secs,
        Pause::Cycle => settings.pause_between_cycles_secs,
    });
    if settings.adaptive_pauses && !rate_limited {
        full.min(ADAPTIVE_PAUSE)
    } else {
        full
    }
}

/// One session's context (section 8 of docs/private/engine-restructure.md):
/// the unit-of-work snapshot taken at the session's start -- the provider,
/// the model and the merged settings it relies on -- plus the session's
/// cancel token and a private handle on the engine internals. The steps and
/// pipelines borrow `&SessionContext`; it is the only bridge to the engine's
/// bus, tile and reconcile paths, exposed through these narrow methods.
pub(crate) struct SessionContext {
    inner: Arc<Inner>,
    provider: Arc<dyn Provider>,
    settings: DaemonSettings,
    cancel: CancellationToken,
    /// The session directory path for history logging.
    session_path: Option<std::path::PathBuf>,
    /// Whether the session's profile is pinned by an explicit per-session
    /// selection (a headless `--profile` run): the between-task
    /// `apply_profile_switch` never reverts it to the central profile, and
    /// the session holds no `build_profile` for the discovery schedule.
    profile_pinned: bool,
    /// Whether the last agent session was rate limited.
    last_rate_limited: AtomicBool,
    /// Whether an agent has run since the session started or since the last task or cycle pause.
    agent_since_pause: AtomicBool,
}

impl SessionContext {
    pub(crate) fn new(
        inner: Arc<Inner>,
        provider: Arc<dyn Provider>,
        settings: DaemonSettings,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            inner,
            provider,
            settings,
            cancel,
            session_path: None,
            profile_pinned: false,
            last_rate_limited: AtomicBool::new(false),
            agent_since_pause: AtomicBool::new(false),
        }
    }

    /// Records one finished agent session's rate-limit status for the next pause.
    pub(crate) fn record_agent(&self, rate_limited: bool) {
        self.last_rate_limited
            .store(rate_limited, Ordering::Relaxed);
        self.agent_since_pause.store(true, Ordering::Relaxed);
    }

    /// Waits the `kind` pause before the next agent, task or discovery cycle; the session's
    /// cancel token cuts it short. An agent pause only follows an agent of the same task:
    /// the first agent of a task or session starts at once.
    pub(crate) async fn pause(&self, kind: Pause) {
        if kind == Pause::Agent && !self.agent_since_pause.load(Ordering::Relaxed) {
            return;
        }
        if kind != Pause::Agent {
            self.agent_since_pause.store(false, Ordering::Relaxed);
        }
        let duration = pause_duration(
            &self.settings,
            kind,
            self.last_rate_limited.load(Ordering::Relaxed),
        );
        if duration.is_zero() {
            return;
        }
        // A soft stop does not fire the cancel token, so poll for it in short slices.
        let deadline = tokio::time::Instant::now() + duration;
        while !self.stop_pending() {
            let slice = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(Duration::from_millis(100));
            if slice.is_zero() {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(slice) => {}
                () = self.cancel.cancelled() => break,
            }
        }
    }

    /// Sets the session directory path for history logging.
    pub(crate) fn with_session_path(mut self, path: std::path::PathBuf) -> Self {
        self.session_path = Some(path);
        self
    }

    /// Runs this session in sprint mode whatever the configured run mode is.
    pub(crate) fn with_sprint_mode(mut self) -> Self {
        self.settings.run_mode = RunMode::Sprint;
        self
    }

    /// Pins this session's profile: an explicit per-session selection (a
    /// headless `--profile` run) that the between-task `apply_profile_switch`
    /// must not revert to the central profile.
    pub(crate) fn with_pinned_profile(mut self) -> Self {
        self.profile_pinned = true;
        self
    }

    /// Whether this session's profile is pinned (see
    /// [`SessionContext::with_pinned_profile`]).
    pub(crate) fn profile_pinned(&self) -> bool {
        self.profile_pinned
    }

    /// Returns the session directory path if available.
    pub(crate) fn session_path(&self) -> Option<&std::path::Path> {
        self.session_path.as_deref()
    }

    /// Returns a clone of the inner Arc for use by SessionCloseGuard.
    pub(crate) fn inner_clone(&self) -> Arc<Inner> {
        self.inner.clone()
    }

    /// The facade over this context's internals handle, for delegation to the
    /// engine's existing bus, tile and reconcile paths.
    fn engine(&self) -> Engine {
        Engine {
            inner: self.inner.clone(),
        }
    }

    /// The session's settings snapshot, taken when it started.
    pub(crate) fn settings(&self) -> &DaemonSettings {
        &self.settings
    }

    /// The `auto_push_enabled` flag, read live from the central settings (an
    /// `immediate` field); off means no push.
    pub(crate) fn auto_push_enabled(&self) -> bool {
        self.engine().settings().auto_push_enabled
    }

    /// The `auto_push_remote` value, read live from the central settings (an
    /// `immediate` field), trimmed; empty means no push.
    pub(crate) fn auto_push_remote(&self) -> String {
        self.engine().settings().auto_push_remote.trim().to_string()
    }

    /// The idle timeout of one agent session (`agent_timeout_secs`).
    pub(crate) fn agent_timeout(&self) -> Duration {
        Duration::from_secs(self.settings.agent_timeout_secs)
    }

    /// Whether the review stage is enabled in the pipeline stage list (an
    /// absent entry is disabled).
    pub(crate) fn review_stage_enabled(&self) -> bool {
        self.settings
            .stages
            .iter()
            .find(|entry| entry.stage == Stage::Review)
            .is_some_and(|entry| entry.enabled)
    }

    /// The token that cancels the session's running agent.
    pub(crate) fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    /// A `'static` emitter for the agent-event forwarder, which runs on its
    /// own task beside the provider session: each call records the event for
    /// replay and pushes it to all attached shells.
    pub(crate) fn event_sink(&self) -> impl Fn(EngineEvent) + Send + 'static {
        let engine = self.engine();
        move |event| engine.emit(event)
    }

    /// Emits one notice to all attached shells.
    pub(crate) fn notice(&self, level: NoticeLevel, text: impl Into<String>) {
        self.engine().notice(level, text);
    }

    /// Announces `role`'s agent as the engine's active agent, carrying the
    /// session's exact user prompt (T12.1), and returns the instant the
    /// session's duration is measured from.
    pub(crate) fn announce_agent(
        &self,
        role: AgentRole,
        provider: &str,
        model: Option<&str>,
        prompt: &str,
        slot: Option<AgentSlot>,
    ) -> Instant {
        self.engine()
            .announce_session(role, provider, model, prompt, slot)
    }

    /// Pushes one agent session's end to the attached shells and the replayed
    /// recent events.
    pub(crate) fn finish_agent(
        &self,
        role: AgentRole,
        start: Instant,
        outcome: SessionOutcome,
        slot: Option<AgentSlot>,
    ) {
        self.engine().finish_session(role, start, outcome, slot);
    }

    /// Reports one fan-out member's outcome after all its sessions (T29.1):
    /// emitted once per member, so a shell can tell a new fan-out from a
    /// multipass reviewer's next pass. Never called for the orchestrator or
    /// a single agent.
    pub(crate) fn member_finished(&self, member: u32, outcome: SessionOutcome) {
        self.engine()
            .emit(EngineEvent::MemberFinished { member, outcome });
    }

    /// Emits the waiting line once a multi-agent step's members are
    /// announced (T29.3, SPEC section 7): one status line in the main
    /// output stream, headless output and `orchestrator.log`, never on the
    /// agent member tabs. `count` is the fan-out's member count. Never
    /// called for a single-agent step.
    pub(crate) fn awaiting_members(&self, count: u32) {
        self.engine().emit(EngineEvent::AwaitingMembers { count });
    }

    /// One stage-tile update followed by the rail refresh -- the single
    /// update path every tile change goes through.
    pub(crate) fn update_tiles(&self, update: impl FnOnce(&mut Tiles)) {
        self.engine().update_tiles(update);
    }

    /// The task file's path.
    pub(crate) fn task_file(&self) -> &Path {
        self.inner.task_list.path()
    }

    /// The first pending task as the task file has it now; `None` when none
    /// remain or the file cannot be read.
    pub(crate) fn next_pending(&self) -> Option<Task> {
        self.inner.task_list.next_pending().ok().flatten()
    }

    /// IDs of the pending tasks in the task file (the review deferral's
    /// input).
    pub(crate) fn pending_ids(&self) -> Vec<String> {
        self.inner.task_list.pending_ids()
    }

    /// The pending tasks in the task file, in file order.
    pub(crate) fn pending_tasks(&self) -> Vec<Task> {
        self.inner.task_list.pending_tasks()
    }

    /// The group research report path for the given group number.
    pub(crate) fn group_research_path(&self, number: &str) -> PathBuf {
        self.data_dir()
            .join(format!("group-research-{number}.json"))
    }

    /// The group plan path for the given group number.
    pub(crate) fn group_plan_path(&self, number: &str) -> PathBuf {
        self.data_dir().join(format!("group-plan-{number}.json"))
    }

    /// The fix-round record path for the given group number.
    pub(crate) fn group_fix_path(&self, number: &str) -> PathBuf {
        self.data_dir().join(format!("group-fix-{number}.json"))
    }

    /// Writes a review's R tasks into the task file and returns their IDs.
    pub(crate) async fn add_fix_tasks(
        &self,
        reviewed: &Task,
        descriptions: &[String],
    ) -> std::io::Result<Vec<String>> {
        self.inner
            .task_list
            .add_fix_tasks(reviewed, descriptions)
            .await
    }

    /// The task file before a gap discovery round, read under the file lock
    /// (T77.1); `None` on a read error.
    pub(crate) async fn read_before(&self) -> Option<String> {
        self.inner.task_list.read_before().await
    }

    /// The post-session check of an append-style run, under the file lock.
    pub(crate) async fn check_appended(
        &self,
        before: &str,
        mode: AppendMode,
        role: AgentRole,
    ) -> Result<Vec<String>, AppendRejection> {
        self.inner
            .task_list
            .check_appended(before, mode, role)
            .await
    }

    /// Discards any changes made to the task file beyond the injected chunks.
    /// Returns true if the file was changed and restored, false if it was already clean.
    pub(crate) async fn discard_changes(&self, before: &str) -> std::io::Result<bool> {
        self.inner.task_list.discard_changes(before).await
    }

    /// Adds `ids` to the engine run's UI-added task IDs.
    pub(crate) fn record_ui_added(&self, ids: &[String]) {
        self.inner.task_list.record_ui_added(ids);
    }

    /// Writes the task's progress token into its line, ticking it when
    /// `done`, under the file lock; whether the line was found.
    pub(crate) async fn write_progress(
        &self,
        task: &Task,
        token: &str,
        done: bool,
    ) -> std::io::Result<bool> {
        self.inner.task_list.write_progress(task, token, done).await
    }

    /// Re-reads the task file, merges it into the queue and broadcasts the
    /// new list when it changed; returns whether it did.
    pub(crate) fn reconcile(&self) -> bool {
        self.engine().reconcile()
    }

    /// A git handle on the session's project directory.
    pub(crate) fn git(&self) -> Git {
        Git::new(&self.inner.config.project_dir)
    }

    /// The project directory the session builds in.
    pub(crate) fn project_dir(&self) -> &Path {
        &self.inner.config.project_dir
    }

    /// The session's persistent per-project data directory.
    pub(crate) fn data_dir(&self) -> &Path {
        &self.inner.config.data_dir
    }

    /// Returns the stored task directory if set, without any fallback.
    pub(crate) fn task_dir(&self) -> Option<PathBuf> {
        let state = self.inner.state.lock().expect("engine state lock");
        state.current_task_dir.clone()
    }

    /// Returns the current task directory if a task is active, otherwise the session directory.
    pub(crate) fn current_task_dir(&self) -> PathBuf {
        let state = self.inner.state.lock().expect("engine state lock");
        // If we have a stored task directory, use it
        if let Some(ref task_dir) = state.current_task_dir {
            return task_dir.clone();
        }
        // Otherwise, fall back to session directory
        if let Some(session_path) = self.session_path() {
            return session_path.to_path_buf();
        }
        // Fallback to data dir if no session path
        self.data_dir().to_path_buf()
    }

    /// Returns the next zero-padded 3-digit sequence number for the current task directory.
    pub(crate) fn next_sequence_number(&self) -> u32 {
        let task_dir = self.current_task_dir();
        crate::history::sequence_counter(&task_dir).unwrap_or(1)
    }

    /// The persistent learned-confidence store file.
    pub(crate) fn review_confidence_path(&self) -> &Path {
        &self.inner.config.review_confidence
    }

    /// The open-group record (`open-group.json`): the groupwise-review group open
    /// across restarts.
    pub(crate) fn open_group_path(&self) -> &Path {
        &self.inner.config.open_group
    }

    /// The leading task-ID number of the current groupwise-review group.
    pub(crate) fn group_number(&self) -> Option<String> {
        self.inner
            .state
            .lock()
            .expect("engine state lock")
            .group_number
            .clone()
    }

    /// The full SHA the current groupwise-review group diffs across.
    pub(crate) fn group_base(&self) -> Option<String> {
        self.inner
            .state
            .lock()
            .expect("engine state lock")
            .group_base
            .clone()
    }

    /// Writes the groupwise-review group's number and base in one state update.
    pub(crate) fn set_group(&self, number: Option<String>, base: Option<String>) {
        let mut state = self.inner.state.lock().expect("engine state lock");
        state.group_number = number;
        state.group_base = base;
    }

    /// Whether a stop is pending: no new task starts.
    pub(crate) fn stop_pending(&self) -> bool {
        self.inner
            .state
            .lock()
            .expect("engine state lock")
            .stop
            .is_pending()
    }

    /// Marks `task` current, announces it (`TaskStarted`) and starts its
    /// tiles over -- under one state lock, atomically with the
    /// announcement.
    pub(crate) fn begin_task(&self, task: &Task) {
        let engine = self.engine();
        let mut state = self.inner.state.lock().expect("engine state lock");
        state.current_task = Some(task.id.clone());

        // Emit task open marker before TaskStarted if session path is available
        if let Some(session_path) = self.session_path() {
            let task_timestamp = crate::artifact::unix_now().as_millis() as u64;
            let task_dir_name = crate::history::task_dir_name(&task.id, task_timestamp);
            let task_path = crate::history::ensure_task_dir(session_path, &task_dir_name)
                .unwrap_or_else(|_| session_path.join(&task_dir_name));
            state.current_task_dir = Some(task_path.clone());
            engine.emit_history_msg_locked(
                &mut state,
                crate::history::HistoryMsg::TaskOpen { path: task_path },
            );
        }

        engine.emit_locked(
            &mut state,
            EngineEvent::TaskStarted {
                id: task.id.clone(),
                description: task.description.clone(),
            },
        );
        engine.task_tiles_started_locked(&mut state);
    }

    /// Ends one task under one state lock: a completed UI-added task
    /// postpones the next discovery round (the cooldown rule),
    /// `TaskFinished` carries the outcome and commit, the current task is
    /// cleared and the tiles muted. The UI-added check reads the task list
    /// while the state lock is held (state first, task list second -- the
    /// engine's lock order).
    pub(crate) fn finish_task(&self, task: &Task, outcome: TaskOutcome, commit: Option<String>) {
        let engine = self.engine();
        let mut state = self.inner.state.lock().expect("engine state lock");
        if outcome == TaskOutcome::Done && self.inner.task_list.is_ui_added(&task.id) {
            state.schedule.ui_added_task_completed(Instant::now());
        }
        engine.emit_locked(
            &mut state,
            EngineEvent::TaskFinished {
                id: task.id.clone(),
                outcome,
                commit,
            },
        );
        state.current_task = None;
        state.current_task_dir = None;
        engine.task_tiles_finished_locked(&mut state);

        // Emit task close marker after TaskFinished
        engine.emit_history_msg_locked(&mut state, crate::history::HistoryMsg::TaskClose);
    }

    /// Ends the build session: nothing is current, the run state returns to
    /// idle through the phase-aware apply, and the rail is refreshed (a
    /// safety refresh -- the task end already muted its tiles). The held
    /// `build_profile` is released and the discovery schedule catches up with
    /// the central profile's limits: `apply_profile` when the held profile
    /// differs from the central one (a switch was deferred to the boundary
    /// and never applied, or the session ends mid-switch), `reconfigure`
    /// otherwise (T15.2).
    pub(crate) fn build_ended(&self) {
        let engine = self.engine();
        let mut state = self.inner.state.lock().expect("engine state lock");
        // The central profile and limits are read while the state lock is
        // held (state first, central second -- the engine's lock order), so
        // a concurrent profile switch either lands before this read or its
        // schedule update runs after the held profile has been released
        // here. The central guard is dropped before the rail refresh, which
        // locks central again.
        let (central_profile, cooldown, cap) = {
            let central = self.inner.central.lock().expect("engine settings lock");
            (
                central.settings.profile.clone(),
                Duration::from_secs(central.settings.discovery_cooldown_secs),
                Duration::from_secs(central.settings.discovery_cooldown_cap_secs),
            )
        };
        state.current_task = None;
        let held = state.build_profile.take();
        if let Some(held) = held
            && held != central_profile
        {
            state.schedule.apply_profile(cooldown, cap);
        } else {
            state.schedule.reconfigure(cooldown, cap);
        }
        let run = state.run.build_ended();
        engine.apply_run_state(&mut state, run);
        engine.refresh_pipeline_locked(&mut state);
    }

    /// Whether the discovery cooldown has elapsed, so a round may run.
    pub(crate) fn discovery_due(&self) -> bool {
        self.inner
            .state
            .lock()
            .expect("engine state lock")
            .schedule
            .is_eligible(Instant::now())
    }

    /// The session's gap round starts: the run-state transition (deliberately
    /// not through the phase-aware apply -- the phase stays running), the
    /// `DiscoveryChanged { discovering: true }` event and the rail refresh,
    /// under one state lock.
    pub(crate) fn gap_discovery_started(&self) {
        let engine = self.engine();
        let mut state = self.inner.state.lock().expect("engine state lock");
        state.run = state.run.gap_discovery_started();
        engine.emit_locked(
            &mut state,
            EngineEvent::DiscoveryChanged { discovering: true },
        );
        engine.refresh_pipeline_locked(&mut state);
    }

    /// A discovery round ended: the run-state transition, the
    /// `discovery_ran` flag (only a round that ran to completion marks the
    /// DISCOVER tile done), the reconcile, the rail refresh and the
    /// `DiscoveryChanged { discovering: false }` event under one state
    /// lock; the `discovery_done` notification fires after the lock is
    /// dropped.
    pub(crate) fn discovery_ended(&self, added: Option<usize>) {
        let engine = self.engine();
        {
            let mut state = self.inner.state.lock().expect("engine state lock");
            state.run = state.run.discovery_ended();
            // Only a round that ran to completion marks the DISCOVER tile
            // done; a cancelled or failed one does not.
            state.discovery_ran |= added.is_some();
            engine.reconcile_locked(&mut state);
            engine.refresh_pipeline_locked(&mut state);
            engine.emit_locked(
                &mut state,
                EngineEvent::DiscoveryChanged { discovering: false },
            );
        }
        self.inner.discovery_done.notify_waiters();
    }

    /// Records a finished discovery round in the cooldown schedule; a round
    /// that did not complete leaves the schedule alone.
    pub(crate) fn record_round(&self, added: Option<usize>) {
        if let Some(added) = added {
            let mut state = self.inner.state.lock().expect("engine state lock");
            state.schedule.round_finished(Instant::now(), added);
        }
    }

    /// A planner or queue-creation run ended: the run-state transition, the
    /// reconcile and the `PlanningChanged { planning: false }` event under
    /// one state lock; the `planning_done` notification fires after the
    /// lock is dropped.
    pub(crate) fn planning_ended(&self) {
        let engine = self.engine();
        {
            let mut state = self.inner.state.lock().expect("engine state lock");
            state.run = state.run.planning_ended();
            engine.reconcile_locked(&mut state);
            engine.emit_locked(&mut state, EngineEvent::PlanningChanged { planning: false });
        }
        self.inner.planning_done.notify_waiters();
    }

    /// The provider and model a role's session runs on: the role's provider
    /// (`<role>_provider`), resolved like any other unit of work, with the role's model
    /// (`<role>_model`, empty meaning the provider's default). A role model
    /// reaches a session only when the role's configured provider supports model
    /// selection (per the catalog) and the provider the session actually runs on
    /// does too ([`Provider::supports_model_selection`]); a model configured for
    /// a provider without it is never passed on, not even on fallback.
    /// A name this build does not implement keeps the session's (builder) provider
    /// silently; an unavailable provider warns and falls back to the
    /// session's provider, as does a role provider on a fixed-provider engine
    /// without a resolver. The fallback keeps the role's own model when the
    /// session's provider supports one.
    pub(crate) fn for_role(&self, role: AgentRole) -> (Arc<dyn Provider>, Option<String>) {
        let (name, role_model) = match role {
            AgentRole::Research => (
                self.settings.research_provider,
                &self.settings.research_model,
            ),
            AgentRole::Planner => (self.settings.planner_provider, &self.settings.planner_model),
            AgentRole::Builder => (self.settings.builder_provider, &self.settings.builder_model),
            AgentRole::Reviewer => (
                self.settings.reviewer_provider,
                &self.settings.reviewer_model,
            ),
            AgentRole::Discovery => (
                self.settings.discovery_provider,
                &self.settings.discovery_model,
            ),
            // The orchestrator role has no settings of its own; its agent 1 is always
            // the session's own provider (the builder's provider).
            AgentRole::Orchestrator => return (self.provider.clone(), None),
        };
        let selectable = name
            .kind()
            .is_some_and(|kind| kind.info().supports_model_selection);
        let role_model = role_model.clone().filter(|m| selectable && !m.is_empty());
        let fallback = || {
            let model = role_model
                .clone()
                .filter(|_| self.provider.supports_model_selection());
            (self.provider.clone(), model)
        };
        let Some(resolver) = self.inner.resolver.as_ref() else {
            if name.kind().is_some() && name != self.settings.builder_provider {
                tracing::warn!(
                    "the {name} {role} provider has no resolver; \
                     the {role} runs on the fixed provider"
                );
            }
            return fallback();
        };
        match resolve_provider(resolver, &name) {
            Ok(Some(provider)) => {
                let model = role_model.filter(|_| provider.supports_model_selection());
                (provider, model)
            }
            Ok(None) => fallback(),
            Err(error) => {
                tracing::warn!(
                    "the {name} {role} provider is unavailable ({error}); \
                     the {role} runs on the configured provider"
                );
                fallback()
            }
        }
    }

    /// The reviewer session's provider and model ([`Self::for_role`]).
    pub(crate) fn reviewer(&self) -> (Arc<dyn Provider>, Option<String>) {
        self.for_role(AgentRole::Reviewer)
    }

    /// Applies a profile switch to this session context at a task or group
    /// boundary (T15.2, SPEC section 12). `next` is the task about to start,
    /// or `None` before a scheduled discovery round (the queue is empty, so
    /// the group is over). A pinned-profile session (a headless `--profile`
    /// run) returns immediately: its explicitly selected profile stays in
    /// force for every task and role, and a central profile switch during the
    /// session changes nothing about it.
    ///
    /// The central settings are cloned and the lock released first. When the
    /// central profile equals the snapshot's, there is no switch -- value
    /// edits to the same profile are not a switch. When either the snapshot
    /// or the new settings have a groupwise option on and `next` belongs to
    /// the current group, the switch is deferred: the snapshot keeps the old
    /// profile name, so the next boundary checks again. Otherwise the new
    /// profile's role settings are applied through
    /// [`DaemonSettings::apply_profile_settings`] -- `run_mode` and the other
    /// non-profile settings stay as snapshotted -- the builder provider is
    /// re-resolved from the updated snapshot (a resolver failure keeps the
    /// old builder provider and model together, so one provider's model name
    /// never reaches another, and emits a warning notice; the pair stays
    /// until a later profile switch -- the snapshot already holds the new
    /// profile name, so no later boundary retries), and under the state lock
    /// the held `build_profile` is updated and the discovery schedule takes
    /// the new profile's cooldown limits through `apply_profile`.
    pub(crate) fn apply_profile_switch(&mut self, next: Option<&Task>) {
        // A pinned session keeps its explicitly selected profile for every
        // task and role; the central profile never reverts it.
        if self.profile_pinned {
            return;
        }
        // Clone the central settings and release the lock before any state
        // access: the state lock is never taken while holding the central
        // one (the lock order is state first, central second).
        let central_settings = {
            let central = self.inner.central.lock().expect("engine settings lock");
            central.settings.clone()
        };

        if central_settings.profile == self.settings.profile {
            // No profile switch; value edits to the same profile are not one.
            return;
        }

        // A groupwise option on in either the running or the new settings
        // defers the switch to the next group: while `next` belongs to the
        // current group, the snapshot keeps the old profile name, so the next
        // boundary checks again.
        if (self.settings.any_groupwise() || central_settings.any_groupwise())
            && let Some(task) = next
            && let Some(group) = task.group_number()
            && Some(group) == self.group_number()
        {
            return;
        }

        // Capture the old builder pair before the new profile's role settings
        // overwrite it: a resolver failure below restores both, so the old
        // provider never receives the new provider's model name.
        let old_builder_provider = self.settings.builder_provider;
        let old_builder_model = self.settings.builder_model.clone();

        // Apply the new profile's role settings; run_mode and the other
        // non-profile settings stay as snapshotted.
        self.settings.apply_profile_settings(&central_settings);

        // Re-resolve the builder provider from the updated snapshot. A
        // resolver failure keeps the old provider and model together and
        // warns; the pair stays until a later profile switch (the snapshot
        // already holds the new profile name, so no later boundary retries).
        if let Some(resolver) = self.inner.resolver.as_ref() {
            match crate::engine::resolve_or_reject(resolver, &self.settings.builder_provider) {
                Ok(provider) => {
                    self.provider = provider;
                }
                Err(error) => {
                    // The notice names the unavailable new provider, so emit
                    // it before restoring the old pair.
                    self.notice(
                        NoticeLevel::Warning,
                        format!(
                            "the {} provider is unavailable after the profile switch ({error}); keeping the old provider and model",
                            self.settings.builder_provider
                        ),
                    );
                    self.settings.builder_provider = old_builder_provider;
                    self.settings.builder_model = old_builder_model;
                }
            }
        }

        // Under the state lock, record the new profile as the held one and
        // apply its discovery cooldown limits to the schedule.
        let cooldown = Duration::from_secs(self.settings.discovery_cooldown_secs);
        let cap = Duration::from_secs(self.settings.discovery_cooldown_cap_secs);
        let new_profile = self.settings.profile.clone();
        let mut state = self.inner.state.lock().expect("engine state lock");
        state.build_profile = Some(new_profile);
        state.schedule.apply_profile(cooldown, cap);
    }
}

/// A member of a multi-agent execution: its index, provider and model.
#[derive(Clone)]
pub(crate) struct Member {
    pub(crate) index: u32,
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) model: Option<String>,
}

impl SessionContext {
    /// Returns the members for a multi-agent role: the base agent (index 1) plus
    /// any extra agents from the role's `*_extra_agents` settings. Returns `None`
    /// when there are no extras configured for the role.
    pub(crate) fn members(&self, role: AgentRole) -> Option<Vec<Member>> {
        let (members, warnings) = self.resolve_members(role);
        for warning in warnings {
            self.notice(NoticeLevel::Warning, warning);
        }
        members
    }

    /// Quiet version of members that returns members plus warning strings.
    /// This is used when we need to check for fan-out without emitting notices.
    pub(crate) fn resolve_members(&self, role: AgentRole) -> (Option<Vec<Member>>, Vec<String>) {
        // Get the extra agents list based on the role
        let extra_agents = match role {
            AgentRole::Research => &self.settings.research_extra_agents,
            AgentRole::Planner => &self.settings.planner_extra_agents,
            AgentRole::Reviewer => &self.settings.reviewer_extra_agents,
            AgentRole::Discovery => &self.settings.discovery_extra_agents,
            // Builder and orchestrator don't have multi-agent support in this implementation
            AgentRole::Builder | AgentRole::Orchestrator => return (None, Vec::new()),
        };

        // If no extra agents, return None
        if extra_agents.is_empty() {
            return (None, Vec::new());
        }

        let mut warnings = Vec::new();

        // Build the member list starting with the base agent
        let (base_provider, base_model) = self.for_role(role);
        let mut members = vec![Member {
            index: 1,
            provider: base_provider,
            model: base_model,
        }];

        // Add extra agents
        for (i, extra) in extra_agents.iter().enumerate() {
            // Try to resolve the extra provider
            let provider_result = self.inner.resolver.as_ref().and_then(|resolver| {
                crate::engine::resolve_or_reject(resolver, &extra.provider).ok()
            });

            match provider_result {
                Some(provider) => {
                    // Check if the provider supports model selection
                    let model = extra
                        .model
                        .clone()
                        .filter(|_m| provider.supports_model_selection());
                    members.push(Member {
                        index: (i as u32) + 2, // 2, 3, 4, ...
                        provider,
                        model,
                    });
                }
                None => {
                    // Provider not implemented or unavailable - skip with warning
                    warnings.push(format!(
                        "{}: extra agent {} ({}) is unavailable; skipping",
                        role.as_str(),
                        i + 2,
                        extra.provider
                    ));
                }
            }
        }

        if members.len() < 2 {
            (None, warnings)
        } else {
            (Some(members), warnings)
        }
    }

    /// Returns true if the role has fan-out (2 or more resolved members).
    pub(crate) fn has_fanout(&self, role: AgentRole) -> bool {
        self.resolve_members(role)
            .0
            .as_ref()
            .is_some_and(|m| m.len() >= 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineConfig;
    use patok_config::DaemonEnv;
    use patok_core::settings::ProfileAction;
    use patok_providers::mock::MockProvider;
    use patok_providers::{ProviderError, ProviderKind};

    fn settings(adaptive_pauses: bool) -> DaemonSettings {
        DaemonSettings {
            pause_between_agents_secs: 3,
            pause_between_tasks_secs: 10,
            pause_between_cycles_secs: 30,
            adaptive_pauses,
            ..DaemonSettings::default()
        }
    }

    #[test]
    fn adaptive_not_rate_limited_shrinks_every_pause() {
        let s = settings(true);
        for kind in [Pause::Agent, Pause::Task, Pause::Cycle] {
            assert_eq!(pause_duration(&s, kind, false), ADAPTIVE_PAUSE);
        }
    }

    #[test]
    fn adaptive_rate_limited_keeps_the_full_pause() {
        let s = settings(true);
        assert_eq!(
            pause_duration(&s, Pause::Agent, true),
            Duration::from_secs(3)
        );
        assert_eq!(
            pause_duration(&s, Pause::Task, true),
            Duration::from_secs(10)
        );
        assert_eq!(
            pause_duration(&s, Pause::Cycle, true),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn non_adaptive_keeps_the_full_pause_either_way() {
        let s = settings(false);
        for rate_limited in [false, true] {
            assert_eq!(
                pause_duration(&s, Pause::Agent, rate_limited),
                Duration::from_secs(3)
            );
        }
    }

    #[test]
    fn a_zero_pause_stays_zero_when_adaptive() {
        let s = DaemonSettings {
            pause_between_agents_secs: 0,
            adaptive_pauses: true,
            ..DaemonSettings::default()
        };
        assert_eq!(pause_duration(&s, Pause::Agent, false), Duration::ZERO);
    }

    #[test]
    fn the_defaults_adapt_to_500_ms() {
        let s = DaemonSettings::default();
        for kind in [Pause::Agent, Pause::Task, Pause::Cycle] {
            assert_eq!(pause_duration(&s, kind, false), ADAPTIVE_PAUSE);
        }
    }

    /// An engine whose central settings come from `config_toml`, written as
    /// the user-global config file, and whose provider resolver is `resolve`.
    /// Returns the temp directory together with the engine -- the caller
    /// keeps it alive, because a profile selection writes to the config files
    /// under it (T15.2).
    fn engine_from<F>(config_toml: &str, resolve: F) -> (tempfile::TempDir, Engine)
    where
        F: Fn(ProviderKind) -> Result<Arc<dyn Provider>, ProviderError> + Send + Sync + 'static,
    {
        let tmp = tempfile::tempdir().expect("temp dir");
        let global = tmp.path().join("config.toml");
        std::fs::write(&global, config_toml).expect("write config.toml");
        let config = EngineConfig {
            project_dir: tmp.path().join("project"),
            runtime_dir: tmp.path().join("runtime"),
            data_dir: tmp.path().join("data"),
            agent_timeout: Duration::from_secs(30),
            idle_shutdown: Duration::from_secs(3600),
            discovery_cooldown: EngineConfig::DEFAULT_DISCOVERY_COOLDOWN,
            discovery_cooldown_cap: EngineConfig::DEFAULT_DISCOVERY_COOLDOWN_CAP,
            pause_between_tasks: Duration::ZERO,
            pause_between_agents: Duration::ZERO,
            pause_between_cycles: Duration::ZERO,
            plan_enabled: false,
            run_mode: RunMode::Continuous,
            skip_research_for_simple: true,
            review_in_loop: false,
            review_confidence: tmp.path().join("data/review-history.json"),
            open_group: tmp.path().join("data/open-group.json"),
            config_files: patok_config::ConfigFiles {
                user_global: Some(global),
                user_local: Some(tmp.path().join("config.local.toml")),
            },
        };
        let engine = Engine::configured_with_env(config, &DaemonEnv::default(), resolve);
        (tmp, engine)
    }

    /// An engine whose central settings come from a two-profile config: the
    /// selected `old` profile holds the cooldown limits (100, 1000) and the
    /// `new` profile (200, 2000).
    fn two_profile_engine() -> (tempfile::TempDir, Engine) {
        let provider = Arc::new(MockProvider::new(vec![]));
        engine_from(
            "[daemon]\nprofile = \"old\"\n\n[daemon.profiles.old]\ndiscovery_cooldown_secs = 100\ndiscovery_cooldown_cap_secs = 1000\n\n[daemon.profiles.new]\ndiscovery_cooldown_secs = 200\ndiscovery_cooldown_cap_secs = 2000\n",
            move |_kind| Ok(provider.clone()),
        )
    }

    /// The discovery schedule's configured default and cap, in seconds.
    fn limits(engine: &Engine) -> (u64, u64) {
        let state = engine.state();
        (
            state.schedule.default_cooldown().as_secs(),
            state.schedule.cooldown_cap().as_secs(),
        )
    }

    /// Selects the `new` profile through the engine's profile action, the path
    /// a UI selection takes: the choice is persisted and the central settings
    /// reloaded.
    fn select_new(engine: &Engine) {
        engine
            .apply_profile_action(ProfileAction::Select(Some("new".into())))
            .expect("select the new profile");
    }

    /// A session context snapshotted on the `old` profile with a build held
    /// running on it: the run state is `Running` (so `build_ended`'s
    /// transition is in order) and `build_profile` holds `old`, the profile
    /// the session started with (T15.2).
    fn start_held_build(engine: &Engine) -> SessionContext {
        let ctx = engine
            .session_context(CancellationToken::new())
            .expect("session context");
        let mut state = engine.state();
        state.run = state.run.build_started();
        state.build_profile = Some(Some("old".into()));
        drop(state);
        ctx
    }

    /// T15.2: with a build running on the held `old` profile, selecting the
    /// `new` profile leaves the discovery schedule's default and cap
    /// unchanged -- the switch is deferred to the session's task or group
    /// boundary, so the running session's cooldown is not reconfigured out
    /// from under it.
    #[test]
    fn a_profile_selection_holds_the_schedule_while_a_build_runs() {
        let (_tmp, engine) = two_profile_engine();
        let _ctx = start_held_build(&engine);
        assert_eq!(limits(&engine), (100, 1000));
        select_new(&engine);
        assert_eq!(limits(&engine), (100, 1000));
    }

    /// T15.2: the deferred switch applies at the task boundary:
    /// `apply_profile_switch` moves the schedule to the new profile's limits
    /// and records the new profile as the held one.
    #[test]
    fn the_task_boundary_applies_the_held_profiles_limits() {
        let (_tmp, engine) = two_profile_engine();
        let mut ctx = start_held_build(&engine);
        select_new(&engine);
        assert_eq!(limits(&engine), (100, 1000));
        ctx.apply_profile_switch(None);
        assert_eq!(limits(&engine), (200, 2000));
        assert_eq!(engine.state().build_profile, Some(Some("new".into())));
    }

    /// T15.2: when the new profile's builder provider fails to resolve,
    /// `apply_profile_switch` keeps the old builder provider and model
    /// together in the snapshot, so `for_role(Builder)` falls back to the old
    /// provider with the old model -- the new provider's model name never
    /// reaches the old provider. The switch itself still applies: the
    /// snapshot holds the new profile name.
    #[test]
    fn an_unresolvable_builder_provider_keeps_the_old_provider_and_model() {
        let (_tmp, engine) = engine_from(
            "[daemon]\nprofile = \"old\"\n\n[daemon.profiles.old]\nbuilder_provider = \"claude\"\nbuilder_model = \"old-model\"\n\n[daemon.profiles.new]\nbuilder_provider = \"codex\"\nbuilder_model = \"new-model\"\n",
            |kind: ProviderKind| -> Result<Arc<dyn Provider>, ProviderError> {
                match kind {
                    ProviderKind::Codex => Err(ProviderError::CliNotFound {
                        cli: "codex".into(),
                    }),
                    _ => Ok(Arc::new(
                        MockProvider::new(vec![])
                            .with_model_selection(true)
                            .with_slug("claude"),
                    )),
                }
            },
        );
        let mut ctx = start_held_build(&engine);
        select_new(&engine);
        ctx.apply_profile_switch(None);
        let (provider, model) = ctx.for_role(AgentRole::Builder);
        assert_eq!(provider.slug(), "claude");
        assert_eq!(model.as_deref(), Some("old-model"));
        assert_eq!(ctx.settings.profile, Some("new".into()));
    }

    /// T15.2: the deferred switch also applies when the build session ends:
    /// `build_ended` releases the held profile and catches the schedule up
    /// with the central profile's limits.
    #[test]
    fn build_ended_applies_the_held_profiles_limits() {
        let (_tmp, engine) = two_profile_engine();
        let ctx = start_held_build(&engine);
        select_new(&engine);
        assert_eq!(limits(&engine), (100, 1000));
        ctx.build_ended();
        assert_eq!(limits(&engine), (200, 2000));
        assert_eq!(engine.state().build_profile, None);
    }

    /// T15.2: with no build running, a profile selection updates the schedule
    /// at once -- there is no held profile to defer the switch to a boundary.
    #[test]
    fn a_profile_selection_updates_the_schedule_at_once_with_no_build() {
        let (_tmp, engine) = two_profile_engine();
        assert_eq!(limits(&engine), (100, 1000));
        select_new(&engine);
        assert_eq!(limits(&engine), (200, 2000));
    }

    /// T15.2: `build_ended` reads the central profile and limits while
    /// holding the state lock (state first, central second). The build-ended
    /// thread blocks on the state lock this test holds, so the central
    /// settings it reads are the ones written under that lock; with the old
    /// read-before-lock order it read the stale limits before blocking and
    /// left the schedule on them.
    #[test]
    fn build_ended_reads_the_limits_under_the_state_lock() {
        let (_tmp, engine) = two_profile_engine();
        let ctx = start_held_build(&engine);
        std::thread::scope(|scope| {
            let state = engine.state();
            scope.spawn(move || ctx.build_ended());
            // Let the spawned thread reach the state lock (on the old
            // ordering, after it has already read the central settings).
            std::thread::sleep(Duration::from_millis(200));
            {
                let mut central = engine.central();
                central.settings.profile = Some("new".into());
                central.settings.discovery_cooldown_secs = 300;
                central.settings.discovery_cooldown_cap_secs = 3000;
            }
            drop(state);
        });
        assert_eq!(limits(&engine), (300, 3000));
    }
}
