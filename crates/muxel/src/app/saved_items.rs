//! Saving and deleting what Settings has lists of, for its own editors and for
//! browsers.

use super::settings_shell::unnamed_or;
use super::workflows_labels::first_problem_label;
use super::{ConfirmAction, MuxelApp};
use crate::i18n::{t, tf};
use crate::{secrets, settings_view};
use gpui::{App, Context, Entity, Window};
use gpui_base::input::{InputBaseState, InputModeKind};
use muxel_core::workflow::Workflow;
use muxel_core::{
    AgentPreset, Identity, InjectionMode, Loop, LoopSchedule, PostRunAction, RemoteHost, Runner,
    SavedItem, SavedKind, Snippet, split_preset_args,
};
use std::path::PathBuf;
use uuid::Uuid;

/// Replace the one in `list` with the same id, or add it.
fn put<T>(list: &mut Vec<T>, id: fn(&T) -> Uuid, item: T) {
    match list.iter_mut().find(|one| id(one) == id(&item)) {
        Some(there) => *there = item,
        None => list.push(item),
    }
}

impl MuxelApp {
    pub(super) fn saved_item(&self, kind: SavedKind, id: Uuid) -> Option<SavedItem> {
        match kind {
            SavedKind::Preset => {
                let preset = self.presets.iter().find(|preset| preset.id == id)?;
                Some(SavedItem::Preset(Box::new(preset.clone())))
            }
            SavedKind::Runner => {
                let runner = self.runners.iter().find(|runner| runner.id == id)?;
                Some(SavedItem::Runner(runner.clone()))
            }
            SavedKind::Snippet => {
                let snippet = self.snippets.iter().find(|snippet| snippet.id == id)?;
                Some(SavedItem::Snippet(snippet.clone()))
            }
            SavedKind::Loop => {
                let one = self.loops.iter().find(|one| one.id == id)?;
                Some(SavedItem::Loop(one.clone()))
            }
            SavedKind::Workflow => {
                let workflow = self.workflows.iter().find(|workflow| workflow.id == id)?;
                Some(SavedItem::Workflow(Box::new(workflow.clone())))
            }
            SavedKind::Host => {
                let host = self.remotes.iter().find(|host| host.id == id)?;
                Some(SavedItem::Host(Box::new(host.clone())))
            }
            SavedKind::Identity => {
                let identity = self.identities.iter().find(|one| one.id == id)?;
                Some(SavedItem::Identity(identity.clone()))
            }
        }
    }

    /// Save `item` in place of the one with its id, or as a new one. Only a workflow
    /// can have something wrong with it that keeps it from being saved.
    pub(super) fn save_item(
        &mut self,
        item: SavedItem,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let before = self.saved_item(item.kind(), item.id());
        match item.tidied(before.as_ref()) {
            SavedItem::Preset(preset) => put(&mut self.presets, |one| one.id, *preset),
            SavedItem::Runner(runner) => put(&mut self.runners, |one| one.id, runner),
            SavedItem::Snippet(snippet) => put(&mut self.snippets, |one| one.id, snippet),
            SavedItem::Loop(one) => put(&mut self.loops, |one| one.id, one),
            SavedItem::Host(host) => put(&mut self.remotes, |one| one.id, *host),
            SavedItem::Identity(identity) => put(&mut self.identities, |one| one.id, identity),
            SavedItem::Workflow(workflow) => {
                self.store_workflow(*workflow)?;
                cx.notify();
                return Ok(());
            }
        }
        self.persist_settings();
        cx.notify();
        Ok(())
    }

    /// Save `workflow` if nothing is wrong with it, or say what the first thing is.
    /// Gives back what was saved.
    pub(super) fn store_workflow(&mut self, mut workflow: Workflow) -> Result<Workflow, String> {
        let problems = workflow.validate(&self.presets, &self.workflows);
        if let Some(problem) = first_problem_label(&problems) {
            return Err(problem);
        }
        if let Some(project) = self.workspace.project(workflow.project_id) {
            workflow.project_name = project.name.clone();
            // The key is only kept while the project cannot be found here.
            workflow.project_key = None;
        }
        // Likewise each step's preset name: validation has just found them all.
        workflow.author.preset_name = None;
        for review in &mut workflow.reviews {
            review.agent.preset_name = None;
        }
        put(&mut self.workflows, |one| one.id, workflow.clone());
        self.persist_workflows();
        Ok(workflow)
    }

    /// Keep the password typed for a host or an identity in the keychain. A host that
    /// logs in with an identity has none of its own.
    pub(super) fn keep_password(&mut self, item: &SavedItem, typed: &str) -> anyhow::Result<()> {
        type Keep = fn(Uuid, &str) -> anyhow::Result<()>;
        let (id, keep): (Uuid, Keep) = match item {
            SavedItem::Host(host) if host.identity_id.is_some() => {
                let _ = secrets::delete_remote_password(host.id);
                self.session_passwords.remove(&host.id);
                return Ok(());
            }
            SavedItem::Host(host) => (host.id, secrets::set_remote_password),
            SavedItem::Identity(identity) => (identity.id, secrets::set_identity_password),
            _ => return Ok(()),
        };
        if typed.is_empty() {
            return Ok(());
        }
        // The one in the keychain counts from now on.
        self.session_passwords.remove(&id);
        keep(id, typed)
    }

    /// Ask before the saved item `id` goes.
    pub(super) fn ask_delete_item(&mut self, kind: SavedKind, id: Uuid, cx: &mut Context<Self>) {
        let Some(item) = self.saved_item(kind, id) else {
            return;
        };
        let name = unnamed_or(item.name());
        let name = [("name", name.as_str())];
        let (title, body, action) = match kind {
            SavedKind::Preset => (
                t("Delete agent?"),
                tf("The “{name}” agent preset will be deleted.", &name),
                ConfirmAction::DeletePreset(id),
            ),
            SavedKind::Runner => (
                t("Delete runner?"),
                tf("The “{name}” runner will be deleted.", &name),
                ConfirmAction::DeleteRunner(id),
            ),
            SavedKind::Snippet => (
                t("Delete snippet?"),
                tf("The “{name}” snippet will be deleted.", &name),
                ConfirmAction::DeleteSnippet(id),
            ),
            SavedKind::Loop => (
                t("Delete loop?"),
                tf("The “{name}” loop will be deleted.", &name),
                ConfirmAction::DeleteLoop(id),
            ),
            SavedKind::Workflow => (
                t("Delete workflow?"),
                tf(
                    "The “{name}” workflow and its run history will be deleted.",
                    &name,
                ),
                ConfirmAction::DeleteWorkflow(id),
            ),
            SavedKind::Host => (
                t("Delete host?"),
                tf(
                    "The “{name}” SSH host and its saved password will be removed.",
                    &name,
                ),
                ConfirmAction::DeleteRemote(id),
            ),
            SavedKind::Identity => (
                t("Delete identity?"),
                tf(
                    "The “{name}” login identity and its saved password will be removed; hosts using it fall back to inline credentials.",
                    &name,
                ),
                ConfirmAction::DeleteIdentity(id),
            ),
        };
        self.request_confirm(title, body, t("Delete"), action, cx);
    }

    /// Whether the editor in Settings is on this item and holds just what is saved, so
    /// that it can follow a change made elsewhere. Text typed there stays.
    pub(super) fn editor_follows(&mut self, item: &SavedItem, cx: &mut Context<Self>) -> bool {
        if let SavedItem::Workflow(workflow) = item {
            return self.settings_ui.selected_workflow == Some(workflow.id)
                && !self.workflow_has_unsaved_changes(cx);
        }
        let password = match item {
            SavedItem::Host(_) => typed(&self.settings_ui.s_password, cx),
            SavedItem::Identity(_) => typed(&self.settings_ui.id_password, cx),
            _ => String::new(),
        };
        let edited = self.edited_item(item.kind(), cx);
        let edited = edited.filter(|edited| edited.id() == item.id());
        password.is_empty() && edited.is_some_and(|edited| edited.tidied(Some(item)).same(item))
    }

    /// Fill the editor in Settings with this item as it is saved now.
    pub(super) fn reopen_editor(
        &mut self,
        kind: SavedKind,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            SavedKind::Preset => {
                if let Some(at) = self.presets.iter().position(|preset| preset.id == id) {
                    self.open_preset_editor(at, window, cx);
                }
            }
            SavedKind::Runner => self.open_runner_editor(id, window, cx),
            SavedKind::Snippet => self.open_snippet_editor(id, window, cx),
            SavedKind::Loop => self.open_loop_editor(id, window, cx),
            SavedKind::Workflow => self.open_workflow_editor(id, window, cx),
            SavedKind::Host => self.open_remote_editor(id, window, cx),
            SavedKind::Identity => self.open_identity_editor(id, window, cx),
        }
    }

    /// What the editor of `kind` in Settings holds. A workflow has a draft instead.
    pub(super) fn edited_item(&self, kind: SavedKind, cx: &App) -> Option<SavedItem> {
        match kind {
            SavedKind::Preset => self
                .edited_preset(cx)
                .map(|preset| SavedItem::Preset(Box::new(preset))),
            SavedKind::Runner => self.edited_runner(cx).map(SavedItem::Runner),
            SavedKind::Snippet => self.edited_snippet(cx).map(SavedItem::Snippet),
            SavedKind::Loop => self.edited_loop(cx).map(SavedItem::Loop),
            SavedKind::Workflow => None,
            SavedKind::Host => self
                .edited_host(cx)
                .map(|host| SavedItem::Host(Box::new(host))),
            SavedKind::Identity => self.edited_identity(cx).map(SavedItem::Identity),
        }
    }

    fn edited_preset(&self, cx: &App) -> Option<AgentPreset> {
        let ui = &self.settings_ui;
        let before = self.presets.get(ui.selected_preset?)?.clone();
        let args = ui.p_args.read(cx).value();
        let delay = typed(&ui.p_startup_delay, cx);
        Some(AgentPreset {
            name: typed(&ui.p_name, cx),
            kind: ui.p_kind,
            url: typed(&ui.p_url, cx),
            program: Some(typed(&ui.p_program, cx)),
            model: Some(typed(&ui.p_model, cx)),
            model_flag: Some(typed(&ui.p_model_flag, cx)),
            effort: Some(typed(&ui.p_effort, cx)),
            effort_flag: Some(typed(&ui.p_effort_flag, cx)),
            args: if args == ui.loaded_preset_args {
                before.args
            } else {
                // An unbalanced quote falls back to splitting at spaces (see save_preset).
                split_preset_args(&args)
                    .unwrap_or_else(|| args.split_whitespace().map(str::to_owned).collect())
            },
            system_prompt: Some(typed(&ui.p_prompt, cx)),
            injection: match &ui.p_injection {
                InjectionMode::CliFlag { .. } => InjectionMode::CliFlag {
                    flag: typed(&ui.p_inj_flag, cx),
                },
                other => other.clone(),
            },
            env: settings_view::parse_env(&typed(&ui.p_env, cx)),
            working_markers: settings_view::parse_markers(&typed(&ui.p_working_markers, cx)),
            blocked_markers: settings_view::parse_markers(&typed(&ui.p_blocked_markers, cx)),
            startup_delay_ms: delay.trim().parse().unwrap_or(0),
            forward_macos_agent_edit_keys: ui.p_forward_macos_agent_edit_keys,
            ..before
        })
    }

    fn edited_runner(&self, cx: &App) -> Option<Runner> {
        let ui = &self.settings_ui;
        Some(Runner {
            id: ui.selected_runner?,
            name: typed(&ui.r_name, cx),
            preset_id: ui.r_preset_id,
            auto_mode_presses: ui.r_presses,
            prompt: typed(&ui.r_prompt, cx),
            placement: ui.r_placement,
            require_input: ui.r_require_input,
        })
    }

    fn edited_snippet(&self, cx: &App) -> Option<Snippet> {
        let ui = &self.settings_ui;
        Some(Snippet {
            id: ui.selected_snippet?,
            name: typed(&ui.sn_name, cx),
            text: typed(&ui.sn_text, cx),
            submit: ui.sn_submit,
        })
    }

    fn edited_loop(&self, cx: &App) -> Option<Loop> {
        let ui = &self.settings_ui;
        let selected = ui.selected_loop?;
        let before = self.loops.iter().find(|one| one.id == selected)?.clone();
        let number = |input| typed(input, cx).trim().parse::<u32>().ok();
        let part = |input, default| {
            let part = number(input).unwrap_or(default);
            u8::try_from(part).unwrap_or(u8::MAX)
        };
        Some(Loop {
            name: typed(&ui.l_name, cx),
            preset_id: ui.l_preset_id,
            project_id: ui
                .l_project_id
                .or(self.workspace.active_project)
                .unwrap_or(before.project_id),
            auto_mode_presses: ui.l_presses,
            prompt: typed(&ui.l_prompt, cx),
            schedule: match ui.l_sched_kind {
                0 => LoopSchedule::EveryMinutes {
                    minutes: number(&ui.l_interval).unwrap_or(1),
                },
                2 => LoopSchedule::DailyAt {
                    hour: part(&ui.l_hour, 9),
                    minute: part(&ui.l_minute, 0),
                },
                _ => LoopSchedule::EveryHours {
                    hours: number(&ui.l_interval).unwrap_or(1),
                },
            },
            post_run: match ui.l_exit {
                true => PostRunAction::Exit,
                false => PostRunAction::Leave,
            },
            enabled: ui.l_enabled,
            ..before
        })
    }

    fn edited_host(&self, cx: &App) -> Option<RemoteHost> {
        let ui = &self.settings_ui;
        Some(RemoteHost {
            id: ui.selected_remote?,
            name: typed(&ui.s_name, cx),
            hostname: typed(&ui.s_host, cx),
            port: typed(&ui.s_port, cx).trim().parse().ok(),
            user: typed(&ui.s_user, cx),
            auth: ui.s_auth,
            identity_file: Some(PathBuf::from(typed(&ui.s_identity, cx))),
            identity_id: ui.s_identity_id,
            jump_host: Some(typed(&ui.s_jump, cx)),
            forward_agent: ui.s_forward_agent,
            strict_host_key: typed(&ui.s_strict, cx),
            keepalive_secs: typed(&ui.s_keepalive, cx).trim().parse().ok(),
            compression: ui.s_compression,
            extra_options: typed(&ui.s_extra, cx).lines().map(str::to_owned).collect(),
            default_use_tmux: ui.s_use_tmux,
            os: ui.s_remote_os,
            windows_shell: ui.s_windows_shell,
        })
    }

    fn edited_identity(&self, cx: &App) -> Option<Identity> {
        let ui = &self.settings_ui;
        Some(Identity {
            id: ui.selected_identity?,
            name: typed(&ui.id_name, cx),
            user: typed(&ui.id_user, cx),
            auth: ui.id_auth,
            identity_file: Some(PathBuf::from(typed(&ui.id_identity, cx))),
        })
    }
}

fn typed<M: InputModeKind>(input: &Entity<InputBaseState<M>>, cx: &App) -> String {
    input.read(cx).value().to_string()
}
