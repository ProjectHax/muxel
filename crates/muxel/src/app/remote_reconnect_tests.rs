use super::diff_refresh_tests::draws;
use super::remote_editor_tests;
use super::{
    ClaudeBackgroundLaunch, LoopLaunch, LoopRun, MuxelApp, NotifKind, SessionLeft, SttState,
    TerminalSpawnMeta, launch_token_current,
};
use crate::theme;
use gpui::{
    AnyWindowHandle, App, AppContext, Context, EntityInputHandler, Focusable, TestAppContext,
    Window, WindowHandle,
};
use muxel_core::control::AgentState;
use muxel_core::ssh::{PANE_NO_TMUX_EXIT, PANE_UNLISTED_EXIT, PANE_WORKTREE_GONE_EXIT};
use muxel_core::tmux::SessionTarget;
use muxel_core::{
    AgentPreset, Instance, PaneNode, PostRunAction, Project, RemoteHost, RemoteLayout, RemoteOs,
    RemoteRef, SplitDirection, SshAuth, add_tab, remove, split,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

type Reply = anyhow::Result<SessionTarget>;
type Pending = Arc<Mutex<Vec<Option<async_channel::Sender<Reply>>>>>;
type StillRuns = anyhow::Result<bool>;

thread_local! {
    static PROBES: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static ASKED: RefCell<Vec<async_channel::Sender<StillRuns>>> =
        const { RefCell::new(Vec::new()) };
    static TMUX_CLIENTS: Cell<bool> = const { Cell::new(false) };
    static CLIENT: Cell<Option<Client>> = const { Cell::new(None) };
    static PROGRAM_ON_PATH: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(super) fn program_on_path_override() -> Option<bool> {
    PROGRAM_ON_PATH.get()
}

#[derive(Clone, Copy)]
enum Client {
    Missing,
    Working,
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

/// The same for the question whether a session still runs without its client.
pub(super) fn next_session_probe() -> Option<async_channel::Receiver<StillRuns>> {
    PROBES.with_borrow(Option::is_some).then(|| {
        let (send, receive) = async_channel::bounded(1);
        ASKED.with_borrow_mut(|asked| asked.push(send));
        receive
    })
}

/// While it lives, what the app starts counts as a tmux client. No tmux runs.
pub(super) struct TmuxClients(());

impl TmuxClients {
    pub(super) fn install() -> Self {
        TMUX_CLIENTS.set(true);
        Self(())
    }
}

impl Drop for TmuxClients {
    fn drop(&mut self) {
        TMUX_CLIENTS.set(false);
    }
}

/// What the app starts with `spec`.
pub(super) fn launched(mut spec: CommandSpec) -> CommandSpec {
    if let Some(client) = CLIENT.get() {
        assert!(matches!(spec.program.as_str(), "sshpass" | "ssh"));
        spec.program = match client {
            // A file cannot also be the directory holding this executable.
            Client::Missing => std::env::current_exe()
                .unwrap()
                .join("sshpass.exe")
                .display()
                .to_string(),
            Client::Working => "cmd.exe".into(),
        };
        spec.args = ["/d", "/k"].map(String::from).to_vec();
        if spec.tmux_input.is_some() {
            return tmux_client(spec);
        }
    }
    if TMUX_CLIENTS.get() {
        tmux_client(spec)
    } else {
        spec
    }
}

fn tmux_client(spec: CommandSpec) -> CommandSpec {
    spec.with_tmux_input(TmuxInputRoute::new("fixture", false, |_, _| {
        Err(std::io::ErrorKind::Unsupported.into())
    }))
}

pub(super) struct Probes(Pending);

impl Probes {
    pub(super) fn install() -> Self {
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
        CLIENT.set(None);
        PROGRAM_ON_PATH.set(None);
        PROBES.with_borrow_mut(|slot| *slot = None);
        ASKED.with_borrow_mut(Vec::clear);
    }
}

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, &Probes)) {
    with_app_drawing(false, run);
}

fn with_app_drawing(
    draw: bool,
    run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, &Probes),
) {
    let root = std::env::temp_dir().join(format!("muxel-remote-reconnect-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _storage = muxel_store::test_support::set_root(root.clone());
    let probes = Probes::install();
    let mut cx = TestAppContext::single();
    if !draw {
        cx.skip_drawing();
    }
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    window
        .update(&mut cx, |app, _, _| {
            // While one of these is open, no pane is drawn or gets the keyboard.
            app.show_terms = false;
            app.show_workspace_selector = false;
        })
        .unwrap();
    let app = window.entity(&cx).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run(&mut cx, window, &probes)
    }));
    app.update(&mut cx, |app, cx| {
        for (_, session) in app.live_sessions(cx) {
            session.kill();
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
    let command = format!("/c exit {code}");
    run_until(cx, window, pane, &command, in_tmux, TerminalView::exited);
}

/// Run `cmd.exe` with `args` in `pane` until it is `there`.
pub(super) fn run_until(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    args: &str,
    in_tmux: bool,
    there: fn(&TerminalView) -> bool,
) {
    window
        .update(cx, |app, window, cx| {
            let (meta, _, size) = app
                .prepare_terminal_spawn(pane, window, cx)
                .unwrap()
                .ready_parts()
                .expect("non-Claude fixture must prepare synchronously");
            let args = format!("/d {args}");
            let args = args.split(' ').map(String::from).collect();
            let mut command = CommandSpec::program("cmd.exe", args);
            if in_tmux {
                command = tmux_client(command);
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
        let done = window
            .read_with(cx, |app, cx| there(app.terminals[&pane].read(cx)))
            .unwrap();
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "owned fixture did not get there");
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
                // Somebody can have detached it before.
                app.attaching.insert(iid);
                app.tick(window, cx);
                assert!(app.failed_launches[&iid].contains("no tmux on fixture"));
                assert!(!app.terminals.contains_key(&iid), "it takes what is typed");
                assert!(!app.reconnecting.contains_key(&iid));
                // The pane had a wish of its own, too, and a session on record.
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                let host = app.remote_host_for_instance(iid).unwrap();
                let instance = app.workspace.instance(iid).unwrap();
                assert!(
                    !app.starts_in_tmux(instance, &host),
                    "the switch does nothing"
                );
                assert!(!app.may_be_detached(iid, cx), "Restart attaches again");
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
        let mut started_after = |code: i32, started: bool| {
            window
                .update(cx, |app, _, _| {
                    let preset = AgentPreset::claude();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    *instance = Instance {
                        id: iid,
                        session_started: started,
                        worktree_path: Some("/home/fixture/gone".into()),
                        tmux_session: Some("fixture".into()),
                        tmux_socket: Some(crate::integrations::profile_tmux_socket()),
                        ..Instance::from_preset(instance.project_id, &preset)
                    };
                    app.presets.push(preset);
                    app.terminals.remove(&iid);
                    app.failed_launches.remove(&iid);
                    app.attaching.clear();
                })
                .unwrap();
            run_to_its_end(cx, window, iid, code, true);
            window
                .update(cx, |app, window, cx| {
                    assert!(app.workspace.instance(iid).unwrap().session_started);
                    app.tick(window, cx);
                    assert!(app.failed_launches.contains_key(&iid));
                    // Without a worktree, tmux may only be away for an upgrade.
                    let goes_back = code == PANE_WORKTREE_GONE_EXIT;
                    assert_eq!(app.may_be_detached(iid, cx), goes_back, "{code}");
                    app.workspace.instance(iid).unwrap().session_started
                })
                .unwrap()
        };
        for code in [PANE_NO_TMUX_EXIT, PANE_WORKTREE_GONE_EXIT] {
            assert!(
                !started_after(code, false),
                "Restart resumes one that isn't there: {code}"
            );
            assert!(started_after(code, true), "Restart starts over: {code}");
        }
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

/// A pane in tmux on a host with a loop's run, whose client ended with 0. A tick asks the
/// session's owner, who says whether it still `runs`.
fn asked_after_a_clean_end(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    runs: StillRuns,
    post_run: PostRunAction,
) -> Uuid {
    let iid = remote_pane_ended_with(cx, window, 0, true);
    window
        .update(cx, |app, _, cx| {
            let launch = LoopLaunch::Installed(app.terminals[&iid].read(cx).session().id);
            let run = LoopRun::new(Uuid::new_v4(), launch, post_run);
            app.track_loop_run(iid, run, cx);
        })
        .unwrap();
    ask_after(cx, window, iid, runs);
    iid
}

fn ask_after(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid, runs: StillRuns) {
    window
        .update(cx, |app, window, cx| {
            app.settings.close_on_exit = true;
            app.tick(window, cx);
            let open = app.workspace.instance(iid).is_some();
            assert!(open, "it closed without asking");
        })
        .unwrap();
    answer(cx, runs);
}

/// Say whether the one session that was asked about still `runs`.
pub(super) fn answer(cx: &mut TestAppContext, runs: StillRuns) {
    cx.run_until_parked();
    let asked = ASKED.with_borrow_mut(std::mem::take);
    assert_eq!(asked.len(), 1, "how often the session's owner was asked");
    asked[0].try_send(runs).unwrap();
    cx.run_until_parked();
}

/// tmux's client ends with 0 when its program does, and also when somebody detaches it to
/// leave the program running.
#[test]
fn a_detached_pane_stays_open() {
    for runs in [Ok(true), Err(anyhow::anyhow!("no answer"))] {
        with_app(|cx, window, _| {
            let iid = asked_after_a_clean_end(cx, window, runs, PostRunAction::Leave);
            window
                .update(cx, |app, window, cx| {
                    app.process_running_loops(cx);
                    assert!(app.running_loops.contains_key(&iid), "a second one starts");
                    app.tick(window, cx);
                    let pane = app.workspace.instance(iid);
                    let pane = pane.expect("closing the pane ends the session");
                    let state = app.control_state(pane, cx);
                    assert_eq!(state, Some(AgentState::Exited), "ctl waits for it");
                })
                .unwrap();
            assert!(ASKED.with_borrow(Vec::is_empty), "it's asked every second");
        });
    }
}

/// A session of that name is somebody else's by then, as when another machine has just
/// restarted the pane.
#[test]
fn a_pane_that_closes_by_itself_ends_no_session() {
    for in_tmux in [true, false] {
        with_app(|cx, window, _| {
            let iid = if in_tmux {
                asked_after_a_clean_end(cx, window, Ok(false), PostRunAction::Leave)
            } else {
                remote_pane_ended_with(cx, window, 0, false)
            };
            window
                .update(cx, |app, window, cx| {
                    app.settings.close_on_exit = true;
                    app.tick(window, cx);
                    assert!(app.workspace.instance(iid).is_none(), "it stays open");
                    // What a close asks the host to end, now or when it connects.
                    let pid = app.workspace.active_project.unwrap();
                    assert!(app.closed_sessions_of(pid).is_empty());
                })
                .unwrap();
        });
    }
}

/// The new client got through, and then the agent ended. A loop needn't wait for it either.
#[test]
fn a_pane_whose_session_ended_isnt_reconnecting() {
    for post_run in [PostRunAction::Leave, PostRunAction::Exit] {
        with_app(|cx, window, _| {
            let iid = asked_after_a_clean_end(cx, window, Ok(false), post_run);
            window
                .read_with(cx, |app, cx| {
                    assert!(!app.reconnecting.contains_key(&iid));
                    assert!(!app.may_be_detached(iid, cx));
                    assert!(!app.running_loops.contains_key(&iid), "{post_run:?}");
                })
                .unwrap();
        });
    }
}

/// `/background` ends Claude with 0, as quitting it does, but the conversation goes on, and
/// the pane is how to get back to it.
#[test]
fn a_pane_whose_claude_moved_its_conversation_to_the_background_stays_open() {
    let hour = Duration::from_secs(3600);
    for (moved_before, opens, popped_out, stays) in [
        (Some(Duration::ZERO), true, false, true),
        (Some(Duration::ZERO), true, true, true),
        // Claude doesn't list the new one any more, and it never had a message.
        (Some(Duration::ZERO), false, false, false),
        // Somebody went back to it here, and quit.
        (Some(hour), true, false, false),
        (None, true, false, false),
        (None, true, true, false),
    ] {
        with_app(|cx, window, _| {
            let data = muxel_store::data_dir().unwrap();
            let home = data.join("home");
            let _home = super::claude_test_home(Some(home.clone()));
            let iid = remote_pane_ended_with(cx, window, 0, false);
            if popped_out {
                pop_out(cx, window, iid);
            }
            let [old, next] = [(); 2].map(|_| Uuid::new_v4().to_string());
            let transcript = |id: &str, lines: &[serde_json::Value]| {
                let path = muxel_core::claude_session_path(&home, &data.join("project"), id);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
                std::fs::write(path, lines).unwrap();
            };
            let message = serde_json::json!({"type": "user", "sessionId": old});
            let line = moved_before.map(|before| {
                let at =
                    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now() - before);
                serde_json::json!({"type": "continued-in", "timestamp": at.to_rfc3339(),
                    "sessionId": old, "continuedInSessionId": next})
            });
            transcript(
                &old,
                &[Some(message), line]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
            );
            transcript(
                &next,
                &[serde_json::json!({"type": "ai-title", "sessionId": next})],
            );
            let job = home.join(".claude/jobs").join(&next[..8]);
            std::fs::create_dir_all(&job).unwrap();
            if opens {
                let state = serde_json::json!({"sessionId": next}).to_string();
                std::fs::write(job.join("state.json"), state).unwrap();
            }
            window
                .update(cx, |app, window, cx| {
                    app.settings.close_on_exit = true;
                    app.reconnecting.clear();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.program = Some("claude".into());
                    instance.session_id = Some(old.clone());
                    instance.use_tmux = false;
                    instance.tmux_session = None;
                    let pid = instance.project_id;
                    app.workspace.project_mut(pid).unwrap().remote = None;
                    app.tick(window, cx);
                    assert!(app.workspace.instance(iid).is_some(), "before it was read");
                })
                .unwrap();
            cx.run_until_parked();
            window
                .update(cx, |app, window, cx| {
                    app.tick(window, cx);
                    let open = app.workspace.instance(iid).is_some();
                    assert_eq!(open, stays, "moved {moved_before:?} ago, opens: {opens}");
                    let says_why = super::PopoutAppState::read(app, iid, cx).claude_advice;
                    assert_eq!(says_why.is_some(), stays, "popped out: {popped_out}");
                    if stays {
                        // Only the program is new.
                        app.redock_popout(iid, cx);
                        app.terminals.remove(&iid);
                        app.workspace.instance_mut(iid).unwrap().program = None;
                    }
                })
                .unwrap();
            if stays {
                run_to_its_end(cx, window, iid, 1, false);
                let says_why = window.read_with(cx, |app, _| app.claude_advice(iid));
                assert_eq!(says_why.unwrap(), None, "that one failed by itself");
            }
        });
    }
}

/// Claude couldn't open a conversation that it has in a background session, and the pane
/// has to say so. In tmux the client ends with 0 then, as when somebody quits Claude. Only
/// the early end tells them apart, however late the session's owner answers.
#[test]
fn a_pane_whose_background_conversation_didnt_open_stays() {
    for (in_tmux, code, seconds, stays) in [
        (false, 1, 60, true),
        (false, 0, 60, false),
        (true, 0, 0, true),
        (true, 0, 60, false),
    ] {
        with_app(|cx, window, _| {
            let iid = remote_pane_ended_with(cx, window, code, in_tmux);
            let started = |app: &mut MuxelApp, seconds| {
                let at = Instant::now() - Duration::from_secs(seconds);
                app.terminal_launches.insert(iid, (at, true));
            };
            window
                .update(cx, |app, _, _| {
                    started(app, seconds);
                    let launch = ClaudeBackgroundLaunch::after(None);
                    app.claude_background.insert(iid, launch);
                })
                .unwrap();
            if in_tmux {
                ask_after(cx, window, iid, Ok(false));
            }
            window
                .update(cx, |app, window, cx| {
                    app.settings.close_on_exit = true;
                    started(app, 60);
                    app.tick(window, cx);
                    let case = format!("tmux {in_tmux}, code {code}, after {seconds} s");
                    let open = app.workspace.instance(iid).is_some();
                    assert_eq!(open, stays, "whether it stays: {case}");
                    let launch = app.claude_background.get(&iid);
                    let advice = launch.and_then(|launch| launch.advice());
                    assert_eq!(advice.is_some(), stays, "whether it says why: {case}");
                })
                .unwrap();
        });
    }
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

/// The host's switch can be off by now. A start without tmux would put a second agent
/// beside the one that goes on in the session.
#[test]
fn a_pane_goes_back_to_its_session_with_tmux_turned_off_since() {
    let starts_in_tmux =
        |app: &mut MuxelApp, iid, window: &mut Window, cx: &mut Context<MuxelApp>| {
            app.terminal_launching.clear();
            let launch = app.prepare_terminal_spawn(iid, window, cx).unwrap();
            let (_, command, _) = launch.ready_parts().expect("its owner is on record");
            command.args.last().unwrap().contains("new-session")
        };
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.reconnecting.clear();
                app.workspace.instance_mut(iid).unwrap().use_tmux = false;
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                let launch = LoopLaunch::Installed(app.terminals[&iid].read(cx).session().id);
                let run = LoopRun::new(Uuid::new_v4(), launch, PostRunAction::Leave);
                app.track_loop_run(iid, run, cx);
                app.restart_agent(iid, window, cx);
                assert!(!app.terminals.contains_key(&iid), "a real ssh started");
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 1, "nothing attaches");
        window
            .update(cx, |app, window, cx| {
                let instance = app.workspace.instance_mut(iid).unwrap();
                instance.tmux_socket = Some(crate::integrations::profile_tmux_socket());
                assert!(starts_in_tmux(app, iid, window, cx), "after a detach");
                assert_eq!(app.tmux_sessions(cx).len(), 1, "Quit doesn't know it");
                app.attaching.clear();
                assert!(
                    starts_in_tmux(app, iid, window, cx),
                    "a loop's agent may be at it"
                );
                app.running_loops.clear();
                assert!(!starts_in_tmux(app, iid, window, cx), "the switch is off");
                app.reconnecting.insert(iid, 1);
                assert!(
                    starts_in_tmux(app, iid, window, cx),
                    "after a lost connection"
                );
                app.terminal_launching.clear();
            })
            .unwrap();
        let there = TerminalView::has_visible_content;
        run_until(cx, window, iid, "/k echo attached", true, there);
        window
            .update(cx, |app, _, cx| {
                assert_eq!(app.tmux_sessions(cx).len(), 1, "Quit can't end its session");
                app.session_left.insert(iid, SessionLeft::Ended);
                assert!(
                    app.tmux_sessions(cx).is_empty(),
                    "it can be somebody else's"
                );
            })
            .unwrap();
    });
}

/// Restart ends a pane's session before it starts a new one.
#[test]
fn restart_attaches_a_detached_pane_again() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        let ends_the_session = |cx: &mut TestAppContext| {
            window
                .update(cx, |app, window, cx| {
                    app.tick(window, cx);
                    app.restart_agent(iid, window, cx);
                    assert!(!app.terminals.contains_key(&iid), "a real ssh started");
                    app.terminal_restarts.contains(iid)
                })
                .unwrap()
        };
        // With the session's owner on record, a launch asks nobody and starts its program.
        let set_owner = |cx: &mut TestAppContext, known: bool| {
            window
                .update(cx, |app, _, _| {
                    app.terminal_launching.clear();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.tmux_socket = known.then(crate::integrations::profile_tmux_socket);
                })
                .unwrap();
        };
        assert!(!ends_the_session(cx));
        cx.run_until_parked();
        assert_eq!(probes.count(), 1, "nothing attaches");
        probes.fail(0, "no answer");
        cx.run_until_parked();
        assert!(!ends_the_session(cx), "the host didn't answer");
        set_owner(cx, true);
        run_to_its_end(cx, window, iid, 255, true);
        set_owner(cx, false);
        assert!(!ends_the_session(cx), "ssh came up, and then failed");

        // A client that is there, first for a moment and then for a while.
        set_owner(cx, true);
        let there = TerminalView::has_visible_content;
        run_until(cx, window, iid, "/k echo attached", true, there);
        window
            .update(cx, |app, window, cx| {
                for (secs, detached) in [(0, true), (5, false)] {
                    let launch = app.terminal_launches.get_mut(&iid).unwrap();
                    launch.0 = Instant::now() - Duration::from_secs(secs);
                    app.tick(window, cx);
                    assert_eq!(app.may_be_detached(iid, cx), detached, "after {secs} s");
                }
            })
            .unwrap();
    });
}

/// The spoken wake command brings back every pane whose program has ended.
#[test]
fn waking_a_detached_pane_goes_back_to_its_session() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.reconnecting.clear();
                app.workspace.instance_mut(iid).unwrap().use_tmux = false;
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                assert!(app.ensure_instance_running(iid, window, cx));
                assert!(!app.terminals.contains_key(&iid), "a second agent started");
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 1, "nothing attaches");
    });
}

/// Connecting its project attaches the pane as well.
#[test]
fn a_detached_pane_waits_for_its_project_to_connect() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.remote_connecting
                    .insert(app.workspace.active_project.unwrap());
                app.restart_agent(iid, window, cx);
                assert!(!app.terminals.contains_key(&iid), "the old client stays");
                assert!(app.may_be_detached(iid, cx));
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 0, "it didn't wait for its project");
    });
}

/// A pane kept in tmux on a host, whose client has just ended with `code`.
fn exited_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, code: i32) -> Uuid {
    ended(cx, window, code, true)
}

/// A pane without tmux on this machine, whose program has just ended with `code`.
fn exited_local_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, code: i32) -> Uuid {
    let pane = ended(cx, window, code, false);
    local(cx, window, pane);
    pane
}

fn ended(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    code: i32,
    in_tmux: bool,
) -> Uuid {
    let pane = remote_pane_ended_with(cx, window, code, in_tmux);
    window
        .update(cx, |app, _, _| app.reconnecting.remove(&pane))
        .unwrap();
    pane
}

fn wait_until(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    what: &str,
    done: impl Fn(&MuxelApp, &App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // Output coalescing may be waiting on GPUI's virtual paint timer even
        // though the real child has already exited.
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        if window.read_with(cx, |app, cx| done(app, cx)).unwrap() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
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

fn tick(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    window
        .update(cx, |app, window, cx| app.tick(window, cx))
        .unwrap();
    cx.run_until_parked();
}

fn pop_out(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    window
        .update(cx, |app, window, cx| app.pop_out_instance(iid, window, cx))
        .unwrap();
    cx.run_until_parked();
}

#[test]
fn a_popout_shows_reconnecting_on_its_first_draw() {
    with_app_drawing(true, |cx, window, _| {
        let iid = remote_pane_ended_with(cx, window, 37, true);
        pop_out(cx, window, iid);
        let popout = window
            .read_with(cx, |app, _| app.popouts[&iid].window)
            .unwrap();
        assert!(draws(cx, popout, "waiting-for-host"));
        super::POPOUT_TEST_RENDERS.with(|counts| {
            assert_eq!(counts.borrow()[&iid], 1, "the first draw needed correcting")
        });
    });
}

/// The launch pane `iid` is waiting for ends with `program`, in the main window
/// as an owner probe's does.
fn land(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    iid: Uuid,
    program: anyhow::Result<&str>,
) {
    land_client(cx, window, iid, program, false);
}

/// [`land`], for a program that counts as a tmux client with `in_tmux`.
fn land_client(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    iid: Uuid,
    program: anyhow::Result<&str>,
    in_tmux: bool,
) {
    window
        .update(cx, |app, window, cx| {
            let meta = TerminalSpawnMeta {
                instance_id: iid,
                token: app.terminal_launching[&iid].token,
                program: "cmd.exe".into(),
                cwd: String::new(),
                was_resume: false,
                task_launch_hash: None,
                started: Instant::now(),
            };
            let result = program.and_then(|program| {
                let args = ["/d", "/q", "/c", program].map(str::to_string).into();
                let mut command = CommandSpec::program("cmd.exe", args);
                if in_tmux {
                    command = tmux_client(command);
                }
                TerminalLaunch::spawn_for_instance(command, (80, 24), iid)
            });
            app.finish_terminal_spawn(meta, result, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// Pane `iid`'s client has drawn something, and has stayed up long enough to count as
/// reconnected.
fn settle(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    wait_until(cx, window, "the new client to draw", |app, cx| {
        let view = app.terminal_view(iid).unwrap().read(cx);
        view.has_visible_content()
    });
    window
        .update(cx, |app, _, _| {
            let since = Instant::now() - Duration::from_secs(5);
            app.terminal_launches.insert(iid, (since, false));
        })
        .unwrap();
    tick(cx, window);
}

fn session(app: &MuxelApp, iid: Uuid, cx: &App) -> Arc<TerminalSession> {
    let view = app.terminal_view(iid).unwrap().read(cx);
    view.session().clone()
}

/// Whether the next launch of pane `iid` has the host look it up in the shared layout.
fn asks_the_layout(app: &mut MuxelApp, iid: Uuid) -> bool {
    let (command, _) = app.command_for(iid, None).unwrap();
    let asks = |arg: &String| arg.contains("/.muxel/workspace.json");
    command.args.iter().any(asks)
}

/// How many entries of the feed say `text`.
fn told(app: &MuxelApp, text: &str) -> usize {
    let feed = app.notifications.iter();
    feed.filter(|entry| entry.title.contains(text)).count()
}

/// Runs its program here, so there is no connection to lose.
fn local(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    window
        .update(cx, |app, _, _| {
            let instance = app.workspace.instance_mut(iid).unwrap();
            instance.use_tmux = false;
            instance.tmux_session = None;
            let pid = instance.project_id;
            app.workspace.project_mut(pid).unwrap().remote = None;
        })
        .unwrap();
}

#[test]
fn a_program_that_ends_is_dealt_with_in_whichever_window_its_pane_is() {
    for popped_out in [false, true] {
        // Its connection dropped.
        with_app(|cx, window, probes| {
            let iid = exited_pane(cx, window, 37);
            if popped_out {
                pop_out(cx, window, iid);
            }
            tick(cx, window);
            assert_eq!(probes.count(), 1, "popped out: {popped_out}");
            window
                .update(cx, |app, _, _| {
                    assert!(app.reconnecting.contains_key(&iid));
                    assert_eq!(told(app, "reconnecting 1 pane"), 1);
                })
                .unwrap();
        });
        // It crashed.
        with_app(|cx, window, _| {
            let iid = exited_local_pane(cx, window, 37);
            if popped_out {
                pop_out(cx, window, iid);
            }
            tick(cx, window);
            tick(cx, window);
            window
                .read_with(cx, |app, _| {
                    let crashes = told(app, "process exited unexpectedly");
                    assert_eq!(crashes, 1, "popped out: {popped_out}");
                    assert!(app.terminal_view(iid).is_some());
                })
                .unwrap();
        });
        // It was done.
        with_app(|cx, window, _| {
            let iid = exited_local_pane(cx, window, 0);
            if popped_out {
                pop_out(cx, window, iid);
            }
            window
                .update(cx, |app, _, _| app.settings.close_on_exit = true)
                .unwrap();
            tick(cx, window);
            window
                .read_with(cx, |app, _| {
                    let gone = app.workspace.instance(iid).is_none();
                    assert!(gone, "popped out: {popped_out}");
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 1);
        });
    }
    // tmux's client ends with 0 too when somebody detaches it. Only its session's owner
    // knows which it was.
    for runs in [true, false] {
        with_app(|cx, window, _| {
            let iid = exited_pane(cx, window, 0);
            pop_out(cx, window, iid);
            window
                .update(cx, |app, _, _| app.settings.close_on_exit = true)
                .unwrap();
            tick(cx, window);
            let asked = ASKED.with_borrow_mut(std::mem::take);
            assert_eq!(asked.len(), 1);
            asked[0].try_send(Ok(runs)).unwrap();
            cx.run_until_parked();
            tick(cx, window);
            window
                .read_with(cx, |app, _| {
                    assert_eq!(app.popouts.contains_key(&iid), runs, "it runs: {runs}");
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 1 + usize::from(runs));
        });
    }
}

/// Whether muxel gives up the conversation of an agent that was just resumed for `words` on
/// its screen.
fn gives_it_up(program: &str, words: &str, popped_out: bool, ended: bool) -> bool {
    let mut given_up = false;
    with_app(|cx, window, _| {
        let iid = exited_local_pane(cx, window, 0);
        window
            .update(cx, |app, _, _| app.terminals.remove(&iid))
            .unwrap();
        let then = if ended { "/c" } else { "/k" };
        let args = format!("{then} echo {words}");
        run_until(cx, window, iid, &args, false, |view| {
            view.has_visible_content()
        });
        wait_until(cx, window, "the words", |app, cx| {
            let view = app.terminals[&iid].read(cx);
            view.recent_text(40).contains(words) && view.exited() == ended
        });
        if popped_out {
            pop_out(cx, window, iid);
        }
        window
            .update(cx, |app, _, _| {
                let instance = app.workspace.instance_mut(iid).unwrap();
                instance.program = Some(program.into());
                instance.session_id = Some("saved".into());
                app.terminal_launches.insert(iid, (Instant::now(), true));
            })
            .unwrap();
        tick(cx, window);
        given_up = window
            .read_with(cx, |app, _| {
                app.workspace.instance(iid).unwrap().session_id.as_deref() != Some("saved")
            })
            .unwrap();
    });
    given_up
}

/// The words can be in a draft, or in the conversation it draws again.
#[test]
fn a_running_agent_isnt_replaced_for_words_on_its_screen() {
    for (popped_out, ended) in [(false, false), (true, false), (false, true), (true, true)] {
        let given_up = gives_it_up("no-such-agent", "No conversation found", popped_out, ended);
        assert_eq!(given_up, ended, "popped out: {popped_out}, ended: {ended}");
    }
}

/// Codex names the pane's own conversation, and can end just after muxel's last look at it. In
/// its own window a draft can have the same words.
#[test]
fn a_running_codex_is_replaced_for_its_own_message_only_when_docked() {
    let words = "No saved session found with ID saved";
    for (popped_out, ended, expected) in [
        (false, false, true),
        (true, false, false),
        (true, true, true),
    ] {
        let given_up = gives_it_up("no-such-folder/codex", words, popped_out, ended);
        assert_eq!(
            given_up, expected,
            "popped out: {popped_out}, ended: {ended}"
        );
    }
}

/// A project's restore lists its panes first and starts them later.
#[test]
fn a_restore_leaves_a_pane_alone_that_was_popped_out_meanwhile() {
    with_app(|cx, window, _| {
        let running = exited_pane(cx, window, 37);
        tick(cx, window);
        land(cx, window, running, Ok("echo there& more"));
        settle(cx, window, running);
        local(cx, window, running);
        let (last, before) = window
            .update(cx, |app, _, cx| {
                let pid = app.workspace.instance(running).unwrap().project_id;
                let mut last = Instance::shell(pid);
                last.program = Some("cmd.exe".into());
                last.args = ["/d", "/q", "/c", "more"].map(str::to_string).into();
                let iid = last.id;
                app.workspace.add_instance(last);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                assert!(add_tab(layout, running, iid));
                app.spawn_project_terminals_deferred(pid, cx);
                (iid, session(app, running, cx))
            })
            .unwrap();
        pop_out(cx, window, running);
        wait_until(
            cx,
            window,
            "the restore to reach the last pane",
            |app, _| app.terminals.contains_key(&last),
        );
        window
            .read_with(cx, |app, cx| {
                assert!(!app.terminal_launching.contains_key(&running));
                assert!(Arc::ptr_eq(&before, &session(app, running, cx)));
                assert!(!app.terminal_view(running).unwrap().read(cx).exited());
            })
            .unwrap();
    });
}

/// A launch can take longer than a tick, which then still sees the old program.
#[test]
fn a_crash_after_a_slow_launch_is_reported() {
    with_app(|cx, window, _| {
        let iid = exited_pane(cx, window, 37);
        tick(cx, window);
        tick(cx, window);
        local(cx, window, iid);
        land(cx, window, iid, Ok("exit 5"));
        wait_until(cx, window, "the new program to exit", |app, cx| {
            app.terminals[&iid].read(cx).exit_code() == Some(5)
        });
        window
            .update(cx, |app, _, _| app.reconnecting.clear())
            .unwrap();
        tick(cx, window);
        window
            .read_with(cx, |app, _| {
                assert_eq!(told(app, "process exited unexpectedly"), 1);
            })
            .unwrap();
    });
}

#[test]
fn a_pane_popped_out_while_reconnecting_comes_back_in_its_window() {
    with_app(|cx, window, probes| {
        let [iid, other] = [0; 2].map(|_| exited_pane(cx, window, 37));
        window
            .update(cx, |app, _, _| {
                let host = app.remotes[0].id;
                let pid = app.workspace.instance(other).unwrap().project_id;
                let remote = &mut app.workspace.project_mut(pid).unwrap().remote;
                remote.as_mut().unwrap().host_id = host;
            })
            .unwrap();
        tick(cx, window);
        assert_eq!(probes.count(), 2);
        pop_out(cx, window, iid);
        land(cx, window, other, Ok("echo there& more"));
        settle(cx, window, other);
        window
            .read_with(cx, |app, _| {
                assert_eq!(told(app, "1 of 2 panes back"), 1);
                assert_eq!(told(app, "reconnected"), 0);
            })
            .unwrap();

        land(cx, window, iid, Ok("echo there& more"));
        window
            .update(cx, |app, window, cx| {
                assert!(!app.terminals.contains_key(&iid), "not docked beside it");
                let live = session(app, iid, cx);
                assert!(!app.terminal_view(iid).unwrap().read(cx).exited());
                assert!(!app.ensure_instance_running(iid, window, cx));
                assert!(Arc::ptr_eq(&live, &session(app, iid, cx)));
                // A host without tmux has no window to resize, so this stops
                // short of asking it.
                app.remotes[0].os = RemoteOs::Windows;
                live.write_user_input(b" ");
            })
            .unwrap();
        settle(cx, window, iid);
        window
            .read_with(cx, |app, _| {
                assert_eq!(told(app, "reconnected"), 1);
                assert!(app.size_claimed.contains(&iid));
            })
            .unwrap();
    });
}

#[test]
fn a_pane_docked_while_reconnecting_comes_back_docked() {
    with_app(|cx, window, probes| {
        let iid = exited_pane(cx, window, 37);
        pop_out(cx, window, iid);
        tick(cx, window);
        assert_eq!(probes.count(), 1);
        window
            .update(cx, |app, _, cx| app.redock_for_restart(iid, cx))
            .unwrap();
        cx.run_until_parked();
        land(cx, window, iid, Ok("more"));
        window
            .read_with(cx, |app, cx| {
                assert!(app.popouts.is_empty());
                assert!(!app.terminals[&iid].read(cx).exited());
            })
            .unwrap();
    });
}

#[test]
fn a_pane_that_comes_back_has_the_keyboard_only_if_it_had_it() {
    for had_it in [true, false] {
        with_app_drawing(true, |cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            pop_out(cx, window, iid);
            let own = window
                .read_with(cx, |app, _| app.popouts[&iid].window)
                .unwrap();
            if !had_it {
                own.update(cx, |_, window, cx| window.blur(cx)).unwrap();
            }
            tick(cx, window);
            land(cx, window, iid, Ok("more"));
            cx.simulate_input(own.into(), "a");
            let typed = window
                .read_with(cx, |app, cx| session(app, iid, cx).last_user_input())
                .unwrap();
            assert_eq!(typed.is_some(), had_it);
        });
    }
}

#[test]
fn a_popped_out_pane_that_cannot_start_docks_with_its_error() {
    with_app(|cx, window, probes| {
        let iid = exited_pane(cx, window, 37);
        pop_out(cx, window, iid);
        tick(cx, window);
        land(cx, window, iid, Err(anyhow::anyhow!("no terminal left")));
        assert_eq!(cx.windows().len(), 1);
        tick(cx, window);
        assert_eq!(probes.count(), 1, "it waits for Restart");
        window
            .read_with(cx, |app, _| {
                assert!(app.failed_launches[&iid].starts_with("no terminal left"));
                let pid = app.workspace.instance(iid).unwrap().project_id;
                let layout = &app.workspace.project(pid).unwrap().layout;
                assert!(layout.as_ref().unwrap().find_path(iid).is_some());
            })
            .unwrap();
    });
}

/// Nothing ran there, and trying again finds the same.
#[test]
fn a_popped_out_pane_that_its_host_refuses_docks_with_its_error() {
    for (code, error) in [
        (PANE_NO_TMUX_EXIT, "no tmux"),
        (PANE_WORKTREE_GONE_EXIT, "/home/fixture/gone"),
    ] {
        with_app(|cx, window, probes| {
            let iid = exited_pane(cx, window, code);
            window
                .update(cx, |app, _, _| {
                    let pane = app.workspace.instance_mut(iid).unwrap();
                    pane.worktree_path = Some("/home/fixture/gone".into());
                })
                .unwrap();
            pop_out(cx, window, iid);
            tick(cx, window);
            assert_eq!(cx.windows().len(), 1);
            assert_eq!(probes.count(), 0, "it's tried again");
            window
                .read_with(cx, |app, _| {
                    assert!(app.failed_launches[&iid].contains(error));
                    assert!(!app.reconnecting.contains_key(&iid));
                })
                .unwrap();
        });
    }
}

/// Popping it out took it out of the shared layout, where a host looks for a pane before
/// it starts its session again. While ssh still asks for a passphrase, another computer
/// can have closed it, and muxel doesn't know that yet.
#[test]
fn a_pane_popped_out_while_connected_is_not_looked_up_in_the_layout() {
    for connected in [true, false] {
        with_app(|cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            tick(cx, window);
            land_client(cx, window, iid, Ok("echo Passphrase:& more"), true);
            settle(cx, window, iid);
            if connected {
                // As tmux does when it attaches. Fed in here, because an older Windows
                // console wouldn't pass it on.
                window
                    .read_with(cx, |app, cx| {
                        session(app, iid, cx).process_probe_output(b"\x1b[?1049h");
                    })
                    .unwrap();
            }
            pop_out(cx, window, iid);
            window
                .update(cx, |app, _, cx| {
                    assert!(!app.reconnecting.contains_key(&iid));
                    session(app, iid, cx).kill();
                })
                .unwrap();
            wait_until(cx, window, "the connection to drop", |app, cx| {
                app.terminal_view(iid).unwrap().read(cx).exited()
            });
            window
                .update(cx, |app, _, _| {
                    let long_ago = Instant::now() - Duration::from_secs(120);
                    app.terminal_launches.insert(iid, (long_ago, false));
                })
                .unwrap();
            tick(cx, window);
            window
                .update(cx, |app, _, _| {
                    assert!(app.reconnecting.contains_key(&iid));
                    assert_eq!(asks_the_layout(app, iid), !connected);
                })
                .unwrap();
        });
    }
}

/// Another computer can have closed it since the connection dropped. When the session is
/// gone, the host looks that up in the shared layout and refuses to start it again. That
/// can take ssh longer than muxel needs to count it as reconnected.
#[test]
fn a_pane_popped_out_after_its_connection_dropped_stays_closed() {
    for counted_as_back in [false, true] {
        with_app(|cx, window, probes| {
            let iid = exited_pane(cx, window, 37);
            tick(cx, window);
            pop_out(cx, window, iid);
            window
                .update(cx, |app, _, _| {
                    assert!(asks_the_layout(app, iid), "it's started again");
                })
                .unwrap();
            land_client(cx, window, iid, Ok("exit 75"), true);
            wait_until(cx, window, "the host's refusal", |app, cx| {
                let view = app.terminal_view(iid).unwrap().read(cx);
                view.exit_code() == Some(PANE_UNLISTED_EXIT)
            });
            for docked in [false, true] {
                window
                    .update(cx, |app, _, cx| {
                        if docked {
                            app.redock_for_restart(iid, cx);
                        } else if counted_as_back {
                            app.reconnecting.remove(&iid);
                        }
                        let long_ago = Instant::now() - Duration::from_secs(120);
                        app.terminal_launches.insert(iid, (long_ago, false));
                    })
                    .unwrap();
                cx.run_until_parked();
                tick(cx, window);
                window
                    .read_with(cx, |app, _| {
                        assert!(!app.reconnecting.contains_key(&iid), "docked: {docked}");
                        assert_eq!(told(app, "the tmux session is gone"), 1);
                    })
                    .unwrap();
                assert_eq!(probes.count(), 1, "it's tried again, docked: {docked}");
            }
        });
    }
}

/// They go to the active pane when you stop. With this one closed, that would be another
/// agent.
#[test]
fn a_popped_out_pane_closes_after_the_words_you_dictate_for_it() {
    with_app(|cx, window, _| {
        let iid = exited_local_pane(cx, window, 0);
        window
            .update(cx, |app, _, _| {
                let pid = app.workspace.instance(iid).unwrap().project_id;
                let other = Instance::shell(pid);
                let beside = other.id;
                app.workspace.add_instance(other);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                assert!(add_tab(layout, iid, beside));
                app.active_instance = Some(iid);
                app.settings.close_on_exit = true;
                app.stt_state = SttState::Recording;
            })
            .unwrap();
        pop_out(cx, window, iid);
        tick(cx, window);
        window
            .update(cx, |app, _, _| {
                assert!(app.workspace.instance(iid).is_some(), "it closed");
                assert_eq!(app.active_instance, Some(iid));
                app.stt_state = SttState::Idle;
            })
            .unwrap();
        tick(cx, window);
        window
            .read_with(cx, |app, _| {
                assert!(app.workspace.instance(iid).is_none(), "it stays open");
            })
            .unwrap();
    });
}

/// Another computer has written `layout`. It's read while project `pid` is open, or
/// `at_connect`.
fn take_over(
    app: &mut MuxelApp,
    pid: Uuid,
    layout: RemoteLayout,
    at_connect: bool,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    if at_connect {
        let local = app.sync_capture(pid, 1).unwrap();
        app.pull_remote_layout(pid, local, layout, window, cx);
    } else {
        app.adopt_peer_layout(pid, layout, window, cx);
    }
}

/// Project `pid`'s layout as another computer has it: first with `iid` docked, then without.
fn docked_then_gone(app: &MuxelApp, pid: Uuid, iid: Uuid) -> [RemoteLayout; 2] {
    let docked = app.sync_capture(pid, 2).unwrap();
    let mut gone = docked.clone();
    assert!(remove(&mut gone.layout, iid));
    gone.instances.retain(|pane| pane.id != iid);
    gone.updated_at = 3;
    [docked, gone]
}

/// It was docked when the other computer last read the layout, so the one that computer
/// writes still has it. Taken out here, it would be closed there with the next push.
#[test]
fn a_layout_from_another_computer_keeps_a_popped_out_panes_place() {
    for at_connect in [false, true] {
        with_app_drawing(true, |cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            let (pid, remote) = window
                .update(cx, |app, _, _| {
                    let first = app.workspace.instance(iid).unwrap().clone();
                    let pid = first.project_id;
                    let other = Instance {
                        id: Uuid::new_v4(),
                        tmux_session: Some("beside".into()),
                        ..first
                    };
                    let beside = other.id;
                    app.workspace.add_instance(other);
                    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                    assert!(add_tab(layout, iid, beside));
                    (pid, app.sync_capture(pid, 2).unwrap())
                })
                .unwrap();
            pop_out(cx, window, iid);
            window
                .update(cx, |app, window, cx| {
                    let written = remote.clone();
                    take_over(app, pid, remote, at_connect, window, cx);
                    let shared = app.sync_capture(pid, 2).unwrap();
                    assert_eq!(shared.layout, written.layout, "at connect: {at_connect}");
                    let entries = [shared, written].map(|layout| {
                        let entries = layout.instances.iter();
                        entries.map(|entry| entry.id).collect::<Vec<_>>()
                    });
                    assert_eq!(entries[0], entries[1], "at connect: {at_connect}");
                    app.active_instance = Some(iid);
                    cx.notify();
                })
                .unwrap();
            assert!(draws(cx, window, "in-own-window"), "it says it's starting");

            window
                .update(cx, |app, _, cx| app.redock_for_restart(iid, cx))
                .unwrap();
            cx.run_until_parked();
            assert!(!draws(cx, window, "in-own-window"));
            window
                .read_with(cx, |app, _| {
                    let docked = app.workspace.project(pid).unwrap().instances();
                    let places = docked.iter().filter(|docked| **docked == iid).count();
                    assert_eq!(places, 1, "at connect: {at_connect}");
                })
                .unwrap();
        });
    }
}

/// The other computer still had it docked, and then closes it or pops it out there.
#[test]
fn a_popped_out_pane_goes_on_when_its_docked_place_goes() {
    for at_connect in [false, true] {
        with_app_drawing(true, |cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            let (pid, [docked, gone]) = window
                .update(cx, |app, _, _| {
                    let first = app.workspace.instance(iid).unwrap().clone();
                    let pid = first.project_id;
                    // It waits for Run again, so it's not what the project would connect for.
                    let other = Instance {
                        id: Uuid::new_v4(),
                        literal_argv: true,
                        ..first
                    };
                    let beside = other.id;
                    app.workspace.add_instance(other);
                    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                    assert!(add_tab(layout, iid, beside));
                    (pid, docked_then_gone(app, pid, iid))
                })
                .unwrap();
            pop_out(cx, window, iid);
            window
                .update(cx, |app, window, cx| {
                    app.workspace.instance_mut(iid).unwrap().grid = Some((101, 31));
                    take_over(app, pid, docked, at_connect, window, cx);
                    let entries = app.workspace.instances.iter();
                    let entries: Vec<_> = entries.filter(|pane| pane.id == iid).collect();
                    assert_eq!(entries.len(), 1, "at connect: {at_connect}");
                    assert_eq!(entries[0].grid, Some((101, 31)), "at connect: {at_connect}");

                    app.remote_synced.insert(pid);
                    app.ensure_project_terminals(pid, window, cx);
                    assert!(
                        !app.remote_connecting.contains(&pid),
                        "it connects for a terminal that is in its own window"
                    );

                    app.active_instance = Some(iid);
                    take_over(app, pid, gone, at_connect, window, cx);
                    assert!(app.popouts.contains_key(&iid));
                    assert!(
                        app.workspace.instance(iid).is_some(),
                        "its window is open and muxel doesn't know it, at connect: {at_connect}"
                    );
                    assert_ne!(app.active_instance, Some(iid), "keys go to a hidden pane");
                    app.redock_popout(iid, cx);
                })
                .unwrap();
            cx.run_until_parked();
            window
                .read_with(cx, |app, _| {
                    let docked = app.workspace.project(pid).unwrap().instances();
                    let places = docked.iter().filter(|docked| **docked == iid).count();
                    assert_eq!(places, 1, "at connect: {at_connect}");
                    assert!(app.terminals.contains_key(&iid));
                })
                .unwrap();
        });
    }
}

/// Without tmux each computer has a terminal of its own in the pane.
#[test]
fn a_shell_that_ends_in_its_own_window_leaves_the_one_on_another_computer_alone() {
    let mut written = None;
    with_app(|cx, window, _| {
        let iid = ended(cx, window, 0, false);
        let (pid, [docked, gone]) = window
            .update(cx, |app, _, _| {
                app.settings.close_on_exit = true;
                let instance = app.workspace.instance_mut(iid).unwrap();
                instance.use_tmux = false;
                instance.tmux_session = None;
                let pid = instance.project_id;
                (pid, docked_then_gone(app, pid, iid))
            })
            .unwrap();
        pop_out(cx, window, iid);
        window
            .update(cx, |app, window, cx| {
                take_over(app, pid, docked, false, window, cx);
            })
            .unwrap();
        tick(cx, window);
        window
            .update(cx, |app, window, cx| {
                written = Some((iid, app.sync_capture(pid, 4).unwrap()));
                take_over(app, pid, gone, false, window, cx);
            })
            .unwrap();
        tick(cx, window);
        window
            .read_with(cx, |app, _| {
                assert!(app.workspace.instance(iid).is_none(), "it stays open");
            })
            .unwrap();
    });

    // On the other computer, where somebody is typing in it.
    let (iid, written) = written.unwrap();
    with_app(|cx, window, _| {
        let own = exited_local_pane(cx, window, 0);
        let pid = window
            .update(cx, |app, _, _| {
                let mut instance = app.workspace.instance(own).unwrap().clone();
                let pid = instance.project_id;
                instance.id = iid;
                app.terminals.remove(&own);
                app.workspace.remove_instance_meta(own);
                app.workspace.add_instance(instance);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                pid
            })
            .unwrap();
        run_until(cx, window, iid, "/k", false, |view| {
            view.recent_text(40).contains('>')
        });
        window
            .update(cx, |app, _, cx| {
                let host_id = app.remotes.last().unwrap().id;
                app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
                    host_id,
                    remote_root: "/fixture".into(),
                });
                session(app, iid, cx).write_input(b"half a command");
            })
            .unwrap();
        wait_until(cx, window, "what is typed", |app, cx| {
            let view = app.terminals[&iid].read(cx);
            view.recent_text(40).contains("half a command")
        });
        window
            .update(cx, |app, window, cx| {
                let launch = session(app, iid, cx).id;
                take_over(app, pid, written, false, window, cx);
                let view = app.terminals.get(&iid).expect("its terminal is gone");
                assert!(!view.read(cx).exited());
                let session = session(app, iid, cx);
                assert_eq!(session.id, launch, "it's another one");
                session.write_input(b"!");
            })
            .unwrap();
        wait_until(cx, window, "the next key", |app, cx| {
            let view = app.terminals[&iid].read(cx);
            view.recent_text(40).contains("half a command!")
        });
    });
}

/// The same with unsaved text for a file on a host. It's still saved there.
#[test]
fn an_editor_in_its_own_window_goes_on_when_its_docked_place_goes() {
    for at_connect in [false, true] {
        remote_editor_tests::with_app(|cx, window| {
            let pid = remote_editor_tests::remote_project(cx, window);
            let (iid, [docked, gone]) = window
                .update(cx, |app, window, cx| {
                    let path = "/remote-project/notes.md";
                    let panes = [path, "/remote-project/main.rs"]
                        .map(|path| Instance::editor(pid, Some(path.into())));
                    let [iid, beside] = [panes[0].id, panes[1].id];
                    for pane in panes {
                        app.workspace.add_instance(pane);
                    }
                    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                    *layout = Some(PaneNode::leaf(iid));
                    assert!(add_tab(layout, iid, beside));
                    app.spawn_project_pane(iid, window, cx);
                    let text = Ok(Some("saved".into()));
                    app.apply_remote_editor_content(iid, path, text, window, cx);
                    let input = app.editors[&iid].read(cx).input_for_test().clone();
                    input.update(cx, |input, cx| {
                        input.replace_text_in_range(None, "typed, ", window, cx);
                    });
                    (iid, docked_then_gone(app, pid, iid))
                })
                .unwrap();
            pop_out(cx, window, iid);
            window
                .update(cx, |app, window, cx| {
                    take_over(app, pid, docked, at_connect, window, cx);
                    take_over(app, pid, gone, at_connect, window, cx);
                    app.notifications.clear();
                    app.save_editor(iid, window, cx);
                    // No host is set up here, so that's as far as it gets.
                    let said = app.notifications.iter().map(|note| &note.subtitle);
                    assert_eq!(
                        said.collect::<Vec<_>>(),
                        ["The remote host for this project is not configured."],
                        "at connect: {at_connect}"
                    );

                    app.redock_popout(iid, cx);
                    assert!(app.drain_editor_redocks(window, cx));
                    let docked = app.workspace.project(pid).unwrap().instances();
                    assert!(docked.contains(&iid), "at connect: {at_connect}");
                    assert_eq!(app.editors[&iid].read(cx).text(cx), "typed, saved");
                })
                .unwrap();
        });
    }
}

/// Nobody asked it to dock, so the tab you left there is still in front when you come
/// back.
#[test]
fn a_popped_out_pane_that_cannot_start_docks_behind_the_tab_in_front() {
    for in_front in [false, true] {
        with_app(|cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            let [tab, beside] = window
                .update(cx, |app, _, _| {
                    let pid = app.workspace.instance(iid).unwrap().project_id;
                    let added = [(); 2].map(|_| {
                        let instance = Instance::shell(pid);
                        let added = instance.id;
                        app.workspace.add_instance(instance);
                        added
                    });
                    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                    assert!(add_tab(layout, iid, added[0]));
                    assert!(split(layout, iid, SplitDirection::Horizontal, added[1]));
                    added
                })
                .unwrap();
            pop_out(cx, window, iid);
            let own: AnyWindowHandle = window
                .read_with(cx, |app, _| app.popouts[&iid].window.into())
                .unwrap();
            let front = if in_front { own } else { window.into() };
            cx.update_window(front, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
            tick(cx, window);
            land(cx, window, iid, Err(anyhow::anyhow!("no terminal left")));
            window
                .read_with(cx, |app, _| {
                    let pid = app.workspace.instance(iid).unwrap().project_id;
                    let layout = app.workspace.project(pid).unwrap().layout.as_ref();
                    let shown = layout.unwrap().shown_tabs(Some(beside), None);
                    let docked = if in_front { iid } else { tab };
                    assert_eq!(shown, [docked, beside], "in front: {in_front}");
                })
                .unwrap();
        });
    }
}

/// Nobody asked it to dock, so what is typed in another pane goes on there.
#[test]
fn a_popped_out_pane_that_cannot_start_takes_the_keyboard_only_from_its_own_window() {
    for in_front in [false, true] {
        with_app(|cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            let other = window
                .update(cx, |app, window, cx| {
                    let pid = app.workspace.instance(iid).unwrap().project_id;
                    let instance = Instance::shell(pid);
                    let other = instance.id;
                    app.workspace.add_instance(instance);
                    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                    assert!(split(layout, iid, SplitDirection::Horizontal, other));
                    let args = ["/d", "/q", "/c", "more"].map(str::to_string).into();
                    let command = CommandSpec::program("cmd.exe", args);
                    let launch = TerminalLaunch::spawn_for_instance(command, (80, 24), other);
                    let launch = launch.unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, other, Instant::now(), window, cx));
                    app.terminals.insert(other, view);
                    other
                })
                .unwrap();
            pop_out(cx, window, iid);
            let front: AnyWindowHandle = window
                .update(cx, |app, main, cx| {
                    app.focus_instance(other, main, cx);
                    if in_front {
                        app.popouts[&iid].window.into()
                    } else {
                        window.into()
                    }
                })
                .unwrap();
            cx.update_window(front, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
            tick(cx, window);
            land(cx, window, iid, Err(anyhow::anyhow!("no terminal left")));
            window
                .update(cx, |app, window, cx| {
                    assert!(app.failed_launches.contains_key(&iid));
                    let keyboard = app.terminals[&other].read(cx).focus_handle(cx);
                    assert_eq!(keyboard.is_focused(window), !in_front);
                    let typed_in = if in_front { iid } else { other };
                    assert_eq!(app.active_instance, Some(typed_in));
                })
                .unwrap();
        });
    }
}

const NOON: u64 = 12 * 60 * 60;
const NOON_TOD: u32 = 12 * 60 * 60;

fn host_without_client(app: &mut MuxelApp, tmux: bool) -> Uuid {
    CLIENT.set(Some(Client::Missing));
    app._loop_timer = gpui::Task::ready(());
    app._status_timer = gpui::Task::ready(());
    app.remote_branch_poll_inflight = true;
    app.notifications_enabled = false;
    let mut host = RemoteHost::new("fixture", "unused.invalid");
    host.auth = SshAuth::Password;
    host.default_use_tmux = tmux;
    app.session_passwords.insert(host.id, "fixture".into());
    let mut project = Project::new("On a host", "/srv/app");
    project.remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/app".into(),
    });
    app.remotes.push(host);
    let pid = app.workspace.add_project(project);
    app.workspace.active_project = Some(pid);
    app.current_workspace = Some(Uuid::new_v4());
    pid
}

fn start_five_minute_loop(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    tmux: bool,
) -> Uuid {
    let pid = window
        .update(cx, |app, window, cx| {
            let pid = host_without_client(app, tmux);
            let agent = AgentPreset::amp();
            let mut lp = muxel_core::Loop::new("Nightly", pid);
            lp.preset_id = Some(agent.id);
            lp.prompt = "echo submitted".into();
            lp.schedule = muxel_core::LoopSchedule::EveryMinutes { minutes: 5 };
            app.presets.push(agent);
            app.loops.push(lp);
            app.fire_loop(app.loops.len() - 1, NOON, window, cx);
            pid
        })
        .unwrap();
    cx.run_until_parked();
    pid
}

fn host_answers(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    probes: &Probes,
    index: usize,
) {
    let target = SessionTarget::new("fixture", Some(crate::integrations::profile_tmux_socket()));
    probes.0.lock().unwrap()[index]
        .take()
        .unwrap()
        .try_send(Ok(target))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        let launching = window
            .read_with(cx, |app, _| !app.terminal_launching.is_empty())
            .unwrap();
        if !launching {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "deferred host launch never landed"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FailedRoadScreen {
    panes: usize,
    layout_leaves: usize,
    terminals: usize,
    failed_launches: usize,
    armed_tasks: usize,
    error_notices: usize,
    started_notices: usize,
    dev_errors: usize,
}

fn capture_screen(app: &MuxelApp, pid: Uuid) -> FailedRoadScreen {
    let panes: Vec<_> = app
        .workspace
        .instances
        .iter()
        .filter(|i| i.project_id == pid)
        .collect();
    let layout_leaves = app
        .workspace
        .project(pid)
        .and_then(|p| p.layout.as_ref())
        .map_or(0, |l| l.collect_instances().len());
    let error_notices = app
        .notifications
        .iter()
        .filter(|n| matches!(n.kind, NotifKind::Error))
        .count();
    let started_notices = app
        .notifications
        .iter()
        .filter(|n| matches!(n.kind, NotifKind::Success))
        .count();
    FailedRoadScreen {
        panes: panes.len(),
        layout_leaves,
        terminals: app.terminals.len(),
        failed_launches: app.failed_launches.len(),
        armed_tasks: panes.iter().filter(|i| i.auto_submit).count(),
        error_notices,
        started_notices,
        dev_errors: app.dev_log.len(),
    }
}

fn tick_at(
    app: &mut MuxelApp,
    now_epoch: u64,
    now_tod: u32,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    app.process_running_loops(cx);
    app.tick_loops_at(now_epoch, now_tod, window, cx);
}

fn wait_for_submission_on(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    let session = window
        .read_with(cx, |app, cx| {
            app.terminals
                .get(&iid)
                .expect("expected live terminal for pane")
                .read(cx)
                .session()
                .clone()
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !session.has_submitted_turn() {
        assert!(
            Instant::now() < deadline,
            "the recovered loop never got its task"
        );
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_submission(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let iid = window
        .read_with(cx, |app, _| {
            assert_eq!(
                app.terminals.len(),
                1,
                "recovered run did not open its terminal"
            );
            *app.terminals.keys().next().unwrap()
        })
        .unwrap();
    wait_for_submission_on(cx, window, iid);
}

fn reload_saved_project(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pid: Uuid) {
    window
        .update(cx, |app, window, cx| {
            let path = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
            let saved = muxel_store::load_workspace_from(&path).unwrap();
            for view in app.terminals.values() {
                view.read(cx).session().kill();
            }
            app.terminals.clear();
            app.failed_launches.clear();
            app.running_loops.clear();
            app.terminal_launching.clear();
            app.terminal_launches.clear();
            app.workspace = saved;
            app.spawn_project_terminals_now(pid, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

#[test]
fn a_missing_ssh_client_never_opens_a_local_shell() {
    with_app_drawing(true, |cx, window, _| {
        let marker = std::env::temp_dir().join(format!("muxel-ssh-guard-{}.txt", Uuid::new_v4()));
        let _ = std::fs::remove_file(&marker);
        let iid = window
            .update(cx, |app, window, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                let pid = host_without_client(app, false);
                let instance = Instance::shell(pid);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                let (spec, _) = app.command_for(iid, None).unwrap();
                assert!(
                    !spec.allow_shell_fallback,
                    "a local shell could be attempted"
                );
                app.spawn_terminal(iid, window, cx);
                app.focus_instance(iid, window, cx);
                window.activate_window();
                iid
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_input(
            window.into(),
            &format!("echo ran > \"{}\"", marker.display()),
        );
        cx.simulate_keystrokes(window.into(), "enter");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(100));
        let ran = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert!(!ran, "typing reached a local shell");
        window
            .read_with(cx, |app, _| {
                assert!(
                    !app.terminals.contains_key(&iid),
                    "a local shell opened in the host's pane"
                );
                assert!(
                    app.failed_launches.get(&iid).is_some_and(|e| !e.is_empty()),
                    "the pane shows no launch error"
                );
            })
            .unwrap();
    });
}

fn failed_ssh_pane(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    tmux: bool,
) -> (Uuid, Uuid) {
    window
        .update(cx, |app, window, cx| {
            app.main_window = Some(window.window_handle());
            let pid = host_without_client(app, tmux);
            let mut pane = Instance::shell(pid);
            let iid = pane.id;
            // Another computer runs this pane in tmux. We know the session's
            // name and socket, so launching needs no owner lookup.
            pane.use_tmux = tmux;
            pane.tmux_session = Some("elsewhere".into());
            pane.tmux_socket = Some(crate::integrations::profile_tmux_socket());
            app.workspace.add_instance(pane);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            app.spawn_terminal(iid, window, cx);
            assert!(app.failed_launches.contains_key(&iid));
            assert!(app.terminal_view(iid).is_none());
            (pid, iid)
        })
        .unwrap()
}

#[test]
fn closing_a_failed_ssh_pane_never_queues_a_kill_on_the_host() {
    for undo in [false, true] {
        with_app(|cx, window, _| {
            let (pid, iid) = failed_ssh_pane(cx, window, false);
            window
                .update(cx, |app, window, cx| {
                    if undo {
                        let group = app.hold_closes(vec![(iid, false)], None, cx).unwrap();
                        CLIENT.set(Some(Client::Working));
                        app.undo_close(group, window, cx);
                        assert!(!app.is_closing(iid));
                        assert!(app.failed_launches.contains_key(&iid));
                    }
                    let pane = app.workspace.instance(iid).unwrap();
                    assert_eq!(pane.tmux_session.as_deref(), Some("elsewhere"));
                    assert!(app.failed_launches[&iid].contains(
                        "Closing this pane won't stop any agent already running on the host."
                    ));
                    app.hold_closes(vec![(iid, false)], None, cx).unwrap();
                    // The countdown's final close, after the shared layout check.
                    app.close_instance_inner(iid, "close (countdown)", cx);
                    assert!(app.workspace.instance(iid).is_none());
                    assert!(app.closed_sessions_of(pid).is_empty(), "kill queued");
                })
                .unwrap();
        });
    }
}

#[test]
fn closing_after_cancelling_the_restart_password_leaves_the_session_alone() {
    with_app(|cx, window, _| {
        let (pid, iid) = failed_ssh_pane(cx, window, true);
        window
            .update(cx, |app, window, cx| {
                let host = app.remote_host_for_instance(iid).unwrap();
                app.session_passwords.remove(&host.id);
                CLIENT.set(Some(Client::Working));
                app.restart_agent(iid, window, cx);
                assert!(app.password_prompt.is_some());
                app.close_password_prompt(window, cx);
                app.close_instance(iid, cx);
                assert!(app.workspace.instance(iid).is_none());
                assert!(app.closed_sessions_of(pid).is_empty(), "kill queued");
            })
            .unwrap();
    });
}

#[test]
fn closing_after_a_successful_ssh_restart_ends_the_tmux_session_once() {
    with_app(|cx, window, _| {
        let (pid, iid) = failed_ssh_pane(cx, window, true);
        CLIENT.set(Some(Client::Working));
        window
            .update(cx, |app, window, cx| app.restart_agent(iid, window, cx))
            .unwrap();
        wait_until(cx, window, "the new tmux client", |app, cx| {
            app.runs_in_tmux(iid, cx)
        });
        window
            .update(cx, |app, _, cx| {
                assert!(app.closed_sessions_of(pid).is_empty());
                app.close_instance(iid, cx);
                // Stop the queued close before it connects to the fixture host.
                app.current_workspace = None;
                let pending = app.closed_sessions_of(pid);
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].instance, iid);
                assert_eq!(pending[0].name, "elsewhere");
            })
            .unwrap();
    });
}

#[test]
fn a_host_loop_keeps_firing_when_ssh_client_fails_and_runs_when_it_returns() {
    for tmux in [false, true] {
        with_app(|cx, window, probes| {
            let pid = start_five_minute_loop(cx, window, tmux);
            if tmux {
                assert_eq!(probes.count(), 1);
                host_answers(cx, window, probes, 0);
            }
            window
                .update(cx, |app, window, cx| {
                    assert!(app.terminals.is_empty(), "a fallback shell opened");
                    assert_eq!(app.failed_launches.len(), 1);
                    let path =
                        muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                    let saved = muxel_store::load_workspace_from(&path).unwrap();
                    let pane = saved
                        .instances
                        .iter()
                        .find(|i| i.project_id == pid)
                        .unwrap();
                    assert!(
                        !pane.auto_submit,
                        "failed SSH spawn left auto_submit armed for reopen"
                    );
                    assert_eq!(
                        pane.system_prompt.as_deref(),
                        Some("echo submitted"),
                        "failed SSH spawn erased task text"
                    );
                    // 12:01 is not due yet.
                    tick_at(app, NOON + 60, NOON_TOD + 60, window, cx);
                    assert_eq!(
                        app.workspace
                            .instances
                            .iter()
                            .filter(|i| i.project_id == pid)
                            .count(),
                        1
                    );
                    // 12:05 fires again.
                    tick_at(app, NOON + 300, NOON_TOD + 300, window, cx);
                    assert_eq!(
                        app.workspace
                            .instances
                            .iter()
                            .filter(|i| i.project_id == pid)
                            .count(),
                        2,
                        "12:05 fire was skipped (tmux={tmux})"
                    );
                })
                .unwrap();
            if tmux {
                assert_eq!(probes.count(), 2);
                host_answers(cx, window, probes, 1);
            }
            window
                .update(cx, |app, window, cx| {
                    assert!(app.terminals.is_empty());
                    assert_eq!(app.failed_launches.len(), 2);
                    // Client returns before 12:10; the next fire runs on the host.
                    CLIENT.set(Some(Client::Working));
                    tick_at(app, NOON + 600, NOON_TOD + 600, window, cx);
                })
                .unwrap();
            if tmux {
                assert_eq!(probes.count(), 3);
                host_answers(cx, window, probes, 2);
            }
            wait_for_submission(cx, window);
        });
    }
}

#[test]
fn three_failed_ssh_fires_leave_the_same_screen_as_three_failed_lookups() {
    let run_failed_lookup_road = || {
        let mut screen = None;
        with_app(|cx, window, probes| {
            let pid = start_five_minute_loop(cx, window, true);
            for (step, offset) in [(0usize, 0u64), (1, 300), (2, 600)] {
                if step > 0 {
                    window
                        .update(cx, |app, window, cx| {
                            tick_at(app, NOON + offset, NOON_TOD + offset as u32, window, cx);
                        })
                        .unwrap();
                }
                assert_eq!(probes.count(), step + 1);
                probes.fail(step, "the host can't be reached");
                cx.run_until_parked();
            }
            screen = Some(
                window
                    .read_with(cx, |app, _| capture_screen(app, pid))
                    .unwrap(),
            );
            window
                .update(cx, |app, window, cx| {
                    CLIENT.set(Some(Client::Working));
                    tick_at(app, NOON + 900, NOON_TOD + 900, window, cx);
                })
                .unwrap();
            assert_eq!(probes.count(), 4);
            host_answers(cx, window, probes, 3);
            wait_for_submission(cx, window);
        });
        screen.unwrap()
    };

    let lookup_screen = run_failed_lookup_road();
    assert_eq!(
        lookup_screen,
        FailedRoadScreen {
            panes: 3,
            layout_leaves: 3,
            terminals: 0,
            failed_launches: 3,
            armed_tasks: 0,
            error_notices: 3,
            started_notices: 3,
            dev_errors: 3,
        }
    );

    let expected_ssh_screen = lookup_screen;

    for tmux in [false, true] {
        let mut ssh_screen = None;
        with_app(|cx, window, probes| {
            let pid = start_five_minute_loop(cx, window, tmux);
            for (step, offset) in [(0usize, 0u64), (1, 300), (2, 600)] {
                if step > 0 {
                    window
                        .update(cx, |app, window, cx| {
                            tick_at(app, NOON + offset, NOON_TOD + offset as u32, window, cx);
                        })
                        .unwrap();
                }
                if tmux {
                    assert_eq!(probes.count(), step + 1);
                    host_answers(cx, window, probes, step);
                }
            }
            ssh_screen = Some(
                window
                    .read_with(cx, |app, _| capture_screen(app, pid))
                    .unwrap(),
            );
            window
                .update(cx, |app, window, cx| {
                    CLIENT.set(Some(Client::Working));
                    tick_at(app, NOON + 900, NOON_TOD + 900, window, cx);
                })
                .unwrap();
            if tmux {
                assert_eq!(probes.count(), 4);
                host_answers(cx, window, probes, 3);
            }
            wait_for_submission(cx, window);
        });
        assert_eq!(
            ssh_screen.unwrap(),
            expected_ssh_screen,
            "SSH failure road differed from expected screen (tmux={tmux})"
        );
    }

    // Extend the three-fire non-tmux SSH failure through a real workspace
    // reload once the client is back: with the loop off, none of the three old
    // panes submits; with the loop on, only the next scheduled fire submits.
    for loop_enabled in [false, true] {
        with_app(|cx, window, _| {
            let pid = start_five_minute_loop(cx, window, false);
            for offset in [300u64, 600] {
                window
                    .update(cx, |app, window, cx| {
                        tick_at(app, NOON + offset, NOON_TOD + offset as u32, window, cx);
                    })
                    .unwrap();
            }
            let old_ids: Vec<Uuid> = window
                .update(cx, |app, _, _| {
                    app.loops[0].enabled = loop_enabled;
                    CLIENT.set(Some(Client::Working));
                    app.workspace
                        .instances
                        .iter()
                        .filter(|i| i.project_id == pid)
                        .map(|i| i.id)
                        .collect()
                })
                .unwrap();
            assert_eq!(old_ids.len(), 3);

            reload_saved_project(cx, window, pid);
            // Advance well past the startup pre-type + submit delays so any
            // still-armed restored pane would submit.
            for _ in 0..20 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            window
                .update(cx, |app, window, cx| {
                    assert_eq!(app.terminals.len(), 3);
                    for &iid in &old_ids {
                        assert!(
                            !app.terminals[&iid].read(cx).session().has_submitted_turn(),
                            "reloaded failed pane submitted old task (loop={loop_enabled})"
                        );
                        assert_eq!(
                            app.workspace
                                .instance(iid)
                                .and_then(|i| i.system_prompt.as_deref()),
                            Some("echo submitted")
                        );
                    }
                    tick_at(app, NOON + 900, NOON_TOD + 900, window, cx);
                })
                .unwrap();

            if loop_enabled {
                let fresh_id = window
                    .read_with(cx, |app, _| {
                        let ids: Vec<Uuid> = app
                            .workspace
                            .instances
                            .iter()
                            .filter(|i| i.project_id == pid && !old_ids.contains(&i.id))
                            .map(|i| i.id)
                            .collect();
                        assert_eq!(ids.len(), 1, "expected exactly one 12:15 fire");
                        ids[0]
                    })
                    .unwrap();
                wait_for_submission_on(cx, window, fresh_id);
                window
                    .read_with(cx, |app, cx| {
                        for &iid in &old_ids {
                            assert!(
                                !app.terminals[&iid].read(cx).session().has_submitted_turn(),
                                "old pane submitted while loop ran"
                            );
                        }
                    })
                    .unwrap();
            } else {
                for _ in 0..8 {
                    cx.executor().advance_clock(Duration::from_millis(250));
                    cx.run_until_parked();
                    std::thread::sleep(Duration::from_millis(10));
                }
                window
                    .read_with(cx, |app, cx| {
                        assert_eq!(app.terminals.len(), 3, "disabled loop opened a new pane");
                        for &iid in &old_ids {
                            assert!(
                                !app.terminals[&iid].read(cx).session().has_submitted_turn(),
                                "reloaded failed pane submitted with loop off"
                            );
                        }
                    })
                    .unwrap();
            }
        });
    }
}

#[test]
fn missing_sshpass_error_keeps_original_and_adds_hint() {
    with_app(|cx, window, _| {
        window
            .update(cx, |app, window, cx| {
                let pid = host_without_client(app, false);
                let instance = Instance::shell(pid);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                PROGRAM_ON_PATH.set(Some(false));
                let meta = TerminalSpawnMeta {
                    instance_id: iid,
                    token: 0,
                    program: "sshpass".into(),
                    cwd: String::new(),
                    was_resume: false,
                    task_launch_hash: None,
                    started: Instant::now(),
                };
                app.install_terminal_spawn(
                    meta,
                    Err(anyhow::anyhow!("permission denied")),
                    window,
                    cx,
                );
                let shown = &app.failed_launches[&iid];
                assert!(shown.contains("permission denied"), "{shown}");
                assert!(shown.contains("Password auth needs `sshpass`."), "{shown}");
                let notice = app.notifications.last().expect("error notice");
                assert!(notice.subtitle.contains("permission denied"));
                assert!(notice.subtitle.contains("Password auth needs `sshpass`."));
            })
            .unwrap();
    });
}

#[test]
fn missing_ssh_error_keeps_original_and_adds_hint() {
    with_app(|cx, window, _| {
        window
            .update(cx, |app, window, cx| {
                let pid = host_without_client(app, false);
                let instance = Instance::shell(pid);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                let make_meta = || TerminalSpawnMeta {
                    instance_id: iid,
                    token: 0,
                    program: "ssh".into(),
                    cwd: String::new(),
                    was_resume: false,
                    task_launch_hash: None,
                    started: Instant::now(),
                };
                PROGRAM_ON_PATH.set(Some(false));
                app.install_terminal_spawn(
                    make_meta(),
                    Err(anyhow::anyhow!("permission denied")),
                    window,
                    cx,
                );
                let shown = &app.failed_launches[&iid];
                assert!(shown.contains("permission denied"), "{shown}");
                assert!(
                    shown.contains("Install the OpenSSH client (`ssh`)."),
                    "{shown}"
                );

                // When `ssh` is on PATH, keep only the original error.
                PROGRAM_ON_PATH.set(Some(true));
                app.install_terminal_spawn(
                    make_meta(),
                    Err(anyhow::anyhow!("too many open files")),
                    window,
                    cx,
                );
                assert_eq!(app.failed_launches[&iid], "too many open files");
            })
            .unwrap();
    });
}
