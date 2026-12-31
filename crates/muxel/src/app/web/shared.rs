//! What shared libraries offer a browser. A task from one shows what it does before
//! its first run, and again when that changed, as on the desktop.

use super::super::libraries_ui::{
    LibMenuRow, LibraryDialog, RowAgent, RunnerConfirmStep, RunnerRunStep, confirm_runner_dialog,
    dialog_agent_text, library_menu_rows, library_runner_run, library_snippet_steps,
};
use super::super::{ConfirmAction, MuxelApp, NotifKind, unix_now};
use super::act::At;
use super::ask::Did;
use crate::i18n::{t, tf};
use gpui::{Context, SharedString, Window};
use muxel_core::library::state::{FireMode, find_shared_loop};
use muxel_core::library::{LibItemKey, LibKind, RunnerContent};
use muxel_web as web;
use uuid::Uuid;

/// A run of a shared task that waits until somebody has read what it does.
#[derive(Clone)]
pub(in super::super) struct SharedTask {
    key: LibItemKey,
    shown: RunnerContent,
    at: At,
    details: String,
}

impl SharedTask {
    pub(super) fn project(&self) -> Uuid {
        self.at.project
    }
}

pub(super) fn key(kind: LibKind, shared: web::Shared) -> LibItemKey {
    LibItemKey {
        library: shared.library,
        kind,
        name: shared.item,
    }
}

impl MuxelApp {
    pub(super) fn web_libraries(&self) -> Vec<web::Library> {
        let mut libraries: Vec<web::Library> = Vec::new();
        for kind in [LibKind::Runner, LibKind::Snippet, LibKind::Loop] {
            let mut header = String::new();
            for row in library_menu_rows(&self.library_hub, kind, &self.presets) {
                let mut is_on = true;
                let (key, unavailable) = match row {
                    LibMenuRow::Header(name) => {
                        header = name;
                        continue;
                    }
                    LibMenuRow::Snippet { key, .. } => (key, None),
                    LibMenuRow::Runner { key, agent, .. } => (key, why_not(agent)),
                    LibMenuRow::Loop {
                        key, on, status, ..
                    } => {
                        is_on = on;
                        let off = (!on).then(|| t("It is switched off").to_string());
                        (key, why_not(status).or(off))
                    }
                };
                let at = libraries.iter().position(|one| one.id == key.library);
                let at = at.unwrap_or_else(|| {
                    libraries.push(web::Library {
                        id: key.library,
                        name: header.clone(),
                        runners: Vec::new(),
                        snippets: Vec::new(),
                        loops: Vec::new(),
                    });
                    libraries.len() - 1
                });
                let items = match kind {
                    LibKind::Snippet => &mut libraries[at].snippets,
                    LibKind::Runner => &mut libraries[at].runners,
                    LibKind::Loop => &mut libraries[at].loops,
                };
                let require_input = kind == LibKind::Runner
                    && self
                        .library_hub
                        .loaded_runner(&key)
                        .is_some_and(|runner| runner.content.require_input);
                items.push(web::LibraryItem {
                    name: key.name,
                    on: is_on,
                    unavailable,
                    require_input,
                });
            }
        }
        libraries
    }

    pub(super) fn web_run_shared(
        &mut self,
        shared: web::Shared,
        at: At,
        details: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        self.run_shared(key(LibKind::Runner, shared), at, details, window, cx)
    }

    fn run_shared(
        &mut self,
        key: LibItemKey,
        at: At,
        details: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        match library_runner_run(&self.library_hub, &key, &self.presets) {
            RunnerRunStep::Launch(runner) => self.web_start_runner(runner, at, details, window, cx),
            RunnerRunStep::Confirm(LibraryDialog::RunnerConfirm { key, shown }) => {
                self.web_worktree(&at)?;
                self.ask_about_shared(
                    SharedTask {
                        key,
                        shown,
                        at,
                        details,
                    },
                    cx,
                );
                Ok(None)
            }
            RunnerRunStep::Confirm(_) | RunnerRunStep::Nothing => {
                Err(t("That task no longer exists").to_string())
            }
            RunnerRunStep::Unavailable(why) => Err(why),
        }
    }

    fn ask_about_shared(&mut self, task: SharedTask, cx: &mut Context<Self>) {
        let label = |text: SharedString| text.trim_end_matches(':').to_string().into();
        let shown = &task.shown;
        let details = vec![
            (t("Prompt"), shown.prompt.clone().into()),
            (
                label(t("Agent:")),
                dialog_agent_text(shown.preset.as_deref(), &self.presets).into(),
            ),
            (
                label(t("Auto-mode presses:")),
                shown.auto_mode_presses.to_string().into(),
            ),
        ];
        self.request_confirm_with_details(
            tf("Run shared task “{name}”", &[("name", &task.key.name)]),
            t("This task comes from a shared library. Check what it does before it runs:"),
            t("Run"),
            details,
            ConfirmAction::RunSharedTask(Box::new(task)),
            cx,
        );
    }

    /// Somebody has read what the task does: run exactly that, or ask again.
    pub(in super::super) fn confirm_shared_task(
        &mut self,
        task: SharedTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = task.key.name.clone();
        let step =
            confirm_runner_dialog(&mut self.library_hub, &task.key, &task.shown, &self.presets);
        let did = match step {
            RunnerConfirmStep::Unavailable(why) => Err(why),
            RunnerConfirmStep::Details(_) => {
                self.persist_settings();
                self.run_shared(task.key, task.at, task.details, window, cx)
            }
            RunnerConfirmStep::Reshow(_) | RunnerConfirmStep::Close => {
                self.run_shared(task.key, task.at, task.details, window, cx)
            }
        };
        if let Err(why) = did {
            let title = tf("Can't run task “{name}”", &[("name", &name)]);
            self.add_event(NotifKind::Error, title, why);
        }
    }

    pub(super) fn web_send_shared(
        &mut self,
        shared: web::Shared,
        pane: Uuid,
        cx: &mut Context<Self>,
    ) -> Did {
        let steps = library_snippet_steps(&self.library_hub, &key(LibKind::Snippet, shared));
        let steps = steps.ok_or_else(|| t("That snippet no longer exists").to_string())?;
        self.type_steps(pane, &steps, cx)
    }

    /// The project that a shared loop runs in, if it is on.
    pub(super) fn shared_loop_project(&self, shared: &web::Shared) -> Option<Uuid> {
        let loops = &self.library_hub.shared_loops;
        find_shared_loop(loops, shared.library, &shared.item).map(|one| one.project_id)
    }

    pub(super) fn web_run_shared_loop(
        &mut self,
        shared: web::Shared,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let pid = self.shared_loop_project(&shared);
        let pid = pid.ok_or_else(|| t("It is switched off").to_string())?;
        let key = key(LibKind::Loop, shared);
        self.opening(Some(pid), cx, |app, cx| {
            app.fire_shared_loop(&key, unix_now(), FireMode::Manual, window, cx)
        })
    }
}

fn why_not(agent: RowAgent) -> Option<String> {
    match agent {
        RowAgent::Ready(_) => None,
        RowAgent::Unavailable(why) => Some(why),
    }
}
