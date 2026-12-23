use super::control_api::ControlTurn;
use super::pending_input::PendingKind;
use super::{MuxelApp, PopOut, popout_terminal_views};
use crate::i18n::{t, tf};
use gpui::{App, Context};
use muxel_terminal::TerminalSession;
use std::sync::Arc;
use uuid::Uuid;

impl MuxelApp {
    pub(super) fn live_sessions(
        &self,
        cx: &App,
    ) -> impl Iterator<Item = (Uuid, Arc<TerminalSession>)> {
        let popped = popout_terminal_views(&self.terminals, &self.popouts, PopOut::terminal_view)
            .map(|(iid, _, view)| (iid, view));
        self.terminals
            .iter()
            .chain(popped)
            .map(|(iid, view)| (*iid, view.read(cx).session().clone()))
    }

    pub(super) fn quit_pending_input_rows(&self, cx: &App) -> Vec<String> {
        self.pending_input_rows(cx, true)
    }

    pub(super) fn pending_restart_cancel_rows(&self, cx: &App) -> Vec<String> {
        self.pending_input_rows(cx, false)
    }

    fn pending_input_rows(&self, cx: &App, for_confirmation: bool) -> Vec<String> {
        let mut rows: Vec<_> = self
            .pending_inputs
            .pending()
            .into_iter()
            .map(|entry| {
                let operation = match entry.kind {
                    PendingKind::CtlSend => t("ctl send"),
                    PendingKind::CtlKeys => t("ctl keys or answer"),
                    PendingKind::AutoContinue => t("Auto-continue"),
                    PendingKind::WorkflowFix(_) => t("Workflow fix prompt"),
                    PendingKind::Dictation => t("Dictation"),
                    PendingKind::Upload => t("Upload paste"),
                    PendingKind::WakeSweep => t("Wake sweep"),
                };
                self.pending_input_row(&operation, entry.pane)
            })
            .collect();
        let mut terminal_rows = Vec::new();
        for (iid, session) in self.live_sessions(cx) {
            // Quitting also ends a launch task its agent hasn't begun. A pane
            // that is closing has already given its task up.
            let with_the_agent = for_confirmation
                && !self.is_closing(iid)
                && self
                    .control_turns
                    .get(&iid)
                    .is_some_and(ControlTurn::with_the_agent);
            if with_the_agent || session.pending_startup_input() {
                terminal_rows.push(self.pending_input_row(&t("Startup prompt"), Some(iid)));
            }
            if for_confirmation {
                for _ in 0..session.untracked_tmux_input_count() {
                    terminal_rows.push(self.pending_input_row(&t("Queued tmux input"), Some(iid)));
                }
            }
        }
        // For an abandoned Restart, these rows come from the actual interruption.
        if for_confirmation {
            for (&iid, ticket) in &self.terminal_launching {
                if ticket.has_pending_startup() {
                    terminal_rows.push(self.pending_input_row(&t("Startup prompt"), Some(iid)));
                }
            }
        }
        terminal_rows.sort_unstable();
        rows.extend(terminal_rows);
        rows
    }

    fn pending_input_row(&self, operation: &str, pane: Option<Uuid>) -> String {
        if let Some(instance) = pane.and_then(|iid| self.workspace.instance(iid)) {
            let name = instance.display_name();
            tf(
                "{operation}: {pane}",
                &[("operation", operation), ("pane", name)],
            )
        } else {
            operation.to_owned()
        }
    }

    pub(super) fn interrupt_pending_input(&mut self, cx: &mut Context<Self>) -> Vec<String> {
        let interrupted = self.pending_inputs.depart();
        if let Some(engine) = &mut self.workflow_engine {
            let now = super::unix_now();
            for entry in interrupted {
                if let PendingKind::WorkflowFix(ticket) = entry.kind {
                    engine.note_cancelled_fix(ticket, now);
                }
            }
        }
        let mut cancelled = Vec::new();
        for (&iid, ticket) in &mut self.terminal_launching {
            if ticket.interrupt_startup() {
                cancelled.push(iid);
            }
        }
        let mut cancelled_rows: Vec<_> = cancelled
            .into_iter()
            .map(|iid| self.pending_input_row(&t("Startup prompt"), Some(iid)))
            .collect();
        for (pane, session) in self.live_sessions(cx) {
            for _ in 0..session.interrupt_pending_input() {
                cancelled_rows.push(self.pending_input_row(&t("Queued tmux input"), Some(pane)));
            }
        }
        if let Some((recording, _pending)) = self.stt_recording.take() {
            cx.background_executor()
                .spawn(async move {
                    let _ = recording.stop();
                })
                .detach();
        }
        self.stt_state = super::SttState::Idle;
        self.stt_hold = false;
        cancelled_rows.sort_unstable();
        cancelled_rows
    }
}
