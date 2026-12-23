use super::{ControlTurn, SentPrompt, Turn};
use crate::app::LaunchTicket;
use crate::app::restart_completion_tests::with_app;
use gpui::AppContext as _;
use muxel_core::control::{
    ANSWER_GRACE_MS, PromptOutcome, REPLY_GRACE_MS, StartupBlocker, StartupBlockerKind,
    StartupFailure, StartupTurnOwner, StartupTurnState,
};
use muxel_core::{
    AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef, TerminalLaunchReason,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};
use std::time::Instant;
use uuid::Uuid;

/// A startup task, and the launch that holds it, which was started with it
/// when `launched`.
fn owned_task(launched: bool) -> (ControlTurn, StartupTurnOwner) {
    let turn = ControlTurn::startup("exact first task".into());
    let owner = turn.startup.as_ref().unwrap().claim().unwrap();
    if launched {
        assert!(owner.argument_admitted());
        owner.argument_finished(Some(1));
    }
    (turn, owner)
}

/// Undo brings back the same agent, which can still run the task it was
/// launched with. Called lost, the task would be sent again and run twice.
#[test]
fn a_closed_pane_keeps_its_task_only_with_the_agent_undo_brings_back() {
    with_app(|cx, main| {
        main.update(cx, |app, window, cx| {
            let project = app
                .workspace
                .add_project(Project::new("startup", muxel_store::data_dir().unwrap()));
            let mut pane = |launched: bool, running: bool| {
                let instance = Instance::shell(project);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(iid));
                if running {
                    let args = ["/d", "/q", "/c", "more"].map(String::from).to_vec();
                    let spec = CommandSpec::program("cmd.exe", args);
                    let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                    app.terminals.insert(iid, view);
                }
                let (turn, owner) = owned_task(launched);
                app.control_turns.insert(iid, turn);
                let group = app.hold_closes(vec![(iid, false)], None, cx).unwrap();
                (iid, group, owner)
            };
            let (iid, group, held) = pane(true, true);
            let (_, _, untyped) = pane(false, true);
            let (_, _, launching) = pane(true, false);
            for owner in [&untyped, &launching] {
                assert_eq!(owner.signal().state(), StartupTurnState::Cancelled);
            }

            assert!(app.quit_pending_input_rows(cx).is_empty());
            app.undo_close(group, window, cx);
            let info = app.control_info_of(iid, 0, cx).unwrap();
            assert_eq!(info.startup_error, None);
            assert!(info.prompt_delivery.unwrap().prompt_pending);
            // Quitting now would lose the task, so it has to ask.
            let name = app.workspace.instance(iid).unwrap().display_name();
            let row = format!("Startup prompt: {name}");
            assert_eq!(app.quit_pending_input_rows(cx), [row]);
            held.argument_accepted(2, Uuid::nil());
            assert!(app.quit_pending_input_rows(cx).is_empty());
            let info = app.control_info_of(iid, 3, cx).unwrap();
            assert_eq!(
                info.prompt_delivery.unwrap().outcome,
                Some(PromptOutcome::Submitted)
            );
        })
        .unwrap();
    });
}

/// `keys` and `answer` can answer the card an agent holds its launch task
/// behind. The task then runs, so its record has to outlive them.
#[test]
fn answering_a_card_keeps_the_task_the_agent_was_launched_with() {
    with_app(|cx, main| {
        main.update(cx, |app, _, _| {
            const AT: i64 = 1_000_000;
            let answer = || {
                Some(Turn {
                    prompt: None,
                    grace_ms: ANSWER_GRACE_MS,
                    lead_ms: 0,
                })
            };
            let iid = Uuid::new_v4();
            let (turn, owner) = owned_task(true);
            app.control_turns.insert(iid, turn);
            owner.blocked(StartupBlocker {
                kind: StartupBlockerKind::FolderTrust,
                excerpt: "Trust this folder?".into(),
            });
            let delivery = |app: &crate::app::MuxelApp, now| {
                app.control_turns[&iid]
                    .prompt_delivery("pane", false, now)
                    .unwrap()
            };
            let card = Some(StartupBlockerKind::FolderTrust);
            assert_eq!(delivery(&*app, AT).blocked_by, card);

            app.note_control_turn(iid, answer(), AT);
            let answered = delivery(&*app, AT);
            assert!(answered.prompt_pending && answered.launched_with_task);
            assert_eq!(answered.blocked_by, None, "a wait starting now ends at it");
            let unmoved = delivery(&*app, AT + ANSWER_GRACE_MS);
            assert_eq!(unmoved.blocked_by, card, "the answer didn't take");
            // The login that follows it is another question.
            let login = StartupBlockerKind::Login;
            owner.blocked(StartupBlocker {
                kind: login,
                excerpt: "Sign in with ChatGPT".into(),
            });
            assert_eq!(delivery(&*app, AT).blocked_by, Some(login));
            owner.unblocked();
            owner.argument_accepted(AT + 1, Uuid::nil());
            let ran = delivery(&*app, AT + 1);
            assert_eq!(ran.outcome, Some(PromptOutcome::Submitted));

            // Another prompt takes the record over, and so do keys pressed over
            // a task muxel was still to type.
            for launched in [true, false] {
                let (turn, owner) = owned_task(launched);
                app.control_turns.insert(iid, turn);
                let turn = if launched {
                    Some(Turn {
                        prompt: Some(SentPrompt::to(Uuid::nil(), "another prompt".into())),
                        grace_ms: REPLY_GRACE_MS,
                        lead_ms: 0,
                    })
                } else {
                    answer()
                };
                app.note_control_turn(iid, turn, AT);
                assert!(app.control_turns[&iid].startup.is_none());
                assert_eq!(owner.signal().state(), StartupTurnState::Cancelled);
            }
        })
        .unwrap();
    });
}

/// The next agent in a pane never had the last one's task. A record that still
/// says the task went in lets a wait take the next agent's turn for it.
#[test]
fn another_launch_in_the_pane_ends_the_last_agents_startup_task() {
    with_app(|cx, main| {
        main.update(cx, |app, window, cx| {
            let root = muxel_store::data_dir().unwrap();
            let project = app.workspace.add_project(Project::new("startup", root));
            let unconfirmed = Some(PromptOutcome::Unconfirmed);
            for (launched, entered, failure, outcome) in [
                (
                    true,
                    false,
                    Some(StartupFailure::ArgumentUnconfirmed),
                    unconfirmed,
                ),
                (false, true, Some(StartupFailure::NotAccepted), unconfirmed),
                (false, true, None, unconfirmed),
                (false, false, None, Some(PromptOutcome::NotDelivered)),
            ] {
                for immediate in [true, false] {
                    let mut instance = Instance::shell(project);
                    // Refused past the point that ends the task, so nothing runs.
                    instance.literal_argv = immediate;
                    let iid = instance.id;
                    app.workspace.add_instance(instance);
                    let (turn, owner) = owned_task(launched);
                    app.control_turns.insert(iid, turn);
                    if entered {
                        owner.record_paste(true);
                        owner.enter_admitted(1);
                    }
                    if let Some(failure) = failure {
                        owner.fail(failure);
                    }
                    let restart = TerminalLaunchReason::Restart;
                    if immediate {
                        app.spawn_terminal_for(iid, restart, window, cx);
                    } else {
                        let ticket = app.reserve_admitted_spawn(iid, restart, window, cx);
                        assert!(ticket.is_some());
                    }
                    let turn = &app.control_turns[&iid];
                    let case = format!("{launched} {entered} {failure:?} {immediate}");
                    let error = turn.startup_error().expect(&case);
                    assert!(error.contains("restarted"), "{case}: {error}");
                    let delivery = turn.prompt_delivery("pane", false, 2).unwrap();
                    assert_eq!(delivery.outcome, outcome, "{case}");
                    let went_in = delivery.enter_admitted || delivery.launched_with_task;
                    assert!(!went_in, "{case}");
                }
            }
        })
        .unwrap();
    });
}

/// A pane that lost its connection comes back to the same agent in tmux. Called
/// lost, a task it is working on would be sent again. One that muxel had still to
/// type never went to it.
#[test]
fn a_pane_that_reconnects_to_tmux_keeps_the_task_its_agent_got() {
    with_app(|cx, main| {
        main.update(cx, |app, window, cx| {
            let host = RemoteHost::new("fixture", "unused.invalid");
            let mut project = Project::new("startup", muxel_store::data_dir().unwrap());
            project.remote = Some(RemoteRef {
                host_id: host.id,
                remote_root: "/fixture".into(),
            });
            app.remotes.push(host);
            let project = app.workspace.add_project(project);
            for entered in [true, false] {
                let mut instance = Instance::shell(project);
                instance.tmux_session = Some("kept".into());
                // Refused past the point that settles the task, so nothing runs.
                instance.literal_argv = true;
                let iid = instance.id;
                app.workspace.add_instance(instance);
                let (turn, owner) = owned_task(false);
                app.control_turns.insert(iid, turn);
                if entered {
                    owner.record_paste(true);
                    owner.enter_admitted(1);
                }
                app.spawn_terminal_for(iid, TerminalLaunchReason::Recovery, window, cx);
                let turn = &app.control_turns[&iid];
                assert_eq!(turn.startup_error().is_none(), entered);
                let delivery = turn.prompt_delivery("pane", false, 2).unwrap();
                assert_eq!(delivery.enter_admitted, entered);
            }
        })
        .unwrap();
    });
}

#[test]
fn quit_cancels_only_the_antigravity_startup_that_has_not_spawned() {
    with_app(|cx, main| {
        main.update(cx, |app, window, cx| {
            const TASK: &str = "first task from the controller";
            let root = muxel_store::data_dir().unwrap();
            std::fs::create_dir_all(&root).unwrap();
            let project = app.workspace.add_project(Project::new("startup", root));
            let preset = AgentPreset::agy();
            app.presets.push(preset.clone());
            let mut specs = Vec::new();
            for name in ["waiting for spawn", "launching child"] {
                let mut instance = Instance::from_preset(project, &preset);
                instance.custom_name = Some(name.into());
                instance.control_created = true;
                instance.control_prompt = true;
                instance.system_prompt = Some(TASK.into());
                instance.use_tmux = false;
                instance.auto_submit = true;
                let pane = instance.id;
                app.workspace.add_instance(instance);
                app.control_turns
                    .insert(pane, ControlTurn::startup(TASK.into()));
                let token = app
                    .reserve_admitted_spawn(pane, TerminalLaunchReason::NewPane, window, cx)
                    .unwrap();
                let (meta, spec, size) = app
                    .prepare_resolved_terminal_spawn(
                        pane,
                        token,
                        TerminalLaunchReason::NewPane,
                        None,
                        cx,
                    )
                    .unwrap();
                assert_eq!(spec.startup_argument.as_deref(), Some(TASK));
                specs.push((meta, spec, size));
            }

            let pending = app.quit_pending_input_rows(cx);
            assert_eq!(
                pending,
                [
                    "Startup prompt: launching child",
                    "Startup prompt: waiting for spawn"
                ]
            );
            let launched = specs[1].1.startup_turn.as_ref().unwrap();
            let mut fixture = specs[1].1.clone();
            fixture.program = "cmd.exe".into();
            fixture.args = vec!["/C".into(), "exit".into()];
            let child = muxel_terminal::TerminalLaunch::spawn(fixture, specs[1].2)
                .expect("harmless test child spawned");
            assert_eq!(
                app.quit_pending_input_rows(cx),
                ["Startup prompt: waiting for spawn"]
            );
            assert!(
                app.restart_question_rows(cx)
                    .iter()
                    .any(|row| { row == "launching child: Terminal may have work in progress" })
            );
            let cancelled = app.interrupt_pending_input(cx);
            assert_eq!(cancelled, ["Startup prompt: waiting for spawn"]);
            let pending = specs[0].1.startup_turn.as_ref().unwrap();
            assert_eq!(pending.signal().state(), StartupTurnState::Cancelled);
            assert!(matches!(
                launched.signal().state(),
                StartupTurnState::AwaitingAcceptance(_)
            ));
            drop(child);
            let (meta, mut spec, size) = specs.remove(0);
            // Exercise the real launch and completion path without invoking a provider.
            spec.program = "cmd.exe".into();
            spec.args = vec!["/C".into(), "exit".into()];
            let pane = meta.instance_id;
            let result = muxel_terminal::TerminalLaunch::spawn_for_instance(spec, size, pane);
            assert!(result.is_err());
            app.finish_terminal_spawn(meta, result, window, cx);
            assert!(!app.terminal_launching.contains_key(&pane));
            assert!(!app.terminals.contains_key(&pane));
            assert!(!app.failed_launches.contains_key(&pane));
        })
        .unwrap();
    });
}

#[test]
fn restart_accounts_for_antigravity_startup_until_child_launch_with_unresolved_spawn() {
    with_app(|cx, main| {
        main.update(cx, |app, _, cx| {
            let project = app
                .workspace
                .add_project(Project::new("startup", muxel_store::data_dir().unwrap()));
            let instance = Instance::from_preset(project, &AgentPreset::agy());
            let pane = instance.id;
            app.workspace.add_instance(instance);
            let signal = muxel_core::control::StartupTurn::default();
            let owner = signal.claim().unwrap();
            app.terminal_launching.insert(
                pane,
                LaunchTicket {
                    token: 17,
                    reason: TerminalLaunchReason::NewPane,
                    since: Instant::now(),
                    startup: Some(owner.clone()),
                    pending_startup: Some(true),
                    suppress_startup: false,
                },
            );
            app.restart_question = Some(app.restart_question_rows(cx));
            app.show_quit_confirm = true;
            assert!(owner.argument_admitted());
            app.confirm_quit_dialog(cx);
            assert!(app.show_quit_confirm);
            assert!(app.restart_question.is_some());
            assert!(!app.pending_inputs.departing());

            owner.argument_finished(None);
            assert_eq!(signal.state(), StartupTurnState::Cancelled);
            assert!(
                !app.restart_question_rows(cx)
                    .iter()
                    .any(|row| { row.contains("Terminal may have work in progress") })
            );
        })
        .unwrap();
    });
}

#[test]
fn retained_tmux_reservation_claims_the_first_task_once_for_its_generation() {
    with_app(|cx, main| {
        main.update(cx, |app, _, _| {
            let iid = Uuid::new_v4();
            let turn = ControlTurn::startup("exact first task".into());
            let signal = turn.startup.as_ref().unwrap().clone();
            app.control_turns.insert(iid, turn);
            app.terminal_launching.insert(
                iid,
                LaunchTicket {
                    token: 17,
                    reason: TerminalLaunchReason::NewPane,
                    since: Instant::now(),
                    startup: None,
                    pending_startup: None,
                    suppress_startup: false,
                },
            );
            app.claim_reserved_control_startup(iid, 16);
            assert!(app.terminal_launching[&iid].startup.is_none());
            assert_eq!(signal.state(), StartupTurnState::Pending);

            app.claim_reserved_control_startup(iid, 17);
            assert!(
                app.terminal_launching[&iid]
                    .startup
                    .as_ref()
                    .unwrap()
                    .is_pending()
            );
            app.claim_reserved_control_startup(iid, 17);
            assert_eq!(
                signal.state(),
                StartupTurnState::Pending,
                "claiming an already owned task again would cancel it"
            );
            assert_eq!(app.terminal_launching[&iid].token, 17);

            app.terminal_launching.remove(&iid);
            assert_eq!(signal.state(), StartupTurnState::Cancelled);
        })
        .unwrap();
    });
}

#[test]
fn retained_reservation_refusal_cancels_its_unclaimed_task_before_preparation() {
    with_app(|cx, main| {
        main.update(cx, |app, _, cx| {
            let project = app.workspace.add_project(Project::new(
                "literal conversion",
                muxel_store::data_dir().unwrap(),
            ));
            let mut instance = Instance::from_preset(project, &AgentPreset::codex());
            instance.literal_argv = true;
            let iid = instance.id;
            app.workspace.add_instance(instance);
            let turn = ControlTurn::startup("exact first task".into());
            let signal = turn.startup.as_ref().unwrap().clone();
            app.control_turns.insert(iid, turn);
            app.terminal_launching.insert(
                iid,
                LaunchTicket {
                    token: 17,
                    reason: TerminalLaunchReason::Restore,
                    since: Instant::now(),
                    startup: None,
                    pending_startup: None,
                    suppress_startup: false,
                },
            );

            assert!(
                app.prepare_reserved_terminal_spawn(iid, 17, TerminalLaunchReason::Restore, cx)
                    .is_none()
            );
            assert_eq!(signal.state(), StartupTurnState::Cancelled);
            assert!(!app.terminal_launching.contains_key(&iid));
            assert!(app.terminals.is_empty());
        })
        .unwrap();
    });
}

#[test]
fn tmux_preparation_failure_cancels_a_task_before_or_after_claiming_it() {
    with_app(|cx, main| {
        main.update(cx, |app, _, _| {
            for claimed in [false, true] {
                let iid = Uuid::new_v4();
                let turn = ControlTurn::startup("exact first task".into());
                let signal = turn.startup.as_ref().unwrap().clone();
                app.control_turns.insert(iid, turn);
                let startup = claimed.then(|| app.claim_control_startup(iid).unwrap());
                app.terminal_launching.insert(
                    iid,
                    LaunchTicket {
                        token: 17,
                        reason: TerminalLaunchReason::NewPane,
                        since: Instant::now(),
                        startup,
                        pending_startup: None,
                        suppress_startup: false,
                    },
                );
                app.fail_tmux_launch(iid, "owner preparation refused".into());
                assert_eq!(signal.state(), StartupTurnState::Cancelled);
                assert!(!app.terminal_launching.contains_key(&iid));
                assert_eq!(app.failed_launches[&iid], "owner preparation refused");
                assert!(app.terminals.is_empty());
            }
        })
        .unwrap();
    });
}

/// A ctl task's Codex launch skips the update check exactly when that launch
/// carries the task: through `command_for`, the final spec, where the
/// owner decides. One whose owner a restart lost, a cancelled one and one
/// another launch already claimed carry nothing and keep the check.
#[test]
fn a_ctl_task_reaches_codex_argv_only_through_its_owner() {
    with_app(|cx, main| {
        main.update(cx, |app, _, _| {
            let pid = app
                .workspace
                .add_project(Project::new("ctl task", muxel_store::data_dir().unwrap()));
            let project = app.workspace.project(pid).unwrap().clone();
            const TASK: &str = "Fix the flaky test";
            const SKIP: &[&str] = &["check_for_update_on_startup=false"];
            let mut pane = || {
                let mut instance = muxel_core::control::NewOptions {
                    prompt: Some(TASK.into()),
                    ..Default::default()
                }
                .instance(&project, &[AgentPreset::codex()], 0)
                .unwrap();
                instance.use_tmux = false;
                let iid = instance.id;
                app.workspace.add_instance(instance);
                iid
            };
            let (owned, lost, cancelled, taken, reserved) =
                (pane(), pane(), pane(), pane(), pane());
            for iid in [owned, cancelled, taken, reserved] {
                app.control_turns
                    .insert(iid, ControlTurn::startup(TASK.into()));
            }
            let signal = |app: &crate::app::MuxelApp, iid| {
                app.control_turns[&iid].startup.as_ref().unwrap().clone()
            };
            signal(&*app, cancelled).cancel();
            let elsewhere = signal(&*app, taken).claim().unwrap();
            let owner = signal(&*app, reserved).claim();
            app.terminal_launching.insert(
                reserved,
                LaunchTicket {
                    token: 1,
                    reason: TerminalLaunchReason::NewPane,
                    since: Instant::now(),
                    startup: owner,
                    pending_startup: None,
                    suppress_startup: false,
                },
            );
            let cases: [(&str, Uuid, Option<&str>, &[&str]); 5] = [
                ("owned", owned, Some(TASK), SKIP),
                ("its owner lost to a restart", lost, None, &[]),
                ("cancelled", cancelled, None, &[]),
                ("claimed by another launch", taken, None, &[]),
                ("owned by its reservation", reserved, Some(TASK), SKIP),
            ];
            for (case, iid, task, settings) in cases {
                let (spec, _) = app.command_for(iid, None).unwrap();
                assert_eq!(
                    spec.startup_argument.as_deref(),
                    task,
                    "{case}: the task in argv"
                );
                assert_eq!(spec.startup_input, None, "{case}: a task typed as well");
                assert_eq!(spec.submit, task.is_some(), "{case}: its owner");
                let set: Vec<&str> = spec
                    .args
                    .iter()
                    .map(String::as_str)
                    .filter(|arg| arg.contains("check_for_update_on_startup"))
                    .collect();
                assert_eq!(set, settings, "{case}: the update check's settings in argv");
            }
            drop(elsewhere);
        })
        .unwrap();
    });
}
