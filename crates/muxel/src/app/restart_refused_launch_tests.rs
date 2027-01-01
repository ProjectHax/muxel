use super::{UpdateState, control_api::ControlTurn, popout_lifecycle_tests::with_app};
use crate::update::RelaunchPlan;
use muxel_core::control::StartupTurnState;
use muxel_core::{AgentPreset, Instance, PaneNode, Project, TerminalLaunchReason};
use muxel_terminal::TerminalLaunch;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[test]
fn restart_failure_reopens_cancelled_argv_pane_without_its_task() {
    with_app(|cx, main| {
        const TASK: &str = "cancelled startup must stay cancelled";
        let (pane, meta, spec, size, signal) = main
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                let root = muxel_store::data_dir().unwrap().join("argv retry fixture");
                std::fs::create_dir_all(&root).unwrap();
                // A harmless native executable with the provider's basename
                // keeps both attempts on the same argv transport.
                let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
                let program = root.join("agy.exe");
                std::fs::copy(system.join("System32/cmd.exe"), &program).unwrap();
                let project = app
                    .workspace
                    .add_project(Project::new("Argv retry fixture", root.clone()));
                app.workspace.active_project = Some(project);
                let preset = AgentPreset::agy();
                app.presets.push(preset.clone());
                let mut instance = Instance::from_preset(project, &preset);
                instance.custom_name = Some("Argv startup".into());
                instance.program = Some(program.to_str().unwrap().to_owned());
                instance.args = ["/D", "/Q", "/K"].map(String::from).to_vec();
                instance.control_created = true;
                instance.control_prompt = true;
                instance.system_prompt = Some(TASK.into());
                instance.auto_submit = true;
                instance.use_tmux = false;
                let pane = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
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
                let signal = spec.startup_turn.as_ref().unwrap().signal();

                app.update_state = UpdateState::Ready {
                    plan: RelaunchPlan::Executable(root.join("missing replacement.exe")),
                    error: None,
                };
                app.apply_update_restart(cx);
                assert!(app.show_quit_confirm);
                app.confirm_quit_dialog(cx);
                assert!(app.restart_preparing);
                assert_eq!(signal.state(), StartupTurnState::Cancelled);
                (pane, meta, spec, size, signal)
            })
            .unwrap();

        let result = TerminalLaunch::spawn_for_instance(spec, size, pane);
        assert!(
            result
                .as_ref()
                .is_err_and(TerminalLaunch::is_startup_cancelled)
        );
        main.update(cx, |app, window, cx| {
            app.finish_terminal_spawn(meta, result, window, cx);
        })
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.executor().advance_clock(Duration::from_millis(40));
            cx.run_until_parked();
            let settled = main
                .read_with(cx, |app, _| {
                    matches!(&app.update_state, UpdateState::Ready { error: Some(_), .. })
                        && !app.terminal_launching.contains_key(&pane)
                })
                .unwrap();
            if settled {
                break;
            }
            assert!(Instant::now() < deadline, "failed Restart did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }

        let child = main
            .read_with(cx, |app, cx| {
                assert!(
                    matches!(&app.update_state, UpdateState::Ready { error: Some(message), .. }
                    if message.contains("The new version couldn't start")
                        && message.contains("Startup prompt: Argv startup"))
                );
                assert!(!app.confirm_quit);
                let view = app
                    .terminal_view(pane)
                    .expect("failed Restart left the cancelled argv pane empty");
                let view = view.read(cx);
                assert_eq!(view.launch_error(), None, "the retry installed a fallback");
                let session = view.session();
                assert!(!session.pending_startup_input());
                assert_eq!(session.input_rev(), 0);
                assert_eq!(signal.state(), StartupTurnState::Cancelled);
                session.child_pid().expect("the recovered pane has a child")
            })
            .unwrap();

        // Read the command line for the PID returned by ConPTY. This needs
        // no cooperation from the child and works before the pane renders.
        let query = format!(
            "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
             (Get-CimInstance Win32_Process -Filter 'ProcessId = {child}').CommandLine"
        );
        let output = crate::integrations::command("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &query])
            .output()
            .expect("query the recovered Windows child");
        assert!(
            output.status.success(),
            "could not read child argv: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let argv = String::from_utf8(output.stdout).expect("process command line is UTF-8");
        assert!(
            argv.to_ascii_lowercase().contains("agy.exe") && argv.contains("/K"),
            "the recovered child must be the native fixture: {argv:?}"
        );
        assert!(!argv.contains("--prompt-interactive"));
        assert!(!argv.contains(TASK));
    });
}

#[test]
fn restart_failure_retries_a_refused_restore_wave_launch() {
    with_app(|cx, window| {
        let (_hold, cleanup) = async_channel::bounded::<()>(1);
        let pane = window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                app.use_tmux = false;
                let root = muxel_store::data_dir().unwrap().join("restore fixture");
                std::fs::create_dir_all(&root).unwrap();
                let pid = app
                    .workspace
                    .add_project(Project::new("Restore fixture", root.clone()));
                app.workspace.active_project = Some(pid);
                let mut shell = Instance::shell(pid);
                shell.custom_name = Some("Restored shell".into());
                shell.program = Some("cmd.exe".into());
                shell.args = ["/D", "/Q", "/K"].map(String::from).to_vec();
                let pane = shell.id;
                app.workspace.add_instance(shell);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(pane));
                app.close_tmux_kills
                    .push(cx.background_executor().spawn(async move {
                        cleanup.recv().await.unwrap();
                    }));
                app.update_state = UpdateState::Ready {
                    plan: RelaunchPlan::Executable(root.join("missing replacement.exe")),
                    error: None,
                };
                app.begin_pending_restart(cx);
                pane
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                assert!(app.restart_preparing);
                // This is the step used for every terminal in a deferred
                // restore wave. Only its admission is refused.
                assert!(app.prepare_terminal_spawn(pane, window, cx).is_none());
                assert!(!app.terminal_launching.contains_key(&pane));
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_secs(11));

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.executor().advance_clock(Duration::from_millis(40));
            cx.run_until_parked();
            if window
                .read_with(cx, |app, _| app.terminals.contains_key(&pane))
                .unwrap()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the refused restore did not retry"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            window
                .read_with(cx, |app, _| {
                    matches!(&app.update_state, UpdateState::Ready { error: Some(message), .. }
                        if message.contains("cleanup") && message.contains("Deferred terminal launch: Restored shell"))
                        && !app.confirm_quit
                })
                .unwrap()
        );
    });
}

/// The settings Muse's hook goes in, or the preset, can change after the pane
/// was approved. A pane with nothing to pass on starts without the hook.
#[test]
fn a_pane_never_starts_without_its_callers_system_prompt() {
    with_app(|cx, main| {
        main.update(cx, |app, _, _| {
            app._status_timer = gpui::Task::ready(());
            app._update_timer = gpui::Task::ready(());
            let root = muxel_store::data_dir()
                .unwrap()
                .join("callers rules fixture");
            std::fs::create_dir_all(root.join("muse")).unwrap();
            let settings = root.join("muse/settings.json");
            std::fs::write(&settings, "not JSON").unwrap();
            let project = app
                .workspace
                .add_project(Project::new("Callers rules fixture", root.clone()));
            let mut preset = AgentPreset::muse();
            preset.program = Some(root.join("muse.exe").display().to_string());
            for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
                preset.env.push(muxel_core::EnvVar {
                    key: name.into(),
                    value: root.display().to_string(),
                });
            }
            let add = |app: &mut super::MuxelApp, preset: &AgentPreset, text: Option<String>| {
                let mut instance = Instance::from_preset(project, preset);
                instance.control_instructions = text;
                let pane = instance.id;
                app.workspace.add_instance(instance);
                pane
            };
            let ruled = add(app, &preset, Some("be terse".into()));
            let plain = add(app, &preset, None);
            let error = app.command_for(ruled, None).unwrap_err().to_string();
            assert!(error.contains("Muse wasn't started"), "{error}");
            assert!(app.command_for(plain, None).is_ok());
            std::fs::write(&settings, "{}").unwrap();
            assert!(app.command_for(ruled, None).is_ok());

            let mut claude = AgentPreset::claude();
            claude.program = Some(std::env::current_exe().unwrap().display().to_string());
            claude.args = vec!["x".repeat(32_000)];
            let ruled = add(app, &claude, Some("be terse".into()));
            let plain = add(app, &claude, None);
            let refused = app.command_for(ruled, None);
            assert!(refused.is_err());
            assert!(app.command_for(plain, None).is_ok());
        })
        .unwrap();
    });
}
