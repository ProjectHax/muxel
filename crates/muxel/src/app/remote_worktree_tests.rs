//! A remote project's worktrees are on its host. Their paths can name other folders
//! on this machine, and nothing done to one may reach those.
use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, draws, with_app, worktree_of_a};
use super::{ConfirmAction, GitDiffTab, GitSource, MuxelApp};
use crate::integrations::{RepoLoc, git_stage_path, git_unstage_path};
use crate::test_support::git_out;
use gpui::{Context, TestAppContext, Window};
use muxel_core::{AgentPreset, Instance, RemoteHost, RemoteRef};
use uuid::Uuid;

/// A worktree that is a real one here, with a commit, an edit, a new file and a staged
/// one, and `fx.b` as its `origin`. Its project is remote or a local one.
fn worktree(cx: &mut TestAppContext, main: &Main, fx: &Fixture, remote: bool) -> WorktreeOfA {
    // Windows git's system core.autocrlf=true would restore the file with CRLF.
    fx.a.git(&["config", "core.autocrlf", "false"]);
    let wt = worktree_of_a(cx, main, fx, Some("main"));
    let origin = fx.b.path().to_string_lossy().into_owned();
    fx.a.git(&["remote", "add", "origin", &origin]);
    for (file, text) in [
        ("notes.txt", "edited\n"),
        ("new.txt", ""),
        ("staged.txt", ""),
    ] {
        std::fs::write(wt.path.join(file), text).unwrap();
    }
    git_out(&wt.path, &["add", "staged.txt"]);
    if remote {
        main.update(cx, |app, _, _| on_a_host(app, fx.pid));
    }
    wt
}

/// Make project `pid` remote. No such host is set up, so nothing connects.
fn on_a_host(app: &mut MuxelApp, pid: Uuid) {
    app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
        host_id: Uuid::new_v4(),
        remote_root: "/srv/fixture".into(),
    });
}

type Action = fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>);
type FileOp = fn(&RepoLoc) -> anyhow::Result<String>;

/// The first [`FOR_A_FILE`] need a listed file, which a worktree on a host doesn't
/// have, so they do nothing there. The others say where it is. **Discard worktree** is
/// last, as it leaves nothing for another.
const ACTIONS: [(&str, Action); 8] = [
    ("Stage and unstage", |app, wid, window, cx| {
        let stage: FileOp = |loc| git_stage_path(loc, "new.txt");
        let unstage: FileOp = |loc| git_unstage_path(loc, "staged.txt");
        for op in [stage, unstage] {
            let src = GitSource::Worktree(wid);
            app.run_git_source(src, "".into(), "".into(), op, window, cx);
        }
    }),
    ("Discard a file", |app, wid, window, cx| {
        let discard = ConfirmAction::DiscardFilePath {
            src: GitSource::Worktree(wid),
            path: "notes.txt".into(),
            listed_in: None,
        };
        app.request_confirm("", "", "", discard, cx);
        app.run_confirm(window, cx);
    }),
    ("View changes", MuxelApp::open_worktree_diff),
    ("Push branch", MuxelApp::worktree_push_branch),
    ("Create PR", MuxelApp::worktree_create_pr),
    ("Open PR", MuxelApp::worktree_open_pr),
    ("Discard changes", |app, wid, _, cx| {
        app.discard_worktree_changes(wid, cx)
    }),
    ("Discard worktree", |app, wid, _, cx| {
        app.discard_worktree(wid, cx)
    }),
];
const FOR_A_FILE: usize = 2;

/// Run `actions`. Returns those that did something here, and those that said it is on
/// the host.
fn run(remote: bool, actions: &[(&'static str, Action)]) -> [Vec<&'static str>; 2] {
    let mut seen = [vec![], vec![]];
    with_app(|cx, main, fx| {
        let wt = worktree(cx, main, fx, remote);
        let mut pane = Instance::from_preset(fx.pid, &AgentPreset::shell());
        pane.worktree_id = Some(wt.wid);
        main.update(cx, |app, _, _| app.workspace.add_instance(pane));
        let state = |cx: &mut TestAppContext| {
            let git = |args: &[&str]| wt.path.exists().then(|| git_out(&wt.path, args));
            let repo = [git(&["status", "--porcelain"]), git(&["rev-parse", "HEAD"])];
            let pushed = fx.b.git(&["branch", "--list", "muxel/wt"]);
            let panes = |app: &MuxelApp| app.workspace.instances_using(wt.wid).len();
            let open = main.update(cx, |app, _, _| (panes(app), app.editors.len()));
            (repo, pushed, open)
        };
        for (name, act) in actions {
            let before = state(cx);
            main.update(cx, |app, window, cx| {
                app.notifications.clear();
                act(app, wt.wid, window, cx);
            });
            cx.run_until_parked();
            if state(cx) != before {
                seen[0].push(*name);
            }
            main.update(cx, |app, _, _| {
                let mut said = app.notifications.iter().map(|event| &*event.subtitle);
                if said.any(|why| why == "it is on the project's host") {
                    seen[1].push(*name);
                }
            });
        }
    });
    seen
}

#[test]
fn a_remote_worktrees_actions_leave_the_folder_here_alone() {
    let refused = ACTIONS[FOR_A_FILE..]
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(run(true, &ACTIONS), [vec![], refused]);
}

#[test]
fn a_local_worktrees_actions_work_on_its_folder() {
    // The PR ones would need GitHub.
    let local = ACTIONS
        .into_iter()
        .filter(|(name, _)| !name.ends_with("PR"));
    let local: Vec<_> = local.collect();
    let names = local.iter().map(|(name, _)| *name).collect();
    assert_eq!(run(false, &local), [names, vec![]]);
}

#[test]
fn a_remote_worktrees_changes_are_not_read_here() {
    with_app(|cx, main, fx| {
        let _wt = worktree(cx, main, fx, true);
        main.update(cx, |app, _, cx| {
            app.refresh_git_diff_worktrees(cx);
            app.refresh_status(cx);
        });
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(app.git_diff_worktree_files.is_empty(), "listed");
            assert!(app.worktree_changes.is_empty(), "counted");
        });
    });
}

/// The same layout, opened here and then on the host, has the same worktree ids.
#[test]
fn a_list_read_here_is_not_shown_for_a_worktree_on_the_host() {
    with_app(|cx, main, fx| {
        let wt = worktree(cx, main, fx, false);
        main.update(cx, |app, _, cx| app.refresh_git_diff_worktrees(cx));
        cx.run_until_parked();
        main.update(cx, |app, _, cx| {
            assert!(app.git_diff_worktree_files.contains_key(&wt.wid));
            on_a_host(app, fx.pid);
            app.project_branches.insert(fx.pid, Some("main".into()));
            app.show_git_diff = true;
            app.git_diff_tab = GitDiffTab::Worktrees;
            app.git_diff_worktrees_expanded.insert(wt.wid);
            cx.notify();
        });
        assert!(draws(cx, main.window, "worktree-on-host"));
    });
}

/// A question that was open when the same layout arrived from the host asks about a
/// file here. Its answer may not reach the host's.
#[test]
fn a_file_action_has_nowhere_to_run_for_a_worktree_on_a_host() {
    with_app(|cx, main, fx| {
        let wt = worktree(cx, main, fx, true);
        main.update(cx, |app, _, _| {
            let host = RemoteHost::new("fixture", "unused.invalid");
            let project = app.workspace.project_mut(fx.pid).unwrap();
            project.remote.as_mut().unwrap().host_id = host.id;
            app.remotes.push(host);
            let loc = app.git_source_loc(GitSource::Worktree(wt.wid));
            assert!(loc.is_none());
        });
    });
}
