//! What a browser edits of the things that Settings lists: agents, runners, snippets,
//! loops, workflows, SSH hosts, identities, shared libraries and projects.

use super::super::libraries_ui::{
    LibraryDialog, SwitchOnOpen, SwitchOnStep, confirm_switch_on, open_switch_on,
};
use super::super::{MuxelApp, unix_now};
use super::ask::Did;
use super::files::{Then, Wanted};
use super::shared::key;
use crate::i18n::{t, tf};
use crate::{integrations, libraries, secrets};
use gpui::{Context, Window};
use muxel_core::cloud::items::Collection;
use muxel_core::library::{LibKind, LoopContent};
use muxel_core::{
    PostRunAction, RemoteHost, SavedItem, SavedKind, SshAuth, join_preset_args, split_preset_args,
};
use muxel_web::{self as web, Ask, Edited, ItemId, LibraryAct, ProjectOption, Shared, Told};
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn collection(kind: SavedKind) -> Option<Collection> {
    match kind {
        SavedKind::Runner => Some(Collection::Runners),
        SavedKind::Snippet => Some(Collection::Snippets),
        SavedKind::Loop => Some(Collection::Loops),
        SavedKind::Workflow => Some(Collection::Workflows),
        SavedKind::Preset | SavedKind::Host | SavedKind::Identity => None,
    }
}

fn gone(kind: SavedKind) -> String {
    match kind {
        SavedKind::Preset => t("That agent preset no longer exists"),
        SavedKind::Snippet => t("That snippet no longer exists"),
        SavedKind::Runner | SavedKind::Loop => t("That task no longer exists"),
        SavedKind::Workflow => t("That workflow no longer exists"),
        SavedKind::Host => t("That host no longer exists"),
        SavedKind::Identity => t("That identity no longer exists"),
    }
    .to_string()
}

/// Tells this content of a shared loop from any other.
fn loop_version(content: &LoopContent) -> String {
    web::version(&serde_json::to_string(content).unwrap_or_default())
}

impl MuxelApp {
    /// What a browser asks about this. Gives back what is about something else.
    pub(super) fn web_look_at_content(&self, ask: Ask) -> Result<Result<Wanted, String>, Ask> {
        Ok(match ask {
            Ask::Content => {
                let content = Box::new(self.web_content());
                Ok(Wanted::new(move || Ok(Told::Content(content))))
            }
            Ask::Password { of } => Ok(Wanted::new(move || {
                let saved = match of.kind {
                    SavedKind::Host => secrets::has_remote_password(of.id),
                    SavedKind::Identity => secrets::has_identity_password(of.id),
                    _ => false,
                };
                Ok(Told::Password(web::Password { saved }))
            })),
            Ask::TestHost { host, password } => self.web_test_host(host, password),
            Ask::VerifyFolder { host, folder } => self.web_verify_folder(host, folder),
            Ask::FindProjects { host } => self.web_find_projects(host),
            Ask::Folders { path } => Ok(Wanted::new(move || {
                let path = path.map(PathBuf::from).or_else(super::super::home_dir);
                let path = path.ok_or_else(|| t("There is no such folder").to_string())?;
                folders(&path).map(Told::Folders)
            })),
            Ask::MakeFolder { path } => Ok(Wanted::new(move || {
                let path = PathBuf::from(path);
                std::fs::create_dir(&path).map_err(|error| error.to_string())?;
                folders(&path).map(Told::MakeFolder)
            })),
            Ask::SharedLoop { shared } => {
                let shown = self.web_shared_loop(shared);
                shown.map(|shown| Wanted::new(move || Ok(Told::SharedLoop(shown))))
            }
            other => return Err(other),
        })
    }

    fn web_content(&self) -> web::Content {
        let team = self.share_team().map(|team| {
            let mine = [
                (Collection::Runners, ids(&self.runners, |one| one.id)),
                (Collection::Snippets, ids(&self.snippets, |one| one.id)),
                (Collection::Loops, ids(&self.loops, |one| one.id)),
                (Collection::Workflows, ids(&self.workflows, |one| one.id)),
            ];
            let mut shown = web::Team {
                name: team.name.clone(),
                may: Vec::new(),
                has: Vec::new(),
            };
            for (collection, ids) in mine {
                let theirs = team.items.get(collection.as_str());
                for id in ids {
                    if self.may_share(collection, id) {
                        shown.may.push(id);
                    }
                    if theirs.is_some_and(|items| items.iter().any(|(theirs, _)| *theirs == id)) {
                        shown.has.push(id);
                    }
                }
            }
            shown
        });
        let missing = self.presets.iter().filter(|one| !self.agent_runnable(one));
        let default = self.settings.default_preset_index(&self.presets);
        web::Content {
            args: self
                .presets
                .iter()
                .map(|preset| (preset.id, join_preset_args(&preset.args)))
                .collect(),
            missing: missing.map(|preset| preset.id).collect(),
            default_preset: default
                .and_then(|at| self.presets.get(at))
                .map(|preset| preset.id),
            presets: self.presets.clone(),
            runners: self.runners.clone(),
            snippets: self.snippets.clone(),
            loops: self.loops.clone(),
            workflows: self.workflows.clone(),
            hosts: self.remotes.clone(),
            identities: self.identities.clone(),
            projects: self
                .workspace
                .projects
                .iter()
                .map(|project| web::ProjectOptions {
                    id: project.id,
                    folder: match &project.remote {
                        Some(remote) => remote.remote_root.clone(),
                        None => project.root_path.display().to_string(),
                    },
                    host: project.remote.as_ref().map(|remote| remote.host_id),
                    color: project.text_color.clone(),
                    default_preset: project.default_preset,
                    memory: project.memory_enabled,
                    accomplishments: project.accomplishments_enabled,
                    reminders: project.reminders_enabled,
                })
                .collect(),
            libraries: self.web_library_details(),
            team,
        }
    }

    fn web_library_details(&self) -> Vec<web::LibraryDetails> {
        let configs = self.library_hub.configs.iter();
        configs
            .map(|config| {
                let status = libraries::library_row_status(
                    config,
                    self.library_hub.runtime(config.id),
                    self.library_hub.actions(config.id),
                    &chrono::Local,
                );
                web::LibraryDetails {
                    id: config.id,
                    name: muxel_core::library::config::display_name(config),
                    url: config.url.clone(),
                    branch: config.branch.clone(),
                    last_pull: status.last_pull,
                    counts: status.counts,
                    busy: status.busy,
                    errors: status.errors,
                    notes: status
                        .discarded
                        .into_iter()
                        .chain(status.warnings)
                        .collect(),
                }
            })
            .collect()
    }

    /// Save what a page has edited, unless somebody else did meanwhile.
    pub(super) fn web_save_item(
        &mut self,
        edited: Edited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let Edited {
            was,
            mut item,
            args,
            password,
        } = edited;
        let (kind, id) = (item.kind(), item.id());
        if kind == SavedKind::Workflow {
            // Another window may have saved since this one last looked.
            self.reload_workflows_from_config();
        }
        let now = self.saved_item(kind, id);
        match (&was, &now) {
            (None, None) => {}
            (Some(was), Some(now)) if was.same(now) => {}
            (Some(_), None) => return Err(gone(kind)),
            _ => {
                let why = t(
                    "It was changed somewhere else since you opened it. Close it and open it again.",
                );
                return Err(why.to_string());
            }
        }
        match &mut item {
            SavedItem::Preset(preset) => {
                if let Some(line) = args {
                    let args = split_preset_args(&line);
                    let unbalanced =
                        || t("A quote isn't closed (or the line ends in a backslash).").to_string();
                    preset.args = args.ok_or_else(unbalanced)?;
                }
            }
            SavedItem::Loop(one) => {
                let preset = |id| self.presets.iter().any(|preset| preset.id == id);
                if !one.preset_id.is_some_and(preset) {
                    return Err(t("Choose an agent for this loop.").to_string());
                }
                let moved = match &now {
                    Some(SavedItem::Loop(now)) => now.project_id != one.project_id,
                    _ => true,
                };
                if moved && self.workspace.project(one.project_id).is_none() {
                    return Err(t("Choose a project for this loop.").to_string());
                }
                if now.is_none() {
                    // Its first run is after one interval.
                    one.last_run = Some(unix_now());
                }
            }
            _ => {}
        }
        let follows = now.is_some_and(|now| self.editor_follows(&now, cx));
        self.save_item(item.clone(), cx)?;
        if follows {
            self.reopen_editor(kind, id, window, cx);
        }
        let kept = self.keep_password(&item, password.as_deref().unwrap_or_default());
        kept.map_err(|error| format!("{}: {error}", t("Keychain error")))?;
        Ok(None)
    }

    pub(super) fn web_delete_item(&mut self, item: ItemId, cx: &mut Context<Self>) -> Did {
        let ItemId { kind, id } = item;
        if kind == SavedKind::Workflow {
            self.reload_workflows_from_config();
        }
        if self.saved_item(kind, id).is_none() {
            return Err(gone(kind));
        }
        if kind == SavedKind::Preset && self.presets.len() == 1 {
            return Err(t("The last agent preset can't be deleted.").to_string());
        }
        let engine = self.workflow_engine.as_ref();
        if engine.is_some_and(|engine| engine.is_running(id)) {
            let why = t("This workflow has a run in progress. Stop the run, then delete it.");
            return Err(why.to_string());
        }
        self.ask_delete_item(kind, id, cx);
        Ok(None)
    }

    pub(super) fn web_share_item(
        &mut self,
        item: ItemId,
        share: bool,
        cx: &mut Context<Self>,
    ) -> Did {
        let collection = collection(item.kind).filter(|_| self.share_team().is_some());
        let refused = || t("This can't be shared with a team").to_string();
        let collection = collection.ok_or_else(refused)?;
        if share && !self.may_share(collection, item.id) {
            return Err(refused());
        }
        self.share_with_team(collection, item.id, share, cx);
        Ok(None)
    }

    pub(super) fn web_set_project(
        &mut self,
        pid: Uuid,
        option: ProjectOption,
        cx: &mut Context<Self>,
    ) -> Did {
        let project = self.workspace.project(pid);
        let project = project.ok_or_else(|| t("That project is closed").to_string())?;
        match option {
            ProjectOption::Folder(folder) => {
                let folder = PathBuf::from(folder.trim());
                self.web_may_open(
                    project.remote.as_ref().map(|r| r.host_id),
                    &folder,
                    Some(pid),
                )?;
                self.set_project_folder(pid, folder, cx);
            }
            ProjectOption::Color(color) => self.set_project_text_color(pid, color, cx),
            ProjectOption::DefaultPreset(preset) => {
                self.set_project_default_preset(pid, preset, cx)
            }
            ProjectOption::Memory(on) => {
                if project.memory_enabled != on {
                    self.toggle_project_memory(pid, cx);
                }
            }
            ProjectOption::Accomplishments(on) => {
                if project.accomplishments_enabled != on {
                    self.toggle_project_accomplishments(pid, cx);
                }
            }
            ProjectOption::Reminders(on) => {
                if project.reminders_enabled != on {
                    self.toggle_project_reminders(pid, cx);
                }
            }
        }
        Ok(None)
    }

    /// Why a project can't be in `folder`, on `host` or else on this computer. `mine`
    /// is the project that is to move there.
    pub(super) fn web_may_open(
        &self,
        host: Option<Uuid>,
        folder: &Path,
        mine: Option<Uuid>,
    ) -> Result<(), String> {
        let there = match host {
            Some(host) => {
                let os = self.remotes.iter().find(|known| known.id == host);
                let os = os.map(|known| known.os).unwrap_or_default();
                let folder = folder.to_string_lossy();
                self.workspace.remote_project_at(host, &folder, os)
            }
            None if !folder.is_absolute() || !folder.is_dir() => {
                return Err(t("There is no such folder").to_string());
            }
            None => self.workspace.local_project_at(folder),
        };
        match there.filter(|there| Some(there.id) != mine) {
            Some(there) => Err(tf(
                "“{name}” is already open in this workspace.",
                &[("name", &there.name)],
            )),
            None => Ok(()),
        }
    }

    fn web_host(&self, id: Uuid) -> Result<RemoteHost, String> {
        let host = self.remotes.iter().find(|host| host.id == id);
        let host = host.ok_or_else(|| gone(SavedKind::Host))?;
        Ok(host.effective(&self.identities))
    }

    /// The host `id` with its password, for something that connects to it once.
    pub(super) fn web_connection(&self, id: Uuid) -> Result<(RemoteHost, Option<String>), String> {
        let host = self.web_host(id)?;
        let password = self.remote_password(&host);
        if host.auth == SshAuth::Password && password.is_none() {
            return Err(t("Save a password for this host first.").to_string());
        }
        Ok((host, password))
    }

    fn web_test_host(&self, id: Uuid, typed: Option<String>) -> Result<Wanted, String> {
        let typed = typed.filter(|typed| !typed.is_empty());
        let (host, password) = match typed {
            Some(typed) => (self.web_host(id)?, Some(typed)),
            None => self.web_connection(id)?,
        };
        let asks = asks_about_key(host.clone());
        Ok(Wanted::new(move || {
            integrations::ssh_verify(&host, password.as_deref())
                .map(|()| Told::TestHost)
                .map_err(|error| error.to_string())
        })
        .then(asks))
    }

    fn web_verify_folder(&self, host: Uuid, folder: String) -> Result<Wanted, String> {
        let (host, password) = self.web_connection(host)?;
        let control_path = Self::commands_control_path(host.id);
        let asks = asks_about_key(host.clone());
        Ok(Wanted::new(move || {
            integrations::ssh_test_dir(&host, &control_path, password.as_deref(), folder.trim())
                .map(|()| Told::VerifyFolder)
                .map_err(|error| error.to_string())
        })
        .then(asks))
    }
}

/// Projects.
impl MuxelApp {
    fn web_find_projects(&self, host: Uuid) -> Result<Wanted, String> {
        let (host, password) = self.web_connection(host)?;
        let control_path = Self::commands_control_path(host.id);
        let asks = asks_about_key(host.clone());
        Ok(Wanted::new(move || {
            integrations::scan_remote_projects(&host, &control_path, password.as_deref())
                .map(|folders| Told::FindProjects(web::FoundProjects { folders }))
                .map_err(|error| error.to_string())
        })
        .then(asks))
    }

    /// Gives back the pane to go to.
    pub(super) fn web_new_project(
        &mut self,
        host: Option<Uuid>,
        folder: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let (folder, name) = (folder.trim(), name.trim());
        if folder.is_empty() {
            return Err(t("There is no such folder").to_string());
        }
        if let Some(host) = host
            && !self.remotes.iter().any(|known| known.id == host)
        {
            return Err(gone(SavedKind::Host));
        }
        let path = PathBuf::from(folder);
        self.web_may_open(host, &path, None)?;
        let named = |own: String| match name {
            "" => own,
            _ => name.to_string(),
        };
        let pid = match host {
            None => {
                let name = named(Self::project_name_from(&path));
                self.create_project_at(path, name, window, cx)
            }
            Some(host) => {
                let last = folder
                    .trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .next();
                let last = last.filter(|last| !last.is_empty()).unwrap_or("remote");
                let (folder, name) = (folder.to_string(), named(last.to_string()));
                self.create_remote_project_at(host, folder, name, window, cx)
            }
        };
        let project = self.workspace.project(pid);
        Ok(project.and_then(|project| project.preferred_instance()))
    }
}

/// The folders in `path`, by name.
fn folders(path: &Path) -> Result<web::Folders, String> {
    // A relative one would mean the folder that muxel was started in.
    if !path.is_absolute() {
        return Err(t("There is no such folder").to_string());
    }
    let entries = std::fs::read_dir(path).map_err(|error| error.to_string())?;
    // A link to a folder counts as one.
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    let drives = ('C'..='Z').map(|letter| format!("{letter}:\\"));
    Ok(web::Folders {
        path: path.display().to_string(),
        parent: path.parent().map(|parent| parent.display().to_string()),
        names,
        drives: match cfg!(windows) {
            true => drives.filter(|drive| Path::new(drive).is_dir()).collect(),
            false => Vec::new(),
        },
    })
}

/// Asks whether to trust the key of `host` when it has changed.
pub(super) fn asks_about_key(host: RemoteHost) -> Then {
    Box::new(move |app, told, _window, cx| {
        if let Err(why) = told {
            app.ask_about_host_key(Some(&host), why, cx);
        }
    })
}

fn ids<T>(list: &[T], id: fn(&T) -> Uuid) -> Vec<Uuid> {
    list.iter().map(id).collect()
}

/// Shared libraries.
impl MuxelApp {
    pub(super) fn web_library(&mut self, id: Uuid, act: LibraryAct, cx: &mut Context<Self>) -> Did {
        if self.library_hub.config(id).is_none() {
            return Err(t("That library no longer exists").to_string());
        }
        let actions = self.library_hub.actions(id);
        let can = match act {
            LibraryAct::Rename { .. } => true,
            LibraryAct::Pull => actions.pull_now,
            LibraryAct::Resync => actions.resync,
            LibraryAct::Remove => actions.remove,
        };
        if !can {
            return Err(t("That library is busy. Try again in a moment.").to_string());
        }
        match act {
            LibraryAct::Rename { to } => self.name_library(id, &to, cx),
            LibraryAct::Pull => self.pull_library_now(id, cx),
            LibraryAct::Resync => self.request_library_resync(id, cx),
            LibraryAct::Remove => self.remove_library(id, cx),
        }
        Ok(None)
    }

    pub(super) fn web_copy_shared(
        &mut self,
        kind: SavedKind,
        shared: Shared,
        project: Option<Uuid>,
        cx: &mut Context<Self>,
    ) -> Did {
        let kind = match kind {
            SavedKind::Runner => LibKind::Runner,
            SavedKind::Snippet => LibKind::Snippet,
            SavedKind::Loop => LibKind::Loop,
            _ => return Err(gone(kind)),
        };
        let copied = self.copy_from_library(&key(kind, shared), project, cx);
        copied.map_err(|why| match why {
            Some((title, why)) => format!("{title}: {why}"),
            None => t("That task no longer exists").to_string(),
        })?;
        Ok(None)
    }

    fn web_shared_loop(&self, shared: Shared) -> Result<web::SharedLoop, String> {
        let key = key(LibKind::Loop, shared.clone());
        match open_switch_on(&self.library_hub, &key, &self.presets) {
            SwitchOnOpen::Open(LibraryDialog::LoopSwitchOn { shown, .. }) => Ok(web::SharedLoop {
                shared,
                version: loop_version(&shown),
                prompt: shown.prompt,
                agent: shown.preset,
                schedule: shown.schedule,
                auto_mode_presses: shown.auto_mode_presses,
                exits: shown.post_run == PostRunAction::Exit,
            }),
            SwitchOnOpen::Unavailable(why) => Err(why),
            SwitchOnOpen::Open(_) | SwitchOnOpen::Gone => Err(gone(SavedKind::Loop)),
        }
    }

    /// Switch a shared loop on with exactly what somebody has read.
    pub(super) fn web_switch_on_loop(
        &mut self,
        shared: Shared,
        version: &str,
        project: Uuid,
        agent: Option<Uuid>,
        cx: &mut Context<Self>,
    ) -> Did {
        let key = key(LibKind::Loop, shared);
        let changed = || t("The loop has changed. Read it again.").to_string();
        let content = self.library_hub.loaded_loop(&key).cloned();
        let content = content.ok_or_else(|| gone(SavedKind::Loop))?.content;
        if loop_version(&content) != version {
            return Err(changed());
        }
        let workspace = &self.workspace;
        let step = confirm_switch_on(
            &mut self.library_hub,
            &key,
            &content,
            Some(project),
            agent,
            &self.presets,
            &|pid| workspace.project(pid).is_some(),
            unix_now(),
        );
        match step {
            SwitchOnStep::On => self.persist_settings(),
            SwitchOnStep::NeedsProject => {
                return Err(t("Choose a project for this loop.").to_string());
            }
            SwitchOnStep::NeedsAgent => return Err(t("Choose an agent for this loop.").to_string()),
            SwitchOnStep::Reshow(_) => return Err(changed()),
            SwitchOnStep::Close => return Err(gone(SavedKind::Loop)),
            SwitchOnStep::Unavailable(why) => return Err(why),
        }
        cx.notify();
        Ok(None)
    }

    pub(super) fn web_switch_off_loop(&mut self, shared: Shared, cx: &mut Context<Self>) -> Did {
        self.turn_off_shared_loop(&key(LibKind::Loop, shared), cx);
        Ok(None)
    }
}
