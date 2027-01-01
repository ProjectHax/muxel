#![cfg(windows)]

use super::super::{
    LoopLaunch, LoopRun, MuxelApp, Quit, SessionLeft,
    auto_tests::{PROMPT, drawn, holding},
    pending_quit_tests::wait_for_enter,
    popout_lifecycle_tests::{in_order, with_app_drawing, with_app_drawing_in},
    register_actions,
    session_discovery::inject_codex_tmux_title_reader,
};
use gpui::{AppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use muxel_core::autopilot::WAITING_TICKS;
use muxel_core::control::{self as ctl, Command, Endpoint, ErrorCode, Request, Response};
use muxel_core::{Instance, PaneNode, PostRunAction, Project};
use muxel_terminal::{
    AgentStatus, CommandSpec, ControlInput, InputBox, LaunchBinding, TerminalLaunch,
    TerminalSession, TerminalView, TmuxInputRoute,
};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::process::ExitStatusExt as _;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn add_shell(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    add_terminal(
        cx,
        window,
        CommandSpec::program("cmd.exe", ["/D", "/Q", "/K"].map(String::from).to_vec()),
    )
}

pub(super) fn add_terminal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    spec: CommandSpec,
) -> (Uuid, Arc<TerminalSession>) {
    window
        .update(cx, |app, window, cx| {
            app._status_timer = gpui::Task::ready(());
            app._update_timer = gpui::Task::ready(());
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.current_workspace = Some(Uuid::new_v4());
            window.activate_window();
            let root = muxel_store::data_dir().unwrap().join("quit-control-send");
            std::fs::create_dir_all(&root).unwrap();
            let project = app.workspace.add_project(Project::new("control", root));
            app.workspace.active_project = Some(project);
            let mut instance = Instance::shell(project);
            instance.custom_name = Some("Input fixture".into());
            instance.program = Some(spec.program.clone());
            instance.args = spec.args.clone();
            let pane = instance.id;
            app.workspace.add_instance(instance);
            app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
            let session = view.read(cx).session().clone();
            app.terminals.insert(pane, view);
            app.settings.control_enabled = true;
            app.settings.control_allow_shells = true;
            (pane, session)
        })
        .unwrap()
}

/// Draw the window, in a test that draws, until the pane keeps its size. A new one has
/// to hold for 60 ms before the pane gets it.
fn settle_size(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, session: &TerminalSession) {
    let mut size = session.size();
    let mut kept = 0;
    while kept < 3 {
        window.update(cx, |_, window, _| window.refresh()).unwrap();
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(70));
        kept = if session.size() == size { kept + 1 } else { 0 };
        size = session.size();
    }
}

/// A Claude at its empty input box, which reads nothing. It draws the box only once, so
/// the pane has its final size first: Windows' console draws the rows again for a new
/// one, and an older version then leaves the cursor somewhere else.
fn add_idle_workflow_author(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    let rule = "─".repeat(40);
    let input_box = format!("{rule}\r\n❯ \r\n{rule}\r\n  ? for shortcuts\x1b[2;3H");
    let (spec, folder) = agent_that_writes("claude", "", &input_box);
    let (pane, session) = add_terminal(cx, window, spec);
    session.process_probe_output(b"\x1b]7501;state=idle\x07");
    settle_size(cx, window, &session);
    std::fs::write(folder.join("ask"), "").unwrap();
    poll_prompt(cx, window, pane, &session);
    session.clear_bell();
    cx.run_until_parked();
    // Keep the real PTY but supply the agent metadata the workflow host checks.
    window
        .update(cx, |app, _, cx| {
            let instance = app.workspace.instance_mut(pane).unwrap();
            instance.program = Some("claude".into());
            let state = app.control_state(app.workspace.instance(pane).unwrap(), cx);
            assert!(
                matches!(state, Some(ctl::AgentState::Idle | ctl::AgentState::Done)),
                "the workflow fixture did not report an idle prompt: {state:?}"
            );
        })
        .unwrap();
    (pane, session)
}

fn send_command(pane: Uuid) -> Command {
    Command::Send {
        agent: pane.to_string(),
        text: "echo submitted".into(),
        force: true,
        launch_id: None,
        session_id: None,
    }
}

fn send_request(client: &mut TcpStream, token: String, command: Command) {
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    serde_json::to_writer(
        &mut *client,
        &Request {
            version: ctl::request_version(&command),
            token,
            caller_instance_id: None,
            task_launch_token: None,
            command,
        },
    )
    .unwrap();
    client.write_all(b"\n").unwrap();
}

/// Runs the app until `done`. A wait that runs out is reported at its caller's line.
#[track_caller]
pub(super) fn poll_app(cx: &mut TestAppContext, mut done: impl FnMut(&TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "this wait ran out after 15 seconds"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn reply(client: TcpStream) -> Response {
    let mut line = String::new();
    BufReader::new(client)
        .read_line(&mut line)
        .expect("muxel did not answer the control caller");
    serde_json::from_str(&line).expect("muxel returned no control reply")
}

pub(super) fn ask(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    command: Command,
) -> mpsc::Receiver<Response> {
    let (reply, response) = mpsc::channel();
    window
        .update(cx, |app, _, cx| {
            app.answer_control(
                crate::control::Incoming {
                    dispatch_claimed: Default::default(),
                    command,
                    caller_instance_id: None,
                    task_launch_hash: None,
                    reply,
                    written: None,
                },
                cx,
            );
        })
        .unwrap();
    response
}

/// The reply, once the pane has caught up with its output and the app has answered.
#[track_caller]
pub(super) fn answered(cx: &mut TestAppContext, reply: mpsc::Receiver<Response>) -> Response {
    let mut answer = None;
    poll_app(cx, |cx| {
        cx.executor().advance_clock(Duration::from_millis(25));
        answer = reply.try_recv().ok();
        answer.is_some()
    });
    answer.unwrap()
}

#[test]
fn a_pane_reads_starting_until_its_program_draws() {
    with_app_drawing(true, |cx, window| {
        // Silent for about two seconds, then one line.
        let spec = CommandSpec::program(
            "cmd.exe",
            [
                "/D",
                "/Q",
                "/C",
                "ping -n 3 127.0.0.1 >nul & echo ready & ping -n 60 127.0.0.1 >nul",
            ]
            .map(String::from)
            .to_vec(),
        );
        let (pane, session) = add_terminal(cx, window, spec);
        let launched = |cx: &mut TestAppContext, seconds| {
            let at = Instant::now()
                .checked_sub(Duration::from_secs(seconds))
                .unwrap();
            window
                .update(cx, |app, _, _| {
                    app.terminal_launches.insert(pane, (at, false))
                })
                .unwrap();
        };
        let status = |cx: &TestAppContext| {
            window
                .read_with(cx, |app, cx| {
                    let info = app.control_info_of(pane, 0, cx).unwrap();
                    assert_eq!(info.launch_id, Some(session.id));
                    info.status.unwrap()
                })
                .unwrap()
        };
        let send = |force| Command::Send {
            agent: pane.to_string(),
            text: "echo submitted".into(),
            force,
            launch_id: None,
            session_id: None,
        };
        let keys = |force| Command::Keys {
            agent: pane.to_string(),
            keys: vec!["x".into()],
            force,
        };
        let answer = |force| Command::Answer {
            agent: pane.to_string(),
            option: "1".into(),
            force,
        };

        launched(cx, 0);
        assert_eq!(status(cx), ctl::AgentState::Starting);
        let before = session.input_rev();
        // With nothing drawn there is no question, so `answer` has nothing to force.
        for command in [send(false), keys(false), answer(false), answer(true)] {
            let refused = ask(cx, window, command).try_recv().unwrap();
            assert_eq!(refused.code, Some(ErrorCode::Starting), "{refused:?}");
        }
        assert_eq!(session.input_rev(), before);
        // The program is there to type into, so `--force` does.
        for command in [keys(true), send(true)] {
            let before = session.input_rev();
            let _reply = ask(cx, window, command);
            poll_app(cx, |_| session.input_rev() != before);
            assert_eq!(status(cx), ctl::AgentState::Starting);
        }
        // Closing it still asks about the program itself.
        let closing = window
            .read_with(cx, |app, cx| app.close_facts(pane, cx).status)
            .unwrap();
        assert_ne!(closing, ctl::AgentState::Starting);

        // A program that never draws isn't held back for good.
        launched(cx, 61);
        assert_ne!(status(cx), ctl::AgentState::Starting);

        launched(cx, 0);
        poll_app(cx, |cx| {
            cx.executor().advance_clock(Duration::from_millis(250));
            status(cx) != ctl::AgentState::Starting
        });
        let view = window
            .read_with(cx, |app, _| app.terminal_view(pane).unwrap().clone())
            .unwrap();
        let screen = view.read_with(cx, |view, _| view.visible_text());
        assert!(screen.contains("ready"), "{screen}");
        let before = session.input_rev();
        let _reply = ask(cx, window, keys(false));
        poll_app(cx, |_| session.input_rev() != before);
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Departure {
    ConfirmQuit,
    DismissQuit,
    FailedRestart,
}

fn departure_during_delayed_send(workflow: bool, departure: Departure) {
    use crate::workflow_engine::{Delivery, Host as _, Ticket};
    use muxel_core::workflow::run::DeliveryFailure;

    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        let (pane, session) = if workflow {
            add_idle_workflow_author(cx, window)
        } else {
            // An agent whose input box muxel can't read.
            let args = ["/D", "/Q", "/K"].map(String::from).to_vec();
            let spec = CommandSpec::program("cmd.exe", args);
            add_terminal(cx, window, spec.with_status_program(Some("pi".into())))
        };
        let before = session.input_rev();
        let ticket = Ticket {
            workflow: Uuid::new_v4(),
            run: Uuid::new_v4(),
        };
        window
            .update(cx, |app, window, cx| {
                if workflow {
                    app.with_workflow_engine(window, cx, |_, host, _| {
                        host.send_fix(ticket, pane, "echo submitted".into());
                    })
                    .unwrap();
                } else {
                    app.toggle_auto_continue(pane, cx);
                    app.send_continue(pane, cx);
                }
            })
            .unwrap();
        cx.run_until_parked();
        let typed = session.input_rev();
        assert_ne!(typed, before, "the sender did not type its text");
        assert!(!session.has_submitted_turn());

        if departure == Departure::FailedRestart {
            window
                .update(cx, |app, _, cx| {
                    app.update_state = crate::app::UpdateState::Ready {
                        plan: crate::update::RelaunchPlan::Executable(
                            muxel_store::data_dir()
                                .unwrap()
                                .join("missing replacement.exe"),
                        ),
                        error: None,
                    };
                    app.apply_update_restart(cx);
                })
                .unwrap();
        } else {
            cx.dispatch_action(window.into(), Quit);
        }
        let mut visual = VisualTestContext::from_window(window.into(), &*cx);
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let label = if workflow {
            "Workflow fix prompt: Input fixture"
        } else {
            "Auto-continue: Input fixture"
        };
        let listed = visual.debug_bounds(label).is_some();
        let confirm = departure != Departure::DismissQuit;
        if departure == Departure::FailedRestart {
            window
                .update(cx, |app, _, cx| app.confirm_quit_dialog(cx))
                .unwrap();
            // Native writer acknowledgements may arrive after the GUI parks.
            // Keep the virtual clock below the sender's Enter until the restart fails.
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                cx.run_until_parked();
                if window
                    .read_with(cx, |app, _| {
                        matches!(&app.update_state, crate::app::UpdateState::Ready {
                    error: Some(message), ..
                } if message.contains(label))
                    })
                    .unwrap()
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "the failed restart did not name {label}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        } else if confirm {
            cx.dispatch_action(window.into(), Quit);
            assert!(window.read_with(cx, |app, _| app.confirm_quit).unwrap());
        } else {
            cx.simulate_keystrokes(window.into(), "escape");
            assert!(
                !window
                    .read_with(cx, |app, _| app.main_draws_quit())
                    .unwrap()
            );
        }

        wait_for_enter(cx, &session);
        let submitted = session.has_submitted_turn();
        let wrote_enter = session.input_rev() != typed;
        let should_submit = !confirm;
        assert_eq!(
            (listed, submitted, wrote_enter),
            (true, should_submit, should_submit),
            "{label}: listed={listed}, submitted={submitted}, wrote_enter={wrote_enter}, confirmed={confirm}"
        );
        if workflow {
            window
                .read_with(cx, |app, _| {
                    use super::super::workflows_host::WorkflowResult;
                    let [
                        WorkflowResult::Delivery {
                            ticket: delivered,
                            delivery: Delivery::FixSent(result),
                        },
                    ] = app.workflow_inbox.as_slice()
                    else {
                        panic!("the workflow host did not report the fix delivery");
                    };
                    assert_eq!(*delivered, ticket);
                    if confirm {
                        assert_eq!(*result, Err(DeliveryFailure::Cancelled));
                    } else {
                        assert!(result.is_ok(), "{result:?}");
                    }
                })
                .unwrap();
        }
    });
}

#[test]
fn quit_lists_workflow_fix_and_withholds_enter_when_confirmed() {
    departure_during_delayed_send(true, Departure::ConfirmQuit);
}

#[test]
fn confirmed_quit_persists_the_withheld_workflow_fix() {
    use crate::workflow_engine::workflow_waiting_for_fix_verdict;
    use muxel_core::workflow::run::{
        DeliveryFailure, InterruptReason, Phase, RunOutcome, StepKind, TurnEnd,
    };
    use muxel_store::workflows::WorkflowStore;

    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        let (pane, session) = add_idle_workflow_author(cx, window);
        let store = WorkflowStore::open().unwrap();
        let (engine, ticket, verdict) = workflow_waiting_for_fix_verdict(store.clone(), pane);
        let before = session.input_rev();
        window
            .update(cx, |app, window, cx| {
                app.workflow_engine = Some(engine);
                app.with_workflow_engine(window, cx, |engine, host, _| {
                    engine.deliver(host, ticket, verdict);
                    let run = engine.active(ticket.workflow).unwrap();
                    assert_eq!(run.phase(), Phase::Fixing { step: 0, round: 1 });
                })
                .unwrap();
            })
            .unwrap();
        assert_ne!(session.input_rev(), before, "the fix was not pasted");
        assert!(!session.has_submitted_turn());

        cx.dispatch_action(window.into(), Quit);
        cx.dispatch_action(window.into(), Quit);
        assert!(window.read_with(cx, |app, _| app.confirm_quit).unwrap());

        // Read the saved history before the Enter timer can deliver a reply.
        let saved = store.load_runs(ticket.workflow);
        assert!(saved.in_flight.is_none());
        let [record] = saved.history.as_slice() else {
            panic!("expected one saved run, got {:?}", saved.history);
        };
        assert_eq!(record.id, ticket.run);
        assert_eq!(
            record.outcome,
            RunOutcome::Interrupted(InterruptReason::Quit)
        );
        let mut fixes = record
            .steps
            .iter()
            .filter(|step| matches!(step.kind, StepKind::Fix { .. }));
        let fix = fixes.next().expect("the withheld fix was recorded");
        assert!(
            fixes.next().is_none(),
            "the withheld fix was recorded twice"
        );
        assert_eq!(fix.kind, StepKind::Fix { round: 1 });
        assert_eq!(
            fix.end,
            Some(TurnEnd::NotDelivered(DeliveryFailure::Cancelled))
        );
    });
}

#[test]
fn cancelling_quit_lets_the_workflow_fix_submit() {
    departure_during_delayed_send(true, Departure::DismissQuit);
}

#[test]
fn quit_lists_auto_continue_and_withholds_enter_when_confirmed() {
    departure_during_delayed_send(false, Departure::ConfirmQuit);
}

#[test]
fn cancelling_quit_lets_auto_continue_submit() {
    departure_during_delayed_send(false, Departure::DismissQuit);
}

#[test]
fn a_failed_restart_keeps_both_delayed_enters_cancelled() {
    for workflow in [false, true] {
        departure_during_delayed_send(workflow, Departure::FailedRestart);
    }
}

#[test]
fn quit_lists_a_pasted_control_send_and_replies_before_its_enter() {
    with_app_drawing_in(in_order, true, |cx, window| {
        cx.update(register_actions);
        let (pane, session) = add_shell(cx, window);
        window
            .update(cx, |app, _, cx| app.sync_control(cx))
            .unwrap();
        let endpoint_path = muxel_store::data_dir().unwrap().join(ctl::ENDPOINT_FILE);
        let endpoint: Endpoint = serde_json::from_slice(&std::fs::read(endpoint_path).unwrap())
            .expect("the app published its control endpoint");
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, endpoint.port)).unwrap();
        let before_paste = session.input_rev();
        send_request(&mut client, endpoint.token, send_command(pane));
        poll_app(cx, |_| session.input_rev() != before_paste);
        let after_paste = session.input_rev();
        assert!(!session.has_submitted_turn());

        cx.dispatch_action(window.into(), Quit);
        assert!(
            window
                .read_with(cx, |app, _| app.main_draws_quit())
                .unwrap()
        );
        let mut visual = VisualTestContext::from_window(window.into(), &*cx);
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let listed = visual.debug_bounds("ctl send: Input fixture").is_some();
        // A second Quit confirms the dialog, like pressing its Quit button.
        cx.dispatch_action(window.into(), Quit);
        assert!(window.read_with(cx, |app, _| app.confirm_quit).unwrap());
        let late = ask(cx, window, send_command(pane)).try_recv().unwrap();
        assert_eq!(late.code, Some(ErrorCode::Departing), "{late:?}");
        assert_eq!(late.pasted, None, "{late:?}");
        // The test platform does not run the platform quit callback.
        cx.update(|cx| cx.shutdown());

        // The caller hears the cancellation without the Enter timer elapsing.
        let response = reply(client);
        assert!(
            !response.ok && response.code == Some(ErrorCode::InputChanged),
            "unexpected Quit reply: {response:?}"
        );
        assert_eq!(response.pasted, Some(true));
        assert_eq!(
            response.error.as_deref(),
            Some("quitting or restarting muxel cancelled this queued Enter")
        );
        assert!(listed, "Quit did not list the send and its pane");

        cx.executor()
            .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
        cx.run_until_parked();
        assert_eq!(session.input_rev(), after_paste, "Quit let Enter through");
        assert!(!session.has_submitted_turn());
    });
}

#[test]
fn quit_waits_for_the_connection_worker_to_write_its_cancellation() {
    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        let (pane, session) = add_shell(cx, window);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (tx, rx) = async_channel::bounded(1);
        let (before_write, blocked) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            crate::control::serve(stream, "test", &tx, || {
                before_write.send(()).unwrap();
                let _ = released.recv();
            });
        });
        window
            .update(cx, |app, _, cx| {
                app.control_task = Some(cx.spawn(async move |this, cx| {
                    let incoming = rx.recv().await.unwrap();
                    this.update(cx, |app, cx| app.answer_control(incoming, cx))
                        .unwrap();
                }));
            })
            .unwrap();
        let before_paste = session.input_rev();
        send_request(&mut client, "test".into(), send_command(pane));
        poll_app(cx, |_| session.input_rev() != before_paste);
        cx.dispatch_action(window.into(), Quit);
        cx.dispatch_action(window.into(), Quit);
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();

        let (project, doc) = window
            .update(cx, |app, _, _| {
                assert!(
                    app.close_departure.is_some(),
                    "Quit skipped waiting for the socket worker"
                );
                let project = app.workspace.active_project.unwrap();
                app.workspace.project_mut(project).unwrap().name = "after reply".into();
                let doc = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                (project, doc)
            })
            .unwrap();
        let saved_name = || {
            muxel_store::load_workspace_from(&doc)
                .unwrap()
                .project(project)
                .unwrap()
                .name
                .clone()
        };
        // GPUI's test platform ignores quit(). The second pass through
        // quit_after_closes saves again just before it calls quit().
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        assert_eq!(
            saved_name(),
            "control",
            "Quit advanced while the write was held"
        );

        release.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(reply(client).code, Some(ErrorCode::InputChanged));
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        assert!(
            window
                .read_with(cx, |app, _| app.close_departure.is_none())
                .unwrap()
        );
        assert_eq!(
            saved_name(),
            "after reply",
            "Quit did not finish after the write"
        );
    });
}

#[test]
fn an_expired_send_cannot_type_when_the_app_resumes() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_idle_workflow_author(cx, window);
        let before = session.input_rev();
        let failure = send_at_dispatch_timeout(cx, window, pane, false);
        cx.executor()
            .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
        cx.run_until_parked();
        assert_eq!(session.input_rev(), before, "the expired send typed late");
        assert!(!session.has_submitted_turn());
        assert_eq!(failure["code"], "host_unavailable");
        assert_eq!(failure["reason"], "expired_before_start");
        assert_eq!(failure["outcome"], "not_delivered");
        assert_eq!(failure["next"], "muxel ctl panes");
    });
}

#[test]
fn a_dispatch_timeout_after_paste_leaves_the_send_unconfirmed() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_idle_workflow_author(cx, window);
        let before = session.input_rev();
        let failure = send_at_dispatch_timeout(cx, window, pane, true);
        assert_ne!(session.input_rev(), before, "the paste must have started");
        assert!(!session.has_submitted_turn());
        assert_eq!(failure["reason"], "reply_timeout");
        assert!(failure.get("code").is_none());
        assert_eq!(failure["outcome"], "unconfirmed");
        assert_eq!(failure["next"], "muxel ctl panes");
        // The echoed prompt may be waiting to be parsed, which holds the Enter.
        poll_app(cx, |cx| {
            cx.executor()
                .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
            session.has_submitted_turn()
        });
    });
}

/// Run the actual app handoff on either side of the worker's deadline.
/// GPUI's clock holds the delayed Enter until the test advances it.
fn send_at_dispatch_timeout(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    admit_first: bool,
) -> serde_json::Value {
    let (tx, rx) = async_channel::unbounded();
    let command = Command::Send {
        agent: pane.to_string(),
        text: "echo submitted".into(),
        force: false,
        launch_id: None,
        session_id: None,
    };
    let request = Request {
        version: ctl::request_version(&command),
        token: "test".into(),
        caller_instance_id: None,
        task_launch_token: None,
        command,
    };
    let mut take_request = || {
        let incoming = rx.try_recv().unwrap();
        window
            .update(cx, |app, _, cx| app.answer_control(incoming, cx))
            .unwrap();
        cx.run_until_parked();
    };
    let response = crate::control::dispatch_with_wait(request, &tx, None, |answer| {
        if admit_first {
            take_request();
        }
        answer.recv_timeout(Duration::ZERO)
    });
    if !admit_first {
        take_request();
    }
    // A reader that knows only the original failure fields can still
    // distinguish a coded refusal from a missing receipt.
    #[derive(serde::Deserialize)]
    struct LegacyFailure {
        ok: bool,
        code: Option<ErrorCode>,
        error: String,
    }
    let wire = serde_json::to_string(&response).unwrap();
    let legacy: LegacyFailure = serde_json::from_str(&wire).unwrap();
    assert!(!legacy.ok && !legacy.error.is_empty());
    assert_eq!(legacy.code, response.code);
    let received: Response = serde_json::from_str(&wire).unwrap();
    crate::control::failure_body(
        received.into_result().unwrap_err(),
        crate::control::Task::Unsent,
    )
}

#[test]
fn an_ordinary_send_releases_its_pending_registration() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        let before = session.input_rev();
        let answered = ask(cx, window, send_command(pane));
        cx.run_until_parked();
        assert_ne!(session.input_rev(), before, "the prompt was never pasted");
        assert!(
            window
                .read_with(cx, |app, cx| !app.quit_pending_input_rows(cx).is_empty())
                .unwrap()
        );
        cx.executor()
            .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
        cx.run_until_parked();
        let response = answered.try_recv().expect("the send never answered");
        assert!(response.ok, "{response:?}");
        assert!(session.has_submitted_turn());
        assert!(
            window
                .read_with(cx, |app, cx| app.quit_pending_input_rows(cx).is_empty())
                .unwrap()
        );
    });
}

#[test]
fn quit_reports_how_many_keys_reached_the_pane() {
    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        let (pane, session) = add_shell(cx, window);
        let before = session.input_rev();
        let answered = ask(
            cx,
            window,
            Command::Keys {
                agent: pane.to_string(),
                keys: vec!["x".into(), "enter".into()],
                force: true,
            },
        );
        cx.run_until_parked();
        let partial = session.input_rev();
        assert_ne!(partial, before, "the first key did not reach the pane");
        assert!(answered.try_recv().is_err());
        cx.dispatch_action(window.into(), Quit);
        cx.dispatch_action(window.into(), Quit);
        let response = answered
            .try_recv()
            .expect("Quit did not answer the keys caller");
        assert_eq!(response.code, Some(ErrorCode::InputChanged), "{response:?}");
        assert_eq!(response.pasted, Some(true), "{response:?}");
        assert!(response.error.unwrap().contains("1 of 2 keys"));
        cx.executor()
            .advance_clock(Duration::from_millis(super::KEY_GAP_MS));
        cx.run_until_parked();
        assert_eq!(
            session.input_rev(),
            partial,
            "the second key reached the pane"
        );
        assert!(!session.has_submitted_turn());
    });
}

/// Codex asks to trust a folder and reports nothing meanwhile. Enter says yes.
const CODEX_TRUST: &str = "  Folder access\r\n  C:\\work\\demo\r\n\r\n  \
    Trust this folder? Codex can read, edit, and run files here.\r\n\r\n› 1. Trust and \
    continue\r\n  2. Quit\r\n\r\n  enter continue · esc quit";

/// A Codex at its prompt that asks to trust its folder once the returned one has `ask`,
/// and writes `asked` there after that.
fn trust_question_child() -> (CommandSpec, std::path::PathBuf) {
    let prompt = "ready\r\n\r\n› \r\n\r\n  gpt-5.4 high · demo\x1b[3;3H";
    agent_that_writes("codex", prompt, &format!("\x1b[2J\x1b[H{CODEX_TRUST}"))
}

/// A stand-in for `agent` that writes `first`, and `later` once the returned folder has
/// `ask`. It writes `asked` there after that.
pub(super) fn agent_that_writes(
    agent: &str,
    first: &str,
    later: &str,
) -> (CommandSpec, std::path::PathBuf) {
    let folder = muxel_store::data_dir()
        .unwrap()
        .join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("first.txt"), first).unwrap();
    std::fs::write(folder.join("later.txt"), later).unwrap();
    let script = folder.join("agent.cmd");
    std::fs::write(
        &script,
        "@echo off\r\nchcp 65001 >nul\r\ntype \"%~dp0first.txt\"\r\n\
         :ask\r\nif not exist \"%~dp0ask\" (ping -n 1 127.0.0.1 >nul & goto ask)\r\n\
         type \"%~dp0later.txt\"\r\necho asked>\"%~dp0asked\"\r\n\
         ping -n 60 127.0.0.1 >nul\r\n",
    )
    .unwrap();
    // cmd.exe can't run a script by the `\\?\` path the test root has.
    let script = script.to_string_lossy().replace(r"\\?\", "");
    let spec = CommandSpec::program(
        "cmd.exe",
        ["/D", "/Q", "/C", &script].map(String::from).to_vec(),
    )
    .with_status_program(Some(agent.into()));
    (spec, folder)
}

#[track_caller]
fn poll_drawn(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid, text: &str) {
    poll_pane(cx, window, pane, |view| view.visible_text().contains(text));
}

/// Run the app until the agent in `pane` is at its prompt.
#[track_caller]
fn poll_prompt(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    session: &TerminalSession,
) {
    // Not through the console, which can keep it to itself.
    session.process_probe_output(b"\x1b[?2004h");
    poll_pane(cx, window, pane, |view| !view.prompt_hidden());
}

/// Run the app until `pane` is as `done` wants it. The clock moves only while output
/// waits to be parsed, so a slow child can't run other timers out.
#[track_caller]
fn poll_pane(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    done: impl Fn(&TerminalView) -> bool,
) {
    let view = window
        .read_with(cx, |app, _| app.terminal_view(pane).unwrap().clone())
        .unwrap();
    poll_app(cx, |cx| {
        if view.read_with(cx, |view, _| view.session().output_unparsed()) {
            cx.executor().advance_clock(Duration::from_millis(250));
        }
        view.read_with(cx, |view, _| done(view))
    });
}

/// Let everything through that the console sends at its start and at the pane's real size. Its
/// title is among it, and would be somebody else's to a pane that knows its tmux session.
fn pass_console_start(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    session: &TerminalSession,
) {
    settle_size(cx, window, session);
    session.write_input(b"ready");
    poll_drawn(cx, window, pane, "ready");
}

/// Send to `pane` and stop 50 ms before its Enter. Returns the pending reply and
/// the input count after the paste.
fn send_almost_due(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    session: &TerminalSession,
) -> (mpsc::Receiver<Response>, u64) {
    let command = Command::Send {
        agent: pane.to_string(),
        text: "echo submitted".into(),
        force: false,
        launch_id: None,
        session_id: None,
    };
    let before = session.input_rev();
    let reply = ask(cx, window, command);
    poll_app(cx, |cx| {
        let pasted = session.input_rev() != before;
        if !pasted {
            cx.executor().advance_clock(Duration::from_millis(25));
        }
        pasted
    });
    let pasted = session.input_rev();
    cx.executor()
        .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS - 50));
    (reply, pasted)
}

/// Let the child ask, and wait until its question has arrived. The unfocused pane
/// hasn't parsed it yet.
fn question_arrives(cx: &mut TestAppContext, session: &TerminalSession, folder: &std::path::Path) {
    std::fs::write(folder.join("ask"), "").unwrap();
    let asked = folder.join("asked");
    poll_app(cx, |_| asked.exists() && session.output_unparsed());
    std::thread::sleep(Duration::from_millis(200));
}

/// The send's Enter is due, and must be withheld for the trust question.
fn assert_enter_withheld(
    cx: &mut TestAppContext,
    session: &TerminalSession,
    reply: mpsc::Receiver<Response>,
    pasted: u64,
) {
    let late = answered(cx, reply);
    assert_eq!(session.input_rev(), pasted, "Enter answered the question");
    assert_eq!(late.pasted, Some(true), "{late:?}");
    assert_eq!(late.reason.as_deref(), Some("folder_trust"), "{late:?}");
}

#[test]
fn enter_waits_for_a_trust_question_in_an_unfinished_synchronized_update() {
    with_app_drawing(false, |cx, window| {
        let (spec, folder) = trust_question_child();
        let (pane, session) = add_terminal(cx, window, spec);
        poll_prompt(cx, window, pane, &session);
        let (reply, pasted) = send_almost_due(cx, window, pane, &session);
        // The console may drop the marks of an update, so those go straight to the
        // parser.
        question_arrives(cx, &session, &folder);
        session.process_probe_output(b"\x1b[?2026h");
        // Past the Enter's time, until the question is in the update.
        for _ in 0..14 {
            cx.executor().advance_clock(Duration::from_millis(25));
            cx.run_until_parked();
        }
        assert_eq!(session.input_rev(), pasted, "Enter answered the question");
        session.process_probe_output(b"\x1b[?2026l");
        assert_enter_withheld(cx, &session, reply, pasted);
    });
}

#[test]
fn only_a_forced_send_or_answer_goes_into_a_trust_question() {
    with_app_drawing(false, |cx, window| {
        let (spec, folder) = trust_question_child();
        let (pane, session) = add_terminal(cx, window, spec);
        let send = |force| Command::Send {
            agent: pane.to_string(),
            text: "echo submitted".into(),
            force,
            launch_id: None,
            session_id: None,
        };
        let answer = |force| Command::Answer {
            agent: pane.to_string(),
            option: "1".into(),
            force,
        };
        poll_prompt(cx, window, pane, &session);

        // The question arrives just before the Enter, and the unfocused pane
        // hasn't parsed it when the Enter is due.
        let (reply, pasted) = send_almost_due(cx, window, pane, &session);
        question_arrives(cx, &session, &folder);
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(session.input_rev(), pasted, "Enter answered the question");
        assert_enter_withheld(cx, &session, reply, pasted);

        // Status names it, and what isn't forced types nothing.
        std::thread::sleep(Duration::from_millis(60));
        session.clear_bell();
        cx.run_until_parked();
        let info = window
            .read_with(cx, |app, cx| {
                app.control_status(app.workspace.instance(pane).unwrap(), None, 0, cx)
            })
            .unwrap();
        assert_eq!(info.status, Some(ctl::AgentState::Blocked));
        assert_eq!(info.blocked_by, Some(ctl::StartupBlockerKind::FolderTrust));
        assert_eq!(
            info.send,
            Some(ctl::SendCheck {
                admitted: false,
                code: Some(ErrorCode::Blocked),
                reason: Some("folder_trust".into()),
            })
        );
        for command in [send(false), answer(false)] {
            let reply = ask(cx, window, command);
            let refused = answered(cx, reply);
            assert_eq!(refused.code, Some(ErrorCode::Blocked), "{refused:?}");
            assert_eq!(refused.reason.as_deref(), Some("folder_trust"));
            assert_eq!(refused.pasted, None, "{refused:?}");
        }
        assert_eq!(session.input_rev(), pasted);

        // Forcing it is the caller's call.
        for command in [answer(true), send(true)] {
            let before = session.input_rev();
            let _reply = ask(cx, window, command);
            poll_app(cx, |_| session.input_rev() != before);
        }
    });
}

/// How many of the app's notifications have `what` in their title.
fn told(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, what: &str) -> usize {
    window
        .update(cx, |app, window, cx| {
            app.tick(window, cx);
            app.tick(window, cx);
            let titles = app.notifications.iter().map(|n| &n.title);
            titles.filter(|title| title.contains(what)).count()
        })
        .unwrap()
}

/// Its Enter would send the draft. Clicking into the pane sends no keys.
#[test]
fn a_startup_task_stays_out_of_a_persons_draft() {
    for draft in [true, false] {
        with_app_drawing(true, |cx, window| {
            let args = ["/D", "/Q", "/K"].map(String::from).to_vec();
            let spec = CommandSpec::program("cmd.exe", args).with_startup_input("echo submitted");
            let (pane, session) = add_terminal(cx, window, spec);
            poll_drawn(cx, window, pane, ">");
            if draft {
                session.write_input(b"half a prompt");
            } else {
                session.process_probe_output(b"\x1b[?1004h\x1b[?1000h\x1b[?1006h");
                session.report_focus(false);
                session.report_focus(true);
                session.report_mouse_button(0, 0, 0, true, false, false, false);
                session.report_mouse_button(0, 0, 0, false, false, false, false);
            }
            // Longer than startup waits for quiet, and all its pauses after that.
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(session.has_submitted_turn(), !draft, "draft: {draft}");
            let told = told(cx, window, "startup input wasn't sent");
            assert_eq!(told, usize::from(draft), "draft: {draft}");
        });
    }
}

#[test]
fn codex_history_search_keeps_its_keyboard_through_the_pty_and_tmux() {
    for tmux in [false, true] {
        with_app_drawing(true, |cx, window| {
            let (spec, _) = agent_that_writes("codex", "ready\r\n", "");
            let mut spec = spec.with_startup_input("new task").with_submit(true);
            if tmux {
                spec =
                    spec.with_tmux_input(TmuxInputRoute::new("muxel_fixture", true, |args, _| {
                        let stdout = match args[0].as_str() {
                            "list-panes" => "muxel_fixture:%7:1::3.4\n",
                            "display-message" => "%7\n",
                            _ => "",
                        };
                        Ok(std::process::Output {
                            status: std::process::ExitStatus::from_raw(0),
                            stdout: stdout.as_bytes().to_vec(),
                            stderr: Vec::new(),
                        })
                    }));
            }
            let (pane, session) = add_terminal(cx, window, spec);
            poll_drawn(cx, window, pane, "ready");
            assert!(session.keys_reach_agent());
            if tmux {
                let write = session.control_write(ControlInput::Keys {
                    keys: vec![ctl::Key::Ctrl('r')],
                    app_cursor: false,
                });
                let progress = write.queued_progress().unwrap();
                poll_app(cx, |_| !session.pending_tmux_input());
                progress.departure_result().unwrap().unwrap();
            } else {
                session.write_user_input(b"\x12");
            }
            let before = session.prompt_input_rev();
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(
                session.prompt_input_rev(),
                before,
                "startup typed into search, tmux={tmux}"
            );
            assert!(!session.has_submitted_turn());
            assert_eq!(told(cx, window, "startup input wasn't sent"), 1);
        });
    }
}

#[test]
fn answering_a_card_leaves_the_startup_task_to_run() {
    let permission = "Do you want to create note.txt?\r\n ❯ 1. Yes\r\n   2. No\r\n\r\n Esc to cancel · Tab to amend";
    for (agent, card, key, presses) in [
        ("codex", CODEX_TRUST, b"\r", 0),
        ("claude", permission, b"1", 1),
    ] {
        with_app_drawing(true, |cx, window| {
            let (spec, _) = agent_that_writes(agent, "ready\r\n", "");
            let spec = spec
                .with_auto_mode(presses)
                .with_startup_input("new task")
                .with_submit(true);
            let (pane, session) = add_terminal(cx, window, spec);
            poll_drawn(cx, window, pane, "ready");
            // Navigation doesn't answer. The next card can follow before a status tick.
            session.process_probe_output(format!("\x1b[2J\x1b[H{card}").as_bytes());
            session.write_user_input(b"\x1b[B");
            session.write_user_input(b"\x1b[A");
            if key == b"\r" {
                session.mark_turn_submitted();
            }
            session.write_user_input(key);
            if agent == "codex" {
                let approval = "Allow this command?\r\n› 1. Yes\r\n  2. No\r\n\r\n  Press enter to confirm or esc to cancel";
                session.process_probe_output(format!("\x1b[2J\x1b[H{approval}").as_bytes());
                let answer = session.control_write(ControlInput::Answer {
                    keys: vec![ctl::Key::Char('1')],
                    session: None,
                });
                answer.ready().unwrap().unwrap();
            }
            session.process_probe_output(b"\x1b[2J\x1b[Hready");
            let before = session.prompt_input_rev();
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(
                session.prompt_input_rev(),
                before + if presses == 0 { 2 } else { 4 },
                "startup after {agent} card, including the mode switch if requested"
            );
            assert_eq!(told(cx, window, "startup input wasn't sent"), 0);
        });
    }
}

#[test]
fn input_after_a_card_answer_stops_startup_before_the_redraw() {
    for enter in [true, false] {
        with_app_drawing(true, |cx, window| {
            let (spec, _) = agent_that_writes("codex", "ready\r\n", "");
            let spec = spec
                .with_auto_mode(1)
                .with_startup_input("new task")
                .with_submit(true);
            let (pane, session) = add_terminal(cx, window, spec);
            poll_drawn(cx, window, pane, "ready");
            session.process_probe_output(format!("\x1b[2J\x1b[H{CODEX_TRUST}").as_bytes());
            if enter {
                session.mark_turn_submitted();
                session.write_user_input(b"\r");
                session.try_paste("my draft").unwrap();
            } else {
                session.write_user_input(b"\x1b[B");
                session.viewer_typed("1").unwrap();
                // The earlier Down arrow's highlight arrives late.
                let moved = CODEX_TRUST.replace("› 1.", "  1.").replace("  2.", "› 2.");
                session.process_probe_output(format!("\x1b[2J\x1b[H{moved}").as_bytes());
                session.viewer_typed("x").unwrap();
            }
            session.process_probe_output(b"\x1b[2J\x1b[Hready");
            let before = session.prompt_input_rev();
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(
                session.prompt_input_rev(),
                before,
                "startup wrote after the answer, enter={enter}"
            );
            assert_eq!(told(cx, window, "startup input wasn't sent"), 1);
        });
    }
}

#[test]
fn recalling_a_prompt_stops_startup_before_even_the_mode_switch() {
    for (up, presses) in [(b"\x1b[A", 0), (b"\x1bOA", 1)] {
        with_app_drawing(true, |cx, window| {
            let (spec, folder) = agent_that_writes("claude", "ready\r\n", "❯ previous prompt\r\n");
            let spec = spec
                .with_auto_mode(presses)
                .with_startup_input("new task")
                .with_submit(true);
            let (pane, session) = add_terminal(cx, window, spec);
            poll_drawn(cx, window, pane, "ready");
            // Only the arrow goes through muxel. The program supplies the text.
            session.write_input(up);
            std::fs::write(folder.join("ask"), "").unwrap();
            poll_drawn(cx, window, pane, "previous prompt");
            let before = session.prompt_input_rev();
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(
                session.prompt_input_rev(),
                before,
                "startup wrote after {up:?}"
            );
            assert!(!session.has_submitted_turn());
            assert_eq!(told(cx, window, "startup input wasn't sent"), 1);
        });
    }
}

#[test]
fn a_startup_task_given_up_at_a_trust_question_is_reported_docked_or_popped_out() {
    for popped_out in [false, true] {
        with_app_drawing(true, |cx, window| {
            let (spec, folder) = agent_that_writes("codex", "ready\r\n", CODEX_TRUST);
            std::fs::write(folder.join("ask"), "").unwrap();
            let spec = spec.with_startup_input("echo submitted").with_submit(true);
            let (pane, session) = add_terminal(cx, window, spec);
            if popped_out {
                window
                    .update(cx, |app, window, cx| app.pop_out_instance(pane, window, cx))
                    .unwrap();
            }
            poll_drawn(cx, window, pane, "enter continue");
            let before = session.prompt_input_rev();
            // Longer than startup waits for quiet, and all its pauses after that.
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(session.prompt_input_rev(), before, "startup answered it");
            assert!(!session.has_submitted_turn());
            let told = told(cx, window, "task wasn't started");
            assert_eq!(told, 1, "popped out: {popped_out}");
        });
    }
}

/// An agent that tmux kept running has had its task, and reads the Enter as a person's.
#[test]
fn a_pane_started_again_types_only_into_a_session_that_it_made() {
    // How long ago the session was made, and a client last attached to it.
    let made_it = Some((0, 0));
    let client_on_its_way = Some((300, 300));
    let attached_to_it = Some((300, 0));
    for (host, typed) in [
        (made_it, true),
        (client_on_its_way, false),
        (attached_to_it, false),
        (None, false),
    ] {
        with_app_drawing(true, |cx, window| {
            let route = TmuxInputRoute::new("muxel_fixture", true, move |args, _| {
                let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
                let (made, attached) = host.map_or_else(Default::default, |(made, attached)| {
                    ((now - made).to_string(), (now - attached).to_string())
                });
                let answer = args.last().unwrap().replace("%s", &now.to_string());
                let answer = answer.replace("#{session_created}", &made);
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: answer.replace("#{session_last_attached}", &attached).into(),
                    stderr: Vec::new(),
                })
            });
            let args = ["/D", "/Q", "/K"].map(String::from).to_vec();
            let mut spec = CommandSpec::program("cmd.exe", args)
                .with_startup_input("echo submitted")
                .with_auto_mode(1)
                .with_tmux_input(route);
            spec.relaunched = true;
            let (pane, session) = add_terminal(cx, window, spec);
            poll_drawn(cx, window, pane, ">");
            let before = session.prompt_input_rev();
            // Longer than startup waits for an answer and for quiet.
            for _ in 0..300 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(session.has_submitted_turn(), typed, "{host:?}");
            assert_eq!(session.prompt_input_rev() != before, typed, "{host:?}");
        });
    }
}

/// A pane with Codex in tmux: a client that sends the titles tmux passes on.
fn add_codex_in_tmux(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    add_agent_in_tmux(cx, window, "codex", Some("own"), &[])
}

/// `titles_of` is the session muxel has tmux pass titles on for, and `blocked` are the
/// preset's markers for a question.
fn add_agent_in_tmux(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    program: &str,
    titles_of: Option<&str>,
    blocked: &[&str],
) -> (Uuid, Arc<TerminalSession>) {
    add_terminal(cx, window, agent_in_tmux(program, titles_of, blocked))
}

fn tmux_route() -> TmuxInputRoute {
    TmuxInputRoute::new("muxel_fixture", true, |_: &[String], _: Option<&[u8]>| {
        Err(std::io::Error::other("nothing is typed here"))
    })
}

fn agent_in_tmux(program: &str, titles_of: Option<&str>, blocked: &[&str]) -> CommandSpec {
    CommandSpec::program(
        "cmd.exe",
        ["/D", "/Q", "/C", "more"].map(String::from).to_vec(),
    )
    .with_status_program(Some(program.into()))
    .with_markers(Vec::new(), blocked.iter().map(|m| m.to_string()).collect())
    .with_titles_of(titles_of.map(String::from))
    .with_tmux_input(tmux_route())
}

/// The titles of its own session start with `$1:own:`.
fn show_title(cx: &mut TestAppContext, session: &TerminalSession, title: &str) {
    session.process_probe_output(format!("\x1b]0;{title}\x07").as_bytes());
    // Have the view read it.
    session.clear_bell();
    cx.run_until_parked();
}

/// Its pane is gone then, and the split goes on: tmux sends an empty title.
#[test]
fn a_codex_that_ends_beside_a_tmux_split_mid_turn_has_not_finished_it() {
    use ctl::WaitOutcome::{Exited, Finished};
    let id = "00000000-0000-4000-8000-000000000001";
    let (ready, working) = (
        format!("$1:own:{id} | Ready"),
        format!("$1:own:{id} | Working ⠋"),
    );
    let asking = format!("$1:own:[ ! ] Action Required | {id}");
    for (last, outcome) in [
        (working.as_str(), Exited),
        (asking.as_str(), Exited),
        (ready.as_str(), Finished),
    ] {
        with_app_drawing(true, |cx, window| {
            let (pane, session) = add_codex_in_tmux(cx, window);
            show_title(cx, &session, &ready);
            session.mark_prompt_submitted();
            for title in [working.as_str(), last, "$1:own:"] {
                show_title(cx, &session, title);
            }
            let info = window
                .read_with(cx, |app, cx| app.control_info_of(pane, 0, cx).unwrap())
                .unwrap();
            assert_eq!(
                ctl::wait_outcome(info.status, false),
                Some(outcome),
                "{last}"
            );
            if outcome == Finished {
                return;
            }
            // Everything ctl says of the pane agrees, and nothing is typed into it.
            assert_eq!(info.launch_id, None);
            let before = session.input_rev();
            for command in [
                send_command(pane),
                Command::Keys {
                    agent: pane.to_string(),
                    keys: vec!["x".into()],
                    force: true,
                },
            ] {
                let refused = ask(cx, window, command).try_recv();
                let code = refused.ok().and_then(|response| response.code);
                assert_eq!(code, Some(ErrorCode::Exited), "{last}");
            }
            assert_eq!(session.input_rev(), before);
        });
    }
}

/// Closing the pane ends its session. The client may be showing another one, so a title
/// never says that nothing would be lost.
#[test]
fn closing_a_codex_in_tmux_asks_whatever_its_title_says() {
    use muxel_core::recoverable_close::{CloseDecision, decide};
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_codex_in_tmux(cx, window);
        let id = "00000000-0000-4000-8000-000000000001";
        for (title, state) in [
            (format!("$1:own:{id} | Ready"), ctl::AgentState::Idle),
            (format!("$1:own:{id} | Working"), ctl::AgentState::Working),
            // Somebody has switched the client to an idle Codex.
            (format!("$2:other:{id} | Ready"), ctl::AgentState::Working),
            (format!("{id} | Ready"), ctl::AgentState::Working),
            (format!("$1:own:{id} | Ready"), ctl::AgentState::Done),
        ] {
            show_title(cx, &session, &title);
            window
                .read_with(cx, |app, cx| {
                    let facts = app.close_facts(pane, cx);
                    assert_eq!(facts.status, state, "{title}");
                    assert_eq!(decide(facts, true), CloseDecision::Ask, "{title}");
                })
                .unwrap();
        }
    });
}

/// A session that somebody made themselves keeps its options. Where those pass Grok's titles
/// on, they count as they do without tmux.
#[test]
fn closing_a_grok_in_tmux_goes_by_its_title() {
    use muxel_core::recoverable_close::{CloseDecision, decide};
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_agent_in_tmux(cx, window, "grok", None, &[]);
        for (title, decision) in [
            ("grok", CloseDecision::Hold { forced: false }),
            ("/ - Thinking - grok", CloseDecision::Ask),
        ] {
            show_title(cx, &session, title);
            window
                .read_with(cx, |app, cx| {
                    assert_eq!(decide(app.close_facts(pane, cx), true), decision, "{title}");
                })
                .unwrap();
        }
    });
}

/// Resumed by a restart, Codex says Ready, Starting and Ready, and has done nothing.
#[test]
fn a_codex_restored_in_tmux_keeps_the_turn_it_finished_before() {
    use muxel_core::AgentActivityState::{Done, Working};
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_codex_in_tmux(cx, window);
        window
            .update(cx, |app, _, _| {
                let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
                activity.observe(None, Working, 100);
                activity.observe(Some(Working), Done, 200);
            })
            .unwrap();
        for (state, shown) in [
            ("Ready", AgentStatus::Idle),
            ("Starting ⠼", AgentStatus::Working),
            ("Ready", AgentStatus::Idle),
        ] {
            let title = format!("$1:own:00000000-0000-4000-8000-000000000001 | {state}");
            show_title(cx, &session, &title);
            window
                .update(cx, |app, window, cx| {
                    assert_eq!(app.terminals[&pane].read(cx).status(), shown, "{state}");
                    app.tick(window, cx);
                    let activity = &app.workspace.instance(pane).unwrap().activity;
                    assert_eq!(
                        (
                            activity.work_started_at,
                            activity.completed_at,
                            activity.current_state()
                        ),
                        (Some(100), Some(200), Some(Done)),
                        "{state}"
                    );
                })
                .unwrap();
        }
    });
}

/// Codex worked when muxel attached, and has a turn from before saved. The one it works on
/// is another, also when it ends before muxel's first look, which comes once a second.
#[test]
fn a_turn_in_tmux_that_muxel_joins_is_told_when_it_ends() {
    use muxel_core::AgentActivityState::{Done, Working};
    for seen_working in [true, false] {
        with_app_drawing(true, |cx, window| {
            let (pane, session) = add_codex_in_tmux(cx, window);
            window
                .update(cx, |app, _, _| {
                    let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
                    activity.observe(None, Working, 100);
                    activity.observe(Some(Working), Done, 200);
                    app.restoring_activity.insert(pane);
                    app.terminal_launches.insert(pane, (Instant::now(), true));
                })
                .unwrap();
            for (state, saved) in [("Working ⠼", Working), ("Ready", Done)] {
                let title = format!("$1:own:00000000-0000-4000-8000-000000000001 | {state}");
                show_title(cx, &session, &title);
                if saved == Working && !seen_working {
                    continue;
                }
                window
                    .update(cx, |app, window, cx| {
                        // Nobody looks at it, and the test shows no desktop notification.
                        app.window_active = false;
                        app.notifications_enabled = false;
                        app.tick(window, cx);
                        let activity = &app.workspace.instance(pane).unwrap().activity;
                        assert_eq!(activity.current_state(), Some(saved), "{state}");
                    })
                    .unwrap();
            }
            window
                .read_with(cx, |app, _| {
                    let activity = &app.workspace.instance(pane).unwrap().activity;
                    assert!(
                        activity.completed_at > Some(200),
                        "{seen_working}: {activity:?}"
                    );
                    let told = |n: &&super::super::Notification| n.instance == Some(pane);
                    let times = app.notifications.iter().filter(told).count();
                    assert_eq!(times, 1, "seen working: {seen_working}");
                })
                .unwrap();
        });
    }
}

/// The client may show another window, and a provider's voice would send that one's text off.
/// Without tmux the screen is the agent's.
#[test]
fn a_turn_that_only_a_tmux_title_ends_is_not_read_out_by_itself() {
    for (titles_of, read) in [(Some("own"), false), (None, true)] {
        with_app_drawing(true, |cx, window| {
            let (pane, session) = add_agent_in_tmux(cx, window, "codex", titles_of, &[]);
            let mark = titles_of.map_or("", |_| "$1:own:");
            for state in ["Working ⠼", "Ready"] {
                let title = format!("{mark}00000000-0000-4000-8000-000000000001 | {state}");
                show_title(cx, &session, &title);
            }
            window
                .update(cx, |app, _, cx| {
                    app.workspace.instance_mut(pane).unwrap().program = Some("codex".into());
                    app.settings.read_aloud_auto = muxel_core::ReadAloudAuto::All;
                    assert_eq!(app.auto_read_wanted(pane, false, cx), read, "{titles_of:?}");
                    // What was queued before a restart isn't read off the new terminal.
                    app.readings.queue.push_back(pane);
                    app.reset_terminal_runtime(pane);
                    assert!(!app.readings.queue.contains(&pane));
                })
                .unwrap();
        });
    }
}

/// Claude's state is on its screen, so what ends its turn is there. Codex's place can be an old
/// one: a session that the client went to sends no title unless its options say so.
#[test]
fn a_reply_in_tmux_is_not_read_out_by_itself_while_the_agent_is_out_of_sight() {
    let (here, away) = ("0.0.80.23.1.0.1.0.0", "0.0.80.23.0.0.1.0.0");
    let at = |place: &str| format!("$1:own:on.bottom.0.1.1.1/{place}:");
    for (program, mark, read) in [
        ("claude", at(here), true),
        ("claude", at(away), false),
        ("claude", at(""), false),
        ("claude", "$1:own:".into(), true),
        ("codex", at(here), false),
    ] {
        with_app_drawing(true, |cx, window| {
            let (pane, session) = add_agent_in_tmux(cx, window, program, Some("own"), &[]);
            pass_console_start(cx, window, pane, &session);
            show_title(cx, &session, &format!("{mark}Note"));
            window
                .update(cx, |app, _, cx| {
                    app.workspace.instance_mut(pane).unwrap().program = Some(program.into());
                    app.settings.read_aloud_auto = muxel_core::ReadAloudAuto::All;
                    assert_eq!(
                        app.auto_read_wanted(pane, false, cx),
                        read,
                        "{program} {mark}"
                    );
                })
                .unwrap();
        });
    }
}

/// Another window can come in front of the agent while another reply is read out.
#[test]
fn a_reply_waiting_to_be_read_out_is_dropped_once_the_agent_is_out_of_sight() {
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_agent_in_tmux(cx, window, "claude", Some("own"), &[]);
        let title = "$1:own:on.bottom.0.1.1.1/0.0.80.23.0.0.1.0.0:✳ Note";
        show_title(cx, &session, title);
        window
            .update(cx, |app, _, cx| {
                app.workspace.instance_mut(pane).unwrap().program = Some("claude".into());
                app.readings.queue.push_back(pane);
                let reading = app.readings.begin(None);
                app.finish_read_aloud(reading, cx);
                assert!(app.readings.queue.is_empty());
                assert!(app.readings.current.is_none(), "it was read out");
            })
            .unwrap();
    });
}

/// What tmux says of Claude while the agent has the keyboard, a split beside it, another
/// window, and once it has ended.
fn claude_in_tmux() -> [String; 4] {
    [
        "0.0.80.23.1.0.1.0.0",
        "0.0.80.23.1.0.0.0.0",
        "0.0.80.23.0.0.1.0.0",
        "",
    ]
    .map(|place| format!("$1:own:on.bottom.0.1.1.1/{place}:✳ Note"))
}

/// Claude in tmux at its prompt, with `text` in its input box and Auto on.
fn auto_in_tmux(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    text: Option<&str>,
) -> (Uuid, Arc<TerminalSession>) {
    let (pane, session) = add_agent_in_tmux(cx, window, "claude", Some("own"), &[]);
    pass_console_start(cx, window, pane, &session);
    let [agent, ..] = claude_in_tmux();
    show_title(cx, &session, &agent);
    let screen = match text {
        Some(text) => drawn(&holding(PROMPT, text)),
        None => drawn(PROMPT),
    };
    session.process_probe_output(screen.as_bytes());
    let view = window
        .read_with(cx, |app, _| app.terminal_view(pane).unwrap().clone())
        .unwrap();
    // The console's start was typed, and can be on its way into the box for 3 seconds.
    let settled = text.map_or(InputBox::Empty, |text| InputBox::Text(text.into()));
    poll_app(cx, |cx| {
        view.read_with(cx, |view, _| view.input_box()) == Some(settled.clone())
    });
    window
        .update(cx, |app, _, _| app.auto.entry(pane).or_default().enable())
        .unwrap();
    (pane, session)
}

/// What Auto types goes to the pane with the focus, and that can be a split. Its Enter comes
/// later, and the focus can have moved by then. It can come back while Auto still looks for its
/// message.
#[test]
fn auto_types_only_while_the_agent_has_the_keyboard_in_tmux() {
    let [agent, split, other, gone] = claude_in_tmux();
    for (away_for, enters) in [(0, true), (1, true), (4, false)] {
        with_app_drawing(true, |cx, window| {
            let (pane, session) = auto_in_tmux(cx, window, None);
            let before = session.prompt_input_rev();
            let types = |cx: &mut TestAppContext| {
                for _ in 0..8 {
                    if session.prompt_input_rev() != before {
                        return true;
                    }
                    window
                        .update(cx, |app, _, cx| app.tick_auto_continue(cx))
                        .unwrap();
                }
                false
            };
            for elsewhere in [&split, &other, &gone] {
                show_title(cx, &session, elsewhere);
                assert!(!types(cx), "{elsewhere}");
            }
            show_title(cx, &session, &agent);
            assert!(types(cx));
            show_title(cx, &session, &split);
            // The console echoes it into the box, in its own time. Drawn before that, the box
            // would hold it twice.
            poll_drawn(cx, window, pane, "continue");
            let message = drawn(&holding(PROMPT, "continue"));
            session.process_probe_output(message.as_bytes());
            cx.executor().advance_clock(Duration::from_secs(away_for));
            cx.run_until_parked();
            assert!(!session.has_submitted_turn(), "the split got the Enter");
            show_title(cx, &session, &agent);
            cx.executor().advance_clock(Duration::from_secs(4));
            cx.run_until_parked();
            assert_eq!(session.has_submitted_turn(), enters, "after {away_for} s");
        });
    }
}

/// Without a word it would look as if Auto had stopped working.
#[test]
fn auto_says_once_that_the_agent_has_lost_the_keyboard_in_tmux() {
    let [agent, split, other, gone] = claude_in_tmux();
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_agent_in_tmux(cx, window, "claude", Some("own"), &[]);
        pass_console_start(cx, window, pane, &session);
        session.process_probe_output(b"\x1b[5;1H3 pending, 1 completed");
        window
            .update(cx, |app, _, _| app.auto.entry(pane).or_default().enable())
            .unwrap();
        let before = session.prompt_input_rev();
        // It has the keyboard for a moment only, too short for Auto to type.
        for (title, ticks, told) in [
            (&agent, 1, 0),
            (&split, 200, 1),
            (&other, 200, 1),
            (&agent, 1, 1),
            (&other, 200, 2),
            (&agent, 1, 2),
            (&gone, 200, 2),
        ] {
            show_title(cx, &session, title);
            window
                .update(cx, |app, _, cx| {
                    for _ in 0..ticks {
                        app.tick_auto_continue(cx);
                    }
                    let titles = app.notifications.iter().map(|n| &n.title);
                    let waits = titles.filter(|title| title.contains("Auto-continue is waiting"));
                    assert_eq!(waits.count(), told, "{title}");
                    assert!(app.auto_continue_on(pane));
                })
                .unwrap();
        }
        assert_eq!(session.prompt_input_rev(), before);
    });
}

/// Somebody who goes back and forth between the agent and a split isn't told again each time.
#[test]
fn auto_tells_once_what_it_waits_for_while_the_keyboard_moves_in_tmux() {
    let [agent, split, other, _] = claude_in_tmux();
    with_app_drawing(true, |cx, window| {
        let (_, session) = auto_in_tmux(cx, window, Some("half a prompt"));
        let before = session.prompt_input_rev();
        for title in [&agent, &split, &agent, &other, &agent] {
            show_title(cx, &session, title);
            window
                .update(cx, |app, _, cx| {
                    for _ in 0..2 * WAITING_TICKS {
                        app.tick_auto_continue(cx);
                    }
                    let titles = app.notifications.iter().map(|n| &n.title);
                    let told = titles.filter(|title| title.starts_with("Auto-continue is waiting"));
                    assert_eq!(told.count(), 1, "{title}");
                })
                .unwrap();
        }
        assert_eq!(session.prompt_input_rev(), before);
    });
}

#[test]
fn a_startup_task_in_tmux_is_given_up_while_a_split_has_the_keyboard() {
    let [agent, split, ..] = claude_in_tmux();
    with_app_drawing(true, |cx, window| {
        // Have the child print the marker after the resize. Typing it into
        // the console would leave a draft and stop startup for another reason.
        let (spec, folder) = agent_that_writes("claude", "", "ready\r\n");
        let spec = spec
            .with_titles_of(Some("own".into()))
            .with_tmux_input(tmux_route())
            .with_startup_input("echo submitted")
            .with_submit(true);
        let (pane, session) = add_terminal(cx, window, spec);
        settle_size(cx, window, &session);
        std::fs::write(folder.join("ask"), "").unwrap();
        poll_drawn(cx, window, pane, "ready");
        assert!(!session.unsent_text());
        let before = session.prompt_input_rev();
        // Each longer than startup waits for quiet, and all its pauses after that.
        for title in [&split, &agent] {
            show_title(cx, &session, title);
            for _ in 0..160 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
            }
            assert_eq!(told(cx, window, "its task wasn't started"), 1, "{title}");
            assert_eq!(session.prompt_input_rev(), before);
            assert!(!session.has_submitted_turn());
        }
    });
}

/// Where tmux says that the client shows the agent's pane and nothing else.
const AGENTS_PANE: &str = "on.bottom.0.1.1.1/0.0.500.200.1.0.1.0.0:";

/// What `ctl show` answers.
fn shown(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) -> serde_json::Value {
    let show = Command::Show {
        agent: pane.to_string(),
        full: false,
    };
    window
        .update(cx, |app, _, cx| {
            let answer = app.control_command(show, None, None, cx);
            let super::Answer::Sessions(prepare) = answer else {
                panic!("show took no screen");
            };
            app.answer_sessions(prepare(), cx)
        })
        .unwrap()
}

/// The client may show another window or a split, and only a title says then that the agent
/// asks, or a card that can be the split's. That isn't enough to answer. A card in the agent's
/// own pane is. A marker of the preset's counts as before, where tmux doesn't tell the place or
/// shows the agent's pane there.
#[test]
fn a_question_in_tmux_is_answered_only_when_it_is_the_agents() {
    let here = AGENTS_PANE;
    let other_window = "on.bottom.0.1.2.1/0.0.500.200.0.0.1.0.0:";
    for (place, title, marked, card, answers) in [
        ("", true, false, false, false),
        ("", true, true, false, true),
        ("", false, false, true, false),
        // A popup isn't in the title.
        (here, true, false, false, false),
        (here, true, true, false, true),
        (here, false, false, true, true),
        (here, true, false, true, true),
        (other_window, true, true, false, false),
    ] {
        with_app_drawing(true, |cx, window| {
            let markers: &[&str] = if marked { &["1. No"] } else { &[] };
            let keys = if card {
                "\r\nPress enter to confirm or esc to cancel\r\n"
            } else {
                ""
            };
            let id = "00000000-0000-4000-8000-000000000001";
            let title = if title {
                format!("[ ! ] Action Required | {id}")
            } else {
                format!("{id} | Ready")
            };
            let (pane, session) = add_agent_in_tmux(cx, window, "codex", Some("own"), markers);
            pass_console_start(cx, window, pane, &session);
            let card = format!("\x1b[2J\x1b[HContinue?\r\n› 1. No\r\n  2. Yes\r\n{keys}");
            session.process_probe_output(card.as_bytes());
            // Muxel searches the screen for a marker every 50 ms at most.
            std::thread::sleep(Duration::from_millis(60));
            // What the agent's pane showed still holds while something covers it.
            for place in [here, place] {
                show_title(cx, &session, &format!("$1:own:{place}{title}"));
            }
            let shown = shown(cx, window, pane);
            assert_eq!(shown["agent"]["status"], "blocked");
            let options = shown["question"]["options"].as_array().map_or(0, Vec::len);
            assert_eq!(options, if answers { 2 } else { 0 }, "{place}: {shown}");
            let answered = ask(
                cx,
                window,
                Command::Answer {
                    agent: pane.to_string(),
                    option: "1".into(),
                    force: false,
                },
            );
            let mut response = None;
            poll_app(cx, |_| {
                response = answered.try_recv().ok();
                response.is_some()
            });
            // Only an answer that is let through gets as far as tmux, which finds no pane here.
            let code = answers.then_some(ErrorCode::TmuxPaneUnresolved);
            let response = response.unwrap();
            assert_eq!(response.code, code, "{place}: {title}{keys}: {response:?}");
            let told = response.error.unwrap_or_default();
            let advice = told.contains("to the front in tmux");
            assert_eq!(advice, !answers, "{place}: {title}{keys}: {told}");
        });
    }
}

/// A numbered list in Codex's input box looks like a question up to its last line, also while
/// the keyboard is in a split beside it.
#[test]
fn a_numbered_draft_in_codex_takes_no_answer() {
    let beside = AGENTS_PANE.replace(".1.0.1.0.0:", ".1.0.0.0.0:");
    assert_ne!(beside, AGENTS_PANE);
    for (place, last) in [
        (AGENTS_PANE, "Use Enter to submit the form."),
        (beside.as_str(), "Use Enter to submit the form."),
        (AGENTS_PANE, "Keyboard shortcuts │ Enter to submit"),
    ] {
        with_app_drawing(true, |cx, window| {
            let (pane, session) = add_agent_in_tmux(cx, window, "codex", Some("own"), &[]);
            pass_console_start(cx, window, pane, &session);
            let draft = format!("› 1. Add a name field.\r\n  2. Add a button.\r\n  {last}");
            session.process_probe_output(format!("\x1b[2J\x1b[H{draft}").as_bytes());
            // Muxel searches the screen for a marker every 50 ms at most.
            std::thread::sleep(Duration::from_millis(60));
            let id = "00000000-0000-4000-8000-000000000001";
            show_title(cx, &session, &format!("$1:own:{place}{id} | Ready"));
            let shown = shown(cx, window, pane);
            assert_ne!(shown["agent"]["status"], "blocked", "{place} {last}");
            let answered = ask(
                cx,
                window,
                Command::Answer {
                    agent: pane.to_string(),
                    option: "1".into(),
                    force: false,
                },
            );
            let mut response = None;
            poll_app(cx, |_| {
                response = answered.try_recv().ok();
                response.is_some()
            });
            // An answer that is let through gets as far as tmux, which finds no pane here.
            let response = response.unwrap();
            assert_ne!(response.code, Some(ErrorCode::TmuxPaneUnresolved));
            let told = response.error.unwrap_or_default();
            assert!(told.contains("isn't waiting on a question"), "{told}");
        });
    }
}

/// Where a split can be beside the card, its rows could be taken for a choice's. So choices are
/// read past a second row only in the agent's own pane.
#[test]
fn a_long_choice_in_tmux_is_read_in_the_agents_own_pane() {
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_agent_in_tmux(cx, window, "codex", Some("own"), &["Continue?"]);
        pass_console_start(cx, window, pane, &session);
        let choice = "› 1. Yes, and\r\n     do not\r\n     ask me\r\n     again\r\n";
        let card = format!("\x1b[2J\x1b[HContinue?\r\n{choice}  2. No\r\n");
        session.process_probe_output(card.as_bytes());
        let title = "[ ! ] Action Required | 00000000-0000-4000-8000-000000000001";
        let places: [(&str, &[&str]); 2] = [("", &["2"]), (AGENTS_PANE, &["1", "2"])];
        for (place, read) in places {
            // Muxel searches the screen for a marker every 50 ms at most.
            std::thread::sleep(Duration::from_millis(60));
            show_title(cx, &session, &format!("$1:own:{place}{title}"));
            let shown = shown(cx, window, pane);
            let options = shown["question"]["options"].as_array().unwrap();
            let keys: Vec<_> = options.iter().map(|o| o["key"].as_str().unwrap()).collect();
            assert_eq!(keys, read, "{place}: {shown}");
        }
    });
}

/// Closing its pane ends the tmux session, and somebody can have a split there. What the agent
/// opened itself and closed again doesn't count.
#[test]
fn a_finished_loop_stays_open_while_its_tmux_session_has_another_pane() {
    let title = |place: &str, title: &str| format!("$1:own:on.bottom.0.1.{place}:{title}");
    let (working, over) = ("⠂ Note", "✳ Note");
    let alone = "1.1/0.0.80.23.1.0.1.0.0";
    let split = "1.2/0.0.80.11.1.0.1.0.0";
    let other_window = "2.1/0.0.80.23.1.0.1.0.0";
    for (during, end, closes) in [
        (title(alone, working), title(alone, over), true),
        (title(split, working), title(split, over), false),
        (title(split, working), title(alone, over), true),
        (title(alone, working), title(other_window, over), false),
        // The agent has ended, and the split is what is left.
        (title(split, working), title("1.1/", ""), false),
        // tmux doesn't tell.
        ("$1:own:⠂ Note".into(), "$1:own:✳ Note".into(), true),
    ] {
        with_app_drawing(true, |cx, window| {
            let conversation = LaunchBinding::Known(Some(Uuid::new_v4().to_string()));
            let agent = agent_in_tmux("claude", Some("own"), &[]).with_binding(conversation);
            let (pane, session) = add_terminal(cx, window, agent);
            session.mark_turn_submitted();
            let check = |cx: &mut TestAppContext, sent: &str| {
                show_title(cx, &session, sent);
                window
                    .update(cx, |app, _, cx| {
                        let launch = LoopLaunch::Installed(session.id);
                        app.running_loops.entry(pane).or_insert_with(|| {
                            LoopRun::new(Uuid::new_v4(), launch, PostRunAction::Exit)
                        });
                        app.process_running_loops(cx);
                        let open = app.workspace.instance(pane).is_some();
                        (app.running_loops.contains_key(&pane), open)
                    })
                    .unwrap()
            };
            assert_eq!(check(cx, &during), (true, true), "{during}");
            assert_eq!(check(cx, &end), (false, !closes), "{during}, then {end}");
        });
    }
}

/// Once the session has ended, nothing runs in the split that its last title tells of.
#[test]
fn a_loop_closes_its_pane_once_its_tmux_session_has_ended_with_the_split_in_it() {
    with_app_drawing(true, |cx, window| {
        let conversation = LaunchBinding::Known(Some(Uuid::new_v4().to_string()));
        let agent = agent_in_tmux("claude", Some("own"), &[]).with_binding(conversation);
        let (pane, session) = add_terminal(cx, window, agent);
        session.mark_turn_submitted();
        show_title(
            cx,
            &session,
            "$1:own:on.bottom.0.1.1.2/0.0.80.11.1.0.1.0.0:⠂ Note",
        );
        let open = |cx: &mut TestAppContext, ended: bool| {
            window
                .update(cx, |app, _, cx| {
                    if ended {
                        app.session_left.insert(pane, SessionLeft::Ended);
                    }
                    app.process_running_loops(cx);
                    app.workspace.instance(pane).is_some()
                })
                .unwrap()
        };
        window
            .update(cx, |app, _, _| {
                let launch = LoopLaunch::Installed(session.id);
                let mut run = LoopRun::new(Uuid::new_v4(), launch, PostRunAction::Exit);
                run.in_tmux = true;
                app.running_loops.insert(pane, run);
            })
            .unwrap();
        assert!(open(cx, false), "it works");

        session.kill();
        poll_app(cx, |cx| {
            // The end of its output is read on a timer.
            cx.executor().advance_clock(Duration::from_millis(250));
            window
                .read_with(cx, |app, cx| {
                    app.terminal_view(pane).unwrap().read(cx).exited()
                })
                .unwrap()
        });
        assert!(session.has_other_tmux_panes(), "the last title stands");
        assert!(open(cx, false), "it may go on without this client");
        assert!(!open(cx, true));
    });
}

/// tmux can have another window in front when muxel attaches. The user sees that, so the pane
/// isn't loading any more.
#[test]
fn a_pane_has_loaded_when_tmux_shows_another_window() {
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_agent_in_tmux(cx, window, "codex", Some("own"), &[]);
        let view = window
            .read_with(cx, |app, _| app.terminal_view(pane).unwrap().clone())
            .unwrap();
        let away = "$1:own:on.bottom.0.1.1.1/0.0.80.23.0.0.1.0.0:Ready";
        show_title(cx, &session, away);
        assert!(!view.read_with(cx, |view, _| view.has_visible_content()));
        session.write_input(b"another window");
        poll_app(cx, |cx| {
            if session.output_unparsed() {
                cx.executor().advance_clock(Duration::from_millis(250));
            }
            view.read_with(cx, |view, _| view.has_visible_content())
        });
    });
}

/// After `/resume` the title names another conversation. Restart would open the old one, so
/// muxel asks the agent's pane, and doesn't take the title's word.
#[test]
fn another_conversation_in_a_tmux_title_has_the_pane_asked() {
    let [saved, resumed] = [1, 2].map(|n| format!("00000000-0000-4000-8000-00000000000{n}"));
    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_codex_in_tmux(cx, window);
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sessions = asked.clone();
        let _reader = inject_codex_tmux_title_reader(Arc::new(move |session, _| {
            sessions.lock().unwrap().push(session.to_string());
            None
        }));
        window
            .update(cx, |app, _, _| {
                app.terminal_launches.insert(pane, (Instant::now(), true));
                let instance = app.workspace.instance_mut(pane).unwrap();
                instance.preset = muxel_core::AgentPreset::codex().name;
                instance.use_tmux = true;
                instance.session_started = true;
                instance.session_id = Some(saved.clone());
                instance.tmux_session = Some("own".into());
                instance.tmux_socket = Some(muxel_core::tmux::Socket::Private);
            })
            .unwrap();
        let cases: [(String, &[&str]); 3] = [
            (format!("$1:own:{saved} | Ready"), &[]),
            // The client shows another session.
            (format!("$2:other:{resumed} | Ready"), &[]),
            // Its own was renamed. Another one can have the saved name now, but no other has
            // the number.
            (format!("$1:renamed:{resumed} | Ready"), &["$1"]),
        ];
        for (title, found) in cases {
            show_title(cx, &session, &title);
            window
                .update(cx, |app, _, cx| app.sync_provider_session_ids(cx))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(*asked.lock().unwrap(), found, "{title}");
        }
        window
            .read_with(cx, |app, _| {
                let instance = app.workspace.instance(pane).unwrap();
                assert_eq!(instance.session_id.as_ref(), Some(&saved));
            })
            .unwrap();
    });
}

/// tmux keeps the launch and the terminal binding across a Codex /resume.
#[test]
fn codex_background_tmux_resume_leaves_the_running_child_with_its_parent() {
    use super::send_check_tests::poll_codex;
    use muxel_core::recoverable_close::{CloseDecision, CloseEvidence, close_reason, decide};
    use serde_json::json;
    use std::fs;

    with_app_drawing(true, |cx, window| {
        let (pane, session) = add_codex_in_tmux(cx, window);
        let root = muxel_store::data_dir().unwrap();
        let home = root.join("home");
        let _home = super::super::claude_test_home(Some(home.clone()));
        let now = chrono::Local::now();
        let day = home
            .join(".codex/sessions")
            .join(now.format("%Y/%m/%d").to_string());
        fs::create_dir_all(&day).unwrap();
        let [a, b, child] = [1_u128, 2, 3].map(|n| {
            Uuid::from_u128(
                ((now.timestamp_millis() as u128) << 80) | 0x7000_8000_0000_0000_0000 | n,
            )
            .to_string()
        });
        let path = |id: &str| day.join(format!("rollout-{id}.jsonl"));
        for id in [&a, &b] {
            let header = json!({"type":"session_meta","payload":{"id":id,"cwd":root.join("quit-control-send")}});
            fs::write(path(id), format!("{header}\n")).unwrap();
        }
        let header = json!({"type":"session_meta","payload":{"id":child,"parent_thread_id":a}});
        let start = json!({"timestamp":now.to_rfc3339(),"type":"event_msg","payload":{"type":"task_started","turn_id":"helper"}});
        fs::write(path(&child), format!("{header}\n{start}\n")).unwrap();
        window
            .update(cx, |app, _, _| {
                app.terminal_launches.insert(pane, (Instant::now(), true));
                let instance = app.workspace.instance_mut(pane).unwrap();
                instance.program = Some("codex".into());
                instance.preset = muxel_core::AgentPreset::codex().name;
                instance.use_tmux = true;
                instance.session_started = true;
                instance.session_id = Some(a.clone());
                instance.session_path = Some(path(&a));
                instance.tmux_session = Some("own".into());
                instance.tmux_socket = Some(muxel_core::tmux::Socket::Private);
            })
            .unwrap();
        let binding = session.binding_revision();
        let resume = |cx: &mut TestAppContext, id: &str| {
            let title = format!("{id} | Ready");
            let _reader = inject_codex_tmux_title_reader(Arc::new(move |_, _| Some(title.clone())));
            show_title(cx, &session, &format!("$1:own:{id} | Ready"));
            window
                .update(cx, |app, _, cx| app.sync_provider_session_ids(cx))
                .unwrap();
            cx.run_until_parked();
            window
                .read_with(cx, |app, _| {
                    assert_eq!(
                        app.workspace.instance(pane).unwrap().session_id.as_deref(),
                        Some(id)
                    );
                })
                .unwrap();
            assert_eq!(session.binding_revision(), binding);
        };
        let turn = |cx: &mut TestAppContext, id: &str| {
            session.mark_prompt_submitted();
            show_title(cx, &session, &format!("$1:own:{id} | Working ⠋"));
            poll_codex(cx, window);
            show_title(cx, &session, &format!("$1:own:{id} | Ready"));
        };
        let read = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |app, cx| {
                    let view = app.terminals[&pane].read(cx);
                    (
                        view.runtime_snapshot().status,
                        view.background_work(),
                        app.close_facts(pane, cx),
                    )
                })
                .unwrap()
        };
        show_title(cx, &session, &format!("$1:own:{a} | Ready"));
        turn(cx, &a);
        let (status, work, close) = read(cx);
        assert_eq!(status, AgentStatus::Working);
        assert!(work.is_some_and(|work| work.subagents));
        assert_eq!(close.evidence, CloseEvidence::Background);

        resume(cx, &b);
        let (status, work, _) = read(cx);
        assert_eq!(work, None);
        assert_ne!(status, AgentStatus::Working, "B inherited A's wake grace");
        turn(cx, &b);
        let (status, work, close) = read(cx);
        assert_eq!(status, AgentStatus::Done);
        assert_eq!(work, None);
        assert_eq!(close.status, ctl::AgentState::Done);
        assert_ne!(close.evidence, CloseEvidence::Background);

        // A forwarded title alone still needs confirmation. With a direct
        // program report and one client, nothing should prompt on close.
        session.process_probe_output(b"\x1b]7501;state=done\x07");
        session.clear_bell();
        cx.run_until_parked();
        let (_, _, mut close) = read(cx);
        close.another_tmux_client = false;
        assert_eq!(close_reason(close), None);
        assert_eq!(decide(close, true), CloseDecision::Hold { forced: false });

        resume(cx, &a);
        assert_eq!(read(cx).1, None, "wait for A's log before reattaching");
        poll_codex(cx, window);
        assert!(read(cx).1.is_some_and(|work| work.subagents));
    });
}

#[test]
fn quit_refuses_an_answer_still_queued_behind_a_tmux_write() {
    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        let (started, in_flight) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = std::sync::Mutex::new(released);
        let route = TmuxInputRoute::new("muxel_fixture", true, move |args, _| {
            let command = if args[0] == "if-shell" {
                args.last().unwrap().split_whitespace().next().unwrap()
            } else {
                &args[0]
            };
            let stdout = match command {
                "list-panes" => "muxel_fixture:%7:1::3.4\n",
                "display-message" if args.last().unwrap().contains("session_id") => "$1 1\n",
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
        // The program asks, once the pane has its final size. Windows' console clears the screen
        // as it starts, and that can come after what a test puts there itself.
        let (spec, folder) =
            agent_that_writes("claude", "", "Continue?\r\n  1. Yes\r\n  2. No\r\n");
        let (pane, session) = add_terminal(cx, window, spec.with_tmux_input(route));
        settle_size(cx, window, &session);
        std::fs::write(folder.join("ask"), "").unwrap();
        poll_drawn(cx, window, pane, "2. No");
        // A reporting provider supplies its status as well. The console can keep that to itself.
        session.process_probe_output(b"\x1b]7501;state=blocked:kind=question\x07");
        session.clear_bell();
        cx.run_until_parked();
        window
            .read_with(cx, |app, cx| {
                let instance = app.workspace.instance(pane).unwrap();
                assert_eq!(
                    app.control_state(instance, cx),
                    Some(ctl::AgentState::Blocked)
                );
                let screen = app.terminal_view(pane).unwrap().read(cx).visible_text();
                let question = ctl::pending_question(&screen).expect("missing fixture question");
                assert!(question.options.iter().any(|option| option.key == "1"));
            })
            .unwrap();
        let first = session.control_write(ControlInput::Keys {
            keys: vec![ctl::Key::Char('x')],
            app_cursor: false,
        });
        in_flight.recv_timeout(Duration::from_secs(5)).unwrap();
        let answered = ask(
            cx,
            window,
            Command::Answer {
                agent: pane.to_string(),
                option: "1".into(),
                force: false,
            },
        );
        cx.run_until_parked();
        assert!(answered.try_recv().is_err(), "the answer was not queued");

        cx.dispatch_action(window.into(), Quit);
        cx.dispatch_action(window.into(), Quit);
        // Closing the release channel also unblocks the worker if the test panics.
        drop(release);
        let mut response = None;
        poll_app(cx, |_| {
            if response.is_none() {
                response = answered.try_recv().ok();
            }
            response.is_some() && !session.pending_tmux_input()
        });
        let response = response.unwrap();
        assert_eq!(response.code, Some(ErrorCode::Departing), "{response:?}");
        assert_eq!(response.pasted, None, "{response:?}");
        assert!(in_flight.try_recv().is_err(), "the answer reached tmux");
        drop(first);
    });
}
