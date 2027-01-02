use super::codex_capture_tests::{TempRoot, stop_app_processes};
use super::{Instance, MuxelApp, Project, Workspace, WorkspaceMeta};
use crate::test_support::show_output;
use crate::theme;
use gpui::{AppContext, Entity, TestAppContext, TestDispatcher, WindowHandle};
use gpui_component::input::InputState;
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use scheduler::{TestScheduler, TestSchedulerConfig};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

struct StopChild {
    session: Arc<TerminalSession>,
    process: HANDLE,
}

impl StopChild {
    fn new(session: Arc<TerminalSession>) -> Self {
        // SAFETY: this PID belongs to the PTY fixture we just spawned. Retain
        // the handle before restart/close so PID reuse cannot satisfy the test.
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                session.child_pid().expect("fixture child PID"),
            )
        }
        .expect("open owned fixture process");
        Self { session, process }
    }

    fn exited(&self) -> bool {
        // SAFETY: the owned handle remains open until this guard drops.
        let status = unsafe { WaitForSingleObject(self.process, 0) };
        if status == WAIT_OBJECT_0 {
            true
        } else {
            assert_eq!(
                status, WAIT_TIMEOUT,
                "could not query owned fixture process"
            );
            false
        }
    }
}

impl Drop for StopChild {
    fn drop(&mut self) {
        self.session.kill();
        // SAFETY: this guard exclusively owns the process handle.
        let _ = unsafe { CloseHandle(self.process) };
    }
}

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    with_app_drawing(false, run);
}

pub(super) fn with_app_drawing(
    draw: bool,
    run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>),
) {
    with_app_drawing_in(TestAppContext::single, draw, run);
}

/// [`with_app_drawing`], in the context that `context` makes.
pub(super) fn with_app_drawing_in(
    context: impl FnOnce() -> TestAppContext,
    draw: bool,
    run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>),
) {
    in_a_test_app(context, draw, |cx| cx.add_window(MuxelApp::new), run);
}

/// A context that runs its tasks in the order they were woken, for a test that
/// calls `shutdown` or `quit`.
///
/// GPUI's test scheduler otherwise puts each at a random place. Waking a task
/// then takes the scheduler's state lock and, inside it, the random number lock.
/// Shutting down takes the two the other way round, so if another thread wakes a
/// task just as it starts, neither goes on.
pub(super) fn in_order() -> TestAppContext {
    let scheduler = TestScheduler::new(TestSchedulerConfig {
        randomize_order: false,
        ..TestSchedulerConfig::default()
    });
    TestAppContext::build(TestDispatcher::from_scheduler(Arc::new(scheduler)), None)
}

/// The test's main window: the app as its root view, or inside a
/// gpui-component `Root`.
trait MainWindow: Clone {
    fn handle(&self) -> gpui::AnyWindowHandle;

    /// The app, while the window holds it.
    fn app(&self, cx: &TestAppContext) -> Option<Entity<MuxelApp>>;

    fn update_app<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut MuxelApp, &mut gpui::Window, &mut gpui::Context<MuxelApp>) -> R,
    ) -> R {
        let app = self.app(cx).expect("the main window holds the app");
        cx.update_window(self.handle(), |_, window, cx| {
            app.update(cx, |app, cx| f(app, window, cx))
        })
        .unwrap()
    }

    fn read_app<R>(&self, cx: &TestAppContext, f: impl FnOnce(&MuxelApp, &gpui::App) -> R) -> R {
        let app = self.app(cx).expect("the main window holds the app");
        app.read_with(cx, f)
    }
}

impl MainWindow for WindowHandle<MuxelApp> {
    fn handle(&self) -> gpui::AnyWindowHandle {
        (*self).into()
    }

    fn app(&self, cx: &TestAppContext) -> Option<Entity<MuxelApp>> {
        self.entity(cx).ok()
    }
}

/// The main window as muxel opens it: the app inside a gpui-component
/// `Root`, which a window needs to draw an input.
#[derive(Clone)]
struct InRoot {
    window: WindowHandle<gpui_component::Root>,
    app: Entity<MuxelApp>,
}

impl MainWindow for InRoot {
    fn handle(&self) -> gpui::AnyWindowHandle {
        self.window.into()
    }

    fn app(&self, _: &TestAppContext) -> Option<Entity<MuxelApp>> {
        Some(self.app.clone())
    }
}

/// [`with_app_drawing`], drawing, with the main window inside a `Root`.
fn with_app_in_root(run: impl FnOnce(&mut TestAppContext, InRoot)) {
    let open = |cx: &mut TestAppContext| {
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        InRoot {
            window,
            app: app.unwrap(),
        }
    };
    in_a_test_app(TestAppContext::single, true, open, run);
}

pub(super) fn with_visual_app(run: impl FnOnce(Entity<MuxelApp>, &mut gpui::VisualTestContext)) {
    with_app_in_root(|cx, main| {
        cx.update(|cx| super::install_keybindings(&muxel_core::Settings::default(), cx));
        let mut visual = gpui::VisualTestContext::from_window(main.window.into(), cx);
        run(main.app, &mut visual);
    });
}

fn in_a_test_app<W: MainWindow>(
    context: impl FnOnce() -> TestAppContext,
    draw: bool,
    open: impl FnOnce(&mut TestAppContext) -> W,
    run: impl FnOnce(&mut TestAppContext, W),
) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.wip/lifecycle-tests")
        .join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    // Declared first, dropped last: the lease is held until the root is gone,
    // so the next app test can't start while it is still being removed.
    let _storage = muxel_store::test_support::set_root(root.clone());
    let _temp = TempRoot(root.clone());
    assert_eq!(muxel_store::data_dir(), Some(root.join("data")));
    assert_eq!(muxel_store::config_dir(), Some(root.join("config")));
    // Drop the app and all of its tasks before restoring normal storage paths.
    let mut cx = context();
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
    let window = open(&mut cx);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run(&mut cx, window.clone())
    }));
    // Failed regressions must stop every process they created before the app
    // and its isolated storage scope disappear, and a pane's process must be
    // gone before its folder under the root can be removed.
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(app) = window.app(&cx) {
            stop_app_processes(&mut cx, &app);
        }
    }));
    drop(window);
    drop(cx);
    if let Err(panic) = result.and(stopped) {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn with_app_drawing_removes_its_root() {
    let mut data = None;
    with_app_drawing(false, |_, _| data = muxel_store::data_dir());
    let root = data.unwrap().parent().unwrap().to_path_buf();
    assert!(
        !root.try_exists().unwrap(),
        "{} is still there",
        root.display()
    );
}

fn popout_fixture(
    cx: &mut TestAppContext,
    window: impl MainWindow,
) -> (Uuid, Entity<TerminalView>, StopChild) {
    popout_fixture_with_status(cx, window, None)
}

fn popout_fixture_with_status(
    cx: &mut TestAppContext,
    window: impl MainWindow,
    status_program: Option<&str>,
) -> (Uuid, Entity<TerminalView>, StopChild) {
    #[cfg(windows)]
    let args = ["/d", "/q", "/c", "more"].as_slice();
    #[cfg(unix)]
    let args: &[&str] = &[];
    popout_fixture_with_args(cx, window, status_program, args)
}

fn popout_fixture_with_args(
    cx: &mut TestAppContext,
    window: impl MainWindow,
    status_program: Option<&str>,
    args: &[&str],
) -> (Uuid, Entity<TerminalView>, StopChild) {
    let (pane, view, child) = window.update_app(cx, |app, window, cx| {
        let project_root = muxel_store::data_dir().unwrap().join("project");
        std::fs::create_dir_all(&project_root).unwrap();
        let project = app
            .workspace
            .add_project(Project::new("lifecycle", project_root));
        let mut instance = Instance::shell(project);
        #[cfg(windows)]
        let program = "cmd.exe";
        #[cfg(unix)]
        let program = "/bin/cat";
        instance.program = Some(program.into());
        instance.args = args.iter().map(|arg| (*arg).into()).collect();
        let pane = instance.id;
        let spec = CommandSpec::program(program, instance.args.clone())
            .with_status_program(status_program.map(str::to_string));
        app.workspace.add_instance(instance);
        app.use_tmux = false;
        app.use_worktree = false;
        let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn fixture");
        let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
        let palette = theme::palette_from_theme(cx);
        view.update(cx, |view, _| view.set_palette(palette));
        let child = StopChild::new(view.read(cx).session().clone());
        app.terminals.insert(pane, view.clone());
        app.pop_out_instance(pane, window, cx);
        (pane, view, child)
    });
    cx.run_until_parked();
    window.update_app(cx, |app, _, _| {
        assert!(!app.terminals.contains_key(&pane));
        assert!(app.popouts.contains_key(&pane));
    });
    (pane, view, child)
}

fn wait_for_exit(cx: &mut TestAppContext, child: &StopChild) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if child.exited() {
            return;
        }
        assert!(Instant::now() < deadline, "old PTY did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn auto_continue_goes_on_in_a_popped_out_window() {
    with_app(|cx, window| {
        // It echoes nothing, so only the test draws.
        let line = "echo ready& ping -n 600 127.0.0.1 >nul";
        let args = ["/d", "/q", "/c", line];
        let (pane, view, child) = popout_fixture_with_args(cx, window, Some("claude"), &args);
        let session = child.session.clone();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !view.read_with(cx, |view, _| view.visible_text().contains("ready")) {
            assert!(Instant::now() < deadline, "the program never started");
            std::thread::sleep(Duration::from_millis(20));
            show_output(cx, &session);
        }
        let edge = "─".repeat(20);
        let screen = format!("3 pending, 1 completed\r\n{edge}\r\n❯ \r\n{edge}\x1b[3;3H");
        session.process_probe_output(
            format!("\x1b]7501;state=idle\x07\x1b[?2004h\x1b[2J\x1b[H{screen}").as_bytes(),
        );
        session.clear_bell();
        show_output(cx, &session);
        let before = session.input_rev();
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.toggle_auto_continue(pane, cx);
                for _ in 0..10 {
                    app.tick(window, cx);
                }
                assert!(app.auto_continue_on(pane), "popping out switched it off");
            })
            .unwrap();
        assert_ne!(session.input_rev(), before, "it typed nothing");
        assert!(!session.has_submitted_turn());
        session.process_probe_output(b"continue");
        cx.executor()
            .advance_clock(Duration::from_millis(super::control_api::SUBMIT_DELAY_MS));
        show_output(cx, &session);
        assert!(session.has_submitted_turn(), "Enter never followed");
    });
}

#[test]
fn a_paused_reading_stays_with_a_popped_out_pane() {
    with_app(|cx, window| {
        let (pane, _view, _child) = popout_fixture(cx, window);
        window
            .update(cx, |app, window, cx| {
                let reading = super::PaneReading {
                    pieces: vec!["First.".into(), "Second.".into()],
                    next: 1,
                };
                app.readings.panes.insert(pane, reading);
                app.tick(window, cx);
                let kept = app.readings.panes.get(&pane).map(|reading| reading.next);
                assert_eq!(kept, Some(1), "it would start over");
            })
            .unwrap();
    });
}

#[test]
fn unrelated_app_updates_do_not_render_three_quiet_popouts() {
    with_app_drawing(true, |cx, window| {
        let fixtures: Vec<_> = (0..3).map(|_| popout_fixture(cx, window)).collect();
        cx.run_until_parked();
        super::POPOUT_TEST_RENDERS.with(|counts| counts.borrow_mut().clear());
        // Sixty independently flushed app updates, a one-minute 1 Hz workload.
        // GPUI's test effect loop renders only dirty windows. Count Render
        // calls there rather than forcing otherwise clean windows to draw.
        for tick in 0..60 {
            window
                .update(cx, |app, _, cx| {
                    app.sidebar_collapsed = tick % 2 == 0;
                    cx.notify();
                })
                .unwrap();
            cx.run_until_parked();
        }
        let counts: Vec<_> = fixtures
            .iter()
            .map(|(pane, _, _)| {
                super::POPOUT_TEST_RENDERS
                    .with(|counts| counts.borrow().get(pane).copied().unwrap_or(0))
            })
            .collect();
        eprintln!("popout renders for 60 unrelated updates (1 Hz equivalent): {counts:?}");
        assert_eq!(counts, [0, 0, 0]);
    });
}

#[test]
fn ctl_theme_startup_and_watched_choices_reach_a_popout_without_partial_changes() {
    use crate::file_watch::{FileWatch, test_backend::TestBackend};
    use muxel_core::control::ThemeChoice;
    use muxel_store::local_theme::{self as store, Selection};
    with_app(|cx, window| {
        let (_, view, _child) = popout_fixture(cx, window);
        let background =
            |cx: &TestAppContext| view.read_with(cx, |view, _| view.palette().background);
        let dir = muxel_store::data_dir().unwrap();
        let path = dir.join("desk.json");
        let backend = TestBackend::default();
        let (watch, signal) = FileWatch::start_with(|handler| backend.build(handler)).unwrap();
        let save = || {
            store::save(&Selection {
                revision: Uuid::new_v4(),
                choice: ThemeChoice::File {
                    path: path.clone(),
                    name: None,
                },
            })
            .unwrap();
        };
        let changed = |cx: &mut TestAppContext| {
            let event = notify::Event::new(notify::EventKind::Modify(
                notify::event::ModifyKind::Name(notify::event::RenameMode::To),
            ))
            .add_path(dir.join(store::FILE_NAME));
            backend.send(Ok(event));
            cx.run_until_parked();
        };
        window
            .update(cx, |app, _, cx| {
                app.set_theme("Tokyo Night".into(), cx);
                app.follow_file_watch(watch, signal, cx);
                save(); // The saved file has disappeared by startup.
                app.watch_local_theme(cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(backend.holds(&dir));
        assert_eq!(background(cx), 0x1a1b26);
        assert!(store::load().unwrap().is_some());
        let status = window
            .read_with(cx, |app, cx| app.local_theme.status(cx))
            .unwrap();
        assert_eq!(status["source"], "settings");
        assert!(status["warning"].is_string(), "{status}");

        let write = |color: &str| {
            let file = serde_json::json!({"themes":[{"name":"Tokyo Night","mode":"dark","colors":{"background":color}}]});
            std::fs::write(&path, file.to_string()).unwrap();
            save();
        };
        write("#123456");
        changed(cx);
        assert_eq!(background(cx), 0x123456);
        write("bad");
        changed(cx);
        assert_eq!(background(cx), 0x123456);
        write("#654321");
        changed(cx);
        assert_eq!(background(cx), 0x654321);
        store::clear().unwrap();
        changed(cx);
        assert_eq!(background(cx), 0x1a1b26);
        write("#112233");
        window
            .update(cx, |app, _, cx| {
                app.sync_local_theme(cx);
                app.set_theme("Tokyo Night".into(), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(background(cx), 0x1a1b26);
        assert!(store::load().unwrap().is_none());
    });
}

#[test]
fn popout_theme_updates_the_terminal_palette() {
    with_app(|cx, window| {
        let (_, view, _child) = popout_fixture(cx, window);
        assert_ne!(
            view.read_with(cx, |view, _| view.palette().background),
            0xff00ff
        );
        cx.update_global::<gpui_component::Theme, _>(|theme, _| {
            theme.colors.background = gpui::rgb(0xff00ff).into()
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.palette().background),
            0xff00ff
        );
    });
}

#[test]
fn popout_renders_its_title_status_close_confirmation_and_theme_updates() {
    with_app_drawing(true, |cx, window| {
        let (pane, view, _child) = popout_fixture_with_status(cx, window, Some("muse"));
        let (other, _, _other_child) = popout_fixture(cx, window);
        let draw = |cx: &mut TestAppContext| {
            cx.run_until_parked();
        };
        let reset = || super::POPOUT_TEST_RENDERS.with(|counts| counts.borrow_mut().clear());
        let count = |iid| {
            super::POPOUT_TEST_RENDERS
                .with(|counts| counts.borrow().get(&iid).copied().unwrap_or(0))
        };
        draw(cx);
        reset();
        view.update(cx, |view, cx| {
            view.session()
                .process_probe_output(b"\x1b]0;Updated popout title\x07");
            cx.notify();
        });
        draw(cx);
        assert_eq!(
            view.read_with(cx, |view, _| view.title()).as_deref(),
            Some("Updated popout title")
        );
        assert!(count(pane) > 0);
        assert_eq!(count(other), 0);

        for state in [
            muxel_core::muse::MuseState::Blocked,
            muxel_core::muse::MuseState::Working,
            muxel_core::muse::MuseState::Done,
        ] {
            // Recent title output already makes the pane Working. Start with
            // Blocked so each hook changes the public state; Working itself
            // is activity-derived rather than a sticky hook assertion.
            let expected = match state {
                muxel_core::muse::MuseState::Blocked => muxel_terminal::AgentStatus::Blocked,
                muxel_core::muse::MuseState::Working => muxel_terminal::AgentStatus::Working,
                muxel_core::muse::MuseState::Done => muxel_terminal::AgentStatus::Done,
                muxel_core::muse::MuseState::Idle => unreachable!(),
            };
            assert_ne!(view.read_with(cx, |view, _| view.status()), expected);
            reset();
            view.update(cx, |view, cx| {
                view.set_muse_hook_state(
                    &muxel_core::muse::MuseMetadata {
                        state,
                        ..Default::default()
                    },
                    cx,
                )
            });
            draw(cx);
            assert_eq!(view.read_with(cx, |view, _| view.status()), expected);
            assert!(count(pane) > 0, "missing status update {state:?}");
            assert_eq!(count(other), 0);
        }

        reset();
        window
            .update(cx, |app, _, cx| {
                app.confirm = Some(super::PendingConfirm {
                    title: "Close pane?".into(),
                    message: "Running".into(),
                    confirm_label: "Close".into(),
                    details: Vec::new(),
                    action: super::ConfirmAction::CloseBatch(vec![pane]),
                });
                cx.notify();
            })
            .unwrap();
        draw(cx);
        assert!(count(pane) > 0);
        assert_eq!(count(other), 0);
        reset();
        window
            .update(cx, |app, _, cx| {
                app.confirm.as_mut().unwrap().message = "Updated close reason".into();
                cx.notify();
            })
            .unwrap();
        draw(cx);
        assert!(count(pane) > 0);
        assert_eq!(count(other), 0);
        for action in [
            super::ConfirmAction::CloseBatch(vec![pane, other]),
            super::ConfirmAction::SaveEditorBeforeClose {
                iid: pane,
                rest: vec![other],
            },
        ] {
            reset();
            window
                .update(cx, |app, _, cx| {
                    app.confirm.as_mut().unwrap().action = action;
                    cx.notify();
                })
                .unwrap();
            draw(cx);
            assert!(count(pane) > 0, "changed alternative button must render");
            assert_eq!(count(other), 0);
        }
        reset();
        window
            .update(cx, |app, _, cx| app.cancel_confirm(cx))
            .unwrap();
        draw(cx);
        assert!(count(pane) > 0);
        assert_eq!(count(other), 0);

        // Its Auto switch.
        reset();
        window
            .update(cx, |app, _, cx| app.toggle_auto_continue(pane, cx))
            .unwrap();
        draw(cx);
        assert!(count(pane) > 0);
        assert_eq!(count(other), 0);

        reset();
        cx.update_global::<gpui_component::Theme, _>(|theme, _| theme.radius_lg = gpui::px(9.0));
        draw(cx);
        assert!(
            count(pane) > 0 && count(other) > 0,
            "theme changes must reach every popout"
        );
    });
}

fn secondary_fixture(
    cx: &mut TestAppContext,
    window: impl MainWindow,
) -> (Uuid, gpui::AnyWindowHandle) {
    let project = window.update_app(cx, |app, window, cx| {
        let root = muxel_store::data_dir().unwrap().join("secondary-project");
        std::fs::create_dir_all(&root).unwrap();
        let project = app.workspace.add_project(Project::new("secondary", root));
        let display = cx.displays().into_iter().next().expect("test display");
        app.open_project_on_monitor(project, display.id(), display.uuid().unwrap(), window, cx);
        // Selecting it again before the new window arrives mustn't also
        // bring it back into the main window.
        app.select_project(project, window, cx);
        assert_ne!(app.workspace.active_project, Some(project));
        project
    });
    cx.run_until_parked();
    let handle = window.read_app(cx, |app, _| {
        assert!(app.workspace.project_windows.contains_key(&project));
        app.secondary_windows
            .iter()
            .find(|secondary| secondary.pid == project)
            .expect("production open installed secondary window")
            .handle
    });
    (project, handle)
}

#[test]
fn actual_popout_lifecycle_workspace_switch_closes_windows_and_preserves_target_workspace() {
    with_app(|cx, window| {
        let (pane, _view, child) = popout_fixture(cx, window);
        let (_, secondary) = secondary_fixture(cx, window);
        let popup = window
            .read_with(cx, |app, _| app.popouts[&pane].window)
            .unwrap();
        let next = Uuid::new_v4();
        let next_project = window
            .update(cx, |app, window, cx| {
                let previous = Uuid::new_v4();
                app.current_workspace = Some(previous);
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
                let project = target.add_project(Project::new("target project", root));
                muxel_store::save_workspace_to(
                    &muxel_store::workspace_doc_path(next).unwrap(),
                    &target,
                )
                .unwrap();
                // The production observer must not borrow MuxelApp again while
                // enter_workspace is still tearing down the old window owners.
                app.enter_workspace(next, window, cx);
                assert_eq!(app.current_workspace, Some(next));
                project
            })
            .unwrap();
        cx.run_until_parked();
        assert!(popup.read_with(cx, |_, _| ()).is_err());
        assert!(secondary.update(cx, |_, _, _| ()).is_err());
        window
            .read_with(cx, |app, _| {
                assert_eq!(app.current_workspace, Some(next));
                assert!(app.workspace.project(next_project).is_some());
                assert!(app.workspace.instance(pane).is_none());
                assert!(app.popouts.is_empty());
                assert!(app.terminals.is_empty());
                assert!(app.secondary_windows.is_empty());
                assert!(app.workspace.project_windows.is_empty());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn actual_popout_lifecycle_dev_console_close_does_not_reenter_the_borrowed_app() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| app.open_dev_console(cx))
            .unwrap();
        cx.run_until_parked();
        let console = window
            .read_with(cx, |app, _| {
                app.dev_console_window.expect("dev console opened")
            })
            .unwrap();
        window
            .update(cx, |app, _, cx| app.toggle_dev_console(cx))
            .unwrap();
        cx.run_until_parked();
        assert!(console.read_with(cx, |_, _| ()).is_err());
        window
            .read_with(cx, |app, _| assert!(app.dev_console_window.is_none()))
            .unwrap();
    });
}

#[test]
fn actual_popout_lifecycle_bring_project_to_main_cleans_up_secondary_window() {
    with_app(|cx, window| {
        let (project, secondary) = secondary_fixture(cx, window);
        window
            .update(cx, |app, _, cx| app.bring_project_to_main(project, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(secondary.update(cx, |_, _, _| ()).is_err());
        window
            .read_with(cx, |app, _| {
                assert!(app.secondary_windows.is_empty());
                assert!(!app.workspace.project_windows.contains_key(&project));
                assert_eq!(app.workspace.active_project, Some(project));
                assert!(app.workspace.project(project).is_some());
            })
            .unwrap();
    });
}

#[test]
fn actual_popout_lifecycle_old_console_close_keeps_replacement_window() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| app.open_dev_console(cx))
            .unwrap();
        cx.run_until_parked();
        let closed = window
            .update(cx, |app, _, cx| {
                let closed = app.dev_console_window.unwrap();
                app.toggle_dev_console(cx);
                app.open_dev_console(cx);
                closed
            })
            .unwrap();
        cx.run_until_parked();
        let replacement = window
            .read_with(cx, |app, _| app.dev_console_window.unwrap())
            .unwrap();
        assert!(closed.read_with(cx, |_, _| ()).is_err());
        assert!(replacement.read_with(cx, |_, _| ()).is_ok());
    });
}

#[test]
fn pressing_f12_twice_before_the_console_opens_leaves_no_extra_window() {
    with_app(|cx, window| {
        let before = cx.update(|cx| cx.windows().len());
        window
            .update(cx, |app, _, cx| {
                app.toggle_dev_console(cx);
                app.toggle_dev_console(cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), before);
        window
            .read_with(cx, |app, _| assert!(app.dev_console_window.is_none()))
            .unwrap();
    });
}

#[test]
fn actual_popout_lifecycle_window_close_still_kills_owned_terminal() {
    with_app(|cx, window| {
        let (pane, _view, child) = popout_fixture(cx, window);
        let popup = window
            .read_with(cx, |app, _| app.popouts[&pane].window)
            .unwrap();
        popup
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(!app.popouts.contains_key(&pane));
                assert!(app.workspace.instance(pane).is_none());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn actual_popout_lifecycle_close_runs_observer_after_app_update_and_kills_pty() {
    with_app(|cx, window| {
        let (pane, _view, child) = popout_fixture(cx, window);
        let popup = window
            .read_with(cx, |app, _| app.popouts.get(&pane).unwrap().window)
            .unwrap();
        let closed = Rc::new(Cell::new(0));
        let returned_from_close = Rc::new(Cell::new(false));
        cx.update(|cx| {
            let closed = closed.clone();
            let returned_from_close = returned_from_close.clone();
            cx.on_window_closed(move |_, id| {
                if id == gpui::AnyWindowHandle::from(popup).window_id() {
                    assert!(
                        returned_from_close.get(),
                        "observer ran inside close_instance_inner"
                    );
                    closed.set(closed.get() + 1);
                }
            })
            .detach();
        });
        // This is the production method and production MuxelApp close observer.
        // Inline removal re-enters the borrowed app here and panics on GPUI.
        window
            .update(cx, |app, _, cx| {
                app.close_instance_inner(pane, "lifecycle test", cx);
                returned_from_close.set(true);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(closed.get(), 1);
        assert!(popup.read_with(cx, |_, _| ()).is_err());
        window
            .read_with(cx, |app, _| {
                assert!(!app.popouts.contains_key(&pane));
                assert!(!app.terminals.contains_key(&pane));
                assert!(app.workspace.instance(pane).is_none());
            })
            .unwrap();
        wait_for_exit(cx, &child);
    });
}

#[test]
fn actual_popout_lifecycle_restart_kills_old_pty_and_installs_one_docked_replacement() {
    with_app(|cx, window| {
        let (pane, _old_view, child) = popout_fixture(cx, window);
        let old_session = child.session.clone();
        let popup = window
            .read_with(cx, |app, _| app.popouts.get(&pane).unwrap().window)
            .unwrap();
        window
            .update(cx, |app, window, cx| app.restart_agent(pane, window, cx))
            .unwrap();
        wait_for_exit(cx, &child);
        window
            .read_with(cx, |app, _| {
                assert!(
                    !app.popouts.contains_key(&pane),
                    "restart must not leave the old popout owner"
                );
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let replacement = window
                .read_with(cx, |app, cx| {
                    let instance = app
                        .workspace
                        .instance(pane)
                        .expect("restart retained metadata");
                    assert!(
                        app.workspace
                            .project(instance.project_id)
                            .and_then(|project| project.layout.as_ref())
                            .is_some_and(|layout| layout.find_path(pane).is_some()),
                        "replacement must be docked in the project layout"
                    );
                    app.terminals
                        .get(&pane)
                        .map(|view| view.read(cx).session().clone())
                })
                .unwrap();
            if let Some(replacement) = replacement {
                let _replacement = StopChild::new(replacement.clone());
                assert_ne!(replacement.id, old_session.id);
                assert!(popup.read_with(cx, |_, _| ()).is_err());
                break;
            }
            assert!(Instant::now() < deadline, "replacement was not installed");
            std::thread::sleep(Duration::from_millis(10));
        }
    });
}

/// Put the agent in `pane` into `state` and run the status tick: the card it has
/// after that.
fn card_after(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    pane: Uuid,
    view: &Entity<TerminalView>,
    state: muxel_core::muse::MuseState,
) -> Option<(Uuid, super::NotifKind)> {
    view.update(cx, |view, cx| {
        // Working is what the output says, more than the hook.
        view.session().process_probe_output(b"\x1b]0;Agent\x07");
        let metadata = muxel_core::muse::MuseMetadata {
            state,
            ..Default::default()
        };
        view.set_muse_hook_state(&metadata, cx);
    });
    cx.run_until_parked();
    main.update(cx, |app, window, cx| {
        app.tick(window, cx);
        let card = app.notifications.iter().find(|n| n.instance == Some(pane));
        card.map(|n| (n.id, n.kind))
    })
    .unwrap()
}

/// The chime that is due `after` from now, with every agent asking something.
fn chime_after(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    sound: muxel_core::sound_alert::AlertSound,
    after: Duration,
) -> Option<muxel_core::sound_alert::AlertSound> {
    main.update(cx, |app, _, _| {
        app.alert_gate.due(|_| Some(sound), Instant::now() + after)
    })
    .unwrap()
}

/// A popped-out agent, whose main window is in front, and no tick but the test's.
fn popped_out_agent(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
) -> (Uuid, Entity<TerminalView>, StopChild) {
    let (pane, view, child) = popout_fixture_with_status(cx, main, Some("muse"));
    main.update(cx, |app, window, _| {
        app._status_timer = gpui::Task::ready(());
        app.notifications_enabled = false;
        app.settings.sound_volume = 0;
        // Not a shell, so it chimes.
        app.workspace.instance_mut(pane).unwrap().program = Some("agent".into());
        window.activate_window();
    })
    .unwrap();
    cx.run_until_parked();
    (pane, view, child)
}

/// Its own window in front is what counts as looking at it, and not the main one.
#[test]
fn a_popped_out_agent_alerts_once_until_its_window_is_in_front() {
    use super::NotifKind::{Blocked, Done};
    use muxel_core::muse::MuseState;
    use muxel_core::sound_alert::AlertSound;
    with_app(|cx, main| {
        let (pane, view, _child) = popped_out_agent(cx, main);
        let to_front = |cx: &mut TestAppContext, popout: bool| {
            let popout = main
                .read_with(cx, |app, _| {
                    popout.then(|| gpui::AnyWindowHandle::from(app.popouts[&pane].window))
                })
                .unwrap();
            cx.update_window(popout.unwrap_or(main.into()), |_, window, _| {
                window.activate_window()
            })
            .unwrap();
            cx.run_until_parked();
        };
        assert_eq!(card_after(cx, main, pane, &view, MuseState::Working), None);
        let asked = card_after(cx, main, pane, &view, MuseState::Blocked);
        assert_eq!(asked.map(|(_, kind)| kind), Some(Blocked));
        let chime = chime_after(cx, main, AlertSound::Blocked, Duration::from_secs(1));
        assert_eq!(chime, Some(AlertSound::Blocked));

        // The same question, docked and in a window of its own again.
        main.update(cx, |app, _, cx| app.redock_popout(pane, cx))
            .unwrap();
        let docked = card_after(cx, main, pane, &view, MuseState::Blocked);
        assert_eq!(docked, asked);
        main.update(cx, |app, window, cx| app.pop_out_instance(pane, window, cx))
            .unwrap();
        to_front(cx, false);
        let again = card_after(cx, main, pane, &view, MuseState::Blocked);
        assert_eq!(again, asked);

        to_front(cx, true);
        for state in [MuseState::Blocked, MuseState::Working, MuseState::Blocked] {
            assert_eq!(card_after(cx, main, pane, &view, state), None, "{state:?}");
        }
        let chime = chime_after(cx, main, AlertSound::Blocked, Duration::from_secs(60));
        assert_eq!(chime, None);

        to_front(cx, false);
        let mut done = None;
        for _ in 0..2 {
            assert_eq!(card_after(cx, main, pane, &view, MuseState::Working), None);
            done = card_after(cx, main, pane, &view, MuseState::Done);
            assert_eq!(done.map(|(_, kind)| kind), Some(Done));
        }
        let (card, _) = done.unwrap();
        main.update(cx, |app, window, cx| {
            app.open_notification(card, window, cx)
        })
        .unwrap();
        cx.run_until_parked();
        let popout: gpui::AnyWindowHandle = main
            .read_with(cx, |app, _| app.popouts[&pane].window.into())
            .unwrap();
        assert_eq!(cx.update(|cx| cx.active_window()), Some(popout));
    });
}

/// It says how it failed, and nothing more once it's docked.
#[test]
fn a_popped_out_program_that_fails_does_not_say_it_finished() {
    with_app(|cx, main| {
        let args = ["/d", "/q", "/c", "set /p line=&exit 7"];
        let (pane, view, child) = popout_fixture_with_args(cx, main, None, &args);
        main.update(cx, |app, window, _| {
            app._status_timer = gpui::Task::ready(());
            app.notifications_enabled = false;
            window.activate_window();
        })
        .unwrap();
        child.session.write_input(b"\r");
        wait_for_exit(cx, &child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !view.read_with(cx, |view, _| view.exited()) {
            assert!(Instant::now() < deadline, "the pane didn't see the exit");
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        main.update(cx, |app, window, cx| {
            let told = |app: &MuxelApp| -> Vec<String> {
                let cards = app.notifications.iter();
                cards
                    .map(|n| format!("{} {}", n.title, n.subtitle))
                    .collect()
            };
            app.tick(window, cx);
            let failed = told(app);
            assert_eq!(failed.len(), 1, "{failed:?}");
            assert!(failed[0].contains("exited unexpectedly"), "{failed:?}");
            app.redock_popout(pane, cx);
            app.tick(window, cx);
            assert_eq!(told(app), failed);
        })
        .unwrap();
    });
}

/// What it was waiting for when muxel ended is no news after the restart.
#[test]
fn a_popped_out_agent_that_was_restored_does_not_alert_again() {
    with_app(|cx, main| {
        let (pane, view, _child) = popped_out_agent(cx, main);
        main.update(cx, |app, _, _| {
            let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
            activity.observe(None, muxel_core::AgentActivityState::Blocked, 1);
        })
        .unwrap();
        let state = muxel_core::muse::MuseState::Blocked;
        assert_eq!(card_after(cx, main, pane, &view, state), None);
    });
}

/// A pane in `project`'s layout that prints `ready` once its shell is up and
/// then waits on `more`, its terminal made and focused in `window`.
pub(super) fn focused_pane(
    app: &Entity<MuxelApp>,
    project: Uuid,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> (Uuid, Entity<TerminalView>) {
    let mut instance = Instance::shell(project);
    instance.program = Some("cmd.exe".into());
    instance.args = ["/d", "/q", "/c", "echo ready&more"]
        .map(String::from)
        .to_vec();
    let pane = instance.id;
    let spec = CommandSpec::program("cmd.exe", instance.args.clone());
    let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn fixture");
    let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
    app.update(cx, |app, _| {
        app.workspace.project_mut(project).unwrap().layout = Some(muxel_core::PaneNode::leaf(pane));
        app.workspace.add_instance(instance);
        app.terminals.insert(pane, view.clone());
        app.active_instance = Some(pane);
    });
    let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
    window.focus(&focus, cx);
    (pane, view)
}

/// Keys a dialog keeps from the terminal under it: a letter, and Tab and
/// Shift+Tab, which the app binds as actions that run ahead of any key
/// listener.
const DIALOG_KEYS: [&str; 3] = ["x", "tab", "shift-tab"];

/// The app's own keymap, so Tab and Shift+Tab are the `Terminal` context's
/// SendTab and SendBackTab, as they are in the app.
fn app_keymap(cx: &mut TestAppContext) {
    cx.update(|cx| super::install_keybindings(&muxel_core::Settings::default(), cx));
}

/// Which of [`DIALOG_KEYS`], each typed into `window`, reached `view`'s
/// terminal.
fn types_into(
    cx: &mut TestAppContext,
    window: gpui::AnyWindowHandle,
    view: &Entity<TerminalView>,
) -> Vec<&'static str> {
    let session = view.read_with(cx, |view, _| view.session().clone());
    let mut typed = Vec::new();
    for keys in DIALOG_KEYS {
        let before = session.input_rev();
        cx.simulate_keystrokes(window, keys);
        cx.run_until_parked();
        if session.input_rev() != before {
            typed.push(keys);
        }
    }
    typed
}

/// Past the first-run screens, so the main window draws the active project.
fn showing_a_project(cx: &mut TestAppContext, window: impl MainWindow) -> Uuid {
    window.update_app(cx, |app, _, _| {
        app.show_terms = false;
        app.show_workspace_selector = false;
        app.current_workspace = Some(Uuid::new_v4());
        let root = muxel_store::data_dir().unwrap().join("dialog-project");
        std::fs::create_dir_all(&root).unwrap();
        let project = app.workspace.add_project(Project::new("dialogs", root));
        app.workspace.active_project = Some(project);
        project
    })
}

/// A confirm or the Quit question over the focused terminal takes the keys:
/// none reaches the terminal, and Escape cancels the dialog.
#[test]
fn a_dialog_keeps_keys_from_the_terminal_under_it() {
    with_app_drawing(true, |cx, window| {
        app_keymap(cx);
        let app = window.entity(&*cx).unwrap();
        let project = showing_a_project(cx, window);
        let main: gpui::AnyWindowHandle = window.into();
        let (_, view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, main, &view),
            DIALOG_KEYS,
            "the focused terminal takes keys"
        );

        window
            .update(cx, |app, _, cx| {
                let action = super::ConfirmAction::DeleteProject(project);
                app.request_confirm("Remove project?", "", "Remove", action, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, main, &view),
            Vec::<&str>::new(),
            "keys reached the terminal under the confirm"
        );
        cx.simulate_keystrokes(main, "escape");
        assert!(
            window
                .read_with(cx, |app, _| app.confirm.is_none())
                .unwrap()
        );

        window
            .update(cx, |app, _, cx| {
                app.show_quit_confirm = true;
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, main, &view),
            Vec::<&str>::new(),
            "keys reached the terminal under the Quit question"
        );
        cx.simulate_keystrokes(main, "escape");
        assert!(
            !window
                .read_with(cx, |app, _| app.show_quit_confirm)
                .unwrap()
        );
        assert_eq!(
            types_into(cx, main, &view),
            DIALOG_KEYS,
            "the terminal takes keys again"
        );
    });
}

/// The confirm about a pane in a project's own window shows there, and keeps
/// that window's keys from the pane.
#[test]
fn a_dialog_in_a_project_window_keeps_keys_from_its_terminal() {
    with_app_drawing(true, |cx, window| {
        app_keymap(cx);
        let app = window.entity(&*cx).unwrap();
        showing_a_project(cx, window);
        let (project, secondary) = secondary_fixture(cx, window);
        let (pane, view) = cx
            .update_window(secondary, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, secondary, &view),
            DIALOG_KEYS,
            "the focused terminal takes keys"
        );

        window
            .update(cx, |app, _, cx| {
                let action = super::ConfirmAction::CloseBatch(vec![pane]);
                app.request_confirm("Close pane?", "", "Close", action, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, secondary, &view),
            Vec::<&str>::new(),
            "keys reached the terminal under the confirm"
        );
        cx.simulate_keystrokes(secondary, "escape");
        assert!(
            window
                .read_with(cx, |app, _| app.confirm.is_none())
                .unwrap()
        );
    });
}

/// A popped-out pane's close confirm keeps the pop-out's keys from the pane.
#[test]
fn a_popouts_close_confirm_keeps_keys_from_its_terminal() {
    with_app_drawing(true, |cx, window| {
        app_keymap(cx);
        let (pane, view, _child) = popout_fixture(cx, window);
        let popout: gpui::AnyWindowHandle = window
            .read_with(cx, |app, _| app.popouts[&pane].window)
            .unwrap()
            .into();
        cx.update_window(popout, |_, window, cx| {
            let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&focus, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, popout, &view),
            DIALOG_KEYS,
            "the focused terminal takes keys"
        );

        window
            .update(cx, |app, _, cx| {
                let action = super::ConfirmAction::CloseBatch(vec![pane]);
                app.request_confirm("Close pane?", "", "Close", action, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, popout, &view),
            Vec::<&str>::new(),
            "keys reached the terminal under the confirm"
        );
        cx.simulate_keystrokes(popout, "escape");
        cx.run_until_parked();
        assert!(
            window
                .read_with(cx, |app, _| app.confirm.is_none())
                .unwrap()
        );
    });
}

/// What the walk below leaves to the dialog rule's own answer instead of
/// pressing, and whether the rule keeps it. Pressed for real, each would
/// reach outside the test (the microphone or speaker). Quit and NewWindow are
/// pressed through real dispatch with harmless global handlers registered.
fn left_to_the_rule(action: &dyn gpui::Action) -> Option<bool> {
    let outside: [&dyn gpui::Action; 4] = [
        &super::ToggleSpeechToText,
        &super::HoldSpeechToText,
        &super::ReadAloud,
        &super::ReadAloudRestart,
    ];
    outside
        .iter()
        .any(|other| action.partial_eq(*other))
        .then_some(true)
}

/// A key the app binds, as `simulate_keystrokes` types it: the actions it runs
/// in one context or another and, for a key the walk doesn't press, whether
/// the rule keeps it.
type BoundKeys = std::collections::BTreeMap<String, (Vec<&'static str>, Option<bool>)>;

fn bound_keys(cx: &mut TestAppContext) -> BoundKeys {
    cx.update(|cx| {
        let mut keys = BoundKeys::new();
        for binding in cx.key_bindings().borrow().bindings() {
            let typed = binding
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.inner().unparse(cx.platform_info().os))
                .collect::<Vec<_>>()
                .join(" ");
            let (actions, left) = keys.entry(typed).or_default();
            actions.push(binding.action().name());
            *left = left.or(left_to_the_rule(binding.action()));
        }
        keys
    })
}

/// The first line pushed into each pane's scrollback before the walk.
const FIRST_LINE: &str = "scrollback line 01";

/// What a key pressed under a dialog must leave as it was.
#[derive(PartialEq)]
struct Untouched {
    /// Input written to the pane under the dialog.
    input: u64,
    /// Its scrollback still holds [`FIRST_LINE`].
    scrollback: bool,
    /// Every project's panes, tabs and splits, the pop-outs, and the windows.
    panes: String,
    /// Overlay flags, toggles, zoom and global-action counters a bound action
    /// can change.
    overlays: String,
    active: Option<Uuid>,
    focus: Option<gpui::FocusHandle>,
    dialog: bool,
}

fn untouched(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: gpui::AnyWindowHandle,
    view: &Entity<TerminalView>,
    new_window_fired: &Cell<usize>,
) -> Untouched {
    cx.update_window(window, |_, window, cx| {
        let view = view.read(cx);
        let app = app.read(cx);
        let layouts: Vec<_> = app
            .workspace
            .projects
            .iter()
            .map(|project| (project.id, project.layout.clone()))
            .collect();
        let instances: Vec<Uuid> = app.workspace.instances.iter().map(|i| i.id).collect();
        let mut shown: Vec<Uuid> = app
            .terminals
            .keys()
            .chain(app.editors.keys())
            .chain(app.popouts.keys())
            .copied()
            .collect();
        shown.sort();
        let mut sec_sidebars: Vec<Uuid> = app.secondary_sidebar_shown.iter().copied().collect();
        sec_sidebars.sort();
        Untouched {
            input: view.session().input_rev(),
            scrollback: view.recent_text(1000).contains(FIRST_LINE),
            panes: format!(
                "{layouts:?} {instances:?} {shown:?} {} windows",
                cx.windows().len()
            ),
            overlays: format!(
                "keys={} settings={} palette={} find={} term_search={} broadcast={} view={:?} sidebar={} sec_sidebars={sec_sidebars:?} wt={} dev={} zoom={} new_win={}",
                app.show_keys,
                app.show_settings,
                app.show_search_palette,
                app.show_find_panel,
                app.term_search.is_some(),
                app.broadcasting,
                app.main_view,
                app.sidebar_collapsed,
                app.use_worktree,
                app.dev_console_window.is_some(),
                app.settings.zoom.to_bits(),
                new_window_fired.get(),
            ),
            active: app.active_instance,
            focus: window.focused(cx),
            dialog: app.dialog_shown_in(window, cx),
        }
    })
    .unwrap()
}

fn what_changed(before: &Untouched, after: &Untouched) -> Vec<&'static str> {
    [
        ("input reached the pane", before.input != after.input),
        ("scrollback cleared", before.scrollback != after.scrollback),
        (
            "a pane or window opened, closed or moved",
            before.panes != after.panes,
        ),
        (
            "an overlay or app state changed",
            before.overlays != after.overlays,
        ),
        ("another pane became active", before.active != after.active),
        ("the keyboard moved", before.focus != after.focus),
        ("the dialog went", before.dialog != after.dialog),
    ]
    .into_iter()
    .filter_map(|(what, changed)| changed.then_some(what))
    .collect()
}

/// Names what was in hand if it panics. On code that lets a key act under a
/// dialog, what the key runs can panic, and the panic alone wouldn't say
/// which key, or which dialog, it was.
struct Pressing(String);

impl Drop for Pressing {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("panicked pressing {}", self.0);
        }
    }
}

/// Press every key the app binds in `window` while it shows a dialog over
/// `view`'s pane; `restore` puts the dialog and keyboard back after a key
/// that moved them. What each key did, as `keys (actions): what`.
fn walk_the_keymap(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: gpui::AnyWindowHandle,
    view: &Entity<TerminalView>,
    quit_fired: &Cell<usize>,
    new_window_fired: &Cell<usize>,
    restore: &dyn Fn(&mut TestAppContext),
) -> Vec<String> {
    let quit_name = gpui::Action::name(&super::Quit);
    let mut acted = Vec::new();
    for (keys, (actions, left)) in bound_keys(cx) {
        // Escape cancels the dialog, as the tests above see.
        if keys == "escape" {
            continue;
        }
        let what = match left {
            Some(kept) => {
                let held = cx
                    .update_window(window, |_, window, cx| {
                        let event = gpui::KeystrokeEvent {
                            keystroke: gpui::Keystroke::parse_with_os(&keys, cx.platform_info().os)
                                .unwrap(),
                            input_preference: gpui::InputPreference::KeyBindings,
                            action: None,
                            context_stack: window.context_stack(),
                        };
                        app.update(cx, |app, cx| app.dialog_keystroke(&event, window, cx))
                    })
                    .unwrap();
                if held == kept {
                    continue;
                }
                vec![if kept { "not kept" } else { "kept" }]
            }
            None => {
                let before = untouched(cx, app, window, view, new_window_fired);
                let quits_before = quit_fired.get();
                let is_quit = actions.contains(&quit_name);
                let pressing = Pressing(format!("{keys} ({})", actions.join(", ")));
                cx.simulate_keystrokes(window, &keys);
                cx.run_until_parked();
                drop(pressing);
                let mut what =
                    what_changed(&before, &untouched(cx, app, window, view, new_window_fired));
                let quits_after = quit_fired.get();
                if is_quit && quits_after != quits_before + 1 {
                    what.push("Quit did not dispatch");
                } else if !is_quit && quits_after != quits_before {
                    what.push("Quit dispatched unexpectedly");
                }
                if what.is_empty() {
                    continue;
                }
                restore(cx);
                what
            }
        };
        acted.push(format!(
            "{keys} ({}): {}",
            actions.join(", "),
            what.join(", ")
        ));
    }
    acted
}

/// An agent preset that runs `more`, so an agent a key opens is one more
/// pane the walk sees, not a real agent.
fn more_preset() -> muxel_core::AgentPreset {
    muxel_core::AgentPreset {
        name: "more".into(),
        program: Some("cmd.exe".into()),
        args: ["/d", "/q", "/c", "more"].map(String::from).to_vec(),
        ..muxel_core::AgentPreset::cmd()
    }
}

/// Give `view` a screen of scrollback, once its shell has printed its `ready`
/// marker and the terminal view has drained it onto the grid.
fn with_scrollback(cx: &mut TestAppContext, view: &Entity<TerminalView>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        if view.read_with(cx, |view, _| view.recent_text(100).contains("ready")) {
            break;
        }
        assert!(Instant::now() < deadline, "terminal PTY never became ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    let lines: String = (1..=60)
        .map(|n| format!("scrollback line {n:02}\r\n"))
        .collect();
    view.update(cx, |view, _| {
        view.session().process_probe_output(lines.as_bytes())
    });
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.recent_text(1000).contains(FIRST_LINE)));
}

/// While a window shows a dialog, no key the app binds does anything but the
/// two it means to: Escape cancels the dialog and the key bound to Quit
/// passes. Every binding is pressed under each dialog in each kind of window,
/// over a focused pane and with nothing focused, and must leave the pane's
/// input and scrollback, every pane and window, the keyboard and the dialog
/// as they were. The main window holds the app inside a `Root`, as muxel
/// opens it, so what a key opens there draws as it would in the app.
#[test]
fn no_key_binding_acts_under_a_dialog() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        let quit_fired = Rc::new(Cell::new(0usize));
        let new_window_fired = Rc::new(Cell::new(0usize));
        cx.update(|cx| {
            let quit_fired = quit_fired.clone();
            cx.on_action(move |_: &super::Quit, _| {
                quit_fired.set(quit_fired.get() + 1);
            });
            let new_window_fired = new_window_fired.clone();
            cx.on_action(move |_: &super::NewWindow, _| {
                new_window_fired.set(new_window_fired.get() + 1);
            });
        });
        let app = window.app.clone();
        let project = showing_a_project(cx, window.clone());
        window.update_app(cx, |app, _, _| {
            app.presets = vec![more_preset()];
            app.current_preset = 0;
        });
        let main = window.handle();
        let (main_pane, main_view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        let (other, secondary) = secondary_fixture(cx, window.clone());
        let (other_pane, other_view) = cx
            .update_window(secondary, |_, window, cx| {
                focused_pane(&app, other, window, cx)
            })
            .unwrap();
        let (popped, popped_view, _child) = popout_fixture_with_args(
            cx,
            window.clone(),
            None,
            &["/d", "/q", "/c", "echo ready&more"],
        );
        let popout: gpui::AnyWindowHandle = app
            .read_with(cx, |app, _| app.popouts[&popped].window)
            .into();
        for view in [&main_view, &other_view, &popped_view] {
            with_scrollback(cx, view);
        }
        let confirm = |about: super::ConfirmAction| {
            move |app: &mut MuxelApp, cx: &mut gpui::Context<MuxelApp>| {
                app.request_confirm("Dialog", "", "Go", about.clone(), cx)
            }
        };
        let quit = |app: &mut MuxelApp, cx: &mut gpui::Context<MuxelApp>| {
            app.show_quit_confirm = true;
            cx.notify();
        };
        type Show = Box<dyn Fn(&mut MuxelApp, &mut gpui::Context<MuxelApp>)>;
        /// A dialog to show over `window`, and the pane its keys would reach.
        struct Case<'a> {
            name: &'a str,
            window: gpui::AnyWindowHandle,
            pane: Uuid,
            view: &'a Entity<TerminalView>,
            show: Show,
            focused: bool,
        }
        let cases = [
            Case {
                name: "main, confirm",
                window: main,
                pane: main_pane,
                view: &main_view,
                show: Box::new(confirm(super::ConfirmAction::DeleteProject(project))),
                focused: true,
            },
            Case {
                name: "main, confirm, nothing focused",
                window: main,
                pane: main_pane,
                view: &main_view,
                show: Box::new(confirm(super::ConfirmAction::DeleteProject(project))),
                focused: false,
            },
            Case {
                name: "main, Quit question",
                window: main,
                pane: main_pane,
                view: &main_view,
                show: Box::new(quit),
                focused: true,
            },
            Case {
                name: "project window, confirm",
                window: secondary,
                pane: other_pane,
                view: &other_view,
                show: Box::new(confirm(super::ConfirmAction::CloseBatch(vec![other_pane]))),
                focused: true,
            },
            Case {
                name: "pop-out, confirm",
                window: popout,
                pane: popped,
                view: &popped_view,
                show: Box::new(confirm(super::ConfirmAction::CloseBatch(vec![popped]))),
                focused: true,
            },
        ];
        let mut acted = Vec::new();
        for Case {
            name: case,
            window: handle,
            pane,
            view,
            show,
            focused,
        } in &cases
        {
            let restore = |cx: &mut TestAppContext| {
                window.update_app(cx, |app, _, cx| {
                    app.active_instance = Some(*pane);
                    if app.confirm.is_none() && !app.show_quit_confirm {
                        show(app, cx);
                    }
                });
                cx.run_until_parked();
                cx.update_window(*handle, |_, window, cx| {
                    if *focused {
                        let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
                        window.focus(&focus, cx);
                    } else {
                        window.blur(cx);
                    }
                })
                .unwrap();
                cx.run_until_parked();
            };
            restore(cx);
            let _case = Pressing(format!("every key under the dialog of \"{case}\""));
            acted.extend(
                walk_the_keymap(
                    cx,
                    &app,
                    *handle,
                    view,
                    &quit_fired,
                    &new_window_fired,
                    &restore,
                )
                .into_iter()
                .map(|line| format!("{case}: {line}")),
            );
            if !focused {
                cx.simulate_keystrokes(*handle, "escape");
                cx.run_until_parked();
                assert!(
                    app.read_with(cx, |app, _| app.confirm.is_none()),
                    "{case}: Escape did not cancel the blurred dialog"
                );
                let rooted = cx
                    .update_window(*handle, |_, window, cx| {
                        app.read(cx).focus_handle.contains_focused(window, cx)
                    })
                    .unwrap();
                assert!(rooted, "{case}: dismissing a blurred dialog left no focus");
            } else {
                window.update_app(cx, |app, _, cx| {
                    app.show_quit_confirm = false;
                    app.cancel_confirm(cx);
                });
                cx.run_until_parked();
            }
        }
        assert!(
            acted.is_empty(),
            "keys acted under a dialog:\n{}",
            acted.join("\n")
        );
    });
}

/// The first key of a two-key binding, typed on a focused terminal, waits for
/// the second. With none, gpui replays it to the terminal once its one-second
/// wait runs out, without calling keystroke interceptors; under a dialog
/// raised meanwhile, it must not reach the terminal.
#[test]
fn a_replayed_pending_key_does_not_reach_the_pane_under_a_dialog() {
    with_app_drawing(true, |cx, window| {
        app_keymap(cx);
        cx.update(|cx| {
            cx.bind_keys([gpui::KeyBinding::new("a b", super::ToggleSidebar, None)]);
        });
        let app = window.entity(&*cx).unwrap();
        let project = showing_a_project(cx, window);
        let main: gpui::AnyWindowHandle = window.into();
        let (_, view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        let session = view.read_with(cx, |view, _| view.session().clone());
        let replayed = |cx: &mut TestAppContext, dialog: bool| {
            let before = session.input_rev();
            cx.simulate_keystrokes(main, "a");
            assert_eq!(
                session.input_rev(),
                before,
                "`a` waits for the `b` of `a b`"
            );
            if dialog {
                window
                    .update(cx, |app, _, cx| {
                        app.show_quit_confirm = true;
                        cx.notify();
                    })
                    .unwrap();
            }
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.run_until_parked();
            session.input_rev() != before
        };
        assert!(
            replayed(cx, false),
            "with no dialog the waiting key reaches the terminal"
        );
        assert!(
            !replayed(cx, true),
            "a replayed pending key reached the terminal under the dialog"
        );
    });
}

/// The same on the workspace selector: the first key of a two-key binding,
/// typed into the new workspace's name field, lands there once its wait runs
/// out, but not under "Delete workspace?" raised meanwhile.
#[test]
fn a_replayed_pending_key_does_not_reach_the_selector_under_its_confirm() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        cx.update(|cx| {
            cx.bind_keys([gpui::KeyBinding::new("a b", super::ToggleSidebar, None)]);
        });
        let app = window.app.clone();
        let main = window.handle();
        window.update_app(cx, |app, window, cx| {
            app.show_terms = false;
            app.show_workspace_selector = true;
            let field = gpui::Focusable::focus_handle(app.workspace_name_input.read(cx), cx);
            window.focus(&field, cx);
            cx.notify();
        });
        cx.run_until_parked();
        let name = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, cx| {
                app.workspace_name_input.read(cx).value().to_string()
            })
        };
        cx.simulate_keystrokes(main, "z");
        cx.run_until_parked();
        assert_eq!(name(cx), "z", "the name field takes typing");
        let replayed = |cx: &mut TestAppContext, dialog: bool| {
            let before = name(cx);
            cx.simulate_keystrokes(main, "a");
            assert_eq!(name(cx), before, "`a` waits for the `b` of `a b`");
            if dialog {
                window.update_app(cx, |app, _, cx| {
                    let action = super::ConfirmAction::DeleteWorkspace(Uuid::new_v4());
                    app.request_confirm("Delete workspace?", "", "Delete", action, cx);
                });
            }
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.run_until_parked();
            name(cx) != before
        };
        assert!(
            replayed(cx, false),
            "with no dialog the waiting key reaches the name field"
        );
        assert!(
            !replayed(cx, true),
            "a replayed pending key reached the name field under the confirm"
        );
    });
}

/// Give `handle`'s window text without a key, as an input method, the emoji panel and voice
/// typing do. gpui's test window has none of them, so this presses a key while nobody there
/// knows of the question the window shows. Nothing holds the key back then, and nothing is
/// drawn in between, so it goes where such text does. The first key after the mouse draws the
/// window again, so with a question up, the window must have had one before.
fn text_without_a_key(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    handle: gpui::AnyWindowHandle,
) {
    cx.update_window(handle, |root, window, cx| {
        let popout = root
            .downcast::<gpui_component::Root>()
            .ok()
            .and_then(|root| {
                root.read(cx)
                    .view()
                    .clone()
                    .downcast::<super::PopoutView>()
                    .ok()
            });
        let (confirm, quit) = app.update(cx, |app, _| {
            (
                app.confirm.take(),
                std::mem::take(&mut app.show_quit_confirm),
            )
        });
        let in_popout = popout
            .as_ref()
            .and_then(|popout| popout.update(cx, |popout, _| popout.close_confirm.take()));
        let asked = confirm.is_some() || quit || in_popout.is_some();
        assert!(
            !asked || window.last_input_was_keyboard(),
            "press a key first"
        );
        window.dispatch_keystroke(gpui::Keystroke::parse("x").unwrap(), cx);
        app.update(cx, |app, _| {
            app.confirm = confirm;
            app.show_quit_confirm = quit;
        });
        if let Some(popout) = popout {
            popout.update(cx, |popout, _| popout.close_confirm = in_popout);
        }
    })
    .unwrap();
    cx.run_until_parked();
}

#[test]
fn text_without_a_key_stays_out_of_the_pane_behind_a_question() {
    with_app_in_root(|cx, main| {
        let app = main.app.clone();
        let project = showing_a_project(cx, main.clone());
        let (_, main_view) = cx
            .update_window(main.handle(), |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        let (other, secondary) = secondary_fixture(cx, main.clone());
        let (other_pane, other_view) = cx
            .update_window(secondary, |_, window, cx| {
                focused_pane(&app, other, window, cx)
            })
            .unwrap();
        let (popped, popped_view, _child) = popout_fixture_with_args(
            cx,
            main.clone(),
            None,
            &["/d", "/q", "/c", "echo ready&more"],
        );
        let popout = app.read_with(cx, |app, _| app.popouts[&popped].window);
        let confirm = super::ConfirmAction::DeleteProject(project);
        // The question, the window that shows it, and the terminal behind it. None is Quit.
        let questions = [
            ("confirm", main.handle(), &main_view, Some(confirm)),
            ("Quit", main.handle(), &main_view, None),
            (
                "project window",
                secondary,
                &other_view,
                Some(super::ConfirmAction::CloseBatch(vec![other_pane])),
            ),
            (
                "pop-out",
                popout.into(),
                &popped_view,
                Some(super::ConfirmAction::CloseBatch(vec![popped])),
            ),
        ];
        for (name, handle, view, action) in questions {
            with_scrollback(cx, view);
            cx.update_window(handle, |_, window, cx| {
                let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
                window.focus(&focus, cx);
            })
            .unwrap();
            cx.run_until_parked();
            let session = view.read_with(cx, |view, _| view.session().clone());
            let gets_text = |cx: &mut TestAppContext| {
                let before = session.input_rev();
                text_without_a_key(cx, &app, handle);
                session.input_rev() != before
            };
            assert!(gets_text(cx), "{name}: not even without the question");

            session.set_ime_preedit("ni".into(), None);
            main.update_app(cx, |app, _, cx| match action {
                Some(action) => app.request_confirm("Sure?", "", "Yes", action, cx),
                None => {
                    app.show_quit_confirm = true;
                    cx.notify();
                }
            });
            cx.run_until_parked();
            assert!(!gets_text(cx), "{name}: the terminal got it");
            assert!(!session.is_composing(), "{name}: half a word is left");

            main.update_app(cx, |app, _, cx| {
                app.show_quit_confirm = false;
                app.cancel_confirm(cx);
            });
            cx.run_until_parked();
            assert!(gets_text(cx), "{name}: nothing after the question");
        }
    });
}

/// The question only keeps text without a key from a terminal. It leaves a text box alone, whose
/// input method can be in the middle of a word there.
#[test]
fn a_question_leaves_the_text_box_behind_it_alone() {
    use gpui::{Bounds, ElementInputHandler, EntityInputHandler, InputHandler};

    /// gpui on Wayland, as the input method goes off or on without giving any text.
    fn no_more(handler: &mut dyn InputHandler, window: &mut gpui::Window, cx: &mut gpui::App) {
        if let Some(word) = handler.marked_text_range(window, cx) {
            handler.replace_text_in_range(Some(word), "", window, cx);
        }
    }

    with_app_in_root(|cx, main| {
        let app = main.app.clone();
        let project = showing_a_project(cx, main.clone());
        let field = main.update_app(cx, |app, window, cx| {
            let (from, focus) = (
                super::ResourceOrigin::Chrome { near: None },
                super::OpenFocus::Focus,
            );
            let file = app.open_editor_at(project, None, from, focus, window, cx);
            app.editors[&file.unwrap()].read(cx).input_for_test()
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main.handle(), "a");

        // Somebody is in the middle of a word as muxel asks something.
        let ask = |cx: &mut TestAppContext| {
            main.update_app(cx, |app, window, cx| {
                field.update(cx, |field, cx| {
                    field.set_value("abc", window, cx);
                    field.replace_and_mark_text_in_range(Some(0..0), "日本", None, window, cx);
                });
                let action = super::ConfirmAction::DeleteProject(project);
                app.request_confirm("Sure?", "", "Yes", action, cx);
            });
            cx.run_until_parked();
        };
        let cancel = |cx: &mut TestAppContext| {
            main.update_app(cx, |app, _, cx| app.cancel_confirm(cx));
            cx.run_until_parked();
            field.read_with(cx, |field, _| field.value().to_string())
        };

        ask(cx);
        text_without_a_key(cx, &app, main.handle());
        let finished = cancel(cx);

        // gpui's test window doesn't give out what it drew last for typing. So this asks what
        // the question asks, and does what gpui does on Wayland.
        ask(cx);
        let mut own = ElementInputHandler::new(Bounds::default(), field.clone());
        cx.update_window(main.handle(), |_, window, cx| {
            match super::question_text::NoText::over_terminal(window, cx) {
                // It takes no text, so the input method goes off.
                Some(mut no_text) => no_more(&mut no_text, window, cx),
                // The press on Cancel tells the box that the word is over.
                None => {
                    own.unmark_text(window, cx);
                    no_more(&mut own, window, cx);
                }
            }
        })
        .unwrap();
        cancel(cx);
        cx.update_window(main.handle(), |_, window, cx| {
            no_more(&mut own, window, cx);
        })
        .unwrap();
        let cancelled = field.read_with(cx, |field, _| field.value().to_string());
        assert_eq!([finished, cancelled], ["xabc", "日本abc"]);
    });
}

/// Clicking a confirm's backdrop cancels it and leaves the keyboard where it
/// was, so the terminal under it takes the next key.
#[test]
fn clicking_a_dialogs_backdrop_leaves_the_terminal_its_keys() {
    with_app_drawing(true, |cx, window| {
        app_keymap(cx);
        let app = window.entity(&*cx).unwrap();
        let project = showing_a_project(cx, window);
        let main: gpui::AnyWindowHandle = window.into();
        let (_, view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                let action = super::ConfirmAction::DeleteProject(project);
                app.request_confirm("Remove project?", "", "Remove", action, cx);
            })
            .unwrap();
        cx.run_until_parked();
        // Beside the card, which sits in the middle of the window.
        let mut visual = gpui::VisualTestContext::from_window(main, &*cx);
        visual.simulate_click(
            gpui::point(gpui::px(8.0), gpui::px(200.0)),
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        assert!(
            window
                .read_with(cx, |app, _| app.confirm.is_none())
                .unwrap(),
            "the click missed the backdrop"
        );
        assert_eq!(
            types_into(cx, main, &view),
            DIALOG_KEYS,
            "the terminal lost its keys to the backdrop"
        );
    });
}

/// A window's keys go to what it draws on top. A first-run screen that draws the
/// Quit question leaves it the keys; the workspace selector over an open
/// workspace draws none, so it keeps its own. An input drawn above a dialog
/// takes them while it holds the keyboard, and leaves them with the dialog
/// when it doesn't.
#[test]
fn keys_go_to_what_the_window_draws_on_top() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        let app = window.app.clone();
        let main = window.handle();
        let shows_dialog = |cx: &mut TestAppContext| {
            cx.update_window(main, |_, window, cx| {
                app.read(cx).dialog_shown_in(window, cx)
            })
            .unwrap()
        };

        // The Terms screen, and the workspace selector with no workspace to go
        // back to, draw the question: Enter and Tab do nothing behind it, and
        // Escape cancels it.
        for terms in [true, false] {
            window.update_app(cx, |app, _, cx| {
                app.show_terms = terms;
                app.show_workspace_selector = !terms;
                app.show_quit_confirm = true;
                cx.notify();
            });
            cx.run_until_parked();
            assert!(shows_dialog(cx), "the question lost its keys: {terms}");
            cx.simulate_keystrokes(main, "tab enter");
            cx.run_until_parked();
            app.read_with(cx, |app, _| {
                assert!(app.show_quit_confirm && !app.confirm_quit);
                assert_eq!(app.show_terms, terms);
                assert_eq!(app.show_workspace_selector, !terms);
            });
            cx.simulate_keystrokes(main, "escape");
            cx.run_until_parked();
            assert!(!app.read_with(cx, |app, _| app.show_quit_confirm));
        }
        window.update_app(cx, |app, _, cx| {
            app.current_workspace = Some(Uuid::new_v4());
            app.show_quit_confirm = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            !shows_dialog(cx),
            "the workspace selector kept keys for Quit"
        );
        window.update_app(cx, |app, _, cx| {
            app.current_workspace = None;
            app.show_quit_confirm = false;
            cx.notify();
        });

        let project = showing_a_project(cx, window.clone());
        let (pane, view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        cx.run_until_parked();

        // The auto-message editor draws over a confirm: Escape closes the
        // editor, Enter saves its message, and the confirm stays.
        window.update_app(cx, |app, window, cx| {
            let action = super::ConfirmAction::DeleteProject(project);
            app.request_confirm("Remove?", "", "Remove", action, cx);
            app.open_auto_message_popup(pane, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "escape");
        cx.run_until_parked();
        app.read_with(cx, |app, _| {
            assert!(app.auto_message_popup.is_none(), "Escape closes the editor");
            assert!(app.confirm.is_some(), "the confirm under it stays");
        });
        window.update_app(cx, |app, window, cx| {
            app.open_auto_message_popup(pane, window, cx);
            app.auto_message_input
                .update(cx, |s, cx| s.set_value("keep going", window, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "enter");
        cx.run_until_parked();
        app.read_with(cx, |app, _| {
            assert_eq!(
                app.workspace
                    .instance(pane)
                    .and_then(|i| i.auto_continue_message.as_deref()),
                Some("keep going"),
                "Enter saves the message"
            );
            assert!(app.confirm.is_some(), "the confirm stays after Enter");
        });
        cx.simulate_keystrokes(main, "escape");
        cx.run_until_parked();
        assert!(app.read_with(cx, |app, _| app.confirm.is_none()));

        // The SSH password prompt draws over the Quit question and takes what
        // is typed into it.
        window.update_app(cx, |app, window, cx| {
            let action = super::PasswordAction::Connect(project);
            app.prompt_password(Uuid::new_v4(), action, window, cx);
            app.show_quit_confirm = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "p w");
        cx.run_until_parked();
        app.read_with(cx, |app, cx| {
            assert_eq!(app.password_prompt_input.read(cx).value().to_string(), "pw");
            assert!(app.show_quit_confirm, "the Quit question under it stays");
        });
        // With the keyboard back on the terminal, the prompt still shows, and
        // the Quit question keeps the keys from the terminal.
        cx.update_window(main, |_, window, cx| {
            let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&focus, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            types_into(cx, main, &view),
            Vec::<&str>::new(),
            "keys reached the terminal under the Quit question"
        );
        // A confirm draws over the prompt, and keeps the keys from it.
        window.update_app(cx, |app, window, cx| {
            let focus = gpui::Focusable::focus_handle(app.password_prompt_input.read(cx), cx);
            window.focus(&focus, cx);
            let action = super::ConfirmAction::DeleteProject(project);
            app.request_confirm("Remove?", "", "Remove", action, cx);
        });
        cx.run_until_parked();
        assert!(
            shows_dialog(cx),
            "the prompt took keys from the confirm over it"
        );
    });
}

/// Click what `selector` marks in `window`.
fn click_on(cx: &mut TestAppContext, window: gpui::AnyWindowHandle, selector: &'static str) {
    let mut visual = gpui::VisualTestContext::from_window(window, &*cx);
    let drawn = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} isn't drawn"));
    visual.simulate_click(drawn.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

fn a_runner(name: &str) -> muxel_core::Runner {
    muxel_core::Runner {
        id: Uuid::new_v4(),
        name: name.into(),
        prompt: "Run with {{input}}".into(),
        preset_id: None,
        auto_mode_presses: 0,
        placement: muxel_core::RunnerPlacement::default(),
        require_input: false,
    }
}

/// The Run task dialog has the keyboard in its field when it opens. Escape closes
/// it, and the terminal has the keyboard again, which the click on the toolbar took.
#[test]
fn the_run_dialog_takes_the_keyboard_and_gives_it_back() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        let app = window.app.clone();
        let main = window.handle();
        let project = showing_a_project(cx, window.clone());
        let (_, view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        let session = view.read_with(cx, |view, _| view.session().clone());
        window.update_app(cx, |app, _, cx| {
            app.runners = vec![a_runner("Review")];
            cx.notify();
        });
        cx.run_until_parked();
        click_on(cx, main, "run-task");
        click_on(cx, main, "runner-item-0");
        assert!(app.read_with(cx, |app, _| app.show_run_dialog));

        let before = session.input_rev();
        cx.simulate_keystrokes(main, "x");
        cx.run_until_parked();
        window.read_app(cx, |app, cx| {
            assert_eq!(app.runner_input.read(cx).value().as_str(), "x");
        });
        assert_eq!(
            session.input_rev(),
            before,
            "the details went to the terminal"
        );
        cx.simulate_keystrokes(main, "escape");
        cx.run_until_parked();
        assert!(!app.read_with(cx, |app, _| app.show_run_dialog));
        assert_eq!(types_into(cx, main, &view), DIALOG_KEYS);
    });
}

/// Each of these goes with the keyboard in one of its fields or on a button. What you type
/// then is for no pane, and shortcuts work.
#[test]
fn a_dialog_that_goes_leaves_its_typing_to_no_pane_and_shortcuts_work() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        cx.update(|cx| cx.bind_keys([gpui::KeyBinding::new("f7", super::ToggleSettings, None)]));
        let app = window.app.clone();
        let main = window.handle();
        let project = showing_a_project(cx, window.clone());
        let (pane, view) = cx
            .update_window(main, |_, window, cx| {
                focused_pane(&app, project, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        let session = view.read_with(cx, |view, _| view.session().clone());
        let go_to = |cx: &mut TestAppContext, find: fn(&MuxelApp) -> Entity<InputState>| {
            let focus = window.update_app(cx, |app, window, cx| {
                let focus = gpui::Focusable::focus_handle(find(app).read(cx), cx);
                window.focus(&focus, cx);
                focus
            });
            cx.run_until_parked();
            let drawn = window.update_app(cx, |_, window, _| focus.is_focused(window));
            assert!(drawn, "the field isn't there");
        };
        let settings_shown = |cx: &TestAppContext| app.read_with(cx, |app, _| app.show_settings);
        let mut after = Vec::new();
        let mut look = |cx: &mut TestAppContext, gone: &'static str| {
            let before = session.input_rev();
            cx.simulate_keystrokes(main, "x");
            let typed = session.input_rev() != before;
            cx.simulate_keystrokes(main, "f7");
            let works = settings_shown(cx);
            if works {
                cx.simulate_keystrokes(main, "f7");
            }
            after.push((gone, typed, works));
            // Typing was cut off, and stays so until a pane is picked.
            window.update_app(cx, |app, window, cx| app.focus_instance(pane, window, cx));
            cx.run_until_parked();
        };

        window.update_app(cx, |app, window, cx| {
            app.settings.settings_floating = false;
            app.toggle_settings(window, cx);
        });
        go_to(cx, |app| app.settings_ui.search.clone());
        cx.simulate_keystrokes(main, "f7");
        assert!(!settings_shown(cx));
        look(cx, "Settings");

        window.update_app(cx, |app, window, cx| {
            let host = muxel_core::RemoteHost::new("build box", "unused.invalid");
            app.remotes.push(host);
            app.open_remote_project_modal(window, cx);
        });
        go_to(cx, |app| app.nr_name.clone());
        window.update_app(cx, |app, _, cx| app.close_remote_project_modal(cx));
        cx.run_until_parked();
        look(cx, "New remote project");

        window.update_app(cx, |app, window, cx| {
            app.open_auto_message_popup(pane, window, cx)
        });
        go_to(cx, |app| app.auto_message_input.clone());
        cx.simulate_keystrokes(main, "enter");
        assert!(app.read_with(cx, |app, _| app.auto_message_popup.is_none()));
        look(cx, "the Auto message");

        window.update_app(cx, |app, _, cx| {
            app.runners = vec![a_runner("Review")];
            cx.notify();
        });
        cx.run_until_parked();
        click_on(cx, main, "run-task");
        click_on(cx, main, "runner-item-0");
        cx.simulate_keystrokes(main, "tab");
        window.update_app(cx, |app, window, cx| {
            assert!(app.show_run_dialog);
            let field = gpui::Focusable::focus_handle(app.runner_input.read(cx), cx);
            assert!(!field.is_focused(window), "Tab stayed in the field");
            assert!(window.focused(cx).is_some(), "Tab went nowhere");
        });
        cx.simulate_keystrokes(main, "escape");
        assert!(!app.read_with(cx, |app, _| app.show_run_dialog));
        look(cx, "a button of Run task");

        for (gone, typed, works) in after {
            assert!(!typed, "{gone}: in the pane");
            assert!(works, "{gone}: no shortcut works");
        }
    });
}

/// Cancelled details are still there when the same task is opened again. They
/// aren't for another task.
#[test]
fn cancelled_run_details_stay_with_their_task() {
    with_app_in_root(|cx, window| {
        let main = window.handle();
        showing_a_project(cx, window.clone());
        window.update_app(cx, |app, _, cx| {
            app.runners = vec![a_runner("Review"), a_runner("Release notes")];
            cx.notify();
        });
        cx.run_until_parked();
        let details = |cx: &mut TestAppContext| {
            window.read_app(cx, |app, cx| {
                assert!(app.show_run_dialog);
                app.runner_input.read(cx).value().to_string()
            })
        };
        click_on(cx, main, "run-task");
        click_on(cx, main, "runner-item-0");
        window.update_app(cx, |app, window, cx| {
            app.runner_input
                .update(cx, |field, cx| field.set_value("only src", window, cx));
        });
        click_on(cx, main, "run-cancel");

        click_on(cx, main, "run-task");
        click_on(cx, main, "runner-item-0");
        assert_eq!(details(cx), "only src");
        click_on(cx, main, "run-cancel");

        click_on(cx, main, "run-task");
        click_on(cx, main, "runner-item-1");
        assert_eq!(details(cx), "");
    });
}

#[test]
fn escape_cancels_quit_after_the_run_details_field_disappears() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        showing_a_project(cx, window.clone());
        window.update_app(cx, |app, window, cx| {
            app.runners = vec![muxel_core::Runner {
                id: Uuid::new_v4(),
                name: "Runner".into(),
                prompt: "Run with {{input}}".into(),
                preset_id: None,
                auto_mode_presses: 0,
                placement: muxel_core::RunnerPlacement::default(),
                require_input: false,
            }];
            app.open_run_dialog(0, window, cx);
        });
        cx.run_until_parked();
        let details = window.update_app(cx, |app, window, cx| {
            let focus = gpui::Focusable::focus_handle(app.runner_input.read(cx), cx);
            window.focus(&focus, cx);
            focus
        });
        cx.run_until_parked();
        let main = window.handle();
        cx.simulate_keystrokes(main, "x");
        window.read_app(cx, |app, cx| {
            assert_eq!(app.runner_input.read(cx).value().as_str(), "x");
        });

        window.update_app(cx, |app, _, cx| app.delete_runner(0, cx));
        cx.run_until_parked();
        window.update_app(cx, |app, window, cx| {
            assert!(app.runners.is_empty() && app.show_run_dialog);
            assert!(
                !details.is_focused(window),
                "keys go to a field that is gone"
            );
            app.show_quit_confirm = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "escape");
        cx.run_until_parked();
        assert!(
            !window.read_app(cx, |app, _| app.show_quit_confirm),
            "Escape left the Quit question up after the Run details field disappeared"
        );
    });
}

/// A Keybindings row waiting for a chord binds nothing while a question is
/// open: the Quit question over docked Settings, a confirm floating Settings
/// draws in its own window (where Escape cancels it), or the Quit question
/// with a field drawn above it taking the typing. The row waits on and takes
/// the next chord once the question goes.
#[test]
fn the_shortcut_recorder_waits_while_a_question_is_open() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        let app = window.app.clone();
        let main = window.handle();
        let project = showing_a_project(cx, window.clone());
        let bound = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, _| app.effective_keystroke("ToggleSidebar"))
        };
        let recording = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, _| app.settings_ui.kb_recording.clone())
        };
        let before = bound(cx);

        window.update_app(cx, |app, _, cx| {
            app.settings.settings_floating = false;
            app.show_settings = true;
            app.start_key_recording("ToggleSidebar".into(), cx);
            app.show_quit_confirm = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "ctrl-alt-y");
        cx.simulate_keystrokes(main, "escape");
        cx.run_until_parked();
        assert!(!app.read_with(cx, |app, _| app.show_quit_confirm));
        assert_eq!(
            bound(cx),
            before,
            "a chord was bound under the Quit question"
        );
        assert_eq!(recording(cx).as_deref(), Some("ToggleSidebar"));
        cx.simulate_keystrokes(main, "ctrl-alt-u");
        cx.run_until_parked();
        assert_eq!(
            bound(cx),
            "ctrl-alt-u",
            "the row took no chord after the question"
        );
        assert_eq!(recording(cx), None);

        window.update_app(cx, |app, _, cx| {
            app.settings.settings_floating = true;
            app.float_settings(cx);
        });
        cx.run_until_parked();
        let settings: gpui::AnyWindowHandle = app
            .read_with(cx, |app, _| app.settings_window)
            .expect("Settings opened its own window")
            .into();
        window.update_app(cx, |app, _, cx| {
            app.start_key_recording("ToggleSidebar".into(), cx);
            let action = super::ConfirmAction::DeleteProject(project);
            app.request_confirm("Remove?", "", "Remove", action, cx);
        });
        cx.run_until_parked();
        assert!(app.read_with(cx, |app, _| app.confirm_in_settings()));
        cx.simulate_keystrokes(settings, "ctrl-alt-i");
        cx.run_until_parked();
        assert_eq!(
            bound(cx),
            "ctrl-alt-u",
            "a chord was bound under Settings' own confirm"
        );
        assert_eq!(recording(cx).as_deref(), Some("ToggleSidebar"));
        cx.simulate_keystrokes(settings, "escape");
        cx.run_until_parked();
        assert!(
            app.read_with(cx, |app, _| app.confirm.is_none()),
            "Escape left Settings' own confirm up"
        );
        cx.simulate_keystrokes(settings, "ctrl-alt-i");
        cx.run_until_parked();
        assert_eq!(
            bound(cx),
            "ctrl-alt-i",
            "the row took no chord after the confirm"
        );

        // The password prompt draws above the Quit question and keeps what is
        // typed into it; the row armed meanwhile binds none of it.
        window.update_app(cx, |app, window, cx| {
            app.start_key_recording("ToggleSidebar".into(), cx);
            let action = super::PasswordAction::Connect(project);
            app.prompt_password(Uuid::new_v4(), action, window, cx);
            app.show_quit_confirm = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "p");
        cx.run_until_parked();
        assert_eq!(
            bound(cx),
            "ctrl-alt-i",
            "a key typed into the password prompt over Quit was bound"
        );
        assert_eq!(recording(cx).as_deref(), Some("ToggleSidebar"));
        app.read_with(cx, |app, cx| {
            let typed = app.password_prompt_input.read(cx).value().to_string();
            assert_eq!(typed, "p", "the password prompt lost its key");
        });
    });
}

#[test]
fn a_shortcut_row_records_the_quit_chord_when_the_selector_draws_no_question() {
    with_app_in_root(|cx, window| {
        app_keymap(cx);
        let quit_fired = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let quit_fired = quit_fired.clone();
            cx.on_action(move |_: &super::Quit, _| {
                quit_fired.set(quit_fired.get() + 1);
            });
        });
        window.update_app(cx, |app, _, cx| {
            app.show_terms = false;
            app.show_workspace_selector = true;
            app.current_workspace = Some(Uuid::new_v4());
            app.settings.settings_floating = true;
            app.show_settings = true;
            app.float_settings(cx);
        });
        cx.run_until_parked();
        let settings: gpui::AnyWindowHandle = window.update_app(cx, |app, _, cx| {
            // The OS close hook asks to quit even on the workspace selector.
            app.show_quit_confirm = true;
            app.start_key_recording("ToggleSidebar".into(), cx);
            app.settings_window
                .expect("Settings opened its own window")
                .into()
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(settings, "ctrl-q");
        cx.run_until_parked();
        assert_eq!(quit_fired.get(), 0, "the Quit chord dispatched Quit");
        assert_eq!(
            window.read_app(cx, |app, _| app.effective_keystroke("ToggleSidebar")),
            "ctrl-q",
            "the row did not record the Quit chord"
        );
    });
}

/// The main window with an agent that has its keyboard, and a second project on a host
/// that needs a password nobody has saved. Its pane hasn't started. Returns the agent's
/// pane, the agent, the project and the host.
fn beside_a_password_host(
    cx: &mut TestAppContext,
    main: &InRoot,
) -> (Uuid, Entity<TerminalView>, Uuid, Uuid) {
    let shown = showing_a_project(cx, main.clone());
    let (pane, agent) = cx
        .update_window(main.handle(), |_, window, cx| {
            focused_pane(&main.app, shown, window, cx)
        })
        .unwrap();
    let (project, host) = main.update_app(cx, |app, _, _| {
        app.remote_branch_poll_inflight = true;
        let mut host = muxel_core::RemoteHost::new("build box", "unused.invalid");
        host.auth = muxel_core::SshAuth::Password;
        let host_id = host.id;
        app.remotes.push(host);
        let root = muxel_store::data_dir().unwrap().join("on-a-host");
        std::fs::create_dir_all(&root).unwrap();
        let mut project = Project::new("on a host", root);
        project.remote = Some(muxel_core::RemoteRef {
            host_id,
            remote_root: "/srv".into(),
        });
        let project = app.workspace.add_project(project);
        let waiting = Instance::shell(project);
        app.workspace.project_mut(project).unwrap().layout =
            Some(muxel_core::PaneNode::leaf(waiting.id));
        app.workspace.add_instance(waiting);
        (project, host_id)
    });
    cx.run_until_parked();
    (pane, agent, project, host)
}

/// What is typed in the main window, which draws the question, once another window has
/// asked for the password.
fn the_prompt_gets_the_password(
    cx: &mut TestAppContext,
    main: &InRoot,
    agent: &Entity<TerminalView>,
) {
    let session = agent.read_with(cx, |view, _| view.session().clone());
    let before = session.input_rev();
    cx.simulate_keystrokes(main.handle(), "p w");
    cx.run_until_parked();
    let typed = main.read_app(cx, |app, cx| {
        assert!(
            app.password_prompt.is_some(),
            "nothing asks for the password"
        );
        app.password_prompt_input.read(cx).value().to_string()
    });
    assert_eq!(
        (typed.as_str(), session.input_rev() - before),
        ("pw", 0),
        "what the prompt got, and how many keys the agent got"
    );
}

/// The project on the host opens in its own window, as at startup.
fn open_in_its_own_window(cx: &mut TestAppContext, main: &InRoot, project: Uuid) {
    main.update_app(cx, |app, window, cx| {
        let display = cx.displays().remove(0);
        app.open_project_on_monitor(project, display.id(), display.uuid().unwrap(), window, cx);
    });
    cx.run_until_parked();
}

fn settings_in_their_own_window(cx: &mut TestAppContext, main: &InRoot) -> gpui::AnyWindowHandle {
    main.update_app(cx, |app, _, cx| {
        app.settings.settings_floating = true;
        app.show_settings = true;
        app.float_settings(cx);
    });
    cx.run_until_parked();
    let settings = main.read_app(cx, |app, _| app.settings_window);
    settings.expect("Settings has its own window").into()
}

#[test]
fn a_password_goes_to_the_prompt_when_another_window_asked() {
    with_app_in_root(|cx, main| {
        let (_, agent, project, _) = beside_a_password_host(cx, &main);
        open_in_its_own_window(cx, &main, project);
        the_prompt_gets_the_password(cx, &main, &agent);
    });
}

/// Its Test connection button asks for one every time.
#[test]
fn a_password_goes_to_the_prompt_when_settings_asked_from_their_own_window() {
    with_app_in_root(|cx, main| {
        let (_, agent, _, host) = beside_a_password_host(cx, &main);
        let settings = settings_in_their_own_window(cx, &main);
        cx.update_window(settings, |_, window, cx| {
            main.app
                .update(cx, |app, cx| app.test_remote_connection(host, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        the_prompt_gets_the_password(cx, &main, &agent);
    });
}

/// You're in Settings, so the main window can be behind it.
#[test]
fn the_window_with_the_password_prompt_comes_to_the_front() {
    with_app_in_root(|cx, main| {
        let (_, agent, _, host) = beside_a_password_host(cx, &main);
        let settings = settings_in_their_own_window(cx, &main);
        cx.update_window(settings, |_, window, cx| {
            window.activate_window();
            let search = main.app.read(cx).settings_ui.search.clone();
            window.focus(&gpui::Focusable::focus_handle(search.read(cx), cx), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let in_front = |cx: &mut TestAppContext| {
            [settings, main.handle()].map(|window| {
                cx.update_window(window, |_, window, _| window.is_window_active())
                    .unwrap()
            })
        };
        assert_eq!(in_front(cx), [true, false], "Settings, main");
        cx.update_window(settings, |_, window, cx| {
            main.app
                .update(cx, |app, cx| app.test_remote_connection(host, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(in_front(cx), [false, true], "Settings, main");
        the_prompt_gets_the_password(cx, &main, &agent);

        // Cancelled, and back to what you did in Settings.
        main.update_app(cx, |app, window, cx| app.close_password_prompt(window, cx));
        cx.update_window(settings, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(settings, "o k");
        cx.run_until_parked();
        let search = main.read_app(cx, |app, cx| {
            app.settings_ui.search.read(cx).value().to_string()
        });
        assert_eq!(search, "ok", "Settings doesn't take what is typed any more");
    });
}

/// A restart on a host ends when the host answers, whatever is being typed then.
#[test]
fn a_restart_that_finishes_leaves_the_keyboard_in_the_password_prompt() {
    with_app_in_root(|cx, main| {
        let (pane, _, project, _) = beside_a_password_host(cx, &main);
        main.update_app(cx, |app, window, cx| app.focus_instance(pane, window, cx));
        open_in_its_own_window(cx, &main, project);
        let completion = main.update_app(cx, |app, _, _| {
            let instance = app.workspace.instance(pane).unwrap();
            super::RemoteRestartCompletion {
                instance: pane,
                project: instance.project_id,
                workspace: app.current_workspace,
                token: app.terminal_restarts.begin(instance).unwrap(),
                owner_generation: app.terminal_restarts.owner_generation(pane),
                host: "build box".into(),
                session: "session".into(),
                killed: Ok(()),
                asker: None,
            }
        });
        MuxelApp::complete_remote_restart(&main.app.downgrade(), completion, cx);
        cx.run_until_parked();
        let agent = main.read_app(cx, |app, _| app.terminals[&pane].clone());
        the_prompt_gets_the_password(cx, &main, &agent);
    });
}

/// The palette, Find in Project and Broadcast have a box of their own in the main window,
/// and Broadcast sends what is in it to the agents.
#[test]
fn no_shortcut_takes_the_keyboard_from_the_password_prompt() {
    with_app_in_root(|cx, main| {
        app_keymap(cx);
        let (_, agent, project, _) = beside_a_password_host(cx, &main);
        open_in_its_own_window(cx, &main, project);
        let asked = main.read_app(cx, |app, _| app.secondary_windows[0].handle);
        let session = agent.read_with(cx, |view, _| view.session().clone());
        let before = session.input_rev();
        let mut password = String::new();
        for shortcut in ["ctrl-shift-p", "ctrl-shift-f", "ctrl-shift-i"] {
            for window in [main.handle(), asked] {
                cx.simulate_keystrokes(window, shortcut);
                cx.run_until_parked();
                cx.simulate_keystrokes(main.handle(), "x");
                cx.run_until_parked();
                password.push('x');
                let typed = main.read_app(cx, |app, cx| {
                    app.password_prompt_input.read(cx).value().to_string()
                });
                assert_eq!(typed, password, "{shortcut}");
            }
        }
        assert_eq!(session.input_rev(), before, "the agent got something");
    });
}
