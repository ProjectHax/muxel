//! A project's files for a browser: the tree, searching, editing, and what goes up and
//! down as a whole.

use super::super::{
    ConfirmAction, MOST_HITS, MuxelApp, OpenFocus, PlacementMode, ResourceOrigin, SshRetry,
    WorktreeChoice, find_lines, list_project_tree, path_paste_error, read_project_contents,
};
use super::ask::Did;
use super::git::Look;
use crate::editor::{self, ExternalChange};
use crate::i18n::{t, tf};
use crate::integrations::{self, RepoLoc};
use gpui::{Context, WeakEntity, Window};
use muxel_core::remote_ops::paste_file_name;
use muxel_core::{AgentPreset, InstanceKind, RemoteHost, SplitDirection};
use muxel_web::{self as web, Ask, Contents, FileOf, Reply, Repo, Told, UploadTo};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

/// What is left to do when a browser is about to hear the answer.
pub(super) type Then = Box<
    dyn FnOnce(&mut MuxelApp, &Result<Told, String>, &mut Window, &mut Context<MuxelApp>) + 'static,
>;

/// Something a browser wants to know.
pub(super) struct Wanted {
    look: Look,
    then: Option<Then>,
}

impl Wanted {
    pub(super) fn new(look: impl FnOnce() -> Result<Told, String> + Send + 'static) -> Self {
        Self::from(Box::new(look) as Look)
    }

    pub(super) fn then(mut self, then: Then) -> Self {
        self.then = Some(then);
        self
    }
}

impl From<Look> for Wanted {
    fn from(look: Look) -> Self {
        Self { look, then: None }
    }
}

/// How long a file stays that was pasted for an agent, as on an SSH host.
const KEEP_PASTED: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where an editor pane's file is.
struct FileOfPane {
    project: Uuid,
    path: Option<PathBuf>,
}

/// `path` in `folder`, in the spelling of the computer they are on.
fn below(folder: &Path, path: &str, remote: bool) -> PathBuf {
    let drive = path.as_bytes().get(1) == Some(&b':');
    if path.starts_with('/') || drive || path.starts_with("\\\\") {
        return path.into();
    }
    if remote {
        let folder = folder.to_string_lossy();
        return format!("{}/{path}", folder.trim_end_matches('/')).into();
    }
    let parts = path.split('/').filter(|part| !part.is_empty());
    folder.join(parts.collect::<PathBuf>())
}

/// `path` as a browser has it: from `folder`, with `/` between its parts.
fn in_folder(path: &Path, folder: &Path) -> Option<String> {
    let parts = path.strip_prefix(folder).ok()?.components();
    let parts: Vec<_> = parts
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    Some(parts.join("/"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Changes when a file does, for one that isn't read as text.
fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let written = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    Some(format!("{}-{}", meta.len(), written.as_nanos()))
}

/// The text in the file at `path`, if there is one, or why it can't be shown.
fn read_text(loc: &RepoLoc, path: &Path) -> Result<Option<String>, String> {
    let most = editor::MAX_EDITOR_BYTES;
    match loc {
        RepoLoc::Local(_) => editor::read_text_file(path, most),
        RepoLoc::Remote(_) => integrations::read_remote_text(loc, &path.to_string_lossy(), most),
    }
    .map_err(|reason| reason.message(&file_name(path)))
}

/// Write `text`, made from the file as it was at `version`, unless it holds something
/// else by now.
fn save_text(
    loc: &RepoLoc,
    path: &Path,
    text: &str,
    version: Option<&str>,
) -> Result<web::Saved, String> {
    let saved = |text: &str, theirs| web::Saved {
        version: web::version(text),
        theirs,
    };
    let now = read_text(loc, path)?;
    if let Some(now) = &now
        && now != text
        && Some(web::version(now).as_str()) != version
    {
        return Ok(saved(now, Some(now.clone())));
    }
    // Someone can write it between the look above and this, which looks again.
    let changed = match loc {
        RepoLoc::Local(_) => {
            let mut known = now;
            integrations::save_local_text(path, &mut known, None, text)
        }
        RepoLoc::Remote(_) => {
            let known = Mutex::new(now);
            integrations::save_remote_text(loc, &path.to_string_lossy(), &known, None, text)
        }
    };
    match changed.map_err(|error| error.to_string())? {
        None => Ok(saved(text, None)),
        Some(ExternalChange::Modified(now)) => Ok(saved(&now, Some(now.clone()))),
        Some(_) => Err(t("The file changed while it was saved. Nothing was written.").to_string()),
    }
}

impl MuxelApp {
    /// What `path` is in the folder of `at`, and the project that has it.
    fn web_path(&self, at: Repo, path: &str) -> Result<(Uuid, PathBuf), String> {
        let gone = || t("That project is closed").to_string();
        let pid = self.repo_project(at).ok_or_else(gone)?;
        let project = self.workspace.project(pid).ok_or_else(gone)?;
        let folder = match at {
            Repo::Project(_) => self.browser_root(pid),
            Repo::Worktree(wid) => {
                let worktree = self.workspace.worktree(wid);
                worktree.map(|w| w.path.clone()).unwrap_or_default()
            }
        };
        Ok((pid, below(&folder, path, project.is_remote())))
    }

    fn web_files_loc(&self, pid: Uuid) -> Result<RepoLoc, String> {
        self.repo_loc(pid)
            .ok_or_else(|| t("The remote host for this project is not configured.").to_string())
    }

    fn web_editor(&self, pane: Uuid, cx: &gpui::App) -> Result<FileOfPane, String> {
        let there = self.workspace.instance(pane);
        let there = there.filter(|pane| pane.kind == InstanceKind::Editor);
        let there = there.ok_or_else(|| t("That pane is closed").to_string())?;
        let open = self.open_editor_view(pane);
        let path = open.and_then(|open| open.read(cx).path().map(Path::to_path_buf));
        Ok(FileOfPane {
            project: there.project_id,
            path: path.or_else(|| there.editor_path.clone()),
        })
    }

    pub(super) fn web_open_file(
        &mut self,
        at: Repo,
        path: &str,
        beside: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let (pid, path) = self.web_path(at, path)?;
        if editor::is_pdf_path(&path) {
            return Err(t("The web panel can't open browser panes yet").to_string());
        }
        let project = self.workspace.project(pid);
        let near = beside
            .filter(|pane| project.is_some_and(|p| p.instances().contains(pane)))
            .or_else(|| self.project_pane(Some(pid)));
        let (origin, focus) = (ResourceOrigin::Chrome { near }, OpenFocus::Background);
        let opened = self.open_editor_at(pid, Some(path), origin, focus, window, cx);
        // The page says itself that a file is too large, where the text would be.
        if matches!(
            self.confirm.as_ref().map(|asked| &asked.action),
            Some(ConfirmAction::FileTooLarge(_))
        ) {
            self.cancel_confirm(cx);
        }
        Ok(opened)
    }

    pub(super) fn web_open_diff(
        &mut self,
        at: Repo,
        beside: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let (pid, folder) = self.web_path(at, "")?;
        if self.local_root(pid).is_err() {
            return Err(t("A diff pane shows a project on this computer.").to_string());
        }
        let near = beside.or_else(|| self.project_pane(Some(pid)));
        let origin = ResourceOrigin::Chrome { near };
        Ok(self.open_diff_for_dir(pid, folder, origin, window, cx))
    }

    pub(super) fn web_open_shell(
        &mut self,
        pid: Uuid,
        folder: &str,
        beside: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let (_, folder) = self.web_path(Repo::Project(pid), folder)?;
        let mut instance = self.instance_from_preset(pid, &AgentPreset::shell());
        instance.launch_dir = Some(folder);
        let target = beside.or_else(|| self.project_pane(Some(pid)));
        let place = PlacementMode::Split(SplitDirection::Horizontal);
        let worktree = Some(WorktreeChoice::None);
        self.opening(Some(pid), cx, |app, cx| {
            app.place_and_spawn(pid, instance, place, target, worktree, window, cx)
        })
    }

    pub(super) fn web_new_item(
        &mut self,
        pid: Uuid,
        folder: &str,
        name: &str,
        is_folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let path = self.web_new_path(pid, folder, name)?;
        self.web_files_loc(pid)?;
        self.create_item(pid, path, is_folder, false, window, cx);
        Ok(None)
    }

    /// Where a new item called `name` goes, which may be a path below `folder`.
    fn web_new_path(&self, pid: Uuid, folder: &str, name: &str) -> Result<PathBuf, String> {
        let (_, folder) = self.web_path(Repo::Project(pid), folder)?;
        let host = self.workspace.project(pid).and_then(|p| self.host_os(p));
        crate::filetree::new_item_path(&folder, name.trim(), host).ok_or_else(|| {
            t("Type a name, or a path in this folder such as docs/notes.md.").to_string()
        })
    }

    pub(super) fn web_add_to_git(
        &mut self,
        pid: Uuid,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_files_loc(pid)?;
        let name = path.rsplit('/').next().unwrap_or_default();
        self.run_project_git(
            pid,
            tf("Added “{name}” to git", &[("name", name)]),
            t("git add").into(),
            move |loc| integrations::git_add_paths(loc, &[path]).map(|()| String::new()),
            window,
            cx,
        );
        Ok(None)
    }

    pub(super) fn web_rename_file(
        &mut self,
        pid: Uuid,
        path: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Did {
        let (_, path) = self.web_path(Repo::Project(pid), path)?;
        if self.local_root(pid).is_err() {
            return Err(t("A file on a remote host can't be renamed here.").to_string());
        }
        let name = name.trim();
        if !name.is_empty() {
            self.rename_file_on_disk(&path, name, cx);
            self.persist();
            self.request_changes(cx);
            cx.notify();
        }
        Ok(None)
    }

    /// Answer what a page asks over a plain request.
    pub(super) fn tell_browser(
        &mut self,
        browser: Option<Uuid>,
        ask: Ask,
        answer: Reply<Told>,
        cx: &mut Context<Self>,
    ) {
        let browser = browser.filter(|browser| self.web.browsers.contains_key(browser));
        let Wanted { look, then } = match self.web_look(browser, ask, cx) {
            Ok(wanted) => wanted,
            Err(why) => {
                let _ = answer.send(Err(why));
                return;
            }
        };
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let told = cx.background_executor().spawn(async move { look() }).await;
            let mut then = then;
            if then.is_some() {
                Self::in_project_or_main(&this, None, cx, |app, window, cx| {
                    if let Some(then) = then.take() {
                        app.on_behalf_of(browser, cx, |app, cx| then(app, &told, window, cx));
                    }
                });
            }
            let _ = answer.send(told);
        })
        .detach();
    }

    fn web_look(
        &mut self,
        browser: Option<Uuid>,
        ask: Ask,
        cx: &mut Context<Self>,
    ) -> Result<Wanted, String> {
        // What a browser does to a repository or to files shows on the desktop too.
        let then: Option<Then> = match &ask {
            Ask::Save { pane, name, .. } => {
                let (pane, name) = (*pane, name.clone());
                Some(Box::new(move |app, told, window, cx| {
                    if matches!(told, Ok(Told::Save(web::Saved { theirs: None, .. }))) {
                        app.web_saved(pane, name.as_deref(), window, cx);
                    }
                    app.web_changed(told, cx);
                }))
            }
            Ask::GitCommand { .. } | Ask::PullRequest { .. } => {
                Some(Box::new(|app, told, _, cx| app.web_changed(told, cx)))
            }
            _ => None,
        };
        let ask = match self.web_look_at_git(ask) {
            Ok(look) => return Ok(Wanted { look: look?, then }),
            Err(ask) => ask,
        };
        let ask = match self.web_look_at_content(ask) {
            Ok(wanted) => return wanted,
            Err(ask) => ask,
        };
        let ask = match self.web_look_at_chats(browser, ask, cx) {
            Ok(wanted) => return wanted,
            Err(ask) => ask,
        };
        let ask = match self.web_look_at_logs(ask, cx) {
            Ok(wanted) => return wanted,
            Err(ask) => ask,
        };
        if let Ask::Importable { project } = ask {
            return self.web_importable(browser, project, cx);
        }
        if let Ask::Reply { pane } = ask {
            return self.web_reply(pane, cx);
        }
        if let Ask::Links { pane, line, text } = ask {
            let links = self.web_links(pane, line, &text, cx)?;
            return Ok(Wanted::new(move || Ok(Told::Links(web::Links { links }))));
        }
        if ask == Ask::Tasks {
            let tasks = self.web_tasks()?;
            return Ok(Wanted::new(move || Ok(Told::Tasks(tasks))));
        }
        let ask = match self.web_look_at_workflows(ask, cx) {
            Ok(wanted) => return wanted,
            Err(ask) => ask,
        };
        let ask = match self.web_look_at_skills(browser, ask) {
            Ok(wanted) => return wanted,
            Err(ask) => ask,
        };
        let look = self.web_look_at_files(ask, cx)?;
        Ok(Wanted { look, then })
    }

    /// Git or a file may have changed for a browser.
    fn web_changed(&mut self, told: &Result<Told, String>, cx: &mut Context<Self>) {
        self.request_changes(cx);
        if let Err(why) = told {
            self.ask_about_host_key(None, why, cx);
        }
    }

    /// `why` something on a host failed can be that its key has changed. That is for
    /// the browser it was done for to answer, if it is still there.
    pub(super) fn ask_about_host_key(
        &mut self,
        host: Option<&RemoteHost>,
        why: &str,
        cx: &mut Context<Self>,
    ) {
        if self.asker().is_some() {
            self.handle_ssh_error(why, host, SshRetry::None, cx);
        }
    }

    fn web_look_at_files(&self, ask: Ask, cx: &gpui::App) -> Result<Look, String> {
        match ask {
            Ask::Files { project } => self.web_files(project),
            Ask::Find { project, text } => self.web_find(project, &text),
            Ask::Open { pane } => self.web_open(pane, cx),
            Ask::Save {
                pane,
                text,
                version,
                name,
            } => self.web_save(pane, text, version, name.as_deref(), cx),
            Ask::Html { markdown } => {
                let image = t("Image");
                Ok(Box::new(move || {
                    let html = muxel_core::rich_copy::markdown_to_html(&markdown, &image);
                    Ok(Told::Html(web::Html { html }))
                }))
            }
            _ => Err(t("The web panel can't do that").to_string()),
        }
    }

    /// The links in a row of the terminal in `pane`, if it still reads `text`.
    pub(super) fn web_links(
        &self,
        pane: Uuid,
        line: i32,
        text: &str,
        cx: &gpui::App,
    ) -> Result<Vec<web::Link>, String> {
        let session = self.paste_session(pane, cx);
        let session = session.ok_or_else(|| t("This pane has no running terminal").to_string())?;
        let host = self
            .workspace
            .instance(pane)
            .and_then(|instance| self.workspace.project(instance.project_id))
            .and_then(|project| self.host_os(project));
        let found = muxel_terminal::links_in_row(&session, line, text, cx.background_executor());
        let links = found.into_iter().filter_map(|link| {
            let to = if link.url.starts_with("http://") || link.url.starts_with("https://") {
                web::LinkTo::Page { url: link.url }
            } else if let Some(os) = host {
                let file = muxel_terminal::remote_file_target_from_uri(&link.url, os)?;
                web::LinkTo::File {
                    path: file.path,
                    line: file.line,
                }
            } else {
                let file = muxel_terminal::file_target_from_uri(&link.url)?;
                web::LinkTo::File {
                    path: file.path.to_string_lossy().into_owned(),
                    line: file.line,
                }
            };
            Some(web::Link {
                start: link.start,
                end: link.end,
                to,
            })
        });
        Ok(links.collect())
    }

    fn web_files(&self, pid: Uuid) -> Result<Look, String> {
        let (_, root) = self.web_path(Repo::Project(pid), "")?;
        let loc = self.web_files_loc(pid)?;
        Ok(Box::new(move || {
            let (files, folders) = match &loc {
                RepoLoc::Local(_) => list_project_tree(&root),
                RepoLoc::Remote(_) => {
                    let files = integrations::list_remote_files(&loc).into_iter();
                    (files.map(PathBuf::from).collect(), Vec::new())
                }
            };
            let shown = |paths: Vec<PathBuf>| {
                let paths = paths.iter().filter_map(|path| in_folder(path, &root));
                paths.filter(|path| !path.is_empty()).collect()
            };
            Ok(Told::Files(web::Files {
                files: shown(files),
                folders: shown(folders),
            }))
        }))
    }

    fn web_find(&self, pid: Uuid, text: &str) -> Result<Look, String> {
        let (_, root) = self.web_path(Repo::Project(pid), "")?;
        if self.local_root(pid).is_err() {
            return Err(t("Files on a remote host can't be searched.").to_string());
        }
        let text = text.trim().to_lowercase();
        Ok(Box::new(move || {
            let hits = match text.len() {
                0 | 1 => Vec::new(),
                _ => find_lines(&read_project_contents(&root), &text),
            };
            Ok(Told::Find(web::Found {
                more: hits.len() >= MOST_HITS,
                hits: hits
                    .into_iter()
                    .filter_map(|hit| {
                        Some(web::Hit {
                            path: in_folder(&hit.path, &root)?,
                            line: hit.line as usize + 1,
                            text: hit.text,
                        })
                    })
                    .collect(),
            }))
        }))
    }

    fn web_open(&self, pane: Uuid, cx: &gpui::App) -> Result<Look, String> {
        let FileOfPane { project, path } = self.web_editor(pane, cx)?;
        let editor = self.open_editor_view(pane);
        let unsaved = editor.and_then(|open| open.read(cx).unsaved_text(cx));
        let unsaved = unsaved.map(|text| text.to_string());
        let Some(path) = path else {
            return Ok(Box::new(move || {
                Ok(Told::Open(web::Opened {
                    path: None,
                    text: Some(String::new()),
                    version: None,
                    why: None,
                    unsaved,
                }))
            }));
        };
        let loc = self.web_files_loc(project)?;
        Ok(Box::new(move || {
            // A picture is fetched as it is.
            let picture = editor::is_image_path(&path) && !editor::is_svg_path(&path);
            let (text, why) = match picture {
                true => (None, None),
                false => match read_text(&loc, &path) {
                    Ok(text) => (text, None),
                    Err(why) => (None, Some(why)),
                },
            };
            let version = match (&text, &loc) {
                (Some(text), _) => Some(web::version(text)),
                (None, RepoLoc::Local(_)) => stamp(&path),
                (None, RepoLoc::Remote(_)) => None,
            };
            Ok(Told::Open(web::Opened {
                path: Some(path.to_string_lossy().into_owned()),
                text,
                version,
                why,
                unsaved,
            }))
        }))
    }

    fn web_save(
        &self,
        pane: Uuid,
        text: String,
        version: Option<String>,
        name: Option<&str>,
        cx: &gpui::App,
    ) -> Result<Look, String> {
        let FileOfPane { project, path } = self.web_editor(pane, cx)?;
        let loc = self.web_files_loc(project)?;
        if let Some(path) = path {
            return Ok(Box::new(move || {
                save_text(&loc, &path, &text, version.as_deref()).map(Told::Save)
            }));
        }
        if matches!(loc, RepoLoc::Remote(_)) {
            let why = t("This file has no name yet. Save it in muxel on the desktop.");
            return Err(why.to_string());
        }
        let path = self.web_new_path(project, "", name.unwrap_or_default())?;
        Ok(Box::new(move || {
            integrations::add_file(&loc, &path, text.as_bytes())
                .map_err(|error| error.to_string())?;
            Ok(Told::Save(web::Saved {
                version: web::version(&text),
                theirs: None,
            }))
        }))
    }

    /// The file of editor `pane` was written, for the first time under `name` if it
    /// had none. The desktop would notice by itself only here, and only later.
    fn web_saved(
        &mut self,
        pane: Uuid,
        name: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(FileOfPane { project, path }) = self.web_editor(pane, cx) else {
            return;
        };
        let editor = self.open_editor_view(pane);
        let path = match path {
            Some(path) => path,
            None => {
                let Ok(path) = self.web_new_path(project, "", name.unwrap_or_default()) else {
                    return;
                };
                if let Some(instance) = self.workspace.instance_mut(pane) {
                    instance.title = file_name(&path);
                    instance.editor_path = Some(path.clone());
                }
                if let Some(editor) = &editor {
                    let text = editor.read(cx).clean_text().to_string();
                    editor.update(cx, |editor, cx| editor.saved_as(path.clone(), text, cx));
                }
                self.persist();
                path
            }
        };
        self.worktree_writes.push(path);
        let Some(editor) = editor.filter(|editor| !editor.read(cx).is_dirty(cx)) else {
            return;
        };
        if self.local_root(project).is_ok() {
            editor.update(cx, |editor, cx| editor.reload_if_clean(window, cx));
        } else {
            self.load_remote_editor(pane, project, false, window, cx);
        }
    }

    pub(super) fn read_for_browser(
        &mut self,
        file: FileOf,
        answer: Reply<Contents>,
        cx: &mut Context<Self>,
    ) {
        let found = match file {
            FileOf::Chat { chat, file } => {
                let path = self.web_chat_attachment(chat, &file, cx);
                let _ = answer.send(path.map(Contents::Here));
                return;
            }
            FileOf::Path { at, path } => self.web_path(at, &path),
            FileOf::Pane(pane) => self.web_editor(pane, cx).and_then(|file| {
                let no_file = || t("This pane has no file").to_string();
                Ok((file.project, file.path.ok_or_else(no_file)?))
            }),
        };
        let found = found.and_then(|(pid, path)| Ok((self.web_files_loc(pid)?, path)));
        let (loc, path) = match found {
            Ok((RepoLoc::Local(_), path)) => {
                let _ = answer.send(Ok(Contents::Here(path)));
                return;
            }
            Ok(found) => found,
            Err(why) => {
                let _ = answer.send(Err(why));
                return;
            }
        };
        cx.background_executor()
            .spawn(async move {
                let most = integrations::MAX_REMOTE_COPY_BYTES;
                let name = path.to_string_lossy();
                let read = integrations::read_remote_bytes_checked(&loc, &name, most);
                let _ = answer.send(match read {
                    Ok(Some(bytes)) => Ok(Contents::Fetched(bytes)),
                    Ok(None) => Err(t("There is no such file").to_string()),
                    Err(editor::Unreadable::TooLarge) => {
                        Err(t("The file is too large to fetch from its host.").to_string())
                    }
                    Err(reason) => Err(reason.message(&file_name(&path))),
                });
            })
            .detach();
    }

    pub(super) fn take_upload(
        &mut self,
        browser: Option<Uuid>,
        to: UploadTo,
        name: &str,
        bytes: Vec<u8>,
        answer: Reply<()>,
        cx: &mut Context<Self>,
    ) {
        let browser = browser.filter(|browser| self.web.browsers.contains_key(browser));
        let put = match &to {
            UploadTo::Folder { project, folder } => self.web_new_file(*project, folder, name),
            UploadTo::Pane(pane) => self.web_file_for(*pane, name, cx),
            UploadTo::Chat(file) => {
                let _ = answer.send(self.web_take_chat_file(browser, *file, name, bytes));
                return;
            }
        };
        let (loc, put) = match put {
            Ok(put) => put,
            Err(why) => {
                let _ = answer.send(Err(why));
                return;
            }
        };
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let put = async move { put_file(&loc, put, &bytes) };
            let put = cx.background_executor().spawn(put).await;
            let done = this.update(cx, |app, cx| {
                app.on_behalf_of(browser, cx, |app, cx| match put {
                    Ok(path) => app.web_uploaded(to, &path, cx),
                    Err(why) => {
                        if browser.is_some() {
                            app.handle_ssh_error(&why, None, SshRetry::None, cx);
                        }
                        Err(why)
                    }
                })
            });
            if let Ok(done) = done {
                let _ = answer.send(done);
            }
        })
        .detach();
    }

    fn web_new_file(&self, pid: Uuid, folder: &str, name: &str) -> Result<(RepoLoc, Put), String> {
        let path = self.web_new_path(pid, folder, name)?;
        Ok((self.web_files_loc(pid)?, Put::New(path)))
    }

    /// Where to put something called `name` for the agent in `pane` to look at.
    fn web_file_for(
        &self,
        pane: Uuid,
        name: &str,
        cx: &gpui::App,
    ) -> Result<(RepoLoc, Put), String> {
        let not_running = || t("This pane has no running terminal").to_string();
        self.paste_session(pane, cx).ok_or_else(not_running)?;
        let pid = self.workspace.instance(pane).map(|pane| pane.project_id);
        let loc = self.web_files_loc(pid.ok_or_else(not_running)?)?;
        let unique = &Uuid::new_v4().simple().to_string()[..8];
        let name = paste_file_name(unique, name);
        Ok((loc, Put::Pasted(name)))
    }

    /// It is there now, at `path`.
    fn web_uploaded(
        &mut self,
        to: UploadTo,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match to {
            UploadTo::Folder { project, .. } => {
                let path = PathBuf::from(path);
                self.show_new_item(project, &path, false, cx);
                self.worktree_writes.push(path);
                self.request_changes(cx);
                Ok(())
            }
            // It never went to a disk.
            UploadTo::Chat(_) => Ok(()),
            UploadTo::Pane(pane) => {
                let session = self.paste_session(pane, cx);
                let session =
                    session.ok_or_else(|| t("This pane has no running terminal").to_string())?;
                let pasted = session.viewer_pasted_paths(&[path]);
                pasted.map_err(|error| path_paste_error(error).to_string())
            }
        }
    }
}

/// Where something uploaded goes.
enum Put {
    New(PathBuf),
    /// Under this name, among what was pasted.
    Pasted(String),
}

fn put_file(loc: &RepoLoc, put: Put, bytes: &[u8]) -> Result<String, String> {
    let put = match (put, loc) {
        (Put::New(path), _) => {
            integrations::add_file(loc, &path, bytes).map(|()| path.to_string_lossy().into_owned())
        }
        (Put::Pasted(name), RepoLoc::Remote(_)) => integrations::upload_paste(loc, &name, bytes),
        (Put::Pasted(name), RepoLoc::Local(_)) => keep_pasted(&name, bytes),
    };
    put.map_err(|error| format!("{error:#}"))
}

/// Keep `bytes` where an agent on this computer can read them. The oldest go.
fn keep_pasted(name: &str, bytes: &[u8]) -> anyhow::Result<String> {
    let folder = muxel_store::data_dir().map(|dir| dir.join("pasted"));
    let folder = folder.ok_or_else(|| anyhow::anyhow!("no data directory"))?;
    for old in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        let written = old.metadata().and_then(|meta| meta.modified());
        let age = written.ok().and_then(|written| written.elapsed().ok());
        if age.is_some_and(|age| age > KEEP_PASTED) {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let path = folder.join(name);
    muxel_store::web::write_private(&path, bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::{below, in_folder};
    use std::path::Path;

    #[test]
    fn paths_keep_the_spelling_of_the_computer_they_are_on() {
        let host = Path::new("/srv/project/");
        for (path, expected) in [
            ("docs/a.md", "/srv/project/docs/a.md"),
            ("/etc/hosts", "/etc/hosts"),
            ("C:/notes.md", "C:/notes.md"),
            ("", "/srv/project/"),
        ] {
            let found = below(host, path, true);
            assert_eq!(found.to_str(), Some(expected), "{path}");
        }
        let here = std::env::temp_dir();
        let file = below(&here, "docs/a.md", false);
        assert_eq!(file, here.join("docs").join("a.md"));
        assert_eq!(in_folder(&file, &here).as_deref(), Some("docs/a.md"));
        assert_eq!(in_folder(Path::new("elsewhere"), &here), None);
        assert_eq!(below(&here, "", false), here);
    }
}
