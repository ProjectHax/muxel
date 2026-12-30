//! A pane needn't belong to the worktree it will resume in.
use super::{MuxelApp, NotifKind, home_dir, is_claude_program};
use crate::i18n::{t, tf};
use gpui::{App, Context};
use muxel_core::{ClaudeSessionRequest, InstanceKind};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(PartialEq)]
struct Resume {
    pane: Uuid,
    claude: Option<String>,
    path: Option<PathBuf>,
    dir: PathBuf,
}

/// Resolve symlinks and the spelling on disk, including Windows short names.
/// An inaccessible folder is not proof that it is safe to remove.
fn inside(dir: &Path, folder: &Path) -> std::io::Result<bool> {
    if dir.starts_with(folder) {
        return Ok(true);
    }
    if !folder.try_exists()? || !dir.try_exists()? {
        return Ok(false);
    }
    Ok(dir.canonicalize()?.starts_with(folder.canonicalize()?))
}

fn resumes_inside(
    home: Option<&Path>,
    panes: &[Resume],
    folder: &Path,
) -> std::io::Result<Option<Uuid>> {
    let mut checked = std::collections::HashSet::new();
    let mut owners = Vec::new();
    let mut requests = Vec::new();
    for pane in panes {
        if checked.insert(&pane.dir) && inside(&pane.dir, folder)? {
            return Ok(Some(pane.pane));
        }
        let Some(id) = &pane.claude else { continue };
        owners.push(pane.pane);
        requests.push(ClaudeSessionRequest {
            id: id.clone(),
            path: pane.path.clone(),
            cwd: Some(pane.dir.clone()),
        });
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
                    .map(|dir| inside(&dir, folder))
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
            if dir.starts_with(folder) {
                return Err(pane.id);
            }
            // A live session's cwd is its launch folder. Only the transcript
            // knows where /cd took the conversation after that.
            users.push(Resume {
                pane: pane.id,
                claude: pane
                    .session_id
                    .clone()
                    .filter(|_| is_claude_program(pane.program.as_deref())),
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
        let home = home_dir();
        self.worktrees_going.extend(wid);
        let workspace = self.current_workspace;
        let done = self.when_done();
        let check = cx.background_executor().spawn(async move {
            let result = resumes_inside(home.as_deref(), &panes, &folder);
            (folder, panes, result)
        });
        cx.spawn(async move |this, cx| {
            let (folder, panes, result) = check.await;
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
                    Ok(None) if app.worktree_users(&folder, cx) == Ok(panes) => {
                        remove(app, cx);
                        if let Some(wid) = wid
                            && app.workspace.worktree(wid).is_none()
                            && let Some(engine) = &mut app.workflow_engine
                        {
                            engine.worktree_removed(wid);
                        }
                    }
                    result => app.keep_for_user(wid, result.ok().flatten(), cx),
                }
            });
        })
        .detach();
    }
}
