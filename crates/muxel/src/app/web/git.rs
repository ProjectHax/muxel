//! Git for a browser: what the desktop's Changes panel, its git menus and the menu of
//! a worktree do.

use super::super::{
    ConfirmAction, GitSource, MuxelApp, NotifKind, WorktreeChanges, git_read_error,
};
use super::ask::Did;
use crate::i18n::{t, tf};
use crate::integrations::{self, GitChange, RepoLoc};
use crate::ui_profile;
use anyhow::Context as _;
use gpui::{Context, Window};
use muxel_core::InstanceKind;
use muxel_core::cloud::project_key::normalize_remote;
use muxel_core::git_command::{GitCommandError, parse_git_command};
use muxel_web::{self as web, Ask, DiffOf, GitAct, Repo, RepoPlace, Told, WorktreeAct};
use std::path::Path;
use uuid::Uuid;

/// Finds out what a browser asked, off the UI thread.
pub(super) type Look = Box<dyn FnOnce() -> Result<Told, String> + Send>;

fn source(at: Repo) -> GitSource {
    match at {
        Repo::Project(pid) => GitSource::Project(pid),
        Repo::Worktree(wid) => GitSource::Worktree(wid),
    }
}

fn shown(change: GitChange) -> web::Change {
    web::Change {
        status: change.status,
        path: change.path,
        was: change.orig,
    }
}

impl MuxelApp {
    /// Desktop and browser writes share the same handlers. Tell the caller
    /// directly, including when an earlier Discard question is answered now.
    pub(in super::super) fn refuse_worktree_write(
        &mut self,
        src: GitSource,
        cx: &mut Context<Self>,
    ) -> bool {
        let (GitSource::Worktree(wid) | GitSource::WorktreeCommits(wid)) = src else {
            return false;
        };
        let Some(why) = self.worktree_write_error(wid) else {
            return false;
        };
        if let Some(answer) = self.web.answer.take() {
            answer.refused(why);
        } else {
            self.add_event(NotifKind::Error, t("Worktree busy"), why);
            cx.notify();
        }
        true
    }

    pub(super) fn repo_project(&self, at: Repo) -> Option<Uuid> {
        match at {
            Repo::Project(pid) => Some(pid),
            Repo::Worktree(wid) => self.workspace.worktree(wid).map(|w| w.project_id),
        }
    }

    /// Where git works on `at`.
    fn web_repo(&self, at: Repo) -> Result<RepoLoc, String> {
        let there = self
            .repo_project(at)
            .and_then(|pid| self.workspace.project(pid));
        if there.is_none() {
            return Err(match at {
                Repo::Project(_) => t("That project is closed").to_string(),
                Repo::Worktree(_) => t("That worktree is gone").to_string(),
            });
        }
        self.git_source_loc(source(at)).ok_or_else(|| {
            match at {
                Repo::Project(_) => t("The remote host for this project is not configured."),
                Repo::Worktree(_) => t("On the project's host. Files aren't listed."),
            }
            .to_string()
        })
    }

    /// Everything about git that a browser can ask. Gives back what is about something
    /// else.
    pub(super) fn web_look_at_git(&self, ask: Ask) -> Result<Result<Look, String>, Ask> {
        Ok(match ask {
            Ask::Changes { at } => self.web_changes(at),
            Ask::Worktrees { project } => Ok(self.web_worktrees(project)),
            Ask::Diff { of } => self.web_diff(of),
            Ask::GitCommand { project, line } => self.web_git_command(project, &line),
            Ask::PullRequest { worktree, new } => self.web_pull_request(worktree, new),
            other => return Err(other),
        })
    }

    fn web_changes(&self, at: Repo) -> Result<Look, String> {
        let loc = self.web_repo(at)?;
        Ok(Box::new(move || {
            let _git = ui_profile::git_caller("web-changes");
            let files = integrations::git_status(&loc);
            let files = files.map_err(|error| git_read_error(&error).to_string())?;
            let place = integrations::git_place(&loc);
            Ok(Told::Changes(web::Changes {
                listed_in: place.map(|place| RepoPlace {
                    top: place.top,
                    prefix: place.prefix,
                }),
                files: files.into_iter().map(shown).collect(),
            }))
        }))
    }

    fn web_worktrees(&self, pid: Uuid) -> Look {
        // On a host, each would take SSH calls every time.
        let on_host = self.local_root(pid).is_err();
        let worktrees = self.workspace.worktrees.iter();
        let worktrees: Vec<_> = worktrees
            .filter(|worktree| worktree.project_id == pid)
            .map(|worktree| {
                let there = web::WorktreeFiles {
                    worktree: super::show::web_worktree(worktree),
                    branch: worktree.branch.clone(),
                    base: self.worktree_base(worktree),
                    used: !self.workspace.instances_using(worktree.id).is_empty(),
                    committed: Vec::new(),
                    uncommitted: Vec::new(),
                    error: on_host
                        .then(|| t("On the project's host. Files aren't listed.").to_string()),
                };
                (there, worktree.path.clone())
            })
            .collect();
        Box::new(move || {
            let _git = ui_profile::git_caller("web-worktrees");
            let read = worktrees.into_iter().map(|(mut there, path)| {
                if !on_host {
                    let changes = WorktreeChanges::read(path, there.base.clone());
                    there.committed = changes.committed.into_iter().map(shown).collect();
                    there.uncommitted = changes.uncommitted.into_iter().map(shown).collect();
                    there.error = changes.error.map(|error| error.to_string());
                }
                there
            });
            Ok(Told::Worktrees(web::Worktrees {
                worktrees: read.collect(),
            }))
        })
    }

    fn web_diff(&self, of: DiffOf) -> Result<Look, String> {
        let read: Box<dyn FnOnce() -> String + Send> = match of {
            DiffOf::File { at, path } => {
                let loc = self.web_repo(at)?;
                Box::new(move || integrations::git_diff_for(&loc, &path))
            }
            DiffOf::Commits {
                worktree,
                base,
                path,
                was,
            } => {
                let loc = self.web_repo(Repo::Worktree(worktree))?;
                Box::new(move || {
                    integrations::git_committed_diff_for(&loc, &base, &path, was.as_deref())
                })
            }
            DiffOf::Pane { pane } => {
                let there = self.workspace.instance(pane);
                let there = there.filter(|pane| pane.kind == InstanceKind::Diff);
                let folder = there.and_then(|pane| pane.editor_path.clone());
                let folder = folder.ok_or_else(|| t("That pane is closed").to_string())?;
                let base = self.diff_base(&folder);
                Box::new(move || integrations::git_diff(&folder, None, base.as_deref()))
            }
        };
        Ok(Box::new(move || {
            let _git = ui_profile::git_caller("web-diff");
            Ok(Told::Diff(web::Diff { text: read() }))
        }))
    }

    fn web_git_command(&self, project: Uuid, line: &str) -> Result<Look, String> {
        let loc = self.web_repo(Repo::Project(project))?;
        let args = parse_git_command(line, loc.uses_windows_paths()).map_err(|error| {
            match error {
                GitCommandError::Empty => t("Type a git command."),
                GitCommandError::Unbalanced => {
                    t("A quote isn't closed (or the line ends in a backslash).")
                }
            }
            .to_string()
        })?;
        Ok(Box::new(move || {
            let run = integrations::git_user_command(&loc, &args);
            let run = run.map_err(|error| error.to_string())?;
            Ok(Told::GitCommand(web::GitOutput {
                code: run.code,
                output: run.output,
            }))
        }))
    }

    /// The desktop has GitHub's tool open the page, which opens on this computer.
    fn web_pull_request(&self, wid: Uuid, new: bool) -> Result<Look, String> {
        if new && let Some(why) = self.worktree_write_error(wid) {
            return Err(why);
        }
        let RepoLoc::Local(folder) = self.web_repo(Repo::Worktree(wid))? else {
            return Err(t("it is on the project's host").to_string());
        };
        let branch = self.workspace.worktree(wid).map(|w| w.branch.clone());
        let branch = branch.unwrap_or_default();
        Ok(Box::new(move || {
            let url = if new {
                new_pull_request(&folder, &branch)
            } else {
                integrations::pr_url(&folder)
            };
            let url = url.map_err(|error| error.to_string())?;
            Ok(Told::PullRequest(web::PullRequest { url }))
        }))
    }

    pub(super) fn web_stage(
        &mut self,
        at: Repo,
        path: String,
        stage: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_repo(at)?;
        let (done, failed) = if stage {
            (t("Staged"), t("Stage failed"))
        } else {
            (t("Unstaged"), t("Unstage failed"))
        };
        self.run_git_source(
            source(at),
            done.into(),
            failed.into(),
            move |loc| match stage {
                true => integrations::git_stage_path(loc, &path),
                false => integrations::git_unstage_path(loc, &path),
            },
            window,
            cx,
        );
        Ok(None)
    }

    pub(super) fn web_discard_file(
        &mut self,
        at: Repo,
        path: String,
        listed_in: Option<RepoPlace>,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_repo(at)?;
        let listed_in = listed_in.map(|place| integrations::RepoPlace {
            top: place.top,
            prefix: place.prefix,
        });
        self.ask_discard_file(source(at), path, listed_in, cx);
        Ok(None)
    }

    pub(super) fn web_git(
        &mut self,
        pid: Uuid,
        act: GitAct,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_repo(Repo::Project(pid))?;
        type Op = Box<dyn FnOnce(&RepoLoc) -> anyhow::Result<String> + Send>;
        let (done, failed, op): (String, _, Op) = match act {
            GitAct::Commit { message, .. } if message.trim().is_empty() => {
                return Err(t("Type a message for the commit.").to_string());
            }
            GitAct::Commit {
                message,
                paths: None,
            } => (
                t("Committed all changes").into(),
                t("Commit failed"),
                Box::new(move |loc| integrations::git_commit_all(loc, message.trim())),
            ),
            GitAct::Commit {
                message,
                paths: Some(paths),
            } => (
                t("Committed").into(),
                t("Commit failed"),
                Box::new(move |loc| integrations::git_commit_paths(loc, message.trim(), &paths)),
            ),
            GitAct::Push => (
                t("Pushed").into(),
                t("Push failed"),
                Box::new(integrations::git_push),
            ),
            GitAct::Pull => (
                t("Pulled").into(),
                t("Pull failed"),
                Box::new(integrations::git_pull),
            ),
            GitAct::Fetch => (
                t("Fetched").into(),
                t("Fetch failed"),
                Box::new(integrations::git_fetch),
            ),
            GitAct::Stash => (
                t("Stashed").into(),
                t("Stash failed"),
                Box::new(integrations::git_stash),
            ),
            GitAct::NewBranch { name } => (
                tf("Created branch {value}", &[("value", name.trim())]),
                t("Couldn't create branch"),
                Box::new(move |loc| integrations::create_branch(loc, name.trim())),
            ),
            GitAct::PopStash => {
                self.request_stash_pop(pid, cx);
                return Ok(None);
            }
            GitAct::DropStash => {
                self.request_stash_drop(pid, cx);
                return Ok(None);
            }
            GitAct::SwitchBranch { branch } => {
                self.switch_branch(pid, branch, window, cx);
                return Ok(None);
            }
        };
        self.run_project_git(pid, done, failed.into(), op, window, cx);
        Ok(None)
    }

    pub(super) fn web_worktree_act(
        &mut self,
        wid: Uuid,
        act: WorktreeAct,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        if self.workspace.worktree(wid).is_none() {
            return Err(t("That worktree is gone").to_string());
        }
        // The desktop asks what to do with it, or does what it was told there.
        let asked = self.pending_worktree_dispose.iter().any(|d| d.wid == wid);
        if asked && !matches!(act, WorktreeAct::Push) {
            let why = t("The desktop has a question open about this worktree");
            return Err(why.to_string());
        }
        match act {
            WorktreeAct::Push => self.worktree_push_branch(wid, window, cx),
            WorktreeAct::MergeInto { branch } => self.worktree_merge_into(wid, branch, window, cx),
            WorktreeAct::DiscardChanges => self.ask_discard_changes(wid, cx),
            WorktreeAct::Discard => self.ask_discard_worktree(wid, cx),
            WorktreeAct::Delete => self.ask_delete_worktree(wid, cx),
        }
        Ok(None)
    }

    /// Ask before worktree `wid` goes back to its base.
    pub(in super::super) fn ask_discard_changes(&mut self, wid: Uuid, cx: &mut Context<Self>) {
        if self.refuse_worktree_write(GitSource::Worktree(wid), cx) {
            return;
        }
        self.request_confirm(
            t("Discard changes?"),
            "Reset this worktree to its base branch, discarding all the agent's work \
             (uncommitted changes and commits). The worktree is kept.",
            t("Discard changes"),
            ConfirmAction::DiscardWorktreeChanges(wid),
            cx,
        )
    }

    /// Ask before worktree `wid` goes with whatever is in it.
    pub(in super::super) fn ask_discard_worktree(&mut self, wid: Uuid, cx: &mut Context<Self>) {
        self.request_confirm(
            t("Discard worktree?"),
            t("Close its panes and delete the worktree and its branch."),
            t("Discard worktree"),
            ConfirmAction::DiscardWorktree(wid),
            cx,
        )
    }

    /// Ask before the changes to `path` go, from a list that was read `listed_in` a place.
    pub(in super::super) fn ask_discard_file(
        &mut self,
        src: GitSource,
        path: String,
        listed_in: Option<integrations::RepoPlace>,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_worktree_write(src, cx) {
            return;
        }
        self.request_confirm(
            t("Discard changes?"),
            tf(
                "This permanently discards your changes to {path}.",
                &[("path", &path)],
            ),
            t("Discard"),
            ConfirmAction::DiscardFilePath {
                src,
                path,
                listed_in,
            },
            cx,
        );
    }
}

/// Push `branch`, and say where a pull request for it is made.
fn new_pull_request(folder: &Path, branch: &str) -> anyhow::Result<String> {
    let origin = integrations::origin_url(folder)?;
    let page = new_pull_request_page(&origin, branch);
    let page = page.with_context(|| {
        tf(
            "muxel doesn't know the web page of {origin}.",
            &[("origin", &origin)],
        )
    })?;
    integrations::push_branch(folder, branch)?;
    Ok(page)
}

/// Where GitHub makes a pull request for `branch` of the repository at `origin`.
fn new_pull_request_page(origin: &str, branch: &str) -> Option<String> {
    let repository = normalize_remote(origin)?;
    // A name for a host in SSH's settings, or a folder.
    if !repository.split('/').next()?.contains('.') {
        return None;
    }
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_./~".contains(&byte);
    let branch: String = branch
        .bytes()
        .map(|byte| match plain(byte) {
            true => char::from(byte).to_string(),
            false => format!("%{byte:02X}"),
        })
        .collect();
    Some(format!("https://{repository}/pull/new/{branch}"))
}

#[cfg(test)]
mod tests {
    use super::new_pull_request_page;

    #[test]
    fn a_pull_request_is_made_on_the_repositorys_own_page() {
        for origin in [
            "git@github.com:Org/Repo.git",
            "https://token@github.com/org/repo",
        ] {
            assert_eq!(
                new_pull_request_page(origin, "muxel/a#1").as_deref(),
                Some("https://github.com/org/repo/pull/new/muxel/a%231"),
            );
        }
        for nowhere in ["git@work:org/repo.git", "../repo", "/srv/repo.git"] {
            assert_eq!(new_pull_request_page(nowhere, "main"), None, "{nowhere}");
        }
    }
}
