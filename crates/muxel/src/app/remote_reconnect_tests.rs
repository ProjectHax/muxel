use super::{MuxelApp, launch_token_current};
use crate::theme;
use gpui::{TestAppContext, WindowHandle};
use muxel_core::ssh::PANE_NO_TMUX_EXIT;
use muxel_core::tmux::SessionTarget;
use muxel_core::{AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef, SshAuth};
use muxel_terminal::{CommandSpec, TerminalLaunch, TmuxInputRoute};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

type Reply = anyhow::Result<SessionTarget>;
type Pending = Arc<Mutex<Vec<Option<async_channel::Sender<Reply>>>>>;

thread_local! {
    static PROBES: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

/// Replace only remote I/O. Dispatch, ticks, ownership and result landing still
/// run through the app's production continuation. Every probe stays pending
/// until the test releases its reply; no real SSH process can start.
pub(super) fn next_owner_probe() -> Option<async_channel::Receiver<Reply>> {
    PROBES.with_borrow(|slot| {
        let probes = slot.as_ref()?;
        let (send, receive) = async_channel::bounded(1);
        probes.lock().unwrap().push(Some(send));
        Some(receive)
    })
}

pub(super) struct Probes(Pending);

impl Probes {
    fn install() -> Self {
        let pending = Arc::new(Mutex::new(Vec::new()));
        PROBES.with_borrow_mut(|slot| {
            assert!(slot.replace(pending.clone()).is_none());
        });
        Self(pending)
    }

    pub(super) fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub(super) fn fail(&self, index: usize, message: &str) {
        self.0.lock().unwrap()[index]
            .take()
            .unwrap()
            .try_send(Err(anyhow::anyhow!(message.to_string())))
            .expect("probe still awaits its reply");
    }
}

impl Drop for Probes {
    fn drop(&mut self) {
        PROBES.with_borrow_mut(|slot| *slot = None);
    }
}

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, &Probes)) {
    let root = std::env::temp_dir().join(format!("muxel-remote-reconnect-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _storage = muxel_store::test_support::set_root(root.clone());
    let probes = Probes::install();
    let mut cx = TestAppContext::single();
    cx.skip_drawing();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    let app = window.entity(&cx).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run(&mut cx, window, &probes)
    }));
    app.update(&mut cx, |app, cx| {
        for view in app.terminals.values() {
            view.read(cx).session().kill();
        }
    });
    drop(app);
    drop(cx);
    drop(probes);
    let _ = std::fs::remove_dir_all(&root);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

/// Give `pane` a program on this machine that ends with `code`, and wait for that. With
/// `in_tmux` it counts as a tmux client.
pub(super) fn run_to_its_end(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    code: i32,
    in_tmux: bool,
) {
    window
        .update(cx, |app, window, cx| {
            let (meta, _, size) = app
                .prepare_terminal_spawn(pane, window, cx)
                .unwrap()
                .ready_parts()
                .expect("non-Claude fixture must prepare synchronously");
            let args = vec!["/d".into(), "/c".into(), format!("exit {code}")];
            let mut command = CommandSpec::program("cmd.exe", args);
            if in_tmux {
                command = command.with_tmux_input(TmuxInputRoute::new("fixture", false, |_, _| {
                    Err(std::io::ErrorKind::Unsupported.into())
                }));
            }
            let launch = TerminalLaunch::spawn_for_instance(command, size, pane).unwrap();
            app.finish_terminal_spawn(meta, Ok(launch), window, cx);
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // Output coalescing may be waiting on GPUI's virtual paint timer even
        // though the real child has already exited.
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        let exited = window
            .read_with(cx, |app, cx| app.terminals[&pane].read(cx).exited())
            .unwrap();
        if exited {
            break;
        }
        assert!(Instant::now() < deadline, "owned fixture did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exited_remote_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    let pane = remote_pane_ended_with(cx, window, 37, true);
    window
        .update(cx, |app, window, cx| app.spawn_terminal(pane, window, cx))
        .unwrap();
    cx.run_until_parked();
    pane
}

/// A pane with a tmux session on record on a host, whose connection has been tried again
/// and again. Its last launch ended with `code`.
fn remote_pane_ended_with(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    code: i32,
    in_tmux: bool,
) -> Uuid {
    let pane = window
        .update(cx, |app, window, _| {
            // Keep unrelated branch polling from launching SSH Git queries
            // while these ticks exercise the controlled owner-probe replies.
            app.remote_branch_poll_inflight = true;
            let root = muxel_store::data_dir().unwrap().join("project");
            std::fs::create_dir_all(&root).unwrap();
            let pid = app.workspace.add_project(Project::new("reconnect", root));
            let instance = Instance::shell(pid);
            let iid = instance.id;
            app.workspace.add_instance(instance);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            app.workspace.active_project = Some(pid);
            app.current_workspace = Some(Uuid::new_v4());
            app.main_window = Some(window.window_handle());
            app.use_tmux = false;
            app.use_worktree = false;
            iid
        })
        .unwrap();
    run_to_its_end(cx, window, pane, code, in_tmux);
    window
        .update(cx, |app, _, _| {
            let host = RemoteHost::new("fixture", "unused.invalid");
            let instance = app.workspace.instance_mut(pane).unwrap();
            instance.use_tmux = true;
            instance.tmux_session = Some("pending-owner".into());
            instance.tmux_socket = None;
            let pid = instance.project_id;
            app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
                host_id: host.id,
                remote_root: "/fixture".into(),
            });
            app.remotes.push(host);
            app.terminal_launches
                .insert(pane, (Instant::now() - Duration::from_secs(120), false));
            app.reconnecting.insert(pane, 64);
        })
        .unwrap();
    pane
}

#[test]
fn a_pane_on_a_host_without_tmux_waits_for_a_restart() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, PANE_NO_TMUX_EXIT, true);
        window
            .update(cx, |app, window, cx| {
                app.tick(window, cx);
                assert!(app.failed_launches[&iid].contains("no tmux on fixture"));
                assert!(!app.terminals.contains_key(&iid), "it takes what is typed");
                assert!(!app.reconnecting.contains_key(&iid));
                // The pane had a wish of its own, too, and a session on record.
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                let host = app.remote_host_for_instance(iid).unwrap();
                let instance = app.workspace.instance(iid).unwrap();
                assert!(!host.use_tmux(instance.use_tmux), "the switch does nothing");
                assert_eq!(instance.tmux_session, None);
                app.tick(window, cx);
                assert!(
                    !app.terminal_launching.contains_key(&iid),
                    "it's tried again"
                );
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 0);
    });
}

/// muxel takes a conversation for started once ssh runs.
#[test]
fn a_conversation_that_never_started_isnt_resumed() {
    with_app(|cx, window, _| {
        let iid = remote_pane_ended_with(cx, window, PANE_NO_TMUX_EXIT, true);
        let mut started_after = |started: bool| {
            window
                .update(cx, |app, _, _| {
                    let preset = AgentPreset::claude();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    *instance = Instance {
                        id: iid,
                        session_started: started,
                        tmux_session: Some("fixture".into()),
                        tmux_socket: Some(crate::integrations::profile_tmux_socket()),
                        ..Instance::from_preset(instance.project_id, &preset)
                    };
                    app.presets.push(preset);
                    app.terminals.remove(&iid);
                    app.failed_launches.remove(&iid);
                })
                .unwrap();
            run_to_its_end(cx, window, iid, PANE_NO_TMUX_EXIT, true);
            window
                .update(cx, |app, window, cx| {
                    assert!(app.workspace.instance(iid).unwrap().session_started);
                    app.tick(window, cx);
                    assert!(app.failed_launches.contains_key(&iid));
                    app.workspace.instance(iid).unwrap().session_started
                })
                .unwrap()
        };
        assert!(
            !started_after(false),
            "Restart resumes one that isn't there"
        );
        assert!(started_after(true), "Restart starts over");
    });
}

/// An older layout can name a session for a pane that runs without tmux.
#[test]
fn a_session_on_record_doesnt_make_a_program_a_tmux_client() {
    with_app(|cx, window, _| {
        let iid = remote_pane_ended_with(cx, window, 37, false);
        window
            .update(cx, |app, window, cx| {
                // Nothing starts there before somebody has entered it.
                app.remotes.last_mut().unwrap().auth = SshAuth::Password;
                app.reconnecting.clear();
                app.tick(window, cx);
                assert!(!app.reconnecting.contains_key(&iid), "it's tried again");
                assert!(app.terminals[&iid].read(cx).exited());
            })
            .unwrap();
    });
}

/// ssh ends with 255 when it can't connect, or loses the connection.
#[test]
fn a_conversation_outlives_a_connection_that_fails_right_after_the_start() {
    for (code, kept) in [(255, true), (1, false)] {
        with_app(|cx, window, _| {
            let iid = remote_pane_ended_with(cx, window, code, false);
            window
                .update(cx, |app, window, cx| {
                    // Nothing starts there before somebody has entered it.
                    app.remotes.last_mut().unwrap().auth = SshAuth::Password;
                    app.reconnecting.clear();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.program = Some("grok".into());
                    instance.tmux_session = None;
                    instance.session_id = Some("conversation".into());
                    app.terminal_launches.insert(iid, (Instant::now(), true));
                    app.tick(window, cx);
                    let id = app.workspace.instance(iid).unwrap().session_id.as_deref();
                    assert_eq!(id == Some("conversation"), kept, "exit {code}");
                })
                .unwrap();
        });
    }
}

#[test]
fn remote_reconnect_owner_probe_slower_than_tick_keeps_its_launch_token() {
    with_app(|cx, window, probes| {
        let iid = exited_remote_pane(cx, window);
        assert_eq!(probes.count(), 1);
        let token = window
            .read_with(cx, |app, _| app.terminal_launching[&iid].token)
            .unwrap();
        window
            .update(cx, |app, _, _| {
                // Releasing admission for other restored panes at 20s must not
                // revoke this probe's ownership of its own recovery.
                app.terminal_launching.get_mut(&iid).unwrap().since =
                    Instant::now() - Duration::from_secs(25);
            })
            .unwrap();
        for _ in 0..3 {
            window
                .update(cx, |app, window, cx| app.tick(window, cx))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(
                probes.count(),
                1,
                "a tick must not dispatch another owner probe"
            );
            window
                .read_with(cx, |app, _| {
                    assert!(launch_token_current(&app.terminal_launching, iid, token));
                    assert_eq!(app.reconnecting[&iid], 64);
                })
                .unwrap();
        }
        probes.fail(0, "slow owner probe landed");
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.failed_launches[&iid].contains("slow owner probe landed"));
                assert!(!app.terminal_launching.contains_key(&iid));
            })
            .unwrap();
    });
}

#[test]
fn remote_reconnect_hung_owner_probe_eventually_yields_to_a_new_launch() {
    with_app(|cx, window, probes| {
        let iid = exited_remote_pane(cx, window);
        let old = window
            .update(cx, |app, window, cx| {
                let launch = app.terminal_launching.get_mut(&iid).unwrap();
                launch.since = Instant::now() - Duration::from_secs(65);
                let token = launch.token;
                app.tick(window, cx);
                token
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            probes.count(),
            2,
            "a hung probe must not hold recovery forever"
        );
        window
            .read_with(cx, |app, _| {
                assert!(!launch_token_current(&app.terminal_launching, iid, old));
            })
            .unwrap();
        probes.fail(0, "stale owner reply");
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(!app.failed_launches.contains_key(&iid))
            })
            .unwrap();
        probes.fail(1, "replacement owner reply landed");
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.failed_launches[&iid].contains("replacement owner reply landed"));
            })
            .unwrap();
    });
}

/// A new pane's agent is new, so its task doesn't hang on an answer from the host.
#[test]
fn a_loop_on_a_host_that_doesnt_answer_gets_its_task() {
    with_app(|cx, window, probes| {
        exited_remote_pane(cx, window); // a project on a host that uses tmux
        let session = window
            .update(cx, |app, window, cx| {
                let pid = app.workspace.active_project.unwrap();
                let mut lp = muxel_core::Loop::new("Nightly", pid);
                lp.prompt = "echo submitted".into();
                let preset = muxel_core::AgentPreset::amp();
                let iid = app.spawn_loop_agent(&lp, &preset, window, cx).unwrap();
                assert_eq!(probes.count(), 2, "it doesn't run in tmux");
                let ticket = &app.terminal_launching[&iid];
                let (token, reason) = (ticket.token, ticket.reason);
                let instance = app.workspace.instance_mut(iid).unwrap();
                instance.tmux_session = Some("fixture".into());
                instance.tmux_socket = Some(crate::integrations::profile_tmux_socket());
                let (meta, mut spec, size) = app
                    .prepare_reserved_terminal_spawn(iid, token, reason, cx)
                    .unwrap()
                    .ready_parts()
                    .expect("Amp's command needs no worker");
                // The same launch, with a program on this machine in ssh's place.
                spec.program = "cmd.exe".into();
                spec.args = ["/d", "/k"].map(String::from).to_vec();
                let no_answer = muxel_terminal::TmuxInputRoute::new("fixture", false, |_, _| {
                    Err(std::io::ErrorKind::Unsupported.into())
                });
                let spec = spec.with_tmux_input(no_answer);
                let launch = TerminalLaunch::spawn_for_instance(spec, size, iid).unwrap();
                app.finish_terminal_spawn(meta, Ok(launch), window, cx);
                app.terminals[&iid].read(cx).session().clone()
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !session.has_submitted_turn() {
            assert!(Instant::now() < deadline, "the loop never got its task");
            cx.executor().advance_clock(Duration::from_millis(250));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    });
}
