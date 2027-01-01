//! A pane needn't belong to the worktree it will resume in.
use super::{MuxelApp, NotifKind, home_dir, is_claude_program};
use crate::i18n::{t, tf};
use gpui::{App, Context};
use muxel_core::{ClaudeSessionRequest, InstanceKind};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Resume {
    pane: Uuid,
    claude_pane: bool,
    claude: Option<String>,
    path: Option<PathBuf>,
    dir: PathBuf,
}

/// Resolve symlinks and the spelling on disk, including Windows short names.
/// An inaccessible folder is not proof that it is safe to remove.
fn inside(dir: &Path, folder: &Path, canon_folder: Option<&Path>) -> std::io::Result<bool> {
    if !dir.components().any(|c| c == Component::ParentDir) && dir.starts_with(folder) {
        return Ok(true);
    }
    let Some(canon_folder) = canon_folder else {
        return Ok(false);
    };
    if !dir.try_exists()? {
        return Ok(false);
    }
    Ok(dir.canonicalize()?.starts_with(canon_folder))
}

fn resumes_inside(
    home: Option<&Path>,
    data_dir: Option<&Path>,
    panes: &[Resume],
    folder: &Path,
) -> std::io::Result<Option<Uuid>> {
    let canon_folder = if folder.try_exists()? {
        Some(folder.canonicalize()?)
    } else {
        None
    };
    let mut checked = HashSet::new();
    let mut claude_panes = HashSet::new();
    let mut owners = Vec::new();
    let mut requests = Vec::new();
    for pane in panes {
        if checked.insert(&pane.dir) && inside(&pane.dir, folder, canon_folder.as_deref())? {
            return Ok(Some(pane.pane));
        }
        if pane.claude_pane {
            claude_panes.insert(pane.pane);
        }
        let Some(id) = &pane.claude else { continue };
        owners.push(pane.pane);
        requests.push(ClaudeSessionRequest {
            id: id.clone(),
            path: pane.path.clone(),
            cwd: Some(pane.dir.clone()),
        });
    }
    // Check unconsumed Claude SessionStart hook receipts too: a sleeping pane
    // can have switched conversations or folders before session discovery ran.
    if !claude_panes.is_empty()
        && let (Some(data_dir), Some(home)) = (data_dir, home)
    {
        let snapshots =
            crate::session_binding::claude_bindings_for_batch(data_dir, &claude_panes, home)?;
        for (pane_id, snapshot) in snapshots {
            let binding = snapshot.binding.map_err(std::io::Error::other)?;
            if let Some(binding) = binding {
                if inside(&binding.cwd, folder, canon_folder.as_deref())? {
                    return Ok(Some(pane_id));
                }
                owners.push(pane_id);
                requests.push(ClaudeSessionRequest {
                    id: binding.id,
                    path: Some(binding.path),
                    cwd: Some(binding.cwd),
                });
            }
        }
    }
    if requests.is_empty() {
        return Ok(None);
    }
    let home = home.ok_or_else(|| std::io::Error::other("No home folder"))?;
    let mut kept = Ok(None);
    muxel_core::discover_claude_sessions(home, &requests, |index, found| {
        if matches!(kept, Ok(None)) {
            kept = found.and_then(|found| {
                let Some(session) = found else {
                    return Ok(None);
                };
                // Discovery drops unreadable and missing directories. Distinguish
                // an unreadable transcript from one with no change of folder.
                let dir = match session.cwd {
                    Some(dir) => Some(dir),
                    None => muxel_core::claude_session_cwd(&session.path)?,
                };
                let used = dir
                    .map(|dir| inside(&dir, folder, canon_folder.as_deref()))
                    .transpose()?
                    .unwrap_or(false);
                Ok(used.then_some(owners[index]))
            });
        }
    });
    kept
}

impl MuxelApp {
    fn worktree_users(&self, folder: &Path, cx: &App) -> Result<Vec<Resume>, Uuid> {
        let mut users = Vec::new();
        for pane in &self.workspace.instances {
            if pane.kind != InstanceKind::Terminal {
                continue;
            }
            let Some(project) = self
                .workspace
                .project(pane.project_id)
                .filter(|p| !p.is_remote())
            else {
                continue;
            };
            let view = self.terminal_view(pane.id);
            let dir = view
                .and_then(|v| v.read(cx).session().cwd())
                .or_else(|| pane.working_directory())
                .unwrap_or(&project.root_path);
            if !dir.components().any(|c| c == Component::ParentDir) && dir.starts_with(folder) {
                return Err(pane.id);
            }
            let claude_pane = !pane.literal_argv && is_claude_program(pane.program.as_deref());
            // A live session's cwd is its launch folder. Only the transcript
            // knows where /cd took the conversation after that.
            users.push(Resume {
                pane: pane.id,
                claude_pane,
                claude: pane
                    .session_id
                    .clone()
                    .filter(|_| claude_pane && pane.session_started),
                path: pane.session_path.clone(),
                dir: dir.to_path_buf(),
            });
        }
        Ok(users)
    }

    fn keep_for_user(&mut self, wid: Option<Uuid>, pane: Option<Uuid>, cx: &mut Context<Self>) {
        let why = match pane.and_then(|id| self.workspace.instance(id)) {
            Some(pane) => tf(
                "{pane} uses this worktree.",
                &[("pane", pane.display_name())],
            ),
            None => t("muxel couldn't rule out a pane resuming in this worktree. Try again later.")
                .to_string(),
        };
        self.add_event(NotifKind::Error, t("Worktree kept"), why);
        if let Some(wid) = wid {
            self.keep_worktree(wid, cx);
        }
        cx.notify();
    }

    /// No pane of the worktree remains. Check the other local terminals before
    /// removing the folder. Resolve paths and transcripts together off the UI thread.
    pub(super) fn when_unused(
        &mut self,
        wid: Option<Uuid>,
        folder: PathBuf,
        cx: &mut Context<Self>,
        remove: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if wid.is_some_and(|wid| self.worktree_going(wid, cx)) {
            return;
        }
        let panes = match self.worktree_users(&folder, cx) {
            Err(pane) => return self.keep_for_user(wid, Some(pane), cx),
            Ok(panes) if panes.is_empty() => return remove(self, cx),
            Ok(panes) => panes,
        };
        self.when_unused_step(wid, folder, panes, HashSet::new(), 2, cx, remove);
    }

    #[allow(clippy::too_many_arguments)]
    fn when_unused_step(
        &mut self,
        wid: Option<Uuid>,
        folder: PathBuf,
        to_check: Vec<Resume>,
        mut checked: HashSet<Resume>,
        retries_left: u8,
        cx: &mut Context<Self>,
        remove: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let home = home_dir();
        let data_dir = muxel_store::data_dir();
        self.worktrees_going.extend(wid);
        let workspace = self.current_workspace;
        let done = self.when_done();
        let check = cx.background_executor().spawn(async move {
            let result = resumes_inside(home.as_deref(), data_dir.as_deref(), &to_check, &folder);
            (folder, to_check, result)
        });
        cx.spawn(async move |this, cx| {
            let (folder, scanned, result) = check.await;
            done.say(&this, cx, |app, cx| {
                if let Some(wid) = wid {
                    app.worktrees_going.remove(&wid);
                    if app.workspace.worktree(wid).is_none_or(|w| w.path != folder)
                        || !app.workspace.instances_using(wid).is_empty()
                    {
                        return;
                    }
                }
                if workspace != app.current_workspace {
                    return;
                }
                match result {
                    Ok(None) => {
                        checked.extend(scanned);
                        match app.worktree_users(&folder, cx) {
                            Err(pane) => app.keep_for_user(wid, Some(pane), cx),
                            Ok(current) => {
                                let unseen: Vec<Resume> = current
                                    .into_iter()
                                    .filter(|pane| !checked.contains(pane))
                                    .collect();
                                if unseen.is_empty() {
                                    remove(app, cx);
                                } else if retries_left > 0 {
                                    app.when_unused_step(
                                        wid,
                                        folder,
                                        unseen,
                                        checked,
                                        retries_left - 1,
                                        cx,
                                        remove,
                                    );
                                } else {
                                    app.keep_for_user(wid, None, cx);
                                }
                            }
                        }
                    }
                    Ok(Some(pane)) => app.keep_for_user(wid, Some(pane), cx),
                    Err(_) => app.keep_for_user(wid, None, cx),
                }
            });
        })
        .detach();
    }
}
