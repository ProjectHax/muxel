//! **Merge into…** and **Merge & close** on a worktree: it is removed only once
//! the branch it was merged into has all of its work.
use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, with_app, worktree_of_a};
use super::{WorktreeDispose, WorktreeDisposeAction};
use crate::integrations::{RepoLoc, list_branches};
use crate::test_support::git_out;
use gpui::TestAppContext;
use std::path::Path;

/// Choose `target` from the worktree's **Merge into…** menu.
fn merge_into(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA, target: &str) {
    let menu = list_branches(&RepoLoc::Local(fx.a.path().to_path_buf()));
    let chosen = menu.into_iter().find(|name| name.ends_with(target));
    main.update(cx, |app, window, cx| {
        app.worktree_merge_into(wt.wid, chosen.expect("the menu lists it"), window, cx)
    });
    cx.run_until_parked();
}

fn asks_to_remove(cx: &mut TestAppContext, main: &Main) -> bool {
    main.update(cx, |app, _, _| app.confirm.is_some())
}

fn choose_remove(cx: &mut TestAppContext, main: &Main) {
    assert!(asks_to_remove(cx, main), "offers to remove the worktree");
    main.update(cx, |app, window, cx| app.run_confirm(window, cx));
    cx.run_until_parked();
}

/// Whether the worktree's folder, its branch and its sidebar entry are there.
pub(super) fn there(
    cx: &mut TestAppContext,
    main: &Main,
    fx: &Fixture,
    wt: &WorktreeOfA,
) -> [bool; 3] {
    [
        wt.path.exists(),
        !fx.a.git(&["branch", "--list", "muxel/wt"]).is_empty(),
        main.update(cx, |app, _, _| app.workspace.worktree(wt.wid).is_some()),
    ]
}

/// The branches that hold commit `work`.
fn holding(fx: &Fixture, work: &str) -> String {
    fx.a.git(&["branch", "--contains", work, "--format=%(refname)"])
}

#[test]
fn a_worktree_with_uncommitted_work_is_not_offered_for_removal() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        merge_into(cx, main, fx, &wt, "main");
        assert!(holding(fx, &work).contains("refs/heads/main"), "it merged");
        assert!(!asks_to_remove(cx, main));
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn a_merge_with_nothing_new_says_so_and_the_worktree_can_go() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        merge_into(cx, main, fx, &wt, "main");
        let said = main.update(cx, |app, _, _| {
            app.notifications.last().unwrap().title.clone()
        });
        assert_eq!(said, "Nothing merged from fixture into main");
        choose_remove(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// Merge the worktree, change it with `work` while the question is open, then
/// choose **Remove**.
fn keeps_what_arrives_while_asking(work: impl FnOnce(&Path)) {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        merge_into(cx, main, fx, &wt, "main");
        work(&wt.path);
        choose_remove(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn a_commit_made_while_the_question_is_open_keeps_the_worktree() {
    keeps_what_arrives_while_asking(|path| {
        git_out(path, &["commit", "-q", "--allow-empty", "-m", "late"]);
    });
}

/// With this setting git doesn't list new files, and deletes them with the
/// worktree.
#[test]
fn a_file_made_while_the_question_is_open_keeps_the_worktree() {
    keeps_what_arrives_while_asking(|path| {
        git_out(path, &["config", "status.showUntrackedFiles", "no"]);
        std::fs::write(path.join("late.txt"), "late\n").unwrap();
    });
}

#[test]
fn a_tag_named_like_the_worktrees_branch_is_not_merged_instead() {
    with_app(|cx, main, fx| {
        fx.a.git(&["tag", "muxel/wt"]);
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
        merge_into(cx, main, fx, &wt, "main");
        choose_remove(cx, main);
        assert_eq!(holding(fx, &work), "refs/heads/main");
    });
}

#[test]
fn merging_into_a_branch_that_a_tag_is_named_like_lands_on_the_branch() {
    with_app(|cx, main, fx| {
        fx.a.git(&["branch", "v1"]);
        fx.a.git(&["tag", "v1"]);
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
        merge_into(cx, main, fx, &wt, "v1");
        choose_remove(cx, main);
        assert_eq!(holding(fx, &work), "refs/heads/v1");
    });
}

/// Merged into itself, a worktree's branch has all of its own work, and the
/// commits made on no branch aren't on it.
#[test]
fn a_worktree_without_its_branch_checked_out_is_not_offered_for_removal() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        merge_into(cx, main, fx, &wt, "muxel/wt");
        assert!(!asks_to_remove(cx, main));
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

fn merge_and_close(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA) {
    answer(
        cx,
        main,
        fx,
        wt,
        WorktreeDisposeAction::Merge("work".into()),
    );
}

/// Answer the question a worktree's last pane leaves, asked with the project on
/// `main`.
pub(super) fn answer(
    cx: &mut TestAppContext,
    main: &Main,
    fx: &Fixture,
    wt: &WorktreeOfA,
    action: WorktreeDisposeAction,
) {
    let choice = WorktreeDispose {
        project_id: fx.pid,
        close_after: Vec::new(),
        close_rest: Vec::new(),
        wid: wt.wid,
        name: "fixture".into(),
        color: 0,
        path: wt.path.clone(),
        root: fx.a.path().to_path_buf(),
        branch: "muxel/wt".into(),
        changed: 0,
        unmerged: 1,
        base_label: "main".into(),
    };
    main.update(cx, |app, _, cx| {
        app.execute_worktree_dispose(choice, action, cx)
    });
    cx.run_until_parked();
}

/// Set up a submodule in the worktree. The project's own copy isn't.
pub(super) fn set_up_submodule(fx: &Fixture, wt: &WorktreeOfA) {
    let lib = fx.b.path().to_string_lossy().replace('\\', "/");
    let allow = "protocol.file.allow=always";
    git_out(
        &wt.path,
        &["-c", allow, "submodule", "--quiet", "add", &lib, "lib"],
    );
    git_out(&wt.path, &["commit", "-q", "-m", "add lib"]);
    assert!(wt.path.join("lib").join(".git").exists());
}

/// Git refuses to remove such a worktree, and by then its panes are closed. The
/// submodule can also hold commits that are nowhere else.
#[test]
fn a_worktree_with_a_submodule_is_kept_and_says_how_to_remove_it() {
    let merges: [fn(&mut TestAppContext, &Main, &Fixture, &WorktreeOfA); 2] = [
        |cx, main, fx, wt| merge_into(cx, main, fx, wt, "main"),
        merge_and_close,
    ];
    for merge in merges {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            set_up_submodule(fx, &wt);
            let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
            merge(cx, main, fx, &wt);
            assert!(holding(fx, &work).contains("refs/heads/main"), "it merged");
            assert!(!asks_to_remove(cx, main));
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            let said = main.update(cx, |app, _, _| {
                app.notifications.last().unwrap().subtitle.clone()
            });
            assert!(said.contains("Discard worktree"), "{said}");
        });
    }
}

/// Git lets go of a worktree even when it can't delete all of its folder, and
/// then nothing has the merged branch checked out.
#[cfg(unix)]
#[test]
fn the_branch_goes_even_if_some_of_the_folder_cannot() {
    use std::os::unix::fs::PermissionsExt as _;
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let exclude = fx.a.path().join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(exclude, "held/\n").unwrap();
        let held = wt.path.join("held");
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join("out.log"), "ignored\n").unwrap();
        let allow = |mode| {
            std::fs::set_permissions(&held, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o555);
        // Root deletes anything, so there is nothing to see.
        let root = std::fs::write(held.join("probe"), "").is_ok();
        merge_into(cx, main, fx, &wt, "main");
        choose_remove(cx, main);
        let found = there(cx, main, fx, &wt);
        if !root {
            allow(0o755);
            std::fs::remove_dir_all(&wt.path).unwrap();
            assert_eq!(found, [true, false, false]);
        }
    });
}

/// With no branch checked out in the project, a merge would be on none, and
/// deleting the worktree's branch would leave its commits on none either.
#[test]
fn merge_and_close_needs_a_branch_checked_out_in_the_project() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["switch", "-q", "--detach"]);
        merge_and_close(cx, main, fx, &wt);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

/// Leave the project in the middle of a merge that somebody has resolved by
/// hand and not committed, run `merge`, and find it as it was.
fn leaves_a_merge_in_progress_alone(
    merge: impl FnOnce(&mut TestAppContext, &Main, &Fixture, &WorktreeOfA),
) {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["switch", "-q", "-c", "side"]);
        fx.a.commit(&[("side.txt", "side\n")], "side");
        fx.a.git(&["switch", "-q", "main"]);
        fx.a.git(&["merge", "-q", "--no-commit", "--no-ff", "side"]);
        let resolved = fx.a.path().join("side.txt");
        std::fs::write(&resolved, "by hand\n").unwrap();
        fx.a.git(&["add", "-A"]);
        merge(cx, main, fx, &wt);
        let by_hand = std::fs::read_to_string(&resolved);
        assert_eq!(by_hand.ok().as_deref(), Some("by hand\n"));
        // Fails unless the merge is still in progress.
        fx.a.git(&["rev-parse", "--verify", "MERGE_HEAD"]);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn merge_into_leaves_a_merge_in_progress_alone() {
    leaves_a_merge_in_progress_alone(|cx, main, fx, wt| merge_into(cx, main, fx, wt, "main"));
}

#[test]
fn merge_and_close_leaves_a_merge_in_progress_alone() {
    leaves_a_merge_in_progress_alone(merge_and_close);
}
