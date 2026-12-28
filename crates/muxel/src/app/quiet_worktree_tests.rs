//! A worktree where nothing happens is counted every thirty seconds, not every ten.
//! What a pane in it prints is news, what muxel itself did there doesn't wait, and
//! one in a collapsed project isn't counted at all.

use super::diff_refresh_tests::{Fixture, Main, with_app, worktree_of_a};
use super::{GitSource, MuxelApp, OpenFocus, ResourceOrigin};
use crate::integrations::RepoLoc;
use gpui::{Context, EntityInputHandler, TestAppContext, Window};
use muxel_core::Worktree;
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// What the sidebar shows for `wid` after the next status poll.
fn polled(cx: &mut TestAppContext, main: &Main, wid: Uuid) -> usize {
    main.update(cx, |app, _, cx| app.refresh_status(cx));
    cx.run_until_parked();
    main.update(cx, |app, _, _| app.worktree_changes[&wid])
}

/// Whether the next poll sees a file added to worktree `wid`, whose changes were
/// last counted `secs` ago.
fn sees_a_new_file(
    cx: &mut TestAppContext,
    main: &Main,
    (wid, path): (Uuid, &Path),
    secs: u64,
) -> bool {
    let before = polled(cx, main, wid);
    std::fs::write(path.join(Uuid::new_v4().to_string()), "").unwrap();
    let last = Instant::now() - Duration::from_secs(secs);
    main.update(cx, |app, _, _| {
        let polls = &mut app.status_polls.worktrees;
        polls.record(wid, path.to_path_buf(), last);
    });
    polled(cx, main, wid) != before
}

#[test]
fn a_quiet_worktree_is_counted_every_thirty_seconds() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let wt = (wt.wid, &*wt.path);
        assert!(!sees_a_new_file(cx, main, wt, 11), "after eleven seconds");
        assert!(sees_a_new_file(cx, main, wt, 31), "after thirty-one");
    });
}

type Act = fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>);

/// Change `notes.txt` of a worktree in an editor pane, `save` it, and return the
/// worktree's count before and after.
fn saved(save: Act) -> (usize, usize) {
    let mut counts = (0, 0);
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let iid = main.update(cx, |app, window, cx| {
            let origin = ResourceOrigin::Chrome { near: None };
            let path = Some(wt.path.join("notes.txt"));
            let iid = app.open_editor_at(fx.pid, path, origin, OpenFocus::Focus, window, cx);
            iid.unwrap()
        });
        counts.0 = polled(cx, main, wt.wid);
        main.update(cx, |app, window, cx| {
            let input = app.editors[&iid].read(cx).input_for_test().clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "mine ", window, cx);
            });
            save(app, iid, window, cx);
        });
        if cx.did_prompt_for_new_path() {
            let path = wt.path.join("copy.txt");
            cx.simulate_new_path_selection(|_| Some(path));
        }
        cx.run_until_parked();
        counts.1 = polled(cx, main, wt.wid);
    });
    counts
}

#[test]
fn a_save_in_an_editor_pane_is_counted_at_once() {
    let ways: [(&str, Act); 3] = [
        ("Save", MuxelApp::save_editor),
        ("Save As", |app, iid, _, cx| app.save_editor_as(iid, cx)),
        (
            "Save in the question that closing asks",
            |app, iid, window, cx| {
                app.request_close_instance(iid, cx);
                app.run_confirm(window, cx);
            },
        ),
    ];
    for (way, save) in ways {
        assert_eq!(saved(save), (0, 1), "{way}");
    }
}

/// Another worktree of the fixture's project, on repository B.
fn another_worktree(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> Uuid {
    let id = Uuid::new_v4();
    main.update(cx, |app, _, _| {
        app.workspace.add_worktree(Worktree {
            id,
            project_id: fx.pid,
            name: "other".into(),
            path: fx.b.path().to_path_buf(),
            branch: "main".into(),
            color: 1,
            detached: false,
            base: None,
        });
    });
    id
}

#[test]
fn git_from_muxel_is_counted_at_once_in_the_worktree_it_ran_in() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let other = another_worktree(cx, main, fx);
        let both = |cx: &mut TestAppContext| (polled(cx, main, wt.wid), polled(cx, main, other));
        assert_eq!(both(cx), (0, 0));
        for path in [&*wt.path, fx.b.path()] {
            std::fs::write(path.join("new.txt"), "").unwrap();
        }
        // As a row of the Changes panel does it.
        let run = |cx: &mut TestAppContext, src: GitSource| {
            main.update(cx, |app, window, cx| {
                let nothing = |_: &RepoLoc| Ok(String::new());
                app.run_git_source(src, String::new(), String::new(), nothing, window, cx);
            });
            cx.run_until_parked();
        };
        run(cx, GitSource::Project(fx.pid));
        assert_eq!(both(cx), (0, 0), "in the project's own folder");
        run(cx, GitSource::Worktree(wt.wid));
        assert_eq!(both(cx), (1, 0), "in the worktree");
    });
}

#[test]
fn a_collapsed_projects_worktrees_are_counted_once_its_opened() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let toggle = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, cx| app.toggle_collapse(fx.pid, cx));
        };
        assert_eq!(polled(cx, main, wt.wid), 0);
        // Five seconds are too few for another count, unless the last one is forgotten.
        for (counted, secs) in [(1, 60), (2, 5)] {
            toggle(cx);
            let seen = sees_a_new_file(cx, main, (wt.wid, &wt.path), secs);
            assert!(!seen, "after {secs} seconds out of sight");
            toggle(cx);
            let now = polled(cx, main, wt.wid);
            assert_eq!(now, counted, "opened again after {secs} seconds");
        }
    });
}

/// Panes with a real program in them.
#[cfg(windows)]
mod live {
    use super::*;
    use gpui::AppContext;
    use muxel_core::Instance;
    use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};

    /// Open a pane that prints `ready` and waits, and return once it has printed.
    fn printed(cx: &mut TestAppContext, main: &Main, pane: Instance) {
        let shell = std::env::var("ComSpec").unwrap();
        let spec = CommandSpec::program(&shell, vec!["/c".into(), "echo ready& pause".into()]);
        let view = main.update(cx, |app, window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn cmd");
            let view = cx.new(|cx| TerminalView::new(launch, pane.id, Instant::now(), window, cx));
            app.terminals.insert(pane.id, view.clone());
            app.workspace.add_instance(pane);
            view
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !view.read_with(cx, |view, _| view.visible_text().contains("ready")) {
            assert!(Instant::now() < deadline, "it never printed");
            // The PTY reader is a real thread; the drain's timer is gpui's clock.
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_print_brings_only_its_own_worktrees_count_forward() {
        for own in [true, false] {
            with_app(|cx, main, fx| {
                let wt = worktree_of_a(cx, main, fx, Some("main"));
                let other = another_worktree(cx, main, fx);
                let mut pane = Instance::shell(fx.pid);
                if own {
                    pane.worktree_id = Some(wt.wid);
                } else {
                    // One that was started in a folder of the worktree.
                    pane.launch_dir = Some(wt.path.join("src"));
                }
                let iid = pane.id;
                printed(cx, main, pane);
                let (wt, other) = ((wt.wid, &*wt.path), (other, fx.b.path()));
                assert!(
                    !sees_a_new_file(cx, main, wt, 5),
                    "own: {own}, after five seconds"
                );
                assert!(
                    sees_a_new_file(cx, main, wt, 11),
                    "own: {own}, after eleven"
                );
                assert!(
                    !sees_a_new_file(cx, main, other, 11),
                    "own: {own}, the other one"
                );
                main.update(cx, |app, _, cx| {
                    let session = app.terminals[&iid].read(cx).session().clone();
                    let quiet = Duration::from_millis(300);
                    while session.idle_for() < quiet {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    // A pane that is only open isn't news.
                    let printed = app.last_prints(cx)[&wt.0];
                    assert!(printed <= Instant::now() - quiet, "own: {own}, quiet since");
                    session.kill();
                });
            });
        }
    }
}
