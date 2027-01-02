//! What becomes of a worktree once its last pane has closed: it goes by itself only
//! when git says nothing in it, or on its branch, would be lost.
use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, with_app, worktree_of_a};
use super::merge_into_tests::set_up_submodule;
use super::{ConfirmAction, WorktreeDispose, WorktreeDisposeAction};
use crate::test_support::git_out;
use gpui::{Focusable as _, TestAppContext};
use muxel_core::{Instance, PaneNode};
use uuid::Uuid;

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

/// Choose **Delete worktree** on its row in the Changes panel, and let muxel look in it.
fn ask_to_delete(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) {
    main.update(cx, |app, _, cx| app.ask_delete_worktree(wt.wid, cx));
    cx.run_until_parked();
}

/// [`ask_to_delete`], and confirm it. Returns what the question said.
fn delete(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) -> String {
    ask_to_delete(cx, main, wt);
    let question = main.update(cx, |app, window, cx| {
        let question = app.confirm.as_ref().expect("Delete asks first");
        let question = question.message.to_string();
        app.run_confirm(window, cx);
        question
    });
    cx.run_until_parked();
    question
}

fn answer(cx: &mut TestAppContext, main: &Main, answer: WorktreeDisposeAction) {
    main.update(cx, |app, _, cx| {
        let question: WorktreeDispose = app.pending_worktree_dispose.pop_front().unwrap();
        app.execute_worktree_dispose(question, answer, cx);
    });
    cx.run_until_parked();
}

/// Answer the question that is showing with **Commit & close**.
fn commit_and_close(cx: &mut TestAppContext, main: &Main) {
    answer(cx, main, WorktreeDisposeAction::Commit("saved".into()));
}

type Step = fn(&mut TestAppContext, &Main, &WorktreeOfA);
/// The two ways a worktree is looked at: its last pane closed, and **Review** in
/// the sidebar.
const LOOKS: [Step; 2] = [last_pane_closed, review];
/// The two ways one goes with all it holds: **Delete worktree**, confirmed, and
/// **Discard worktree…**.
const BY_FORCE: [Step; 2] = [
    |cx, main, wt| {
        delete(cx, main, wt);
    },
    |cx, main, wt| {
        main.update(cx, |app, _, cx| app.discard_worktree(wt.wid, cx));
        cx.run_until_parked();
    },
];

#[test]
fn worktree_commit_returns_to_the_window_before_cleanup() {
    for merge in [false, true] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            std::fs::write(wt.path.join("draft.txt"), "to save\n").unwrap();
            last_pane_closed(cx, main, &wt);
            write_message(cx, main, "chosen message");
            main.update(cx, |app, window, cx| {
                if merge {
                    app.dispose_worktree_merge(window, cx);
                } else {
                    app.dispose_worktree_commit(cx);
                }
                assert!(wt.path.exists(), "Git ran in the window");
                let project = app.workspace.project(fx.pid).unwrap();
                assert!(app.kept_without_panes(project).contains(&wt.wid));
                app.review_worktree(wt.wid, cx);
                assert!(app.pending_worktree_dispose.is_empty(), "asked twice");
                app.notifications.clear();
                app.run_git_source(
                    super::GitSource::Worktree(wt.wid),
                    "Staged".into(),
                    "Stage failed".into(),
                    |loc| crate::integrations::git_stage_path(loc, "draft.txt"),
                    window,
                    cx,
                );
                let notice = app.notifications.last().expect("Stage refused immediately");
                assert!(notice.subtitle.contains("muxel is committing"));
                // The Discard question may predate the hook.
                app.discard_worktree_changes(wt.wid, cx);
                assert!(wt.path.join("draft.txt").exists());
            });
            cx.run_until_parked();
            assert_eq!(there(cx, main, fx, &wt), [false, !merge, false]);
            let branch = if merge { "main" } else { "muxel/wt" };
            assert_eq!(
                fx.a.git(&["log", "-1", "--format=%s", branch]),
                "chosen message"
            );
        });
    }
}

#[test]
fn worktree_commit_prevents_an_earlier_delete_confirmation_from_removing_the_checkout() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        ask_to_delete(cx, main, &wt);
        main.update(cx, |app, window, cx| {
            assert!(app.confirm.is_some());
            // Hold the hook open across the asynchronous Delete and its reply.
            app.committing_worktrees.insert(wt.wid, true);
            app.run_confirm(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert!(last_notice(cx, main).contains("muxel is committing"));
    });
}

#[test]
fn worktree_commit_prevents_an_earlier_discard_confirmation_from_closing_panes() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        main.update(cx, |app, window, cx| {
            app.ask_discard_worktree(wt.wid, cx);
            app.committing_worktrees.insert(wt.wid, true);
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            let id = pane.id;
            app.workspace.add_instance(pane);
            app.run_confirm(window, cx);
            assert!(app.workspace.instance(id).is_some());
        });
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert!(last_notice(cx, main).contains("muxel is committing"));
    });
}

#[test]
fn a_worktree_commit_cannot_merge_or_remove_after_leaving() {
    for leaving in ["pane", "workspace", "quit"] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let before = fx.a.git(&["rev-parse", "main"]);
            std::fs::write(wt.path.join("draft.txt"), "keep me\n").unwrap();
            last_pane_closed(cx, main, &wt);
            write_message(cx, main, "save mine");
            main.update(cx, |app, window, cx| {
                app.dispose_worktree_merge(window, cx);
                match leaving {
                    "pane" => {
                        let mut pane = Instance::shell(fx.pid);
                        pane.worktree_id = Some(wt.wid);
                        app.workspace.add_instance(pane);
                    }
                    "workspace" => {
                        let here = app.current_workspace.unwrap();
                        let other = Uuid::new_v4();
                        app.enter_workspace(other, window, cx);
                        assert_eq!(app.current_workspace, Some(other));
                        app.enter_workspace(here, window, cx);
                        assert_eq!(app.current_workspace, Some(here));
                        // Resume the worktree and close the pane before the
                        // interrupted commit reports back.
                        let mut pane = Instance::shell(fx.pid);
                        app.apply_worktree_choice(&mut pane, super::WorktreeChoice::Resume(wt.wid));
                        let id = pane.id;
                        app.workspace.add_instance(pane);
                        app.workspace.remove_instance_meta(id);
                        app.dispose_worktree_if_orphaned(wt.wid, cx);
                    }
                    _ => {
                        app.confirm_quit = true;
                        app.save_closes_for_quit(cx);
                        let doc = muxel_store::workspace_doc_path(app.current_workspace.unwrap())
                            .unwrap();
                        let saved = muxel_store::load_workspace_from(&doc).unwrap();
                        assert!(saved.worktree(wt.wid).unwrap().detached);
                    }
                }
            });
            cx.run_until_parked();
            assert_eq!(there(cx, main, fx, &wt), [true; 3], "{leaving}");
            if leaving == "workspace" {
                main.update(cx, |app, _, _| {
                    let project = app.workspace.project(fx.pid).unwrap();
                    assert!(app.kept_without_panes(project).contains(&wt.wid));
                });
            }
            assert_eq!(fx.a.git(&["rev-parse", "main"]), before);
            assert_eq!(
                fx.a.git(&["log", "-1", "--format=%s", "muxel/wt"]),
                "save mine"
            );
        });
    }
}

#[test]
fn merge_keeps_the_worktree_if_a_hook_refuses_edits_or_switches_branches() {
    for change in ["reject", "edit", "switch"] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let before = fx.a.git(&["rev-parse", "main"]);
            let hooks = fx.a.path().join(".git/hooks");
            std::fs::create_dir_all(&hooks).unwrap();
            fx.a.git(&[
                "config",
                "core.hooksPath",
                &hooks.to_string_lossy().replace('\\', "/"),
            ]);
            let (hook, script) = match change {
                "reject" => ("pre-commit", "#!/bin/sh\nexit 1\n"),
                "edit" => ("post-commit", "#!/bin/sh\necho later > late.txt\n"),
                _ => (
                    "post-commit",
                    r#"#!/bin/sh
common=$(git rev-parse --git-common-dir)
unset $(git rev-parse --local-env-vars)
git -C "$common/.." switch -q -c other
"#,
                ),
            };
            let hook = hooks.join(hook);
            std::fs::write(&hook, script).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            std::fs::write(wt.path.join("draft.txt"), "save\n").unwrap();
            last_pane_closed(cx, main, &wt);
            write_message(cx, main, "chosen message");
            merge_and_close(cx, main);
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            if change == "reject" {
                assert_eq!(fx.a.git(&["rev-parse", "main"]), before);
                review(cx, main, &wt);
                assert_eq!(message(cx, main), "chosen message");
                return;
            }
            assert_eq!(
                fx.a.git(&["log", "-1", "--format=%s", "muxel/wt"]),
                "chosen message"
            );
            if change == "switch" {
                assert_eq!(fx.a.git(&["rev-parse", "other"]), before);
                assert_eq!(fx.a.git(&["rev-parse", "main"]), before);
            } else {
                assert_eq!(git_out(&wt.path, &["status", "--porcelain"]), "?? late.txt");
                assert_eq!(fx.a.git(&["show", "main:draft.txt"]), "save");
            }
        });
    }
}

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

/// Claude can move to a different folder without moving its pane into the
/// worktree. Its transcript can also have moved since we last saw it.
#[test]
fn a_sleeping_agent_keeps_the_worktree_its_conversation_is_in() {
    for remove in [last_pane_closed as Step, BY_FORCE[0], BY_FORCE[1]] {
        for known in [true, false] {
            with_app(|cx, main, fx| {
                let wt = worktree_of_a(cx, main, fx, Some("main"));
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
                let home = muxel_store::data_dir().unwrap().join("home");
                let _home = super::claude_test_home(Some(home.clone()));
                let id = Uuid::new_v4().to_string();
                let transcript = muxel_core::claude_session_path(&home, &wt.path, &id);
                let before = muxel_core::claude_session_path(&home, fx.a.path(), &id);
                std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
                let entry = serde_json::json!({ "cwd": wt.path });
                std::fs::write(&transcript, format!("{entry}\n")).unwrap();
                let mut pane = Instance::from_preset(fx.pid, &muxel_core::AgentPreset::claude());
                pane.session_id = Some(id);
                pane.session_started = true;
                pane.session_path = Some(if known { transcript } else { before });
                let iid = pane.id;
                main.update(cx, |app, _, _| app.workspace.add_instance(pane));
                remove(cx, main, &wt);
                cx.run_until_parked();
                assert_eq!(there(cx, main, fx, &wt), [true; 3], "known: {known}");
                assert!(last_notice(cx, main).contains("Claude"));
                main.update(cx, |app, _, _| app.workspace.remove_instance_meta(iid));
                review(cx, main, &wt);
                cx.run_until_parked();
                assert_eq!(there(cx, main, fx, &wt), [false; 3]);
            });
        }
    }
}

#[cfg(windows)]
#[test]
fn a_live_claude_can_have_left_its_launch_folder_for_the_worktree() {
    use gpui::AppContext;
    use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};

    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        let home = muxel_store::data_dir().unwrap().join("home");
        let _home = super::claude_test_home(Some(home.clone()));
        let id = Uuid::new_v4().to_string();
        // /cd moved the transcript to the new project store. The live
        // terminal and the pane's last saved path still name the old one.
        let before = muxel_core::claude_session_path(&home, fx.a.path(), &id);
        let transcript = muxel_core::claude_session_path(&home, &wt.path, &id);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let original = serde_json::json!({"cwd": fx.a.path()});
        let moved = serde_json::json!({"relocatedCwd": wt.path});
        std::fs::write(&transcript, format!("{original}\n{moved}\n")).unwrap();
        main.update(cx, |app, window, cx| {
            let mut pane = Instance::from_preset(fx.pid, &muxel_core::AgentPreset::claude());
            pane.session_started = true;
            pane.session_id = Some(id);
            pane.session_path = Some(before);
            let spec = CommandSpec::program("cmd.exe", vec!["/D".into(), "/K".into()])
                .with_cwd(fx.a.path().to_string_lossy());
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| {
                TerminalView::new(launch, pane.id, std::time::Instant::now(), window, cx)
            });
            app.terminals.insert(pane.id, view);
            app.workspace.add_instance(pane);
        });
        last_pane_closed(cx, main, &wt);
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert!(last_notice(cx, main).contains("Claude"));
    });
}

#[test]
fn a_clean_run_leaves_another_panes_conversation_and_worktree_alone() {
    use crate::workflow_engine::Host as _;
    use muxel_core::workflow::run::RunWorktree;
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        main.update(cx, |app, window, cx| {
            let mut pane = Instance::from_preset(fx.pid, &muxel_core::AgentPreset::claude());
            pane.worktree_id = Some(wt.wid);
            pane.session_id = Some(Uuid::new_v4().to_string());
            pane.session_started = true;
            let id = pane.id;
            app.workspace.add_instance(pane);
            app.workspace.project_mut(fx.pid).unwrap().layout = Some(PaneNode::leaf(id));
            let worktree = RunWorktree {
                id: wt.wid,
                path: wt.path.clone(),
                branch: "muxel/wt".into(),
            };
            let gone = app
                .with_workflow_engine(window, cx, |_, host, _| {
                    host.discard_worktree(&worktree, [None; 2])
                })
                .unwrap();
            assert!(!gone);
            assert!(app.workspace.instance(id).is_some());
        });
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

/// Deleting a project or closing several tabs at once removes other local panes
/// while the off-thread check is in flight. Surviving panes were already
/// verified, so the clean worktree still goes.
#[test]
fn closing_a_worktree_alongside_another_pane_still_removes_it() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        let other = main.update(cx, |app, _, _| {
            let pane = Instance::shell(fx.pid);
            let id = pane.id;
            app.workspace.add_instance(pane);
            id
        });
        // Start the async worktree check, then synchronously remove the other
        // pane before the background check lands — matching `delete_project`
        // and multi-pane close expiry.
        main.update(cx, |app, _, cx| {
            app.dispose_worktree_if_orphaned(wt.wid, cx);
            app.workspace.remove_instance_meta(other);
        });
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// A sleeping Claude pane can have an unconsumed SessionStart hook receipt
/// pointing into a worktree before session discovery adopts it.
#[test]
fn an_unconsumed_claude_hook_receipt_keeps_the_worktree_it_points_to() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        let data_dir = muxel_store::data_dir().unwrap();
        let home = data_dir.join("home");
        let _home = super::claude_test_home(Some(home.clone()));
        let id = Uuid::new_v4().to_string();
        let transcript = muxel_core::claude_session_path(&home, &wt.path, &id);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let entry = serde_json::json!({ "cwd": wt.path });
        std::fs::write(&transcript, format!("{entry}\n")).unwrap();
        let pane = Instance::from_preset(fx.pid, &muxel_core::AgentPreset::claude());
        let iid = pane.id;
        let receipt = crate::session_binding::claude_binding_path(&data_dir, iid);
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        let event = serde_json::json!({
            "hook_event_name": "SessionStart",
            "source": "resume",
            "session_id": id,
            "transcript_path": transcript,
            "cwd": wt.path,
        });
        std::fs::write(&receipt, serde_json::to_vec(&event).unwrap()).unwrap();
        main.update(cx, |app, _, _| app.workspace.add_instance(pane));

        last_pane_closed(cx, main, &wt);
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert!(last_notice(cx, main).contains("Claude"));
    });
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

#[test]
fn delayed_discard_sees_changes_in_a_submodule_even_if_config_hides_them() {
    with_app(|cx, main, fx| {
        let wt = landed_with_a_submodule(cx, main, fx);
        let listed = || crate::integrations::status_lists_repository(wt.path.clone()).unwrap();
        git_out(&wt.path, &["config", "submodule.lib.ignore", "all"]);
        git_out(
            &wt.path.join("lib"),
            &["config", "status.showUntrackedFiles", "no"],
        );
        assert!(!listed());
        std::fs::write(wt.path.join("lib/draft.txt"), "unfinished").unwrap();
        assert!(listed());
    });
}

/// Deleting the folder by hand during Undo leaves nothing to look through: Discard
/// goes on to clear what git still lists for it.
#[test]
fn delayed_discard_has_nothing_to_check_in_a_folder_that_is_gone() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::remove_dir_all(&wt.path).unwrap();
        assert!(!crate::integrations::status_lists_repository(wt.path.clone()).unwrap());
    });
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

/// The row lists the files of what is checked out there, and Delete goes by force.
#[test]
fn delete_says_what_only_the_worktree_has() {
    type Ready = fn(&Fixture, &WorktreeOfA);
    let cases: [(Ready, &str); 8] = [
        (|_, _| (), "Files not committed: 0. Commits: 1."),
        (
            |_, wt| std::fs::remove_dir_all(&wt.path).unwrap(),
            "Commits: 1. The folder of fixture isn't there",
        ),
        (
            |_, wt| {
                let other = wt.path.join("other");
                std::fs::create_dir(&other).unwrap();
                git_out(&other, &["init", "-q"]);
                git_out(&other, &["commit", "-q", "--allow-empty", "-m", "inside"]);
            },
            "Files not committed: 1. Commits: 1. fixture has submodules or other repositories",
        ),
        // The commit stays behind on the worktree's own branch.
        (
            |_, wt| {
                git_out(&wt.path, &["switch", "-q", "-c", "other", "main"]);
            },
            "Files not committed: 0. Commits: 1.",
        ),
        (
            |fx, wt| {
                fx.a.git(&["config", "status.showUntrackedFiles", "no"]);
                let drafts = wt.path.join("drafts");
                std::fs::create_dir(&drafts).unwrap();
                std::fs::write(drafts.join("one.txt"), "one\n").unwrap();
                std::fs::write(drafts.join("two.txt"), "two\n").unwrap();
            },
            "Files not committed: 2. Commits: 1.",
        ),
        (set_up_submodule, "Commits: 2. fixture has submodules"),
        (
            |fx, wt| {
                set_up_submodule(fx, wt);
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            },
            "has submodules",
        ),
        (
            |fx, _| {
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            },
            "This removes the worktree and its branch muxel/wt. No instance",
        ),
    ];
    for (ready, says) in cases {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            ready(fx, &wt);
            let question = delete(cx, main, &wt);
            assert!(question.contains(says), "not {says:?}: {question}");
            assert!(question.contains("Files git ignores"), "{question}");
            assert!(question.contains("its branch muxel/wt"), "{question}");
            assert_eq!(there(cx, main, fx, &wt), [false; 3], "{says}");
        });
    }
}

/// Its commits can't be listed then, which isn't the same as having none.
#[test]
fn a_worktree_whose_base_is_gone_is_not_called_clean() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("gone"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        main.update(cx, |app, _, cx| app.refresh_git_diff_worktrees(cx));
        cx.run_until_parked();
        let (listed, error) = main.update(cx, |app, _, _| {
            let changes = &app.git_diff_worktree_files[&wt.wid];
            (changes.file_count(), changes.error.clone())
        });
        assert_eq!(listed, 1, "what it can list stays");
        let error = error.expect("the row says why");
        assert!(error.contains("gone"), "{error}");
    });
}

/// Git removes no locked one, and nothing else in muxel shows that it's there.
#[test]
fn a_locked_worktree_stays_listed_after_delete() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let path = wt.path.to_string_lossy().into_owned();
        fx.a.git(&["worktree", "lock", &path]);
        delete(cx, main, &wt);
        let found = there(cx, main, fx, &wt);
        let notice = last_notice(cx, main);
        // Before a check can fail: the fixture couldn't clean up a locked one.
        fx.a.git(&["worktree", "unlock", &path]);
        assert_eq!(found, [true; 3]);
        assert!(notice.starts_with("Worktree not removed: "), "{notice}");
    });
}

/// Git refuses that as well, and would let the branch go, as it isn't checked out there.
#[test]
fn a_locked_worktree_keeps_its_branch_while_its_folder_is_away() {
    for way in BY_FORCE {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            git_out(&wt.path, &["switch", "-q", "--detach", "main"]);
            let path = wt.path.to_string_lossy().into_owned();
            fx.a.git(&["worktree", "lock", &path]);
            let away = wt.path.with_extension("away");
            std::fs::rename(&wt.path, &away).unwrap();
            way(cx, main, &wt);
            let found = there(cx, main, fx, &wt);
            let notice = last_notice(cx, main);
            // Before a check can fail: the fixture couldn't clean up a locked one.
            std::fs::rename(&away, &wt.path).unwrap();
            fx.a.git(&["worktree", "unlock", &path]);
            assert_eq!(found, [false, true, true], "{notice}");
            assert!(notice.starts_with("Worktree not removed: "), "{notice}");
        });
    }
}

/// Muxel can be wrong about that, as behind a link to a drive that is away. The project can
/// also have those commits checked out on no branch, and the next switch there leaves them.
#[test]
fn the_branch_keeps_its_own_commits_when_the_worktree_has_gone_already() {
    for (way, looked_at) in BY_FORCE
        .into_iter()
        .flat_map(|way| [(way, false), (way, true)])
    {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let path = wt.path.to_string_lossy().into_owned();
            if looked_at {
                fx.a.git(&["switch", "-q", "--detach", "muxel/wt"]);
            }
            fx.a.git(&["worktree", "remove", "--force", &path]);
            way(cx, main, &wt);
            let notice = last_notice(cx, main);
            assert_eq!(there(cx, main, fx, &wt), [false, true, false], "{notice}");
            assert!(notice.starts_with("Worktree branch kept: "), "{notice}");
        });
    }
}

/// Git refuses this one too, but it's no use to anybody. The feed says where it is.
#[test]
fn delete_takes_a_worktree_git_cannot_read_off_the_list() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let link = wt.path.join(".git");
        let was = std::fs::read(&link).unwrap();
        std::fs::write(&link, "gitdir: nowhere\n").unwrap();
        let question = delete(cx, main, &wt);
        let found = there(cx, main, fx, &wt);
        let notice = last_notice(cx, main);
        std::fs::write(&link, was).unwrap();
        assert!(question.contains("couldn't check"), "{question}");
        assert_eq!(found, [true, true, false]);
        assert!(notice.starts_with("Worktree not removed: "), "{notice}");
    });
}

/// With a folder there all the same, nobody can say whose it is. When muxel quits before
/// it hears that git is done, the row is there again after a restart, and a pane that
/// opens from it makes the folder anew.
#[test]
fn delete_finishes_one_that_git_has_dropped_already_if_its_folder_is_gone() {
    for (folder, branch) in [(false, true), (true, true), (true, false)] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let path = wt.path.to_string_lossy().into_owned();
            fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            fx.a.git(&["worktree", "remove", "--force", &path]);
            if !branch {
                fx.a.git(&["branch", "-q", "-D", "muxel/wt"]);
            }
            if folder {
                std::fs::create_dir_all(&wt.path).unwrap();
            }
            delete(cx, main, &wt);
            let found = there(cx, main, fx, &wt);
            let notice = last_notice(cx, main);
            if folder {
                // The fixture would ask git to remove it.
                std::fs::remove_dir_all(&wt.path).unwrap();
            }
            assert_eq!(found, [folder, folder && branch, false], "{notice}");
            let kept = notice.starts_with("Worktree not removed: ");
            assert_eq!(kept, folder, "{notice}");
            assert_eq!(notice.contains("its branch"), found[1], "{notice}");
        });
    }
}

/// One on a drive that isn't connected, say. Git's prune drops it, with what is staged
/// there.
#[test]
fn deleting_a_worktree_leaves_one_whose_folder_is_away_listed() {
    for way in BY_FORCE {
        with_app(|cx, main, fx| {
            let away = crate::test_support::short_temp_path();
            let shown = away.to_string_lossy().into_owned();
            fx.a.git(&["worktree", "add", "-q", "--detach", &shown]);
            std::fs::remove_dir_all(&away).unwrap();
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            way(cx, main, &wt);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
            let listed = fx.a.git(&["worktree", "list"]);
            assert_eq!(listed.lines().count(), 2, "{listed}");
        });
    }
}

/// Its folder goes by force, with whatever an agent had written there by then.
#[test]
fn nothing_opens_in_a_worktree_while_git_deletes_it() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        ask_to_delete(cx, main, &wt);
        main.update(cx, |app, window, cx| {
            app.run_confirm(window, cx);
            app.spawn_into_worktree(wt.wid, window, cx);
            assert!(app.workspace.instances_using(wt.wid).is_empty());
        });
        let notice = last_notice(cx, main);
        assert!(notice.starts_with("Worktree busy: "), "{notice}");
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// It comes once muxel has looked in the worktree, and that can take a while.
#[test]
fn the_question_before_delete_never_takes_the_place_of_another() {
    for quit in [false, true] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            main.update(cx, |app, _, cx| {
                app.ask_delete_worktree(wt.wid, cx);
                if quit {
                    app.open_quit_dialog(cx);
                } else {
                    app.request_confirm("other", "", "", ConfirmAction::StashPop(fx.pid), cx);
                }
            });
            cx.run_until_parked();
            let open = main.update(cx, |app, _, _| {
                app.confirm.as_ref().map(|open| open.title.to_string())
            });
            assert_eq!(open.as_deref(), (!quit).then_some("other"));
            let notice = last_notice(cx, main);
            assert!(notice.starts_with("fixture wasn't deleted: "), "{notice}");
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        });
    }
}

/// Nothing listens on that host, so nobody has removed anything there.
#[test]
fn a_worktree_on_a_host_stays_listed_when_the_host_does_not_answer() {
    use muxel_core::{RemoteHost, RemoteRef};

    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        main.update(cx, |app, _, _| {
            let mut host = RemoteHost::new("fixture", "127.0.0.1");
            host.port = Some(1);
            app.workspace.project_mut(fx.pid).unwrap().remote = Some(RemoteRef {
                host_id: host.id,
                remote_root: "/srv/fixture".into(),
            });
            app.remotes.push(host);
        });
        let question = delete(cx, main, &wt);
        assert!(question.contains("on the project's host"), "{question}");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let notice = last_notice(cx, main);
        let told = notice.starts_with("Worktree removal not confirmed: ");
        assert!(told, "{notice}");
    });
}

/// Write `text` into the message box of the question that is showing, after what is there.
fn write_message(cx: &mut TestAppContext, main: &Main, text: &str) {
    let before = message(cx, main);
    main.update(cx, |app, window, cx| {
        let field = app.dispose_commit_input.read(cx).focus_handle(cx);
        window.focus(&field, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(main.window.into(), text);
    assert_eq!(message(cx, main), format!("{before}{text}"));
}

/// What is in the message box of the question that is showing.
fn message(cx: &mut TestAppContext, main: &Main) -> String {
    cx.run_until_parked();
    main.update(cx, |app, _, cx| {
        let asked = app.pending_worktree_dispose.front().expect("no question");
        assert!(asked.changed > 0, "it draws no box");
        app.dispose_commit_input.read(cx).value().to_string()
    })
}

/// A question about another worktree with `changed` files to commit, behind any that wait
/// already.
fn ask_about_another(cx: &mut TestAppContext, main: &Main, fx: &Fixture, changed: usize) {
    main.update(cx, |app, _, cx| {
        app.pending_worktree_dispose.push_back(WorktreeDispose {
            project_id: fx.pid,
            close_after: Vec::new(),
            close_rest: Vec::new(),
            wid: Uuid::new_v4(),
            name: "another".into(),
            color: 0,
            path: "another".into(),
            root: fx.a.path().to_path_buf(),
            branch: "muxel/another".into(),
            changed,
            unmerged: usize::from(changed == 0),
            base_label: "main".into(),
        });
        cx.notify();
    });
}

fn keep(cx: &mut TestAppContext, main: &Main) {
    main.update(cx, |app, _, cx| app.dispose_worktree_keep(cx));
}

fn merge_and_close(cx: &mut TestAppContext, main: &Main) {
    main.update(cx, |app, window, cx| app.dispose_worktree_merge(window, cx));
    cx.run_until_parked();
}

/// What you wrote for one worktree was there as the message for the next one, and
/// **Commit & close** took it.
#[test]
fn a_commit_message_is_for_one_worktree() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        write_message(cx, main, "fix the login");
        ask_about_another(cx, main, fx, 1);
        assert_eq!(message(cx, main), "fix the login", "another one waits");
        keep(cx, main);
        assert_eq!(asked(cx, main), Some((1, 0)));
        assert_eq!(message(cx, main), "", "the other one's question");
        write_message(cx, main, "fix the logout");
        keep(cx, main);
        review(cx, main, &wt);
        assert_eq!(message(cx, main), "fix the login", "asked again");
    });
}

/// Git can refuse the merge once the changes are committed. The message is in that commit,
/// and what changes there afterwards isn't what it was about.
#[test]
fn a_commit_message_is_used_once() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.commit(&[("notes.txt", "other\n")], "in the way");
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        write_message(cx, main, "fix the login");
        merge_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let subject = fx.a.git(&["log", "-1", "--format=%s", "muxel/wt"]);
        assert_eq!(subject.trim(), "fix the login");

        std::fs::write(wt.path.join("more.txt"), "more\n").unwrap();
        review(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((1, 2)));
        assert_eq!(message(cx, main), "");
    });
}

/// Also when a commit takes the box away with its worktree.
#[test]
fn after_an_answer_you_go_on_in_the_next_message() {
    for commit in [false, true] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
            last_pane_closed(cx, main, &wt);
            write_message(cx, main, "fix the login");
            ask_about_another(cx, main, fx, 1);
            main.update(cx, |app, _, cx| {
                if commit {
                    app.dispose_worktree_commit(cx);
                } else {
                    app.dispose_worktree_keep(cx);
                }
            });
            assert_eq!(message(cx, main), "", "commit: {commit}");
            cx.simulate_input(main.window.into(), "fix the logout");
            assert_eq!(message(cx, main), "fix the logout", "commit: {commit}");
        });
    }
}

/// The question in between can be about commits alone, which has no box. Or none is there for
/// a moment, while muxel still checks the next terminal.
#[test]
fn you_go_on_in_the_next_message_after_a_moment_without_one() {
    for question in [true, false] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
            last_pane_closed(cx, main, &wt);
            write_message(cx, main, "fix the login");
            if question {
                ask_about_another(cx, main, fx, 0);
            }
            main.update(cx, |app, _, cx| app.dispose_worktree_commit(cx));
            cx.run_until_parked();
            assert_eq!(asked(cx, main), question.then_some((0, 1)));
            ask_about_another(cx, main, fx, 1);
            if question {
                keep(cx, main);
            }
            assert_eq!(message(cx, main), "", "question: {question}");
            cx.simulate_input(main.window.into(), "fix the logout");
            assert_eq!(message(cx, main), "fix the logout", "question: {question}");
        });
    }
}

/// Somewhere else, you stay there.
#[test]
fn the_next_message_takes_the_keyboard_from_nothing_else() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        write_message(cx, main, "fix the login");
        ask_about_another(cx, main, fx, 1);
        main.update(cx, |app, window, cx| {
            window.focus(&app.focus_handle, cx);
            app.dispose_worktree_keep(cx);
        });
        assert_eq!(message(cx, main), "");
        cx.simulate_input(main.window.into(), "fix the logout");
        assert_eq!(message(cx, main), "");
    });
}

/// A pane there would lose its folder. A kept worktree can still have one, after a workflow run
/// that leaves its panes open.
#[test]
fn resolve_leaves_a_worktree_alone_while_a_pane_uses_it() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let pane = main.update(cx, |app, _, _| {
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            let iid = pane.id;
            app.workspace.add_instance(pane);
            iid
        });
        review(cx, main, &wt);
        assert_eq!(asked(cx, main), None);
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        review(cx, main, &wt);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let notice = last_notice(cx, main);
        assert!(notice.contains("still has a pane"), "{notice}");
        main.update(cx, |app, _, _| app.workspace.remove_instance_meta(pane));
        review(cx, main, &wt);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// Without a commit it is still to be used.
#[test]
fn a_commit_message_is_kept_when_nothing_was_committed() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        write_message(cx, main, "fix the login");
        main.update(cx, |app, _, cx| app.dispose_worktree_commit(cx));
        let notice = last_notice(cx, main);
        assert!(notice.contains("Nothing was committed"), "{notice}");
        review(cx, main, &wt);
        assert_eq!(message(cx, main), "fix the login");
    });
}

/// The agent can commit its changes itself after you wrote a message for them, and change
/// a file while muxel asks about the commits. That question has no message box, so nobody
/// saw what is still in it.
#[test]
fn a_question_without_a_message_box_commits_under_the_worktrees_name() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        write_message(cx, main, "fix the login");
        keep(cx, main);
        git_out(&wt.path, &["add", "draft.txt"]);
        git_out(&wt.path, &["commit", "-q", "-m", "by the agent"]);
        review(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((0, 2)));
        std::fs::write(wt.path.join("late.txt"), "late\n").unwrap();
        merge_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        let late = [
            "log",
            "--diff-filter=A",
            "--format=%s",
            "main",
            "--",
            "late.txt",
        ];
        assert_eq!(fx.a.git(&late).trim(), "fixture");
    });
}

/// It wasn't in the commit either, so it's still to be used.
#[test]
fn a_message_nobody_saw_is_there_when_the_question_has_a_box_again() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.commit(&[("notes.txt", "other\n")], "in the way");
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        write_message(cx, main, "fix the login");
        keep(cx, main);
        git_out(&wt.path, &["add", "draft.txt"]);
        git_out(&wt.path, &["commit", "-q", "-m", "by the agent"]);
        review(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((0, 2)));
        std::fs::write(wt.path.join("late.txt"), "late\n").unwrap();
        merge_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let subject = fx.a.git(&["log", "-1", "--format=%s", "muxel/wt"]);
        assert_eq!(subject.trim(), "fixture");

        std::fs::write(wt.path.join("more.txt"), "more\n").unwrap();
        review(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((1, 3)));
        assert_eq!(message(cx, main), "fix the login");
    });
}
