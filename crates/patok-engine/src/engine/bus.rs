use std::time::Instant;

use patok_core::event::{
    AgentEvent, AgentRole, AgentSlot, EngineEvent, NoticeLevel, SessionOutcome,
};

use super::Engine;
use super::state::State;
use crate::artifact;

/// Events kept for replay to a reattaching shell.
const RECENT_LIMIT: usize = 2000;

impl Engine {
    /// Records the event for replay and pushes it to all attached shells, atomically with
    /// respect to [`Engine::attach`] so a snapshot never misses or duplicates an event.
    pub(crate) fn emit_locked(&self, state: &mut State, event: EngineEvent) {
        match (&event, state.recent.back_mut()) {
            (
                EngineEvent::Agent {
                    event: AgentEvent::TextDelta { text },
                    slot,
                    ..
                },
                Some(EngineEvent::Agent {
                    event: AgentEvent::TextDelta { text: last },
                    slot: last_slot,
                    ..
                }),
            ) if *slot == *last_slot => last.push_str(text),
            _ => {
                if state.recent.len() == RECENT_LIMIT {
                    state.recent.pop_front();
                }
                state.recent.push_back(event.clone());
            }
        }
        // No receiver is normal: nobody is attached.
        let _ = self.inner.events.send(event.clone());

        // Send to history writer if available
        if let Some(sender) = &self.inner.history_sender {
            let msg = crate::history::HistoryMsg::Event(event);
            let _ = sender.send(msg);
        }
    }

    pub(crate) fn emit(&self, event: EngineEvent) {
        let mut state = self.state();
        self.emit_locked(&mut state, event);
    }

    /// Sends a `HistoryMsg` to the history writer under the state lock.
    /// This is the atomic counterpart to `emit_locked` for history-specific messages.
    pub(crate) fn emit_history_msg_locked(
        &self,
        _state: &mut State,
        msg: crate::history::HistoryMsg,
    ) {
        if let Some(sender) = &self.inner.history_sender {
            let _ = sender.send(msg);
        }
    }

    pub(crate) fn notice(&self, level: NoticeLevel, text: impl Into<String>) {
        self.emit(EngineEvent::Notice {
            level,
            text: text.into(),
        });
    }

    /// Announces `role`'s agent as the engine's active agent, carrying the session's
    /// engine-recorded start (T42.1) and its exact user prompt (T12.1), and
    /// returns the instant the session's duration is measured from.
    pub(crate) fn announce_session(
        &self,
        role: AgentRole,
        provider: &str,
        model: Option<&str>,
        prompt: &str,
        slot: Option<AgentSlot>,
    ) -> Instant {
        let mut state = self.state();
        self.announce_session_locked(&mut state, role, provider, model, prompt, slot)
    }

    /// [`Engine::announce_session`] under an already-held state lock: announces
    /// `role`'s agent as the active agent before a run's state flag flips, so the
    /// shell can label the run from the moment it starts. The starting line
    /// (T78.1) names the provider and model the run itself uses, so a settings
    /// change mid-run cannot mislabel a later run. The wire boundary: the
    /// event's `agent` field carries the role's spelling. `prompt` (T12.1) is
    /// the exact user prompt the session is sent; the shell prints it in the
    /// notice colour directly after the started line.
    pub(crate) fn announce_session_locked(
        &self,
        state: &mut State,
        role: AgentRole,
        provider: &str,
        model: Option<&str>,
        prompt: &str,
        slot: Option<AgentSlot>,
    ) -> Instant {
        self.emit_locked(
            state,
            EngineEvent::AgentStarted {
                agent: role.as_str().to_string(),
                provider: provider.to_string(),
                model: model.map(str::to_string),
                prompt: prompt.to_string(),
                slot,
            },
        );
        let started_ms = artifact::unix_now().as_millis() as u64;
        self.emit_locked(
            state,
            EngineEvent::AgentChanged {
                agent: role.as_str().to_string(),
                started_ms,
            },
        );
        Instant::now()
    }

    /// Pushes one agent session's end to the attached shells and the replayed
    /// recent events: the agent type name, how it ended and the total duration
    /// measured from `start` (T42.1).
    pub(crate) fn finish_session(
        &self,
        role: AgentRole,
        start: Instant,
        outcome: SessionOutcome,
        slot: Option<AgentSlot>,
    ) {
        self.emit(EngineEvent::AgentFinished {
            agent: role.as_str().to_string(),
            outcome,
            duration_ms: start.elapsed().as_millis() as u64,
            slot,
        });
    }
}
