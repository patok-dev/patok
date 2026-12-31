use patok_core::event::{EngineEvent, NoticeLevel};
use tokio::sync::Notify;

use super::Engine;

/// A pending stop: no new unit of work starts. A soft stop (`Soft`) is
/// cancellable by [`Engine::cancel_soft_stop`]; a NOW stop (`Now`) already
/// cancelled the running agent and is not. Both are released by
/// [`Engine::end_stop`] once the loop has wound down; the process exits only
/// for a NOW stop requested while idle (the plain quit), a signal, or the
/// idle timeout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stop {
    #[default]
    None,
    /// A soft stop is pending.
    Soft,
    /// A NOW stop is pending.
    Now,
}

impl Stop {
    /// The stop a request marks given the current state: a NOW stop stays
    /// NOW until [`Engine::end_stop`] releases it, so a soft request during
    /// one changes nothing; a NOW request replaces a pending soft stop;
    /// otherwise the request marks its own scope.
    fn requested(self, now: bool) -> Self {
        if now || self == Self::Now {
            Self::Now
        } else {
            Self::Soft
        }
    }

    /// Whether a stop is pending: no new unit of work starts.
    pub(crate) fn is_pending(self) -> bool {
        self != Self::None
    }

    /// Whether the pending stop is a cancellable soft stop.
    pub(crate) fn is_soft(self) -> bool {
        self == Self::Soft
    }
}

impl Engine {
    /// Emits the soft-stop state change to the attached shells (D22.1) when
    /// the pending stop's softness flipped under the state lock. Only soft
    /// transitions are broadcast: a NOW stop is always requested through the
    /// requesting shell's own shutdown stream, which drives that shell's
    /// state, and every shell sees the engine return to idle through the
    /// phase events; a soft stop, in contrast, stays pending across the
    /// running task's end and can be cancelled by any shell, so every
    /// attached shell -- a second shell, or one that attaches mid-stop --
    /// must learn when it starts and ends.
    fn emit_soft_stop_changed_locked(&self, state: &mut super::state::State, pending: bool) {
        self.emit_locked(state, EngineEvent::SoftStopChanged { pending });
    }

    /// Requests a stop: no new unit of work starts. A running task finishes first
    /// unless `now`, which kills the agent. Neither scope quits the process: a
    /// soft stop (`now` false) and a NOW stop on a busy engine are both
    /// interrupt-stops -- the engine returns to its idle state and keeps serving
    /// once [`Engine::end_stop`] releases the stop. The process exits only for a
    /// NOW stop requested while idle (the plain quit), a signal, or the idle
    /// timeout, which cancel the shutdown token directly.
    pub fn request_stop(&self, now: bool) {
        let mut state = self.state();
        let was_soft = state.stop.is_soft();
        state.stop = state.stop.requested(now);
        let is_soft = state.stop.is_soft();
        // A repeated soft request, a soft request during a NOW stop (which
        // changes nothing and emits nothing) and a NOW stop with no soft
        // stop pending change no soft state, so they emit nothing; a NOW
        // request that replaces a pending soft stop ends it for every shell.
        if was_soft != is_soft {
            self.emit_soft_stop_changed_locked(&mut state, is_soft);
        }
        if now {
            state.cancel.cancel();
        }
    }

    /// Releases a stop once the loop has wound down (the running task finished
    /// or was cancelled, and nothing new started): new units of work --
    /// StartBuild, AddTasks, RunDiscovery -- are accepted again. Both scopes
    /// end here; only the shutdown handshake calls this. The stop stays set
    /// until the engine has actually gone idle, otherwise a command could
    /// sneak a new run in mid-wind-down.
    pub fn end_stop(&self) {
        let mut state = self.state();
        let was_soft = state.stop.is_soft();
        state.stop = Stop::None;
        // Only a soft stop's end is broadcast; a NOW stop never announced
        // itself (see `emit_soft_stop_changed_locked`).
        if was_soft {
            self.emit_soft_stop_changed_locked(&mut state, false);
        }
    }

    /// Notified when a pending soft stop is cancelled; the shutdown handshake
    /// selects on this so its stream ends with a cancelled update instead of
    /// lingering until the whole build finishes.
    pub fn soft_stop_cancelled(&self) -> &Notify {
        &self.inner.soft_stop_cancelled
    }

    /// Cancels a pending soft stop: the build loop continues with the next
    /// pending task once the running task finishes, and the engine returns to
    /// normal RUNNING operation. The state change is broadcast to attached
    /// shells as an info notice. Errors are user-facing command errors, for
    /// the `CancelSoftStop` command with no soft stop pending.
    pub fn cancel_soft_stop(&self) -> Result<(), String> {
        let mut state = self.state();
        if !state.stop.is_soft() {
            return Err("no soft stop is pending".into());
        }
        state.stop = Stop::None;
        // Every attached shell clears its pending soft-stop state (D22.1),
        // not only the shell that asked for the cancel.
        self.emit_soft_stop_changed_locked(&mut state, false);
        self.emit_locked(
            &mut state,
            EngineEvent::Notice {
                level: NoticeLevel::Info,
                text: "Soft stop cancelled -- the build loop continues with the next task.".into(),
            },
        );
        drop(state);
        self.inner.soft_stop_cancelled.notify_waiters();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_distinguish_a_soft_stop_from_an_interrupt() {
        // A soft stop is pending and cancellable.
        assert!(Stop::None.requested(false).is_pending());
        assert!(Stop::None.requested(false).is_soft());
        // A NOW stop is pending but not cancellable.
        assert!(Stop::None.requested(true).is_pending());
        assert!(!Stop::None.requested(true).is_soft());
        // No stop is neither.
        assert!(!Stop::None.is_pending());
        assert!(!Stop::None.is_soft());
        // A NOW stop is sticky until `end_stop`: a soft request during it
        // changes nothing, while a NOW request replaces a pending soft stop.
        assert_eq!(Stop::Now.requested(false), Stop::Now);
        assert_eq!(Stop::Now.requested(true), Stop::Now);
        assert_eq!(Stop::Soft.requested(true), Stop::Now);
        assert_eq!(Stop::Soft.requested(false), Stop::Soft);
    }
}
