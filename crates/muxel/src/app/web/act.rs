//! What a browser may do to panes, projects and what is saved to run in them.
//!
//! Everything goes through what the desktop's own buttons use. See
//! [`MuxelApp::on_behalf_of`] for why none of it moves the desktop's focus.

use super::super::libraries_ui::active_loop_ids;
use super::super::{
    AskedFor, DropZone, MuxelApp, PlacementMode, SnippetStep, WorktreeChoice, snippet_send_action,
};
use super::ask::Did;
use super::questions::Wanted;
use crate::i18n::t;
use gpui::{Context, SharedString, Window};
use muxel_core::{InstanceKind, Runner, SplitDirection};
use muxel_web::{Answer, Command, Named, Place, Spot};
use uuid::Uuid;

/// Where a new pane goes.
#[derive(Clone, Copy)]
pub(super) struct At {
    pub(super) project: Uuid,
    pub(super) beside: Option<Uuid>,
    pub(super) worktree: Option<Uuid>,
}

/// Adding up what a browser sends must not end in infinity, which can't be saved.
const MOST_PIXELS: f32 = 100_000.0;

/// The longest name a browser can give something.
pub(super) const LONGEST_NAME: usize = 200;

impl MuxelApp {
    /// Do what isn't about a terminal's input, and answer.
    pub(super) fn act_for_browser(
        &mut self,
        browser: Uuid,
        command: Command,
        answer: Answer,
        cx: &mut Context<Self>,
    ) {
        let project_of =
            |app: &Self, pane: Uuid| app.workspace.instance(pane).map(|i| i.project_id);
        match command {
            Command::NewPane {
                project,
                beside,
                place,
                preset,
                worktree,
            } => {
                let at = At {
                    project,
                    beside,
                    worktree,
                };
                self.do_in_window(
                    browser,
                    Some(project),
                    answer,
                    cx,
                    move |app, window, cx| app.web_new_pane(at, place, preset, window, cx),
                );
            }
            Command::Choose {
                pane,
                question,
                choice,
                label,
            } => {
                let wanted = Wanted {
                    question,
                    choice,
                    label,
                };
                self.choose_for_browser(pane, wanted, answer, cx);
            }
            Command::Duplicate { pane } => {
                let pid = project_of(self, pane);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.known_pane(pane)?;
                    app.opening(pid, cx, |app, cx| app.duplicate_instance(pane, window, cx))
                });
            }
            Command::Restart { pane } => {
                let pid = project_of(self, pane);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.known_pane(pane)?;
                    app.restart_agent(pane, window, cx);
                    Ok(None)
                });
            }
            Command::MoveTab { pane, beside, to } => {
                let pid = project_of(self, pane);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.known_pane(pane)?;
                    app.known_pane(beside)?;
                    let gap = match to {
                        // Unpinned tabs stay behind the pinned ones.
                        Spot::Tab { before } if app.tab_is_pinned(pane) => Some(before),
                        Spot::Tab { before } => Some(before.max(app.pinned_count_in_pane(beside))),
                        _ => None,
                    };
                    app.dock_tab_at(pane, beside, gap, Some(zone(to)), window, cx);
                    Ok(None)
                });
            }
            Command::Import { project, outsider } => {
                self.do_in_window(
                    browser,
                    Some(project),
                    answer,
                    cx,
                    move |app, window, cx| app.web_import(browser, outsider, window, cx),
                );
            }
            Command::StartTask {
                task,
                project,
                beside,
            } => {
                let pid = self.find_task(task);
                let pid = pid.and_then(|(_, task)| self.task_project(&task, project));
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_start_task(task, project, beside, window, cx)
                });
            }
            Command::RunRunner {
                runner,
                project,
                beside,
                details,
                worktree,
            } => {
                let at = At {
                    project,
                    beside,
                    worktree,
                };
                self.do_in_window(
                    browser,
                    Some(project),
                    answer,
                    cx,
                    move |app, window, cx| app.web_run_runner(runner, at, details, window, cx),
                );
            }
            Command::RunSharedRunner {
                shared,
                project,
                beside,
                details,
            } => {
                let at = At {
                    project,
                    beside,
                    worktree: None,
                };
                self.do_in_window(
                    browser,
                    Some(project),
                    answer,
                    cx,
                    move |app, window, cx| app.web_run_shared(shared, at, details, window, cx),
                );
            }
            Command::RunSharedLoop { shared } => {
                let pid = self.shared_loop_project(&shared);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_run_shared_loop(shared, window, cx)
                });
            }
            Command::RunLoop { id } => {
                let pid = self.loops.iter().find(|l| l.id == id).map(|l| l.project_id);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    if active_loop_ids(&app.running_loops, true).contains(&id) {
                        return Err(t("It is still running").to_string());
                    }
                    app.opening(pid, cx, |app, cx| app.run_loop_now(id, window, cx))
                });
            }
            Command::LaunchStartup { project } => {
                let pid = Some(project);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.opening(pid, cx, |app, cx| {
                        app.launch_project_startup(project, window, cx)
                    })
                });
            }
            Command::Reconnect { project } => {
                let pid = Some(project);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.reconnect_project(project, window, cx);
                    Ok(None)
                });
            }
            Command::RunWorkflow { id } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.run_workflow_now(id, window, cx);
                    Ok(None)
                });
            }
            Command::StopWorkflow { id } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.stop_workflow_run(id, window, cx);
                    Ok(None)
                });
            }
            Command::UndoClose { close } => {
                let pid = self.close_group_project(close);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    if !app.close_groups.iter().any(|group| group.id == close) {
                        return Err(t("It is closed for good").to_string());
                    }
                    app.undo_close(close, window, cx);
                    Ok(None)
                });
            }
            Command::Answer {
                id,
                choice,
                stop_asking,
                typed,
            } => self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                app.take_answer(id, choice, stop_asking, typed, window, cx)
            }),
            Command::NewProject {
                host,
                folder,
                label,
            } => self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                app.web_new_project(host, &folder, &label, window, cx)
            }),
            Command::OpenFile { at, path, beside } => {
                let pid = self.repo_project(at);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_open_file(at, &path, beside, window, cx)
                });
            }
            Command::OpenDiff { at, beside } => {
                let pid = self.repo_project(at);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_open_diff(at, beside, window, cx)
                });
            }
            Command::OpenShell {
                project,
                folder,
                beside,
            } => {
                let pid = Some(project);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_open_shell(project, &folder, beside, window, cx)
                });
            }
            Command::NewItem {
                project,
                folder,
                path,
                is_folder,
            } => {
                let pid = Some(project);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_new_item(project, &folder, &path, is_folder, window, cx)
                });
            }
            Command::AddToGit { project, path } => {
                let pid = Some(project);
                self.do_in_window(browser, pid, answer, cx, move |app, window, cx| {
                    app.web_add_to_git(project, path, window, cx)
                });
            }
            Command::SaveItem { edited } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.web_save_item(*edited, window, cx)
                });
            }
            Command::Stage { at, path } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.web_stage(at, path, true, window, cx)
                });
            }
            Command::Unstage { at, path } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.web_stage(at, path, false, window, cx)
                });
            }
            Command::Git { project, act } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.web_git(project, act, window, cx)
                });
            }
            Command::ForWorktree { worktree, act } => {
                self.do_in_window(browser, None, answer, cx, move |app, window, cx| {
                    app.web_worktree_act(worktree, act, window, cx)
                });
            }
            command => {
                self.answering(browser, answer, cx, |app, cx| {
                    app.act_without_window(command, cx)
                });
                self.show_browsers(cx);
            }
        }
    }

    pub(super) fn act_without_window(&mut self, command: Command, cx: &mut Context<Self>) -> Did {
        match command {
            Command::Close { panes } => {
                let asked = &self.pending_worktree_dispose;
                if panes
                    .iter()
                    .any(|pane| asked.iter().any(|d| d.close_after.contains(pane)))
                {
                    let why = t("The desktop has a question open about this worktree");
                    return Err(why.to_string());
                }
                let there = panes
                    .into_iter()
                    .filter(|pane| self.known_pane(*pane).is_ok());
                self.request_recoverable_close(there.collect(), cx);
            }
            Command::FinishClose { close } => self.finalize_close_group(close, cx),
            Command::ClearScrollback { pane } => {
                self.known_pane(pane)?;
                self.clear_terminal_scrollback(pane, cx);
            }
            Command::TogglePin { pane } => {
                self.known_pane(pane)?;
                self.toggle_pin(pane, cx);
            }
            Command::Seen { pane } => {
                self.known_pane(pane)?;
                self.web_saw(pane, cx);
                cx.notify();
            }
            Command::LookAt { pane } => self.web_looks_at(pane),
            Command::CheckForUpdates => self.check_for_updates(cx),
            Command::DownloadUpdate => self.start_update_download(cx),
            Command::RestartMuxel => return self.web_restart(None, cx),
            Command::Rename { what, to } => {
                let name: String = to.trim().chars().take(LONGEST_NAME).collect();
                match what {
                    Named::Pane(iid) => self.name_instance(iid, name),
                    Named::Project(pid) => self.name_project(pid, name),
                    Named::Worktree(wid) => self.name_worktree(wid, name),
                }
                self.persist();
                cx.notify();
            }
            Command::MoveGroup { pane, beside, to } => {
                self.dock_pane_at(pane, beside, Some(zone(to)), cx);
            }
            Command::Resize {
                project,
                split,
                sizes,
            } => {
                if !sizes.iter().all(|size| *size > 0.0 && *size <= MOST_PIXELS) {
                    return Err(t("Those sizes can't be used").to_string());
                }
                let panes = self.workspace.project(project).map(|p| p.instances());
                let panes = panes.unwrap_or_default();
                self.update_split_sizes(project, SharedString::from(split), sizes, panes, cx);
                cx.notify();
            }
            Command::SendSnippet { snippet, pane } => return self.web_snippet(snippet, pane, cx),
            Command::SendSharedSnippet { shared, pane } => {
                return self.web_send_shared(shared, pane, cx);
            }
            Command::PauseWorkflows { paused } => self.set_workflows_paused(paused, cx),
            Command::SwitchWorkflow { id, on } => return self.web_switch_workflow(id, on, cx),
            Command::DismissWorkflow { id } => self.dismiss_workflow_result(id, cx),
            Command::SwitchOnTeamWorkflow { of, picks } => {
                return self.web_switch_on_team_workflow(of, picks, cx);
            }
            Command::SwitchOffTeamWorkflow { of } => {
                self.switch_off_shared_workflow(of.library, of.item, cx)
            }
            Command::RemoveTeamWorkflow { of } => {
                self.request_remove_shared_workflow(of.library, of.item, cx)
            }
            Command::AddTask {
                project,
                title,
                to_team,
            } => return self.web_add_task(project, &title, to_team, cx),
            Command::Task { task, act } => return self.web_task_act(task, act, cx),
            Command::Broadcast { panes, text } => return self.web_broadcast(&panes, &text, cx),
            Command::UseWorktree { on } => {
                if self.use_worktree != on {
                    self.toggle_worktree(cx);
                }
            }
            Command::UseTmux { on } => {
                if self.use_tmux != on {
                    self.toggle_tmux(cx);
                }
            }
            Command::AutoContinue { pane, on } => {
                self.known_pane(pane)?;
                if self.auto_continue_on(pane) != on {
                    self.toggle_auto_continue(pane, cx);
                }
            }
            Command::AutoMessage { pane, text } => {
                self.known_pane(pane)?;
                self.set_auto_message(pane, &text, cx);
            }
            Command::SaveStartup { project } => self.save_project_startup(project, cx),
            Command::RenameFile { project, path, to } => {
                return self.web_rename_file(project, &path, &to, cx);
            }
            Command::DiscardFile {
                at,
                path,
                listed_in,
            } => return self.web_discard_file(at, path, listed_in, cx),
            Command::DeleteItem { item } => return self.web_delete_item(item, cx),
            Command::ShareItem { item, share } => return self.web_share_item(item, share, cx),
            Command::DefaultPreset { preset } => self.set_global_default_preset(preset, cx),
            Command::SetProject { project, option } => {
                return self.web_set_project(project, option, cx);
            }
            Command::MoveProject { project, up } => self.move_project(project, up, cx),
            Command::DeleteProject { project } => self.ask_delete_project(project, cx),
            Command::AddLibrary { url, branch, label } => {
                self.add_library_from(&url, &branch, &label, cx)?;
            }
            Command::Library { library, act } => return self.web_library(library, act, cx),
            Command::CopyShared {
                kind,
                shared,
                project,
            } => return self.web_copy_shared(kind, shared, project, cx),
            Command::SwitchOnLoop {
                shared,
                version,
                project,
                agent,
            } => return self.web_switch_on_loop(shared, &version, project, agent, cx),
            Command::SwitchOffLoop { shared } => return self.web_switch_off_loop(shared, cx),
            Command::StopChat { chat } => self.web_stop_chat(chat, cx),
            Command::RetryChat { chat, picks } => return self.web_retry_chat(chat, picks, cx),
            Command::RenameChat { chat, to } => return self.web_rename_chat(chat, &to, cx),
            Command::DeleteChat { chat } => self.web_delete_chat(chat, cx),
            Command::DropChatFile { file } => {
                if let Some(browser) = self.asker() {
                    self.web.chat_files.drop(browser, file);
                }
            }
            Command::ListChatModels { harness } => self.web_list_chat_models(harness, cx),
            Command::AddAccomplishment { project, text } => {
                return self.web_add_accomplishment(project, &text, cx);
            }
            Command::DeleteAccomplishment { project, entry } => {
                return self.web_delete_accomplishment(project, entry, cx);
            }
            Command::AddReminder {
                project,
                when,
                message,
                offset,
            } => return self.web_add_reminder(project, &when, &message, offset, cx),
            Command::Reminder { project, id, act } => {
                return self.web_answer_reminder(project, id, act, cx);
            }
            Command::DismissReminders => self.dismiss_all_reminders(cx),
            Command::SilenceReminders => self.silence_reminders(cx),
            Command::DismissNotification { id } => self.dismiss_notification(id, cx),
            Command::ClearNotifications => self.clear_notifications(cx),
            _ => return Err(t("The web panel can't do that").to_string()),
        }
        Ok(None)
    }

    pub(super) fn known_pane(&self, pane: Uuid) -> Result<(), String> {
        let there = self.workspace.instance(pane).is_some() && !self.is_closing(pane);
        there
            .then_some(())
            .ok_or_else(|| t("That pane is closed").to_string())
    }

    /// The pane that `open` adds to project `pid`.
    pub(super) fn opening(
        &mut self,
        pid: Option<Uuid>,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut Self, &mut Context<Self>),
    ) -> Did {
        let panes = |app: &Self| {
            let project = pid.and_then(|pid| app.workspace.project(pid));
            project.map(|p| p.instances()).unwrap_or_default()
        };
        let before = panes(self);
        open(self, cx);
        Ok(panes(self).into_iter().find(|pane| !before.contains(pane)))
    }

    /// The worktree that a new pane was asked for in.
    pub(super) fn web_worktree(&self, at: &At) -> Result<Option<WorktreeChoice>, String> {
        let Some(wid) = at.worktree else {
            return Ok(None);
        };
        let there = self.workspace.worktree(wid);
        match there.is_some_and(|worktree| worktree.project_id == at.project) {
            true => Ok(Some(WorktreeChoice::Resume(wid))),
            false => Err(t("That worktree is gone").to_string()),
        }
    }

    /// The pane of project `pid` that a new one goes with: `beside`, if it is there.
    pub(super) fn web_target(
        &self,
        pid: Uuid,
        beside: Option<Uuid>,
    ) -> Result<Option<Uuid>, String> {
        let project = self.workspace.project(pid);
        let project = project.ok_or_else(|| t("That project is closed").to_string())?;
        let layout = project.layout.as_ref();
        Ok(beside
            .filter(|pane| layout.is_some_and(|l| l.leaf_containing(*pane).is_some()))
            .or_else(|| project.preferred_instance()))
    }

    pub(super) fn web_new_pane(
        &mut self,
        at: At,
        place: Place,
        preset: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let worktree = self.web_worktree(&at)?;
        let (pid, beside) = (at.project, at.beside);
        let target = self.web_target(pid, beside)?;
        let preset = match preset {
            Some(id) => self.presets.iter().find(|preset| preset.id == id),
            None => beside
                .and_then(|pane| self.preset_index_for_instance(pane))
                .or(Some(self.current_preset))
                .and_then(|index| self.presets.get(index)),
        };
        let preset = preset
            .cloned()
            .ok_or_else(|| t("That agent preset no longer exists").to_string())?;
        // The page shows those itself.
        if preset.kind == muxel_core::PresetKind::Browser {
            return Err(t("That preset opens a web page, not an agent").to_string());
        }
        let instance = self.instance_from_preset(pid, &preset);
        let placement = match place {
            Place::Tab => PlacementMode::Tab,
            Place::Right => PlacementMode::Split(SplitDirection::Horizontal),
            Place::Below => PlacementMode::Split(SplitDirection::Vertical),
        };
        self.opening(Some(pid), cx, |app, cx| {
            app.place_and_spawn(pid, instance, placement, target, worktree, window, cx)
        })
    }

    fn web_run_runner(
        &mut self,
        id: Uuid,
        at: At,
        details: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let runner = self.runners.iter().find(|runner| runner.id == id);
        let runner = runner
            .cloned()
            .ok_or_else(|| t("That task no longer exists").to_string())?;
        self.web_start_runner(runner, at, details, window, cx)
    }

    pub(super) fn web_start_runner(
        &mut self,
        mut runner: Runner,
        at: At,
        details: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        if runner.require_input && details.trim().is_empty() {
            return Err(t("This task requires input.").to_string());
        }
        let worktree = self.web_worktree(&at)?;
        let pid = at.project;
        let target = self.web_target(pid, at.beside)?;
        let asked = AskedFor {
            project: pid,
            agent: self.current_preset_id(),
            target: None,
            worktree: None,
        };
        runner.preset_id = runner.preset_id.or(asked.agent);
        self.opening(Some(pid), cx, |app, cx| {
            app.run_runner_inner(runner, details, pid, target, worktree, window, cx);
        })
    }

    fn web_snippet(&mut self, id: Uuid, pane: Uuid, cx: &mut Context<Self>) -> Did {
        let snippet = self.snippets.iter().find(|snippet| snippet.id == id);
        let snippet = snippet.ok_or_else(|| t("That snippet no longer exists").to_string())?;
        let steps = snippet_send_action(&snippet.text, snippet.submit);
        self.type_steps(pane, &steps, cx)
    }

    fn web_broadcast(&mut self, panes: &[Uuid], text: &str, cx: &mut Context<Self>) -> Did {
        if text.is_empty() {
            return Ok(None);
        }
        let steps = snippet_send_action(text, true);
        let mut missed = 0;
        for pane in panes {
            let terminal = self.workspace.instance(*pane).map(|i| i.kind);
            if terminal != Some(InstanceKind::Terminal)
                || self.type_steps(*pane, &steps, cx).is_err()
            {
                missed += 1;
            }
        }
        match missed {
            0 => Ok(None),
            _ => Err(crate::i18n::tn(
                "{n} pane didn't get it",
                "{n} panes didn't get it",
                missed,
                &[("n", &missed.to_string())],
            )),
        }
    }

    pub(super) fn type_steps(
        &mut self,
        pane: Uuid,
        steps: &[SnippetStep],
        cx: &mut Context<Self>,
    ) -> Did {
        let session = self.paste_session(pane, cx);
        let session = session.ok_or_else(|| t("This pane has no running terminal").to_string())?;
        super::super::type_snippet(&session, steps).map_err(|error| error.to_string())?;
        Ok(None)
    }
}

fn zone(spot: Spot) -> DropZone {
    match spot {
        Spot::Tab { .. } | Spot::Middle => DropZone::Center,
        Spot::Left => DropZone::Left,
        Spot::Right => DropZone::Right,
        Spot::Above => DropZone::Top,
        Spot::Below => DropZone::Bottom,
    }
}
