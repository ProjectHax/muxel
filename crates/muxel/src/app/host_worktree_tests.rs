//! A new agent in a project with the worktree toggle on.
use super::diff_refresh_tests::{Fixture, Main, with_app};
use super::project_window_tests::own_window;
use super::{MuxelApp, NotifKind, OpenFocus, PlacementMode, ResourceOrigin, WaitingPane};
use crate::test_support::TestRepo;
use gpui::{App, Context, Focusable as _, TestAppContext, VisualTestContext, Window};
use gpui_component::input::Position;
use muxel_core::cloud::tasks::{Task, TaskStatus};
use muxel_core::ssh::PANE_WORKTREE_GONE_EXIT;
use muxel_core::worktree::{NewWorktree, NoWorktree};
use muxel_core::{
    AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef, Runner, SplitDirection,
    SshAuth, StartupAgent,
};
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Put the project on a host where nobody answers: port 1 of this computer. A password
/// takes `sshpass`, so without that program ssh doesn't even start.
fn on_a_host(app: &mut MuxelApp, fx: &Fixture) {
    let mut host = RemoteHost::new("fixture", "127.0.0.1");
    host.port = Some(1);
    host.auth = SshAuth::Password;
    app.session_passwords.insert(host.id, "unused".into());
    app.workspace.project_mut(fx.pid).unwrap().remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/fixture".into(),
    });
    app.remotes.push(host);
    app.use_worktree = true;
}

#[test]
fn an_agent_doesnt_start_when_its_host_makes_no_worktree() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            app.add_agent(SplitDirection::Horizontal, window, cx);
        });
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(app.workspace.instances.is_empty(), "it started anyway");
            assert!(app.workspace.worktrees.is_empty());
            let said = app.notifications.last().map(|event| event.kind);
            assert_eq!(said, Some(NotifKind::Error));
        });
        let here = fx.a.git(&["branch", "--list", "muxel/*"]);
        assert_eq!(here.trim(), "", "a worktree was made on this computer");
    });
}

/// The toggle promises that an agent stays out of the project's own checkout.
#[test]
fn a_local_agent_doesnt_start_when_git_makes_no_worktree() {
    with_app(|cx, main, fx| {
        let plain = std::env::temp_dir().join(format!("muxel-plain-{}", Uuid::new_v4()));
        std::fs::create_dir(&plain).unwrap();
        let mut start = |root: &Path| {
            main.update(cx, |app, window, cx| {
                app.workspace.project_mut(fx.pid).unwrap().root_path = root.into();
                app.use_worktree = true;
                app.add_agent(SplitDirection::Horizontal, window, cx);
                let said = app.notifications.last().map(|event| event.subtitle.clone());
                (app.workspace.instances.len(), said.unwrap_or_default())
            })
        };
        let (panes, said) = start(TestRepo::init().path());
        assert_eq!(panes, 0, "it started without a commit to branch from");
        assert!(said.contains("Make the first commit"), "{said}");

        // Many keep the toggle on, and a plain folder has nothing to branch.
        assert_eq!(start(&plain).0, 1);

        std::fs::write(plain.join(".git"), "gitdir: nowhere\n").unwrap();
        let (panes, said) = start(&plain);
        assert_eq!(panes, 1, "it started in a repository that git can't use");
        assert!(said.contains("couldn't be made"), "{said}");
        let _ = std::fs::remove_dir_all(&plain);
    });
}

/// A pane asked for now.
fn waiting(app: &mut MuxelApp, pid: Uuid, window: &Window, cx: &App) -> WaitingPane {
    let instance = Instance::from_preset(pid, &AgentPreset::shell());
    app.waiting_panes.insert(instance.id, true);
    WaitingPane {
        pid,
        instance,
        placement: PlacementMode::Split(SplitDirection::Horizontal),
        target: app.active_instance,
        folder: app.host_folder(pid),
        from: app.active_instance,
        maximized: app.maximized,
        keyboard: window.focused(cx),
        typed: app.typed_so_far(window, cx),
    }
}

fn made(name: &str) -> Result<Option<NewWorktree>, NoWorktree> {
    Ok(Some(NewWorktree {
        path: format!("/home/fixture/{name}").into(),
        branch: format!("muxel/{name}"),
        base: Some("main".into()),
    }))
}

/// Its host has answered.
fn open(
    cx: &mut TestAppContext,
    main: &Main,
    pane: WaitingPane,
    answer: Result<Option<NewWorktree>, NoWorktree>,
) {
    main.update(cx, |app, window, cx| {
        app.open_waiting_pane(pane, answer, window, cx)
    });
    cx.run_until_parked();
}

#[test]
fn panes_open_in_their_own_worktrees_once_those_are_made() {
    with_app(|cx, main, fx| {
        let panes = main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            [(); 3].map(|()| waiting(app, fx.pid, window, cx))
        });
        let ids = [0, 1, 2].map(|n| panes[n].instance.id);
        let [first, second, plain] = panes;
        // The host answers in its own order.
        open(cx, main, second, made("two"));
        open(cx, main, first, made("one"));
        open(cx, main, plain, Ok(None));
        let (late, field) = main.update(cx, |app, window, cx| {
            let folders = ids.map(|iid| {
                let pane = app.workspace.instance(iid).expect("the pane is open");
                pane.worktree_path.clone()
            });
            let folder = |name: &str| Some(format!("/home/fixture/{name}").into());
            assert_eq!(folders, [folder("one"), folder("two"), None]);
            assert_eq!(app.workspace.worktrees.len(), 2);
            let shown = app.workspace.project(fx.pid).unwrap().instances();
            assert_eq!(shown.len(), 3);
            // The later ones don't take the keyboard from the first to open.
            assert_eq!(app.active_instance, Some(ids[1]));

            let late = waiting(app, fx.pid, window, cx);
            app.toggle_broadcast(window, cx);
            let field = app.broadcast_input.read(cx).focus_handle(cx);
            (late, field)
        });
        open(cx, main, late, made("three"));
        let late = main.update(cx, |app, window, cx| {
            assert_eq!(app.workspace.worktrees.len(), 3);
            assert!(
                field.is_focused(window),
                "it took the keyboard from a field"
            );

            // Behind the pane that fills the window by now, nobody sees what they type.
            let late = waiting(app, fx.pid, window, cx);
            app.maximized = app.active_instance;
            late
        });
        open(cx, main, late, made("four"));
        main.update(cx, |app, _, _| {
            assert_eq!(app.active_instance, Some(ids[1]))
        });
    });
}

/// git on this computer can't look at the work in it, so it's never taken away unasked.
#[test]
fn a_worktree_on_a_host_stays_in_the_sidebar_without_its_panes() {
    with_app(|cx, main, fx| {
        for session in [None, Some("fixture")] {
            let [first, second] = main.update(cx, |app, window, cx| {
                on_a_host(app, fx);
                app.workspace.worktrees.clear();
                [(); 2].map(|()| waiting(app, fx.pid, window, cx))
            });
            let ids = [first.instance.id, second.instance.id];
            open(cx, main, first, made("one"));
            open(cx, main, second, Ok(None));
            let wid = main.update(cx, |app, _, _| {
                let wid = app.workspace.instance(ids[0]).unwrap().worktree_id;
                for iid in ids {
                    let pane = app.workspace.instance_mut(iid).unwrap();
                    pane.worktree_id = wid;
                    pane.tmux_session = session.map(Into::into);
                }
                wid.expect("it has a worktree")
            });
            let mut close = |iid| {
                main.update(cx, |app, _, cx| {
                    app.close_instance_inner(iid, "test", cx);
                    app.kept_without_panes(app.workspace.project(fx.pid).unwrap())
                })
            };
            assert!(
                close(ids[0]).is_empty(),
                "{session:?}: a pane is still in it"
            );
            assert_eq!(close(ids[1]), [wid], "{session:?}: out of reach");
        }
    });
}

/// The main window's sidebar lists a project that is in a window of its own, too. Whoever
/// starts an agent from there goes on in it, and the pane isn't there yet.
#[test]
fn a_late_pane_that_was_started_from_another_window_opens_in_front() {
    with_app(|cx, main, fx| {
        let tab = main.update(cx, |app, window, cx| {
            let tab = ends_with(app, fx.pid, 0, window, cx);
            on_a_host(app, fx);
            tab
        });
        let own = own_window(cx, main, fx.pid);
        main.window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        let app = main.app.clone();
        // What the project's window notes for it.
        let late = own.update(cx, |_, window, cx| {
            app.update(cx, |app, cx| WaitingPane {
                placement: PlacementMode::Tab,
                target: Some(tab),
                ..waiting(app, fx.pid, window, cx)
            })
        });
        let late = late.unwrap();
        let iid = late.instance.id;
        let (before, field) = main.update(cx, |app, window, cx| {
            app.toggle_broadcast(window, cx);
            let field = app.broadcast_input.read(cx).focus_handle(cx);
            window.focus(&field, cx);
            app.waiting_panes.clear();
            let pane = late.instance.clone();
            app.place_and_spawn(
                fx.pid,
                pane,
                PlacementMode::Tab,
                Some(tab),
                None,
                window,
                cx,
            );
            assert!(app.workspace.instance(iid).is_none(), "it didn't wait");
            let here = app.window_root(window).is_focused(window);
            assert!(here, "what they type on goes where they were");
            // Then they pick that again.
            window.focus(&field, cx);
            (app.active_instance, field)
        });
        own.update(cx, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_waiting_pane(late, made("one"), window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
        main.update(cx, |app, window, _| {
            let layout = app.workspace.project(fx.pid).unwrap().layout.as_ref();
            assert_eq!(layout.unwrap().shown_tabs(None, None), [iid]);
            assert_eq!(app.pane_to_type_in(own.window_id()), Some(iid));
            // The main window is in front, and its pane is still the active one.
            assert_eq!(app.active_instance, before);
            assert!(field.is_focused(window), "it cut them off again");
        });
    });
}

/// Each agent of a saved startup opens beside the one before, which can still wait for its
/// worktree.
#[test]
fn a_saved_startup_goes_on_without_an_agent_that_waits() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            let open = ends_with(app, fx.pid, 0, window, cx);
            on_a_host(app, fx);
            app.use_worktree = false;
            let startup = [true, false].map(|use_worktree| StartupAgent {
                preset_id: None,
                use_worktree,
            });
            app.workspace.project_mut(fx.pid).unwrap().startup = startup.into();
            app.launch_project_startup(fx.pid, window, cx);
            assert_eq!(app.waiting_panes.len(), 1);
            let panes = app.workspace.project(fx.pid).unwrap().instances();
            assert_eq!(panes.len(), 2, "the second one is nowhere");
            assert_eq!(panes[0], open);
        });
    });
}

/// Whoever types on in the terminal or the file they were in keeps the keyboard there.
#[test]
fn a_late_pane_leaves_the_keyboard_to_whoever_types_on() {
    with_app(|cx, main, fx| {
        let panes = main.update(cx, |app, window, cx| {
            let terminal = ends_with(app, fx.pid, 0, window, cx);
            let file = Some(fx.a.path().join("notes.txt"));
            let near = ResourceOrigin::Chrome { near: None };
            let file = app.open_editor_at(fx.pid, file, near, OpenFocus::Focus, window, cx);
            on_a_host(app, fx);
            [terminal, file.unwrap()]
        });
        for pane in panes {
            for typed_on in [true, false] {
                let file = main.update(cx, |app, window, cx| {
                    app.focus_instance(pane, window, cx);
                    let file = app.editors.get(&pane).cloned();
                    if let Some(file) = &file {
                        file.update(cx, |file, cx| file.goto_position(0, 1, window, cx));
                    }
                    file
                });
                cx.run_until_parked();
                let late = main.update(cx, |app, window, cx| {
                    assert_eq!(app.pane_with_keyboard(window, cx), Some(pane));
                    waiting(app, fx.pid, window, cx)
                });
                let iid = late.instance.id;
                if typed_on && let Some(file) = &file {
                    // One letter for another leaves the cursor where it was.
                    cx.simulate_keystrokes(main.window.into(), "backspace");
                    cx.simulate_input(main.window.into(), "b");
                    let now = file.read_with(cx, |file, cx| (file.text(cx), file.cursor(cx)));
                    assert_eq!(now, ("birst\n".into(), Position::new(0, 1)));
                } else if typed_on {
                    main.update(cx, |app, _, cx| {
                        app.terminals[&pane].read(cx).session().mark_user_input();
                    });
                }
                open(cx, main, late, made("one"));
                main.update(cx, |app, _, _| {
                    assert!(app.workspace.instance(iid).is_some());
                    let front = if typed_on { pane } else { iid };
                    assert_eq!(app.active_instance, Some(front));
                });
            }
        }
    });
}

/// A task for whatever agent is selected.
fn review() -> Runner {
    Runner {
        id: Uuid::new_v4(),
        name: "Review".into(),
        prompt: "Look at {{input}}".into(),
        preset_id: None,
        auto_mode_presses: 0,
        placement: muxel_core::RunnerPlacement::default(),
        require_input: false,
    }
}

/// The dialog stays open when somebody goes to another project with the keyboard, which
/// selects that one's agent.
#[test]
fn a_task_starts_with_the_agent_that_was_selected_for_it() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            let [here, there] = ["no-such-agent", "another-one"].map(|program| AgentPreset {
                program: Some(program.into()),
                ..AgentPreset::shell()
            });
            let mut other = Project::new("other", fx.b.path());
            other.default_preset = Some(there.id);
            app.presets = vec![here, there];
            app.current_preset = 0;
            app.use_worktree = false;
            app.runners = vec![review()];
            let other = app.workspace.add_project(other);
            app.open_run_dialog(0, window, cx);
            app.select_project(other, window, cx);
            assert_eq!(app.current_preset, 1);
            app.execute_runner(window, cx);
            let agent = app.workspace.instances.last().unwrap();
            assert_eq!(agent.project_id, fx.pid);
            assert_eq!(agent.program.as_deref(), Some("no-such-agent"));
        });
    });
}

/// The details in "Run task" can be a page long, and the field is empty once it runs. If
/// no agent starts, they are there again for the same task in the same project. Anywhere
/// else, Enter would send them to the wrong agent.
#[test]
fn what_was_typed_for_an_agent_that_doesnt_start_isnt_lost() {
    with_app(|cx, main, fx| {
        let other = main.update(cx, |app, _, _| {
            on_a_host(app, fx);
            // Whatever starts by mistake is no real agent.
            app.presets = vec![AgentPreset::shell()];
            app.current_preset = 0;
            // The second is a copy, which can have another agent.
            let mut notes = review();
            notes.name = "Release notes".into();
            app.runners = vec![review(), review(), notes];
            let root = fx.b.path().to_path_buf();
            app.workspace.add_project(Project::new("other", root))
        });
        let type_in = |app: &mut MuxelApp, text: &str, window: &mut Window, cx: &mut App| {
            app.runner_input
                .update(cx, |field, cx| field.set_value(text.to_owned(), window, cx));
        };
        let esc = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.simulate_keystrokes(main.window.into(), "escape");
            main.update(cx, |app, _, _| assert!(!app.show_run_dialog));
        };
        // What the dialog comes up with for a runner in `project`. Then Esc.
        let opened = |cx: &mut TestAppContext, project: Uuid, runner: usize| {
            let held = main.update(cx, |app, window, cx| {
                app.workspace.active_project = Some(project);
                app.open_run_dialog(runner, window, cx);
                app.runner_input.read(cx).value().to_string()
            });
            esc(cx);
            held
        };
        main.update(cx, |app, window, cx| {
            app.open_run_dialog(0, window, cx);
            type_in(app, "only src", window, cx);
            app.execute_runner(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(opened(cx, other, 0), "", "for another project's agent");
        main.update(cx, |app, _, _| {
            assert!(app.workspace.instances.is_empty(), "it started");
            let said = app.notifications.last().unwrap();
            assert!(said.title.contains("Review"), "{}", said.title);
            assert!(said.subtitle.contains("diff fixture"), "{}", said.subtitle);
        });
        assert_eq!(opened(cx, fx.pid, 1), "", "for the copy's agent");
        // Esc leaves it in the field, and there it's for the same one only.
        for (project, runner) in [(other, 0), (fx.pid, 1)] {
            assert_eq!(opened(cx, fx.pid, 0), "only src");
            let theirs = opened(cx, project, runner);
            assert_eq!(theirs, "", "for {runner} after Esc");
        }
        // So does what they type into it there, also when the menu of another window puts
        // the copy's dialog in its place.
        for replaced in [false, true] {
            main.update(cx, |app, window, cx| {
                app.workspace.active_project = Some(fx.pid);
                app.open_run_dialog(0, window, cx);
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(main.window.into(), "x");
            if !replaced {
                esc(cx);
            }
            assert_eq!(opened(cx, fx.pid, 1), "", "for the copy after a change");
            let typed = if replaced { "only srcxx" } else { "only srcx" };
            assert_eq!(opened(cx, fx.pid, 0), typed, "replaced: {replaced}");
        }

        // The main window goes to the other project while the dialog is open.
        let own = own_window(cx, main, other);
        main.update(cx, |app, window, cx| {
            app.workspace.active_project = Some(fx.pid);
            app.open_run_dialog(0, window, cx);
            app.handle_secondary_closed(own.window_id(), cx);
            assert_eq!(app.workspace.active_project, Some(other));
            app.execute_runner(window, cx);
        });
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(app.workspace.instances.is_empty(), "it started there");
        });
        assert_eq!(opened(cx, fx.pid, 0), "only srcxx", "it was sent elsewhere");

        // Something else was typed for it, and cancelled, before the host answered.
        main.update(cx, |app, window, cx| {
            app.open_run_dialog(0, window, cx);
            app.execute_runner(window, cx);
        });
        main.update(cx, |app, window, cx| {
            app.open_run_dialog(0, window, cx);
            assert_eq!(app.runner_input.read(cx).value(), "", "it's on its way");
            type_in(app, "since May", window, cx);
            app.close_run_dialog(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(opened(cx, fx.pid, 0), "since May");
        // That was never sent, so it goes when the field is another task's.
        assert_eq!(opened(cx, fx.pid, 2), "");
        assert_eq!(opened(cx, fx.pid, 0), "only srcxx");

        // Whoever deletes it doesn't want it back.
        main.update(cx, |app, window, cx| {
            app.open_run_dialog(0, window, cx);
            type_in(app, "", window, cx);
        });
        cx.run_until_parked();
        assert_eq!(opened(cx, fx.pid, 1), "");
        assert_eq!(opened(cx, fx.pid, 0), "");
    });
}

#[test]
fn a_late_pane_leaves_the_keyboard_in_another_project() {
    with_app(|cx, main, fx| {
        let late = main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            let late = waiting(app, fx.pid, window, cx);
            // Neither project has a pane, so nothing else tells them apart.
            let other = Project::new("other", fx.b.path());
            app.workspace.active_project = Some(app.workspace.add_project(other));
            late
        });
        open(cx, main, late, made("one"));
        main.update(cx, |app, _, _| {
            assert_eq!(app.workspace.instances.len(), 1);
            assert_eq!(app.active_instance, None);
        });
    });
}

#[test]
fn a_task_is_taken_once_its_agent_is_there() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            let task = Task::new("Fixture", None, 0);
            let id = task.id;
            app.cloud.tasks.personal = vec![task];
            let status = |app: &MuxelApp| app.cloud.tasks.find(id).unwrap().1.status;
            for (answer, then) in [
                (Err(NoWorktree::NoCommit), TaskStatus::Todo),
                (made("one"), TaskStatus::InProgress),
            ] {
                let pane = waiting(app, fx.pid, window, cx);
                app.workspace.task_links.insert(pane.instance.id, id);
                app.open_waiting_pane(pane, answer, window, cx);
                assert_eq!(status(app), then);
            }
        });
    });
}

/// Project `pid`'s only pane, whose program ends with `code`.
fn ends_with(
    app: &mut MuxelApp,
    pid: Uuid,
    code: i32,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> Uuid {
    let mut instance = Instance::from_preset(pid, &AgentPreset::shell());
    let (program, run) = if cfg!(windows) {
        ("cmd.exe", "/c")
    } else {
        ("sh", "-c")
    };
    instance.program = Some(program.into());
    instance.args = vec![run.into(), format!("exit {code}")];
    let iid = instance.id;
    app.workspace.add_instance(instance);
    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
    app.spawn_terminal(iid, window, cx);
    iid
}

#[test]
fn a_pane_whose_worktree_is_gone_from_its_host_is_left_to_restart() {
    with_app(|cx, main, fx| {
        let pane = main.update(cx, |app, window, cx| {
            ends_with(app, fx.pid, PANE_WORKTREE_GONE_EXIT, window, cx)
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while !main.update(cx, |app, _, cx| app.terminals[&pane].read(cx).exited()) {
            assert!(Instant::now() < deadline, "the program didn't end");
            // Its output waits for gpui's clock, too.
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        main.update(cx, |app, window, cx| {
            // Without a worktree on a host, that code is the program's own.
            app.tick(window, cx);
            assert!(app.terminals.contains_key(&pane));

            on_a_host(app, fx);
            app.remote_branch_poll_inflight = true;
            app.last_status.clear();
            let instance = app.workspace.instance_mut(pane).unwrap();
            instance.activity = Default::default();
            instance.use_tmux = true;
            instance.tmux_session = Some("fixture".into());
            instance.worktree_path = Some("/home/fixture/gone".into());
            // As when the connection dropped, and it is tried again and again.
            app.terminal_launches.remove(&pane);
            app.reconnecting.insert(pane, 1);
            app.tick(window, cx);
            assert!(!app.terminals.contains_key(&pane), "it takes what is typed");
            assert!(!app.terminal_launching.contains_key(&pane));
            assert!(!app.reconnecting.contains_key(&pane));
            assert!(app.failed_launches[&pane].contains("/home/fixture/gone"));
            let activity = &app.workspace.instance(pane).unwrap().activity;
            assert!(activity.completed_at.is_none(), "it says that it's done");
        });
    });
}

#[test]
fn a_pane_doesnt_open_after_its_project_was_closed_or_moved() {
    let changes: [fn(&mut MuxelApp, Uuid); 4] = [
        |app, pid| {
            let project = app.workspace.project_mut(pid).unwrap();
            project.remote.as_mut().unwrap().remote_root = "/srv/other".into();
        },
        |app, _| app.remotes.last_mut().unwrap().hostname = "localhost".into(),
        |app, _| app.remotes.last_mut().unwrap().jump_host = Some("other".into()),
        |app, pid| app.workspace.projects.retain(|project| project.id != pid),
    ];
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            for (name, change) in ["one", "two", "three", "four"].into_iter().zip(changes) {
                let pane = waiting(app, fx.pid, window, cx);
                change(app, fx.pid);
                app.open_waiting_pane(pane, made(name), window, cx);
                assert!(app.workspace.instances.is_empty(), "{name}");
                assert!(app.workspace.worktrees.is_empty(), "{name}");
                // Nobody else knows of it.
                let said = app.notifications.last().map(|event| event.subtitle.clone());
                let said = said.unwrap_or_default();
                assert!(said.contains(&format!("/home/fixture/{name}")), "{said}");
            }
        });
    });
}

/// Run waits for the input that a task requires, and is there as soon as some is typed.
#[test]
fn run_is_enabled_once_required_input_is_typed() {
    with_app(|cx, main, _fx| {
        main.update(cx, |app, window, cx| {
            app.use_tmux = false;
            app.use_worktree = false;
            app.runners = vec![Runner {
                id: Uuid::new_v4(),
                name: "Ask first".into(),
                preset_id: Some(app.presets[0].id),
                auto_mode_presses: 0,
                prompt: "Run with {{input}}".into(),
                placement: muxel_core::RunnerPlacement::default(),
                require_input: true,
            }];
            app.open_run_dialog(0, window, cx);
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(main.window.into(), cx);
        let mut click_run = || {
            let run = visual.debug_bounds("run-go").expect("Run isn't drawn");
            visual.simulate_click(run.center(), gpui::Modifiers::none());
        };
        click_run();
        main.update(cx, |app, _, _| assert!(app.show_run_dialog));

        cx.simulate_input(main.window.into(), "x");
        cx.run_until_parked();
        click_run();
        main.update(cx, |app, _, _| {
            assert!(!app.show_run_dialog, "Run is still disabled");
            assert_eq!(app.workspace.instances.len(), 1);
        });
    });
}
