use super::MuxelApp;
use super::recoverable_close_ui::close_reason_text;
use crate::i18n::{t, tf};
use gpui::App;
use muxel_core::InstanceKind;
use muxel_core::recoverable_close::{close_reason, departure_finalizes};
use muxel_terminal::ShellCloseCheck;
use std::{cell::Cell, collections::HashSet, future::Future, rc::Rc};

/// Count a native picker from the moment it opens until its result is taken
/// or its task is dropped. Restart cannot hand off a pending file selection.
struct OpenDialog(Rc<Cell<usize>>);

impl Drop for OpenDialog {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl MuxelApp {
    pub(super) fn startup_argument_dispatching(&self) -> bool {
        self.terminal_launching.values().any(|ticket| {
            ticket
                .startup
                .as_ref()
                .is_some_and(|owner| owner.argument_dispatching())
        })
    }

    pub(super) fn restart_in_progress(&self) -> bool {
        self.restart_preparing || self.restart_committed
    }

    pub(super) fn file_dialog<F: Future + 'static>(
        &self,
        open: impl FnOnce() -> F,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = F::Output>>>> {
        if self.restart_in_progress() {
            return None;
        }
        self.open_file_dialogs.set(self.open_file_dialogs.get() + 1);
        let guard = OpenDialog(self.open_file_dialogs.clone());
        let dialog = open();
        Some(Box::pin(async move {
            let answer = dialog.await;
            drop(guard);
            answer
        }))
    }

    /// Pending input includes input destined for tmux. A tmux agent's own
    /// work survives the restart, so only assess local or directly attached
    /// processes. Use the same evidence that decides a pane close.
    pub(super) fn restart_question_rows(&self, cx: &App) -> Vec<String> {
        let mut rows = self.quit_pending_input_rows(cx);
        if let Some(engine) = &self.workflow_engine {
            rows.extend(engine.running().map(|(_, run)| {
                tf(
                    "Running workflow: {name}",
                    &[("name", &run.workflow().name)],
                )
            }));
        }
        let shell_check = ShellCloseCheck::default();
        let counting_groups: HashSet<_> = self
            .close_groups
            .iter()
            .filter(|group| departure_finalizes(group.stage()))
            .map(|group| group.id)
            .collect();
        for instance in &self.workspace.instances {
            let iid = instance.id;
            let held = self.closing.get(&iid);
            if held.is_some_and(|held| {
                !counting_groups.contains(&held.group) || self.departure_can_finish(iid, held, cx)
            }) {
                continue;
            }
            let reason = if let Some(ticket) = self.terminal_launching.get(&iid)
                && ticket.startup_argument_dispatched()
            {
                t("Terminal may have work in progress")
            } else if self.terminal_launching.contains_key(&iid) {
                t("Terminal is starting")
            } else if instance.kind == InstanceKind::Editor
                && self
                    .close_editor(iid)
                    .is_some_and(|editor| editor.read(cx).is_dirty(cx))
            {
                t("Unsaved changes")
            } else if instance.kind == InstanceKind::Terminal
                && let Some(view) = self.terminal_view(iid)
                && !view.read(cx).session().delivers_through_tmux()
            {
                match close_reason(self.close_facts_in(iid, cx, &shell_check)) {
                    Some(reason) => close_reason_text(reason),
                    // Even a quiet pane may have changed launches or received
                    // input since its countdown began.
                    None if held.is_some() => t("Terminal may have work in progress"),
                    None => continue,
                }
            } else {
                continue;
            };
            rows.push(tf(
                "{pane}: {reason}",
                &[("pane", instance.display_name()), ("reason", &reason)],
            ));
        }
        if !self.pending_editor_rebuild.is_empty() || !self.pending_editor_redock.is_empty() {
            rows.push(t("An editor is moving between windows.").to_string());
        }
        if counting_groups.len() < self.close_groups.len() {
            rows.push(t("A pane close is still being decided.").to_string());
        }
        rows.sort_unstable();
        rows
    }
}
