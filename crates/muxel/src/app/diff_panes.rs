//! When diff panes run `git diff`, and how they learn their files changed.
//!
//! [`DiffSchedule`] decides when each pane is due. This keeps it fed: which
//! panes are on screen (checked every frame), what the file watcher saw, and
//! when a refresh lands. A pane's first refresh resolves its repository's
//! [`DiffPlan`] and watches what [`diff_sources`] builds from it, so a
//! visible pane runs git when its tracked files or HEAD's branch change. One
//! that can't be watched refreshes every 1.5 s while visible, as before.
//! Each refresh of a watched pane first checks HEAD and the index against
//! its plan's [`PlanInputs`], and a watcher overflow re-plans too, so a lost
//! event can't leave the plan filtering by stale tracked files.
//!
//! A pane over a muxel worktree diffs against the branch the worktree came
//! from ([`MuxelApp::diff_base`]), and its watch follows that branch too.
//!
//! The Changes panel's two lists run on the same schedule. The Files list of a
//! project on this computer is watched like a diff pane while it's on screen, at
//! its repository's root, and wakes for untracked files as well: each refresh's
//! `git status` says which paths git ignores, for the watch to leave alone. The
//! Worktrees list, and a project on a host, refresh every 1.5 s.

use super::watching::WatchTarget;
use super::{GitDiffTab, MuxelApp};
use crate::file_watch::{diff_sources, status_sources};
use crate::integrations::{self, DiffPlan, GitChange, PlanInputs, RepoLoc, RepoPlace};
use crate::ui_profile;
use gpui::{App, Context, Task, WeakEntity};
use muxel_core::diff_schedule::DiffSchedule;
use muxel_core::file_watch::{TrackedFiles, WatchFilter, WatchId, WatchSpec};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

/// The Changes panel's lists, in the schedule beside the diff panes.
pub(super) const CHANGES_FILES: Uuid = Uuid::from_u128(1);
pub(super) const CHANGES_WORKTREES: Uuid = Uuid::from_u128(2);

/// Refresh state for every open diff pane, and for the Changes panel.
#[derive(Default)]
pub(super) struct DiffPanes {
    pub(super) schedule: DiffSchedule,
    pub(super) sources: HashMap<Uuid, DiffSource>,
    /// The diff panes open, and those on screen, at the last frame.
    open: HashSet<Uuid>,
    visible: HashSet<Uuid>,
    /// The Changes list on screen at the last frame, with the project and
    /// folder it lists.
    changes: Option<(Uuid, (Uuid, PathBuf))>,
    /// Counts the changes of `changes`, so a refresh knows the one it began in.
    pub(super) showing: u64,
    /// No refresh begun since `changes` last changed has landed.
    pub(super) unread: bool,
    /// When the timer below wakes; `None` while nothing is due without news.
    armed: Option<Instant>,
    timer: Option<Task<()>>,
}

/// What one pane's refreshes read.
pub(super) struct DiffSource {
    dir: PathBuf,
    /// What the last refresh diffed against (see [`MuxelApp::diff_base`]),
    /// whose branch its plan watches.
    base: Option<String>,
    /// The repository's top level from the last [`DiffPlan`]. `None` before
    /// the first refresh, or where `dir` isn't in a work tree.
    toplevel: Option<String>,
    /// What the last plan was read from (see [`PlanInputs`]).
    inputs: PlanInputs,
    /// Resolve the plan again at the next refresh: none yet, HEAD or the
    /// index changed, a tracked directory came or went, the watcher lost
    /// events, the watch was lost or failed, or `dir` was gone.
    pub(super) replan: bool,
    pub(super) watch: Option<WatchId>,
    /// The tracked files `watch` filters by, for the next plan to compare.
    tracked: Option<Arc<TrackedFiles>>,
    /// A Changes list's last plan. Its watch is built again with each refresh,
    /// from this and what `git status` said.
    plan: Option<Arc<DiffPlan>>,
}

impl DiffSource {
    /// Not planned yet, so its first refresh does that.
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            base: None,
            toplevel: None,
            inputs: PlanInputs::default(),
            replan: true,
            watch: None,
            tracked: None,
            plan: None,
        }
    }
}

/// One refresh of a Changes list's uncommitted files, run off the UI thread.
pub(super) struct StatusJob {
    loc: RepoLoc,
    /// What the list is watched by; `None` while it polls.
    plan: Option<Arc<DiffPlan>>,
    replan: bool,
}

/// What a [`StatusJob`] read.
pub(super) struct StatusRead {
    pub(super) files: anyhow::Result<Vec<GitChange>>,
    /// Where the folder sits in its repository.
    pub(super) place: Option<RepoPlace>,
    /// `None` where the list goes on polling.
    pub(super) watch: Option<StatusWatch>,
    /// The next refresh plans the watch again: the folder is in no repository yet, or
    /// one is being made there.
    pub(super) replan: bool,
}

/// What a Changes list is watched by from now on.
#[derive(Default)]
pub(super) struct StatusWatch {
    plan: Option<Arc<DiffPlan>>,
    spec: Option<WatchSpec>,
    /// As [`Planned::retracked`].
    retracked: bool,
}

impl StatusJob {
    pub(super) fn run(self) -> StatusRead {
        // Read each time: the folder's repository can become another one.
        let place = integrations::git_place(&self.loc);
        let watched = self.plan.is_some() || self.replan;
        let (RepoLoc::Local(folder), Some(at), true) = (&self.loc, &place, watched) else {
            return StatusRead {
                files: integrations::git_status(&self.loc),
                replan: place.is_none(),
                place,
                watch: None,
            };
        };
        // `git init` needs a while after its `.git` came, and nothing tells when it's
        // done. The list polls until then.
        if at.has_unread_git() {
            return StatusRead {
                files: integrations::git_status(&self.loc),
                place,
                watch: Some(StatusWatch::default()),
                replan: true,
            };
        }
        let root = at.root(folder);
        let (kept, old) = match self.plan {
            // As for a diff pane, HEAD or the index can have moved unreported.
            Some(plan) if !self.replan && plan.toplevel == at.top && plan.inputs.current() => {
                (Some(plan), None)
            }
            old => (None, old),
        };
        let replanned = kept.is_none();
        let plan = kept
            .or_else(|| integrations::diff_plan(&root, None).map(Arc::new))
            .filter(|plan| plan.settled);
        let read = plan
            .as_ref()
            .and_then(|_| integrations::git_status_to_watch(&self.loc).ok());
        // A repository that can't be watched, or a git that can't say what it
        // ignores: the list polls.
        let (Some(plan), Some((files, untracked))) = (plan, read) else {
            return StatusRead {
                files: integrations::git_status(&self.loc),
                place,
                watch: Some(StatusWatch::default()),
                replan: false,
            };
        };
        let retracked = replanned && old.is_none_or(|old| old.tracked != plan.tracked);
        StatusRead {
            files: Ok(files),
            place,
            watch: Some(StatusWatch {
                spec: status_sources(&root, &plan, untracked),
                plan: Some(plan),
                retracked,
            }),
            replan: false,
        }
    }
}

/// One refresh, run off the UI thread.
struct DiffJob {
    pane: Uuid,
    dir: PathBuf,
    base: Option<String>,
    toplevel: Option<String>,
    /// The watched plan's inputs, checked before reusing it; `None` for a
    /// pane that polls, which doesn't need its plan.
    inputs: Option<PlanInputs>,
    replan: bool,
    tracked: Option<Arc<TrackedFiles>>,
}

/// A refresh's new plan.
struct Planned {
    /// The top level it resolved.
    toplevel: Option<String>,
    inputs: PlanInputs,
    /// The watch built from it.
    spec: Option<WatchSpec>,
    /// It tracks other files than the pane's watch filtered by, so writes
    /// to them since this refresh's `git diff` went unrouted.
    retracked: bool,
}

struct DiffResult {
    pane: Uuid,
    text: String,
    /// `None` when it reused the pane's plan.
    planned: Option<Planned>,
    /// `dir` was gone: resolve the plan once it's back.
    gone: bool,
}

impl DiffJob {
    fn run(self) -> DiffResult {
        // A folder that's gone runs no git while it stays gone.
        if !self.dir.is_dir() {
            return DiffResult {
                pane: self.pane,
                text: integrations::not_a_git_repo(&self.dir),
                planned: Some(Planned {
                    toplevel: None,
                    inputs: PlanInputs::default(),
                    spec: None,
                    retracked: false,
                }),
                gone: true,
            };
        }
        // A watched plan whose HEAD or index moved unreported (a lost
        // event) would keep filtering by the old tracked files.
        let stale = self.inputs.as_ref().is_some_and(|inputs| !inputs.current());
        let (toplevel, planned) = if self.replan || stale {
            let plan: Option<DiffPlan> = integrations::diff_plan(&self.dir, self.base.as_deref());
            let spec = plan.as_ref().and_then(|plan| diff_sources(&self.dir, plan));
            // Here, off the UI thread: a pane can track thousands of files.
            let retracked = match (&self.tracked, spec.as_ref().map(|spec| &spec.filter)) {
                (Some(old), Some(WatchFilter::Tracked(new))) => old != new,
                _ => true,
            };
            let inputs = plan
                .as_ref()
                .map(|plan| plan.inputs.clone())
                .unwrap_or_default();
            let toplevel = plan.map(|plan| plan.toplevel);
            let planned = Planned {
                toplevel: toplevel.clone(),
                inputs,
                spec,
                retracked,
            };
            (toplevel, Some(planned))
        } else {
            (self.toplevel, None)
        };
        DiffResult {
            pane: self.pane,
            text: integrations::git_diff(&self.dir, toplevel.as_deref(), self.base.as_deref()),
            planned,
            gone: false,
        }
    }
}

impl MuxelApp {
    /// What a diff pane over `dir` compares with, when `dir` is one of muxel's
    /// worktrees: [`Self::worktree_base`]. `None` diffs against HEAD.
    pub(super) fn diff_base(&self, dir: &Path) -> Option<String> {
        let worktree = self.workspace.worktrees.iter().find(|w| w.path == dir)?;
        self.worktree_base(worktree)
    }

    /// The branch a worktree's diffs compare with: the one it was made from,
    /// or, for one made before muxel recorded that, its project checkout's
    /// current branch as the branch poll last read it.
    pub(super) fn worktree_base(&self, worktree: &muxel_core::Worktree) -> Option<String> {
        worktree.base.clone().or_else(|| {
            self.project_branches
                .get(&worktree.project_id)
                .cloned()
                .flatten()
        })
    }

    /// Run each frame, in any window: tell the schedule which diff panes and which
    /// Changes list are on screen, then refresh what came into view. Both come
    /// first, so the frame that covers them starts no refresh.
    pub(super) fn sync_diff_visibility(&mut self, cx: &mut Context<Self>) {
        let panes = self.sync_shown_diffs(cx);
        let changes = self.sync_shown_changes();
        if panes || changes {
            self.pump_diffs(cx);
        }
    }

    /// Tell the schedule which diff panes are open and on screen, docked in a
    /// shown tab or popped out, and whether that changed.
    fn sync_shown_diffs(&mut self, cx: &App) -> bool {
        let diffs: Vec<_> = self
            .editor_views()
            .filter_map(|(iid, editor)| {
                let editor = editor.read(cx);
                editor
                    .is_diff()
                    .then(|| editor.diff_dir().map(|dir| (iid, dir.to_path_buf())))
                    .flatten()
            })
            .collect();
        // Walk the layout only when there's a diff pane to place.
        if diffs.is_empty() && self.diff_panes.open.is_empty() {
            return false;
        }
        let open: HashSet<Uuid> = diffs.iter().map(|(iid, _)| *iid).collect();
        let shown: HashSet<Uuid> = self.shown_layout_tabs().into_iter().collect();
        let visible: HashSet<Uuid> = open
            .iter()
            .filter(|iid| shown.contains(iid) || self.popouts.contains_key(iid))
            .copied()
            .collect();
        if open == self.diff_panes.open && visible == self.diff_panes.visible {
            return false;
        }
        for (iid, dir) in diffs {
            self.diff_panes
                .sources
                .entry(iid)
                .or_insert_with(|| DiffSource::new(dir));
        }
        let closed: Vec<Uuid> = self
            .diff_panes
            .sources
            .keys()
            .filter(|iid| !open.contains(iid) && **iid != CHANGES_FILES)
            .copied()
            .collect();
        for iid in closed {
            self.drop_diff_source(iid);
            self.diff_panes.schedule.remove(iid);
        }
        for iid in &open {
            self.diff_panes
                .schedule
                .set_visible(*iid, visible.contains(iid));
        }
        self.diff_panes.open = open;
        self.diff_panes.visible = visible;
        true
    }

    fn drop_diff_source(&mut self, pane: Uuid) {
        let source = self.diff_panes.sources.remove(&pane);
        if let Some(id) = source.and_then(|source| source.watch) {
            self.drop_watch(id);
        }
    }

    /// Tell the schedule which of the Changes panel's lists is on screen, and
    /// whether that changed. One coming into view refreshes at once, and so does
    /// one that lists another project.
    fn sync_shown_changes(&mut self) -> bool {
        let list = match self.git_diff_tab {
            GitDiffTab::Files => CHANGES_FILES,
            GitDiffTab::Worktrees => CHANGES_WORKTREES,
        };
        let shown = self
            .changes_drawn()
            .then(|| self.changes_source())
            .flatten()
            .map(|source| (list, source));
        if shown == self.diff_panes.changes {
            return false;
        }
        for id in [CHANGES_FILES, CHANGES_WORKTREES] {
            let visible = shown.as_ref().is_some_and(|(list, _)| *list == id);
            self.diff_panes.schedule.set_visible(id, visible);
            if visible {
                self.diff_panes.schedule.request(id);
            }
        }
        // Out of sight it isn't watched, and another folder needs another watch.
        self.drop_diff_source(CHANGES_FILES);
        self.diff_panes.schedule.set_watched(CHANGES_FILES, false);
        if let Some((CHANGES_FILES, (pid, folder))) = &shown
            && self.local_root(*pid).is_ok()
        {
            let source = DiffSource::new(folder.clone());
            self.diff_panes.sources.insert(CHANGES_FILES, source);
        }
        self.diff_panes.changes = shown;
        self.diff_panes.showing += 1;
        self.diff_panes.unread = true;
        true
    }

    /// Refresh the Changes panel at the first chance: its refresh button, or
    /// after muxel ran git itself, whether or not that went well. Off screen it
    /// runs nothing, and refreshes when it's shown.
    pub(super) fn request_changes(&mut self, cx: &mut Context<Self>) {
        let Some((list, _)) = self.diff_panes.changes else {
            return;
        };
        self.diff_panes.schedule.request(list);
        // Not before the caller is done: it may remove another worktree next,
        // and on Windows a folder git is reading in can't go.
        let app = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = app.update(cx, |app, cx| app.pump_diffs(cx));
        });
    }

    /// The next refresh of Changes list `list`, over `loc`.
    pub(super) fn status_job(&mut self, list: Uuid, loc: RepoLoc) -> StatusJob {
        // Once the watcher has failed there's nothing to plan for.
        let failed = matches!(self.file_watch, Some(None));
        let source = self.diff_panes.sources.get_mut(&list);
        match source.filter(|_| !failed) {
            Some(source) => StatusJob {
                loc,
                plan: source.watch.and(source.plan.clone()),
                replan: std::mem::take(&mut source.replan),
            },
            None => StatusJob {
                loc,
                plan: None,
                replan: false,
            },
        }
    }

    /// Watch `list` as its refresh said, or let it go on polling. `replan`: as
    /// [`StatusRead::replan`].
    pub(super) fn watch_status(
        &mut self,
        list: Uuid,
        replan: bool,
        watch: Option<StatusWatch>,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.diff_panes.sources.get_mut(&list) else {
            return;
        };
        source.replan |= replan;
        if let Some(watch) = watch {
            source.plan = watch.plan;
            self.watch_diff(list, watch.spec, watch.retracked, cx);
        }
    }

    /// A Changes list's refresh has ended, whether or not git ran.
    pub(super) fn changes_landed(&mut self, list: Uuid, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        self.diff_panes.schedule.landed(list, now);
        self.pump_diffs(cx);
    }

    /// Refresh `pane` at the first chance: the refresh button, or reopening
    /// it. It waits for one already running.
    pub(super) fn request_diff(&mut self, pane: Uuid, cx: &mut Context<Self>) {
        self.diff_panes.schedule.request(pane);
        self.pump_diffs(cx);
    }

    /// Start every refresh that's due, and wake again when the next one is.
    pub(super) fn pump_diffs(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let mut due = self.diff_panes.schedule.take_due(now);
        due.retain(|id| {
            match *id {
                CHANGES_FILES => self.refresh_git_diff_panel(cx),
                CHANGES_WORKTREES => self.refresh_git_diff_worktrees(cx),
                _ => return true,
            }
            false
        });
        if !due.is_empty() {
            self.refresh_diffs(due, cx);
        }
        let next = self.diff_panes.schedule.next_due(now);
        if next == self.diff_panes.armed {
            return;
        }
        self.diff_panes.armed = next;
        self.diff_panes.timer = next.map(|at| {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                cx.background_executor()
                    .timer(at.saturating_duration_since(now))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.diff_panes.armed = None;
                    this.pump_diffs(cx);
                });
            })
        });
    }

    /// Run `git diff` for `panes` on a background thread, then show each
    /// result in its pane, in whichever window holds it.
    fn refresh_diffs(&mut self, panes: Vec<Uuid>, cx: &mut Context<Self>) {
        let mut jobs = Vec::with_capacity(panes.len());
        for pane in panes {
            let base = self
                .diff_panes
                .sources
                .get(&pane)
                .and_then(|source| self.diff_base(&source.dir));
            match self.diff_panes.sources.get_mut(&pane) {
                Some(source) => {
                    // Another base is another branch to watch.
                    let rebased = source.base != base;
                    source.base = base.clone();
                    jobs.push(DiffJob {
                        pane,
                        dir: source.dir.clone(),
                        base,
                        toplevel: source.toplevel.clone(),
                        inputs: source.watch.is_some().then(|| source.inputs.clone()),
                        replan: std::mem::take(&mut source.replan) || rebased,
                        tracked: source.tracked.clone(),
                    })
                }
                // Asked for before its first frame; it rejoins once it's on
                // screen.
                None => self.diff_panes.schedule.remove(pane),
            }
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    let _git = ui_profile::git_caller("diff-pane");
                    jobs.into_iter().map(DiffJob::run).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for result in results {
                    this.land_diff(result, cx);
                }
                this.pump_diffs(cx);
            });
        })
        .detach();
    }

    fn land_diff(&mut self, result: DiffResult, cx: &mut Context<Self>) {
        let pane = result.pane;
        let now = cx.background_executor().now();
        self.diff_panes.schedule.landed(pane, now);
        let Some(source) = self.diff_panes.sources.get_mut(&pane) else {
            return; // closed meanwhile
        };
        source.replan |= result.gone;
        if let Some(planned) = result.planned {
            source.toplevel = planned.toplevel;
            source.inputs = planned.inputs;
            self.watch_diff(pane, planned.spec, planned.retracked, cx);
        }
        let editor = self
            .editor_views()
            .find_map(|(iid, editor)| (iid == pane).then(|| editor.clone()));
        let (Some(editor), Some(handle)) = (
            editor,
            self.editor_secondary_window(pane).or(self.main_window),
        ) else {
            return;
        };
        // Runs from a task, never inside a window update, so updating the
        // pane's own window can't nest.
        let text = result.text;
        let _ = handle.update(cx, move |_root, window, cx| {
            editor.update(cx, |editor, cx| editor.set_diff_content(text, window, cx));
        });
    }

    /// Point `pane`'s watch at `spec`, or stop watching where there's none.
    /// `retracked`: `spec` tracks other files than the watch did.
    fn watch_diff(
        &mut self,
        pane: Uuid,
        spec: Option<WatchSpec>,
        retracked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.diff_panes.sources.get_mut(&pane) else {
            return;
        };
        let (old, dir) = (source.watch.take(), source.dir.clone());
        let tracked = spec.as_ref().and_then(|spec| match &spec.filter {
            WatchFilter::Tracked(tracked) => Some(Arc::clone(tracked)),
            WatchFilter::RecordFiles { .. } => None,
        });
        let mut replan = false;
        let watch = match (old, spec) {
            (Some(id), Some(spec)) => {
                let respec = match self.file_watch.as_mut() {
                    Some(Some(watch)) => watch.respec(id, spec),
                    _ => Err(anyhow::anyhow!("the file watcher stopped")),
                };
                match respec {
                    Ok(moved) => {
                        // Writes since this refresh's git diff under a
                        // watch it moved, or to a file it now tracks, went
                        // unseen, as before a first watch. Moving one also
                        // restarts the stream on macOS, which loses events.
                        if moved || retracked {
                            self.diff_panes.schedule.changed(pane, None);
                        }
                        Some(id)
                    }
                    Err(error) => {
                        log::warn!(
                            "git changes in {} aren't watched now: {error}",
                            dir.display()
                        );
                        ui_profile::diff_watch("lost");
                        self.watch_targets.remove(&id);
                        // Often a folder that went between the plan and the
                        // watch, mid-checkout. Plan once more, to watch again.
                        replan = matches!(self.file_watch, Some(Some(_)));
                        None
                    }
                }
            }
            // The watcher failed earlier in this run, and said so then.
            (None, Some(_)) if matches!(self.file_watch, Some(None)) => None,
            (None, Some(spec)) => match self.watch(spec, WatchTarget::Diff(pane), cx) {
                Ok(id) => {
                    ui_profile::diff_watch("watching");
                    // Writes between running git and this watch went unseen.
                    self.diff_panes.schedule.changed(pane, None);
                    Some(id)
                }
                Err(error) => {
                    let spent = error.downcast_ref::<notify::Error>().is_some_and(|error| {
                        matches!(error.kind, notify::ErrorKind::MaxFilesWatch)
                    });
                    log::warn!(
                        "git changes in {} are polled while visible: {error}{}",
                        dir.display(),
                        if spent {
                            " (fs.inotify.max_user_watches is spent)"
                        } else {
                            ""
                        }
                    );
                    ui_profile::diff_watch("polling");
                    None
                }
            },
            (Some(id), None) => {
                self.drop_watch(id);
                ui_profile::diff_watch("polling");
                None
            }
            (None, None) => {
                ui_profile::diff_watch("polling");
                None
            }
        };
        if let Some(source) = self.diff_panes.sources.get_mut(&pane) {
            source.watch = watch;
            source.tracked = watch.and(tracked);
            source.replan |= replan;
        }
        self.diff_panes.schedule.set_watched(pane, watch.is_some());
    }

    /// `pane`'s watch is gone: it polls while visible. While the watcher
    /// runs, its next refresh plans again and watches what it finds; if that
    /// watch fails, the pane goes on polling.
    pub(super) fn diff_unwatched(&mut self, pane: Uuid) {
        let running = matches!(self.file_watch, Some(Some(_)));
        if let Some(source) = self.diff_panes.sources.get_mut(&pane) {
            source.watch = None;
            source.tracked = None;
            source.replan |= running;
        }
        ui_profile::diff_watch("lost");
        self.diff_panes.schedule.set_watched(pane, false);
    }
}
