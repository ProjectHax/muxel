//! What becomes of a worktree once its last pane has closed: it goes by itself only
//! when git says nothing in it, or on its branch, would be lost.
use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, with_app, worktree_of_a};
use super::merge_into_tests::set_up_submodule;
use super::{WorktreeDispose, WorktreeDisposeAction};
use crate::test_support::git_out;
use gpui::TestAppContext;
use muxel_core::{Instance, PaneNode};

/// Whether the worktree's folder, its branch and its sidebar entry are there.
fn there(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA) -> [bool; 3] {
    [
        wt.path.exists(),
        !fx.a.git(&["branch", "--list", "muxel/wt"]).is_empty(),
        main.update(cx, |app, _, _| app.workspace.worktree(wt.wid).is_some()),
    ]
}

/// The files and commits that the question about the worktree says it would lose,
/// or `None` when nothing is asked.
fn asked(cx: &mut TestAppContext, main: &Main) -> Option<(usize, usize)> {
    main.update(cx, |app, _, _| {
        let question = app.pending_worktree_dispose.front()?;
        Some((question.changed, question.unmerged))
    })
}

fn last_notice(cx: &mut TestAppContext, main: &Main) -> String {
    main.update(cx, |app, _, _| {
        let last = app.notifications.last();
        last.map(|n| format!("{}: {}", n.title, n.subtitle))
            .unwrap_or_default()
    })
}

fn last_pane_closed(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) {
    main.update(cx, |app, _, cx| {
        app.dispose_worktree_if_orphaned(wt.wid, cx)
    });
}

fn review(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) {
    main.update(cx, |app, _, cx| app.review_worktree(wt.wid, cx));
}

fn answer(cx: &mut TestAppContext, main: &Main, answer: WorktreeDisposeAction) {
    main.update(cx, |app, _, cx| {
        let question: WorktreeDispose = app.pending_worktree_dispose.pop_front().unwrap();
        app.execute_worktree_dispose(question, answer, cx);
    });
}

/// Answer the question that is showing with **Commit & close**.
fn commit_and_close(cx: &mut TestAppContext, main: &Main) {
    answer(cx, main, WorktreeDisposeAction::Commit("saved".into()));
}

type Step = fn(&mut TestAppContext, &Main, &WorktreeOfA);
/// The two ways a worktree is looked at: its last pane closed, and **Review** in
/// the sidebar.
const LOOKS: [Step; 2] = [last_pane_closed, review];

#[test]
fn a_landed_worktree_goes_by_itself() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        });
    }
}

/// The branch's own commit isn't among those of what the agent switched to, and
/// deleting the branch would leave it on none.
#[test]
fn a_worktree_that_left_its_branch_asks_about_the_branchs_commits() {
    for switch in [
        &["switch", "-q", "-c", "other", "main"][..],
        &["switch", "-q", "--detach", "main"],
    ] {
        for look in LOOKS {
            with_app(|cx, main, fx| {
                let wt = worktree_of_a(cx, main, fx, Some("main"));
                git_out(&wt.path, switch);
                look(cx, main, &wt);
                assert_eq!(asked(cx, main), Some((0, 1)), "{switch:?}");
                assert_eq!(there(cx, main, fx, &wt), [true; 3], "{switch:?}");
            });
        }
    }
}

#[test]
fn commits_on_no_branch_are_asked_about() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        git_out(&wt.path, &["commit", "-q", "--allow-empty", "-m", "loose"]);
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((0, 1)));
    });
}

/// Someone deleted the folder. The commits are still on the branch.
#[test]
fn a_worktree_whose_folder_is_gone_asks_about_its_branch() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            std::fs::remove_dir_all(&wt.path).unwrap();
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), Some((0, 1)));
            assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        });
    }
}

#[test]
fn a_worktree_with_its_folder_and_branch_gone_is_forgotten() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::remove_dir_all(&wt.path).unwrap();
        fx.a.git(&["worktree", "prune"]);
        fx.a.git(&["branch", "-D", "muxel/wt"]);
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), None);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// Git failing isn't git finding nothing.
#[test]
fn a_worktree_git_cannot_read_is_kept() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let link = wt.path.join(".git");
            let was = std::fs::read(&link).unwrap();
            std::fs::write(&link, "gitdir: nowhere\n").unwrap();
            look(cx, main, &wt);
            let found = there(cx, main, fx, &wt);
            let notice = last_notice(cx, main);
            std::fs::write(&link, was).unwrap();
            assert_eq!(found, [true; 3]);
            assert!(notice.starts_with("Worktree kept: "), "{notice}");
            assert_eq!(asked(cx, main), None);
            let kept = main.update(cx, |app, _, _| {
                app.workspace.worktree(wt.wid).unwrap().detached
            });
            assert!(kept, "the sidebar lists it as kept");
        });
    }
}

#[test]
fn new_files_that_the_config_hides_are_asked_about() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        fx.a.git(&["config", "status.showUntrackedFiles", "no"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((1, 0)));
    });
}

/// The question that comes before a pane closes counts the same work.
#[test]
fn closing_the_last_pane_asks_about_a_branch_the_worktree_left() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach", "main"]);
        let left = main.update(cx, |app, _, cx| {
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            let iid = pane.id;
            app.workspace.add_instance(pane);
            app.preflight_close_worktrees(vec![iid], cx)
        });
        assert_eq!(left, None, "the question owns the close");
        assert_eq!(asked(cx, main), Some((0, 1)));
    });
}

/// With no branch checked out, only the worktree itself would hold the commit.
#[test]
fn commit_and_close_on_no_branch_keeps_the_worktree_and_commits_nothing() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        let before = git_out(&wt.path, &["rev-parse", "HEAD"]);
        last_pane_closed(cx, main, &wt);
        commit_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert_eq!(git_out(&wt.path, &["rev-parse", "HEAD"]), before);
        let status = git_out(&wt.path, &["status", "--porcelain"]);
        assert_eq!(status.trim(), "?? draft.txt");
        let notice = last_notice(cx, main);
        assert!(notice.contains("no branch checked out"), "{notice}");
    });
}

/// The commit goes to the branch that is checked out, and every branch stays.
#[test]
fn commit_and_close_leaves_the_commit_on_the_branch_that_is_checked_out() {
    for (switch, branch) in [
        (None, "muxel/wt"),
        (Some(&["switch", "-q", "-c", "other"][..]), "other"),
    ] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            if let Some(switch) = switch {
                git_out(&wt.path, switch);
            }
            std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
            last_pane_closed(cx, main, &wt);
            assert_eq!(asked(cx, main), Some((1, 1)));
            commit_and_close(cx, main);
            assert_eq!(there(cx, main, fx, &wt), [false, true, false]);
            let subject = fx.a.git(&["log", "-1", "--format=%s", branch]);
            assert_eq!(subject.trim(), "saved");
        });
    }
}

/// Trying the worktree's work in the project, on no branch, doesn't land it: the
/// next switch there would leave it on none.
#[test]
fn work_the_project_has_checked_out_on_no_branch_is_asked_about() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            fx.a.git(&["checkout", "-q", "--detach", "muxel/wt"]);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), Some((0, 1)));
            main.update(cx, |app, _, _| app.pending_worktree_dispose.clear());

            // Another branch that has it holds it.
            fx.a.git(&["branch", "keep", "muxel/wt"]);
            main.update(cx, |app, _, _| {
                app.workspace.worktree_mut(wt.wid).unwrap().detached = false
            });
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        });
    }
}

/// On Windows and macOS git lists muxel/wt as Muxel/wt when there was a Muxel/old before.
#[test]
fn a_branch_that_git_spells_another_way_does_not_hold_its_own_commits() {
    let after_a_run: Step = |cx, main, wt| {
        main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
    };
    let [closed, reviewed] = LOOKS;
    let ways = [
        ("last pane closed", closed),
        ("review", reviewed),
        ("run", after_a_run),
    ];
    let mut went = Vec::new();
    for (way, look) in ways {
        with_app(|cx, main, fx| {
            fx.a.git(&["branch", "Muxel/old"]);
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            fx.a.git(&["switch", "-q", "--detach"]);
            look(cx, main, &wt);
            if !wt.path.exists() {
                went.push(way);
            }
        });
    }
    assert!(went.is_empty(), "without a question: {went:?}");
}

/// Git goes by the exact name when it looks whether a branch is checked out. So the project
/// can have the worktree's as Muxel/wt, as the menu lists it, and git would delete muxel/wt.
#[test]
fn a_branch_that_the_project_has_under_another_spelling_stays() {
    use crate::integrations::{RepoLoc, checkout_branch, list_branches};
    let discard: Step = |cx, main, wt| {
        main.update(cx, |app, _, cx| app.discard_worktree(wt.wid, cx));
    };
    let [closed, reviewed] = LOOKS;
    let ways = [
        ("last pane closed", closed),
        ("review", reviewed),
        ("discard", discard),
    ];
    let mut lost = Vec::new();
    for (way, step) in ways {
        with_app(|cx, main, fx| {
            fx.a.git(&["branch", "Muxel/old"]);
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let project = RepoLoc::Local(fx.a.path().to_path_buf());
            let listed = "Muxel/wt".to_string();
            if !list_branches(&project).contains(&listed) {
                return; // Case counts here.
            }
            checkout_branch(&project, &listed).unwrap();
            let work = git_out(&wt.path, &["rev-parse", "HEAD"]);
            step(cx, main, &wt);
            assert!(!wt.path.exists(), "{way}: the project has all of it");
            if fx
                .a
                .git(&["for-each-ref", "--contains", work.trim()])
                .is_empty()
            {
                return lost.push(way);
            }
            assert_eq!(
                fx.a.git(&["rev-parse", "HEAD"]).trim(),
                work.trim(),
                "{way}"
            );
            let notice = last_notice(cx, main);
            let folder = fx.a.path().file_name().unwrap().to_string_lossy();
            let why = notice.split_once("kept its branch muxel/wt. The branch is checked out in ");
            assert!(
                why.is_some_and(|(_, at)| at.contains(&*folder)),
                "{way}: {notice}"
            );
        });
    }
    assert!(lost.is_empty(), "the commits are on no branch: {lost:?}");
}

/// With the project on a commit that is on no branch, such as a tag's, what the
/// worktree started with isn't work of its own.
#[test]
fn a_worktree_made_from_a_commit_on_no_branch_goes_by_itself() {
    for held in [false, true] {
        for by_run in [false, true] {
            with_app(|cx, main, fx| {
                fx.a.git(&["switch", "-q", "--detach"]);
                fx.a.git(&["commit", "-q", "--allow-empty", "-m", "release"]);
                let commit = fx.a.git(&["rev-parse", "HEAD"]);
                // As the workspace records it, or did not in older ones.
                let base = (!held).then(|| commit.trim());
                if held {
                    fx.a.git(&["tag", "v1"]);
                }
                let wt = worktree_of_a(cx, main, fx, base);
                last_pane_closed(cx, main, &wt);
                assert_eq!(asked(cx, main), Some((0, 1)), "only its own commit");
                main.update(cx, |app, _, _| app.pending_worktree_dispose.clear());

                git_out(&wt.path, &["reset", "-q", "--hard", commit.trim()]);
                if by_run {
                    main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
                } else {
                    last_pane_closed(cx, main, &wt);
                }
                assert_eq!(asked(cx, main), None);
                assert_eq!(there(cx, main, fx, &wt), [false; 3]);
            });
        }
    }
}

/// Git still knows the commit that a deleted folder had checked out, until muxel
/// has it forget the folder.
#[test]
fn commits_on_no_branch_are_asked_about_when_the_folder_is_gone() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        git_out(&wt.path, &["commit", "-q", "--allow-empty", "-m", "loose"]);
        std::fs::remove_dir_all(&wt.path).unwrap();
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((0, 1)));

        // A merge takes only the branch, so it isn't forgotten then either.
        answer(cx, main, WorktreeDisposeAction::Merge("work".into()));
        assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        let notice = last_notice(cx, main);
        assert!(notice.contains("another branch checked out"), "{notice}");
    });
}

#[test]
fn merge_and_close_works_when_the_folder_is_gone() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::remove_dir_all(&wt.path).unwrap();
        last_pane_closed(cx, main, &wt);
        answer(cx, main, WorktreeDisposeAction::Merge("work".into()));
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        let subject = fx.a.git(&["log", "-1", "--format=%s", "main"]);
        assert_eq!(subject.trim(), "worktree work");
    });
}

/// What was committed inside a submodule is in the worktree and nowhere else.
#[test]
fn a_landed_worktree_with_a_submodule_is_kept() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            set_up_submodule(fx, &wt);
            fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            let notice = last_notice(cx, main);
            assert!(notice.contains("Discard worktree"), "{notice}");
        });
    }
}

#[test]
fn commit_and_close_keeps_a_worktree_with_a_submodule() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        set_up_submodule(fx, &wt);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        commit_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let subject = fx.a.git(&["log", "-1", "--format=%s", "muxel/wt"]);
        assert_eq!(subject.trim(), "saved");
        let notice = last_notice(cx, main);
        assert!(notice.starts_with("Worktree not removed: "), "{notice}");
    });
}

/// A run that saw no change discards its worktree without asking. It looks only at
/// what is checked out, and the author can have left the run's branch.
#[test]
fn a_run_keeps_a_worktree_whose_branch_has_the_authors_commits() {
    for switch in [&["switch", "-q", "--detach", "main"][..], &[]] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            if switch.is_empty() {
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            } else {
                git_out(&wt.path, switch);
            }
            let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
            assert_eq!(gone, switch.is_empty());
            assert_eq!(there(cx, main, fx, &wt), [!gone; 3]);
            let notice = last_notice(cx, main);
            assert_eq!(notice.starts_with("Worktree kept: "), !gone, "{notice}");
        });
    }
}

/// A worktree with a submodule set up in it. All that it has is in the project, too.
fn landed_with_a_submodule(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> WorktreeOfA {
    let wt = worktree_of_a(cx, main, fx, Some("main"));
    set_up_submodule(fx, &wt);
    fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
    wt
}

/// Back at the commit it was set up with, a submodule looks untouched to `git status`.
/// Its repository goes with the worktree all the same.
#[test]
fn a_run_keeps_a_worktree_with_a_commit_in_a_submodule() {
    with_app(|cx, main, fx| {
        let wt = landed_with_a_submodule(cx, main, fx);
        let lib = wt.path.join("lib");
        git_out(&lib, &["switch", "-q", "-c", "fix"]);
        git_out(&lib, &["commit", "-q", "--allow-empty", "-m", "in there"]);
        git_out(&wt.path, &["submodule", "--quiet", "update", "lib"]);
        let status = git_out(&wt.path, &["status", "--porcelain"]);
        assert_eq!(status.trim(), "");

        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        assert!(!gone);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert!(git_out(&lib, &["branch", "--list", "fix"]).contains("fix"));
    });
}

/// Nobody looks into the submodule, so one that nobody worked in keeps the worktree, too,
/// and what somebody has opened there. The sidebar shows it once.
#[test]
fn a_run_keeps_a_worktree_with_a_submodule_set_up() {
    with_app(|cx, main, fx| {
        let wt = landed_with_a_submodule(cx, main, fx);
        let pane = main.update(cx, |app, _, _| {
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            let iid = pane.id;
            app.workspace.add_instance(pane);
            app.workspace.project_mut(fx.pid).unwrap().layout = Some(PaneNode::leaf(iid));
            iid
        });

        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        assert!(!gone);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let notice = last_notice(cx, main);
        assert!(notice.contains("Discard worktree"), "{notice}");
        main.update(cx, |app, _, _| {
            assert!(
                app.workspace.instance(pane).is_some(),
                "the pane in it closed"
            );
            let project = app.workspace.project(fx.pid).unwrap();
            assert!(
                app.kept_without_panes(project).is_empty(),
                "it's there twice"
            );
            app.workspace.project_mut(fx.pid).unwrap().layout = None;
            let project = app.workspace.project(fx.pid).unwrap();
            assert_eq!(app.kept_without_panes(project), [wt.wid]);
        });
    });
}

#[test]
fn a_run_removes_a_worktree_whose_submodule_is_not_set_up() {
    with_app(|cx, main, fx| {
        let lib = fx.b.path().to_string_lossy().replace('\\', "/");
        let allow = "protocol.file.allow=always";
        fx.a.git(&["-c", allow, "submodule", "--quiet", "add", &lib, "lib"]);
        fx.a.git(&["commit", "-q", "-m", "add lib"]);
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);

        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        assert!(gone, "{}", last_notice(cx, main));
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

#[test]
fn a_run_keeps_a_worktree_git_cannot_read() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let link = wt.path.join(".git");
        let was = std::fs::read(&link).unwrap();
        std::fs::write(&link, "gitdir: nowhere\n").unwrap();
        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        let found = there(cx, main, fx, &wt);
        std::fs::write(&link, was).unwrap();
        assert!(!gone);
        assert_eq!(found, [true; 3]);
    });
}

/// Git won't remove a locked one even when forced to.
#[test]
fn a_run_keeps_a_worktree_that_is_locked() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        let path = wt.path.to_string_lossy().into_owned();
        fx.a.git(&["worktree", "lock", &path]);
        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        let found = there(cx, main, fx, &wt);
        // Before a check can fail: the fixture couldn't clean up a locked one.
        fx.a.git(&["worktree", "unlock", &path]);
        assert!(!gone);
        assert_eq!(found, [true; 3]);
    });
}
