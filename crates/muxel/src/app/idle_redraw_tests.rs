//! A window with nothing new to show is drawn once in ten seconds, for whatever
//! changed and asked for no frame. What is known to have changed doesn't wait.

use super::NotifKind;
use super::diff_refresh_tests::{Main, with_app};
use gpui::TestAppContext;
use std::time::Duration;

/// The main window's frames so far.
fn frames() -> usize {
    super::MAIN_TEST_RENDERS.with(|count| count.get())
}

/// What the app does once a second. The fixture stops its timer.
fn second(cx: &mut TestAppContext, main: &Main) {
    cx.executor().advance_clock(Duration::from_secs(1));
    main.update(cx, |app, window, cx| {
        app.tick(window, cx);
        app.observe_workflows(window, cx);
        app.tick_libraries(cx);
        app.tick_task_links(cx);
    });
    cx.run_until_parked();
}

/// Let the app find out what it reads in the background, up to a frame that came
/// after nine seconds without one. The next nine have none of their own.
fn settle(cx: &mut TestAppContext, main: &Main) {
    let mut quiet = 0;
    for _ in 0..60 {
        let before = frames();
        second(cx, main);
        if frames() == before {
            quiet += 1;
        } else if quiet == 9 {
            return;
        } else {
            quiet = 0;
        }
    }
    panic!("a window with nothing new to show should be drawn once in ten seconds");
}

#[test]
fn a_feed_entry_is_drawn_by_the_next_second() {
    with_app(|cx, main, _| {
        settle(cx, main);
        for title in ["Worktree kept", "Worktree merged"] {
            main.update(cx, |app, _, _| {
                app.add_event(NotifKind::Success, title, "It holds a commit.");
            });
            let before = frames();
            second(cx, main);
            assert!(frames() > before, "{title:?} isn't drawn");
        }
    });
}

#[test]
fn a_branch_switched_outside_muxel_is_drawn_when_it_is_read() {
    with_app(|cx, main, fx| {
        settle(cx, main);
        fx.a.git(&["switch", "-q", "-c", "other"]);
        for _ in 0..5 {
            let before = frames();
            second(cx, main);
            let read = main.update(cx, |app, _, _| app.project_branches[&fx.pid].clone());
            if read.as_deref() == Some("other") {
                assert!(frames() > before, "the branch was read and isn't drawn");
                return;
            }
        }
        panic!("the branch was never read");
    });
}

#[test]
fn a_change_nobody_announces_is_drawn_within_ten_seconds() {
    with_app(|cx, main, fx| {
        settle(cx, main);
        main.update(cx, |app, _, _| {
            app.workspace.project_mut(fx.pid).unwrap().name = "renamed".into();
        });
        let before = frames();
        for _ in 0..10 {
            second(cx, main);
        }
        assert!(frames() > before, "the new name isn't drawn");
    });
}

/// Panes with a real program in them.
#[cfg(windows)]
mod live {
    use super::super::MuxelApp;
    use super::*;
    use gpui::{AppContext, Entity};
    use muxel_core::{AgentActivity, AgentActivityState, AgentPreset, Instance, PaneNode};
    use muxel_terminal::{AgentStatus, CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
    use std::sync::Arc;
    use std::time::Instant;
    use uuid::Uuid;

    /// Prints `ready`, then titles its tab with each line it reads.
    const TITLES: &str = "[Console]::Title = 'first'; [Console]::WriteLine('ready'); while ($null -ne ($l = [Console]::ReadLine())) { [Console]::Title = $l }";

    /// Reports each state it reads the way an agent does.
    const REPORTS: &str = "while ($null -ne ($l = [Console]::ReadLine())) { [Console]::Write([char]27 + ']7501;state=' + $l + [char]7) }";

    struct Running {
        view: Entity<TerminalView>,
        session: Arc<TerminalSession>,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.session.kill();
        }
    }

    /// Show `agent` as the open project's only pane.
    fn show(cx: &mut TestAppContext, main: &Main, pid: Uuid, agent: Instance) {
        change(cx, main, |app| {
            let project = app.workspace.project_mut(pid).unwrap();
            project.layout = Some(PaneNode::leaf(agent.id));
            app.workspace.add_instance(agent);
        });
    }

    /// Change something and draw it.
    fn change(cx: &mut TestAppContext, main: &Main, change: impl FnOnce(&mut MuxelApp)) {
        main.update(cx, |app, _, cx| {
            change(app);
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// Run `spec` in the pane `iid`.
    fn run(cx: &mut TestAppContext, main: &Main, iid: Uuid, spec: CommandSpec) -> Running {
        // A marker that never shows keeps output from reading as Working.
        let spec = spec.with_markers(vec!["never shown".into()], Vec::new());
        main.update(cx, |app, window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the fixture");
            let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
            app.terminals.insert(iid, view.clone());
            cx.notify();
            let session = view.read(cx).session().clone();
            Running { view, session }
        })
    }

    fn powershell(script: &str) -> CommandSpec {
        let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let args = ["-NoProfile", "-Command", script].map(String::from);
        CommandSpec::program(program.to_string_lossy(), args.into())
    }

    fn wait_for(
        cx: &mut TestAppContext,
        pane: &Running,
        what: &str,
        until: impl Fn(&TerminalView) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !pane.view.read_with(cx, |view, _| until(view)) {
            assert!(Instant::now() < deadline, "{what} never came");
            // The PTY reader is a real thread; the drain's timer is gpui's clock.
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn assert_next_second_draws(cx: &mut TestAppContext, main: &Main, what: &str) {
        // What the terminal itself asks for.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let before = frames();
        second(cx, main);
        assert!(frames() > before, "{what} isn't drawn");
    }

    #[test]
    fn an_idle_window_with_an_agent_draws_six_frames_a_minute() {
        with_app(|cx, main, fx| {
            let mut agent = Instance::from_preset(fx.pid, &AgentPreset::opencode());
            // "done · 2h" for the next half hour.
            let finished = (chrono::Utc::now().timestamp() - 9000) * 1000;
            agent.activity = AgentActivity {
                completed_at: Some(finished),
                last_attended_at: Some(finished),
                last_state: Some(AgentActivityState::Done),
                ..Default::default()
            };
            let iid = agent.id;
            show(cx, main, fx.pid, agent);
            let pane = run(cx, main, iid, powershell(TITLES));
            wait_for(cx, &pane, "the first line", |view| {
                view.visible_text().contains("ready")
            });
            settle(cx, main);
            let before = frames();
            for _ in 0..60 {
                second(cx, main);
            }
            assert_eq!(frames() - before, 6, "one every ten seconds");
        });
    }

    /// The first title waits three seconds to be saved. The second must not wait
    /// with it to be shown.
    #[test]
    fn a_second_title_soon_after_the_first_is_drawn() {
        with_app(|cx, main, fx| {
            let agent = Instance::from_preset(fx.pid, &AgentPreset::opencode());
            let iid = agent.id;
            show(cx, main, fx.pid, agent);
            let pane = run(cx, main, iid, powershell(TITLES));
            wait_for(cx, &pane, "the first title", |view| {
                view.title().as_deref() == Some("first")
            });
            settle(cx, main);
            main.update(cx, |app, _, _| {
                app.auto_name_save_due = Some(Instant::now() + Duration::from_secs(60));
            });
            pane.session.write_input(b"second\r");
            wait_for(cx, &pane, "the second title", |view| {
                view.title().as_deref() == Some("second")
            });
            assert_next_second_draws(cx, main, "the second title");
        });
    }

    /// A turn that starts and finishes between two looks leaves the agent done, as
    /// it was. The new finish hasn't been seen, and its tab says so.
    #[test]
    fn a_second_finish_is_drawn() {
        with_app(|cx, main, fx| {
            let agent = Instance::from_preset(fx.pid, &AgentPreset::codex());
            let iid = agent.id;
            show(cx, main, fx.pid, agent);
            // The tab is then the only place that shows it.
            change(cx, main, |app| {
                app.sidebar_collapsed = true;
                app.window_active = false;
            });
            let spec = powershell(REPORTS).with_status_program(Some("codex".into()));
            let pane = run(cx, main, iid, spec);
            let mut finishes = 0;
            let mut turn = |cx: &mut TestAppContext| {
                for state in ["working", "done"] {
                    pane.session.write_input(format!("{state}\r").as_bytes());
                    wait_for(cx, &pane, state, |view| {
                        let seen = view.runtime_snapshot();
                        let done = seen.status == AgentStatus::Done;
                        if state == "done" {
                            done && seen.completion_revision > finishes
                        } else {
                            seen.status == AgentStatus::Working
                        }
                    });
                }
                finishes = pane
                    .view
                    .read_with(cx, |view, _| view.runtime_snapshot().completion_revision);
            };
            turn(cx);
            settle(cx, main);
            change(cx, main, |app| {
                let agent = app.workspace.instance_mut(iid).unwrap();
                let seen = chrono::Utc::now().timestamp_millis() + 1000;
                agent.activity.attend(seen);
            });
            settle(cx, main);
            turn(cx);
            assert_next_second_draws(cx, main, "the second finish");
        });
    }
}
