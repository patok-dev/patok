use patok_config::daemon_readout;
use patok_core::event::{AgentRole, AgentSlot, EngineEvent, Snapshot};
use patok_core::rejection::{BUILD_ALREADY_RUNNING, NO_PENDING_TASKS, NO_TASK_FILE};
use patok_providers::ProviderKind;
use tokio_util::sync::CancellationToken;

use super::state::{RunState, State};
use super::{AttachError, Attachment, Engine};
use crate::agents::Agent;
use crate::context::SessionContext;
use crate::session::{Session, SessionKind};
use crate::task_list::EditFailure;
use crate::taskfile::{MoveDirection, RemoveOutcome, TaskEditOutcome};
use crate::{QueueCreation, TASK_FILE};

/// Which `start_*` command is asking: the four entry points share one guard
/// preamble and differ only in the wording of two of its rejections (finding
/// 17 in docs/private/structure-review.md).
pub(crate) enum StartCommand {
    Build,
    AddTasks,
    QueueCreation,
    Discovery,
}

impl StartCommand {
    /// The rejection when a build session is active.
    pub(crate) fn running_rejection(self) -> &'static str {
        match self {
            Self::Build => BUILD_ALREADY_RUNNING,
            _ => "a build is running; wait for it to finish",
        }
    }

    /// The rejection when a planner session is active.
    pub(crate) fn planning_rejection(self) -> &'static str {
        match self {
            Self::AddTasks => "the planner is already running",
            _ => "tasks are being planned; wait for the planner to finish",
        }
    }
}

impl Engine {
    /// Records the task file as it is before an append-style run (a planner,
    /// queue-creation or discovery session) and installs the run's fresh
    /// cancel token on `state`: a missing file is created with a minimal
    /// header first (validated in T3.6), and the lock is held only for that
    /// read and released before the session runs, so an inject is never
    /// blocked by the run (T77.1). Errors are user-facing rejection
    /// reasons.
    fn prepare_task_file_run(
        &self,
        state: &mut State,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let before = self.inner.task_list.snapshot_before()?;
        state.cancel = cancel;
        Ok(before)
    }

    /// Returns the current state plus a live event feed for an attached shell.
    pub fn attach(&self) -> Result<Attachment, AttachError> {
        self.attach_as(false)
    }

    /// Like [`Engine::attach`], but the attachment does not count as an attached shell:
    /// it gets the snapshot and live feed without keeping the engine from idle-shutting-down.
    pub fn attach_observer(&self) -> Result<Attachment, AttachError> {
        self.attach_as(true)
    }

    fn attach_as(&self, observer: bool) -> Result<Attachment, AttachError> {
        let mut state = self.state();
        if !observer {
            state.attach_count += 1;
        }
        // The display fields and the settings readout come from the central config: a
        // settings swap holds this lock only briefly and never the state lock inside it,
        // so they are consistent.
        let (provider, model, settings, overrides, profiles, profile) = {
            let central = self.central();
            (
                central.provider_name.clone(),
                central.model.clone(),
                daemon_readout(&central.settings),
                central.overrides.clone(),
                central.profiles.clone(),
                central.settings.profile.clone(),
            )
        };
        // A missing task file leaves the queue as it is; start_build reports it.
        self.reconcile_locked(&mut state);
        let snapshot = Snapshot {
            project_dir: self.inner.config.project_dir.display().to_string(),
            phase: state.run.phase(),
            tasks: self.inner.task_list.tasks(),
            current_task: state.current_task.clone(),
            planning: state.run.is_planning(),
            discovering: state.run.is_discovering(),
            provider,
            model: model.unwrap_or_default(),
            settings,
            overrides,
            profiles,
            profile,
            pipeline: state.pipeline.clone(),
            model_catalog: state.model_catalog.values().cloned().collect(),
            // A shell that attaches while a soft stop is pending sees the
            // same pending state as the shell that requested it (D22.1).
            soft_stop_pending: state.stop.is_soft(),
            recent: state.recent.iter().cloned().collect(),
        };
        let events = self.inner.events.subscribe();
        drop(state);
        Ok(Attachment {
            snapshot,
            events,
            engine: self.clone(),
            observer,
        })
    }

    /// Starts the build on the first pending task. The session-level loop then continues with the next pending task after each finish until
    /// none remain, and in continuous mode runs one discovery round if the cooldown has
    /// elapsed. The central
    /// settings are snapshotted here and the whole session runs on that session
    /// context. Errors are user-facing rejection reasons.
    pub fn start_build(&self) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let ctx = self.session_context(cancel.clone())?;
        self.start_build_session(ctx, cancel)
    }

    /// [`Engine::start_build`] with this one session in sprint mode; the saved and
    /// central run mode stay as they are. With `profile`, the session runs on that
    /// profile instead of the configured one (see
    /// [`Engine::profile_session_context`]); nothing is persisted.
    pub fn start_sprint_build(&self, profile: Option<&str>) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let ctx = match profile {
            Some(profile) => {
                // A busy engine wins over every other refusal, including an
                // unknown profile name: the running build is left alone.
                Self::check_start(&self.state(), StartCommand::Build)?;
                self.profile_session_context(profile, cancel.clone())?
                    .with_sprint_mode()
            }
            None => self.session_context(cancel.clone())?.with_sprint_mode(),
        };
        self.start_build_session(ctx, cancel)
    }

    /// The shared body of the build starts, on the session context `ctx`.
    fn start_build_session(
        &self,
        mut ctx: SessionContext,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let path = self.inner.task_list.path();
        // The rejection is decided here but only returned after
        // `check_start`, so a busy engine still wins over it.
        let pending = match self.inner.task_list.next_pending() {
            Ok(task) => task.ok_or_else(|| format!("{NO_PENDING_TASKS} in {TASK_FILE}")),
            // A headless --profile run: the profile name is already
            // validated, and a missing task file gets its own rejection so
            // the driver can tell it apart from a file that was read and
            // holds nothing runnable. Every other read error still fails
            // the start.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && ctx.profile_pinned() => {
                Err(format!("{NO_TASK_FILE}: {TASK_FILE} does not exist"))
            }
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let mut state = self.state();
        Self::check_start(&state, StartCommand::Build)?;
        let task = pending?;

        // Create both directories before any state changes, so a filesystem
        // failure rejects the start without leaving a half-started session.
        let session_name = crate::history::session_dir_name();
        let history_root = crate::history::resolve_root(ctx.settings(), ctx.data_dir());
        let session_path = crate::history::ensure_session_dir(&history_root, &session_name)
            .map_err(|e| e.to_string())?;
        let task_timestamp = crate::artifact::unix_now().as_millis() as u64;
        let task_dir_name = crate::history::task_dir_name(&task.id, task_timestamp);
        let task_path = crate::history::ensure_task_dir(&session_path, &task_dir_name)
            .map_err(|e| e.to_string())?;
        ctx = ctx.with_session_path(session_path.clone());

        state.cancel = cancel.clone();
        // A new session starts a new groupwise-review group: the same leading number recurring after a different task ran
        // starts a fresh group with a fresh base, and an interrupted group
        // resumes through the open-group record (see `BuildPipeline::note_group`).
        state.group_number = None;
        state.group_base = None;
        state.current_task = Some(task.id.clone());
        state.current_task_dir = Some(task_path.clone());
        // Hold the session's profile for the discovery-schedule rule: while
        // the build runs, a central profile change waits for the session's
        // task or group boundary instead of reconfiguring the schedule now
        // (T15.2). A pinned-profile session (a headless --profile run) holds
        // nothing: the shared schedule keeps following the central profile,
        // and build_ended must not apply the session's profile afterwards.
        state.build_profile = (!ctx.profile_pinned()).then(|| ctx.settings().profile.clone());

        // Emit session open marker and run retention pruning before first event
        let retention_tasks = ctx.settings().history_retention_tasks;
        let retention_days = ctx.settings().history_retention_days;
        self.emit_history_msg_locked(
            &mut state,
            crate::history::HistoryMsg::SessionOpen {
                path: session_path.clone(),
            },
        );
        // Run retention pruning at session open
        let _ = crate::history::prune(
            &history_root,
            retention_tasks,
            retention_days,
            Some(&session_name),
        );

        let run = state.run.build_started();
        self.apply_run_state(&mut state, run);

        // Emit task open marker before TaskStarted
        self.emit_history_msg_locked(
            &mut state,
            crate::history::HistoryMsg::TaskOpen { path: task_path },
        );

        self.emit_locked(
            &mut state,
            EngineEvent::TaskStarted {
                id: task.id.clone(),
                description: task.description.clone(),
            },
        );
        self.task_tiles_started_locked(&mut state);
        drop(state);

        tokio::spawn(async move {
            Session::new(SessionKind::Build { first: task }, ctx)
                .run()
                .await
        });
        Ok(())
    }

    /// Starts one planner session that appends tasks for `request` to the task file.
    /// Errors are user-facing rejection reasons.
    pub fn start_add_tasks(&self, request: &str) -> Result<(), String> {
        let request = request.trim();
        if request.is_empty() {
            return Err("the request is empty".into());
        }
        let cancel = CancellationToken::new();
        let mut ctx = self.session_context(cancel.clone())?;
        let mut state = self.state();
        Self::check_start(&state, StartCommand::AddTasks)?;

        let before = self.prepare_task_file_run(&mut state, cancel)?;

        // Generate session directory name and ensure it exists
        let session_name = crate::history::session_dir_name();
        let history_root = crate::history::resolve_root(ctx.settings(), ctx.data_dir());
        let session_path = crate::history::ensure_session_dir(&history_root, &session_name)
            .map_err(|e| e.to_string())?;

        // Emit session open marker and run retention pruning before first event
        let retention_tasks = ctx.settings().history_retention_tasks;
        let retention_days = ctx.settings().history_retention_days;
        self.emit_history_msg_locked(
            &mut state,
            crate::history::HistoryMsg::SessionOpen {
                path: session_path.clone(),
            },
        );
        let _ = crate::history::prune(
            &history_root,
            retention_tasks,
            retention_days,
            Some(&session_name),
        );

        // Set session path in context for task open/close markers
        ctx = ctx.with_session_path(session_path);

        // Build the planner agent and its prompt before announcing (T12.1), so
        // the announced prompt equals the sent one; the built prompt travels
        // with the session kind so the step does not rebuild it.
        let agent = crate::agents::AppendPlannerAgent::new(
            request,
            crate::task_list::file::last_group(&before),
        );
        let prompt = crate::step::agent_run::AgentPrompt::of(&agent);

        // The planner announces itself before the planning flag flips (T24.1),
        // so the shell's header and output frame title show the Planner from
        // the moment the run starts.
        let (role_provider, role_model) = ctx.for_role(AgentRole::Planner);
        let start = self.announce_session_locked(
            &mut state,
            AgentRole::Planner,
            role_provider.slug(),
            role_model.as_deref(),
            &prompt.prompt,
            None,
        );
        state.run = state.run.planning_started();
        self.emit_locked(&mut state, EngineEvent::PlanningChanged { planning: true });
        drop(state);

        tokio::spawn(async move {
            Session::new(
                SessionKind::AddTasks {
                    prompt,
                    before,
                    start,
                },
                ctx,
            )
            .run()
            .await
        });
        Ok(())
    }

    /// Starts one research queue-creation run (T69.1): the research agent
    /// investigates the project and appends the resulting tasks to the task
    /// file. Errors are user-facing rejection reasons.
    pub fn start_queue_creation(&self, kind: QueueCreation) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let mut ctx = self.session_context(cancel.clone())?;
        let mut state = self.state();
        Self::check_start(&state, StartCommand::QueueCreation)?;
        let before = self.prepare_task_file_run(&mut state, cancel)?;

        // Generate session directory name and ensure it exists
        let session_name = crate::history::session_dir_name();
        let history_root = crate::history::resolve_root(ctx.settings(), ctx.data_dir());
        let session_path = crate::history::ensure_session_dir(&history_root, &session_name)
            .map_err(|e| e.to_string())?;

        // Emit session open marker and run retention pruning before first event
        let retention_tasks = ctx.settings().history_retention_tasks;
        let retention_days = ctx.settings().history_retention_days;
        self.emit_history_msg_locked(
            &mut state,
            crate::history::HistoryMsg::SessionOpen {
                path: session_path.clone(),
            },
        );
        let _ = crate::history::prune(
            &history_root,
            retention_tasks,
            retention_days,
            Some(&session_name),
        );

        // Set session path in context for task open/close markers
        ctx = ctx.with_session_path(session_path);

        // Compute slot before taking the guard to avoid deadlock
        // In a fan-out, agent 1 was already announced, so its finished event matches.
        let fanout = ctx.has_fanout(AgentRole::Research);
        let slot = fanout.then_some(AgentSlot::Agent(1));

        // Build the opening agent's prompt before announcing (T12.1), so the
        // announced prompt equals the sent one. The same helper the step paths
        // use keeps the two from drifting.
        let opening = crate::step::queue_research::opening_agent(kind, fanout);
        let opening_prompt = opening.user_prompt();

        // The research agent announces itself before the planning flag flips,
        // so the shell's header and output frame title show Research from the
        // moment the run starts (T24.1).
        let (role_provider, role_model) = ctx.for_role(AgentRole::Research);
        let start = self.announce_session_locked(
            &mut state,
            AgentRole::Research,
            role_provider.slug(),
            role_model.as_deref(),
            &opening_prompt,
            slot,
        );
        state.run = state.run.planning_started();
        self.emit_locked(&mut state, EngineEvent::PlanningChanged { planning: true });
        drop(state);

        tokio::spawn(async move {
            Session::new(
                SessionKind::QueueCreation {
                    kind,
                    before,
                    start,
                },
                ctx,
            )
            .run()
            .await
        });
        Ok(())
    }

    /// Discovers one provider's models on demand (T8.1): the settings overlay's model
    /// picker asks when it opens for a provider whose catalog is missing, not discovered or
    /// failed. The claim follows the saved-settings rule (`discover_unclaimed`), so a Ready
    /// or Pending catalog starts nothing and a fresh ModelCache entry is served without the
    /// harness. Errors are user-facing rejection reasons.
    pub fn discover_models(&self, provider: &str) -> Result<(), String> {
        let kind = ProviderKind::parse(provider)
            .ok_or_else(|| format!("unknown provider {provider:?}"))?;
        if !kind.info().supports_model_selection {
            return Err(format!("{} has no model discovery", kind.info().slug));
        }
        self.discover_unclaimed(self.state(), [kind]);
        Ok(())
    }

    /// Starts one discovery session that scans the project for follow-up work and appends
    /// `D`-prefixed tasks to the task file. Errors are user-facing
    /// rejection reasons.
    pub fn start_discovery(&self) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let mut ctx = self.session_context(cancel.clone())?;
        let mut state = self.state();
        Self::check_start(&state, StartCommand::Discovery)?;

        let before = self.prepare_task_file_run(&mut state, cancel)?;

        // Generate session directory name and ensure it exists
        let session_name = crate::history::session_dir_name();
        let history_root = crate::history::resolve_root(ctx.settings(), ctx.data_dir());
        let session_path = crate::history::ensure_session_dir(&history_root, &session_name)
            .map_err(|e| e.to_string())?;

        // Emit session open marker and run retention pruning before first event
        let retention_tasks = ctx.settings().history_retention_tasks;
        let retention_days = ctx.settings().history_retention_days;
        self.emit_history_msg_locked(
            &mut state,
            crate::history::HistoryMsg::SessionOpen {
                path: session_path.clone(),
            },
        );
        let _ = crate::history::prune(
            &history_root,
            retention_tasks,
            retention_days,
            Some(&session_name),
        );

        // Set session path in context for task open/close markers
        ctx = ctx.with_session_path(session_path);

        state.run = state.run.discovery_started();
        self.emit_locked(
            &mut state,
            EngineEvent::DiscoveryChanged { discovering: true },
        );
        self.refresh_pipeline_locked(&mut state);
        drop(state);

        tokio::spawn(async move {
            Session::new(SessionKind::Discovery { before }, ctx)
                .run()
                .await
        });
        Ok(())
    }

    /// Injects `text` as the next task line of the task file (T77.1): the
    /// confirmed text is normalized into a well-formed unchecked task line
    /// -- the `- [ ] ` checkbox and a fresh `T<N>.1:` id added when missing,
    /// `N` one past the file's highest group number (`T`, `R` and `D` tasks
    /// count alike), an already well-formed
    /// line kept as it is -- then written as one atomic append under the
    /// task-file lock, the same lock the engine's own rewrites take, and
    /// free for the whole duration of every agent session, followed by an
    /// immediate reconcile, so the new line reaches the in-memory queue and
    /// the attached shells right away, without waiting for the mtime poll.
    /// The exact chunk written is recorded in the task list's
    /// injected-chunk ledger, which the next append-style check drains.
    /// Accepted in every engine state (nothing about the running task
    /// changes: `reconcile` protects it, and the queue only picks the line
    /// up when it starts its next task). Errors are user-facing rejection
    /// reasons.
    pub async fn inject_task(&self, text: &str) -> Result<(), String> {
        if text.trim().is_empty() {
            return Err("the task line is empty".into());
        }
        // The modal's shared input accepts multi-line text (a paste), but one inject is always one task line: a line break in
        // the text would land the lines after the first as raw text in
        // TASKS.md. The trimmed check lets a trailing line break through.
        if text.trim().contains('\n') {
            return Err("the task line must be a single line".into());
        }
        self.inner.task_list.inject(text).await?;
        self.reconcile();
        Ok(())
    }

    /// Removes the task line with the given id from the task file (T98.1).
    /// The engine is the only place where "in progress" exists -- it lives in
    /// `current_task`, not in the file -- so the CLI routes removal through
    /// this method while an engine runs: the current (in-progress) task and
    /// completed tasks are refused, and the removal itself runs under the
    /// task-file lock, the same lock the engine's own rewrites take, followed
    /// by an immediate reconcile, so the line leaves the in-memory queue and
    /// reaches the attached shells right away. Accepted in every engine
    /// state: removing a *pending* task while a build runs is required
    /// behavior, and the running and completed tasks are protected anyway.
    /// Known race, same class as the add/inject race: the Session's
    /// next-task pick loads the file without the lock, so a start concurrent with a
    /// removal can still pick the removed task; the consequence is the
    /// session's commit step `write_progress` reporting a missing line, a
    /// documented no-op warning. Other pending tasks may be renumbered and a
    /// `## ` heading left empty is pruned; the reconcile that follows picks
    /// up the new ids. An accepted removal during a planner, queue-creation
    /// or discovery run survives that run's post-session append check and any
    /// restore -- the run's recorded baseline and injected-chunk ledger are
    /// rebased by the removal -- while the agent's own changes to existing
    /// lines are still rejected. Errors are user-facing rejection reasons.
    pub async fn remove_task(&self, id: &str) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("the task id is empty".into());
        }
        let path = self.inner.task_list.path();
        // `current_task` is read under the task-file lock, which shrinks the
        // race window against the Session's next-task pick (see above); it
        // also keeps the running task out of the renumbering.
        let running = || self.state().current_task.clone();
        match self.inner.task_list.remove(id, running).await {
            Ok(None) => {
                return Err(format!(
                    "task {id} is in progress; wait for it to finish before removing it"
                ));
            }
            Ok(Some(RemoveOutcome::Removed)) => {}
            Ok(Some(RemoveOutcome::Completed)) => {
                return Err(format!("task {id} is completed and cannot be removed"));
            }
            Ok(Some(RemoveOutcome::NotFound)) => {
                return Err(format!("no task with id {id} in {TASK_FILE}"));
            }
            Err(e) => {
                return Err(format!("cannot update {}: {e}", path.display()));
            }
        }
        self.reconcile();
        Ok(())
    }

    /// The guard of a pending-task edit (T2.3), run inside the task-file lock:
    /// refuses while a planner or discovery run is active -- their validators
    /// require the existing file content byte-identical and a rejection
    /// restores the old file, undoing the edit -- else returns the running
    /// task id. Takes the state lock under the file lock, like `remove_task`'s
    /// closure.
    fn edit_guard(&self) -> Result<Option<String>, String> {
        let state = self.state();
        match state.run {
            RunState::Planning => {
                Err("tasks are being planned; wait for the planner to finish".into())
            }
            RunState::Discovering | RunState::SessionDiscovery => {
                Err("a discovery round is running; wait for it to finish".into())
            }
            RunState::Idle | RunState::Running => Ok(state.current_task.clone()),
        }
    }

    /// Serves the `EditTask` command: replaces a pending task's description.
    /// Runs under the task-file lock with the running-task and
    /// planner/discovery checks inside the lock; the running and completed
    /// tasks are refused, the write is atomic and an immediate reconcile
    /// follows, so `TasksChanged` reaches the shells. Refused while a planner
    /// or discovery run is active (a rejected run would restore the old file
    /// and undo the edit); accepted while a build runs. Known races, same
    /// class as `remove_task`: the Session's next-task pick loads the file
    /// without the lock, and a gap discovery round reads its baseline just
    /// before it enters its state, so an edit in that window is not refused.
    /// Errors are user-facing rejection reasons.
    pub async fn edit_task(&self, id: &str, description: &str) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("the task id is empty".into());
        }
        let description = description.trim();
        if description.is_empty() {
            return Err("the task description is empty".into());
        }
        if description.contains('\n') {
            return Err("the task description must be a single line".into());
        }
        let path = self.inner.task_list.path();
        let guard = || self.edit_guard();
        match self.inner.task_list.edit_task(id, description, guard).await {
            Ok(()) => {}
            Err(EditFailure::Refused(reason)) => return Err(reason),
            Err(EditFailure::Outcome(TaskEditOutcome::Running)) => {
                return Err(format!(
                    "task {id} is in progress; wait for it to finish before editing it"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::Completed)) => {
                return Err(format!("task {id} is completed and cannot be edited"));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::NotFound)) => {
                return Err(format!("no task with id {id} in {TASK_FILE}"));
            }
            // `Ok` is never returned as an error; folding it in keeps the match exhaustive.
            Err(EditFailure::Outcome(TaskEditOutcome::Invalid | TaskEditOutcome::Ok)) => {
                return Err(
                    "the task description must be a single line and must not start \
                            with a progress token"
                        .into(),
                );
            }
            Err(EditFailure::Io(e)) => {
                return Err(format!("cannot update {}: {e}", path.display()));
            }
        }
        self.reconcile();
        Ok(())
    }

    /// Serves the `MoveTask` command: moves a pending task up or down by
    /// swapping it with its neighbour. Locking, refusals, atomic write and
    /// reconcile are as for `edit_task`. Pending ids are renumbered, and a
    /// move across a group boundary joins the neighbour's group. The
    /// in-progress task, or its group, and completed tasks are never
    /// touched. Errors are user-facing rejection reasons.
    pub async fn move_task(&self, id: &str, direction: MoveDirection) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("the task id is empty".into());
        }
        let path = self.inner.task_list.path();
        let guard = || self.edit_guard();
        match self.inner.task_list.move_task(id, direction, guard).await {
            Ok(new_id) => tracing::debug!("moved task {id} {direction:?} to {new_id}"),
            Err(EditFailure::Refused(reason)) => return Err(reason),
            Err(EditFailure::Outcome(TaskEditOutcome::Running)) => {
                return Err(format!(
                    "task {id} cannot be moved: the move would touch the in-progress task or its group"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::Completed)) => {
                return Err(format!(
                    "task {id} cannot be moved: it, the task it would pass, or the group it would join is completed"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::NotFound)) => {
                return Err(format!("no task with id {id} in {TASK_FILE}"));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::Invalid | TaskEditOutcome::Ok)) => {
                let side = match direction {
                    MoveDirection::Up => "above",
                    MoveDirection::Down => "below",
                };
                return Err(format!("task {id} has no task {side} it to swap with"));
            }
            Err(EditFailure::Io(e)) => {
                return Err(format!("cannot update {}: {e}", path.display()));
            }
        }
        self.reconcile();
        Ok(())
    }

    /// Serves the `IndentTask` command: moves a pending task to the end of
    /// the previous group. Locking, refusals, atomic write and reconcile are
    /// as for `edit_task`. Pending ids are renumbered. The in-progress task,
    /// its group and completed tasks are never touched. Errors are
    /// user-facing rejection reasons.
    pub async fn indent_task(&self, id: &str) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("the task id is empty".into());
        }
        let path = self.inner.task_list.path();
        let guard = || self.edit_guard();
        match self.inner.task_list.indent_task(id, guard).await {
            Ok(new_id) => tracing::debug!("indented task {id} to {new_id}"),
            Err(EditFailure::Refused(reason)) => return Err(reason),
            Err(EditFailure::Outcome(TaskEditOutcome::Running)) => {
                return Err(format!(
                    "task {id} cannot be indented: the change would touch the in-progress task or its group"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::Completed)) => {
                return Err(format!(
                    "task {id} cannot be indented: it, a task it would pass, or the group it would join is completed"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::NotFound)) => {
                return Err(format!("no task with id {id} in {TASK_FILE}"));
            }
            // `Ok` is never returned as an error.
            Err(EditFailure::Outcome(TaskEditOutcome::Invalid | TaskEditOutcome::Ok)) => {
                return Err(format!("task {id} has no previous group to join"));
            }
            Err(EditFailure::Io(e)) => {
                return Err(format!("cannot update {}: {e}", path.display()));
            }
        }
        self.reconcile();
        Ok(())
    }

    /// Serves the `OutdentTask` command: splits a pending task and the tasks
    /// after it in its group into a new group directly after it; later groups
    /// shift up. Locking, refusals, atomic write and reconcile are as for
    /// `edit_task`. The in-progress task, its group and completed tasks are
    /// never touched. Errors are user-facing rejection reasons.
    pub async fn outdent_task(&self, id: &str) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("the task id is empty".into());
        }
        let path = self.inner.task_list.path();
        let guard = || self.edit_guard();
        match self.inner.task_list.outdent_task(id, guard).await {
            Ok(new_id) => tracing::debug!("outdented task {id} to {new_id}"),
            Err(EditFailure::Refused(reason)) => return Err(reason),
            Err(EditFailure::Outcome(TaskEditOutcome::Running)) => {
                return Err(format!(
                    "task {id} cannot be outdented: the change would touch the in-progress task or its group"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::Completed)) => {
                return Err(format!(
                    "task {id} cannot be outdented: it or a task after it is completed"
                ));
            }
            Err(EditFailure::Outcome(TaskEditOutcome::NotFound)) => {
                return Err(format!("no task with id {id} in {TASK_FILE}"));
            }
            // `Ok` is never returned as an error. A `u64` major overflow also
            // maps here but cannot happen in practice.
            Err(EditFailure::Outcome(TaskEditOutcome::Invalid | TaskEditOutcome::Ok)) => {
                return Err(format!(
                    "task {id} is the first task of its group; there is nothing to split off"
                ));
            }
            Err(EditFailure::Io(e)) => {
                return Err(format!("cannot update {}: {e}", path.display()));
            }
        }
        self.reconcile();
        Ok(())
    }
}
