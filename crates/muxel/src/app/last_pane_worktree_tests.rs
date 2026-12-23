//! When a worktree's last pane closes, it goes only if git says the project has
//! all of its work.
use super::WorktreeDisposeAction;
use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, with_app, worktree_of_a};
use super::merge_into_tests::{answer, there};
use crate::test_support::git_out;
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

#[test]
fn a_worktree_folder_deleted_by_hand_does_not_take_its_commits_along() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::remove_dir_all(&wt.path).unwrap();
        assert_eq!(close_last_pane(cx, main, &wt), Some((0, 1)));
        assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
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
        let complained = main.update(cx, |app, _, _| {
            let mut said = app.notifications.iter();
            said.any(|event| event.title == "Worktree branch kept")
        });
        assert!(!complained);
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
    });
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
