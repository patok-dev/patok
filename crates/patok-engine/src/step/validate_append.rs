//! The shared post-run check of the append-style runs.

use patok_core::event::{AgentRole, NoticeLevel};

use crate::context::SessionContext;
use crate::task_list::{AppendMode, AppendRejection};

/// The shared post-run check of an append-style run (T180.4, section 9 of
/// docs/private/engine-restructure.md): the validation the planner,
/// queue-creation and discovery runs share after their session. This step
/// runs no agent.
pub(crate) struct ValidateAppendStep<'a> {
    ctx: &'a SessionContext,
}

impl<'a> ValidateAppendStep<'a> {
    pub(crate) fn new(ctx: &'a SessionContext) -> Self {
        Self { ctx }
    }

    /// The shared post-run check of an append-style run: the whole check --
    /// read, validate and, on a violation, restore, with the lines injected
    /// through `inject_task` during the session kept out of the accounting
    /// (T77.1) -- runs in the task list under its file lock. On violation an
    /// error is reported; otherwise the number of tasks added is. Returns
    /// the IDs that were appended, or the rejection reason on a violation
    /// (the queue-creation run saves its research report only on a pass, so
    /// a rejected run re-runs). Recording the appended IDs as this session's
    /// UI-added task IDs is the caller's decision (`record_ui_added`).
    pub(crate) async fn run(
        &self,
        before: &str,
        mode: AppendMode,
        role: AgentRole,
        record_ui_added: bool,
    ) -> Result<Vec<String>, String> {
        match self.ctx.check_appended(before, mode, role).await {
            Ok(ids) => {
                if record_ui_added {
                    self.ctx.record_ui_added(&ids);
                }
                match ids.len() {
                    0 => self.ctx.notice(NoticeLevel::Info, "No tasks added."),
                    1 => self.ctx.notice(NoticeLevel::Info, "1 task added."),
                    n => self
                        .ctx
                        .notice(NoticeLevel::Info, format!("{n} tasks added.")),
                }
                Ok(ids)
            }
            Err(rejection) => {
                self.report_rejection(role, &rejection);
                Err(rejection.reason)
            }
        }
    }

    /// The check-only variant for a round that did not run to completion
    /// (error, cancelled or failed): the same read, validate and, on a
    /// violation, restore as [`run`], but silent on a pass -- a failed round
    /// with an untouched file reports nothing -- and it records no UI-added
    /// IDs. The caller still treats the round as not completed.
    pub(crate) async fn run_unfinished(&self, before: &str, mode: AppendMode, role: AgentRole) {
        if let Err(rejection) = self.ctx.check_appended(before, mode, role).await {
            self.report_rejection(role, &rejection);
        }
    }

    /// The rejection notice of a failed check: the reason, and whether the
    /// previous task file was restored.
    fn report_rejection(&self, role: AgentRole, rejection: &AppendRejection) {
        let restored = if rejection.restored {
            "the previous task file was restored"
        } else {
            "restoring the previous task file failed"
        };
        self.ctx.notice(
            NoticeLevel::Error,
            format!("{role} result rejected: {}; {restored}.", rejection.reason),
        );
    }
}
