use super::{
    MuxelApp, RestartPhase, TerminalSpawnMeta, UpdateState, install_keybindings,
    popout_lifecycle_tests::with_app_drawing, register_actions,
};
use crate::update::RelaunchPlan;
use gpui::{AppContext as _, Context, TestAppContext, VisualTestContext, Window, WindowHandle};
use muxel_core::control::{self as ctl, Command, Endpoint, ErrorCode, Request, Response};
use muxel_core::{Instance, PaneNode, Project, TerminalLaunchReason};
use muxel_terminal::{
    CommandSpec, ControlInput, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute,
};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpStream};
use std::os::windows::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn with_restart(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, Uuid)) {
    with_app_drawing(true, |cx, window| {
        let project = window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                let data = muxel_store::data_dir().unwrap();
                let root = data.join("restart-project");
                std::fs::create_dir_all(&root).unwrap();
                let project = app
                    .workspace
                    .add_project(Project::new("Restart fixture", root));
                app.workspace.active_project = Some(project);
                app.settings.control_enabled = true;
                app.settings.control_allow_shells = true;
                app.sync_control(cx);
                let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
                // A real, short-lived console executable exercises the normal spawn check.
                app.update_state = UpdateState::Ready {
                    plan: RelaunchPlan::Executable(system.join("System32/where.exe")),
                    error: None,
                };
                app.show_update_modal = true;
                project
            })
            .unwrap();
        run(cx, window, project);
    });
}

fn add_shell(app: &mut MuxelApp, project: Uuid, name: &str) -> (Uuid, CommandSpec) {
    let mut instance = Instance::shell(project);
    instance.custom_name = Some(name.into());
    instance.program = Some("cmd.exe".into());
    instance.args = ["/D", "/Q", "/K"].map(String::from).to_vec();
    let pane = instance.id;
    let spec = CommandSpec::program("cmd.exe", instance.args.clone());
    app.workspace.add_instance(instance);
    if app.workspace.project(project).unwrap().layout.is_none() {
        app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
    }
    (pane, spec)
}

fn reserve_shell(
    app: &mut MuxelApp,
    project: Uuid,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (TerminalSpawnMeta, CommandSpec) {
    let (instance_id, spec) = add_shell(app, project, "Launching shell");
    let token = app
        .reserve_terminal_spawn(instance_id, TerminalLaunchReason::NewPane, window, cx)
        .expect("the launch was admitted before Restart");
    let meta = TerminalSpawnMeta {
        instance_id,
        token,
        program: spec.program.clone(),
        cwd: String::new(),
        was_resume: false,
        task_launch_hash: None,
        started: Instant::now(),
    };
    (meta, spec)
}

fn install_shell(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    project: Uuid,
    name: &str,
    route: Option<TmuxInputRoute>,
) -> (Uuid, Arc<TerminalSession>) {
    window
        .update(cx, |app, window, cx| {
            let (pane, mut spec) = add_shell(app, project, name);
            if let Some(route) = route {
                spec = spec.with_tmux_input(route);
            }
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
            let session = view.read(cx).session().clone();
            app.terminals.insert(pane, view);
            (pane, session)
        })
        .unwrap()
}

fn send_on_socket(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    project: Uuid,
) -> (TcpStream, Arc<TerminalSession>) {
    let (pane, session) = install_shell(cx, window, project, "Prompt fixture", None);
    let path = muxel_store::data_dir().unwrap().join(ctl::ENDPOINT_FILE);
    let endpoint: Endpoint = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, endpoint.port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let command = Command::Send {
        agent: pane.to_string(),
        text: "echo submitted".into(),
        force: true,
        launch_id: None,
        session_id: None,
    };
    let before = session.input_rev();
    serde_json::to_writer(
        &mut socket,
        &Request {
            version: ctl::request_version(&command),
            token: endpoint.token,
            caller_instance_id: None,
            task_launch_token: None,
            command,
        },
    )
    .unwrap();
    socket.write_all(b"\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.run_until_parked();
        if session.input_rev() != before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the control request never pasted"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!session.has_submitted_turn());
    (socket, session)
}

pub(super) fn restart(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> bool {
    window
        .update(cx, |app, _, cx| app.apply_update_restart(cx))
        .unwrap();
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(window.into(), &*cx);
    visual.update(|window, cx| {
        let _ = window.draw(cx);
    });
    // Before this change Restart goes straight to relaunch. The same fixture
    // drives that entry point when run against the earlier version.
    let confirm = visual.debug_bounds("restart-confirm");
    if let Some(confirm) = confirm {
        visual.simulate_click(confirm.center(), gpui::Modifiers::default());
    }
    cx.run_until_parked();
    confirm.is_some()
}

fn interrupted(socket: TcpStream) {
    let mut line = String::new();
    BufReader::new(socket)
        .read_line(&mut line)
        .expect("Restart did not answer the control caller");
    let response: Response = serde_json::from_str(&line).expect("Restart returned no reply");
    assert_eq!(response.code, Some(ErrorCode::InputChanged), "{response:?}");
    assert_eq!(response.pasted, Some(true), "{response:?}");
    assert_eq!(
        response.error.as_deref(),
        Some("quitting or restarting muxel cancelled this queued Enter")
    );
}

fn wait_for_replacement(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if window.read_with(cx, |app, _| app.confirm_quit).unwrap() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Restart did not start the replacement"
        );
        // PTY acknowledgements arrive from native writer threads.
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn assert_progress(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    expected: RestartPhase,
) {
    window
        .read_with(cx, |app, _| {
            assert!(app.show_update_modal, "the update dialog was hidden");
            assert!(!app.show_quit_confirm && !app.confirm_quit && !app.restart_committed);
            assert!(
                matches!(app.update_state, UpdateState::Restarting(phase) if phase.message() == expected.message()),
                "Restart did not show the expected preparation phase"
            );
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(window.into(), &*cx);
    visual.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert!(
        visual.debug_bounds("restart-progress").is_some(),
        "the update dialog did not draw its progress"
    );
}

#[test]
fn restart_waits_for_the_project_picker_to_close_then_needs_no_confirmation() {
    with_restart(|cx, window, _| {
        window
            .update(cx, |app, window, cx| app.new_project_dialog(window, cx))
            .unwrap();
        cx.run_until_parked();

        restart(cx, window);
        window
            .read_with(cx, |app, _| {
                assert!(
                    !app.confirm_quit,
                    "Restart started with a folder picker open"
                );
                let UpdateState::Ready {
                    error: Some(message),
                    ..
                } = &app.update_state
                else {
                    panic!("Restart did not explain why it could not proceed");
                };
                assert!(app.show_update_modal);
                assert_eq!(message, "Close the file dialog, then restart again.");
            })
            .unwrap();

        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        assert!(
            !restart(cx, window),
            "a quiet workspace asked for another confirmation"
        );
        wait_for_replacement(cx, window);
    });
}

#[test]
fn restart_interrupts_a_pasted_send_and_starts_the_replacement() {
    with_restart(|cx, window, project| {
        let (socket, session) = send_on_socket(cx, window, project);
        let pasted = session.input_rev();
        assert!(
            restart(cx, window),
            "Restart did not ask about the pending send"
        );
        interrupted(socket);
        cx.executor().advance_clock(Duration::from_secs(1));
        wait_for_replacement(cx, window);
        assert_eq!(session.input_rev(), pasted, "Restart let Enter through");
        assert!(!session.has_submitted_turn());
    });
}

#[test]
fn quit_shortcut_replaces_the_restart_question_without_starting_the_update() {
    with_restart(|cx, window, project| {
        cx.update(|cx| {
            register_actions(cx);
            install_keybindings(&muxel_core::Settings::default(), cx);
        });
        let (_socket, session) = send_on_socket(cx, window, project);
        let pasted = session.input_rev();
        window
            .update(cx, |app, _, cx| app.apply_update_restart(cx))
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.show_quit_confirm && app.restart_question.is_some());
            })
            .unwrap();

        cx.simulate_keystrokes(window.into(), "ctrl-q");
        window
            .read_with(cx, |app, _| {
                assert!(
                    app.show_quit_confirm && app.restart_question.is_none(),
                    "Ctrl+Q did not show the ordinary Quit question"
                );
                assert!(!app.confirm_quit && !app.restart_committed);
                assert!(matches!(app.update_state, UpdateState::Ready { .. }));
                assert!(!app.pending_inputs.departing());
            })
            .unwrap();
        assert_eq!(session.input_rev(), pasted);
    });
}

#[test]
fn restart_waits_for_an_admitted_launch_to_finish() {
    with_restart(|cx, window, project| {
        cx.update(|cx| {
            register_actions(cx);
            install_keybindings(&muxel_core::Settings::default(), cx);
        });
        let (meta, spec) = window
            .update(cx, |app, window, cx| {
                reserve_shell(app, project, window, cx)
            })
            .unwrap();
        restart(cx, window);
        assert_progress(cx, window, RestartPhase::Launches);
        assert!(!restart(cx, window), "a second Restart asked again");
        window
            .update(cx, |app, window, cx| app.request_window_close(window, cx))
            .unwrap();
        cx.run_until_parked();
        assert_progress(cx, window, RestartPhase::Launches);
        cx.simulate_keystrokes(window.into(), "ctrl-q");
        window
            .update(cx, |app, window, cx| {
                app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
            })
            .unwrap();
        assert_progress(cx, window, RestartPhase::Launches);
        let iid = meta.instance_id;
        let save = window
            .update(cx, |app, window, cx| {
                let result = TerminalLaunch::spawn(spec, (80, 24));
                app.finish_terminal_spawn(meta, result, window, cx);
                assert!(
                    app.terminals.contains_key(&iid),
                    "the admitted launch was lost"
                );
                app.workspace.project_mut(project).unwrap().name = "Saved after launch".into();
                muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap()
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        wait_for_replacement(cx, window);
        let saved = muxel_store::load_workspace_from(&save).unwrap();
        assert_eq!(saved.project(project).unwrap().name, "Saved after launch");
    });
}

#[test]
fn restart_timeout_names_cancelled_input_and_leaves_muxel_running() {
    with_restart(|cx, window, project| {
        let (socket, session) = send_on_socket(cx, window, project);
        let pasted = session.input_rev();
        window
            .update(cx, |app, window, cx| {
                // Reserve a valid launch but hold its completion past the deadline.
                let _ = reserve_shell(app, project, window, cx);
            })
            .unwrap();
        restart(cx, window);
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(
                    !app.confirm_quit,
                    "Restart quit despite the unsettled launch"
                );
                let UpdateState::Ready {
                    error: Some(message),
                    ..
                } = &app.update_state
                else {
                    panic!("Restart did not reopen its update dialog with an explanation");
                };
                assert!(app.show_update_modal);
                assert!(message.contains("ctl send: Prompt fixture"), "{message}");
                assert!(
                    message.contains("Waiting for terminal launch: Launching shell"),
                    "{message}"
                );
            })
            .unwrap();
        interrupted(socket);
        assert_eq!(session.input_rev(), pasted, "the cancelled Enter resumed");
        assert!(!session.has_submitted_turn());
        session
            .try_write_input(b"x")
            .expect("the still-running terminal refused new input");
        assert_ne!(session.input_rev(), pasted);
    });
}

#[test]
fn a_failed_restart_releases_its_holds_even_if_quit_is_already_confirmed() {
    with_restart(|cx, window, project| {
        let (_, session) = install_shell(cx, window, project, "Writer", None);
        window
            .update(cx, |app, window, cx| {
                let _ = reserve_shell(app, project, window, cx);
            })
            .unwrap();
        assert!(restart(cx, window));
        window
            .update(cx, |app, _, _| {
                assert!(app.restart_preparing && app.pending_inputs.departing());
                // Quit may still be draining its own close jobs.
                app.confirm_quit = true;
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.confirm_quit);
                assert!(!app.restart_in_progress());
                assert!(!app.pending_inputs.departing());
            })
            .unwrap();
        session.try_write_input(b"x").expect("writer still held");
    });
}

#[test]
fn restart_writer_timeout_reopens_pty_and_tmux_input() {
    with_restart(|cx, window, project| {
        let (started, commands) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let route = TmuxInputRoute::new("muxel_fixture", true, move |args, _| {
            let command = if args[0] == "if-shell" {
                args.last().unwrap().split_whitespace().next().unwrap()
            } else {
                &args[0]
            };
            let stdout = match command {
                "list-panes" => "muxel_fixture:%7:1::3.4\n",
                "display-message" => "%7\n",
                "send-keys" => {
                    started.send(()).unwrap();
                    let _ = released.lock().unwrap().recv();
                    ""
                }
                _ => "",
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            })
        });
        let (_, pty) = install_shell(cx, window, project, "PTY fixture", None);
        let (_, tmux) = install_shell(cx, window, project, "tmux fixture", Some(route));
        let press = |key| {
            tmux.control_write(ControlInput::Keys {
                keys: vec![ctl::Key::Char(key)],
                app_cursor: false,
            })
        };
        assert!(press('x').is_queued());
        commands.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            restart(cx, window),
            "Restart did not show the pending input"
        );
        assert_progress(cx, window, RestartPhase::Writers);
        assert_eq!(
            pty.try_write_input(b"y").unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "the PTY was not held while the tmux writer was settling"
        );

        cx.executor().advance_clock(Duration::from_millis(1_999));
        cx.run_until_parked();
        assert_progress(cx, window, RestartPhase::Writers);
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(!app.confirm_quit && !app.restart_committed);
                let UpdateState::Ready {
                    error: Some(message),
                    ..
                } = &app.update_state
                else {
                    panic!("Restart did not report the writer timeout");
                };
                assert!(app.show_update_modal);
                assert!(
                    message.contains(
                        "Queued terminal input for tmux fixture didn't finish within 2 seconds."
                    ),
                    "{message}"
                );
            })
            .unwrap();

        pty.try_write_input(b"y")
            .expect("the PTY hold was not released");
        drop(release);
        let fresh = press('z');
        assert!(fresh.is_queued(), "the tmux pane refused a fresh key");
        commands
            .recv_timeout(Duration::from_secs(5))
            .expect("the fresh key did not reach tmux");
    });
}
