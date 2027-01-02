#![cfg(windows)]

use super::control_api::request_tests::ask;
use super::pending_quit_tests::wait_for_enter;
use super::popout_lifecycle_tests::{in_order, with_app, with_app_drawing_in};
use super::{
    ConfirmAction, EditorSnapshot, Instance, MuxelApp, NotifKind, Project, SaveTarget, Workspace,
    WorkspaceMeta,
};
use gpui::{
    AppContext, Context, Entity, Focusable, Modifiers, TestAppContext, VisualTestContext, Window,
    WindowHandle,
};
use muxel_core::control::ErrorCode;
use muxel_core::sound_alert::AlertSound;
use muxel_core::{LeafData, PaneNode, SplitDirection, Worktree, add_tab};
use muxel_terminal::{
    AgentStatus, CommandSpec, TerminalLaunch, TerminalSession, TerminalStatusReason, TerminalView,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

/// Keep the original process handle: an unrelated process reusing its PID must
/// never count as either survival or successful teardown of this fixture.
struct OwnedChild {
    session: Arc<TerminalSession>,
    process: HANDLE,
}

impl OwnedChild {
    fn new(session: Arc<TerminalSession>) -> Self {
        // SAFETY: the session owns the process just spawned by this fixture.
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                false,
                session.child_pid().expect("owned fixture child PID"),
            )
        }
        .expect("retain owned fixture process handle");
        Self { session, process }
    }

    fn exited(&self) -> bool {
        // SAFETY: this handle stays open until the guard is dropped.
        let status = unsafe { WaitForSingleObject(self.process, 0) };
        if status == WAIT_OBJECT_0 {
            true
        } else {
            assert_eq!(status, WAIT_TIMEOUT, "query owned fixture process");
            false
        }
    }

    fn terminate(&self, exit_code: u32) {
        // SAFETY: this is the retained handle of this fixture's own child.
        // Selecting its actual OS exit code exercises both clean and abnormal
        // exit paths without changing TerminalView's runtime fields.
        unsafe { TerminateProcess(self.process, exit_code) }.expect("terminate owned fixture");
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.session.kill();
        // SAFETY: this guard exclusively owns this retained process handle.
        let _ = unsafe { CloseHandle(self.process) };
    }
}

fn project(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    window
        .update(cx, |app, _, _| {
            let root = muxel_store::data_dir()
                .unwrap()
                .join(Uuid::new_v4().to_string());
            std::fs::create_dir_all(&root).unwrap();
            let pid = app
                .workspace
                .add_project(Project::new("close lifecycle", root));
            app.workspace.active_project = Some(pid);
            app.current_workspace = Some(Uuid::new_v4());
            app.use_tmux = false;
            app.use_worktree = false;
            app.settings.control_enabled = true;
            app.settings.control_allow_shells = true;
            app.settings.confirm_close_terminal = true;
            pid
        })
        .unwrap()
}

fn terminal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
) -> (Uuid, Entity<TerminalView>, OwnedChild) {
    let args = ["/d", "/q", "/c", "more"].map(str::to_string).to_vec();
    terminal_with_spec(cx, window, pid, CommandSpec::program("cmd.exe", args))
}

/// One in a tmux session. Nothing can be typed in it here.
fn tmux_terminal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
) -> (Uuid, Entity<TerminalView>, OwnedChild) {
    let args = ["/d", "/q", "/c", "more"].map(str::to_string).to_vec();
    let route = muxel_terminal::TmuxInputRoute::new("fixture", false, |_, _| {
        Err(std::io::Error::other("nothing is typed here"))
    });
    let spec = CommandSpec::program("cmd.exe", args).with_tmux_input(route);
    terminal_with_spec(cx, window, pid, spec)
}

fn terminal_with_spec(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    spec: CommandSpec,
) -> (Uuid, Entity<TerminalView>, OwnedChild) {
    window
        .update(cx, |app, window, cx| {
            let mut instance = Instance::shell(pid);
            instance.program = Some(spec.program.clone());
            instance.args = spec.args.clone();
            let iid = instance.id;
            let launch =
                TerminalLaunch::spawn(spec, (80, 24)).expect("spawn owned waiting command");
            let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
            let child = OwnedChild::new(view.read(cx).session().clone());
            app.workspace.add_instance(instance);
            let project = app.workspace.project_mut(pid).unwrap();
            if let Some(anchor) = project.first_instance() {
                assert!(add_tab(&mut project.layout, anchor, iid));
            } else {
                project.layout = Some(PaneNode::leaf(iid));
            }
            app.terminals.insert(iid, view.clone());
            app.active_instance = Some(iid);
            assert!(!child.exited(), "fixture must start alive");
            (iid, view, child)
        })
        .unwrap()
}

#[test]
fn restart_lists_an_unmarked_childless_cmd_with_its_close_reason() {
    use muxel_core::recoverable_close::CloseEvidence;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let spec = CommandSpec::program("cmd.exe", ["/d", "/q", "/k"].map(String::from).to_vec());
        let (iid, view, child) = terminal_with_spec(cx, window, pid, spec);
        // SET /P waits for input inside cmd.exe, with no child or prompt mark.
        child
            .session
            .try_write_input(
                b"@set \"marker=MUXEL_BUILTIN\"\r@set /p \"answer=%marker%_WAITING\"\r",
            )
            .unwrap();
        wait_for_view(cx, window, &view, |view| {
            view.visible_text().contains("MUXEL_BUILTIN_WAITING")
        });
        window
            .update(cx, |app, _, cx| {
                let facts = app.close_facts(iid, cx);
                assert_eq!(facts.shell_child, Some(false));
                assert_eq!(facts.evidence, CloseEvidence::UnmarkedPrompt);
                let name = app
                    .workspace
                    .instance(iid)
                    .unwrap()
                    .display_name()
                    .to_owned();
                let rows = app.restart_question_rows(cx);
                app.request_close_instance(iid, cx);
                assert!(app.is_closing(iid));
                assert!(app.confirm.is_none());
                let (chip, _) = app.close_chip_text(app.close_groups.last().unwrap());
                let (_, reason) = chip
                    .rsplit_once(" · ")
                    .expect("Close chip should give a reason");
                assert_eq!(reason, "unmarked prompt");
                let expected = format!("{name}: {reason}");
                assert!(
                    rows.contains(&expected),
                    "Restart should list the unmarked cmd pane as {expected:?}, got {rows:?}"
                );
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn restart_lists_an_agent_that_resumes_during_undo() {
    use muxel_core::recoverable_close::CloseStage;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (iid, view, child) =
            title_terminal(cx, window, pid, "Resuming Restart fixture", "Ready");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                request_quiet_departure_close(app, iid, cx);
                assert!(app.restart_question_rows(cx).is_empty());
            })
            .unwrap();
        child
            .session
            .process_probe_output(b"\x1b]0;Resuming Restart fixture | Working\x07");
        child.session.clear_bell();
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        window
            .update(cx, |app, _, cx| {
                assert_eq!(app.close_groups[0].stage(), CloseStage::CountingDown);
                assert!(!app.closing[&iid].forced);
                let rows = app.restart_question_rows(cx);
                assert_eq!(rows, ["Resuming Restart fixture: turn in progress"]);
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn restart_now_checks_the_start_before_finishing_a_close() {
    // The old restart called process::exit(0), which also makes a test binary
    // look successful. Require the child to reach its final assertion.
    const RECEIPT: &str = "MUXEL_TEST_UPDATE_RESTART_RECEIPT";
    let Some(receipt) = std::env::var_os(RECEIPT) else {
        let run = Uuid::new_v4();
        let root = std::env::temp_dir().join(format!("muxel-restart-{run}"));
        std::fs::create_dir(&root).unwrap();
        let _temp = super::codex_capture_tests::TempRoot(root.clone());
        let image_name = format!("staged update {run}");
        let receipt = root.join(&image_name);
        let output = muxel_core::child_env::command(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("app::recoverable_close_tests::restart_now_checks_the_start_before_finishing_a_close")
            .arg("--nocapture")
            .env(RECEIPT, &receipt)
            .env(muxel_store::USER_DATA_DIR_ENV, &root)
            .output()
            .unwrap();
        // The launcher detaches the replacement. Wait for this fixture's
        // uniquely named process before TempRoot removes its executable.
        if receipt.with_extension("exe").is_file() {
            let wait = muxel_core::child_env::command("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Diagnostics.Process]::GetProcessesByName($env:MUXEL_TEST_UPDATE_NAME) | Wait-Process -Timeout 10 -ErrorAction Stop",
                ])
                .env("MUXEL_TEST_UPDATE_NAME", image_name)
                .status()
                .unwrap();
            assert!(wait.success(), "replacement did not exit");
        }
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            receipt.is_file(),
            "Restart exited the process before orderly shutdown"
        );
        return;
    };

    let update = Path::new(&receipt).with_extension("exe");
    with_app_drawing_in(in_order, true, |cx, window| {
        let pid = project(cx, window);
        window
            .update(cx, |app, _, _| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
            })
            .unwrap();
        let (pane, child) = quiet_departure_terminal(cx, window, pid);
        let (gate, waiting) = async_channel::bounded::<()>(1);
        let (failed_gate, waiting_to_fail) = async_channel::bounded::<()>(1);
        let (doc, endpoint) = window
            .update(cx, |app, _, cx| {
                request_quiet_departure_close(app, pane, cx);
                assert!(app.closing_until(pane).is_some());
                let doc = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                assert!(
                    muxel_store::load_workspace_from(&doc)
                        .unwrap()
                        .project(pid)
                        .unwrap()
                        .instances()
                        .contains(&pane)
                );
                app.workspace.project_mut(pid).unwrap().name = "last save".into();
                let (tx, _rx) = async_channel::bounded(1);
                app.control = Some(crate::control::Server::start(tx).unwrap());
                let endpoint = muxel_store::data_dir()
                    .unwrap()
                    .join(muxel_core::control::ENDPOINT_FILE);
                assert!(endpoint.is_file());
                app.update_state = super::UpdateState::Ready {
                    plan: crate::update::RelaunchPlan::Executable(update.clone()),
                    error: None,
                };
                app.close_tmux_kills
                    .push(cx.background_executor().spawn(async move {
                        waiting_to_fail.recv().await.unwrap();
                    }));
                app.show_update_modal = true;
                (doc, endpoint)
            })
            .unwrap();
        super::restart_pending_tests::restart(cx, window);
        let (remaining, late_pane) = window
            .update(cx, |app, _, cx| {
                assert!(app.restart_preparing);
                let remaining = app.close_groups[0].countdown_remaining(Instant::now());
                // A close admitted after Restart's initial pause needs its
                // own full duration when the attempt fails.
                let late = Instance::shell(pid);
                let late_pane = late.id;
                app.workspace.add_instance(late);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(late_pane));
                let late_group = app.hold_closes(vec![(late_pane, false)], None, cx).unwrap();
                let after_deadline = app.close_groups[1].deadline + Duration::from_secs(1);
                app.expire_closes(after_deadline, cx);
                assert!(
                    app.closing_until(pane).is_some(),
                    "Undo expired during Restart"
                );
                assert_eq!(
                    app.close_groups[0].countdown_remaining(after_deadline),
                    remaining,
                    "Restart consumed some of the Undo countdown",
                );
                let late_group = app
                    .close_groups
                    .iter()
                    .find(|g| g.id == late_group)
                    .unwrap();
                assert!(app.closing_until(late_pane).is_some());
                assert_eq!(
                    late_group.countdown_remaining(after_deadline),
                    super::recoverable_close::CLOSE_GRACE
                );
                (remaining, late_pane)
            })
            .unwrap();
        failed_gate.send_blocking(()).unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                let super::UpdateState::Ready {
                    error: Some(message),
                    ..
                } = &app.update_state
                else {
                    panic!("a failed start should offer Restart again and explain why");
                };
                assert!(message.contains(update.to_str().unwrap()), "{message}");
                assert!(app.show_update_modal);
                assert!(!app.confirm_quit);
                let group = &app.close_groups[0];
                let now = Instant::now();
                assert!(app.closing_until(pane).is_some(), "Undo did not resume");
                assert!(group.countdown_remaining(now) <= remaining);
                assert!(group.countdown_remaining(group.deadline).is_zero());
                let late_group = &app.close_groups[1];
                assert!(late_group.members.contains(&late_pane));
                assert!(app.closing_until(late_pane).is_some());
                assert!(late_group.countdown_remaining(now) > Duration::from_secs(14));
                assert!(
                    late_group
                        .countdown_remaining(late_group.deadline)
                        .is_zero()
                );
                assert!(!child.exited());
                // Supply a short-lived native executable at the same path, then retry.
                let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
                std::fs::copy(system.join("System32/where.exe"), &update).unwrap();
                app.close_tmux_kills
                    .push(cx.background_executor().spawn(async move {
                        waiting.recv().await.unwrap();
                    }));
            })
            .unwrap();
        super::restart_pending_tests::restart(cx, window);
        window
            .update(cx, |app, _, _| {
                assert!(!app.confirm_quit, "Restart started before cleanup finished");
                app.workspace.project_mut(pid).unwrap().name = "saved after cleanup".into();
            })
            .unwrap();
        gate.send_blocking(()).unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        assert!(window.read_with(cx, |app, _| app.confirm_quit).unwrap());
        let saved = muxel_store::load_workspace_from(&doc).unwrap();
        assert_eq!(saved.project(pid).unwrap().name, "saved after cleanup");
        assert!(saved.instance(pane).is_none());
        window
            .update(cx, |app, _, _| {
                app.workspace.project_mut(pid).unwrap().name = "after relaunch".into();
                app.persist();
            })
            .unwrap();
        wait_for_exit(cx, &child);
        assert!(endpoint.is_file());
        cx.quit();
        assert!(!endpoint.exists());
        let reopened = muxel_store::load_workspace_from(&doc).unwrap();
        assert!(reopened.instance(pane).is_none());
        assert_eq!(reopened.project(pid).unwrap().name, "saved after cleanup");
    });
    std::fs::write(receipt, "").unwrap();
}

fn wait_for_exit(cx: &mut TestAppContext, child: &OwnedChild) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if child.exited() {
            return;
        }
        assert!(Instant::now() < deadline, "held process was not finalized");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn powershell_programs() -> impl Iterator<Item = PathBuf> {
    let system_root = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"));
    let desktop = system_root.join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let program_files = PathBuf::from(std::env::var_os("ProgramFiles").expect("ProgramFiles"));
    let modern = program_files.join("PowerShell/7/pwsh.exe");
    std::iter::once(desktop).chain(modern.is_file().then_some(modern))
}

fn with_interactive_powershell(
    test: impl Fn(&mut TestAppContext, WindowHandle<MuxelApp>, Uuid, &Entity<TerminalView>, &OwnedChild),
) {
    for program in powershell_programs() {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (iid, view, process) = window
                .update(cx, |app, window, cx| {
                    let root = &app.workspace.project(pid).unwrap().root_path;
                    let mut instance = Instance::shell(pid);
                    let program = program.to_str().expect("PowerShell executable path");
                    instance.program = Some(program.into());
                    instance.args = vec!["-NoLogo".into(), "-NoProfile".into()];
                    let mut spec = CommandSpec::program(program, instance.args.clone());
                    spec.env
                        .push(("APPDATA".into(), root.to_string_lossy().into_owned()));
                    let iid = instance.id;
                    let launch = TerminalLaunch::spawn(spec, (120, 24)).unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                    let process = OwnedChild::new(view.read(cx).session().clone());
                    app.workspace.add_instance(instance);
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                    app.active_instance = Some(iid);
                    app.terminals.insert(iid, view.clone());
                    app._status_timer = gpui::Task::ready(());
                    (iid, view, process)
                })
                .unwrap();
            wait_for_view(cx, window, &view, |view| {
                view.visible_text().trim_end().ends_with('>')
            });
            test(cx, window, iid, &view, &process);
        });
    }
}

#[test]
fn interactive_powershell_idle_close_enters_undo() {
    use muxel_core::recoverable_close::CloseEvidence;
    with_interactive_powershell(|cx, window, iid, _, process| {
        window
            .update(cx, |app, window, cx| {
                let evidence = app.close_facts(iid, cx).evidence;
                app.request_close_instance(iid, cx);
                assert!(
                    app.is_closing(iid),
                    "the idle PowerShell close should go straight to Undo with prompt evidence, got {evidence:?}"
                );
                assert_eq!(evidence, CloseEvidence::ShellPrompt);
                assert!(app.confirm.is_none());
                assert!(!app.closing[&iid].forced);
                app.undo_latest_close(window, cx);
                assert!(!app.is_closing(iid));
                assert!(!process.exited());
            })
            .unwrap();
    });
}

fn assert_powershell_close_asks(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    iid: Uuid,
) {
    window
        .update(cx, |app, _, cx| {
            app.request_close_instance(iid, cx);
            assert!(matches!(
                app.confirm.as_ref().map(|pending| &pending.action),
                Some(ConfirmAction::CloseBatch(ids)) if ids == &[iid]
            ));
            assert!(!app.is_closing(iid));
        })
        .unwrap();
}

#[test]
fn interactive_powershell_cmdlet_after_transient_prompt_still_asks() {
    with_interactive_powershell(|cx, window, iid, view, process| {
        process.session.write_input(
            concat!(
                "Import-Module PSReadLine -ErrorAction Stop; ",
                "Set-PSReadLineOption -HistorySaveStyle SaveNothing; ",
                "Set-PSReadLineKeyHandler -Key Enter -ScriptBlock { ",
                "[Microsoft.PowerShell.PSConsoleReadLine]::InvokePrompt(); ",
                "[Microsoft.PowerShell.PSConsoleReadLine]::AcceptLine() } -ErrorAction Stop; ",
                "'TRANSIENT' + 'READY'\r",
            )
            .as_bytes(),
        );
        wait_for_view(cx, window, view, |view| {
            let text = view.visible_text();
            text.contains("TRANSIENTREADY") && text.trim_end().ends_with('>')
        });
        let before = process.session.shell_close_reading().marks;
        // Start-Sleep runs in this PowerShell; no child process exposes it.
        process
            .session
            .write_input(b"'CMDLET' + 'RUNNING'; Start-Sleep -Seconds 60\r");
        wait_for_view(cx, window, view, |view| {
            view.visible_text().contains("CMDLETRUNNING")
        });
        let running = process.session.shell_close_reading();
        assert_powershell_close_asks(cx, window, iid);
        assert!(
            running.marks >= before + 3,
            "the transient prompt's A/B must be followed by a command-start mark"
        );
        assert!(
            !running.idle,
            "the preceding redraw is no longer an idle prompt"
        );
        assert!(!process.exited());
    });
}

#[test]
fn interactive_powershell_subscriber_keeps_a_drawn_prompt_busy() {
    with_interactive_powershell(|cx, window, iid, view, process| {
        let before = process.session.shell_close_reading().marks;
        process.session.write_input(
            concat!(
                "Set-PSReadLineOption -HistorySaveStyle SaveNothing; ",
                "$timer = New-Object Timers.Timer; ",
                "$null = Register-ObjectEvent $timer Elapsed -SourceIdentifier muxel.fixture ",
                "-ErrorAction Stop; 'EVENT' + 'REGISTERED'\r",
            )
            .as_bytes(),
        );
        wait_for_view(cx, window, view, |view| {
            let text = view.visible_text();
            text.contains("EVENTREGISTERED") && text.trim_end().ends_with('>')
        });
        let registered = process.session.shell_close_reading();
        assert_powershell_close_asks(cx, window, iid);
        assert!(registered.marks >= before + 2, "the new prompt is marked");
        assert!(
            !registered.idle,
            "a standing subscriber is work inside PowerShell"
        );
        assert!(!process.exited());
    });
}

mod powershell_profile_tests {
    use super::{CommandSpec, Duration, Instant, OwnedChild, Path, PathBuf, TerminalSession, Uuid};
    use muxel_terminal::{PtyChunk, PtyReceiver};

    struct ProfileRoot(PathBuf);

    impl ProfileRoot {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("muxel-profile-{}", Uuid::new_v4()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for ProfileRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_bootstrap(program: &str, profile: &Path) -> String {
        let launch = muxel_core::prompt_marks::for_launch(program, &[], false).unwrap();
        let wrapper = launch.args.last().expect("generated PowerShell command");
        let profile = profile.to_string_lossy().replace('\'', "''");
        format!(". '{profile}'\n{wrapper}\n")
    }

    struct Shell {
        child: OwnedChild,
        rx: PtyReceiver,
        output: String,
        _root: ProfileRoot,
    }

    impl Shell {
        fn with_profile(program: &str, content: &str) -> Self {
            let root = ProfileRoot::new();
            let profile = root.0.join("profile.ps1");
            std::fs::write(&profile, content).unwrap();
            let bootstrap = root.0.join("bootstrap.ps1");
            std::fs::write(&bootstrap, fixture_bootstrap(program, &profile)).unwrap();
            // Windows uses a known folder for the automatic user profile.
            // Dot-source our fixture at the same point, before the exact
            // generated wrapper, without accessing any automatic profile.
            let mut spec = CommandSpec::program(
                program,
                vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-NoExit".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                    bootstrap.to_string_lossy().into_owned(),
                ],
            );
            spec.env
                .push(("APPDATA".into(), root.0.to_string_lossy().into_owned()));
            let (session, rx) = TerminalSession::spawn(spec, 120, 24).unwrap();
            Self {
                child: OwnedChild::new(session),
                rx,
                output: String::new(),
                _root: root,
            }
        }

        fn until(&mut self, ready: impl Fn(&str) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                while let Ok(chunk) = self.rx.try_recv() {
                    match chunk {
                        PtyChunk::Output(bytes) => {
                            self.output.push_str(&String::from_utf8_lossy(&bytes))
                        }
                        PtyChunk::Exit { .. } => {
                            panic!("PowerShell fixture exited: {:?}", self.output)
                        }
                    }
                }
                if ready(&self.output) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "unfinished PowerShell fixture output: {:?}",
                    self.output
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn expect_marked_prompt(&mut self) {
            self.until(|output| output.contains("FIXTURE>") && has_end_mark(output));
        }

        fn send(&mut self, command: &str) {
            self.output.clear();
            self.child
                .session
                .write_input(format!("{command}\r").as_bytes());
        }
    }

    fn has_end_mark(output: &str) -> bool {
        output
            .split_once("\x1b]133;B;muxel=")
            .is_some_and(|(_, tail)| tail.contains("\x1b\\"))
    }

    const PROFILE: &str = r#"
Import-Module PSReadLine -ErrorAction Stop
Set-PSReadLineOption -HistorySaveStyle SaveNothing
function global:prompt {
    $ok = $global:?
    'FIXTURE> '
    if (-not $ok) { Write-Error fixture -ErrorAction Ignore }
}
"#;

    fn each_powershell(test: impl Fn(&str)) {
        for program in super::powershell_programs() {
            test(program.to_str().expect("PowerShell executable path"));
        }
    }

    #[test]
    fn powershell_review_strict_profile_stays_idle_without_prompt_errors() {
        each_powershell(|program| {
            let profile = format!(
                "{PROFILE}\nSet-StrictMode -Version Latest\n$global:fixture_errors = $Error.Count\n"
            );
            let mut shell = Shell::with_profile(program, &profile);
            shell.expect_marked_prompt();
            let idle = shell.output.contains("\x1b]133;B;muxel=idle");
            shell.send("'ERROR' + 'SAME=' + ($Error.Count -eq $global:fixture_errors)");
            shell.until(|output| {
                output.contains("ERRORSAME=") && output.contains("\x1b]133;B;muxel=")
            });
            assert!(
                idle,
                "strict-mode profile must reach a marked idle prompt in {program}: {:?}",
                shell.output
            );
            assert!(
                shell.output.contains("ERRORSAME=True"),
                "$Error changed in {program}: {:?}",
                shell.output
            );
        });
    }

    #[test]
    fn powershell_review_preserves_the_first_prompt_object_after_global_cleanup() {
        each_powershell(|program| {
            let mut shell = Shell::with_profile(
                program,
                "function global:prompt { 'FIXTURE> '; 'extra prompt output' }",
            );
            shell.expect_marked_prompt();
            assert!(
                !shell.output.contains("extra prompt output"),
                "{program}: {:?}",
                shell.output
            );
            shell.send("Remove-Variable '__muxel_*' -Scope Global -ErrorAction Ignore");
            shell.expect_marked_prompt();
        });
    }

    #[test]
    fn powershell_review_reader_observes_command_status_without_losing_native_exit_code() {
        const READER: &str = r#"
$global:fixture_reader = $function:PSConsoleHostReadLine
function global:PSConsoleHostReadLine {
    $ok = $global:?
    [Console]::WriteLine(('READER={0};EXIT={1};END' -f $ok, $global:LASTEXITCODE))
    & $global:fixture_reader
}
"#;
        each_powershell(|program| {
            let mut shell = Shell::with_profile(program, &format!("{PROFILE}{READER}"));
            shell.until(|output| output.contains("READER=") && output.contains(";END"));
            shell.send("cmd.exe /d /c exit 23");
            shell.until(|output| output.contains(";EXIT=23;END"));
            let failing_status = shell.output.contains("READER=False;EXIT=23;END");
            shell.send("$null = 1");
            shell.until(|output| output.contains(";EXIT=23;END"));
            assert!(
                failing_status,
                "the wrapped reader lost failing status in {program}"
            );
            assert!(
                shell.output.contains("READER=True;EXIT=23;END"),
                "{program}: {:?}",
                shell.output
            );

            // ConsoleHost restores status for its own reader. A direct call
            // from the caller's scope also has to preserve the status.
            const READ_PROMPT_STATUS: &str = concat!(
                "$value = prompt; $after = $?; ",
                "[Console]::WriteLine(('MUXEL-' + 'DIRECT:{0}:{1}:END' -f $after, $LASTEXITCODE))",
            );
            shell.send(&format!("& cmd.exe /d /c exit 23; {READ_PROMPT_STATUS}"));
            shell.until(|output| output.contains("MUXEL-DIRECT:") && output.contains(":END"));
            let failed = std::mem::take(&mut shell.output);
            shell.send(&format!("$null = 1; {READ_PROMPT_STATUS}"));
            shell.until(|output| output.contains("MUXEL-DIRECT:") && output.contains(":END"));
            assert!(
                failed.contains("MUXEL-DIRECT:False:23:END"),
                "a direct prompt call lost failing status or native exit code in {program}: {failed:?}"
            );
            assert!(
                shell.output.contains("MUXEL-DIRECT:True:23:END"),
                "{program}: {:?}",
                shell.output
            );
        });
    }

    #[test]
    fn powershell_review_removing_psreadline_restores_the_host_reader() {
        each_powershell(|program| {
            let mut shell = Shell::with_profile(program, PROFILE);
            shell.expect_marked_prompt();
            shell.send("Remove-Module PSReadLine -ErrorAction Stop; 'EDITOR' + 'REMOVED'");
            shell.until(|output| output.contains("EDITORREMOVED") && output.contains("FIXTURE>"));
            shell.send("'READER' + 'PRESENT=' + (Test-Path Function:PSConsoleHostReadLine)");
            shell.until(|output| {
                output.contains("READERPRESENT=True") || output.contains("READERPRESENT=False")
            });
            assert!(
                shell.output.contains("READERPRESENT=False"),
                "{program}: {:?}",
                shell.output
            );
        });
    }

    #[test]
    fn powershell_review_non_full_language_keeps_the_profile_prompt_unmarked() {
        each_powershell(|program| {
            let profile = format!(
                "{PROFILE}\n$ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'\n"
            );
            let mut shell = Shell::with_profile(program, &profile);
            shell.until(|output| output.contains("FIXTURE>"));
            let marked_before = shell.output.contains("\x1b]133;");
            shell.send("'PROFILE' + 'MODE=' + $ExecutionContext.SessionState.LanguageMode");
            shell.until(|output| {
                output.contains("PROFILEMODE=ConstrainedLanguage") && output.contains("FIXTURE>")
            });
            assert!(
                !marked_before && !shell.output.contains("\x1b]133;"),
                "{program}: {:?}",
                shell.output
            );
        });
    }

    #[test]
    fn powershell_review_control_a_thread_job_marks_the_returned_prompt_busy() {
        for program in super::powershell_programs().filter(|path| path.ends_with("pwsh.exe")) {
            let mut shell = Shell::with_profile(program.to_str().unwrap(), PROFILE);
            shell.expect_marked_prompt();
            shell.send(concat!(
                "$job = Start-ThreadJob { Start-Sleep -Seconds 60 } -ErrorAction Stop; ",
                "while ($job.State -eq 'NotStarted') { Start-Sleep -Milliseconds 10 }; ",
                "'JOB' + 'STATE=' + $job.State",
            ));
            shell.until(|output| output.contains("JOBSTATE=Running") && has_end_mark(output));
            assert!(
                shell.output.contains("\x1b]133;B;muxel=busy"),
                "{:?}",
                shell.output
            );
            shell.send("Stop-Job $job; Remove-Job $job; 'JOB' + 'REMOVED'");
            shell.until(|output| output.contains("JOBREMOVED") && has_end_mark(output));
            assert!(
                shell.output.contains("\x1b]133;B;muxel=idle"),
                "{:?}",
                shell.output
            );
        }
    }

    #[test]
    fn powershell_review_control_a_replacement_reader_is_wrapped_on_the_next_prompt() {
        each_powershell(|program| {
            let mut shell = Shell::with_profile(program, PROFILE);
            shell.expect_marked_prompt();
            shell.send(concat!(
                "$global:fixture_original = (Get-Command PSReadLine\\PSConsoleHostReadLine).ScriptBlock; ",
                "function global:PSConsoleHostReadLine { [Console]::WriteLine('HOOK' + 'READ'); & $global:fixture_original }; ",
                "'HOOK' + 'INSTALLED'",
            ));
            shell.until(|output| output.contains("HOOKINSTALLED") && output.contains("HOOKREAD"));
            shell.send("'HOOK' + 'RESULT'");
            shell.until(|output| output.contains("HOOKRESULT"));
            assert!(
                shell.output.contains("\x1b]133;C"),
                "{program}: {:?}",
                shell.output
            );
        });
    }
}

/// A line editor may already hold a line when close hides the pane. The next
/// prompt must invalidate that close even if the shell becomes idle again.
#[test]
fn powershell_prompt_changed_during_undo_requires_a_decision() {
    powershell_close_evidence(ShellCloseScenario::RedrawDuringUndo);
}

#[test]
fn powershell_child_started_during_undo_requires_a_decision() {
    powershell_close_evidence(ShellCloseScenario::ChildDuringUndo);
}

#[test]
fn powershell_child_started_after_quiet_read_asks_at_admission() {
    powershell_close_evidence(ShellCloseScenario::ChildBeforeAdmission);
}

#[test]
fn powershell_marked_prompt_with_two_missing_process_reads_asks_at_expiry() {
    powershell_close_evidence(ShellCloseScenario::UnreadableAtAdmission);
}

#[test]
fn close_account_names_the_shell_command_in_the_close_question() {
    powershell_close_evidence(ShellCloseScenario::ChildReason);
}

#[test]
fn close_account_draft_counts_down_with_a_reason_but_idle_only_leaves_it_open() {
    powershell_close_evidence(ShellCloseScenario::UnsentLine);
}

#[test]
fn close_account_unmarked_single_client_and_unverified_clients_ask() {
    powershell_close_evidence(ShellCloseScenario::UnmarkedClient);
}

#[test]
fn close_account_uses_the_live_transport_at_admission() {
    powershell_close_evidence(ShellCloseScenario::UnmarkedWrapper);
}

#[test]
fn close_asks_during_a_childless_command_added_by_preset_resolution() {
    use muxel_core::recoverable_close::CloseEvidence;
    use muxel_core::{AgentPreset, InjectionMode};

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (iid, view, child) =
            window
                .update(cx, |app, window, cx| {
                    let preset = AgentPreset {
                    name: "scripted PowerShell".into(),
                    program: Some("powershell.exe".into()),
                    args: ["-NoLogo", "-NoProfile", "-NoExit"].map(str::to_owned).to_vec(),
                    system_prompt: Some(
                        "[Console]::WriteLine('MUXEL_PRESET_JOB_READY'); Start-Sleep -Seconds 60"
                            .into(),
                    ),
                    injection: InjectionMode::CliFlag { flag: "-Command".into() },
                    ..AgentPreset::shell()
                };
                    let instance = Instance::from_preset(pid, &preset);
                    let iid = instance.id;
                    assert!(!instance.args.iter().any(|arg| arg == "-Command"));
                    app.presets.push(preset);
                    app.workspace.add_instance(instance);
                    let project = app.workspace.project_mut(pid).unwrap();
                    project.layout = Some(PaneNode::leaf(iid));
                    project.memory_enabled = false;
                    project.accomplishments_enabled = false;
                    project.reminders_enabled = false;
                    let (spec, _) = app.command_for(iid, None).unwrap();
                    assert!(spec.args.iter().any(|arg| arg == "-Command"));
                    let launch = TerminalLaunch::spawn_for_instance(spec, (80, 24), iid).unwrap();
                    assert!(launch.launch_error().is_none());
                    let view =
                        cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                    let child = OwnedChild::new(view.read(cx).session().clone());
                    app.terminals.insert(iid, view.clone());
                    (iid, view, child)
                })
                .unwrap();
        wait_for_view(cx, window, &view, |view| {
            view.visible_text().contains("MUXEL_PRESET_JOB_READY")
        });
        window
            .update(cx, |app, _, cx| {
                assert_eq!(app.close_facts(iid, cx).evidence, CloseEvidence::Job);
                app.request_close_instance(iid, cx);
                assert!(app.confirm.is_some());
                assert!(!app.is_closing(iid));
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn close_account_stale_idle_report_cannot_hide_a_shell_child() {
    powershell_close_evidence(ShellCloseScenario::ChildWithStaleReport);
}

#[test]
fn close_asks_about_a_scripted_job_even_with_marker_coverage() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let args = ["-NoProfile", "-NoExit", "-Command", "Start-Sleep 90"]
            .map(str::to_string)
            .to_vec();
        let launch = CommandSpec::program("powershell.exe", args)
            .with_markers(vec!["running phase".into()], vec![]);
        let (iid, view, child) = terminal_with_spec(cx, window, pid, launch);
        window
            .update(cx, |app, _, cx| {
                assert_eq!(
                    view.read(cx).runtime_snapshot().coverage,
                    muxel_terminal::TerminalStatusCoverage::VisibleMarkers
                );
                app.request_close_instance(iid, cx);
                let question = app
                    .confirm
                    .as_ref()
                    .expect("scripted job with marker coverage must ask");
                assert!(
                    question.message.contains("program is running"),
                    "expected scripted job reason, got {}",
                    question.message
                );
                assert!(!app.is_closing(iid));
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn powershell_quiet_expiry_checks_in_background_and_closes() {
    powershell_close_evidence(ShellCloseScenario::QuietAtExpiry);
}

#[test]
fn powershell_undo_wins_over_pending_expiry() {
    powershell_close_evidence(ShellCloseScenario::UndoPendingExpiry);
}

#[test]
fn expiry_checks_later_members_after_the_previous_close() {
    use super::recoverable_close::CloseAdmission;
    use muxel_core::control::AgentState;
    use muxel_core::recoverable_close::CloseEvidence;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (first, _, first_child) = terminal(cx, window, pid);
        let (changed, _, changed_child) = terminal(cx, window, pid);
        let (last, _, last_child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                app.admit_close_with_facts(
                    vec![first, changed, last],
                    CloseAdmission::Requested,
                    cx,
                    |app, iid, cx| {
                        let mut facts = app.close_facts(iid, cx);
                        facts.status = AgentState::Idle;
                        facts.evidence = CloseEvidence::ShellPrompt;
                        facts.attributable = true;
                        facts.shell_marks = 2;
                        facts
                    },
                );
                let group = app.close_groups.last_mut().unwrap();
                let gid = group.id;
                assert_eq!(group.members, [first, changed, last]);
                group.checking = true;
                app.finish_close_expiry_with_facts(gid, cx, |app, iid, _| {
                    let mut current = app.closing[&iid].facts;
                    // Model a new prompt mark arriving while the first member
                    // closes. The other panes retain their certified facts.
                    if iid == changed && app.workspace.instance(first).is_none() {
                        current.shell_marks = 3;
                    }
                    current
                });
                assert!(app.workspace.instance(first).is_none());
                assert!(
                    app.workspace.instance(changed).is_some(),
                    "expiry closed the later pane on its old prompt mark"
                );
                assert!(app.workspace.instance(last).is_none());
                let group = app
                    .close_groups
                    .iter()
                    .find(|group| group.id == gid)
                    .unwrap();
                assert!(group.needs_decision);
                assert!(!group.checking);
                assert_eq!(group.members, [changed]);
                assert!(!changed_child.exited());
            })
            .unwrap();
        wait_for_exit(cx, &first_child);
        wait_for_exit(cx, &last_child);
    });
}

#[derive(Clone, Copy)]
enum ShellCloseScenario {
    RedrawDuringUndo,
    ChildDuringUndo,
    ChildBeforeAdmission,
    ChildReason,
    ChildWithStaleReport,
    UnsentLine,
    UnmarkedClient,
    UnmarkedWrapper,
    UnreadableAtAdmission,
    QuietAtExpiry,
    UndoPendingExpiry,
}

fn powershell_close_evidence(scenario: ShellCloseScenario) {
    use super::recoverable_close::CloseAdmission;
    use ShellCloseScenario::*;
    use muxel_core::recoverable_close::{CloseDecision, CloseEvidence, decide};

    let start_child = matches!(
        scenario,
        ChildDuringUndo | ChildBeforeAdmission | ChildReason | ChildWithStaleReport
    );
    with_app(|cx, window| {
        let pid = project(cx, window);
        let path = muxel_store::data_dir().unwrap().join("readline.hold");
        std::fs::write(&path, b"").unwrap();
        struct Release(PathBuf);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let hold = Release(path);
        let child_hold = Release(hold.0.with_file_name("child.hold"));
        std::fs::write(&child_hold.0, b"").unwrap();
        let after_wait = if start_child {
            let command = format!(
                "while (Test-Path -LiteralPath '{}') {{ Start-Sleep -Milliseconds 20 }}",
                child_hold.0.display().to_string().replace('\'', "''")
            );
            let encoded = muxel_core::winshell::encoded_command(&command);
            format!(
                "Start-Process -NoNewWindow -FilePath powershell.exe -ArgumentList '-NoProfile', '-EncodedCommand', '{encoded}'; [Console]::WriteLine('CHILD' + 'STARTED'); return [Console]::ReadLine()"
            )
        } else {
            "return ''".to_string()
        };
        let prompt = r#"function global:prompt { $global:fixture_prompts++; "$([char]27)]133;A$([char]27)\COUNT=$global:fixture_prompts> $([char]27)]133;B$([char]27)\" }"#;
        let script = match scenario {
            UnsentLine => format!("Set-PSReadLineOption -HistorySaveStyle SaveNothing; {prompt}"),
            UnmarkedClient | UnmarkedWrapper => {
                "function global:prompt { 'COUNT=' + '1> ' }".into()
            }
            _ => format!(
                r#"{prompt}; function global:PSConsoleHostReadLine {{ if ($global:fixture_reads++ -eq 0) {{ while (Test-Path -LiteralPath '{}') {{ Start-Sleep -Milliseconds 20 }}; {after_wait} }}; [Console]::ReadLine() }}"#,
                hold.0.display().to_string().replace('\'', "''")
            ),
        };
        let (iid, view, child) = window
            .update(cx, |app, window, cx| {
                let mut instance = Instance::shell(pid);
                instance.program = Some("powershell.exe".into());
                instance.args = vec!["-NoLogo".into(), "-NoProfile".into(), "-NoExit".into()];
                if matches!(scenario, UnmarkedClient | UnmarkedWrapper) {
                    // An ordinary interactive launch whose output-format option
                    // leaves it unwrapped. Set the fixture prompt through the PTY.
                    instance
                        .args
                        .extend(["-OutputFormat", "Text"].map(str::to_owned));
                } else {
                    instance.args.extend([
                        "-EncodedCommand".into(),
                        muxel_core::winshell::encoded_command(&script),
                    ]);
                }
                let iid = instance.id;
                let mut spec = CommandSpec::program("powershell.exe", instance.args.clone());
                if matches!(scenario, UnmarkedClient) {
                    spec = spec.with_tmux_input(muxel_terminal::TmuxInputRoute::new(
                        "fixture",
                        false,
                        |_, _| Err(std::io::Error::other("fixture does not route input")),
                    ));
                }
                if matches!(scenario, ChildWithStaleReport) {
                    // A shell with configured markers can display Idle while
                    // a process it started is still running.
                    spec = spec.with_markers(vec!["working phase".into()], vec![]);
                }
                let launch = TerminalLaunch::spawn(spec, (100, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                let child = OwnedChild::new(view.read(cx).session().clone());
                app.workspace.add_instance(instance);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                app.terminals.insert(iid, view.clone());
                (iid, view, child)
            })
            .unwrap();
        let wait_prompt = |cx: &mut TestAppContext, marker: &str| {
            let limit = Instant::now() + Duration::from_secs(20);
            loop {
                cx.executor().advance_clock(Duration::from_millis(10));
                cx.run_until_parked();
                if view.read_with(cx, |v, _| v.visible_text().contains(marker)) {
                    break;
                }
                assert!(
                    Instant::now() < limit,
                    "no {marker}: {}",
                    view.read_with(cx, |v, _| v.visible_text())
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        if matches!(scenario, UnmarkedClient | UnmarkedWrapper) {
            child.session.write_input(format!("{script}\r").as_bytes());
        }
        wait_prompt(cx, "COUNT=1>");
        if matches!(scenario, UnmarkedClient) {
            window
                .update(cx, |app, _, cx| {
                    route_through_client_probe(app, iid);
                    let unverified = app.close_facts(iid, cx);
                    assert_eq!(unverified.shell_marks, 0);
                    assert!(unverified.another_tmux_client);
                    app.admit_close_with_facts(
                        vec![iid],
                        CloseAdmission::Requested,
                        cx,
                        |_, _, _| unverified,
                    );
                    assert!(app.confirm.is_some(), "an unverified client count asks");
                    assert!(!app.is_closing(iid));
                    app.cancel_confirm(cx);

                    // Windows has no real tmux client in this fixture. Only
                    // replace the client-count fact that a successful probe would supply.
                    let single_client = |app: &MuxelApp, id, cx: &gpui::App| {
                        let mut facts = app.close_facts(id, cx);
                        facts.another_tmux_client = false;
                        facts
                    };
                    app.admit_close_with_facts(
                        vec![iid],
                        CloseAdmission::IdleOnly,
                        cx,
                        single_client,
                    );
                    assert!(
                        !app.is_closing(iid),
                        "idle-only still requires prompt evidence"
                    );
                    app.admit_close_with_facts(
                        vec![iid],
                        CloseAdmission::Requested,
                        cx,
                        single_client,
                    );
                    let pending = app.confirm.as_ref().expect("a single unmarked client asks");
                    assert!(
                        pending
                            .message
                            .contains("muxel can't see the work in this pane")
                    );
                    assert!(!app.is_closing(iid));
                    assert!(!child.exited());
                })
                .unwrap();
            return;
        }
        if matches!(scenario, UnmarkedWrapper) {
            window
                .update(cx, |app, window, cx| {
                    app.request_close_instance(iid, cx);
                    assert!(app.confirm.is_none());
                    assert!(app.is_closing(iid));
                    assert_eq!(
                        app.closing[&iid].facts.evidence,
                        CloseEvidence::UnmarkedPrompt
                    );
                    app.undo_close(app.close_groups[0].id, window, cx);

                    // A change to saved launch metadata cannot turn the live
                    // local PTY into a transport.
                    app.workspace.instance_mut(iid).unwrap().program = Some("wsl.exe".into());
                    app.workspace.project_mut(pid).unwrap().remote = Some(muxel_core::RemoteRef {
                        host_id: Uuid::new_v4(),
                        remote_root: "/remote-project".into(),
                    });
                    app.request_close_instance(iid, cx);
                    assert!(app.confirm.is_none());
                    assert!(app.is_closing(iid));
                    assert_eq!(
                        app.closing[&iid].facts.evidence,
                        CloseEvidence::UnmarkedPrompt
                    );
                    assert!(!child.exited());
                })
                .unwrap();
            let local = project(cx, window);
            let program = window
                .read_with(cx, |app, _| {
                    app.workspace
                        .project(local)
                        .unwrap()
                        .root_path
                        .join("wsl.exe")
                })
                .unwrap();
            let cmd =
                PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
            std::fs::copy(cmd, &program).unwrap();
            let args = ["/D", "/Q", "/K"].map(str::to_owned).to_vec();
            let (id, _, transport) = terminal_with_spec(
                cx,
                window,
                local,
                CommandSpec::program(program.to_string_lossy(), args),
            );
            window
                .update(cx, |app, _, cx| {
                    app.request_close_instance(id, cx);
                    let pending = app.confirm.as_ref().expect("live unmarked wrapper asks");
                    assert!(
                        pending
                            .message
                            .contains("muxel can't see the work in this pane")
                    );
                    assert!(!app.is_closing(id));
                    assert!(!transport.exited());
                })
                .unwrap();
            return;
        }
        if matches!(scenario, UnsentLine) {
            child.session.write_input(b"Write-Output MUXEL_UNSENT");
            wait_prompt(cx, "Write-Output MUXEL_UNSENT");
            window
                .update(cx, |app, _, cx| {
                    app.accept_close_request(vec![iid], true, cx);
                    assert!(!app.is_closing(iid), "idle-only must keep the draft open");
                    app.request_close_instance(iid, cx);
                    assert!(app.confirm.is_none());
                    assert!(app.is_closing(iid));
                    assert!(!app.closing[&iid].forced);
                    let (label, _) = app.close_chip_text(app.close_groups.last().unwrap());
                    assert!(label.ends_with(" · unsent line"), "{label}");
                    assert!(!child.exited());
                })
                .unwrap();
            return;
        }
        if matches!(scenario, ChildReason | ChildWithStaleReport) {
            if matches!(scenario, ChildWithStaleReport) {
                // Send the stale OSC through the parser. A shell can print
                // these bytes without becoming the program they claim to be.
                child
                    .session
                    .process_probe_output(b"\x1b]7501;state=idle\x07");
                child.session.clear_bell();
            }
            std::fs::remove_file(&hold.0).unwrap();
            wait_prompt(cx, "CHILDSTARTED");
            if matches!(scenario, ChildWithStaleReport) {
                wait_for_view(cx, window, &view, |view| {
                    view.runtime_snapshot().coverage
                        == muxel_terminal::TerminalStatusCoverage::VisibleMarkers
                        && view.status() == AgentStatus::Idle
                });
            }
            window
                .update(cx, |app, _, cx| {
                    app.request_close_instance(iid, cx);
                    let pending = app.confirm.as_ref().expect("a shell with work asks");
                    assert!(
                        matches!(&pending.action, ConfirmAction::CloseBatch(ids) if ids == &[iid])
                    );
                    assert!(
                        pending.message.contains(" · shell is running a command"),
                        "{}",
                        pending.message
                    );
                    assert!(!app.is_closing(iid));
                })
                .unwrap();
            return;
        }
        if matches!(scenario, UnreadableAtAdmission) {
            let missing = muxel_terminal::ShellCloseCheck::at_expiry(&[]);
            let read = |app: &MuxelApp, iid, cx: &gpui::App| {
                let facts = app.close_facts_in(iid, cx, &missing);
                assert_eq!(facts.evidence, CloseEvidence::UncheckedChild);
                facts
            };
            window
                .update(cx, |app, _, cx| {
                    app.admit_close_with_facts(vec![iid], CloseAdmission::Requested, cx, read);
                    assert!(app.confirm.is_none());
                    assert!(app.is_closing(iid));
                    assert!(!app.closing[&iid].forced);
                    let group = app.close_groups.last().unwrap();
                    app.finish_close_expiry_with_facts(group.id, cx, read);
                    assert!(app.close_groups.last().unwrap().needs_decision);
                    assert!(app.is_closing(iid));
                    assert!(!child.exited());
                })
                .unwrap();
            return;
        }
        if matches!(scenario, ChildBeforeAdmission) {
            let preview = window
                .read_with(cx, |app, cx| app.close_facts(iid, cx))
                .unwrap();
            assert_eq!(decide(preview, true), CloseDecision::Hold { forced: false });
            if start_child {
                std::fs::remove_file(&hold.0).unwrap();
                wait_prompt(cx, "CHILDSTARTED");
            }
            window
                .update(cx, |app, _, cx| {
                    let mut reads = 0;
                    app.admit_close_with_facts(vec![iid], CloseAdmission::Requested, cx, |app, id, cx| {
                        reads += 1;
                        let current = app.close_facts(id, cx);
                        assert_eq!(preview.input_rev, current.input_rev, "no new pane input");
                        assert_eq!(decide(current, true), CloseDecision::Ask);
                        current
                    });
                    assert!(matches!(app.confirm.as_ref().map(|p| &p.action), Some(ConfirmAction::CloseBatch(ids)) if ids == &[iid]));
                    assert!(!app.is_closing(iid));
                    assert_eq!(reads, 1, "one admission reading");
                    assert!(!child.exited());
                })
                .unwrap();
            return;
        }
        let (gid, deadline, before) = window
            .update(cx, |app, _, cx| {
                app.request_recoverable_close(vec![iid], cx);
                assert!(app.is_closing(iid), "marked idle prompt did not enter Undo");
                let group = app.close_groups.last().unwrap();
                assert!(!app.closing[&iid].forced);
                (group.id, group.deadline, app.closing[&iid].facts)
            })
            .unwrap();
        if matches!(scenario, QuietAtExpiry | UndoPendingExpiry) {
            window
                .update(cx, |app, window, cx| {
                    if matches!(scenario, QuietAtExpiry) {
                        // A failed agent launch can leave an interactive shell
                        // running while its saved pane still names the agent.
                        app.workspace.instance_mut(iid).unwrap().program = Some("codex".into());
                        assert_eq!(before.shell_child, Some(false));
                        let saved = muxel_terminal::ShellCloseCheck::at_departure(
                            before.launch_id.unwrap(),
                            before.shell_child,
                        );
                        let now = app.close_facts_in(iid, cx, &saved);
                        assert!(
                            muxel_core::recoverable_close::may_finalize(before, now, false),
                            "untouched shell should remain quiet using its admission process answer"
                        );
                    }
                    app.expire_closes(deadline + Duration::from_secs(1), cx);
                    assert!(
                        app.close_groups
                            .iter()
                            .any(|group| group.id == gid && group.checking),
                        "expiry finished in the UI callback"
                    );
                    assert!(!child.exited());
                    if matches!(scenario, UndoPendingExpiry) {
                        app.undo_close(gid, window, cx);
                    }
                })
                .unwrap();
            cx.run_until_parked();
            window
                .read_with(cx, |app, _| {
                    assert!(!app.close_groups.iter().any(|group| group.id == gid));
                    assert_eq!(
                        app.workspace.instance(iid).is_some(),
                        matches!(scenario, UndoPendingExpiry),
                    );
                })
                .unwrap();
            if matches!(scenario, UndoPendingExpiry) {
                assert!(!child.exited(), "expiry closed a restored shell");
            } else {
                wait_for_exit(cx, &child);
            }
            return;
        }
        std::fs::remove_file(&hold.0).unwrap();
        wait_prompt(
            cx,
            if start_child {
                "CHILDSTARTED"
            } else {
                "COUNT=2>"
            },
        );
        window
            .update(cx, |app, _, cx| {
                let now = app.close_facts(iid, cx);
                assert_eq!(before.input_rev, now.input_rev, "no new pane input");
                app.expire_closes(deadline + Duration::from_secs(1), cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.is_closing(iid), "new shell activity finalized silently");
                assert!(
                    app.close_groups
                        .iter()
                        .any(|g| g.id == gid && g.needs_decision)
                );
                assert!(!child.exited(), "expiry killed the changed shell");
            })
            .unwrap();
        std::fs::remove_file(&child_hold.0).unwrap();
    });
}

#[test]
fn closing_a_pane_cancels_its_pending_popout_and_undo_restores_it_docked() {
    with_app(|cx, main| {
        let pid = project(cx, main);
        let (iid, _, child) = terminal(cx, main, pid);
        let group = main
            .update(cx, |app, window, cx| {
                app.pop_out_instance(iid, window, cx);
                app.hold_closes(vec![(iid, false)], None, cx).unwrap()
            })
            .unwrap();
        cx.run_until_parked();
        main.update(cx, |app, window, cx| {
            assert!(!app.popouts.contains_key(&iid));
            app.undo_close(group, window, cx);
            assert_eq!(app.workspace.project(pid).unwrap().instances(), vec![iid]);
            assert!(Arc::ptr_eq(
                app.terminals[&iid].read(cx).session(),
                &child.session
            ));
        })
        .unwrap();
    });
}

#[test]
fn idle_agent_close_holds_process_and_undo_restores_tab_order() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (a, _, first) = terminal(cx, window, pid);
        let (b, _, second) = terminal(cx, window, pid);
        let (c, _, survivor) = terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                // Admission is covered separately. Exercise the actual hold
                // operation with a selection ordered differently from its tabs.
                let group = app
                    .hold_closes(vec![(b, false), (a, false)], None, cx)
                    .unwrap();
                assert_eq!(app.workspace.project(pid).unwrap().instances(), vec![c]);
                for (iid, child) in [(a, &first), (b, &second)] {
                    assert!(app.is_closing(iid));
                    assert!(app.closing_until(iid).is_some());
                    let session = app.terminal_view(iid).unwrap().read(cx).session();
                    assert!(Arc::ptr_eq(session, &child.session));
                    assert!(!child.exited(), "hold killed the process");
                }
                app.undo_close(group, window, cx);
                assert_eq!(
                    app.workspace.project(pid).unwrap().instances(),
                    vec![a, b, c]
                );
                for (iid, child) in [(a, &first), (b, &second), (c, &survivor)] {
                    assert!(!app.is_closing(iid));
                    assert!(app.closing_until(iid).is_none());
                    assert!(Arc::ptr_eq(
                        app.terminal_view(iid).unwrap().read(cx).session(),
                        &child.session,
                    ));
                    assert!(!child.exited());
                }
            })
            .unwrap();
    });
}

#[test]
fn task_launch_keeps_the_preset_tmux_socket_environment() {
    use muxel_core::EnvVar;
    use muxel_core::tmux::Socket;

    with_app(|cx, window| {
        let project = project(cx, window);
        window
            .update(cx, |app, _, _| {
                let mut instance = Instance::shell(project);
                instance.tmux_session = Some("fixture".into());
                instance.tmux_socket = Some(Socket::Named(format!("fixture-{}", instance.id)));
                instance.env = vec![
                    EnvVar {
                        key: "TMUX_TMPDIR".into(),
                        value: "fixture-tmux-sockets".into(),
                    },
                    EnvVar {
                        key: "TMUX".into(),
                        value: "fixture-tmux-sockets/socket,10,0".into(),
                    },
                ];
                let pane = instance.id;
                app.workspace.add_instance(instance);
                let (ordinary, _) = app.command_for(pane, None).unwrap();
                app.workspace.task_links.insert(pane, Uuid::new_v4());
                let (task, _) = app.command_for(pane, None).unwrap();
                let socket_env = |spec: &CommandSpec| {
                    spec.env
                        .iter()
                        .filter(|(key, _)| key.starts_with("TMUX"))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                assert_eq!(socket_env(&ordinary).len(), 2);
                assert_eq!(socket_env(&task), socket_env(&ordinary));
                assert!(!task.env_remove.iter().any(|key| key == "TMUX"));
            })
            .unwrap();
    });
}

#[test]
fn task_launch_authentication_serves_only_the_live_task_pane_with_control_off() {
    use super::cloud_ui::CloudPhase;
    use muxel_cloud::api::{Entitlements, Me, MeDevice, MeUser};
    use muxel_core::cloud::tasks::Task;
    use muxel_core::control::Command;

    with_app(|cx, window| {
        let project = project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let user = Uuid::new_v4();
                let task = Task::new("Linked", Some(user), 0);
                let id = task.id;
                app.cloud.phase = CloudPhase::Ready;
                app.cloud.me = Some(Me {
                    user: MeUser {
                        id: user,
                        email: "fixture@example.com".into(),
                        name: "Fixture".into(),
                    },
                    device: MeDevice {
                        id: Uuid::new_v4(),
                        name: "Fixture".into(),
                    },
                    entitlements: Entitlements {
                        personal_sync: true,
                        ..Entitlements::default()
                    },
                    teams: vec![],
                });
                app.cloud.tasks.personal = vec![task, Task::new("Other", Some(user), 0)];
                app.settings.control_enabled = false;
                let mut instance = Instance::shell(project);
                instance.program = Some("cmd.exe".into());
                instance.args = vec!["/D".into(), "/Q".into(), "/K".into()];
                let pane = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.task_links.insert(pane, id);
                app.spawn_terminal_for(pane, muxel_core::TerminalLaunchReason::NewPane, window, cx);
                let hash = app.workspace.task_launch_hashes[&pane];
                assert!(app.control.is_some());
                let error = app
                    .control_task(Command::TaskList, None, None, None, cx)
                    .unwrap_err();
                assert!(
                    error
                        .message
                        .contains("did not receive the task pane's environment")
                );
                for credential in [None, Some([0; 32])] {
                    assert!(
                        app.control_task(Command::TaskList, Some(pane), credential, None, cx)
                            .is_err()
                    );
                }
                let reply = app
                    .control_task(Command::TaskList, Some(pane), Some(hash), None, cx)
                    .unwrap();
                assert_eq!(reply["linked"], id.to_string());
                assert_eq!(reply["tasks"].as_array().unwrap().len(), 1);
                assert_eq!(reply["tasks"][0]["id"], id.to_string());

                app.workspace.set_task_launch_hash(pane, None);
                let error = app
                    .control_task(Command::TaskList, Some(pane), None, None, cx)
                    .unwrap_err();
                assert!(error.message.contains("Relaunch the task pane"));

                app.settings.control_enabled = true;
                let reply = app
                    .control_task(Command::TaskList, Some(pane), None, None, cx)
                    .unwrap();
                assert!(reply["linked"].is_null());
                assert_eq!(reply["tasks"].as_array().unwrap().len(), 2);

                // Switch the fixture to a tmux route without starting a real
                // tmux client on Windows. A failed save lets the client attach
                // but the previous pin must be saved again before use.
                use muxel_core::tmux::{SessionTarget, Socket, task_launch::TaskLaunch};
                let target = SessionTarget::new("fixture", Some(Socket::Private));
                let mut state = TaskLaunch::new(target.clone());
                let permit = state.issue(&target).unwrap();
                let receipt = format!("fixture\t321\t1000\t$1\t%9\t400\t0\t%9\t{permit}:{}:%9:400", hex::encode([2; 32]));
                assert_eq!(state.observe(&target, &receipt), Some([2; 32]));
                assert!(app.save_tmux_task_launch(pane, state.clone()));
                let doc = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                let blocked = doc.with_extension("json.tmp");
                std::fs::create_dir(&blocked).unwrap();
                let (permit, needs_save) = app.tmux_task_permit(pane, &target);
                assert!(permit.is_none());
                assert!(needs_save);
                assert_eq!(app.workspace.task_tmux_launches[&pane], state);
                let route = muxel_terminal::TmuxInputRoute::new("fixture", true, |_, _| {
                    panic!("probe sent terminal input")
                }).with_task_target(crate::integrations::tmux_task_target(target, &[], None, needs_save));
                let spec = CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
                    .with_tmux_input(route);
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                app.terminals.insert(pane, view);
                app.settings.control_enabled = false;
                let (send, _) = std::sync::mpsc::channel();
                let unchanged = app.defer_tmux_task(crate::control::Incoming {
                    dispatch_claimed: Default::default(),
                    command: Command::TaskList,
                    caller_instance_id: Some(pane),
                    task_launch_hash: None,
                    reply: send,
                    written: None,
                }, cx);
                assert!(unchanged.is_some(), "a proofless request must stay on the immediate path");
                let error = app.control_task(Command::TaskList, Some(pane), Some([2; 32]),
                    Some(Ok(receipt.clone())), cx).unwrap_err();
                assert!(error.message.contains("could not save"));
                std::fs::remove_dir(&blocked).unwrap();
                let transient = muxel_core::control::Error::from("could not read the task pane from its tmux server. Try the task command again.");
                let error = app.control_task(Command::TaskList, Some(pane), Some([2; 32]),
                    Some(Err(transient.clone())), cx).unwrap_err();
                assert_eq!(error.message, transient.message);
                let reply = app.control_task(Command::TaskList, Some(pane), Some([2; 32]),
                    Some(Ok(receipt)), cx).unwrap();
                assert_eq!(reply["linked"], id.to_string());
            })
            .unwrap();
    });
}

#[test]
fn held_panes_allow_ctl_reads_but_refuse_input_with_current_close_state() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (held, _, child) = terminal(cx, window, pid);
        let (visible, _, _survivor) = terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                assert!(app.control_writable(held, cx).is_ok());
                let group = app.hold_closes(vec![(held, false)], None, cx).unwrap();
                let deadline = app.closing_until(held).unwrap();
                let listed: Vec<_> = app.control_instances().iter().map(|i| i.id).collect();
                assert!(!listed.contains(&held));
                assert!(listed.contains(&visible));
                let error = app
                    .control_writable(held, cx)
                    .err()
                    .expect("held write refused");
                assert_eq!(error.code, Some(ErrorCode::Closing));
                assert_eq!(error.undo_until, Some(deadline));
                assert_eq!(app.control_resolve(&held.to_string()).unwrap(), held);
                for command in [
                    muxel_core::control::Command::Status {
                        agent: Some(held.to_string()),
                    },
                    muxel_core::control::Command::Show {
                        agent: held.to_string(),
                        full: false,
                    },
                    muxel_core::control::Command::Screen {
                        agent: held.to_string(),
                        lines: Some(10),
                    },
                ] {
                    match app.control_command(command, None, None, cx) {
                        super::control_api::Answer::Now(result) => {
                            result.unwrap();
                        }
                        super::control_api::Answer::Later(read) => {
                            read().unwrap();
                        }
                        super::control_api::Answer::Sessions(read) => {
                            app.answer_sessions(read(), cx);
                        }
                        _ => panic!("read requested an input operation"),
                    }
                }
                for state in [
                    "awaiting_decision",
                    "checking",
                    "restoring",
                    "counting_down",
                ] {
                    let held_group = app.close_groups.iter_mut().find(|g| g.id == group).unwrap();
                    held_group.needs_decision = state == "awaiting_decision";
                    held_group.checking = state == "checking";
                    held_group.undoing = state == "restoring";
                    held_group.undo_until = 1;
                    let refusal = app.control_writable(held, cx).err().unwrap();
                    assert_eq!(refusal.code, Some(ErrorCode::Closing));
                    assert_eq!(refusal.undo_until, None);
                    assert_eq!(refusal.reason.as_deref(), Some(state));
                }
                app.close_groups
                    .iter_mut()
                    .find(|g| g.id == group)
                    .unwrap()
                    .undoing = false;
                assert!(!child.exited());
                app.undo_close(group, window, cx);
                assert!(app.control_writable(held, cx).is_ok());
                assert_eq!(app.control_resolve(&held.to_string()).unwrap(), held);
                app.close_instance_inner(held, "close (wait disappearance)", cx);
                let error = app.control_resolve(&held.to_string()).unwrap_err();
                assert_eq!(error.code, Some(ErrorCode::Exited));
                assert!(error.message.contains("closed"));
            })
            .unwrap();
    });
}

#[test]
fn explicit_close_reads_shared_layout_before_removing_the_pane() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                app.remote_synced.insert(pid);
                let gid = app.hold_closes(vec![(pane, true)], None, cx).unwrap();
                app.close_groups
                    .iter_mut()
                    .find(|g| g.id == gid)
                    .unwrap()
                    .needs_decision = true;
                app.finalize_close_group(gid, cx);
                assert!(
                    app.workspace.instance(pane).is_some(),
                    "Close bypassed the layout read"
                );
                assert!(!child.exited());
                assert!(app.close_layout_poll);
                let ticket = app.layout_reads.entry(pid).or_default().begin();
                app.layout_reads.get_mut(&pid).unwrap().applied(ticket);
                app.expire_closes(Instant::now(), cx);
                assert!(app.workspace.instance(pane).is_none());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn departure_keeps_a_close_whose_shared_layout_has_not_been_read() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                app.use_tmux = true;
                app.remote_synced.insert(pid);
                app.hold_closes(vec![(pane, true)], None, cx).unwrap();
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.is_closing(pane));
                app.finalize_all_closes(cx);
                assert!(
                    app.workspace.instance(pane).is_some(),
                    "departure bypassed the layout read"
                );
                assert_eq!(app.workspace.project(pid).unwrap().instances(), vec![pane]);
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn local_tmux_close_is_saved_for_retry_before_the_kill_runs() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                tmux_pane_fixture(app, pane);
                app.close_instance_inner(pane, "close (ledger regression)", cx);
                let saved = muxel_store::load_workspace_from(
                    &muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap(),
                )
                .unwrap();
                assert!(saved.instance(pane).is_none());
                assert_eq!(
                    saved.project(pid).unwrap().closed_sessions.len(),
                    1,
                    "removed metadata was saved without a retryable tmux close"
                );
                assert_eq!(
                    saved.project(pid).unwrap().closed_sessions[0].instance,
                    pane
                );
            })
            .unwrap();
    });
}

#[test]
fn unconfirmed_tmux_close_keeps_its_worktree_and_blocks_disposal() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, _, cx| {
                tmux_pane_fixture(app, pane);
                app.close_instance_inner(pane, "close (worktree safety regression)", cx);
                assert!(
                    path.is_dir(),
                    "git removed files before the tmux kill was confirmed"
                );
                assert!(app.workspace.worktree(wid).is_some());
                app.review_worktree(wid, cx);
                assert!(
                    path.is_dir(),
                    "sidebar review bypassed unconfirmed teardown"
                );
            })
            .unwrap();
    });
}

#[test]
fn removing_a_project_with_a_tmux_pane_works_the_first_time() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                tmux_pane_fixture(app, pane);
                app.delete_project(pid, cx);
                assert!(
                    app.workspace.project(pid).is_none(),
                    "a kill still in flight stopped the project being removed"
                );
                assert!(
                    app.local_closes_inflight.contains_key(&pane),
                    "removal must leave its kill running"
                );
            })
            .unwrap();
    });
}

#[test]
fn save_during_countdown_restores_held_panes_to_layout() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (a, _, child) = terminal(cx, window, pid);
        let (b, _, _survivor) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                app.hold_closes(vec![(a, false)], None, cx).unwrap();
                let restored = app.workspace_with_closes_restored();
                let bytes = serde_json::to_vec(&restored).unwrap();
                let durable: Workspace = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(durable.project(pid).unwrap().instances(), vec![a, b]);
                assert!(durable.instance(a).is_some());
                assert!(app.try_persist());
                let path = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                let saved =
                    muxel_store::load_workspace_from(&path).expect("saved countdown workspace");
                assert_eq!(saved.project(pid).unwrap().instances(), vec![a, b]);
                assert_eq!(app.workspace.project(pid).unwrap().instances(), vec![b]);
                assert!(app.is_closing(a), "saving ended the countdown");
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn project_remove_finalizes_its_held_panes_first() {
    with_app(|cx, window| {
        let removed = project(cx, window);
        let (held, _, child) = terminal(cx, window, removed);
        let kept = project(cx, window);
        let (visible, _, survivor) = terminal(cx, window, kept);
        window
            .update(cx, |app, _, cx| {
                app.hold_closes(vec![(held, false)], None, cx).unwrap();
                app.delete_project(removed, cx);
                assert!(app.workspace.project(removed).is_none());
                assert!(app.workspace.instance(held).is_none());
                assert!(!app.is_closing(held));
                assert!(app.terminal_view(held).is_none());
                assert!(app.workspace.project(kept).is_some());
                assert!(app.workspace.instance(visible).is_some());
                assert!(!survivor.exited());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn workspace_switch_keeps_newly_working_hold_and_finishes_unchanged_hold() {
    use muxel_core::control::AgentState;
    use muxel_core::recoverable_close::CloseEvidence;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (held, child) = quiet_departure_terminal(cx, window, pid);
        let (changed, changed_view, changed_child) =
            title_terminal(cx, window, pid, "changing departure fixture", "Ready");
        wait_for_view(cx, window, &changed_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.request_recoverable_close(vec![held, changed], cx);
                assert!(app.confirm.is_none());
                for iid in [held, changed] {
                    let hold = &app.closing[&iid];
                    assert!(!hold.forced);
                    assert_eq!(hold.facts.evidence, CloseEvidence::Title);
                    assert_eq!(hold.facts.status, AgentState::Idle);
                }
            })
            .unwrap();
        changed_child
            .session
            .process_probe_output(b"\x1b]0;changing departure fixture | Working\x07");
        changed_child.session.clear_bell();
        wait_for_view(cx, window, &changed_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let next = Uuid::new_v4();
        let target_project = window
            .update(cx, |app, window, cx| {
                let previous = app.current_workspace.unwrap();
                app.workspaces.workspaces.extend([
                    WorkspaceMeta {
                        id: previous,
                        name: "previous".into(),
                    },
                    WorkspaceMeta {
                        id: next,
                        name: "target".into(),
                    },
                ]);
                let root = muxel_store::data_dir().unwrap().join("target-project");
                std::fs::create_dir_all(&root).unwrap();
                let mut target = Workspace::default();
                let target_project = target.add_project(Project::new("target", root));
                muxel_store::save_workspace_to(
                    &muxel_store::workspace_doc_path(next).unwrap(),
                    &target,
                )
                .unwrap();
                app.enter_workspace(next, window, cx);
                assert_eq!(app.current_workspace, Some(next));
                assert!(!app.is_closing(held));
                assert!(app.terminal_view(held).is_none());
                let saved = muxel_store::load_workspace_from(
                    &muxel_store::workspace_doc_path(previous).unwrap(),
                )
                .expect("old workspace persisted before switch");
                assert!(
                    saved.instance(held).is_none(),
                    "switch kept the unchanged quiet pane"
                );
                assert!(
                    saved.instance(changed).is_some(),
                    "switch finalized a pane that became Working during Undo"
                );
                assert_eq!(saved.project(pid).unwrap().instances(), [changed]);
                target_project
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.workspace.project(target_project).is_some());
                assert!(app.workspace.instance(held).is_none());
                assert!(!app.is_closing(held));
            })
            .unwrap();
        wait_for_exit(cx, &child);
        wait_for_exit(cx, &changed_child);
    });
}

fn pop_out(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    pane: Uuid,
) -> WindowHandle<gpui_component::Root> {
    main.update(cx, |app, window, cx| app.pop_out_instance(pane, window, cx))
        .unwrap();
    cx.run_until_parked();
    main.read_with(cx, |app, _| app.popouts[&pane].window)
        .unwrap()
}

#[test]
fn popout_os_close_follows_the_close_rule() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        let popup = pop_out(cx, window, pane);
        let mut visual = VisualTestContext::from_window(popup.into(), cx);
        // This fixture is a running Windows command with no OSC 133 prompt
        // evidence. Native close must ask, rather than treating output quiet as idle.
        assert!(!visual.simulate_close(), "busy native close must be vetoed");
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                assert!(
                    app.confirm.is_some(),
                    "OS close did not reach central confirmation"
                );
                assert!(!app.is_closing(pane));
                assert!(!child.exited());
                app.cancel_confirm(cx);
            })
            .unwrap();
        assert!(popup.read_with(cx, |_, _| ()).is_ok());
        assert!(!visual.simulate_close());
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                assert!(app.confirm.is_some());
                app.run_confirm(window, cx);
                assert!(app.is_closing(pane));
                assert!(
                    !child.exited(),
                    "confirmed busy close must still count down"
                );
            })
            .unwrap();
        cx.run_until_parked();
        assert!(popup.read_with(cx, |_, _| ()).is_err());
        window
            .update(cx, |app, window, cx| {
                assert!(!app.popouts.contains_key(&pane));
                assert!(Arc::ptr_eq(
                    app.terminal_view(pane).unwrap().read(cx).session(),
                    &child.session,
                ));
                let group = app
                    .close_groups
                    .last()
                    .expect("one confirmed close group")
                    .id;
                app.undo_close(group, window, cx);
                assert_eq!(app.workspace.project(pid).unwrap().instances(), vec![pane]);
                assert!(app.terminals.contains_key(&pane));
                assert!(!app.is_closing(pane));
                assert!(Arc::ptr_eq(
                    app.terminal_view(pane).unwrap().read(cx).session(),
                    &child.session,
                ));
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn forced_close_skips_expiry_recheck() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                app.hold_closes(vec![(pane, true)], Some("lifecycle fixture".into()), cx)
                    .unwrap();
                assert!(!child.exited());
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.workspace.instance(pane).is_none());
                assert!(app.terminal_view(pane).is_none());
                assert!(!app.is_closing(pane));
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn finalizing_all_held_closes_removes_processes_before_persist() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, child) = quiet_departure_terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                request_quiet_departure_close(app, pane, cx);
                assert!(app.finalize_all_closes(cx));
                assert!(app.try_persist());
                let saved = muxel_store::load_workspace_from(
                    &muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap(),
                )
                .unwrap();
                assert!(saved.instance(pane).is_none());
                assert!(!app.is_closing(pane));
                assert!(app.terminal_view(pane).is_none());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

fn wait_for_view(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    view: &Entity<TerminalView>,
    condition: impl Fn(&TerminalView) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // The real PTY reader and GPUI's virtual output-coalescing timers must
        // both advance before an actual child exit/title reaches its view.
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        if window
            .read_with(cx, |_, cx| condition(view.read(cx)))
            .unwrap()
        {
            return;
        }
        if Instant::now() >= deadline {
            let seen = window
                .read_with(cx, |_, cx| {
                    let view = view.read(cx);
                    format!(
                        "reason {:?}, status {:?}, title {:?}, exited {}, screen {:?}",
                        view.runtime_snapshot().reason,
                        view.status(),
                        view.title(),
                        view.exited(),
                        view.visible_text().trim(),
                    )
                })
                .unwrap();
            panic!("owned terminal did not reach expected state: {seen}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn held_panes_skip_tick_attention_and_restart() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (held_clean, held_clean_view, held_clean_child) = terminal(cx, window, pid);
        let (held_bad, held_bad_view, held_bad_child) = terminal(cx, window, pid);
        let (live_clean, live_clean_view, live_clean_child) = terminal(cx, window, pid);
        let (live_bad, live_bad_view, live_bad_child) = terminal(cx, window, pid);
        let activities = window
            .update(cx, |app, window, cx| {
                app.settings.close_on_exit = true;
                app.notifications_enabled = false;
                for (iid, name) in [
                    (held_clean, "held clean fixture"),
                    (held_bad, "held abnormal fixture"),
                    (live_clean, "live clean fixture"),
                    (live_bad, "live abnormal fixture"),
                ] {
                    app.workspace.instance_mut(iid).unwrap().custom_name = Some(name.into());
                }
                app.tick(window, cx);
                let restart = app
                    .terminal_restarts
                    .begin(app.workspace.instance(held_clean).unwrap())
                    .unwrap();
                app.hold_closes(vec![(held_clean, false), (held_bad, false)], None, cx)
                    .unwrap();
                assert!(!app.terminal_restarts.current(held_clean, restart));
                app.restart_agent(held_clean, window, cx);
                assert!(!app.terminal_restarts.contains(held_clean));
                assert!(Arc::ptr_eq(
                    app.terminal_view(held_clean).unwrap().read(cx).session(),
                    &held_clean_child.session
                ));
                app.notifications.clear();
                [held_clean, held_bad]
                    .map(|iid| app.workspace.instance(iid).unwrap().activity.clone())
            })
            .unwrap();
        held_clean_child.terminate(0);
        held_bad_child.terminate(7);
        live_clean_child.terminate(0);
        live_bad_child.terminate(7);
        for view in [
            &held_clean_view,
            &held_bad_view,
            &live_clean_view,
            &live_bad_view,
        ] {
            wait_for_view(cx, window, view, TerminalView::exited);
        }
        window
            .update(cx, |app, window, cx| {
                assert_eq!(held_clean_view.read(cx).exit_code(), Some(0));
                assert_eq!(live_clean_view.read(cx).exit_code(), Some(0));
                app.tick(window, cx);
                for (iid, activity) in [held_clean, held_bad].into_iter().zip(activities) {
                    assert!(app.is_closing(iid));
                    assert_eq!(app.workspace.instance(iid).unwrap().activity, activity);
                    assert!(app.terminal_view(iid).is_some());
                    assert!(!app.exit_logged.contains(&iid));
                    assert!(!app.terminal_restarts.contains(iid));
                    assert!(!app.terminal_launching.contains_key(&iid));
                    assert!(
                        !app.notifications
                            .iter()
                            .any(|notice| notice.instance == Some(iid))
                    );
                    assert!(!app.readings.queue.contains(&iid));
                }
                assert!(
                    app.notifications
                        .iter()
                        .all(|notice| !notice.title.contains("held clean fixture")
                            && !notice.title.contains("held abnormal fixture"))
                );
                assert!(
                    app.workspace.instance(live_clean).is_none(),
                    "live clean control did not auto-close"
                );
                assert!(
                    app.workspace.instance(live_bad).is_some(),
                    "abnormal control should remain a tombstone"
                );
                assert!(
                    app.notifications
                        .iter()
                        .any(|notice| notice.title.contains("live clean fixture"))
                );
                assert!(
                    app.notifications
                        .iter()
                        .any(|notice| notice.title.contains("live abnormal fixture"))
                );
                assert!(app.exit_logged.contains(&live_bad));
            })
            .unwrap();
    });
}

/// One program that crashed and one that was through, while you were at a third. The names are
/// those of their panes.
fn a_crash_and_a_finish(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Uuid, Uuid, OwnedChild) {
    let pid = project(cx, window);
    let (crashed, crashed_view, crashed_child) = terminal(cx, window, pid);
    let (through, through_view, through_child) = terminal(cx, window, pid);
    let (_, _, beside) = terminal(cx, window, pid);
    window
        .update(cx, |app, window, cx| {
            app._status_timer = gpui::Task::ready(());
            app.settings.close_on_exit = false;
            app.notifications_enabled = false;
            app.show_terms = false;
            app.show_workspace_selector = false;
            for (pane, name) in [(crashed, "crashed"), (through, "through")] {
                let instance = app.workspace.instance_mut(pane).unwrap();
                instance.custom_name = Some(name.into());
                // Not a shell, so it chimes.
                instance.program = Some("agent".into());
            }
            app.tick(window, cx);
            app.add_notification(crashed, NotifKind::Blocked, "crashed", "close lifecycle");
        })
        .unwrap();
    crashed_child.terminate(2);
    through_child.terminate(0);
    for view in [&crashed_view, &through_view] {
        wait_for_view(cx, window, view, TerminalView::exited);
    }
    window
        .update(cx, |app, window, cx| app.tick(window, cx))
        .unwrap();
    (crashed, through, beside)
}

#[test]
fn a_crash_is_told_once_and_not_as_a_finish() {
    with_app(|cx, window| {
        let (crashed, through, _beside) = a_crash_and_a_finish(cx, window);
        window
            .update(cx, |app, _, _| {
                let later = Instant::now() + Duration::from_secs(1);
                let chime = |pane| (pane == crashed).then_some(AlertSound::Done);
                assert_eq!(app.alert_gate.due(chime, later), None, "it chimed");
                let told = |name: &str| -> Vec<(NotifKind, Option<Uuid>)> {
                    let entries = app.notifications.iter();
                    entries
                        .filter(|entry| entry.title.starts_with(name))
                        .map(|entry| (entry.kind, entry.instance))
                        .collect()
                };
                // With "needs input" gone as well: nobody waits for an answer.
                assert_eq!(told("crashed"), [(NotifKind::Error, None)]);
                assert_eq!(told("through"), [(NotifKind::Done, Some(through))]);
            })
            .unwrap();
    });
}

#[test]
fn a_click_on_a_crash_in_the_feed_goes_to_its_pane() {
    with_app_drawing_in(in_order, true, |cx, window| {
        let (crashed, _, _beside) = a_crash_and_a_finish(cx, window);
        assert_ne!(active(cx, window), Some(crashed));
        click_on_the_crash(cx, window);
        assert_eq!(active(cx, window), Some(crashed));
    });
}

/// Something else can have closed the pane, such as the loop that started its agent.
#[test]
fn a_crash_stays_in_the_feed_when_its_pane_is_gone() {
    let mut opened = Vec::new();
    // Closed after a restart, a pane can still be brought back for a while.
    for pane_is in ["held for Undo", "closed", "in another workspace"] {
        with_app_drawing_in(in_order, true, |cx, window| {
            let (crashed, _, _beside) = a_crash_and_a_finish(cx, window);
            window
                .update(cx, |app, _, cx| match pane_is {
                    "held for Undo" => {
                        app.hold_closes(vec![(crashed, false)], None, cx);
                        assert!(app.is_closing(crashed));
                    }
                    "closed" => app.close_pane(crashed, "test", true, cx),
                    _ => app.current_workspace = Some(Uuid::new_v4()),
                })
                .unwrap();
            assert_ne!(active(cx, window), Some(crashed));
            click_on_the_crash(cx, window);
            if active(cx, window) == Some(crashed) {
                opened.push(pane_is);
            } else {
                // It's still there to be clicked.
                click_on_the_crash(cx, window);
            }
        });
    }
    assert!(opened.is_empty(), "a click opened the pane {opened:?}");
}

fn active(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Option<Uuid> {
    window.read_with(cx, |app, _| app.active_instance).unwrap()
}

/// Click the crash's entry in the sidebar.
fn click_on_the_crash(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let entry = window
        .update(cx, |app, window, _| {
            window.refresh();
            let mut entries = app.notifications.iter();
            let entry = entries.find(|entry| entry.kind == NotifKind::Error);
            entry.expect("nothing tells of the crash").id
        })
        .unwrap();
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    let row = visual
        .debug_bounds(format!("notification {}", entry.simple()).leak())
        .expect("the entry is not on the screen");
    visual.simulate_click(row.center(), Modifiers::default());
}

#[test]
fn a_crashed_pane_says_that_it_ended_and_not_that_it_is_done() {
    with_app(|cx, window| {
        let (crashed, through, _beside) = a_crash_and_a_finish(cx, window);
        window
            .update(cx, |app, _, cx| {
                let says = |app: &MuxelApp, pane: Uuid| {
                    let status = app.terminal_view(pane).unwrap().read(cx).status();
                    let activity = &app.workspace.instance(pane).unwrap().activity;
                    let row = app.pane_status_label(pane, status, activity, cx);
                    let mut tray = app.build_tray_model(cx).agents.into_iter();
                    let tray = tray.find(|agent| agent.iid == pane).unwrap().label;
                    let row = row.split(" · ").next().unwrap();
                    let tray = tray.rsplit(" — ").next().unwrap();
                    format!("{row}, in the tray {tray}")
                };
                assert_eq!(says(app, crashed), "ended, in the tray ended");
                assert_eq!(says(app, through), "done, in the tray finished");
                // Only the connection has ended while muxel gets it back.
                app.reconnecting.insert(crashed, 1);
                assert_eq!(says(app, crashed), "done, in the tray finished");
            })
            .unwrap();
    });
}

/// The owned command emits real Codex OSC-title protocol bytes through its PTY.
/// No provider binary, injected runtime status or fake title-source callback is used.
fn title_terminal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    name: &str,
    state: &str,
) -> (Uuid, Entity<TerminalView>, OwnedChild) {
    agent_output_terminal(
        cx,
        window,
        pid,
        "codex",
        name,
        &format!("@echo \x1b]0;{name} ^| {state}\x07\r\n"),
    )
}

fn quiet_departure_terminal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
) -> (Uuid, OwnedChild) {
    let (iid, view, child) = title_terminal(cx, window, pid, "quiet departure fixture", "Ready");
    wait_for_view(cx, window, &view, |view| {
        view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
            && view.status() == AgentStatus::Idle
    });
    (iid, child)
}

fn draw_codex_prompt(child: &OwnedChild, draft: &str) {
    let screen = format!(
        "\x1b[?2004h\x1b[2J\x1b[H› {draft}\r\n\r\n  gpt-5.4 high · demo\x1b[1;{}H",
        3 + draft.len()
    );
    child.session.process_probe_output(screen.as_bytes());
}

#[test]
fn ctl_close_checks_the_box_even_while_the_title_says_ready() {
    use serde_json::json;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, child) = quiet_departure_terminal(cx, window, pid);
        let close = json!({"cmd":"close","agents":[pane]});
        child
            .session
            .process_probe_output(b"\x1b[2J\x1b[HPick a folder");
        let question = ask(cx, window, 9, close.clone());
        assert_eq!(question["reason"], "prompt_hidden", "{question}");

        draw_codex_prompt(&child, "half a message");
        let draft = ask(cx, window, 9, close.clone());
        assert_eq!(draft["code"], "draft_present", "{draft}");
        assert!(draft["error"].as_str().unwrap().contains("--force"));

        draw_codex_prompt(&child, "");
        let accepted = ask(cx, window, 9, close);
        assert_eq!(accepted["result"]["closed"], true, "{accepted}");
        // The other client can change the screen without a local keypress.
        let revision = child.session.input_rev();
        draw_codex_prompt(&child, "new draft");
        assert_eq!(child.session.input_rev(), revision);
        window
            .update(cx, |app, _, cx| {
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.close_groups[0].needs_decision);
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn ctl_close_focused_uses_the_popout_with_the_keyboard() {
    use serde_json::json;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (docked, _, first) = terminal(cx, window, pid);
        let (popped, view, second) = terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                app.pop_out_instance(popped, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let popup = window
            .update(cx, |app, _, _| {
                app.active_instance = Some(docked);
                app.popouts[&popped].window
            })
            .unwrap();
        popup
            .update(cx, |_, window, cx| {
                window.activate_window();
                window.focus(&view.read(cx).focus_handle(cx), cx);
            })
            .unwrap();
        cx.run_until_parked();
        let reply = ask(
            cx,
            window,
            9,
            json!({"cmd":"close","agents":["focused","active","."],"force":true}),
        );
        assert_eq!(
            reply["result"]["panes"][0]["uuid"],
            popped.to_string(),
            "{reply}"
        );
        window
            .read_with(cx, |app, _| {
                assert!(!app.is_closing(docked));
                assert!(app.is_closing(popped));
                assert!(!first.exited() && !second.exited());
            })
            .unwrap();
    });
}

#[test]
fn ctl_close_holds_the_whole_batch_or_none_and_undo_restores_both() {
    use serde_json::json;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (quiet, first) = quiet_departure_terminal(cx, window, pid);
        draw_codex_prompt(&first, "");
        let (busy, view, second) = title_terminal(cx, window, pid, "busy fixture", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let close =
            |force| json!({"cmd":"close","agents":[quiet, "busy fixture", busy],"force":force});
        let refused = ask(cx, window, 9, close(false));
        assert_eq!(refused["code"], "working", "{refused}");
        assert_eq!(refused["refused"][0]["uuid"], busy.to_string());
        assert_eq!(refused["refused"][0]["agent"], "busy fixture");
        assert_eq!(refused["refused"].as_array().unwrap().len(), 1);
        let mixed = ask(
            cx,
            window,
            9,
            json!({"cmd":"close","agents":["missing",busy,quiet]}),
        );
        assert_eq!(mixed["refused"][0]["code"], "unknown_agent", "{mixed}");
        assert_eq!(mixed["refused"][1]["code"], "working", "{mixed}");
        assert_eq!(mixed["refused"].as_array().unwrap().len(), 2);
        window
            .read_with(cx, |app, _| assert!(app.closing.is_empty()))
            .unwrap();

        let reply = ask(cx, window, 9, close(true));
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        let again = ask(cx, window, 9, close(true));
        assert_eq!(again["code"], "closing", "{again}");
        assert_eq!(again["refused"].as_array().unwrap().len(), 2);
        window
            .update(cx, |app, window, cx| {
                let group = &app.close_groups[0];
                assert_eq!(group.members, [quiet, busy]);
                assert_eq!(group.caller.as_deref(), Some("muxel ctl"));
                assert!(!app.closing[&quiet].forced);
                assert!(app.closing[&busy].forced);
                assert_eq!(reply["result"]["undo_until"], group.undo_until);
                assert_eq!(reply["result"]["panes"][1]["undo_until"], group.undo_until);
                assert!(app.workspace.project(pid).unwrap().instances().is_empty());
                app.undo_close(group.id, window, cx);
                assert_eq!(
                    app.workspace.project(pid).unwrap().instances(),
                    [quiet, busy]
                );
                assert!(!first.exited() && !second.exited());
            })
            .unwrap();
    });
}

#[test]
fn ctl_close_settles_a_shared_worktree_once_after_the_batch_expires() {
    for dirty in [false, true] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (first, _, _first_child) = terminal(cx, window, pid);
            let (last, _, _last_child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, first);
            window
                .update(cx, |app, _, _| join_worktree(app, last, wid, &path))
                .unwrap();
            let reply = ask(
                cx,
                window,
                9,
                serde_json::json!({"cmd":"close","agents":[first,last],"force":true}),
            );
            assert_eq!(reply["result"]["closed"], true, "{reply}");
            assert!(path.is_dir());
            // Work can still arrive during Undo. Force answers no file questions.
            let draft = path.join("draft.txt");
            if dirty {
                std::fs::write(&draft, "keep this").unwrap();
            }
            window
                .update(cx, |app, _, cx| {
                    assert!(app.is_closing(first) && app.is_closing(last));
                    app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                    assert!(app.workspace.instance(first).is_none());
                    assert!(app.workspace.instance(last).is_none());
                    if dirty {
                        assert_eq!(app.pending_worktree_dispose.len(), 1);
                        assert_eq!(app.pending_worktree_dispose[0].wid, wid);
                        app.dispose_worktree_keep(cx);
                        assert!(app.workspace.worktree(wid).unwrap().detached);
                        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "keep this");
                    } else {
                        assert!(app.workspace.worktree(wid).is_none());
                        assert!(!path.exists());
                    }
                    assert!(app.pending_worktree_dispose.is_empty());
                })
                .unwrap();
        });
    }
}

#[test]
fn ctl_close_even_forced_needs_permission_and_every_name_before_removing_an_exited_pane() {
    use serde_json::json;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (gone, view, child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, _| {
                // A status tick between requests would otherwise close the clean exit.
                app.settings.close_on_exit = false;
                app.settings.control_allow_shells = false;
            })
            .unwrap();
        child.terminate(0);
        wait_for_exit(cx, &child);
        wait_for_view(cx, window, &view, |view| view.exited());

        let batch = json!({"cmd":"close","agents":[gone,"absent"],"force":true});
        let refused = ask(cx, window, 9, batch.clone());
        assert_eq!(refused["code"], "command_permission_required", "{refused}");
        assert_eq!(
            refused["refused"][0]["agent"],
            gone.to_string(),
            "{refused}"
        );
        assert_eq!(refused["refused"][1]["agent"], "absent", "{refused}");

        window
            .update(cx, |app, _, _| app.settings.control_allow_shells = true)
            .unwrap();
        let refused = ask(cx, window, 9, batch);
        assert_eq!(refused["refused"].as_array().unwrap().len(), 1, "{refused}");
        assert_eq!(refused["refused"][0]["agent"], "absent", "{refused}");

        let close = json!({"cmd":"close","agents":[gone],"force":true});
        let reply = ask(cx, window, 9, close);
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        assert!(reply["result"]["undo_until"].is_null());
        window
            .read_with(cx, |app, _| assert!(app.workspace.instance(gone).is_none()))
            .unwrap();
    });
}

fn request_quiet_departure_close(app: &mut MuxelApp, iid: Uuid, cx: &mut gpui::Context<MuxelApp>) {
    use muxel_core::recoverable_close::{CloseClass, close_class};

    app.request_close_instance(iid, cx);
    assert!(app.confirm.is_none());
    assert!(app.is_closing(iid));
    assert!(!app.closing[&iid].forced);
    assert_eq!(close_class(app.closing[&iid].facts), CloseClass::Quiet);
}

fn agent_output_terminal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    agent: &str,
    name: &str,
    output: &str,
) -> (Uuid, Entity<TerminalView>, OwnedChild) {
    window
        .update(cx, |app, window, cx| {
            let root = app.workspace.project(pid).unwrap().root_path.clone();
            // cmd needs a normal drive path for its cwd.
            let directory = root.to_string_lossy();
            let directory = directory.strip_prefix(r"\\?\").unwrap_or(&directory);
            let folder_name = Uuid::new_v4().to_string();
            std::fs::create_dir(root.join(&folder_name)).unwrap();
            let relative_script = format!(r".\{folder_name}\{agent}.cmd");
            let script = Path::new(directory).join(&relative_script);
            std::fs::write(
                &script,
                format!("{output}:wait\r\n@set /p \"line=\" || exit /b\r\n@goto wait\r\n"),
            )
            .unwrap();
            let program = script.to_string_lossy();
            let mut instance = Instance::shell(pid);
            instance.program = Some(program.to_string());
            instance.custom_name = Some(name.into());
            let iid = instance.id;
            // Launch cmd directly so the process the test waits for also owns
            // the input loop and the project's working directory.
            let launch = TerminalLaunch::spawn(
                CommandSpec::program(
                    "cmd.exe",
                    vec!["/d".into(), "/q".into(), "/c".into(), relative_script],
                )
                .with_cwd(directory)
                .with_status_program(Some(agent.into())),
                (80, 24),
            )
            .unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
            let child = OwnedChild::new(view.read(cx).session().clone());
            app.workspace.add_instance(instance);
            let project = app.workspace.project_mut(pid).unwrap();
            if let Some(anchor) = project.first_instance() {
                assert!(add_tab(&mut project.layout, anchor, iid));
            } else {
                project.layout = Some(PaneNode::leaf(iid));
            }
            app.terminals.insert(iid, view.clone());
            (iid, view, child)
        })
        .unwrap()
}

#[test]
fn argv_startup_report_working_requires_a_decision_when_undo_expires() {
    use muxel_core::control::AgentState;
    use muxel_core::recoverable_close::CloseEvidence;

    for idle_at_admission in [true, false] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (iid, view, child) = window
                .update(cx, |app, window, cx| {
                    let root = app.workspace.project(pid).unwrap().root_path.clone();
                    let script = root.join("codex.cmd");
                    std::fs::write(&script, b"@echo %~1\r\n@more\r\n").unwrap();
                    let program = script.to_string_lossy();
                    let program = program.strip_prefix(r"\\?\").unwrap_or(&program);
                    let mut instance = Instance::shell(pid);
                    instance.program = Some(program.into());
                    instance.args = vec!["fixture-argv-prompt".into()];
                    let iid = instance.id;
                    let launch = TerminalLaunch::spawn(
                        CommandSpec::program(program, instance.args.clone())
                            .with_cwd(root.to_string_lossy()),
                        (80, 24),
                    )
                    .unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                    let child = OwnedChild::new(view.read(cx).session().clone());
                    app.workspace.add_instance(instance);
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                    app.terminals.insert(iid, view.clone());
                    app.terminal_launches.insert(iid, (Instant::now(), false));
                    (iid, view, child)
                })
                .unwrap();
            let initial = if idle_at_admission {
                (
                    &b"\x1b]7501;state=idle\x07"[..],
                    AgentStatus::Idle,
                    CloseEvidence::Program,
                )
            } else {
                (
                    &b"\x1b]7501;state=working\x07"[..],
                    AgentStatus::Working,
                    CloseEvidence::StartupReport,
                )
            };
            // ConPTY can strip unknown OSC. Feed the production parser, then
            // wake the live view to consume the report.
            child.session.process_probe_output(initial.0);
            child.session.clear_bell();
            wait_for_view(cx, window, &view, |view| {
                view.visible_text().contains("fixture-argv-prompt")
                    && view.status() == initial.1
                    && matches!(
                        view.runtime_snapshot().reason,
                        TerminalStatusReason::ProgramStatus(_)
                    )
            });
            let (before, deadline) = window
                .update(cx, |app, _, cx| {
                    assert!(app.in_startup_window(iid));
                    app.request_close_instance(iid, cx);
                    assert!(app.confirm.is_none());
                    let held = &app.closing[&iid];
                    assert!(!held.forced);
                    assert_eq!(held.facts.evidence, initial.2);
                    (held.facts, app.close_groups[0].deadline)
                })
                .unwrap();
            if idle_at_admission {
                child
                    .session
                    .process_probe_output(b"\x1b]7501;state=working\x07");
                child.session.clear_bell();
                wait_for_view(cx, window, &view, |view| {
                    view.status() == AgentStatus::Working
                        && matches!(
                            view.runtime_snapshot().reason,
                            TerminalStatusReason::ProgramStatus(_)
                        )
                });
            }
            window
                .update(cx, |app, _, cx| {
                    let now = app.close_facts(iid, cx);
                    assert!(app.in_startup_window(iid));
                    assert!(
                        !child.session.has_submitted_turn(),
                        "argv bypasses pane input"
                    );
                    assert_eq!(
                        now,
                        muxel_core::recoverable_close::CloseFacts {
                            status: AgentState::Idle,
                            evidence: CloseEvidence::StartupReport,
                            ..before
                        },
                        "no close revision changed"
                    );
                    app.expire_closes(deadline, cx);
                    assert!(
                        app.is_closing(iid),
                        "startup working was treated as rest at expiry"
                    );
                    assert!(app.close_groups[0].needs_decision);
                    assert!(!child.exited());
                })
                .unwrap();
        });
    }
}

#[test]
fn working_workflow_author_and_reviewer_use_the_normal_close_question() {
    use crate::workflow_engine::{StepSpawn, Ticket};
    use muxel_core::control::AgentState;
    use muxel_core::recoverable_close::CloseEvidence;
    use muxel_core::workflow::run::StepKind;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let panes = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                let root = app.workspace.project(pid).unwrap().root_path.clone();
                let shim = root.join("codex.cmd");
                std::fs::write(
                    &shim,
                    b"@echo \x1b]0;workflow fixture ^| Working\x07\r\n@more\r\n",
                )
                .unwrap();
                let mut preset = muxel_core::AgentPreset::codex();
                let program = shim.to_string_lossy();
                preset.program = Some(program.strip_prefix(r"\\?\").unwrap_or(&program).into());
                let mut panes = Vec::new();
                for kind in [
                    StepKind::Author,
                    StepKind::Review {
                        step: 0,
                        attempt: 1,
                    },
                ] {
                    let spawn = StepSpawn {
                        ticket: Ticket {
                            workflow: Uuid::new_v4(),
                            run: Uuid::new_v4(),
                        },
                        kind,
                        project: pid,
                        preset: preset.clone(),
                        pane_name: format!("{kind:?} fixture"),
                        prompt: "workflow fixture instruction".into(),
                        auto_mode_presses: 0,
                        dir: root.clone(),
                        worktree: None,
                        beside: panes.first().copied(),
                    };
                    panes.push(app.spawn_workflow_step_for_test(spawn, window, cx).unwrap());
                }
                panes
            })
            .unwrap();
        for iid in panes {
            let deadline = Instant::now() + Duration::from_secs(10);
            let view = loop {
                // Deferred spawning uses the GPUI clock for its first frame
                // and the pane layout timeout, even with drawing skipped.
                cx.executor().advance_clock(Duration::from_millis(10));
                cx.run_until_parked();
                let (view, pending, error) = window
                    .read_with(cx, |app, _| {
                        (
                            app.terminal_view(iid).cloned(),
                            app.terminal_launching.contains_key(&iid),
                            app.failed_launches.get(&iid).cloned(),
                        )
                    })
                    .unwrap();
                if let Some(view) = view {
                    break view;
                }
                assert!(error.is_none(), "workflow step refused launch: {error:?}");
                assert!(
                    Instant::now() < deadline,
                    "workflow step failed to launch (pending: {pending})"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            let child = view.read_with(cx, |view, _| OwnedChild::new(view.session().clone()));
            wait_for_view(cx, window, &view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            window
                .update(cx, |app, _, cx| {
                    let facts = app.close_facts(iid, cx);
                    assert_eq!(
                        (facts.status, facts.evidence),
                        (AgentState::Working, CloseEvidence::Title)
                    );
                    app.request_close_instance(iid, cx);
                    let question = app.confirm.as_ref().expect("mid-step workflow pane asks");
                    assert!(
                        matches!(&question.action, ConfirmAction::CloseBatch(ids) if ids == &[iid])
                    );
                    assert!(!app.is_closing(iid));
                    assert!(!child.exited());
                    app.cancel_confirm(cx);
                })
                .unwrap();
        }
    });
}

#[test]
fn auto_continue_withholds_delayed_enter_while_a_close_is_held() {
    // Without the close it comes, so nothing else here holds it back.
    for held in [true, false] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let name = "quiet departure fixture";
            // It shows nothing of what is typed. Once its own text is there, only the test draws.
            let hold = ":hold\r\n@pause >nul\r\n@goto hold\r\n";
            let output = format!("@echo \x1b]0;{name} ^| Ready\x07started\r\n{hold}");
            let (iid, view, child) = agent_output_terminal(cx, window, pid, "codex", name, &output);
            wait_for_view(cx, window, &view, |view| {
                view.visible_text().contains("started")
                    && view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Idle
            });
            let before = child.session.prompt_input_rev();
            window
                .update(cx, |app, _, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.toggle_auto_continue(iid, cx);
                    app.send_continue(iid, cx);
                    if held {
                        request_quiet_departure_close(app, iid, cx);
                    }
                })
                .unwrap();
            let typed = child.session.prompt_input_rev();
            assert_ne!(before, typed, "auto-continue must actually type the draft");
            assert!(!child.session.has_submitted_turn());
            cx.run_until_parked();
            // Codex's input box with the message in it, which would get its Enter now.
            let input_box =
                "\x1b[?2004h\x1b[2J\x1b[H› continue\r\n\r\n  gpt-5.4 high · demo\x1b[1;11H";
            child.session.process_probe_output(input_box.as_bytes());
            wait_for_enter(cx, &child.session);
            let entered = child.session.prompt_input_rev() != typed;
            assert_eq!(entered, !held, "held: {held}");
            assert_eq!(child.session.has_submitted_turn(), !held, "held: {held}");
        });
    }
}

#[test]
fn close_account_restoring_provider_title_working_still_asks() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (iid, view, child) = title_terminal(cx, window, pid, "restored fixture", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        window
            .update(cx, |app, _, cx| {
                app.restoring_activity.insert(iid);
                assert!(!child.session.has_submitted_turn());
                app.request_close_instance(iid, cx);
                let pending = app.confirm.as_ref().expect("a restored active turn asks");
                assert!(matches!(&pending.action, ConfirmAction::CloseBatch(ids) if ids == &[iid]));
                assert!(!app.is_closing(iid));
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn close_question_answered_with_dont_ask_again_turns_the_setting_off() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (iid, view, _child) = title_terminal(cx, window, pid, "stop asking", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        window
            .update(cx, |app, window, cx| {
                app.restoring_activity.insert(iid);
                app.request_close_instance(iid, cx);
                assert!(app.confirm.is_some());
                app.set_confirm_stop_asking(true, cx);
                app.cancel_confirm(cx);
                assert!(app.settings.confirm_close_terminal);

                app.request_close_instance(iid, cx);
                assert!(!app.confirm_stop_asking, "a cancelled tick carried over");
                app.set_confirm_stop_asking(true, cx);
                app.run_confirm(window, cx);
                assert!(!app.settings.confirm_close_terminal);
                assert!(app.is_closing(iid));

                app.undo_latest_close(window, cx);
                assert!(!app.is_closing(iid));
                app.request_close_instance(iid, cx);
                assert!(app.confirm.is_none(), "the question came back");
                assert!(app.is_closing(iid));
            })
            .unwrap();
    });
}

#[test]
fn bell_only_counts_down_until_the_agent_writes_again() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (iid, view, child) = agent_output_terminal(
            cx,
            window,
            pid,
            "amp",
            "bell fixture",
            concat!(
                "@powershell.exe -NoLogo -NoProfile -NonInteractive -Command \"",
                "[Console]::WriteLine('ready to ring'); ",
                "while (-not (Test-Path ring)) { Start-Sleep -Milliseconds 30 }; ",
                "[Console]::Write([char]7); ",
                "while (-not (Test-Path resume)) { Start-Sleep -Milliseconds 30 }; ",
                "[Console]::WriteLine('writing again')\"\r\n",
            ),
        );
        let root = window
            .read_with(cx, |app, _| {
                app.workspace.project(pid).unwrap().root_path.clone()
            })
            .unwrap();
        wait_for_view(cx, window, &view, |view| {
            view.visible_text().contains("ready to ring")
        });
        std::fs::write(root.join("ring"), []).unwrap();
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::Bell
                && view.status() == AgentStatus::Done
                && view.session().bell_is_current()
        });
        let deadline = window
            .update(cx, |app, _, cx| {
                assert_eq!(
                    view.read(cx).runtime_snapshot().coverage,
                    muxel_terminal::TerminalStatusCoverage::ActivityOnly
                );
                app.request_close_instance(iid, cx);
                assert!(app.is_closing(iid), "a bell-only report gives Undo");
                assert!(app.confirm.is_none());
                assert!(!app.closing[&iid].forced);
                let (label, _) = app.close_chip_text(app.close_groups.last().unwrap());
                assert!(label.ends_with(" · only a bell indicated idle"), "{label}");
                assert!(!child.exited());
                app.close_groups[0].deadline
            })
            .unwrap();
        std::fs::write(root.join("resume"), []).unwrap();
        wait_for_view(cx, window, &view, |view| {
            view.visible_text().contains("writing again")
        });
        window
            .update(cx, |app, _, cx| {
                assert_eq!(
                    view.read(cx).runtime_snapshot().reason,
                    TerminalStatusReason::Bell
                );
                app.expire_closes(deadline, cx);
                assert!(
                    app.is_closing(iid),
                    "new output during Undo must preserve the process"
                );
                assert!(app.close_groups[0].needs_decision);
                assert!(!child.exited());
            })
            .unwrap();
    });
}

#[test]
fn batch_close_splits_quiet_and_active_members() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (anchor, _, _anchor_child) = terminal(cx, window, pid);
        let (quiet, quiet_view, quiet_child) =
            title_terminal(cx, window, pid, "quiet fixture", "Ready");
        let (busy, busy_view, busy_child) =
            title_terminal(cx, window, pid, "busy fixture", "Working");
        let (uncertain, uncertain_view, uncertain_child) = agent_output_terminal(
            cx,
            window,
            pid,
            "amp",
            "bell fixture",
            "@echo finished\x07\r\n",
        );
        wait_for_view(cx, window, &quiet_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        wait_for_view(cx, window, &busy_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        wait_for_view(cx, window, &uncertain_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::Bell
                && view.status() == AgentStatus::Done
        });
        window.update(cx, |app, window, cx| {
            app.close_other_tabs(anchor, window, cx);
            let pending = app.confirm.as_ref().expect("mixed batch prompts once");
            assert!(matches!(&pending.action, ConfirmAction::CloseBatch(ids) if ids.as_slice() == [quiet, busy, uncertain]));
            assert!(pending.message.contains("busy fixture"));
            assert!(!pending.message.contains("quiet fixture"));
            assert!(!app.is_closing(quiet));
            assert!(!app.is_closing(busy));
            assert!(!app.is_closing(uncertain));
        }).unwrap();
        let (new_tab, _, new_child) = terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                app.run_close_alternative(cx);
                assert!(app.is_closing(quiet));
                assert!(!app.closing[&quiet].forced);
                assert!(!app.is_closing(busy));
                assert!(!app.is_closing(uncertain));
                assert!(!app.is_closing(new_tab));
                assert_eq!(app.close_groups.len(), 1);
                assert_eq!(app.close_groups[0].members, vec![quiet]);
                app.undo_latest_close(window, cx);
                // Repeat the original captured selection and confirm all. The tab
                // created while the first prompt was open remains excluded.
                app.request_recoverable_close(vec![quiet, busy, uncertain], cx);
                app.run_confirm(window, cx);
                assert!(app.is_closing(quiet));
                assert!(app.is_closing(busy));
                assert!(app.closing[&quiet].forced);
                assert!(app.closing[&busy].forced);
                assert!(app.closing[&uncertain].forced);
                assert_eq!(app.close_groups.len(), 1);
                assert_eq!(app.close_groups[0].members, vec![quiet, busy, uncertain]);
                assert_eq!(
                    app.workspace.project(pid).unwrap().instances(),
                    vec![anchor, new_tab]
                );
                assert!(!quiet_child.exited());
                assert!(!busy_child.exited());
                assert!(!uncertain_child.exited());
                assert!(!new_child.exited());
            })
            .unwrap();
    });
}

// Git's worktree argv rejects the verbatim prefix returned by canonicalizing
// the isolated test root. Keep actual fixture metadata on a normal drive path.
fn git_fixture_path(path: PathBuf) -> PathBuf {
    let value = path.to_string_lossy();
    PathBuf::from(value.strip_prefix(r"\\?\").unwrap_or(&value))
}

/// Run git in a fixture repository and return what it printed.
fn git_fixture(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "core.hooksPath=NUL",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Muxel test",
            "-c",
            "user.email=muxel-test@example.invalid",
        ])
        .arg("-C")
        .arg(root)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git inside disposable fixture");
    assert!(
        output.status.success(),
        "fixture git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A program outside every pane, with `dir` as its current folder, on a
/// console of its own as an agent's helper process runs. Closing a pane never
/// ends it. Killed by its own handle when dropped.
struct FolderHolder(std::process::Child);

impl FolderHolder {
    fn start(dir: &Path, ready: &Path) -> Self {
        use std::os::windows::process::CommandExt;
        // `cmd /k` runs its first command once it is in `dir`, then waits on
        // the open stdin.
        let child = std::process::Command::new("cmd.exe")
            .raw_arg(format!("/d /q /k type nul > \"{}\"", ready.display()))
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .expect("start the folder's holder");
        let holder = Self(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the folder's holder never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        holder
    }
}

impl Drop for FolderHolder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Windows won't delete a folder a running program has as its current folder.
/// `git worktree remove` then drops the registration but leaves the folder, so
/// nothing can retry it through git and discarding must say where it is.
#[test]
fn discard_reports_a_worktree_folder_a_program_still_uses() {
    reports_a_folder_in_use(|app, wid, _, cx| app.discard_worktree(wid, cx));
}

/// **Delete worktree** in the Changes panel meets the same folder.
#[test]
fn delete_reports_a_worktree_folder_a_program_still_uses() {
    reports_a_folder_in_use(|app, wid, window, cx| {
        let delete = ConfirmAction::DeleteWorktreeFromPanel { wid };
        app.request_confirm("", "", "", delete, cx);
        app.run_confirm(window, cx);
    });
}

fn reports_a_folder_in_use(remove: fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>)) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let data = git_fixture_path(muxel_store::data_dir().unwrap());
        let path = data.join("held-worktree");
        let wid = window
            .update(cx, |app, _, _| {
                let root = app.workspace.project(pid).unwrap().root_path.clone();
                git_fixture(&root, &["init", "--initial-branch=main"]);
                git_fixture(&root, &["commit", "--allow-empty", "-m", "fixture"]);
                git_fixture(
                    &root,
                    &[
                        "worktree",
                        "add",
                        "-b",
                        "muxel/held-fixture",
                        path.to_str().unwrap(),
                    ],
                );
                let wid = Uuid::new_v4();
                app.workspace.add_worktree(Worktree {
                    id: wid,
                    project_id: pid,
                    name: "held fixture".into(),
                    path: path.clone(),
                    branch: "muxel/held-fixture".into(),
                    color: 0,
                    detached: false,
                    base: None,
                });
                wid
            })
            .unwrap();
        let _holder = FolderHolder::start(&path, &data.join("holder.ready"));
        window
            .update(cx, |app, window, cx| remove(app, wid, window, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(path.is_dir(), "the held folder was deleted after all");
        let root = window
            .read_with(cx, |app, _| {
                app.workspace.project(pid).unwrap().root_path.clone()
            })
            .unwrap();
        let listed = git_fixture(&root, &["worktree", "list", "--porcelain"]);
        assert!(
            !listed.contains("held-worktree"),
            "git still lists it: {listed}"
        );
        let branch = git_fixture(&root, &["branch", "--list", "muxel/held-fixture"]);
        assert_eq!(branch.trim(), "", "git kept the branch");
        let shown = path.display().to_string();
        window
            .read_with(cx, |app, _| {
                assert!(app.workspace.worktree(wid).is_none());
                assert_eq!(
                    said_about(app, &shown),
                    [(
                        "Worktree folder left on disk".to_string(),
                        format!(
                            "The worktree and its branch were removed, but {shown} could not be \
                             deleted, usually because a program is still using it. Delete the \
                             folder once that program has exited."
                        )
                    )],
                    "it left {shown} without saying so"
                );
            })
            .unwrap();
    });
}

/// The error notifications that name `path`, as (title, detail).
fn said_about(app: &MuxelApp, path: &str) -> Vec<(String, String)> {
    app.notifications
        .iter()
        .filter(|n| matches!(n.kind, NotifKind::Error) && n.subtitle.contains(path))
        .map(|n| (n.title.to_string(), n.subtitle.to_string()))
        .collect()
}

/// Git refuses outright to remove a locked worktree: it stays registered, its
/// folder whole and its branch checked out. Discarding one must say git kept
/// it, with git's reason, and never tell the user to delete what is still a
/// working checkout.
#[test]
fn discarding_a_worktree_git_keeps_says_so_without_delete_advice() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let data = git_fixture_path(muxel_store::data_dir().unwrap());
        let path = data.join("kept-worktree");
        let (root, wid) = window
            .update(cx, |app, _, _| {
                let root = app.workspace.project(pid).unwrap().root_path.clone();
                git_fixture(&root, &["init", "--initial-branch=main"]);
                git_fixture(&root, &["commit", "--allow-empty", "-m", "fixture"]);
                let worktree = path.to_str().unwrap();
                git_fixture(
                    &root,
                    &["worktree", "add", "-b", "muxel/kept-fixture", worktree],
                );
                git_fixture(&root, &["worktree", "lock", worktree]);
                let wid = Uuid::new_v4();
                app.workspace.add_worktree(Worktree {
                    id: wid,
                    project_id: pid,
                    name: "kept fixture".into(),
                    path: path.clone(),
                    branch: "muxel/kept-fixture".into(),
                    color: 0,
                    detached: false,
                    base: None,
                });
                (root, wid)
            })
            .unwrap();
        window
            .update(cx, |app, _, cx| app.discard_worktree(wid, cx))
            .unwrap();
        assert!(
            path.join(".git").is_file(),
            "the locked checkout lost its files"
        );
        let listed = git_fixture(&root, &["worktree", "list", "--porcelain"]);
        assert!(listed.contains("kept-worktree"), "git dropped it: {listed}");
        let branch = git_fixture(&root, &["branch", "--list", "muxel/kept-fixture"]);
        assert_ne!(branch.trim(), "", "git deleted the checked-out branch");
        let shown = path.display().to_string();
        window
            .read_with(cx, |app, _| {
                let said = said_about(app, &shown);
                let [(title, detail)] = said.as_slice() else {
                    panic!("one notification should name {shown}: {said:?}");
                };
                assert_eq!(title, "Worktree not removed");
                for claim in ["was removed", "were removed", "Delete the folder"] {
                    assert!(!detail.contains(claim), "it says {claim:?}: {detail}");
                }
                assert!(
                    detail.contains("muxel/kept-fixture"),
                    "the kept branch: {detail}"
                );
                assert!(
                    detail.contains("cannot remove a locked working tree"),
                    "git's reason: {detail}"
                );
            })
            .unwrap();
    });
}

#[test]
fn review_close_dirty_worktree_keep_preserves_the_busy_agent_and_undo() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, view, child) = title_terminal(cx, window, pid, "dirty busy fixture", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        window
            .update(cx, |app, window, cx| {
                let root = app.workspace.project(pid).unwrap().root_path.clone();
                git_fixture(&root, &["init", "--initial-branch=main"]);
                git_fixture(&root, &["commit", "--allow-empty", "-m", "fixture"]);
                let worktree_path =
                    git_fixture_path(muxel_store::data_dir().unwrap().join("owned-worktree"));
                git_fixture(
                    &root,
                    &[
                        "worktree",
                        "add",
                        "-b",
                        "muxel/close-fixture",
                        worktree_path.to_str().unwrap(),
                    ],
                );
                let draft = worktree_path.join("draft.txt");
                std::fs::write(&draft, "keep this work\n").unwrap();
                let wid = Uuid::new_v4();
                app.workspace.add_worktree(Worktree {
                    id: wid,
                    project_id: pid,
                    name: "close fixture".into(),
                    path: worktree_path.clone(),
                    branch: "muxel/close-fixture".into(),
                    color: 0,
                    detached: false,
                    base: None,
                });
                let instance = app.workspace.instance_mut(pane).unwrap();
                instance.worktree_id = Some(wid);
                instance.worktree_path = Some(worktree_path.clone());
                instance.worktree_branch = Some("muxel/close-fixture".into());
                app.request_close_instance(pane, cx);
                let pending = app
                    .pending_worktree_dispose
                    .front()
                    .expect("worktree decision must precede close");
                assert_eq!(pending.wid, wid);
                assert_eq!(pending.close_after, vec![pane]);
                assert!(pending.changed > 0);
                assert!(app.confirm.is_none(), "worktree must be the sole prompt");
                assert!(!app.is_closing(pane));
                assert!(
                    !child.exited(),
                    "preflight killed the terminal before the choice"
                );
                app.dispose_worktree_keep(cx);
                assert!(
                    app.workspace.instance(pane).is_some(),
                    "Keep killed the busy agent"
                );
                assert!(
                    app.confirm.is_some(),
                    "busy worktree close must ask before holding"
                );
                app.run_confirm(window, cx);
                assert!(app.is_closing(pane));
                assert!(app.closing_until(pane).is_some());
                assert!(!child.exited(), "the Undo hold killed the busy agent");
                assert!(app.pending_worktree_dispose.is_empty());
                assert_eq!(std::fs::read_to_string(&draft).unwrap(), "keep this work\n");
                app.undo_latest_close(window, cx);
                assert!(!app.is_closing(pane));
                assert!(app.workspace.instance(pane).is_some());
                assert!(!child.exited());
                assert!(worktree_path.is_dir());
            })
            .unwrap();
    });
}

#[test]
fn ctl_close_undo_reopens_the_current_page_but_a_saved_file_closes_at_once() {
    use serde_json::json;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let address = "https://example.test/second";
        let (file, page) = window
            .update(cx, |app, window, cx| {
                let path = app
                    .workspace
                    .project(pid)
                    .unwrap()
                    .root_path
                    .join("saved.txt");
                std::fs::write(&path, "saved").unwrap();
                let file = Instance::editor(pid, Some(path));
                let page = Instance::browser(pid, "https://example.test/first".into());
                let ids = (file.id, page.id);
                app.workspace.add_instance(file);
                app.workspace.add_instance(page);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                *layout = Some(PaneNode::leaf(ids.0));
                assert!(add_tab(layout, ids.0, ids.1));
                app.spawn_project_terminals_now(pid, window, cx);
                app.browsers[&ids.1].update(cx, |view, _| view.commit_for_test(address));
                ids
            })
            .unwrap();
        let reply = ask(cx, window, 9, json!({"cmd":"close","agents":[page,file]}));
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        assert!(reply["result"]["panes"][0]["undo_until"].is_number());
        assert!(reply["result"]["panes"][1]["undo_until"].is_null());
        window
            .update(cx, |app, window, cx| {
                assert!(app.browser_view(page).is_none());
                assert!(app.workspace.instance(file).is_none());
                assert!(app.is_closing(page));
                app.undo_latest_close(window, cx);
                assert_eq!(app.workspace.project(pid).unwrap().instances(), [page]);
                assert_eq!(app.browsers[&page].read(cx).url(), address);
                assert!(!app.terminals.contains_key(&page));
            })
            .unwrap();
        let reply = ask(cx, window, 9, json!({"cmd":"close","agents":[page]}));
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        window
            .update(cx, |app, _, cx| {
                app.expire_closes(app.close_groups[0].deadline, cx);
                assert!(app.workspace.instance(page).is_none());
                assert!(app.close_groups.is_empty());
            })
            .unwrap();
    });
}

#[test]
fn ctl_close_cannot_discard_composing_text_even_between_windows() {
    use gpui::EntityInputHandler;
    use serde_json::json;

    with_app(|cx, window| {
        let pid = project(cx, window);
        let (quiet, _child) = quiet_departure_terminal(cx, window, pid);
        let file = window
            .update(cx, |app, window, cx| {
                let file = Instance::editor(pid, None);
                let id = file.id;
                app.workspace.add_instance(file);
                assert!(add_tab(
                    &mut app.workspace.project_mut(pid).unwrap().layout,
                    quiet,
                    id
                ));
                app.spawn_project_pane(id, window, cx);
                let input = app.editors[&id].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_and_mark_text_in_range(None, "あ", None, window, cx);
                });
                id
            })
            .unwrap();
        for moving in [false, true] {
            if moving {
                window
                    .update(cx, |app, _, cx| {
                        let editor = app.editors.remove(&file).unwrap();
                        app.pending_editor_rebuild
                            .push((file, EditorSnapshot::capture(&editor, cx)));
                    })
                    .unwrap();
            }
            let close = json!({"cmd":"close","agents":[quiet,file],"force":true});
            let refused = ask(cx, window, 9, close);
            assert_eq!(refused["refused"][0]["reason"], "unsaved_text", "{refused}");
            window
                .read_with(cx, |app, cx| {
                    assert!(!app.is_closing(quiet));
                    assert!(app.has_unsaved_text(file, cx));
                })
                .unwrap();
        }
        window
            .update(cx, |app, window, cx| {
                app.drain_editor_redocks(window, cx);
                app.pop_out_instance(file, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| assert!(app.popouts.contains_key(&file)))
            .unwrap();
        let close = json!({"cmd":"close","agents":[file],"force":true});
        let refused = ask(cx, window, 9, close);
        assert_eq!(refused["refused"][0]["reason"], "unsaved_text", "{refused}");
        window
            .read_with(cx, |app, _| assert!(app.popouts.contains_key(&file)))
            .unwrap();
    });
}

#[test]
fn ime_text_requires_confirmation_before_editor_close() {
    use gpui::EntityInputHandler;

    for unmark in [false, true] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            window
                .update(cx, |app, window, cx| {
                    let path = app.workspace.project(pid).unwrap().root_path.join("ime.txt");
                    std::fs::write(&path, "one\n").unwrap();
                    let instance = Instance::editor(pid, Some(path.clone()));
                    let iid = instance.id;
                    let config = app.editor_config();
                    let editor = cx.new(|cx| {
                        crate::editor::EditorView::open(Some(path), config, window, cx)
                    });
                    app.workspace.add_instance(instance);
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                    app.editors.insert(iid, editor.clone());
                    let input = editor.read(cx).input_for_test();
                    input.update(cx, |input, cx| {
                        input.replace_and_mark_text_in_range(None, "あ", None, window, cx);
                        if unmark {
                            input.unmark_text(window, cx);
                        }
                    });
                    app.request_close_instance(iid, cx);
                    assert!(
                        matches!(app.confirm.as_ref().map(|p| &p.action),
                            Some(ConfirmAction::SaveEditorBeforeClose { iid: pending, .. }) if *pending == iid),
                        "closing discarded IME text without an unsaved-changes choice"
                    );
                    assert_eq!(editor.read(cx).text(cx), "あone\n");
                    assert!(app.workspace.instance(iid).is_some());
                    app.cancel_confirm(cx);

                    // Pop-out rebuilds from this snapshot without a marked range.
                    let snapshot = EditorSnapshot::capture(&editor, cx);
                    assert!(snapshot.dirty, "pop-out captured composing text as clean");
                    assert_eq!(snapshot.text, "あone\n");

                    if !unmark {
                        input.update(cx, |input, cx| {
                            input.replace_and_mark_text_in_range(None, "", None, window, cx);
                        });
                        app.request_close_instance(iid, cx);
                        assert!(app.confirm.is_none(), "cancelled composition is clean");
                        assert!(app.workspace.instance(iid).is_none());
                    }
                })
                .unwrap();
        });
    }
}

#[test]
fn cancellation_callbacks_allow_clean_editor_close() {
    use gpui::EntityInputHandler;

    for explicit_range in [false, true] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (iid, editor) = window
                .update(cx, |app, window, cx| {
                    let path = app
                        .workspace
                        .project(pid)
                        .unwrap()
                        .root_path
                        .join("cancel.txt");
                    std::fs::write(&path, "one\n").unwrap();
                    let instance = Instance::editor(pid, Some(path.clone()));
                    let iid = instance.id;
                    let config = app.editor_config();
                    let editor = cx
                        .new(|cx| crate::editor::EditorView::open(Some(path), config, window, cx));
                    app.workspace.add_instance(instance);
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                    app.editors.insert(iid, editor.clone());
                    editor.read(cx).input_for_test().update(cx, |input, cx| {
                        input.replace_and_mark_text_in_range(None, "あ", None, window, cx);
                        let range = if explicit_range {
                            input.marked_text_range(window, cx)
                        } else {
                            None
                        };
                        input.replace_text_in_range(range, "", window, cx);
                    });
                    (iid, editor)
                })
                .unwrap();
            // Deliver Change before closing, as separate input and close events do.
            cx.run_until_parked();
            let (asked, exists, text) = window
                .update(cx, |app, _, cx| {
                    app.request_close_instance(iid, cx);
                    (
                        app.confirm.is_some(),
                        app.workspace.instance(iid).is_some(),
                        editor.read(cx).text(cx),
                    )
                })
                .unwrap();
            assert_eq!(text, "one\n");
            assert!(
                !asked,
                "cancelled unchanged text caused a false save prompt"
            );
            assert!(!exists, "the clean editor did not close");
        });
    }
}

#[test]
fn dirty_editor_cancel_and_save_failure_preserve_the_draft_until_discarded() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (iid, editor) = window.update(cx, |app, window, cx| {
            // A directory is a deterministic unwritable file target on Windows;
            // this does not rely on ACLs or the account's privileges.
            let path = app.workspace.project(pid).unwrap().root_path.clone();
            let instance = Instance::editor(pid, Some(path.clone()));
            let iid = instance.id;
            let snapshot = EditorSnapshot {
                text: "unsaved draft".into(),
                path: Some(path),
                language: "text".into(),
                cursor: None,
                dirty: true,
                clean_text: Default::default(),
                external_change: None,
                disk_stamp: None,
                show_rendered: false,
                remote_pending: false,
                on_host: false,
                remote_image: None,
                unreadable: None,
                known_text: Default::default(),
                diff_dir: None,
            };
            let editor = snapshot.build(app.editor_config(), window, cx);
            app.workspace.add_instance(instance);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            app.editors.insert(iid, editor.clone());
            app.request_close_instance(iid, cx);
            assert!(matches!(app.confirm.as_ref().map(|p| &p.action), Some(ConfirmAction::SaveEditorBeforeClose { iid: pending, .. }) if *pending == iid));
            app.cancel_confirm(cx);
            assert!(app.workspace.instance(iid).is_some());
            assert!(editor.read(cx).is_dirty(cx));
            assert_eq!(editor.read(cx).text(cx), "unsaved draft");
            app.request_close_instance(iid, cx);
            app.run_confirm(window, cx);
            (iid, editor)
        }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let failed = window
                .read_with(cx, |app, _| {
                    app.notifications.iter().any(|notice| {
                        matches!(notice.kind, NotifKind::Error)
                            && notice.title == super::t("Save failed").as_ref()
                    })
                })
                .unwrap();
            if failed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "actual editor save failure was not reported"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        window
            .update(cx, |app, _, cx| {
                assert!(app.workspace.instance(iid).is_some());
                assert_eq!(app.editors.get(&iid), Some(&editor));
                assert!(editor.read(cx).is_dirty(cx));
                assert_eq!(editor.read(cx).text(cx), "unsaved draft");
                assert!(!app.is_closing(iid));
                app.request_close_instance(iid, cx);
                app.run_close_alternative(cx);
                assert!(app.workspace.instance(iid).is_none());
                assert!(!app.editors.contains_key(&iid));
                assert!(app.close_groups.is_empty());
            })
            .unwrap();
    });
}

#[test]
fn workspace_switch_retries_a_failed_close_flush_before_leaving() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, child) = quiet_departure_terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                let previous = app.current_workspace.unwrap();
                let next = Uuid::new_v4();
                app.workspaces.workspaces.extend([
                    WorkspaceMeta {
                        id: previous,
                        name: "previous".into(),
                    },
                    WorkspaceMeta {
                        id: next,
                        name: "target".into(),
                    },
                ]);
                let target_root = muxel_store::data_dir().unwrap().join("retry-target");
                std::fs::create_dir_all(&target_root).unwrap();
                let mut target = Workspace::default();
                let target_project = target.add_project(Project::new("target", target_root));
                muxel_store::save_workspace_to(
                    &muxel_store::workspace_doc_path(next).unwrap(),
                    &target,
                )
                .unwrap();
                request_quiet_departure_close(app, pane, cx);
                let old_path = muxel_store::workspace_doc_path(previous).unwrap();
                let saved_countdown = old_path.with_extension("before-close.json");
                let saved = muxel_store::load_workspace_from(&old_path).unwrap();
                assert!(
                    saved.instance(pane).is_some(),
                    "fixture must retain a recoverable countdown document"
                );
                // Replace only this isolated fixture file with an empty directory.
                // The real store's atomic rename must fail regardless of privileges.
                std::fs::rename(&old_path, &saved_countdown).unwrap();
                std::fs::create_dir(&old_path).unwrap();
                app.enter_workspace(next, window, cx);
                assert_eq!(
                    app.current_workspace,
                    Some(previous),
                    "failed flush must veto switch"
                );
                assert!(app.save_errors.contains_key(&SaveTarget::Workspace));
                assert!(
                    app.workspace.instance(pane).is_none(),
                    "first attempt should finalize the close"
                );
                assert!(!app.is_closing(pane));
                std::fs::remove_dir(&old_path).unwrap();
                std::fs::rename(&saved_countdown, &old_path).unwrap();
                assert!(
                    muxel_store::load_workspace_from(&old_path)
                        .unwrap()
                        .instance(pane)
                        .is_some()
                );
                // No held group remains to trigger the original finalize-only save
                // condition. A second attempt must still flush the pending removal.
                app.enter_workspace(next, window, cx);
                assert_eq!(app.current_workspace, Some(next));
                assert!(app.workspace.project(target_project).is_some());
                let saved = muxel_store::load_workspace_from(&old_path).unwrap();
                assert!(
                    saved.instance(pane).is_none(),
                    "retry left a finalized pane in the old durable document"
                );
                assert!(!app.save_errors.contains_key(&SaveTarget::Workspace));
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn project_finalization_preserves_other_projects_in_a_shared_close_group() {
    with_app(|cx, window| {
        let first_project = project(cx, window);
        let (first, _, first_child) = terminal(cx, window, first_project);
        let second_project = project(cx, window);
        let (second, _, second_child) = terminal(cx, window, second_project);
        window
            .update(cx, |app, window, cx| {
                let group = app
                    .hold_closes(vec![(first, false), (second, false)], None, cx)
                    .unwrap();
                let deadline = app.closing_until(second).unwrap();
                app.finalize_project_closes(first_project, cx);
                assert!(app.workspace.instance(first).is_none());
                assert!(app.terminal_view(first).is_none());
                assert!(!app.is_closing(first));
                assert!(
                    app.workspace.instance(second).is_some(),
                    "project finalization closed another project's pane"
                );
                assert!(app.is_closing(second));
                assert_eq!(app.closing_until(second), Some(deadline));
                let remaining = app
                    .close_groups
                    .iter()
                    .find(|remaining| remaining.id == group)
                    .expect("other project keeps its close group");
                assert_eq!(remaining.members, vec![second]);
                assert!(Arc::ptr_eq(
                    app.terminal_view(second).unwrap().read(cx).session(),
                    &second_child.session
                ));
                assert!(!second_child.exited());
                assert!(app.try_persist());
                let saved = muxel_store::load_workspace_from(
                    &muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap(),
                )
                .unwrap();
                assert!(saved.instance(first).is_none());
                assert_eq!(
                    saved.project(second_project).unwrap().instances(),
                    vec![second]
                );
                assert!(
                    app.workspace
                        .project(second_project)
                        .unwrap()
                        .instances()
                        .is_empty()
                );
                app.undo_close(group, window, cx);
                assert_eq!(
                    app.workspace.project(second_project).unwrap().instances(),
                    vec![second]
                );
                assert!(!app.is_closing(second));
                assert!(Arc::ptr_eq(
                    app.terminal_view(second).unwrap().read(cx).session(),
                    &second_child.session
                ));
                assert!(!second_child.exited());
            })
            .unwrap();
        wait_for_exit(cx, &first_child);
    });
}

fn clean_worktree(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    pane: Uuid,
) -> (Uuid, PathBuf) {
    window
        .update(cx, |app, _, _| {
            let root = app.workspace.project(pid).unwrap().root_path.clone();
            git_fixture(&root, &["init", "--initial-branch=main"]);
            for (key, value) in [
                ("core.hooksPath", "NUL"),
                ("commit.gpgsign", "false"),
                ("core.autocrlf", "false"),
                ("user.name", "Muxel test"),
                ("user.email", "muxel-test@example.invalid"),
            ] {
                git_fixture(&root, &["config", "--local", key, value]);
            }
            git_fixture(&root, &["commit", "--allow-empty", "-m", "fixture"]);
            let path = git_fixture_path(
                muxel_store::data_dir()
                    .unwrap()
                    .join("review-r2-clean-worktree"),
            );
            git_fixture(
                &root,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "muxel/clean-close-fixture",
                    path.to_str().unwrap(),
                ],
            );
            let wid = Uuid::new_v4();
            app.workspace.add_worktree(Worktree {
                id: wid,
                project_id: pid,
                name: "clean close fixture".into(),
                path: path.clone(),
                branch: "muxel/clean-close-fixture".into(),
                color: 0,
                detached: false,
                base: None,
            });
            let instance = app.workspace.instance_mut(pane).unwrap();
            instance.worktree_id = Some(wid);
            instance.worktree_path = Some(path.clone());
            instance.worktree_branch = Some("muxel/clean-close-fixture".into());
            let work = super::integrations::unlanded_work(
                &root,
                &path,
                Some("muxel/clean-close-fixture"),
                None,
            );
            assert!(work.expect("fixture HEADs").is_none());
            (wid, path)
        })
        .unwrap()
}

fn review_legacy_close(dirty: bool, shared: bool) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (_, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, _, cx| {
                app.workspace.instance_mut(pane).unwrap().worktree_id = None;
                if dirty {
                    std::fs::write(path.join("draft.txt"), "keep legacy work").unwrap();
                }
                if shared {
                    let mut other = Instance::shell(pid);
                    other.worktree_path = Some(path.clone());
                    let other_id = other.id;
                    app.workspace.add_instance(other);
                    add_tab(
                        &mut app.workspace.project_mut(pid).unwrap().layout,
                        pane,
                        other_id,
                    );
                }
                app.close_instance_inner(pane, "close (legacy regression)", cx);
                assert!(path.is_dir(), "legacy close removed dirty or shared files");
                if dirty {
                    assert_eq!(
                        std::fs::read_to_string(path.join("draft.txt")).unwrap(),
                        "keep legacy work"
                    );
                }
            })
            .unwrap();
    });
}

#[test]
fn review_close_legacy_worktree_keeps_dirty_files() {
    review_legacy_close(true, false);
}

#[test]
fn review_close_legacy_worktree_keeps_a_live_panes_files() {
    review_legacy_close(false, true);
}

#[test]
fn working_clean_last_worktree_asks_and_keeps_undo_until_expiry() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, view, child) =
            title_terminal(cx, window, pid, "working worktree fixture", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, window, cx| {
                app.request_close_instance(pane, cx);
                assert!(
                    app.confirm.is_some(),
                    "Working agent in a clean worktree must ask"
                );
                assert!(!child.exited(), "close request killed the Working agent");
                assert!(app.workspace.instance(pane).is_some());
                assert!(!app.is_closing(pane));
                assert!(path.is_dir());
                app.run_confirm(window, cx);
                assert!(app.is_closing(pane));
                assert!(app.closing[&pane].forced);
                assert!(
                    !child.exited(),
                    "confirmed close must retain its Undo window"
                );
                assert!(path.is_dir());
                app.undo_latest_close(window, cx);
                assert!(!app.is_closing(pane));
                assert!(Arc::ptr_eq(
                    app.terminal_view(pane).unwrap().read(cx).session(),
                    &child.session
                ));
                assert!(!child.exited());
                assert!(path.is_dir());
                assert!(app.workspace.worktree(wid).is_some());
                app.request_close_instance(pane, cx);
                assert!(app.confirm.is_some());
                app.run_confirm(window, cx);
                assert!(app.is_closing(pane));
                assert!(path.is_dir());
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(
                    app.pending_worktree_dispose.is_empty(),
                    "fully landed worktree should not show a dispose question"
                );
                assert!(app.confirm.is_none());
                assert!(!app.is_closing(pane));
                assert!(app.close_groups.is_empty());
                assert!(app.workspace.instance(pane).is_none());
                assert!(app.terminal_view(pane).is_none());
                assert!(app.workspace.worktree(wid).is_none());
                assert!(
                    !path.exists(),
                    "clean worktree should be removed only at expiry"
                );
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn quiet_clean_last_worktree_counts_down_without_a_prompt() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, view, child) =
            title_terminal(cx, window, pid, "quiet worktree fixture", "Ready");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, _, cx| {
                app.request_close_instance(pane, cx);
                assert!(app.confirm.is_none());
                assert!(app.pending_worktree_dispose.is_empty());
                assert!(
                    app.is_closing(pane),
                    "quiet clean worktree close must remain recoverable"
                );
                assert!(!app.closing[&pane].forced);
                assert!(!child.exited());
                assert!(path.is_dir());
                assert!(app.workspace.worktree(wid).is_some());
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.workspace.instance(pane).is_none());
                assert!(app.workspace.worktree(wid).is_none());
                assert!(!path.exists());
                assert!(app.pending_worktree_dispose.is_empty());
                assert!(app.close_groups.is_empty());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn process_exiting_during_a_quiet_hold_finalizes_at_expiry() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, view, child) = title_terminal(cx, window, pid, "exiting held fixture", "Ready");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        window
            .update(cx, |app, _, cx| {
                app.request_close_instance(pane, cx);
                assert!(app.is_closing(pane));
                assert!(!app.closing[&pane].forced);
            })
            .unwrap();
        child.terminate(0);
        wait_for_view(cx, window, &view, TerminalView::exited);
        window
            .update(cx, |app, _, cx| {
                assert_eq!(view.read(cx).exit_code(), Some(0));
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(
                    app.workspace.instance(pane).is_none(),
                    "exited held pane must not become a started-working decision"
                );
                assert!(!app.is_closing(pane));
                assert!(app.terminal_view(pane).is_none());
                assert!(app.close_groups.is_empty());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn quit_queues_departure_even_when_workspace_persist_fails() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, child) = quiet_departure_terminal(cx, window, pid);
        let (release, waiting) = async_channel::bounded::<()>(1);
        let (queued, pending, failed, finalized) = window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                request_quiet_departure_close(app, pane, cx);
                let path = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
                app.close_tmux_kills
                    .push(cx.background_executor().spawn(async move {
                        let _ = waiting.recv().await;
                    }));
                app.quit_after_closes(cx);
                let queued = matches!(
                    app.close_departure,
                    Some(super::recoverable_close::CloseDeparture::Quit)
                );
                let pending = app.close_departure_task.is_some();
                let failed = app.save_errors.contains_key(&SaveTarget::Workspace);
                let finalized = app.workspace.instance(pane).is_none();
                // Clear both pieces before any assertion or channel release. Even
                // an expected-red unwind must never call application-global Quit.
                app.close_departure = None;
                app.close_departure_task = None;
                std::fs::remove_dir(&path).unwrap();
                app.try_persist();
                (queued, pending, failed, finalized)
            })
            .unwrap();
        release.try_send(()).unwrap();
        cx.run_until_parked();
        assert!(
            failed,
            "fixture did not force a real workspace save failure"
        );
        assert!(finalized);
        assert!(
            queued,
            "save failure silently vetoed Quit instead of queuing departure"
        );
        assert!(pending);
        wait_for_exit(cx, &child);
    });
}

#[test]
fn ordinary_workspace_switch_is_not_blocked_by_failed_persist() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        let (entered, next) = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                assert!(app.close_groups.is_empty());
                assert!(app.auto_name_save_due.is_none());
                let previous = app.current_workspace.unwrap();
                let next = Uuid::new_v4();
                app.workspaces.workspaces.extend([
                    WorkspaceMeta {
                        id: previous,
                        name: "previous".into(),
                    },
                    WorkspaceMeta {
                        id: next,
                        name: "target".into(),
                    },
                ]);
                let root = muxel_store::data_dir()
                    .unwrap()
                    .join("ordinary-switch-target");
                std::fs::create_dir_all(&root).unwrap();
                let mut target = Workspace::default();
                target.add_project(Project::new("target", root));
                muxel_store::save_workspace_to(
                    &muxel_store::workspace_doc_path(next).unwrap(),
                    &target,
                )
                .unwrap();
                assert!(app.try_persist());
                let path = muxel_store::workspace_doc_path(previous).unwrap();
                let backup = path.with_extension("ordinary-before-switch.json");
                std::fs::rename(&path, &backup).unwrap();
                std::fs::create_dir(&path).unwrap();
                app.enter_workspace(next, window, cx);
                let entered = app.current_workspace == Some(next);
                std::fs::remove_dir(&path).unwrap();
                std::fs::rename(&backup, &path).unwrap();
                (entered, next)
            })
            .unwrap();
        assert!(
            entered,
            "ordinary switch acquired a new save-success dependency"
        );
        window
            .read_with(cx, |app, _| {
                assert_eq!(app.current_workspace, Some(next));
                assert!(app.workspace.instance(pane).is_none());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn pending_dispose_merges_unrelated_close_requests_without_duplicates() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        let (first, _, first_child) = terminal(cx, window, pid);
        let (second, _, second_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        std::fs::write(path.join("draft.txt"), "keep this work\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app.request_recoverable_close(vec![pane, first], cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                assert_eq!(app.pending_worktree_dispose[0].wid, wid);
                assert_eq!(app.pending_worktree_dispose[0].close_rest, vec![first]);
                app.request_recoverable_close(vec![pane, second, first, second], cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                let pending = &app.pending_worktree_dispose[0];
                assert_eq!(pending.close_after, vec![pane]);
                assert_eq!(
                    pending.close_rest.len(),
                    2,
                    "pending dispose dropped or duplicated requested panes"
                );
                assert!(pending.close_rest.contains(&first));
                assert!(pending.close_rest.contains(&second));
                assert!(app.close_groups.is_empty());
                assert!(!child.exited());
                assert!(!first_child.exited());
                assert!(!second_child.exited());
            })
            .unwrap();
    });
}

fn new_worktree_member_survives_dispose_choice(choice: &str) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (captured, _, captured_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, captured);
        let draft = path.join("draft.txt");
        std::fs::write(&draft, "keep this work\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                // If an unfixed handler reaches git, keep every operation inside
                // this disposable fixture without user hooks, identity or signing.
                let root = &app.workspace.project(pid).unwrap().root_path;
                for (key, value) in [
                    ("core.hooksPath", "NUL"),
                    ("commit.gpgsign", "false"),
                    ("user.name", "Muxel test"),
                    ("user.email", "muxel-test@example.invalid"),
                ] {
                    git_fixture(root, &["config", "--local", key, value]);
                }
                app.request_close_instance(captured, cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                assert_eq!(app.pending_worktree_dispose[0].close_after, vec![captured]);
            })
            .unwrap();
        let (uncaptured, new_view, new_child) = terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                let instance = app.workspace.instance_mut(uncaptured).unwrap();
                instance.worktree_id = Some(wid);
                instance.worktree_path = Some(path.clone());
                instance.worktree_branch = Some("muxel/clean-close-fixture".into());
                match choice {
                    "discard" => app.dispose_worktree_discard(cx),
                    "keep" => app.dispose_worktree_keep(cx),
                    "commit" => app.dispose_worktree_commit(cx),
                    "merge" => app.dispose_worktree_merge(window, cx),
                    _ => panic!("unknown fixture dispose choice"),
                }
                assert!(
                    app.workspace.instance(uncaptured).is_some(),
                    "{choice} closed a pane outside the captured request"
                );
                assert!(Arc::ptr_eq(
                    app.terminal_view(uncaptured).unwrap().read(cx).session(),
                    &new_child.session
                ));
                assert_eq!(app.terminal_view(uncaptured), Some(&new_view));
                assert!(!new_child.exited());
                assert!(
                    path.is_dir(),
                    "{choice} removed a worktree with a new live pane"
                );
                assert_eq!(
                    std::fs::read_to_string(&draft).unwrap(),
                    "keep this work\n",
                    "{choice} changed uncaptured live work"
                );
                let worktree = app
                    .workspace
                    .worktree(wid)
                    .expect("new pane's worktree stays registered");
                assert!(
                    !worktree.detached,
                    "{choice} detached a worktree still used by the new pane"
                );
                assert!(!app.is_closing(uncaptured));
                if let Some(pending) = app.confirm.as_ref()
                    && let ConfirmAction::CloseBatch(ids) = &pending.action
                {
                    assert!(!ids.contains(&uncaptured));
                }
                assert!(
                    !captured_child.exited(),
                    "stale disposal should replan the captured close request"
                );
            })
            .unwrap();
    });
}

#[test]
fn discard_preserves_a_new_uncaptured_worktree_pane() {
    new_worktree_member_survives_dispose_choice("discard");
}

#[test]
fn keep_preserves_a_new_uncaptured_worktree_pane() {
    new_worktree_member_survives_dispose_choice("keep");
}

#[test]
fn commit_preserves_a_new_uncaptured_worktree_pane() {
    new_worktree_member_survives_dispose_choice("commit");
}

#[test]
fn merge_preserves_a_new_uncaptured_worktree_pane() {
    new_worktree_member_survives_dispose_choice("merge");
}

#[test]
fn workspace_departure_waits_for_local_tmux_close_tasks_before_draining_processes() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (held, held_child) = quiet_departure_terminal(cx, window, pid);
        let (survivor, _, survivor_child) = terminal(cx, window, pid);
        let (release, waiting) = async_channel::bounded::<()>(1);
        let next = Uuid::new_v4();
        let (previous, target_project) = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                let previous = app.current_workspace.unwrap();
                app.workspaces.workspaces.extend([
                    WorkspaceMeta {
                        id: previous,
                        name: "previous".into(),
                    },
                    WorkspaceMeta {
                        id: next,
                        name: "target".into(),
                    },
                ]);
                let root = muxel_store::data_dir().unwrap().join("departure-target");
                std::fs::create_dir_all(&root).unwrap();
                let mut target = Workspace::default();
                let target_project = target.add_project(Project::new("target", root));
                muxel_store::save_workspace_to(
                    &muxel_store::workspace_doc_path(next).unwrap(),
                    &target,
                )
                .unwrap();
                request_quiet_departure_close(app, held, cx);
                // Use the same real GPUI task collection as local tmux teardown,
                // with a controlled completion instead of launching tmux.
                app.close_tmux_kills
                    .push(cx.background_executor().spawn(async move {
                        waiting.recv().await.expect("release owned departure task");
                    }));
                app.enter_workspace(next, window, cx);
                assert_eq!(app.current_workspace, Some(previous));
                assert!(app.close_departure_task.is_some());
                assert!(matches!(
                    app.close_departure,
                    Some(super::recoverable_close::CloseDeparture::Workspace(id)) if id == next
                ));
                assert!(app.workspace.instance(held).is_none());
                assert!(app.workspace.instance(survivor).is_some());
                assert!(Arc::ptr_eq(
                    app.terminal_view(survivor).unwrap().read(cx).session(),
                    &survivor_child.session,
                ));
                assert!(
                    !survivor_child.exited(),
                    "departure drained the old process early"
                );
                let saved = muxel_store::load_workspace_from(
                    &muxel_store::workspace_doc_path(previous).unwrap(),
                )
                .unwrap();
                assert!(saved.instance(held).is_none());
                assert!(saved.instance(survivor).is_some());
                (previous, target_project)
            })
            .unwrap();
        // Allow several production departure polls while the task is blocked.
        for _ in 0..3 {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
        }
        window
            .read_with(cx, |app, _| {
                assert_eq!(app.current_workspace, Some(previous));
                assert!(app.close_departure_task.is_some());
                assert!(!app.close_tmux_kills.is_empty());
                assert!(app.workspace.instance(survivor).is_some());
                assert!(!survivor_child.exited());
            })
            .unwrap();
        release.try_send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
            let entered = window
                .read_with(cx, |app, _| app.current_workspace == Some(next))
                .unwrap();
            if entered {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "departure did not resume after teardown completed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        window
            .read_with(cx, |app, _| {
                assert!(app.close_departure_task.is_none());
                assert!(app.close_departure.is_none());
                assert!(app.close_tmux_kills.is_empty());
                assert!(app.workspace.project(target_project).is_some());
                assert!(app.workspace.instance(survivor).is_none());
                assert!(app.terminal_view(survivor).is_none());
            })
            .unwrap();
        wait_for_exit(cx, &held_child);
        wait_for_exit(cx, &survivor_child);
    });
}

#[test]
fn delayed_transcript_refuses_retired_epoch_and_replaced_session_without_changing_focus() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        let (other, other_view, other_child) = terminal(cx, window, pid);
        let (replacement_id, replacement_view, replacement_child) = terminal(cx, window, pid);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                let retired = app
                    .terminal_input_admission(pane, cx)
                    .expect("initial admission");
                let group = app.hold_closes(vec![(pane, false)], None, cx).unwrap();
                app.undo_close(group, window, cx);
                assert!(Arc::ptr_eq(
                    app.terminal_view(pane).unwrap().read(cx).session(),
                    &child.session,
                ));
                app.focus_instance(other, window, cx);
                assert!(other_view.read(cx).focus_handle(cx).is_focused(window));
                let original_rev = child.session.input_rev();
                let other_rev = other_child.session.input_rev();
                app.insert_transcript(Some(retired), "retired transcript", true, window, cx);
                assert_eq!(child.session.input_rev(), original_rev);
                assert_eq!(other_child.session.input_rev(), other_rev);
                assert_eq!(app.active_instance, Some(other));
                assert!(other_view.read(cx).focus_handle(cx).is_focused(window));
                let fresh = app
                    .terminal_input_admission(pane, cx)
                    .expect("fresh admission after Undo");
                app.insert_transcript(Some(fresh), "fresh transcript", true, window, cx);
                assert!(
                    child.session.input_rev() > original_rev,
                    "fresh production callback did not type"
                );
                // Its tab is behind the one you went on to, which stays in front.
                assert_eq!(app.active_instance, Some(other));
                assert!(other_view.read(cx).focus_handle(cx).is_focused(window));

                // Both sessions have epoch zero: an epoch-only comparison would
                // wrongly admit this callback into a replacement with the same iid.
                assert_eq!(other_child.session.input_epoch(), 0);
                assert_eq!(replacement_child.session.input_epoch(), 0);
                let replaced = app
                    .terminal_input_admission(other, cx)
                    .expect("pre-replacement admission");
                app.terminals.remove(&replacement_id);
                app.terminals.insert(other, replacement_view.clone());
                muxel_core::remove(
                    &mut app.workspace.project_mut(pid).unwrap().layout,
                    replacement_id,
                );
                app.workspace.remove_instance_meta(replacement_id);
                assert!(!Arc::ptr_eq(
                    app.terminal_view(other).unwrap().read(cx).session(),
                    &other_child.session,
                ));
                let current_rev = child.session.input_rev();
                let abandoned_rev = other_child.session.input_rev();
                let replacement_rev = replacement_child.session.input_rev();
                app.insert_transcript(Some(replaced), "wrong launch transcript", true, window, cx);
                assert_eq!(child.session.input_rev(), current_rev);
                assert_eq!(other_child.session.input_rev(), abandoned_rev);
                assert_eq!(replacement_child.session.input_rev(), replacement_rev);
                assert_eq!(app.active_instance, Some(other));
                assert!(other_view.read(cx).focus_handle(cx).is_focused(window));
                assert!(!child.exited());
                assert!(!other_child.exited());
                assert!(!replacement_child.exited());
            })
            .unwrap();
    });
}

/// The session of a [`tmux_terminal`] sends its close through the client-count probe. tmux
/// is absent on Windows hosts, so the probe ends quickly with an unknown count.
fn route_through_client_probe(app: &mut MuxelApp, iid: Uuid) {
    app.workspace.instance_mut(iid).unwrap().tmux_session =
        Some(format!("muxel_r3_probe_{}", Uuid::new_v4().simple()));
}

fn wait_for_close_checks(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if window
            .read_with(cx, |app, _| app.close_requests.is_empty())
            .unwrap()
        {
            return;
        }
        assert!(Instant::now() < deadline, "client probe reply never landed");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn probe_batch_still_decides_after_one_member_closes_another_way() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (probed, _, probed_child) = tmux_terminal(cx, window, pid);
        let (other, _, other_child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                route_through_client_probe(app, probed);
                app.request_recoverable_close(vec![probed, other], cx);
                assert_eq!(
                    app.close_requests.len(),
                    2,
                    "fixture must wait on its client probe"
                );
                assert!(app.confirm.is_none());
                // The batch's other member goes some other way mid-probe.
                app.close_instance_inner(other, "close (fixture)", cx);
                assert!(!app.close_requests.contains_key(&other));
            })
            .unwrap();
        wait_for_close_checks(cx, window);
        window
            .update(cx, |app, _, cx| {
                let pending = app
                    .confirm
                    .as_ref()
                    .expect("the remaining member was dropped with its batch");
                assert!(matches!(
                    &pending.action,
                    ConfirmAction::CloseBatch(ids) if ids.as_slice() == [probed]
                ));
                assert!(!app.is_closing(probed));
                assert!(!probed_child.exited());
                app.cancel_confirm(cx);
            })
            .unwrap();
        wait_for_exit(cx, &other_child);
    });
}

#[test]
fn workspace_switch_stops_once_for_an_unsaved_close_then_leaves() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, child) = quiet_departure_terminal(cx, window, pid);
        let (previous, next, old_path) = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                let previous = app.current_workspace.unwrap();
                let next = Uuid::new_v4();
                app.workspaces.workspaces.extend([
                    WorkspaceMeta {
                        id: previous,
                        name: "previous".into(),
                    },
                    WorkspaceMeta {
                        id: next,
                        name: "target".into(),
                    },
                ]);
                let root = muxel_store::data_dir()
                    .unwrap()
                    .join("unsaved-close-target");
                std::fs::create_dir_all(&root).unwrap();
                let mut target = Workspace::default();
                target.add_project(Project::new("target", root));
                muxel_store::save_workspace_to(
                    &muxel_store::workspace_doc_path(next).unwrap(),
                    &target,
                )
                .unwrap();
                request_quiet_departure_close(app, pane, cx);
                // Replace only this isolated fixture document with a directory,
                // so every later save fails whatever the account's privileges.
                let old_path = muxel_store::workspace_doc_path(previous).unwrap();
                std::fs::remove_file(&old_path).unwrap();
                std::fs::create_dir(&old_path).unwrap();
                app.enter_workspace(next, window, cx);
                assert_eq!(
                    app.current_workspace,
                    Some(previous),
                    "the first switch must stop for the unsaved close"
                );
                assert!(app.workspace.instance(pane).is_none());
                assert!(app.save_errors.contains_key(&SaveTarget::Workspace));
                assert!(app.notifications.iter().any(|notice| {
                    matches!(notice.kind, NotifKind::Error)
                        && notice.title == super::t("Closed terminals weren't saved").as_ref()
                }));
                (previous, next, old_path)
            })
            .unwrap();
        window
            .update(cx, |app, window, cx| {
                assert_eq!(app.current_workspace, Some(previous));
                app.enter_workspace(next, window, cx);
                assert_eq!(
                    app.current_workspace,
                    Some(next),
                    "a store that keeps failing must not trap the user"
                );
                assert!(!app.close_persist_pending);
                assert!(!app.close_flush_warned);
            })
            .unwrap();
        std::fs::remove_dir(&old_path).unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn a_new_check_beside_a_countdown_has_its_own_cancel() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (held, held_view, held_child) =
            title_terminal(cx, window, pid, "held fixture", "Ready");
        wait_for_view(cx, window, &held_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        let (probed, _, probed_child) = tmux_terminal(cx, window, pid);
        let group = window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                let group = app.hold_closes(vec![(held, false)], None, cx).unwrap();
                route_through_client_probe(app, probed);
                app.request_recoverable_close(vec![probed], cx);
                assert!(app.close_requests.contains_key(&probed));
                let latest = app.close_groups.last().unwrap();
                assert_eq!(latest.id, group);
                let (label, button) = app.close_chip_text(latest);
                let name = app.workspace.instance(held).unwrap().display_name();
                assert_eq!(
                    label.as_ref(),
                    super::tf("Closed {name}", &[("name", name)]),
                    "the countdown's label must not describe the other request"
                );
                assert!(
                    button.chars().any(|c| c.is_ascii_digit()),
                    "the button must stay this group's Undo countdown: {button}"
                );
                app.cancel_close_checks(cx);
                assert!(app.close_requests.is_empty());
                assert!(app.is_closing(held), "cancelling the check undid the hold");
                assert!(app.closing_until(held).is_some());
                group
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                assert!(app.confirm.is_none(), "a cancelled check still asked");
                assert!(!app.is_closing(probed));
                assert!(app.workspace.instance(probed).is_some());
                assert!(!probed_child.exited());
                app.undo_close(group, window, cx);
                assert!(!app.is_closing(held));
                assert!(Arc::ptr_eq(
                    app.terminal_view(held).unwrap().read(cx).session(),
                    &held_child.session
                ));
                assert!(!held_child.exited());
            })
            .unwrap();
    });
}

fn join_worktree(app: &mut MuxelApp, iid: Uuid, wid: Uuid, path: &Path) {
    let instance = app.workspace.instance_mut(iid).unwrap();
    instance.worktree_id = Some(wid);
    instance.worktree_path = Some(path.to_path_buf());
    instance.worktree_branch = Some("muxel/clean-close-fixture".into());
}

#[test]
fn pane_opened_during_a_worktree_question_gets_its_own_prompt_and_undo() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (captured, captured_view, captured_child) =
            title_terminal(cx, window, pid, "captured fixture", "Working");
        wait_for_view(cx, window, &captured_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, captured);
        let draft = path.join("draft.txt");
        std::fs::write(&draft, "keep this work\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.request_close_instance(captured, cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                assert_eq!(app.pending_worktree_dispose[0].close_after, vec![captured]);
            })
            .unwrap();
        let (fresh, fresh_view, fresh_child) =
            title_terminal(cx, window, pid, "fresh fixture", "Working");
        wait_for_view(cx, window, &fresh_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        window
            .update(cx, |app, window, cx| {
                join_worktree(app, fresh, wid, &path);
                app.request_close_instance(fresh, cx);
                let pending = &app.pending_worktree_dispose[0];
                assert_eq!(
                    pending.close_after,
                    vec![captured],
                    "a pane opened after the question joined its answer"
                );
                assert!(pending.close_rest.is_empty());
                let prompt = app
                    .confirm
                    .as_ref()
                    .expect("the new pane gets its own prompt");
                assert!(matches!(
                    &prompt.action,
                    ConfirmAction::CloseBatch(ids) if ids.as_slice() == [fresh]
                ));
                app.run_confirm(window, cx);
                assert!(app.is_closing(fresh));
                assert!(app.closing_until(fresh).is_some());
                assert!(!fresh_child.exited());

                // Answering the earlier question while the new pane counts down
                // asks again, now covering it.
                app.dispose_worktree_keep(cx);
                assert!(!app.workspace.worktree(wid).unwrap().detached);
                assert!(app.is_closing(fresh));
                assert!(!fresh_child.exited());
                assert!(!captured_child.exited());
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                let asked = &app.pending_worktree_dispose[0].close_after;
                assert!(asked.contains(&captured) && asked.contains(&fresh));

                app.dispose_worktree_keep(cx);
                assert!(
                    app.confirm.is_some(),
                    "captured busy pane still needs confirmation"
                );
                app.run_confirm(window, cx);
                assert!(app.is_closing(captured) && app.is_closing(fresh));
                assert!(!captured_child.exited() && !fresh_child.exited());
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.workspace.instance(captured).is_none());
                assert!(app.workspace.instance(fresh).is_none());
                assert!(app.pending_worktree_dispose.is_empty());
                assert!(app.workspace.worktree(wid).unwrap().detached);
                assert_eq!(std::fs::read_to_string(&draft).unwrap(), "keep this work\n");
            })
            .unwrap();
        wait_for_exit(cx, &captured_child);
        wait_for_exit(cx, &fresh_child);
    });
}

#[test]
fn a_member_closing_another_way_leaves_one_worktree_question() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (captured, _, captured_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, captured);
        let draft = path.join("draft.txt");
        std::fs::write(&draft, "keep this work\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.request_close_instance(captured, cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);

                // The question's only member goes another way, which orphans the
                // worktree while its question is still showing.
                app.close_instance_inner(captured, "close (fixture)", cx);
                assert!(app.workspace.instance(captured).is_none());
                assert_eq!(
                    app.pending_worktree_dispose.len(),
                    1,
                    "the orphaned worktree queued a second question"
                );
                assert!(path.is_dir());

                app.dispose_worktree_keep(cx);
                assert!(app.pending_worktree_dispose.is_empty());
                assert!(app.workspace.worktree(wid).unwrap().detached);
                assert_eq!(std::fs::read_to_string(&draft).unwrap(), "keep this work\n");
            })
            .unwrap();
        wait_for_exit(cx, &captured_child);
    });
}

#[test]
fn undo_during_a_worktree_question_keeps_the_pane_out_of_its_answer() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (held, _, held_child) = terminal(cx, window, pid);
        let (second, second_view, second_child) =
            title_terminal(cx, window, pid, "remaining fixture", "Working");
        wait_for_view(cx, window, &second_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, held);
        let draft = path.join("draft.txt");
        std::fs::write(&draft, "keep this work\n").unwrap();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                join_worktree(app, second, wid, &path);
                let group = app.hold_closes(vec![(held, false)], None, cx).unwrap();
                app.request_close_instance(second, cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                assert!(app.pending_worktree_dispose[0].close_after.contains(&held));
                app.undo_close(group, window, cx);
                assert!(!app.is_closing(held));
                assert_eq!(app.pending_worktree_dispose[0].close_after, vec![second]);

                app.dispose_worktree_discard(cx);
                assert!(
                    app.workspace.instance(held).is_some(),
                    "the answer closed a pane that Undo brought back"
                );
                assert!(Arc::ptr_eq(
                    app.terminal_view(held).unwrap().read(cx).session(),
                    &held_child.session
                ));
                assert!(!held_child.exited());
                assert!(path.is_dir(), "discard removed a worktree still in use");
                assert_eq!(std::fs::read_to_string(&draft).unwrap(), "keep this work\n");
                assert!(app.workspace.worktree(wid).is_some());
                let prompt = app
                    .confirm
                    .as_ref()
                    .expect("the remaining pane is asked about normally");
                assert!(matches!(
                    &prompt.action,
                    ConfirmAction::CloseBatch(ids) if ids.as_slice() == [second]
                ));
                assert!(!second_child.exited());
                app.cancel_confirm(cx);
            })
            .unwrap();
    });
}

#[test]
fn review_close_worktree_actions_wait_for_expiry_and_cancel_with_undo() {
    for choice in ["discard", "commit", "merge"] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, view, child) =
                title_terminal(cx, window, pid, "deferred file fixture", "Working");
            wait_for_view(cx, window, &view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            let (wid, path) = clean_worktree(cx, window, pid, pane);
            let draft = path.join("draft.txt");
            std::fs::write(&draft, "hold these files\n").unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.request_close_instance(pane, cx);
                    match choice {
                        "discard" => app.dispose_worktree_discard(cx),
                        "commit" => app.dispose_worktree_commit(cx),
                        "merge" => app.dispose_worktree_merge(window, cx),
                        _ => unreachable!(),
                    }
                    assert!(app.confirm.is_some());
                    assert!(!child.exited());
                    assert_eq!(
                        std::fs::read_to_string(&draft).unwrap(),
                        "hold these files\n"
                    );
                    // Cancel at the busy confirmation is also a cancellation of git.
                    if choice == "commit" {
                        app.cancel_confirm(cx);
                    } else {
                        app.run_confirm(window, cx);
                        assert!(app.is_closing(pane));
                        assert!(path.is_dir());
                        assert!(!child.exited());
                        app.undo_latest_close(window, cx);
                    }
                    assert!(app.deferred_worktree_dispose.is_empty());
                    assert!(app.workspace.instance(pane).is_some());
                    assert!(app.workspace.worktree(wid).is_some());
                    assert!(!app.workspace.worktree(wid).unwrap().detached);
                    assert!(!child.exited());
                    assert_eq!(
                        std::fs::read_to_string(&draft).unwrap(),
                        "hold these files\n"
                    );
                    assert!(
                        super::integrations::worktree_change_count(&path) > 0,
                        "git ran before Undo expired"
                    );
                })
                .unwrap();
        });
    }
}

#[test]
fn review_close_worktree_actions_execute_only_after_the_hold_finishes() {
    for choice in ["discard", "commit", "merge", "keep"] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, view, child) =
                title_terminal(cx, window, pid, "expiry file fixture", "Working");
            wait_for_view(cx, window, &view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            let (wid, path) = clean_worktree(cx, window, pid, pane);
            std::fs::write(path.join("draft.txt"), "saved after the hold\n").unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.request_close_instance(pane, cx);
                    match choice {
                        "discard" => app.dispose_worktree_discard(cx),
                        "commit" => app.dispose_worktree_commit(cx),
                        "merge" => app.dispose_worktree_merge(window, cx),
                        "keep" => app.dispose_worktree_keep(cx),
                        _ => unreachable!(),
                    }
                    app.run_confirm(window, cx);
                    assert!(app.is_closing(pane));
                    assert!(path.join("draft.txt").is_file());
                    assert!(!child.exited());
                    // **Resolve…** in the sidebar.
                    app.review_worktree(wid, cx);
                    assert!(app.pending_worktree_dispose.is_empty(), "it asks twice");
                    app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                    assert!(app.workspace.instance(pane).is_none());
                })
                .unwrap();
            cx.run_until_parked();
            window
                .read_with(cx, |app, _| {
                    let root = &app.workspace.project(pid).unwrap().root_path;
                    assert_eq!(path.is_dir(), choice == "keep");
                    assert_eq!(app.workspace.worktree(wid).is_some(), choice == "keep");
                    assert!(app.pending_worktree_dispose.is_empty());
                    if choice == "merge" {
                        assert_eq!(
                            std::fs::read_to_string(root.join("draft.txt")).unwrap(),
                            "saved after the hold\n"
                        );
                    } else if choice == "commit" {
                        let output = std::process::Command::new("git")
                            .current_dir(root)
                            .args(["show", "muxel/clean-close-fixture:draft.txt"])
                            .output()
                            .unwrap();
                        assert!(output.status.success());
                        assert_eq!(
                            String::from_utf8(output.stdout).unwrap(),
                            "saved after the hold\n"
                        );
                    }
                })
                .unwrap();
            wait_for_exit(cx, &child);
        });
    }
}

#[test]
fn review_close_uncaptured_member_invalidates_discard_even_if_it_exits_first() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, view, child) = title_terminal(cx, window, pid, "membership fixture", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        let draft = path.join("draft.txt");
        std::fs::write(&draft, "new member owns this work\n").unwrap();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.request_close_instance(pane, cx);
                app.dispose_worktree_discard(cx);
                app.run_confirm(window, cx);
                assert!(app.is_closing(pane));
            })
            .unwrap();
        let (fresh, _, fresh_child) = terminal(cx, window, pid);
        window
            .update(cx, |app, _, cx| {
                join_worktree(app, fresh, wid, &path);
                // The new member is already absent when the old countdown ends.
                app.close_instance_inner(fresh, "close (new member exited)", cx);
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(
                    path.is_dir(),
                    "stale Discard removed an uncaptured member's files"
                );
                assert_eq!(
                    std::fs::read_to_string(&draft).unwrap(),
                    "new member owns this work\n"
                );
                assert_eq!(
                    app.pending_worktree_dispose.len(),
                    1,
                    "new work needs a new file decision"
                );
            })
            .unwrap();
        wait_for_exit(cx, &child);
        wait_for_exit(cx, &fresh_child);
    });
}

#[test]
fn departure_keeps_deferred_worktrees_visible_without_running_answers() {
    // Every answer waits in the same map, so one covers the workspace switch.
    for (switch, choice) in [
        (false, "discard"),
        (false, "commit"),
        (false, "merge"),
        (false, "keep"),
        (true, "discard"),
    ] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, view, child) = title_terminal(cx, window, pid, "departure files", "Working");
            wait_for_view(cx, window, &view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            let (wid, path) = clean_worktree(cx, window, pid, pane);
            let draft = path.join("draft.txt");
            std::fs::write(&draft, "keep departure work\n").unwrap();
            let before = super::integrations::repo_head(&path).unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    let previous = app.current_workspace.unwrap();
                    let document = muxel_store::workspace_doc_path(previous).unwrap();
                    app.request_close_instance(pane, cx);
                    match choice {
                        "discard" => app.dispose_worktree_discard(cx),
                        "commit" => app.dispose_worktree_commit(cx),
                        "merge" => app.dispose_worktree_merge(window, cx),
                        "keep" => app.dispose_worktree_keep(cx),
                        _ => unreachable!(),
                    }
                    app.run_confirm(window, cx);
                    assert!(app.is_closing(pane));
                    assert!(!child.exited());
                    if switch {
                        let next = Uuid::new_v4();
                        app.workspaces.workspaces.extend([
                            WorkspaceMeta {
                                id: previous,
                                name: "previous".into(),
                            },
                            WorkspaceMeta {
                                id: next,
                                name: "next".into(),
                            },
                        ]);
                        app.enter_workspace(next, window, cx);
                        assert_eq!(app.current_workspace, Some(next));
                    } else {
                        // These are the quit hook's finalization/save calls,
                        // without invoking application-global Quit in a test.
                        app.finalize_all_closes(cx);
                        assert!(app.try_persist());
                    }
                    let saved = muxel_store::load_workspace_from(&document).unwrap();
                    assert!(saved.instance(pane).is_none());
                    let worktree = saved.worktree(wid).expect("departure keeps the registry");
                    assert!(
                        worktree.detached,
                        "{choice} left a hidden worktree after departure (switch={switch})"
                    );
                    assert!(app.deferred_worktree_dispose.is_empty());
                    assert_eq!(
                        std::fs::read_to_string(&draft).unwrap(),
                        "keep departure work\n"
                    );
                    assert_eq!(super::integrations::repo_head(&path).unwrap(), before);
                    assert!(super::integrations::worktree_change_count(&path) > 0);
                })
                .unwrap();
            wait_for_exit(cx, &child);
        });
    }
}

fn answer_worktree_question(
    app: &mut MuxelApp,
    choice: &str,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<MuxelApp>,
) {
    match choice {
        "discard" => app.dispose_worktree_discard(cx),
        "commit" => app.dispose_worktree_commit(cx),
        "merge" => app.dispose_worktree_merge(window, cx),
        _ => unreachable!(),
    }
}

/// Ryan's report: an idle shell and a busy agent share a dirty worktree, the
/// answer is given, and only the idle one closes. The answer must not survive
/// to act on what the agent writes afterwards.
#[test]
fn close_only_the_idle_ones_drops_the_answer_for_a_worktree_it_leaves_open() {
    for choice in ["discard", "commit", "merge"] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (quiet, quiet_view, quiet_child) =
                title_terminal(cx, window, pid, "quiet member", "Ready");
            let (busy, busy_view, busy_child) =
                title_terminal(cx, window, pid, "busy member", "Working");
            wait_for_view(cx, window, &quiet_view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Idle
            });
            wait_for_view(cx, window, &busy_view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            let (wid, path) = clean_worktree(cx, window, pid, busy);
            let draft = path.join("draft.txt");
            std::fs::write(&draft, "written before the answer\n").unwrap();
            let before = super::integrations::repo_head(&path).unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    join_worktree(app, quiet, wid, &path);
                    app.request_recoverable_close(vec![quiet, busy], cx);
                    assert_eq!(app.pending_worktree_dispose.len(), 1);
                    answer_worktree_question(app, choice, window, cx);
                    assert!(matches!(
                        app.confirm.as_ref().map(|pending| &pending.action),
                        Some(ConfirmAction::CloseBatch(_))
                    ));
                    app.run_close_alternative(cx);
                    assert!(app.is_closing(quiet));
                    assert!(!app.is_closing(busy));
                    app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                    assert!(app.workspace.instance(quiet).is_none());
                    assert!(path.is_dir());
                    // The agent carries on, then exits or is closed much later.
                    std::fs::write(&draft, "written after the answer\n").unwrap();
                    app.close_instance_inner(busy, "close (much later)", cx);
                    assert!(path.is_dir(), "{choice} ran without asking");
                    assert_eq!(
                        std::fs::read_to_string(&draft).unwrap(),
                        "written after the answer\n"
                    );
                    assert_eq!(
                        super::integrations::repo_head(&path).unwrap(),
                        before,
                        "{choice} committed later work without asking"
                    );
                    assert_eq!(
                        app.pending_worktree_dispose.len(),
                        1,
                        "later work needs a new file decision"
                    );
                    assert!(app.deferred_worktree_dispose.is_empty());
                })
                .unwrap();
            wait_for_exit(cx, &quiet_child);
            wait_for_exit(cx, &busy_child);
        });
    }
}

#[test]
fn close_only_the_idle_ones_runs_the_answer_when_it_takes_the_whole_worktree() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (quiet, quiet_view, quiet_child) =
            title_terminal(cx, window, pid, "quiet member", "Ready");
        let (busy, busy_view, busy_child) =
            title_terminal(cx, window, pid, "busy outsider", "Working");
        wait_for_view(cx, window, &quiet_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        wait_for_view(cx, window, &busy_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, quiet);
        std::fs::write(path.join("draft.txt"), "discard this\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.request_recoverable_close(vec![quiet, busy], cx);
                app.dispose_worktree_discard(cx);
                app.run_close_alternative(cx);
                assert!(app.is_closing(quiet));
                assert!(!app.is_closing(busy));
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
            })
            .unwrap();
        // The busy outsider's folder is checked off the UI thread.
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(!path.exists(), "the answer covered every member");
                assert!(app.workspace.worktree(wid).is_none());
                assert!(app.workspace.instance(busy).is_some());
            })
            .unwrap();
        wait_for_exit(cx, &quiet_child);
        drop(busy_child);
    });
}

/// Every way a close can end before it is accepted. None may leave the answer
/// able to run later, or to skip the question at the next close.
#[test]
fn an_answer_never_outlives_the_close_that_asked_for_it() {
    for ending in ["prompt replaced", "new close", "pane exits"] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, view, child) = title_terminal(cx, window, pid, "agent", "Working");
            wait_for_view(cx, window, &view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            let (_, path) = clean_worktree(cx, window, pid, pane);
            std::fs::write(path.join("draft.txt"), "still wanted\n").unwrap();
            window
                .update(cx, |app, _, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.request_close_instance(pane, cx);
                    app.dispose_worktree_discard(cx);
                    assert!(app.confirm.is_some(), "busy close asks before holding");
                    match ending {
                        "prompt replaced" => {
                            app.request_confirm(
                                "Other",
                                "Another prompt took over.",
                                "OK",
                                ConfirmAction::DeleteSnippet(Uuid::nil()),
                                cx,
                            );
                            app.cancel_confirm(cx);
                            assert!(
                                app.deferred_worktree_dispose.is_empty(),
                                "{ending}: the answer stayed armed"
                            );
                            app.request_close_instance(pane, cx);
                            assert_eq!(
                                app.pending_worktree_dispose.len(),
                                1,
                                "{ending}: the next close reused the old answer"
                            );
                        }
                        "new close" => {
                            app.request_close_instance(pane, cx);
                            assert_eq!(
                                app.pending_worktree_dispose.len(),
                                1,
                                "{ending}: a new close reused the old answer"
                            );
                            assert!(app.deferred_worktree_dispose.is_empty());
                        }
                        "pane exits" => {
                            // Close-on-exit, while "Close terminals?" still waits.
                            app.close_instance_inner(pane, "close (exited)", cx);
                            assert_eq!(
                                app.pending_worktree_dispose.len(),
                                1,
                                "{ending}: the answer ran before the close was accepted"
                            );
                        }
                        _ => unreachable!(),
                    }
                    assert!(path.is_dir(), "{ending}: Discard ran without a close");
                    assert_eq!(
                        std::fs::read_to_string(path.join("draft.txt")).unwrap(),
                        "still wanted\n"
                    );
                })
                .unwrap();
            drop(child);
        });
    }
}

/// Ryan's report: the "pane exits" ending with a sibling still open. The busy
/// agent exits while "Close terminals?" waits, so Close only the idle ones then
/// takes every pane still open. The answer was never accepted for the agent's
/// later work and must not run over it. A peer closing the agent through the
/// shared layout removes it without a local close, and must end it the same way.
#[test]
fn an_answer_never_outlives_a_pane_that_exits_before_acceptance() {
    for (departure, choice) in [
        ("exits", "discard"),
        ("exits", "commit"),
        ("exits", "merge"),
        ("peer closes it", "discard"),
    ] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (quiet, quiet_view, quiet_child) =
                title_terminal(cx, window, pid, "quiet member", "Ready");
            let (busy, busy_view, busy_child) =
                title_terminal(cx, window, pid, "busy member", "Working");
            wait_for_view(cx, window, &quiet_view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Idle
            });
            wait_for_view(cx, window, &busy_view, |view| {
                view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                    && view.status() == AgentStatus::Working
            });
            let (wid, path) = clean_worktree(cx, window, pid, busy);
            let draft = path.join("draft.txt");
            std::fs::write(&draft, "written before the answer\n").unwrap();
            let before = super::integrations::repo_head(&path).unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    join_worktree(app, quiet, wid, &path);
                    app.request_recoverable_close(vec![quiet, busy], cx);
                    assert_eq!(app.pending_worktree_dispose.len(), 1);
                    answer_worktree_question(app, choice, window, cx);
                    assert!(matches!(
                        app.confirm.as_ref().map(|pending| &pending.action),
                        Some(ConfirmAction::CloseBatch(_))
                    ));
                    // The agent finishes its work and leaves while the prompt
                    // still waits.
                    std::fs::write(&draft, "written after the answer\n").unwrap();
                    match departure {
                        // Close-on-exit.
                        "exits" => app.close_instance_inner(busy, "close (exited)", cx),
                        _ => {
                            let project = app.workspace.project(pid).unwrap();
                            let mut peer = muxel_core::RemoteLayout::capture(
                                project,
                                &app.workspace,
                                project.layout_updated_at.unwrap_or(0) + 1,
                            );
                            peer.instances.retain(|instance| instance.id != busy);
                            assert!(muxel_core::remove(&mut peer.layout, busy));
                            app.adopt_peer_layout(pid, peer, window, cx);
                            assert!(app.workspace.instance(busy).is_none());
                        }
                    }
                    app.run_close_alternative(cx);
                    assert!(app.is_closing(quiet));
                    app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                    assert!(app.workspace.instance(quiet).is_none());
                    assert!(
                        path.is_dir(),
                        "{departure}: {choice} ran over the departed pane's work"
                    );
                    assert_eq!(
                        std::fs::read_to_string(&draft).unwrap(),
                        "written after the answer\n"
                    );
                    assert_eq!(
                        super::integrations::repo_head(&path).unwrap(),
                        before,
                        "{departure}: {choice} committed the departed pane's work"
                    );
                    assert_eq!(
                        app.pending_worktree_dispose.len(),
                        1,
                        "{departure}: the departed pane's work needs a new decision"
                    );
                })
                .unwrap();
            wait_for_exit(cx, &quiet_child);
            wait_for_exit(cx, &busy_child);
        });
    }
}

#[test]
fn cancelling_a_close_check_drops_the_answer_waiting_on_it() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (_, path) = clean_worktree(cx, window, pid, pane);
        std::fs::write(path.join("draft.txt"), "still wanted\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                tmux_pane_fixture(app, pane);
                app.request_close_instance(pane, cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                app.dispose_worktree_discard(cx);
                assert!(!app.close_requests.is_empty(), "the check is running");
                app.cancel_close_checks(cx);
                assert!(
                    app.deferred_worktree_dispose.is_empty(),
                    "Cancel left the answer armed"
                );
            })
            .unwrap();
    });
}

/// A pane that goes back to its tmux session, and has no terminal yet.
fn tmux_pane_fixture(app: &mut MuxelApp, pane: Uuid) -> muxel_core::tmux::SessionTarget {
    app.terminals.remove(&pane);
    record_session(app, pane)
}

fn record_session(app: &mut MuxelApp, pane: Uuid) -> muxel_core::tmux::SessionTarget {
    let socket = muxel_core::tmux::Socket::Named(format!("muxel-close-test-{}", Uuid::new_v4()));
    let name = format!("muxel-close-fixture-{pane}");
    let instance = app.workspace.instance_mut(pane).unwrap();
    instance.tmux_session = Some(name.clone());
    instance.tmux_socket = Some(socket.clone());
    muxel_core::tmux::SessionTarget::new(name, Some(socket))
}

/// Another computer can run the pane in tmux, in a session of the same name. That can be on
/// a host, or here: then it's this computer that the other one is connected to.
#[test]
fn closing_a_terminal_that_runs_without_tmux_leaves_that_session_alone() {
    let cases = [true, false].map(|on_host| [true, false].map(|in_tmux| (on_host, in_tmux)));
    for ((on_host, in_tmux), own_window) in cases
        .into_iter()
        .flatten()
        .flat_map(|case| [(case, true), (case, false)])
    {
        let case = format!("on a host: {on_host}, in tmux: {in_tmux}, own window: {own_window}");
        with_app(|cx, window| {
            let pid = project(cx, window);
            let start = if in_tmux { tmux_terminal } else { terminal };
            let (pane, _, _child) = start(cx, window, pid);
            let (_, path) = clean_worktree(cx, window, pid, pane);
            window
                .update(cx, |app, _, cx| {
                    if on_host {
                        let host = muxel_core::RemoteHost::new("fixture", "unused.invalid");
                        app.workspace.project_mut(pid).unwrap().remote =
                            Some(muxel_core::RemoteRef {
                                host_id: host.id,
                                remote_root: "/srv/app".into(),
                            });
                        app.remotes.push(host);
                    }
                    record_session(app, pane);

                    // Close asks about a session only if it ends one, and so does Quit.
                    let facts = app.close_facts(pane, cx);
                    let asks = (facts.another_tmux_client, facts.session_may_outlive);
                    assert_eq!(asks, (in_tmux, in_tmux), "{case}");
                    let ends = app.sessions_quit_ends(cx).len();
                    assert_eq!(ends, usize::from(in_tmux), "{case}");
                })
                .unwrap();
            let popup = own_window.then(|| pop_out(cx, window, pane));
            window
                .update(cx, |app, _, cx| {
                    if let Some(own) = popup {
                        app.close_popout(own.window_id(), cx);
                    } else {
                        app.close_instance_inner(pane, "close (without tmux)", cx);
                    }
                    assert!(app.workspace.instance(pane).is_none(), "{case}");
                    let ends = &app.workspace.project(pid).unwrap().closed_sessions;
                    assert_eq!(ends.len(), usize::from(in_tmux), "{case}");
                    // An agent can be at work in there.
                    assert!(path.is_dir(), "{case}");
                    // In another workspace the kill stops before it connects to the host.
                    app.current_workspace = None;
                })
                .unwrap();
        });
    }
}

/// Another computer runs the pane in tmux here, and this one runs it without. Its agent works
/// on in the folder after Discard. Then the kill of any other pane in the project finishes.
#[test]
fn a_discard_leaves_the_worktree_of_a_session_that_goes_on() {
    for own_window in [true, false] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, _, _child) = terminal(cx, window, pid);
            let (other, _, _other_child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, pane);
            let draft = path.join("draft.txt");
            std::fs::write(&draft, "draft\n").unwrap();
            window
                .update(cx, |app, _, _| {
                    app._status_timer = gpui::Task::ready(());
                    app.settings.confirm_close_terminal = false;
                    record_session(app, pane);
                })
                .unwrap();
            if own_window {
                pop_out(cx, window, pane);
            }
            window
                .update(cx, |app, _, cx| {
                    app.request_close_instance(pane, cx);
                    app.dispose_worktree_discard(cx);
                    assert!(app.is_closing(pane));
                    app.close_instance_inner(pane, "close (countdown)", cx);
                    assert!(app.workspace.instance(pane).is_none());
                    let later = path.join("later.txt");
                    std::fs::write(&later, "written after that\n").unwrap();

                    let session = tmux_pane_fixture(app, other);
                    app.close_instance_inner(other, "close (other pane)", cx);
                    let nothing = muxel_core::WorktreeCleanup::None;
                    confirm_local_kill(app, pid, other, &session, nothing, cx);
                    assert!(draft.is_file() && later.is_file(), "Discard removed them");
                    assert!(app.workspace.worktree(wid).unwrap().detached);
                })
                .unwrap();
        });
    }
}

/// Run every local tmux close job to completion.
fn wait_for_kill_jobs(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        let done = window
            .update(cx, |app, _, _| {
                app.close_tmux_kills.iter().all(gpui::Task::is_ready)
            })
            .unwrap();
        if done {
            return;
        }
        assert!(Instant::now() < deadline, "a tmux close job never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What a kill's confirmation does in `start_local_close`.
fn confirm_local_kill(
    app: &mut MuxelApp,
    pid: Uuid,
    pane: Uuid,
    target: &muxel_core::tmux::SessionTarget,
    cleanup: muxel_core::WorktreeCleanup,
    cx: &mut gpui::Context<MuxelApp>,
) {
    app.local_closes_inflight.remove(&pane);
    app.finish_closed_session(pid, pane, target, cx);
    app.cleanup_closed_worktree(pid, cleanup, cx);
}

/// Ryan's report: an agent and a shell closed together. The first confirmation
/// sees the other's pending kill. It must wait for it, not keep the worktree.
#[test]
fn a_worktree_waits_for_its_last_kill_and_is_then_removed() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (agent, _, _agent_child) = terminal(cx, window, pid);
        let (shell, _, _shell_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, agent);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                join_worktree(app, shell, wid, &path);
                let agent_target = tmux_pane_fixture(app, agent);
                let shell_target = tmux_pane_fixture(app, shell);
                app.close_instance_inner(agent, "close (agent)", cx);
                app.close_instance_inner(shell, "close (shell)", cx);
                app.notifications.clear();
                let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
                confirm_local_kill(app, pid, agent, &agent_target, cleanup.clone(), cx);
                assert!(
                    !app.workspace.worktree(wid).unwrap().detached,
                    "the first confirmation kept a worktree still being closed"
                );
                assert!(
                    app.notifications.is_empty(),
                    "a normal close showed an error"
                );
                assert!(path.is_dir(), "files went before the last kill confirmed");
                confirm_local_kill(app, pid, shell, &shell_target, cleanup, cx);
                assert!(!path.exists(), "a clean worktree was never removed");
                assert!(app.workspace.worktree(wid).is_none());
            })
            .unwrap();
    });
}

#[test]
fn a_kill_for_another_pane_does_not_hold_this_worktree() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (member, _, _member_child) = terminal(cx, window, pid);
        let (outsider, _, _outsider_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, member);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                let member_target = tmux_pane_fixture(app, member);
                tmux_pane_fixture(app, outsider);
                app.close_instance_inner(outsider, "close (outsider)", cx);
                app.close_instance_inner(member, "close (member)", cx);
                app.notifications.clear();
                let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
                confirm_local_kill(app, pid, member, &member_target, cleanup, cx);
                assert!(
                    !path.exists(),
                    "another pane's kill kept this clean worktree"
                );
                assert!(app.notifications.is_empty(), "a false error was shown");
            })
            .unwrap();
    });
}

/// Ryan's report: Discard worktree dropped the record before closing its panes,
/// so their pending kills could be in any worktree.
#[test]
fn a_discarded_worktrees_kill_does_not_hold_another_worktree() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (discarded, _, _discarded_child) = terminal(cx, window, pid);
        let (other, _, _other_child) = terminal(cx, window, pid);
        let (other_wid, other_path) = clean_worktree(cx, window, pid, other);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                let root = app.workspace.project(pid).unwrap().root_path.clone();
                let path = git_fixture_path(
                    muxel_store::data_dir()
                        .unwrap()
                        .join("review-r3-discarded-worktree"),
                );
                let branch = "muxel/discarded-fixture";
                git_fixture(
                    &root,
                    &["worktree", "add", "-b", branch, path.to_str().unwrap()],
                );
                let wid = Uuid::new_v4();
                app.workspace.add_worktree(Worktree {
                    id: wid,
                    project_id: pid,
                    name: "discarded fixture".into(),
                    path: path.clone(),
                    branch: branch.into(),
                    color: 1,
                    detached: false,
                    base: None,
                });
                let instance = app.workspace.instance_mut(discarded).unwrap();
                instance.worktree_id = Some(wid);
                instance.worktree_path = Some(path);
                instance.worktree_branch = Some(branch.into());
                tmux_pane_fixture(app, discarded);
                let other_target = tmux_pane_fixture(app, other);
                // Its kill stays pending while the other worktree's confirms.
                app.discard_worktree(wid, cx);
                app.close_instance_inner(other, "close (other worktree)", cx);
                app.notifications.clear();
                confirm_local_kill(
                    app,
                    pid,
                    other,
                    &other_target,
                    muxel_core::WorktreeCleanup::Registered(other_wid),
                    cx,
                );
                assert!(
                    app.notifications.is_empty(),
                    "the discarded worktree's kill showed a false notice here"
                );
                assert!(
                    !other_path.exists(),
                    "the discarded worktree's kill kept this clean worktree"
                );
            })
            .unwrap();
    });
}

#[test]
fn a_pending_kill_for_another_pane_does_not_hold_a_file_answer() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (member, _, member_child) = terminal(cx, window, pid);
        let (outsider, _, _outsider_child) = terminal(cx, window, pid);
        let (_, path) = clean_worktree(cx, window, pid, member);
        std::fs::write(path.join("draft.txt"), "discard this\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                tmux_pane_fixture(app, outsider);
                app.close_instance_inner(outsider, "close (outsider)", cx);
                app.settings.confirm_close_terminal = false;
                app.request_close_instance(member, cx);
                app.dispose_worktree_discard(cx);
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(
            !path.exists(),
            "another pane's kill held this worktree's answer"
        );
        wait_for_exit(cx, &member_child);
    });
}

#[test]
fn a_kill_that_cannot_confirm_keeps_its_worktree_listed() {
    for outcome in ["failed", "preserved", "superseded"] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, _, _child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, pane);
            window
                .update(cx, |app, _, cx| {
                    app._status_timer = gpui::Task::ready(());
                    let target = tmux_pane_fixture(app, pane);
                    app.close_instance_inner(pane, "close (cannot confirm)", cx);
                    assert!(!app.workspace.worktree(wid).unwrap().detached);
                    app.local_closes_inflight.remove(&pane);
                    let result = match outcome {
                        "failed" => Err(anyhow::anyhow!("no answer from tmux")),
                        "superseded" => Ok(None),
                        _ => Ok(Some((
                            target,
                            super::integrations::LocalTmuxClose::Preserved,
                        ))),
                    };
                    app.finish_local_close(
                        pid,
                        pane,
                        muxel_core::WorktreeCleanup::Registered(wid),
                        result,
                        cx,
                    );
                    assert!(path.is_dir());
                    assert!(
                        app.workspace.worktree(wid).unwrap().detached,
                        "{outcome}: nothing in the sidebar could reach this worktree"
                    );
                })
                .unwrap();
        });
    }
}

/// A kill fails while a sibling keeps the worktree in use. The sibling's later
/// kill confirms while activation's retry of the first is still running, so it
/// leaves the worktree to that retry. However the retry ends, the worktree must
/// not stay attached with no panes, where the sidebar can't reach it.
#[test]
fn a_retried_kill_settles_the_worktree_its_sibling_left_to_it() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (first, _, _first_child) = terminal(cx, window, pid);
        let (sibling, _, _sibling_child) = terminal(cx, window, pid);
        let (wid, _) = clean_worktree(cx, window, pid, first);
        let sibling_target = window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                let path = app.workspace.worktree(wid).unwrap().path.clone();
                join_worktree(app, sibling, wid, &path);
                tmux_pane_fixture(app, first);
                let sibling_target = tmux_pane_fixture(app, sibling);
                app.close_instance_inner(first, "close (first)", cx);
                app.local_closes_inflight.remove(&first);
                app.finish_local_close(
                    pid,
                    first,
                    muxel_core::WorktreeCleanup::Registered(wid),
                    Err(anyhow::anyhow!("no answer from tmux")),
                    cx,
                );
                assert!(!app.workspace.worktree(wid).unwrap().detached);
                app.close_instance_inner(sibling, "close (sibling)", cx);
                app.local_closes_inflight.remove(&sibling);
                sibling_target
            })
            .unwrap();
        // Let both first attempts finish first. One still running when the
        // retry restamps its token would finish the close in the retry's place.
        wait_for_kill_jobs(cx, window);
        window
            .update(cx, |app, _, cx| {
                app.retry_local_closes(pid, cx);
                assert!(app.local_closes_inflight.contains_key(&first));
                confirm_local_kill(
                    app,
                    pid,
                    sibling,
                    &sibling_target,
                    muxel_core::WorktreeCleanup::Registered(wid),
                    cx,
                );
                assert!(
                    !app.workspace.worktree(wid).unwrap().detached,
                    "the sibling waits for the retry still running"
                );
            })
            .unwrap();
        // The retry really runs. Without tmux it fails; with it, the fixture's
        // server doesn't exist and the session confirms gone.
        wait_for_kill_jobs(cx, window);
        window
            .update(cx, |app, _, _| {
                assert!(!app.local_closes_inflight.contains_key(&first));
                assert!(
                    app.workspace.worktree(wid).is_none_or(|w| w.detached),
                    "the worktree was left attached with no panes"
                );
            })
            .unwrap();
    });
}

/// Legacy panes name a directory, not a worktree record, and one can share its
/// path with a registered worktree. A retry must treat a legacy pane's kill as
/// its first attempt did, and leave that worktree to the legacy pane still in it.
#[test]
fn a_retried_legacy_kill_leaves_a_worktree_another_legacy_pane_uses() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (closed, _, _closed_child) = terminal(cx, window, pid);
        let (open, _, _open_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, closed);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                for iid in [closed, open] {
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.worktree_id = None;
                    instance.worktree_path = Some(path.clone());
                }
                tmux_pane_fixture(app, closed);
                tmux_pane_fixture(app, open);
                app.close_instance_inner(closed, "close (legacy)", cx);
                app.local_closes_inflight.remove(&closed);
                app.finish_local_close(
                    pid,
                    closed,
                    muxel_core::WorktreeCleanup::Legacy(path.clone()),
                    Err(anyhow::anyhow!("no answer from tmux")),
                    cx,
                );
            })
            .unwrap();
        wait_for_kill_jobs(cx, window);
        window
            .update(cx, |app, _, cx| app.retry_local_closes(pid, cx))
            .unwrap();
        wait_for_kill_jobs(cx, window);
        window
            .update(cx, |app, _, _| {
                assert!(app.workspace.instance(open).is_some());
                assert!(path.is_dir(), "the retry removed a directory still in use");
                let worktree = app.workspace.worktree(wid).expect("the record stays");
                assert!(
                    !worktree.detached,
                    "the retry settled the worktree as if the closed pane were registered"
                );
            })
            .unwrap();
    });
}

/// Ryan's report: a failed kill shows the worktree as kept. Activation's retry
/// confirming that kill much later must not run the answer over it. A kill whose
/// ledger couldn't be saved never starts, and keeps the worktree the same way.
#[test]
fn a_failed_kill_keeps_its_worktree_through_a_later_retry() {
    for (failure, choice) in [
        ("kill fails", "discard"),
        ("kill fails", "merge"),
        ("ledger save fails", "discard"),
    ] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (pane, _, _child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, pane);
            let draft = path.join("draft.txt");
            std::fs::write(&draft, "written before the close\n").unwrap();
            let before = super::integrations::repo_head(&path).unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.settings.confirm_close_terminal = false;
                    app.request_close_instance(pane, cx);
                    answer_worktree_question(app, choice, window, cx);
                    assert!(app.is_closing(pane), "the close was accepted");
                    // The countdown's own close, under tmux.
                    let target = tmux_pane_fixture(app, pane);
                    if failure == "kill fails" {
                        app.close_instance_inner(pane, "close (countdown)", cx);
                        app.local_closes_inflight.remove(&pane);
                        app.finish_local_close(
                            pid,
                            pane,
                            muxel_core::WorktreeCleanup::Registered(wid),
                            Err(anyhow::anyhow!("no answer from tmux")),
                            cx,
                        );
                    } else {
                        // Replace only this isolated fixture document with a
                        // directory, so the ledger save fails.
                        let document =
                            muxel_store::workspace_doc_path(app.current_workspace.unwrap())
                                .unwrap();
                        let _ = std::fs::remove_file(&document);
                        std::fs::create_dir(&document).unwrap();
                        app.close_instance_inner(pane, "close (countdown)", cx);
                        assert!(!app.local_closes_inflight.contains_key(&pane));
                        std::fs::remove_dir(&document).unwrap();
                    }
                    assert!(app.workspace.worktree(wid).unwrap().detached);
                    // Edited outside muxel while it looked kept.
                    std::fs::write(&draft, "edited while it looked kept\n").unwrap();
                    confirm_local_kill(
                        app,
                        pid,
                        pane,
                        &target,
                        muxel_core::WorktreeCleanup::None,
                        cx,
                    );
                    assert!(
                        path.is_dir(),
                        "{failure}: {choice} ran on a worktree shown as kept"
                    );
                    assert_eq!(
                        std::fs::read_to_string(&draft).unwrap(),
                        "edited while it looked kept\n"
                    );
                    assert_eq!(super::integrations::repo_head(&path).unwrap(), before);
                    assert!(app.workspace.worktree(wid).unwrap().detached);
                })
                .unwrap();
        });
    }
}

/// tmux doesn't answer when the pane that ran in worktree `wid` is to be ended.
fn fail_local_kill(
    app: &mut MuxelApp,
    pid: Uuid,
    pane: Uuid,
    wid: Uuid,
    cx: &mut gpui::Context<MuxelApp>,
) {
    app.local_closes_inflight.remove(&pane);
    let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
    let error = Err(anyhow::anyhow!("no answer from tmux"));
    app.finish_local_close(pid, pane, cleanup, error, cx);
}

/// A phone or another computer closes `pane`, which is still in the shared layout during Undo.
/// Returns the layout it sent. The worktree is still in there, as on a phone.
fn close_on_a_peer(
    app: &mut MuxelApp,
    pid: Uuid,
    pane: Uuid,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<MuxelApp>,
) -> muxel_core::RemoteLayout {
    let project = app.workspace.project(pid).unwrap();
    let later = project.layout_updated_at.unwrap_or(0) + 1;
    let mut peer = app.sync_capture(pid, later).unwrap();
    peer.instances.retain(|instance| instance.id != pane);
    assert!(muxel_core::remove(&mut peer.layout, pane));
    app.adopt_peer_layout(pid, peer.clone(), window, cx);
    assert!(app.workspace.instance(pane).is_none());
    peer
}

#[test]
fn an_old_discard_ends_when_a_peer_closes_the_pane() {
    an_old_discard_removes_nothing(true);
}

#[test]
fn an_old_discard_ends_when_another_pane_still_shows_the_session() {
    an_old_discard_removes_nothing(false);
}

/// Discard was chosen as a pane closed, but that close ended another way. The worktree was
/// kept, and chosen to be. Then the kill of any other pane in the project removed it with the
/// files in it.
fn an_old_discard_removes_nothing(on_a_peer: bool) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (twin, _, _twin_child) = terminal(cx, window, pid);
        let (other, _, _other_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        let draft = path.join("draft.txt");
        std::fs::write(&draft, "written before the answer\n").unwrap();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                app.request_close_instance(pane, cx);
                app.dispose_worktree_discard(cx);
                assert!(app.is_closing(pane));
                app.notifications.clear();
                if on_a_peer {
                    close_on_a_peer(app, pid, pane, window, cx);
                } else {
                    let session = tmux_pane_fixture(app, pane);
                    let twin = app.workspace.instance_mut(twin).unwrap();
                    twin.tmux_session = Some(session.name);
                    twin.tmux_socket = session.socket;
                    app.close_instance_inner(pane, "close (countdown)", cx);
                }
                let told = app.notifications.len();
                let listed = app.workspace.worktree(wid).unwrap().detached;
                // **Resolve…** in the sidebar.
                app.review_worktree(wid, cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                app.dispose_worktree_keep(cx);
                std::fs::write(&draft, "written after Keep\n").unwrap();

                let session = tmux_pane_fixture(app, other);
                app.close_instance_inner(other, "close (other pane)", cx);
                let nothing = muxel_core::WorktreeCleanup::None;
                confirm_local_kill(app, pid, other, &session, nothing, cx);
                assert!(draft.is_file(), "the old Discard removed the files");
                assert!(app.workspace.worktree(wid).is_some());
                assert_eq!((told, listed), (1, true));
            })
            .unwrap();
    });
}

#[test]
fn keep_holds_when_a_peer_closes_one_of_the_panes() {
    what_git_ignores_stays("keep", "a peer closes it");
}

#[test]
fn keep_holds_when_the_session_of_one_pane_stays() {
    what_git_ignores_stays("keep", "its session stays");
}

#[test]
fn keep_holds_when_the_kill_of_one_pane_fails() {
    what_git_ignores_stays("keep", "its kill fails");
}

#[test]
fn an_interrupted_discard_keeps_what_git_ignores() {
    what_git_ignores_stays("discard", "a peer closes it");
}

#[test]
fn an_interrupted_commit_keeps_what_git_ignores() {
    what_git_ignores_stays("commit", "a peer closes it");
}

#[test]
fn an_interrupted_merge_keeps_what_git_ignores() {
    what_git_ignores_stays("merge", "a peer closes it");
}

/// Kept once, it's a worktree like any other: a new pane in it brings the question back.
#[test]
fn keep_is_not_the_answer_for_a_pane_opened_later() {
    for kill_fails in [true, false] {
        a_pane_opened_after_keep_is_asked_about(kill_fails);
    }
}

fn a_pane_opened_after_keep_is_asked_about(kill_fails: bool) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (later, _, _later_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
                app.request_close_instance(pane, cx);
                app.dispose_worktree_keep(cx);
                assert!(app.is_closing(pane));
                if kill_fails {
                    tmux_pane_fixture(app, pane);
                    app.close_instance_inner(pane, "close (countdown)", cx);
                    fail_local_kill(app, pid, pane, wid, cx);
                } else {
                    close_on_a_peer(app, pid, pane, window, cx);
                }
                assert!(app.workspace.worktree(wid).unwrap().detached);

                join_worktree(app, later, wid, &path);
                app.request_close_instance(later, cx);
                let asked = app.pending_worktree_dispose.front();
                assert!(asked.is_some_and(|question| question.wid == wid));
                assert!(!app.is_closing(later), "it closed without asking");
            })
            .unwrap();
    });
}

/// Work in the worktree at `path` that git shows, and a file that git ignores. Returns that one.
fn draft_and_ignored_file(app: &MuxelApp, pid: Uuid, path: &Path) -> PathBuf {
    let root = &app.workspace.project(pid).unwrap().root_path;
    let exclude = root.join(".git").join("info").join("exclude");
    std::fs::write(exclude, "local.db\n").unwrap();
    std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
    let ignored = path.join("local.db");
    std::fs::write(&ignored, "the only copy\n").unwrap();
    ignored
}

/// Of two closing panes, one goes another way, and the changes that git showed are somewhere
/// else by the time the last one closes. Without an answer the folder went then, as one with
/// nothing to lose.
fn what_git_ignores_stays(choice: &str, way: &str) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (first, _, _first_child) = terminal(cx, window, pid);
        let (last, _, _last_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, first);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                join_worktree(app, last, wid, &path);
                let ignored = draft_and_ignored_file(app, pid, &path);
                app.request_recoverable_close(vec![first, last], cx);
                if choice == "keep" {
                    app.dispose_worktree_keep(cx);
                } else {
                    answer_worktree_question(app, choice, window, cx);
                }
                assert!(app.is_closing(first) && app.is_closing(last));

                if way == "a peer closes it" {
                    close_on_a_peer(app, pid, first, window, cx);
                } else {
                    let session = tmux_pane_fixture(app, first);
                    app.close_instance_inner(first, "close (countdown)", cx);
                    if way == "its kill fails" {
                        fail_local_kill(app, pid, first, wid, cx);
                    } else {
                        app.local_closes_inflight.remove(&first);
                        let stays = super::integrations::LocalTmuxClose::Preserved;
                        let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
                        app.finish_local_close(pid, first, cleanup, Ok(Some((session, stays))), cx);
                    }
                }
                assert!(app.is_closing(last));
                git_fixture(&path, &["stash", "--include-untracked"]);
                assert!(ignored.is_file(), "the stash took it");
                app.close_instance_inner(last, "close (countdown)", cx);
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
    });
}

/// The phone closes one pane while the other's kill is running, and renames a third one right
/// after that. It hasn't heard yet that the worktree is kept.
#[test]
fn keep_holds_when_the_phone_sends_its_layout_twice() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (first, _, _first_child) = terminal(cx, window, pid);
        let (last, _, _last_child) = terminal(cx, window, pid);
        let (beside, _, _beside_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, first);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                join_worktree(app, last, wid, &path);
                let ignored = draft_and_ignored_file(app, pid, &path);
                app.request_recoverable_close(vec![first, last], cx);
                app.dispose_worktree_keep(cx);
                let session = tmux_pane_fixture(app, last);
                app.close_instance_inner(last, "close (countdown)", cx);

                let phone = close_on_a_peer(app, pid, first, window, cx);
                rename_on_a_peer(app, pid, phone, beside, window, cx);
                git_fixture(&path, &["stash", "--include-untracked"]);
                let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
                confirm_local_kill(app, pid, last, &session, cleanup, cx);
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
    });
}

/// The phone sent `layout` before, and now renames `pane` in it.
fn rename_on_a_peer(
    app: &mut MuxelApp,
    pid: Uuid,
    mut layout: muxel_core::RemoteLayout,
    pane: Uuid,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<MuxelApp>,
) {
    layout.updated_at += 1;
    let mut panes = layout.instances.iter_mut();
    panes
        .find(|instance| instance.id == pane)
        .unwrap()
        .custom_name = Some("renamed".into());
    app.adopt_peer_layout(pid, layout, window, cx);
    let name = &app.workspace.instance(pane).unwrap().custom_name;
    assert_eq!(name.as_deref(), Some("renamed"));
}

/// tmux didn't answer, so the pane's end is tried again when you go to the project. Before
/// that, a layout comes in from a phone that hasn't heard that the worktree is kept.
#[test]
fn keep_holds_when_a_failed_kill_is_tried_again() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (beside, _, _beside_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                let ignored = draft_and_ignored_file(app, pid, &path);
                app.request_close_instance(pane, cx);
                app.dispose_worktree_keep(cx);
                let mut phone = app.sync_capture(pid, 1).unwrap();
                phone.instances.retain(|instance| instance.id != pane);
                assert!(muxel_core::remove(&mut phone.layout, pane));
                let session = tmux_pane_fixture(app, pane);
                app.close_instance_inner(pane, "close (countdown)", cx);
                fail_local_kill(app, pid, pane, wid, cx);
                assert!(app.workspace.worktree(wid).unwrap().detached);

                rename_on_a_peer(app, pid, phone, beside, window, cx);
                git_fixture(&path, &["stash", "--include-untracked"]);
                let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
                confirm_local_kill(app, pid, pane, &session, cleanup, cx);
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
    });
}

/// The last command of a workflow ends while the close of its author's pane is counting down.
/// The workflow closes that pane itself and keeps the worktree, and you work on in there. Then
/// the kill of any other pane in the project finishes.
#[test]
fn a_workflow_that_closes_the_pane_leaves_no_answer_behind() {
    use crate::workflow_engine::Host;
    use muxel_core::workflow::run::RunWorktree;

    for choice in ["discard", "commit", "merge"] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (author, _, _author_child) = terminal(cx, window, pid);
            let (other, _, _other_child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, author);
            std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.settings.confirm_close_terminal = false;
                    app.request_close_instance(author, cx);
                    answer_worktree_question(app, choice, window, cx);
                    assert!(app.is_closing(author));
                    let author_session = tmux_pane_fixture(app, author);
                    let Worktree { path, branch, .. } =
                        app.workspace.worktree(wid).unwrap().clone();
                    let later = path.join("later.txt");
                    let worktree = RunWorktree {
                        id: wid,
                        path,
                        branch,
                    };
                    app.with_workflow_engine(window, cx, |_, host, _| {
                        host.close_pane(author);
                        host.release_worktree(&worktree);
                    })
                    .expect("workflow store is initialized");
                    std::fs::write(&later, "written after that\n").unwrap();

                    let nothing = muxel_core::WorktreeCleanup::None;
                    confirm_local_kill(app, pid, author, &author_session, nothing.clone(), cx);
                    let session = tmux_pane_fixture(app, other);
                    app.close_instance_inner(other, "close (other pane)", cx);
                    confirm_local_kill(app, pid, other, &session, nothing, cx);
                    assert!(later.is_file(), "the old {choice} removed the files");
                    assert!(app.workspace.worktree(wid).unwrap().detached);
                })
                .unwrap();
        });
    }
}

/// The outer status still says just "?? other/" after the second write.
#[test]
fn discard_keeps_an_edit_inside_a_clone_during_undo() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        let other = path.join("other");
        let file = other.join("src/file");
        std::fs::create_dir_all(other.join("src")).unwrap();
        git_fixture(&other, &["init", "-q"]);
        std::fs::write(&file, "first").unwrap();
        git_fixture(&other, &["add", "src/file"]);
        git_fixture(&other, &["commit", "-qm", "inside"]);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                app.request_close_instance(pane, cx);
                assert_eq!(app.pending_worktree_dispose.front().unwrap().wid, wid);
                app.dispose_worktree_discard(cx);
                assert!(app.is_closing(pane));
                std::fs::write(&file, "later").unwrap();
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "later");
        window
            .update(cx, |app, _, cx| {
                assert!(
                    app.kept_without_panes(app.workspace.project(pid).unwrap())
                        .contains(&wid)
                );
                assert!(
                    app.notifications
                        .iter()
                        .any(|n| n.subtitle.contains("another Git repository"))
                );
                app.review_worktree(wid, cx);
                assert_eq!(app.pending_worktree_dispose.front().unwrap().wid, wid);
                app.dispose_worktree_discard(cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(!path.exists(), "a fresh Discard from Resolve still applies");
        wait_for_exit(cx, &child);
    });
}

/// Nothing comes in between here, however the two panes run. Then Discard has to do its work.
#[test]
fn an_ordinary_discard_removes_the_worktree() {
    for way in [
        "each pane has its own session",
        "both panes show one session",
        "one pane runs without tmux",
        "a third pane came and went before the answer",
        "the project is opened again while the kills run",
    ] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (first, _, _first_child) = terminal(cx, window, pid);
            let (last, _, _last_child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, first);
            std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
            window
                .update(cx, |app, _, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.settings.confirm_close_terminal = false;
                    join_worktree(app, last, wid, &path);
                    app.request_recoverable_close(vec![first, last], cx);
                    if way == "a third pane came and went before the answer" {
                        let mut third = app.workspace.instance(last).unwrap().clone();
                        third.id = Uuid::new_v4();
                        let third_id = third.id;
                        app.workspace.add_instance(third);
                        app.workspace.remove_instance_meta(third_id);
                    }
                    app.dispose_worktree_discard(cx);
                    assert!(app.is_closing(first) && app.is_closing(last), "{way}");

                    let last_session = tmux_pane_fixture(app, last);
                    let mut first_session = None;
                    if way == "both panes show one session" {
                        app.terminals.remove(&first);
                        let first = app.workspace.instance_mut(first).unwrap();
                        first.tmux_session = Some(last_session.name.clone());
                        first.tmux_socket = last_session.socket.clone();
                    } else if way != "one pane runs without tmux" {
                        first_session = Some(tmux_pane_fixture(app, first));
                    }
                    app.close_instance_inner(first, "close (countdown)", cx);
                    app.close_instance_inner(last, "close (countdown)", cx);
                    if way == "the project is opened again while the kills run" {
                        app.retry_local_closes(pid, cx);
                    }
                    let cleanup = muxel_core::WorktreeCleanup::Registered(wid);
                    if let Some(session) = first_session {
                        confirm_local_kill(app, pid, first, &session, cleanup.clone(), cx);
                    }
                    assert!(path.is_dir(), "{way}: the files went before the last kill");
                    confirm_local_kill(app, pid, last, &last_session, cleanup, cx);
                })
                .unwrap();
            cx.run_until_parked();
            assert!(!path.exists(), "{way}: Discard left the folder");
            assert!(
                window
                    .read_with(cx, |app, _| app.workspace.worktree(wid).is_none())
                    .unwrap(),
                "{way}"
            );
        });
    }
}

/// One of two closing panes is gone, and a phone that hasn't heard of that sends a layout with
/// it. You work on in there. The answer was for the pane that closed, so the next close asks.
#[test]
fn a_discard_is_not_for_a_pane_that_came_back() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (first, _, _first_child) = terminal(cx, window, pid);
        let (last, _, _last_child) = terminal(cx, window, pid);
        let (beside, _, _beside_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, first);
        std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                join_worktree(app, last, wid, &path);
                app.request_recoverable_close(vec![first, last], cx);
                app.dispose_worktree_discard(cx);
                let later = app.workspace.project(pid).unwrap().layout_updated_at;
                let phone = app.sync_capture(pid, later.unwrap_or(0) + 1).unwrap();
                app.close_instance_inner(first, "close (countdown)", cx);
                rename_on_a_peer(app, pid, phone, beside, window, cx);
                assert!(app.workspace.instance(first).is_some());
                app.close_instance_inner(last, "close (countdown)", cx);
                let work = path.join("later.txt");
                std::fs::write(&work, "written after it came back\n").unwrap();

                app.request_close_instance(first, cx);
                let asked = app.pending_worktree_dispose.len();
                app.close_instance_inner(first, "close (countdown)", cx);
                assert!(work.is_file(), "the old Discard removed it");
                assert_eq!(asked, 1);
            })
            .unwrap();
    });
}

/// As above, but the pane that came back is gone again through the phone before the other one has
/// closed. By then nothing shows that it was there.
#[test]
fn a_discard_ends_when_a_pane_was_back_for_a_while() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (first, _, _first_child) = terminal(cx, window, pid);
        let (last, _, _last_child) = terminal(cx, window, pid);
        let (beside, _, _beside_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, first);
        std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                join_worktree(app, last, wid, &path);
                app.request_recoverable_close(vec![first, last], cx);
                app.dispose_worktree_discard(cx);
                let later = app.workspace.project(pid).unwrap().layout_updated_at;
                let phone = app.sync_capture(pid, later.unwrap_or(0) + 1).unwrap();
                app.close_instance_inner(first, "close (countdown)", cx);
                rename_on_a_peer(app, pid, phone, beside, window, cx);
                assert!(app.workspace.instance(first).is_some());
                let work = path.join("later.txt");
                std::fs::write(&work, "written while it was back\n").unwrap();
                close_on_a_peer(app, pid, first, window, cx);

                assert!(app.is_closing(last));
                app.close_instance_inner(last, "close (countdown)", cx);
                assert!(work.is_file(), "the old Discard removed it");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
    });
}

/// "Close terminals?" still waits after Keep when the pane is closed anew, and git has nothing to
/// show any more. So nobody is asked again.
#[test]
fn keep_holds_when_a_new_close_replaces_the_first() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (busy, view, child) = title_terminal(cx, window, pid, "busy member", "Working");
        wait_for_view(cx, window, &view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, busy);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                let ignored = draft_and_ignored_file(app, pid, &path);
                app.request_close_instance(busy, cx);
                app.dispose_worktree_keep(cx);
                assert!(app.confirm.is_some());
                git_fixture(&path, &["stash", "--include-untracked"]);

                app.request_close_instance(busy, cx);
                assert!(app.pending_worktree_dispose.is_empty());
                app.run_confirm(window, cx);
                assert!(app.is_closing(busy));
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.workspace.instance(busy).is_none());
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

/// Another pane was opened in the worktree while the question was showing, so the answer isn't
/// about that one. It was Keep all the same, and git has nothing to show any more.
#[test]
fn keep_holds_when_a_pane_was_opened_during_the_question() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (asked, _, _asked_child) = terminal(cx, window, pid);
        let (fresh, _, _fresh_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, asked);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                let ignored = draft_and_ignored_file(app, pid, &path);
                app.request_close_instance(asked, cx);
                assert_eq!(app.pending_worktree_dispose.len(), 1);
                join_worktree(app, fresh, wid, &path);
                git_fixture(&path, &["stash", "--include-untracked"]);
                app.dispose_worktree_keep(cx);

                assert!(app.is_closing(asked));
                app.close_instance_inner(asked, "close (countdown)", cx);
                app.request_close_instance(fresh, cx);
                assert!(app.pending_worktree_dispose.is_empty());
                app.close_instance_inner(fresh, "close (countdown)", cx);
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
    });
}

/// Another pane was in the worktree, so its last one asks again. The question has to be there as
/// soon as git has shown the work. Somebody can stash that before muxel looks once more.
#[test]
fn a_discard_asks_before_its_answer_goes() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (other, _, _other_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                let ignored = draft_and_ignored_file(app, pid, &path);
                app.request_close_instance(pane, cx);
                app.dispose_worktree_discard(cx);
                assert!(app.is_closing(pane));
                join_worktree(app, other, wid, &path);
                app.close_instance_inner(other, "close (other pane)", cx);

                // What the end of the last pane does, in its two steps.
                app.workspace.remove_instance_meta(pane);
                app.finish_deferred_worktree_dispose(wid, cx);
                git_fixture(&path, &["stash", "--include-untracked"]);
                app.dispose_worktree_if_orphaned(wid, cx);
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert_eq!(app.pending_worktree_dispose.len(), 1);
            })
            .unwrap();
    });
}

/// Keep is chosen for two closing panes, and one of them comes back with the layout of a phone.
/// Whichever of them closes last, git has nothing to show by then.
#[test]
fn keep_holds_when_a_pane_comes_back() {
    for came_back_closes_last in [true, false] {
        with_app(|cx, window| {
            let pid = project(cx, window);
            let (first, _, _first_child) = terminal(cx, window, pid);
            let (last, _, _last_child) = terminal(cx, window, pid);
            let (beside, _, _beside_child) = terminal(cx, window, pid);
            let (wid, path) = clean_worktree(cx, window, pid, first);
            window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    app.settings.confirm_close_terminal = false;
                    join_worktree(app, last, wid, &path);
                    let ignored = draft_and_ignored_file(app, pid, &path);
                    app.request_recoverable_close(vec![first, last], cx);
                    app.dispose_worktree_keep(cx);
                    let later = app.workspace.project(pid).unwrap().layout_updated_at;
                    let phone = app.sync_capture(pid, later.unwrap_or(0) + 1).unwrap();
                    app.close_instance_inner(first, "close (countdown)", cx);
                    rename_on_a_peer(app, pid, phone, beside, window, cx);
                    assert!(app.workspace.instance(first).is_some());

                    if came_back_closes_last {
                        app.close_instance_inner(last, "close (countdown)", cx);
                    }
                    git_fixture(&path, &["stash", "--include-untracked"]);
                    app.request_close_instance(first, cx);
                    assert!(app.pending_worktree_dispose.is_empty());
                    app.close_instance_inner(first, "close (countdown)", cx);
                    if !came_back_closes_last {
                        app.close_instance_inner(last, "close (countdown)", cx);
                    }
                    assert!(ignored.is_file(), "what git ignores went with the folder");
                    assert!(app.workspace.worktree(wid).unwrap().detached);
                })
                .unwrap();
        });
    }
}

/// While the close of a pane is counting down, the phone opens another one in its worktree, and
/// closes that again. Nobody answered for what was written in there.
#[test]
fn a_discard_leaves_the_work_of_a_pane_the_phone_added() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (_, _, _beside_child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                app.request_close_instance(pane, cx);
                app.dispose_worktree_discard(cx);
                assert!(app.is_closing(pane));

                let later = app.workspace.project(pid).unwrap().layout_updated_at;
                let mut phone = app.sync_capture(pid, later.unwrap_or(0) + 1).unwrap();
                let mut added = app.workspace.instance(pane).unwrap().clone();
                added.id = Uuid::new_v4();
                let added_id = added.id;
                phone.instances.push(added);
                assert!(add_tab(&mut phone.layout, pane, added_id));
                app.adopt_peer_layout(pid, phone, window, cx);
                let added = app.workspace.instance(added_id).unwrap();
                assert_eq!(added.worktree_id, Some(wid));
                let work = path.join("from-the-phone.txt");
                std::fs::write(&work, "nobody answered for this\n").unwrap();
                close_on_a_peer(app, pid, added_id, window, cx);

                assert!(app.is_closing(pane));
                app.close_instance_inner(pane, "close (countdown)", cx);
                assert!(work.is_file(), "Discard removed it");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
    });
}

#[test]
fn keep_holds_when_a_pane_ends_before_you_confirm() {
    what_git_ignores_stays_before_you_confirm("keep");
}

#[test]
fn a_discard_becomes_keep_when_a_pane_ends_before_you_confirm() {
    what_git_ignores_stays_before_you_confirm("discard");
}

#[test]
fn a_discard_stays_keep_when_you_cancel_after_a_pane_ended() {
    what_git_ignores_stays_before_you_confirm("discard, then cancel");
}

#[test]
fn an_interrupted_answer_becomes_keep_before_you_confirm() {
    what_git_ignores_stays_before_you_confirm("commit");
}

/// The question about the files is answered, and "Close terminals?" still waits for the busy
/// agent. Then that agent exits, or, with Commit, the phone closes the pane that is already on
/// its way out.
fn what_git_ignores_stays_before_you_confirm(choice: &str) {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (quiet, quiet_view, quiet_child) =
            title_terminal(cx, window, pid, "quiet member", "Ready");
        let (busy, busy_view, busy_child) =
            title_terminal(cx, window, pid, "busy member", "Working");
        wait_for_view(cx, window, &quiet_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Idle
        });
        wait_for_view(cx, window, &busy_view, |view| {
            view.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && view.status() == AgentStatus::Working
        });
        let (wid, path) = clean_worktree(cx, window, pid, busy);
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                join_worktree(app, quiet, wid, &path);
                let ignored = draft_and_ignored_file(app, pid, &path);
                let last = if choice == "commit" {
                    app.request_close_instance(quiet, cx);
                    assert!(app.is_closing(quiet));
                    app.request_close_instance(busy, cx);
                    app.dispose_worktree_commit(cx);
                    assert!(app.confirm.is_some());
                    close_on_a_peer(app, pid, quiet, window, cx);
                    app.run_confirm(window, cx);
                    busy
                } else {
                    app.request_recoverable_close(vec![quiet, busy], cx);
                    if choice == "keep" {
                        app.dispose_worktree_keep(cx);
                    } else {
                        app.dispose_worktree_discard(cx);
                    }
                    assert!(app.confirm.is_some());
                    app.close_instance_inner(busy, "close (exited)", cx);
                    if choice == "discard, then cancel" {
                        app.cancel_confirm(cx);
                        git_fixture(&path, &["stash", "--include-untracked"]);
                        app.request_close_instance(quiet, cx);
                    } else {
                        app.run_close_alternative(cx);
                    }
                    quiet
                };
                assert!(app.is_closing(last));
                git_fixture(&path, &["stash", "--include-untracked"]);
                app.expire_closes(Instant::now() + Duration::from_secs(16), cx);
                assert!(app.workspace.instance(last).is_none());
                assert!(ignored.is_file(), "what git ignores went with the folder");
                assert!(app.workspace.worktree(wid).unwrap().detached);
            })
            .unwrap();
        wait_for_exit(cx, &quiet_child);
        wait_for_exit(cx, &busy_child);
    });
}

#[test]
fn a_preserved_session_cancels_only_its_own_worktrees_answer() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (kept, _, _kept_child) = terminal(cx, window, pid);
        let (member, _, _member_child) = terminal(cx, window, pid);
        let (_, path) = clean_worktree(cx, window, pid, member);
        std::fs::write(path.join("draft.txt"), "discard this\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                let target = tmux_pane_fixture(app, kept);
                app.close_instance_inner(kept, "close (outsider)", cx);
                app.request_close_instance(member, cx);
                app.dispose_worktree_discard(cx);
                assert_eq!(app.deferred_worktree_dispose.len(), 1);
                app.local_closes_inflight.remove(&kept);
                app.finish_local_close(
                    pid,
                    kept,
                    muxel_core::WorktreeCleanup::None,
                    Ok(Some((
                        target,
                        super::integrations::LocalTmuxClose::Preserved,
                    ))),
                    cx,
                );
                assert_eq!(
                    app.deferred_worktree_dispose.len(),
                    1,
                    "another pane's kept session cancelled this answer"
                );
            })
            .unwrap();
    });
}

/// Linux and macOS can't reach this synchronously, because their kill is still
/// running. Windows closes at once, so the answer used to run on the way out.
#[test]
fn removing_a_project_leaves_the_files_of_an_answered_close() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (pane, _, _child) = terminal(cx, window, pid);
        let (wid, path) = clean_worktree(cx, window, pid, pane);
        std::fs::write(path.join("draft.txt"), "discard this\n").unwrap();
        window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app.settings.confirm_close_terminal = false;
                app.request_close_instance(pane, cx);
                app.dispose_worktree_discard(cx);
                assert!(app.is_closing(pane), "the close was accepted");
                app.delete_project(pid, cx);
                assert!(app.workspace.project(pid).is_none());
                assert!(path.is_dir(), "Discard ran as the project was removed");
                assert!(app.deferred_worktree_dispose.is_empty());
                assert!(app.pending_worktree_dispose.is_empty());
                assert!(app.workspace.worktree(wid).is_some());
            })
            .unwrap();
    });
}

/// Four equal 400 px columns A, Y, X, B in a project of their own, with live
/// terminals. Y was split off B; the others have no recorded origin, so X gives
/// its width to Y beside it.
struct Row {
    pid: Uuid,
    a: Uuid,
    y: Uuid,
    x: Uuid,
    b: Uuid,
    /// Each pane's name in assertions, including any a test adds.
    names: Vec<(Uuid, char)>,
    _children: Vec<OwnedChild>,
}

impl Row {
    fn new(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let pid = project(cx, window);
        let mut ids = [Uuid::nil(); 4];
        let mut children = Vec::new();
        for id in &mut ids {
            let (iid, _, child) = terminal(cx, window, pid);
            *id = iid;
            children.push(child);
        }
        let [a, y, x, b] = ids;
        window
            .update(cx, |app, _, _| {
                let panes = ids.map(|iid| (iid, Uuid::new_v4()));
                let from_b = panes[3].1;
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::Split {
                    direction: SplitDirection::Horizontal,
                    sizes: vec![400.0; 4],
                    children: panes
                        .iter()
                        .map(|&(iid, pane_id)| {
                            PaneNode::Leaf(LeafData {
                                pane_id,
                                tabs: vec![iid],
                                active: 0,
                                split_from: (iid == y).then_some(from_b),
                            })
                        })
                        .collect(),
                });
            })
            .unwrap();
        Self {
            pid,
            a,
            y,
            x,
            b,
            names: vec![(a, 'A'), (y, 'Y'), (x, 'X'), (b, 'B')],
            _children: children,
        }
    }

    fn name(&self, iid: Uuid) -> char {
        self.names
            .iter()
            .find(|(id, _)| *id == iid)
            .expect("a pane of the row")
            .1
    }

    /// The row's columns by name, in whole pixels.
    fn columns(&self, layout: &Option<PaneNode>) -> Vec<(char, i32)> {
        let Some(PaneNode::Split {
            sizes, children, ..
        }) = layout
        else {
            panic!("expected a row: {layout:?}");
        };
        children
            .iter()
            .zip(sizes)
            .map(|(child, size)| {
                (
                    self.name(child.first_instance().unwrap()),
                    size.round() as i32,
                )
            })
            .collect()
    }

    fn live(&self, app: &MuxelApp) -> Vec<(char, i32)> {
        self.columns(&app.workspace.project(self.pid).unwrap().layout)
    }

    /// The row as the saved and shared document holds it.
    fn durable(&self, app: &MuxelApp) -> Vec<(char, i32)> {
        let durable = app.workspace_with_closes_restored();
        self.columns(&durable.project(self.pid).unwrap().layout)
    }

    /// Every pane in `layout` by name, sorted, and the row's total width to
    /// three places: what any undo must keep, however it puts panes back.
    fn panes_and_width(&self, layout: &Option<PaneNode>) -> (Vec<char>, String) {
        let Some(root @ PaneNode::Split { sizes, .. }) = layout else {
            panic!("expected a row: {layout:?}");
        };
        let mut panes: Vec<_> = root
            .collect_instances()
            .into_iter()
            .map(|iid| self.name(iid))
            .collect();
        panes.sort_unstable();
        (panes, format!("{:.3}", sizes.iter().sum::<f32>()))
    }

    /// Each column's share of the row, in thousandths.
    fn shares(&self, layout: &Option<PaneNode>) -> Vec<(char, i32)> {
        let Some(PaneNode::Split { sizes, .. }) = layout else {
            panic!("expected a row: {layout:?}");
        };
        let width: f32 = sizes.iter().sum();
        self.columns(layout)
            .into_iter()
            .zip(sizes)
            .map(|((name, _), size)| (name, (size / width * 1000.0).round() as i32))
            .collect()
    }
}

/// How the second of two closed panes goes for good while the first is held.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SecondLeaves {
    /// Both closed together, and its countdown finishes before the other's.
    FinalFromTheSameClose,
    /// Closed afterwards in a close of its own, which goes final.
    FinalFromALaterClose,
    /// Closed at once with no hold, as a dead pane is.
    ClosedAtOnce,
}

#[test]
fn undo_replays_a_close_that_went_final_in_the_order_it_happened() {
    with_app(|cx, window| {
        let mut got = Vec::new();
        for way in [
            SecondLeaves::FinalFromTheSameClose,
            SecondLeaves::FinalFromALaterClose,
            SecondLeaves::ClosedAtOnce,
        ] {
            let row = Row::new(cx, window);
            let (x, y) = (row.x, row.y);
            window
                .update(cx, |app, window, cx| {
                    let held = match way {
                        SecondLeaves::FinalFromTheSameClose => {
                            let group = app
                                .hold_closes(vec![(x, false), (y, false)], None, cx)
                                .unwrap();
                            // As `finish_close_expiry` does for a member ready
                            // before the rest of its close.
                            app.close_instance_inner(y, "close (countdown)", cx);
                            group
                        }
                        SecondLeaves::FinalFromALaterClose => {
                            let group = app.hold_closes(vec![(x, false)], None, cx).unwrap();
                            let later = app.hold_closes(vec![(y, false)], None, cx).unwrap();
                            app.finalize_close_group(later, cx);
                            group
                        }
                        SecondLeaves::ClosedAtOnce => {
                            let group = app.hold_closes(vec![(x, false)], None, cx).unwrap();
                            app.close_instance_inner(y, "close", cx);
                            group
                        }
                    };
                    let live = row.live(app);
                    let saved = row.durable(app);
                    app.undo_close(held, window, cx);
                    got.push((way, live, saved, row.live(app)));
                })
                .unwrap();
        }
        // Y's 400 went back to B, the pane it was split from. X has its own 400.
        let back = vec![('A', 400), ('X', 400), ('B', 800)];
        let want: Vec<_> = got
            .iter()
            .map(|&(way, ..)| {
                (
                    way,
                    vec![('A', 400), ('B', 1200)],
                    back.clone(),
                    back.clone(),
                )
            })
            .collect();
        assert_eq!(got, want);
    });
}

#[test]
fn undoing_the_newest_close_puts_back_the_row_it_hid() {
    with_app(|cx, window| {
        let row = Row::new(cx, window);
        let (a, y, x, b) = (row.a, row.y, row.x, row.b);
        window
            .update(cx, |app, window, cx| {
                let mut got = Vec::new();
                let older = app.hold_closes(vec![(x, false)], None, cx).unwrap();
                let later = app.hold_closes(vec![(y, false)], None, cx).unwrap();
                app.finalize_close_group(later, cx);
                got.push(("Y final, X held", row.live(app)));
                let newest = app.hold_closes(vec![(a, false)], None, cx).unwrap();
                assert_eq!(app.workspace.project(row.pid).unwrap().instances(), [b]);
                got.push(("saved, X and A held", row.durable(app)));
                app.undo_close(newest, window, cx);
                got.push(("A undone", row.live(app)));
                got.push(("saved, X held", row.durable(app)));
                app.undo_close(older, window, cx);
                got.push(("X undone", row.live(app)));
                // Undoing A puts back the row from just before A closed. Y's
                // 400 went back to B, the pane it was split from.
                assert_eq!(
                    got,
                    [
                        ("Y final, X held", vec![('A', 400), ('B', 1200)]),
                        (
                            "saved, X and A held",
                            vec![('A', 400), ('X', 400), ('B', 800)]
                        ),
                        ("A undone", vec![('A', 400), ('B', 1200)]),
                        ("saved, X held", vec![('A', 400), ('X', 400), ('B', 800)]),
                        ("X undone", vec![('A', 400), ('X', 400), ('B', 800)]),
                    ]
                );
            })
            .unwrap();
    });
}

#[test]
fn two_held_closes_undone_straight_away_restore_exactly_in_either_order() {
    with_app(|cx, window| {
        for newest_first in [true, false] {
            let row = Row::new(cx, window);
            let (y, x) = (row.y, row.x);
            window
                .update(cx, |app, window, cx| {
                    let mut got = Vec::new();
                    let older = app.hold_closes(vec![(x, false)], None, cx).unwrap();
                    let newer = app.hold_closes(vec![(y, false)], None, cx).unwrap();
                    got.push(row.durable(app));
                    let (first, second) = if newest_first {
                        (newer, older)
                    } else {
                        (older, newer)
                    };
                    app.undo_close(first, window, cx);
                    got.push(row.live(app));
                    app.undo_close(second, window, cx);
                    got.push(row.live(app));
                    let all = vec![('A', 400), ('Y', 400), ('X', 400), ('B', 400)];
                    let between = if newest_first {
                        // X's 400 went to Y beside it.
                        vec![('A', 400), ('Y', 800), ('B', 400)]
                    } else {
                        // Y's 400 went back to B, the pane it was split from.
                        vec![('A', 400), ('X', 400), ('B', 800)]
                    };
                    assert_eq!(
                        got,
                        [all.clone(), between, all],
                        "newest first: {newest_first}"
                    );
                })
                .unwrap();
        }
    });
}

/// How the row changes while closes are held, so undo can't put back the
/// layout a close hid and rebuilds it from the saved one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    /// Drag the divider between the two columns left once Y goes final.
    DragADivider,
    /// Split B, the one column left, into B and a new pane C.
    SplitTheSurvivor,
}

#[test]
fn undo_after_the_row_changed_keeps_every_pane_once_and_the_width() {
    with_app(|cx, window| {
        let mut got = Vec::new();
        let mut shares = Vec::new();
        for edit in [Edit::DragADivider, Edit::SplitTheSurvivor] {
            for newest_first in [true, false] {
                let mut row = Row::new(cx, window);
                // `terminal` opens C as a tab beside the row's first pane.
                let added = (edit == Edit::SplitTheSurvivor).then(|| terminal(cx, window, row.pid));
                let c = added.as_ref().map(|(c, ..)| *c);
                row.names.extend(c.map(|c| (c, 'C')));
                let (a, y, x, b, pid) = (row.a, row.y, row.x, row.b, row.pid);
                window
                    .update(cx, |app, window, cx| {
                        if let Some(c) = c {
                            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                            assert!(muxel_core::remove(layout, c));
                        }
                        let older = app.hold_closes(vec![(x, false)], None, cx).unwrap();
                        let later = app.hold_closes(vec![(y, false)], None, cx).unwrap();
                        app.finalize_close_group(later, cx);
                        if edit == Edit::DragADivider {
                            // [A400, B1200] becomes [A700, B900].
                            let Some(PaneNode::Split { sizes, .. }) =
                                &mut app.workspace.project_mut(pid).unwrap().layout
                            else {
                                panic!("expected a row");
                            };
                            *sizes = vec![700.0, 900.0];
                        }
                        let newest = app.hold_closes(vec![(a, false)], None, cx).unwrap();
                        if let Some(c) = c {
                            // B is all that's left, so splitting it gives [B1, C1].
                            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                            assert!(muxel_core::split(layout, b, SplitDirection::Horizontal, c));
                        }
                        let saved = app.workspace_with_closes_restored();
                        let saved = row.panes_and_width(&saved.project(pid).unwrap().layout);
                        let (first, second) = if newest_first {
                            (newest, older)
                        } else {
                            (older, newest)
                        };
                        app.undo_close(first, window, cx);
                        let live = &app.workspace.project(pid).unwrap().layout;
                        let between = row.panes_and_width(live);
                        if c.is_some() {
                            shares.push((newest_first, row.shares(live)));
                        }
                        app.undo_close(second, window, cx);
                        let live = &app.workspace.project(pid).unwrap().layout;
                        got.push((
                            edit,
                            newest_first,
                            saved,
                            between,
                            row.panes_and_width(live),
                        ));
                    })
                    .unwrap();
            }
        }
        // Sizes after an edit are approximate. No pane may be lost or doubled,
        // and the row keeps its width: 1600 after the drag, and 2 once B's
        // split made a new row of its own.
        let row = |panes: &[char], width: &str| (panes.to_vec(), width.to_string());
        assert_eq!(
            got,
            [
                (
                    Edit::DragADivider,
                    true,
                    row(&['A', 'B', 'X'], "1600.000"),
                    row(&['A', 'B'], "1600.000"),
                    row(&['A', 'B', 'X'], "1600.000"),
                ),
                (
                    Edit::DragADivider,
                    false,
                    row(&['A', 'B', 'X'], "1600.000"),
                    row(&['B', 'X'], "1600.000"),
                    row(&['A', 'B', 'X'], "1600.000"),
                ),
                (
                    Edit::SplitTheSurvivor,
                    true,
                    row(&['A', 'B', 'C', 'X'], "2.000"),
                    row(&['A', 'B', 'C'], "2.000"),
                    row(&['A', 'B', 'C', 'X'], "2.000"),
                ),
                (
                    Edit::SplitTheSurvivor,
                    false,
                    row(&['A', 'B', 'C', 'X'], "2.000"),
                    row(&['B', 'C', 'X'], "2.000"),
                    row(&['A', 'B', 'C', 'X'], "2.000"),
                ),
            ]
        );
        // The first pane back takes its saved share of the place B now fills,
        // and B and C keep their 1:1. A, with X still held, had 400 against B's
        // 800, so a third. X had 400 against B's 400, so half.
        assert_eq!(
            shares,
            [
                (true, vec![('A', 333), ('B', 333), ('C', 333)]),
                (false, vec![('X', 500), ('B', 250), ('C', 250)]),
            ]
        );
    });
}
