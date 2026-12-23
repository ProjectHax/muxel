use super::{MuxelApp, UpdateState};
use crate::i18n::{t, tf};
use crate::update::RelaunchPlan;
use gpui::{AsyncApp, Context, FutureExt, SharedString, WeakEntity};
use muxel_terminal::{InputFence, TerminalSession};
use std::sync::Arc;
use std::time::Duration;

const LAUNCH_SETTLE_LIMIT: Duration = Duration::from_secs(5);
const WRITER_SETTLE_LIMIT: Duration = Duration::from_secs(2);
// The existing local tmux close jobs use ten-second deadlines.
const CLOSE_SETTLE_LIMIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RestartPhase {
    Launches,
    Writers,
    Cleanup,
    Starting,
}

impl RestartPhase {
    pub(super) fn message(self) -> SharedString {
        match self {
            Self::Launches => t("Waiting for terminal launches and editor moves to finish…"),
            Self::Writers => t("Waiting for queued terminal input…"),
            Self::Cleanup => t("Waiting for terminal cleanup…"),
            Self::Starting => t("Starting the new version…"),
        }
    }
}

#[derive(Default)]
pub(super) struct RestartWriters {
    sessions: Vec<Arc<TerminalSession>>,
    fences: Vec<(uuid::Uuid, InputFence)>,
}

impl RestartWriters {
    pub(super) fn hold(&mut self, pane: uuid::Uuid, session: Arc<TerminalSession>) {
        self.fences.push((pane, session.hold_for_departure()));
        self.sessions.push(session);
    }

    fn resume(&mut self) {
        self.fences.clear();
        for session in self.sessions.drain(..) {
            session.release_departure();
            session.resume_pending_input();
        }
    }
}

impl MuxelApp {
    pub(super) fn begin_pending_restart(&mut self, cx: &mut Context<Self>) {
        if self.restart_preparing || self.restart_committed || self.confirm_quit {
            return;
        }
        let UpdateState::Ready { plan, .. } = &self.update_state else {
            return;
        };
        let plan = plan.clone();
        if self.open_file_dialogs.get() > 0 {
            self.show_restart_error(
                plan,
                t("Close the file dialog, then restart again.").to_string(),
                &[],
                cx,
            );
            return;
        }

        let mut cancelled = self.pending_restart_cancel_rows(cx);
        self.restart_preparing = true;
        self.pause_close_countdowns();
        cancelled.extend(self.interrupt_pending_input(cx));
        let mut writers = RestartWriters::default();
        for (pane, session) in self.live_sessions(cx) {
            writers.hold(pane, session);
        }
        self.restart_writers = writers;
        self.update_state = UpdateState::Restarting(RestartPhase::Launches);
        self.show_update_modal = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = Self::prepare_pending_restart(&this, cx, &plan).await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(()) => {
                        // The replacement now waits for our workspace lock.
                        // Finalize and save under our lock before suppressing
                        // any later incidental writes from this process.
                        app.confirm_quit = true;
                        app.save_closes_for_quit(cx);
                        app.restart_committed = true;
                        app.restart_preparing = false;
                        app.quit_after_closes(cx);
                    }
                    Err(reason) => {
                        app.restart_preparing = false;
                        app.resume_close_countdowns();
                        app.restart_writers.resume();
                        app.pending_inputs.resume();
                        cx.notify();
                        if !app.confirm_quit {
                            let reason = app.restart_failure_detail(reason);
                            app.retry_restart_launches(cx);
                            app.show_restart_error(plan, reason, &cancelled, cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    async fn prepare_pending_restart(
        this: &WeakEntity<Self>,
        cx: &mut AsyncApp,
        plan: &RelaunchPlan,
    ) -> Result<(), String> {
        let executor = cx.background_executor().clone();
        let gone = |_| t("The workspace closed during restart.").to_string();
        async {
            while !this
                .update(cx, |app, _| app.restart_launches_and_moves_settled())
                .map_err(gone)?
            {
                executor.timer(POLL).await;
            }
            Ok::<_, String>(())
        }
        .with_timeout(LAUNCH_SETTLE_LIMIT, &executor)
        .await
        .map_err(|_| {
            t("A terminal launch or editor move didn't finish within 5 seconds.").to_string()
        })??;

        let fences = this
            .update(cx, |app, cx| {
                app.update_state = UpdateState::Restarting(RestartPhase::Writers);
                cx.notify();
                std::mem::take(&mut app.restart_writers.fences)
                    .into_iter()
                    .map(|(pane, fence)| {
                        let name = app.workspace.instance(pane).map_or_else(
                            || pane.to_string(),
                            |inst| inst.display_name().to_owned(),
                        );
                        (name, fence)
                    })
                    .collect::<Vec<_>>()
            })
            .map_err(gone)?;

        let mut waiting_for_writer = String::new();
        async {
            for (pane, fence) in fences {
                waiting_for_writer.clone_from(&pane);
                fence.acked().await.map_err(|error| {
                    tf(
                        "{pane}'s queued input couldn't be confirmed: {error}",
                        &[("pane", &pane), ("error", &error.to_string())],
                    )
                })?;
            }
            Ok::<_, String>(())
        }
        .with_timeout(WRITER_SETTLE_LIMIT, &executor)
        .await
        .map_err(|_| {
            tf(
                "Queued terminal input for {pane} didn't finish within 2 seconds.",
                &[("pane", &waiting_for_writer)],
            )
        })??;

        this.update(cx, |app, cx| {
            app.update_state = UpdateState::Restarting(RestartPhase::Cleanup);
            cx.notify();
        })
        .map_err(gone)?;
        let args = async {
            loop {
                let ready = this
                    .update(cx, |app, _| {
                        app.close_tmux_kills.retain(|task| !task.is_ready());
                        if !app.close_tmux_kills.is_empty() {
                            return Ok(None);
                        }
                        // Closing a secondary window can queue another editor
                        // move while the terminal writers are draining.
                        if !app.restart_launches_and_moves_settled() {
                            return Err(t(
                                "A terminal launch or editor move is still in progress.",
                            )
                            .to_string());
                        }
                        if !app.save_workspace_now() {
                            return Err(t("The workspace couldn't be saved.").to_string());
                        }
                        Ok(Some(crate::restart_handoff::args_for(
                            app.current_workspace,
                            std::env::var_os(muxel_store::USER_DATA_DIR_ENV),
                        )))
                    })
                    .map_err(gone)??;
                if let Some(args) = ready {
                    return Ok::<_, String>(args);
                }
                executor.timer(POLL).await;
            }
        }
        .with_timeout(CLOSE_SETTLE_LIMIT, &executor)
        .await
        .map_err(|_| t("Terminal cleanup didn't finish within 10 seconds.").to_string())??;
        this.update(cx, |app, cx| {
            app.update_state = UpdateState::Restarting(RestartPhase::Starting);
            cx.notify();
        })
        .map_err(gone)?;
        let plan = plan.clone();
        executor
            .spawn(async move { plan.relaunch(&args) })
            .await
            .map_err(|error| {
                tf(
                    "The new version couldn't start: {error}",
                    &[("error", &format!("{error:#}"))],
                )
            })
    }

    fn restart_launches_and_moves_settled(&self) -> bool {
        self.terminal_launching.is_empty()
            && self.terminal_restarts.is_empty()
            && self.pending_editor_rebuild.is_empty()
            && self.pending_editor_redock.is_empty()
    }

    fn restart_failure_detail(&self, mut reason: String) -> String {
        let mut rows = Vec::new();
        let moving: std::collections::HashSet<_> = self
            .pending_editor_rebuild
            .iter()
            .map(|(id, _)| id)
            .chain(self.pending_editor_redock.iter().map(|(id, _, _)| id))
            .collect();
        for pane in &self.workspace.instances {
            let label = if self.restart_refused_launches.contains_key(&pane.id) {
                "Deferred terminal launch: {pane}"
            } else if self.terminal_launching.contains_key(&pane.id)
                || self.terminal_restarts.contains(pane.id)
            {
                "Waiting for terminal launch: {pane}"
            } else if moving.contains(&pane.id) {
                "Waiting for editor move: {pane}"
            } else {
                continue;
            };
            rows.push(tf(label, &[("pane", pane.display_name())]));
        }
        if let Some(engine) = &self.workflow_engine {
            for ticket in self
                .workflow_inbox
                .iter()
                .filter_map(|result| result.prepared_run())
            {
                if let Some(run) = engine.active(ticket.workflow)
                    && run.run_id() == ticket.run
                {
                    rows.push(tf(
                        "Deferred workflow step: {name}",
                        &[("name", &run.workflow().name)],
                    ));
                }
            }
        }
        rows.sort_unstable();
        rows.dedup();
        for row in rows {
            reason.push('\n');
            reason.push_str(&row);
        }
        reason
    }

    fn show_restart_error(
        &mut self,
        plan: RelaunchPlan,
        reason: String,
        cancelled: &[String],
        cx: &mut Context<Self>,
    ) {
        let error = if cancelled.is_empty() {
            reason
        } else {
            format!(
                "{reason}\n{}\n{}",
                t("This input was cancelled and won't resume."),
                cancelled.join("\n"),
            )
        };
        self.update_state = UpdateState::Ready {
            plan,
            error: Some(error),
        };
        self.show_update_modal = true;
        cx.notify();
    }
}
