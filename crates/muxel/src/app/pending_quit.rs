use super::control_api::ControlTurn;
use super::pending_input::PendingKind;
use super::{ConfirmAction, MuxelApp, PopOut, popout_terminal_views};
use crate::i18n::{t, tf};
use gpui::{App, Context, SharedString, Window};
use gpui_component::input::Rope;
use muxel_terminal::TerminalSession;
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

/// The workspace somebody chose in the picker.
#[derive(Clone)]
pub(super) enum NextWorkspace {
    Listed(Uuid),
    /// Not made yet, only named.
    New(String),
}

/// The editors that go when something else does.
#[derive(Clone, Copy)]
pub(super) enum Dropped {
    /// All that are open.
    All,
    OfProject(Uuid),
}

/// An editor with unsaved text.
struct Unsaved {
    pane: Uuid,
    text: Rope,
    name: String,
}

/// What a question said would be lost.
#[derive(Default)]
pub(super) struct UnsavedQuestion {
    /// All of it when muxel asked. A yes is for this and nothing newer.
    named: Vec<Unsaved>,
    /// There was something newer at the last yes.
    again: bool,
}

impl UnsavedQuestion {
    pub(super) fn warning(&self) -> SharedString {
        if self.again {
            t("There are newer unsaved changes now. All of them will be lost.")
        } else {
            t("Unsaved changes will be lost.")
        }
    }
}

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

    /// Those of the editors `of` with unsaved text. A pane that is closing was already
    /// asked about.
    fn unsaved_editors(&self, of: Dropped, cx: &App) -> Vec<Unsaved> {
        // On its way between two windows, an editor is only its text.
        let rebuilt = self
            .pending_editor_rebuild
            .iter()
            .map(|(id, editor)| (id, editor));
        let redocked = self
            .pending_editor_redock
            .iter()
            .map(|(id, editor, _)| (id, editor));
        let moving: HashMap<Uuid, Rope> = rebuilt
            .chain(redocked)
            .filter(|(_, editor)| editor.dirty)
            .map(|(id, editor)| (*id, Rope::from(editor.text.as_str())))
            .collect();
        let unsaved = |id: Uuid| {
            let shown = || self.close_editor(id)?.read(cx).unsaved_text(cx);
            moving.get(&id).cloned().or_else(shown)
        };
        self.workspace
            .instances
            .iter()
            .filter(|pane| match of {
                Dropped::All => true,
                Dropped::OfProject(project) => pane.project_id == project,
            })
            .filter(|pane| !self.is_closing(pane.id))
            .filter_map(|pane| {
                let text = unsaved(pane.id)?;
                let project = self.workspace.project(pane.project_id);
                let project = project.map_or("", |project| project.name.as_str());
                Some(Unsaved {
                    pane: pane.id,
                    text,
                    name: format!("{project}: {}", pane.display_name()),
                })
            })
            .collect()
    }

    /// The names of the editors with unsaved text now, each with its project.
    pub(super) fn unsaved_rows(&self, of: Dropped, cx: &App) -> Vec<String> {
        let unsaved = self.unsaved_editors(of, cx).into_iter();
        unsaved.map(|unsaved| unsaved.name).collect()
    }

    /// What to ask before the editors `of` are dropped. `None` with nothing unsaved,
    /// or with nothing that `answered` didn't name already: other windows can still be
    /// typed in while a question is open.
    pub(super) fn unsaved_question(
        &self,
        of: Dropped,
        answered: Option<&UnsavedQuestion>,
        cx: &App,
    ) -> Option<UnsavedQuestion> {
        let named = answered.map(|answered| answered.named.as_slice());
        let named = named.unwrap_or_default();
        let unsaved = self.unsaved_editors(of, cx);
        let covered = unsaved.iter().all(|now| {
            let mut named = named.iter();
            named.any(|then| then.pane == now.pane && then.text == now.text)
        });
        (!covered).then(|| UnsavedQuestion {
            named: unsaved,
            again: answered.is_some(),
        })
    }

    /// Go to the workspace chosen in the picker. The editors here are dropped then, so
    /// ask first if one has unsaved text.
    pub(super) fn choose_workspace(
        &mut self,
        next: NextWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stays = matches!(next, NextWorkspace::Listed(id) if self.current_workspace == Some(id));
        if stays || self.unsaved_rows(Dropped::All, cx).is_empty() {
            self.go_to_workspace(next, window, cx);
            return;
        }
        let action = ConfirmAction::SwitchWorkspace(next);
        self.request_confirm(t("Switch workspace"), "", t("Switch"), action, cx);
    }

    pub(super) fn go_to_workspace(
        &mut self,
        next: NextWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match next {
            NextWorkspace::Listed(id) => self.enter_workspace(id, window, cx),
            NextWorkspace::New(name) => {
                self.workspace_name_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.create_workspace(name, window, cx);
            }
        }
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
        // Dropping it turns the microphone off.
        self.stt_recording = None;
        self.stt_state = super::SttState::Idle;
        self.stt_hold = false;
        cancelled_rows.sort_unstable();
        cancelled_rows
    }
}
