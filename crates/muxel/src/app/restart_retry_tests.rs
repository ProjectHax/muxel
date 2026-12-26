//! Restart ends the session that the pane's own terminal is in, and no other. An agent
//! may be at work in there that nobody here sees, so it only launches the pane again.

use super::remote_reconnect_tests::with_app;
use super::{MuxelApp, claude_test_home};
use gpui::{AppContext as _, Context, Task, TestAppContext, Window, WindowHandle};
use muxel_core::tmux::Socket;
use muxel_core::{AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView, TmuxInputRoute};
use std::cell::Cell;
use std::time::{Duration, Instant};
use uuid::Uuid;

thread_local! {
    /// Whether Restart has ended a session on this computer, while a test here
    /// presses it.
    static ENDED_HERE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether a test here presses Restart. Then no command runs for it.
pub(super) fn ends_session() -> bool {
    let pressed = ENDED_HERE.get().is_some();
    if pressed {
        ENDED_HERE.set(Some(true));
    }
    pressed
}

/// Press Restart. Returns whether that ends the pane's session.
pub(super) fn restart(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) -> bool {
    ENDED_HERE.set(Some(false));
    let ends_on_host = window
        .update(cx, |app, window, cx| {
            app.restart_agent(iid, window, cx);
            let pending = app.terminal_restarts.contains(iid);
            app.terminal_restarts.cancel(iid); // before it asks the host
            pending
        })
        .unwrap();
    cx.run_until_parked();
    ENDED_HERE.take() == Some(true) || ends_on_host
}

/// `instance` alone in `project`, with a tmux session on record.
fn add_pane(app: &mut MuxelApp, project: Project, instance: Instance, socket: Socket) -> Uuid {
    app._loop_timer = Task::ready(());
    app._status_timer = Task::ready(());
    app.remote_branch_poll_inflight = true;
    app.notifications_enabled = false;
    let pid = app.workspace.add_project(project);
    let iid = instance.id;
    app.workspace.add_instance(Instance {
        project_id: pid,
        use_tmux: true,
        tmux_session: Some("work".into()),
        tmux_socket: Some(socket),
        ..instance
    });
    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
    app.workspace.active_project = Some(pid);
    app.current_workspace = Some(Uuid::new_v4());
    iid
}

/// A pane on a host, in a session of the host's own tmux server, as an imported
/// one is. Each launch asks the host for that session first.
fn pane_on_a_host(app: &mut MuxelApp) -> Uuid {
    let host = RemoteHost::new("fixture", "unused.invalid");
    let mut project = Project::new("On a host", "/srv/app");
    project.remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/app".into(),
    });
    app.remotes.push(host);
    let instance = Instance::shell(project.id);
    add_pane(app, project, instance, Socket::Default)
}

fn pane_here(app: &mut MuxelApp, preset: &AgentPreset) -> Uuid {
    let root = muxel_store::data_dir().unwrap().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let project = Project::new("Local", root);
    let instance = Instance::from_preset(project.id, preset);
    add_pane(app, project, instance, Socket::Private)
}

/// Run `cmd.exe /c command` in `iid`'s terminal, as a tmux client or without tmux.
/// It has `shown` something.
fn open_terminal(
    app: &mut MuxelApp,
    iid: Uuid,
    command: &str,
    in_tmux: bool,
    shown: &str,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    let args = ["/d", "/q", "/c", command].map(String::from).to_vec();
    let mut spec = CommandSpec::program("cmd.exe", args);
    if in_tmux {
        spec = spec.with_tmux_input(TmuxInputRoute::new("work", false, |_, _| {
            Err(std::io::ErrorKind::Unsupported.into())
        }));
    }
    let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
    let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
    let session = view.read(cx).session().clone();
    session.process_probe_output(shown.as_bytes());
    app.terminals.insert(iid, view);
    app.terminal_launches.insert(iid, (Instant::now(), false));
}

fn wait_until(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    what: &str,
    done: impl Fn(&MuxelApp, &gpui::App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !window.read_with(cx, |app, cx| done(app, cx)).unwrap() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A slow host makes people press Restart again while it launches.
#[test]
fn restart_after_a_failed_launch_on_a_host_leaves_the_session_running() {
    with_app(|cx, window, probes| {
        let iid = window
            .update(cx, |app, window, cx| {
                let iid = pane_on_a_host(app);
                app.spawn_terminal(iid, window, cx);
                iid
            })
            .unwrap();
        cx.run_until_parked();
        probes.fail(0, "the host didn't answer");
        cx.run_until_parked();
        for press in ["first", "second"] {
            let ended = restart(cx, window, iid);
            assert!(!ended, "the {press} Restart ended a session it isn't in");
            assert_eq!(probes.count(), 2, "launches after the {press} Restart");
        }
    });
}

/// When a host can't be reached, its project shows that, and its panes have no
/// error of their own.
#[test]
fn restart_after_a_project_couldnt_connect_leaves_the_session_running() {
    with_app(|cx, window, probes| {
        let (pid, iid) = window
            .update(cx, |app, _, _| {
                let iid = pane_on_a_host(app);
                let pid = app.workspace.active_project.unwrap();
                let error = "the host can't be reached".to_string();
                app.remote_connect_failed.insert(pid, error);
                // Another project opens the host's connection. This one waits for
                // that, so no ssh runs.
                let (host, other) = (app.remotes[0].id, Uuid::new_v4());
                app.host_connects.begin(host, other, true, Instant::now());
                (pid, iid)
            })
            .unwrap();
        for press in ["first", "second"] {
            let ended = restart(cx, window, iid);
            assert!(!ended, "the {press} Restart ended a session it isn't in");
            window
                .read_with(cx, |app, _| {
                    assert!(app.remote_connecting.contains(&pid), "it doesn't connect");
                    assert!(app.remote_connect_failed.is_empty());
                })
                .unwrap();
        }
        assert_eq!(probes.count(), 0, "the pane didn't wait for its project");
    });
}

/// Claude's launch can fail on this computer as well, before it attaches.
#[test]
fn restart_after_a_conversation_couldnt_be_saved_leaves_the_session_running() {
    with_app(|cx, window, _| {
        let home = muxel_store::data_dir().unwrap().join("home");
        std::fs::create_dir_all(home.join(".claude/projects")).unwrap();
        let _home = claude_test_home(Some(home));
        let iid = window
            .update(cx, |app, window, cx| {
                let preset = AgentPreset::claude();
                let iid = pane_here(app, &preset);
                app.presets.push(preset);
                // Nothing can be saved over a folder.
                let saved = muxel_store::workspace_doc_path(app.current_workspace.unwrap());
                std::fs::create_dir_all(saved.unwrap()).unwrap();
                app.spawn_terminal(iid, window, cx);
                iid
            })
            .unwrap();
        wait_until(cx, window, "the launch to fail", |app, _| {
            app.failed_launches.contains_key(&iid)
        });
        let ended = restart(cx, window, iid);
        assert!(!ended, "Restart ended a session it isn't in");
    });
}

/// The terminal is there, but not in the session on record.
#[test]
fn restart_in_a_terminal_that_isnt_in_the_session_leaves_it_running() {
    let refused = "Session open refused by peer\r\n";
    let mut ended = Vec::new();
    for (why, on_a_host, in_tmux, command, shown) in [
        ("ssh failed", true, true, "exit 255", ""),
        ("ssh is on its way", true, true, "more", ""),
        ("ssh printed something first", true, true, "more", refused),
        ("another computer started it", true, false, "more", ""),
        ("tmux wasn't found here", false, false, "more", ""),
    ] {
        with_app(|cx, window, _| {
            let iid = window
                .update(cx, |app, window, cx| {
                    let iid = if on_a_host {
                        pane_on_a_host(app)
                    } else {
                        pane_here(app, &AgentPreset::shell())
                    };
                    open_terminal(app, iid, command, in_tmux, shown, window, cx);
                    iid
                })
                .unwrap();
            if command == "exit 255" {
                wait_until(cx, window, "ssh to end", |app, cx| {
                    app.terminals[&iid].read(cx).exited()
                });
            }
            if restart(cx, window, iid) {
                ended.push(why);
                return;
            }
            window
                .read_with(cx, |app, _| {
                    assert!(!app.terminals.contains_key(&iid), "{why}: still there");
                    // Not started in the click, which a program that hangs would hold.
                    let launching = app.terminal_launching.contains_key(&iid);
                    assert!(launching, "{why}: Restart didn't launch the pane again");
                })
                .unwrap();
        });
    }
    assert!(
        ended.is_empty(),
        "Restart ended a session it isn't in: {ended:?}"
    );
}

/// tmux sets modes as it attaches, also for a program that prints nothing.
#[test]
fn restart_ends_the_session_its_terminal_is_in() {
    with_app(|cx, window, _| {
        let iid = window
            .update(cx, |app, window, cx| {
                let iid = pane_on_a_host(app);
                open_terminal(app, iid, "more", true, "\x1b[?1h\x1b=", window, cx);
                iid
            })
            .unwrap();
        assert!(
            restart(cx, window, iid),
            "Restart left the old agent running"
        );
    });
}

/// The host may not answer, and then the agent goes on.
#[test]
fn a_pane_is_reconnecting_until_restart_has_ended_its_session() {
    with_app(|cx, window, _| {
        let iid = window
            .update(cx, |app, window, cx| {
                let iid = pane_on_a_host(app);
                open_terminal(app, iid, "more", true, "\x1b[?1h\x1b=", window, cx);
                app.reconnecting.insert(iid, 1);
                iid
            })
            .unwrap();
        assert!(restart(cx, window, iid));
        let reconnecting = window
            .read_with(cx, |app, _| app.reconnecting.contains_key(&iid))
            .unwrap();
        assert!(reconnecting, "the host hasn't even been asked");
    });
}

/// It may have failed before the session ended, which is what was asked for.
/// Once that is done, a launch that fails is like any other.
#[test]
fn restart_after_a_failed_restart_ends_the_session_once() {
    with_app(|cx, window, probes| {
        let iid = window
            .update(cx, |app, _, _| {
                let iid = pane_on_a_host(app);
                app.fail_restart(iid, "Couldn't restart", "the host didn't answer");
                iid
            })
            .unwrap();
        assert!(restart(cx, window, iid), "it didn't finish the restart");
        window
            .update(cx, |app, window, cx| app.spawn_terminal(iid, window, cx))
            .unwrap();
        cx.run_until_parked();
        probes.fail(0, "the host didn't answer");
        cx.run_until_parked();
        assert!(!restart(cx, window, iid), "Restart ended a new session");
        assert_eq!(probes.count(), 2, "Restart didn't launch the pane again");
    });
}
