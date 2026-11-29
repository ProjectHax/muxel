use super::popout_lifecycle_tests::with_app_drawing;
use super::{Quit, pending_input::PendingKind, register_actions};
use gpui::{AppContext as _, VisualTestContext};
use muxel_core::autopilot::{AutoAction, AutoContinue, PaneActivity};
use muxel_core::{Instance, PaneNode, Project};
use muxel_terminal::{AgentStatus, CommandSpec, TerminalLaunch, TerminalView};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[test]
fn empty_quit_dialog_keeps_its_heading_and_description() {
    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        window
            .update(cx, |app, _, _| {
                app.show_terms = false;
                app.show_workspace_selector = false;
            })
            .unwrap();
        cx.dispatch_action(window.into(), Quit);
        let mut visual = VisualTestContext::from_window(window.into(), &*cx);
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("Quit muxel?").is_some());
        assert!(
            visual
                .debug_bounds("Running terminals will be closed.")
                .is_some()
        );
        assert!(visual.debug_bounds("quit-pending-input").is_none());
    });
}

#[test]
fn tray_quit_exits_when_quiet_and_cannot_confirm_a_pending_input_dialog() {
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, window, cx| {
                app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
                assert!(app.confirm_quit);
                assert!(!app.show_quit_confirm);
            })
            .unwrap();
    });
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, window, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                let input = app
                    .pending_inputs
                    .begin(PendingKind::Dictation, None)
                    .unwrap();
                for _ in 0..2 {
                    app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
                    assert!(app.show_quit_confirm);
                    assert!(!app.confirm_quit);
                    assert!(!input.interrupted());
                }
            })
            .unwrap();
    });
}

#[test]
fn auto_continue_cannot_type_after_departure_starts() {
    with_app_drawing(false, |cx, window| {
        let (pane, view, session) = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                let pane = Uuid::new_v4();
                let spec = CommandSpec::program(
                    "cmd.exe",
                    ["/D", "/Q", "/C", "more"].map(String::from).to_vec(),
                )
                .with_status_program(Some("claude".into()));
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                let session = view.read(cx).session().clone();
                app.terminals.insert(pane, view.clone());
                (pane, view, session)
            })
            .unwrap();
        session.process_probe_output(
            b"\x1b]7501;state=idle\x07\x1b[2J\x1b[H3 pending, 1 completed\r\n",
        );
        // Reconcile the injected report with the view before running Auto.
        session.clear_bell();
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                let view = view.read(cx);
                assert!(matches!(
                    view.status(),
                    AgentStatus::Idle | AgentStatus::Done
                ));
                let screen = view.visible_text();
                assert!(screen.contains("3 pending, 1 completed"));
                let mut auto = AutoContinue::default();
                auto.enable();
                for _ in 0..16 {
                    if auto.clone().step(PaneActivity::Paused, &screen) != AutoAction::None {
                        break;
                    }
                    auto.step(PaneActivity::Paused, &screen);
                }
                assert_eq!(
                    auto.clone().step(PaneActivity::Paused, &screen),
                    AutoAction::Continue
                );
                app.auto.insert(pane, auto);
                app.interrupt_pending_input(cx);
                let before = session.input_rev();
                app.tick_auto_continue(cx);
                assert_eq!(session.input_rev(), before);
                assert!(!session.has_submitted_turn());
            })
            .unwrap();
    });
}

#[test]
fn quit_lists_startup_prompt_and_stops_it_before_typing() {
    with_app_drawing(true, |cx, window| {
        const STARTUP_DELAY: u32 = 4_000;
        cx.update(register_actions);
        let session = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                let root = muxel_store::data_dir().unwrap().join("quit-startup");
                std::fs::create_dir_all(&root).unwrap();
                let project = app.workspace.add_project(Project::new("startup", root));
                app.workspace.active_project = Some(project);
                let mut instance = Instance::shell(project);
                instance.custom_name = Some("Startup fixture".into());
                let pane = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
                let spec =
                    CommandSpec::program("cmd.exe", ["/D", "/Q", "/K"].map(String::from).to_vec())
                        .with_startup_input("echo startup")
                        .with_startup_delay(STARTUP_DELAY)
                        .with_submit(true);
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                let session = view.read(cx).session().clone();
                app.terminals.insert(pane, view);
                session
            })
            .unwrap();
        let before = session.input_rev();
        // Arm the configured delay without waiting for native PTY output.
        session.process_probe_output(b"fixture ready\r\n");
        cx.run_until_parked();
        cx.dispatch_action(window.into(), Quit);
        let mut visual = VisualTestContext::from_window(window.into(), &*cx);
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let listed = visual
            .debug_bounds("Startup prompt: Startup fixture")
            .is_some();
        cx.dispatch_action(window.into(), Quit);
        assert!(window.read_with(cx, |app, _| app.confirm_quit).unwrap());
        cx.executor()
            .advance_clock(Duration::from_millis(u64::from(STARTUP_DELAY) + 1_000));
        cx.run_until_parked();
        assert_eq!(
            session.input_rev(),
            before,
            "Quit let startup input through"
        );
        assert!(listed, "Quit did not list the startup prompt and its pane");
    });
}
