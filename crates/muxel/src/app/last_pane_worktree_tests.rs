//! When a worktree's last pane closes, it goes only if git says the project has
//! all of its work.
use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, with_app, worktree_of_a};
use super::merge_into_tests::{answer, set_up_submodule, there};
use super::{SessionLeft, WorktreeDisposeAction};
use crate::test_support::{git_out, short_temp_path};
use gpui::TestAppContext;

/// Close the last pane, and return how many files and commits it asks about.
fn close_last_pane(
    cx: &mut TestAppContext,
    main: &Main,
    wt: &WorktreeOfA,
) -> Option<(usize, usize)> {
    main.update(cx, |app, _, cx| {
        app.dispose_worktree_if_orphaned(wt.wid, cx);
        let asked = app.pending_worktree_dispose.front();
        asked.map(|d| (d.changed, d.unmerged))
    })
}

/// Whether the feed has an event called `title`.
fn said(cx: &mut TestAppContext, main: &Main, title: &str) -> bool {
    main.update(cx, |app, _, _| {
        let mut events = app.notifications.iter();
        events.any(|event| event.title == title)
    })
}

/// A worktree whose branch `main` already has all of.
fn merged(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> WorktreeOfA {
    let wt = worktree_of_a(cx, main, fx, Some("main"));
    fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
    wt
}

#[test]
fn a_worktree_git_cannot_read_is_kept() {
    with_app(|cx, main, fx| {
        let wt = merged(cx, main, fx);
        let draft = wt.path.join("draft.txt");
        std::fs::write(&draft, "draft\n").unwrap();
        let index = git_out(&wt.path, &["rev-parse", "--git-path", "index"]);
        std::fs::write(wt.path.join(index), "damaged").unwrap();
        assert_eq!(close_last_pane(cx, main, &wt), None);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        // **Resolve…** in the sidebar.
        main.update(cx, |app, _, cx| app.review_worktree(wt.wid, cx));
        assert!(draft.exists());
    });
}

/// The branch goes with the worktree, so its commits count too.
#[test]
fn commits_on_a_branch_that_is_not_checked_out_are_asked_about() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach", "main"]);
        assert_eq!(close_last_pane(cx, main, &wt), Some((0, 1)));
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

/// `git switch --detach` is how to try an agent's branch while its worktree has it
/// checked out. The project then has every commit, but on no branch, so muxel asks.
#[test]
fn a_worktree_stays_while_its_project_has_no_branch_checked_out() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["switch", "-q", "--detach", "muxel/wt"]);
        assert_eq!(close_last_pane(cx, main, &wt), Some((0, 1)));
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn a_worktree_folder_deleted_by_hand_does_not_take_its_commits_along() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
        std::fs::remove_dir_all(&wt.path).unwrap();
        assert_eq!(close_last_pane(cx, main, &wt), Some((0, 1)));
        assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        let merge = WorktreeDisposeAction::Merge("work".into());
        answer(cx, main, fx, &wt, merge);
        // Fails unless they were merged.
        fx.a.git(&["merge-base", "--is-ancestor", &work, "main"]);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        assert!(!said(cx, main, "Worktree kept"));
    });
}

/// The folder around it is away too, as when its drive is unplugged.
#[test]
fn a_worktree_on_a_drive_that_is_away_is_kept() {
    with_app(|cx, main, fx| {
        let mut wt = merged(cx, main, fx);
        let drive = short_temp_path();
        let away = drive.with_extension("away");
        std::fs::create_dir(&drive).unwrap();
        let on_drive = drive.join("wt");
        let [from, to] = [&wt.path, &on_drive].map(|path| path.to_string_lossy().into_owned());
        fx.a.git(&["worktree", "move", &from, &to]);
        wt.path = on_drive.clone();
        main.update(cx, |app, _, _| {
            app.workspace.worktree_mut(wt.wid).unwrap().path = on_drive;
        });
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();

        std::fs::rename(&drive, &away).unwrap();
        assert_eq!(close_last_pane(cx, main, &wt), None);
        assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        // Nor does merging its branch show that nothing else is there.
        let merge = WorktreeDisposeAction::Merge("work".into());
        answer(cx, main, fx, &wt, merge);
        assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        std::fs::rename(&away, &drive).unwrap();
        // Fails unless git still knows the worktree.
        let status = git_out(&wt.path, &["status", "--porcelain"]);
        assert_eq!(status, "?? draft.txt");
        drop(wt);
        std::fs::remove_dir(&drive).unwrap();
    });
}

/// Forced to, git removes one with whatever commits are only in the submodule.
#[test]
fn a_merged_worktree_with_a_submodule_stays_and_says_how_to_remove_it() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        set_up_submodule(fx, &wt);
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        assert_eq!(close_last_pane(cx, main, &wt), None);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let said = main.update(cx, |app, _, _| {
            app.notifications.last().unwrap().subtitle.clone()
        });
        assert!(said.contains("Discard worktree"), "{said}");
    });
}

/// `discard` a locked worktree, which git won't remove even when forced to. It has
/// to stay in the sidebar, marked detached, as one with no pane is listed only then.
/// Nor may its branch go: git would delete it here, with nothing checked out on it.
fn discard_a_locked_worktree(discard: fn(&mut TestAppContext, &Main, &Fixture, &WorktreeOfA)) {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let path = wt.path.to_string_lossy().into_owned();
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        fx.a.git(&["worktree", "lock", &path]);
        discard(cx, main, fx, &wt);
        let kept = there(cx, main, fx, &wt);
        let listed = main.update(cx, |app, _, _| {
            app.workspace.worktree(wt.wid).is_some_and(|w| w.detached)
        });
        // Before a check can fail: the fixture couldn't clean up a locked one.
        fx.a.git(&["worktree", "unlock", &path]);
        assert_eq!(kept, [true; 3]);
        assert!(listed);
        discard(cx, main, fx, &wt);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

#[test]
fn a_locked_worktree_discarded_in_the_sidebar_stays_there() {
    discard_a_locked_worktree(|cx, main, _, wt| {
        main.update(cx, |app, _, cx| app.discard_worktree(wt.wid, cx));
    });
}

#[test]
fn a_locked_worktree_discarded_when_its_last_pane_closes_stays_in_the_sidebar() {
    discard_a_locked_worktree(|cx, main, fx, wt| {
        answer(cx, main, fx, wt, WorktreeDisposeAction::Discard);
    });
}

/// An agent can rename its branch. With all of it merged, nothing is left to say.
#[test]
fn a_merged_worktree_on_a_renamed_branch_goes_quietly() {
    with_app(|cx, main, fx| {
        let wt = merged(cx, main, fx);
        git_out(&wt.path, &["branch", "-m", "fix-typo"]);
        assert_eq!(close_last_pane(cx, main, &wt), None);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        assert!(!said(cx, main, "Worktree branch kept"));
    });
}

/// A remote worktree's path is the host's. Here it names another folder.
#[test]
fn closing_a_remote_pane_leaves_this_machines_folder_alone() {
    with_app(|cx, main, fx| {
        let wt = merged(cx, main, fx);
        main.update(cx, |app, _, cx| {
            app.workspace.project_mut(fx.pid).unwrap().remote = Some(muxel_core::RemoteRef {
                host_id: uuid::Uuid::new_v4(),
                remote_root: "/srv/fixture".into(),
            });
            let cleanup = muxel_core::WorktreeCleanup::Registered(wt.wid);
            let ran_in = muxel_core::tmux::ClosedWorktree::In(wt.path.clone());
            let pane = uuid::Uuid::new_v4();
            app.teardown_closed_instance(pane, fx.pid, None, cleanup, ran_in, cx);
        });
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert!(!said(cx, main, "Worktree kept"), "it was checked here");
    });
}

/// The session that a pane has on record outlives a pane that closes by itself, unless
/// it's known to have ended.
#[test]
fn a_worktree_that_a_session_may_still_use_is_kept() {
    for left in [None, Some(SessionLeft::Ended)] {
        with_app(|cx, main, fx| {
            let wt = merged(cx, main, fx);
            main.update(cx, |app, _, cx| {
                let mut pane = muxel_core::Instance::shell(fx.pid);
                pane.worktree_id = Some(wt.wid);
                pane.tmux_session = Some("agent".into());
                let iid = pane.id;
                app.workspace.add_instance(pane);
                app.session_left.extend(left.map(|left| (iid, left)));
                app.close_pane(iid, "test", false, cx);
            });
            assert_eq!(there(cx, main, fx, &wt), [left.is_none(); 3]);
        });
    }
}

/// Staging everything would commit the conflict markers.
#[test]
fn an_unfinished_conflict_is_not_committed() {
    for action in [
        WorktreeDisposeAction::Merge("work".into()),
        WorktreeDisposeAction::Commit("work".into()),
    ] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
            fx.a.commit(&[("notes.txt", "first\nother\n")], "other");
            // Exits 1 on the conflict, which `git_out` would panic on.
            let merge = std::process::Command::new("git")
                .arg("-C")
                .arg(&wt.path)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(["merge", "-q", "main"])
                .output();
            assert_eq!(merge.unwrap().status.code(), Some(1));
            answer(cx, main, fx, &wt, action);
            assert_eq!(fx.a.git(&["rev-parse", "muxel/wt"]), work);
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        });
    }
}

#[test]
fn a_commit_is_not_made_where_no_branch_would_hold_it() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        let draft = wt.path.join("draft.txt");
        std::fs::write(&draft, "draft\n").unwrap();
        answer(
            cx,
            main,
            fx,
            &wt,
            WorktreeDisposeAction::Commit("work".into()),
        );
        assert!(draft.exists());
    });
}

/// An agent can switch its worktree to another branch. The files would be committed
/// there, and the branch the question named merged without them.
#[test]
fn merge_and_close_needs_the_worktree_on_its_own_branch() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "-c", "other"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        let branches = ["main", "other"].map(|branch| fx.a.git(&["rev-parse", branch]));
        let merge = WorktreeDisposeAction::Merge("work".into());
        answer(cx, main, fx, &wt, merge);
        let now = ["main", "other"].map(|branch| fx.a.git(&["rev-parse", branch]));
        assert_eq!(now, branches, "nothing was committed or merged");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn merge_and_close_merges_only_into_the_branch_it_named() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["switch", "-q", "-c", "release"]);
        let before = fx.a.git(&["rev-parse", "release"]);
        answer(
            cx,
            main,
            fx,
            &wt,
            WorktreeDisposeAction::Merge("work".into()),
        );
        assert_eq!(fx.a.git(&["rev-parse", "release"]), before);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}
