#![cfg(windows)]

use super::super::{MuxelApp, Quit, popout_lifecycle_tests::with_app_drawing, register_actions};
use gpui::{AppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use muxel_core::control::{self as ctl, Command, Endpoint, ErrorCode, Request, Response};
use muxel_core::{Instance, PaneNode, Project};
use muxel_terminal::{
    CommandSpec, ControlInput, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute,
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

fn add_terminal(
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

fn add_idle_workflow_author(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    let spec = CommandSpec::program(
        "cmd.exe",
        ["/D", "/Q", "/C", "more"].map(String::from).to_vec(),
    )
    .with_status_program(Some("claude".into()));
    let (pane, session) = add_terminal(cx, window, spec);
    session.process_probe_output(b"\x1b]7501;state=idle\x07\x1b[2J\x1b[HReady\r\n");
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

fn poll_app(cx: &mut TestAppContext, mut done: impl FnMut(&TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the control operation did not advance"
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

fn ask(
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
            add_shell(cx, window)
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

        cx.executor()
            .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
        cx.run_until_parked();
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
    with_app_drawing(true, |cx, window| {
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
        cx.executor()
            .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
        cx.run_until_parked();
        assert!(session.has_submitted_turn());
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
        let spec = CommandSpec::program(
            "cmd.exe",
            ["/D", "/Q", "/C", "more"].map(String::from).to_vec(),
        )
        .with_status_program(Some("claude".into()))
        .with_tmux_input(route);
        let (pane, session) = add_terminal(cx, window, spec);
        cx.run_until_parked();
        // A reporting provider supplies both its status and the visible choices.
        session.process_probe_output(
            b"\x1b[2J\x1b[HContinue?\r\n  1. Yes\r\n  2. No\r\n\x1b]7501;state=blocked:kind=question\x07",
        );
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
