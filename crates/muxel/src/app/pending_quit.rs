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
            if session.pending_startup_input() {
                terminal_rows.push(self.pending_input_row(&t("Startup prompt"), Some(iid)));
            }
            for _ in 0..session.untracked_tmux_input_count() {
                terminal_rows.push(self.pending_input_row(&t("Queued tmux input"), Some(iid)));
            }
        }
        for (&iid, ticket) in &self.terminal_launching {
            if ticket.pending_startup.unwrap_or_else(|| {
                ticket
                    .startup
                    .as_ref()
                    .is_some_and(|owner| owner.is_pending())
            }) {
                terminal_rows.push(self.pending_input_row(&t("Startup prompt"), Some(iid)));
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

    pub(super) fn interrupt_pending_input(&mut self, cx: &mut Context<Self>) {
        let interrupted = self.pending_inputs.depart();
        if let Some(engine) = &mut self.workflow_engine {
            let now = super::unix_now();
            for entry in interrupted {
                if let PendingKind::WorkflowFix(ticket) = entry.kind {
                    engine.note_cancelled_fix(ticket, now);
                }
            }
        }
        for (_, session) in self.live_sessions(cx) {
            session.interrupt_pending_input();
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
    }
}
