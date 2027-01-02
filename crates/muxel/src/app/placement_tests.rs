//! Where links, files and new agents land in the running app: beside the pane
//! a link was clicked in, in the window a toolbar click or shortcut came from,
//! and never behind a maximized pane. Focus stays with the window that shows
//! the pane holding it.

mod dictation_tests;
mod editor_owner_window_tests;
mod marked_pane_tests;

use super::hotbar::MainView;
use super::popout_lifecycle_tests::{with_app, with_app_drawing, with_visual_app};
use super::{
    AgentPreset, ConfirmAction, Instance, MuxelApp, NotifKind, OpenFocus, PaletteCommand, PaneNode,
    PaneReading, PaneView, PendingConfirm, PlacementMode, Project, ReadState, ResourceOrigin,
    SearchItem, SecondaryWindow, SttState, WorkspaceWindow,
};
use gpui::{
    AnyWindowHandle, AppContext, ClipboardItem, Context, Entity, FocusHandle, Focusable, Keystroke,
    TestAppContext, Window, WindowHandle,
};
use gpui_component::input::InputState;
use muxel_core::{SplitDirection, add_tab, split};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// An inert command for every pane a test starts: it waits on input until killed.
const WAIT: [&str; 4] = ["/d", "/q", "/c", "more"];

/// A project with an empty layout. The first one made is the main window's.
fn project(cx: &mut TestAppContext, main: WindowHandle<MuxelApp>, name: &str) -> Uuid {
    main.update(cx, |app, _, _| add_project(app, main.into(), name))
        .unwrap()
}

/// [`project`], whatever `main` has as its root view.
fn add_project(app: &mut MuxelApp, main: AnyWindowHandle, name: &str) -> Uuid {
    let root = muxel_store::data_dir()
        .unwrap()
        .join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&root).unwrap();
    let pid = app.workspace.add_project(Project::new(name, root));
    app.workspace.active_project.get_or_insert(pid);
    app.current_workspace.get_or_insert_with(Uuid::new_v4);
    app.main_window = Some(main);
    app.show_terms = false;
    app.show_workspace_selector = false;
    app.use_tmux = false;
    app.use_worktree = false;
    app.presets = vec![AgentPreset {
        program: Some("cmd.exe".into()),
        args: WAIT.map(String::from).into(),
        ..AgentPreset::shell()
    }];
    app.current_preset = 0;
    pid
}

/// A terminal pane in `pid` to the right of `beside` (or the layout's first),
/// with no process behind it. One started later runs the inert command.
fn pane(app: &mut MuxelApp, pid: Uuid, beside: Option<Uuid>) -> Uuid {
    let mut instance = Instance::shell(pid);
    instance.program = Some("cmd.exe".into());
    instance.args = WAIT.map(String::from).into();
    let iid = instance.id;
    app.workspace.add_instance(instance);
    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
    match beside {
        Some(beside) => assert!(split(layout, beside, SplitDirection::Horizontal, iid)),
        None => *layout = Some(PaneNode::leaf(iid)),
    }
    iid
}

fn group(app: &MuxelApp, pid: Uuid, iid: Uuid) -> Vec<Uuid> {
    let layout = app.workspace.project(pid).unwrap().layout.as_ref();
    layout.unwrap().tab_group(iid).unwrap().to_vec()
}

/// The tab at the front of `iid`'s group.
fn front_tab(app: &MuxelApp, pid: Uuid, iid: Uuid) -> Uuid {
    let layout = app.workspace.project(pid).unwrap().layout.as_ref();
    match layout.unwrap().leaf_containing(iid) {
        Some(PaneNode::Leaf(leaf)) => leaf.tabs[leaf.active],
        _ => panic!("{iid} is in no group"),
    }
}

/// What `window` has focused.
fn focused(cx: &mut TestAppContext, window: impl Into<AnyWindowHandle>) -> Option<FocusHandle> {
    cx.update_window(window.into(), |_, window, cx| window.focused(cx))
        .unwrap()
}

fn editor_focus(cx: &mut TestAppContext, main: WindowHandle<MuxelApp>, iid: Uuid) -> FocusHandle {
    main.read_with(cx, |app, cx| app.editors[&iid].read(cx).focus_handle(cx))
        .unwrap()
}

/// Open `path` in project `pid` from window `window`, as the file browser does.
fn open_file(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    window: impl Into<AnyWindowHandle>,
    pid: Uuid,
    path: &Path,
    origin: ResourceOrigin,
) -> Uuid {
    let app = main.entity(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        app.update(cx, |app, cx| {
            let path = Some(path.to_path_buf());
            app.open_editor_at(pid, path, origin, OpenFocus::Focus, window, cx)
        })
    })
    .unwrap()
    .unwrap()
}

/// A file in `pid`'s root, spelled as a terminal prints it: without the `\\?\`
/// prefix the test root's canonical path carries.
pub(super) fn text_file(app: &MuxelApp, pid: Uuid, name: &str) -> PathBuf {
    let path = app.workspace.project(pid).unwrap().root_path.join(name);
    std::fs::write(&path, "notes\n").unwrap();
    PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"))
}

#[test]
fn a_reopened_file_belongs_to_the_last_session_even_through_an_editor() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let (first, second, notes, next) = main
            .update(cx, |app, _, _| {
                let first = pane(app, pid, None);
                let second = pane(app, pid, Some(first));
                (
                    first,
                    second,
                    text_file(app, pid, "notes.txt"),
                    text_file(app, pid, "next.txt"),
                )
            })
            .unwrap();
        let a = open_file(cx, main, main, pid, &notes, ResourceOrigin::Pane(first));
        let b = open_file(cx, main, main, pid, &next, ResourceOrigin::Pane(a));
        let owner = |cx: &mut TestAppContext, iid| {
            main.update(cx, |app, _, _| {
                let pane = serde_json::to_value(app.workspace.instance(iid).unwrap()).unwrap();
                (
                    pane["opened_by"].as_str().map(str::to_owned),
                    pane["created_at"].as_i64(),
                    pane["opened_at"].as_i64(),
                )
            })
            .unwrap()
        };
        let (parent, created, opened) = owner(cx, b);
        assert_eq!(parent, Some(first.to_string()));
        assert!(created.is_some() && opened.is_some());
        assert_eq!(
            open_file(cx, main, main, pid, &next, ResourceOrigin::Pane(second)),
            b
        );
        let updated = owner(cx, b);
        assert_eq!(updated.0, Some(second.to_string()));
        assert_eq!(updated.1, created);
        let sidebar = ResourceOrigin::Chrome { near: Some(first) };
        assert_eq!(open_file(cx, main, main, pid, &next, sidebar), b);
        assert_eq!(owner(cx, b), updated);
    });
}

#[test]
fn a_link_opens_beside_the_pane_it_was_clicked_in_not_the_focused_one() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        main.update(cx, |app, window, cx| {
            let x = pane(app, pid, None);
            let y = pane(app, pid, Some(x));
            let z = pane(app, pid, Some(y));
            let first = muxel_terminal::file_uri(&text_file(app, pid, "first.txt"));
            let second = muxel_terminal::file_uri(&text_file(app, pid, "second.txt"));

            // A Ctrl+click in Y raises the link before the click moves focus,
            // so X, the pane focused until then, is still the active one.
            app.active_instance = Some(x);
            let link = muxel_terminal::OpenLink {
                url: first,
                pane: y,
            };
            app.on_open_link(&link, window, cx);
            let opened = app.active_instance.unwrap();
            assert_eq!(app.editors.len(), 1, "the link opened no editor");
            assert_eq!(group(app, pid, opened), [z, opened], "beside Y, not X");
            assert_eq!(group(app, pid, y), [y]);

            // A middle-click lands in the same place and gives focus back to X.
            app.focus_instance(x, window, cx);
            let background = muxel_terminal::OpenLinkBackground {
                url: second,
                pane: y,
            };
            app.on_open_link_background(&background, window, cx);
            assert_eq!(app.editors.len(), 2, "the link opened no editor");
            assert_eq!(group(app, pid, z).len(), 3, "beside Y, not X");
            assert_eq!(group(app, pid, z)[..2], [z, opened]);
            assert_eq!(app.active_instance, Some(x));
        })
        .unwrap();
    });
}

/// A second window showing `pid`, as a monitor's window does.
fn secondary_window(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    pid: Uuid,
) -> WindowHandle<WorkspaceWindow> {
    let app = main.entity(cx).unwrap();
    let weak = app.downgrade();
    let display_uuid = Uuid::new_v4();
    let secondary =
        cx.add_window(|window, cx| WorkspaceWindow::new(weak, pid, display_uuid, window, cx));
    let view = secondary.entity(cx).unwrap();
    let handle: AnyWindowHandle = secondary.into();
    app.update(cx, |app, cx| {
        app.secondary_windows.push(SecondaryWindow {
            pid,
            display_uuid,
            window_id: handle.window_id(),
            handle,
            focus_handle: view.read(cx).focus_handle.clone(),
            view,
            active: true,
        });
    });
    secondary
}

/// A project shows in one window at a time. When the main window's project
/// moves to its own window, the main window switches to a project no window
/// shows, never to one a project window already has.
#[test]
fn the_main_window_falls_back_past_a_project_in_its_own_window_when_one_moves_out() {
    with_app(|cx, main| {
        let moving = project(cx, main, "moves to its own window");
        let elsewhere = project(cx, main, "already in its own window");
        let unshown = project(cx, main, "in no window");
        secondary_window(cx, main, elsewhere);
        // Selecting a project adopts its default agent.
        let own_default = main
            .update(cx, |app, _, _| {
                let preset = AgentPreset::shell();
                let id = preset.id;
                app.presets.push(preset);
                app.workspace.project_mut(unshown).unwrap().default_preset = Some(id);
                id
            })
            .unwrap();

        main.update(cx, |app, window, cx| {
            let display = cx.displays().into_iter().next().expect("a test display");
            app.open_project_on_monitor(moving, display.id(), display.uuid().unwrap(), window, cx);
        })
        .unwrap();
        cx.run_until_parked();

        main.read_with(cx, |app, _| {
            let active = app.workspace.active_project;
            assert_ne!(active, Some(elsewhere), "two windows show one project");
            assert_eq!(active, Some(unshown));
            assert_eq!(
                app.presets[app.current_preset].id, own_default,
                "the main window showed the project without selecting it"
            );
        })
        .unwrap();
    });
}

/// The same when the main window's project is removed, and the project it
/// takes starts its panes, as switching to it does.
#[test]
fn the_main_window_falls_back_past_a_project_in_its_own_window_when_one_is_removed() {
    with_app(|cx, main| {
        let removed = project(cx, main, "removed");
        let elsewhere = project(cx, main, "already in its own window");
        let unshown = project(cx, main, "in no window");
        let waiting = main
            .update(cx, |app, _, _| pane(app, unshown, None))
            .unwrap();
        secondary_window(cx, main, elsewhere);

        main.update(cx, |app, _, cx| app.delete_project(removed, cx))
            .unwrap();
        cx.run_until_parked();

        let active = main
            .read_with(cx, |app, _| app.workspace.active_project)
            .unwrap();
        assert_ne!(active, Some(elsewhere), "two windows show one project");
        assert_eq!(active, Some(unshown));
        // Panes start in timed waves, so the clock has to move.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            let started = main
                .read_with(cx, |app, _| {
                    app.terminals.contains_key(&waiting)
                        || app.terminal_launching.contains_key(&waiting)
                        || app.failed_launches.contains_key(&waiting)
                })
                .unwrap();
            if started {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the project the main window took never started its pane"
            );
        }
    });
}

/// Reopening a workspace queues a window for each pinned project before any
/// of them opens. The main window ends on a project none of them shows.
#[test]
fn the_main_window_ends_on_an_unpinned_project_when_a_workspace_reopens() {
    with_app(|cx, main| {
        let first = project(cx, main, "pinned first");
        let second = project(cx, main, "pinned second");
        let unpinned = project(cx, main, "unpinned");

        // As restore does: every pinned window queued in one pass.
        main.update(cx, |app, window, cx| {
            let display = cx.displays().into_iter().next().expect("a test display");
            let uuid = display.uuid().unwrap();
            app.open_project_on_monitor(first, display.id(), uuid, window, cx);
            app.open_project_on_monitor(second, display.id(), uuid, window, cx);
        })
        .unwrap();
        cx.run_until_parked();

        main.read_with(cx, |app, _| {
            let windows: Vec<Uuid> = app.secondary_windows.iter().map(|s| s.pid).collect();
            assert_eq!(windows.len(), 2, "the pinned windows didn't both open");
            let active = app.workspace.active_project;
            assert!(
                active.is_none_or(|pid| !windows.contains(&pid)),
                "two windows show one project"
            );
            assert_eq!(active, Some(unpinned));
        })
        .unwrap();
    });
}

/// The last window on screen closes while the main one is minimized and draws
/// nothing. The status tick goes on: it picks up a click on a notification,
/// shows its agent and raises the main window.
#[test]
fn the_status_tick_goes_on_after_the_last_window_on_screen_closes() {
    with_app_drawing(true, |cx, main| {
        let home = project(cx, main, "main window");
        let pid = project(cx, main, "second window");
        let agent = main
            .update(cx, |app, window, cx| {
                let display = cx.displays().into_iter().next().expect("a test display");
                app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
                pane(app, home, None)
            })
            .unwrap();
        cx.run_until_parked();
        let app = main.entity(cx).unwrap();
        let second = app.read_with(cx, |app, _| app.secondary_windows[0].handle);

        // The last frame is the second window's.
        cx.update_window(second, |_, window, _| window.refresh())
            .unwrap();
        cx.skip_drawing();
        cx.update_window(second, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
        assert_ne!(active(cx), Some(agent));

        *super::PENDING_NOTIFICATION_FOCUS.lock().unwrap() = Some(agent);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(active(cx), Some(agent), "nothing picked up the click");
        let raised = main
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap();
        assert!(raised, "the main window stayed where it was");
    });
}

/// The status tick runs in the window that drew last, here a project's. From
/// there too, "Show muxel", Quit's question and a reminder's popup raise the
/// main window, the only one that shows them.
#[test]
fn the_tray_and_a_reminder_raise_the_main_window_from_a_projects_own() {
    with_app(|cx, main| {
        project(cx, main, "main window");
        let pid = project(cx, main, "second window");
        main.update(cx, |app, window, cx| {
            let display = cx.displays().into_iter().next().expect("a test display");
            app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
            // Quit has asked already, so it only brings the question back.
            app.show_quit_confirm = true;
        })
        .unwrap();
        cx.run_until_parked();
        let app = main.entity(cx).unwrap();
        let second = app.read_with(cx, |app, _| app.secondary_windows[0].handle);
        type Act = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);
        let acts: [(&str, Act); 3] = [
            ("Show muxel", |app, window, cx| {
                app.handle_tray_action(muxel_tray::TrayAction::ShowWindow, window, cx)
            }),
            ("Quit", |app, window, cx| {
                app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx)
            }),
            ("a reminder", |app, window, cx| {
                app.reminders.popup = true;
                app.reminders.raise_pending = true;
                app.poll_reminders(window, cx)
            }),
        ];
        let main_in_front = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            main.update(cx, |_, window, _| window.is_window_active())
                .unwrap()
        };
        for (what, act) in acts {
            cx.update_window(second, |_, window, _| window.activate_window())
                .unwrap();
            assert!(!main_in_front(cx), "the project's window is in front");
            cx.update_window(second, |_, window, cx| {
                app.update(cx, |app, cx| act(app, window, cx))
            })
            .unwrap();
            assert!(main_in_front(cx), "{what} raised the project's window");
        }

        // Closed before the tick came round, it has nothing left to show.
        cx.update_window(second, |_, window, _| window.activate_window())
            .unwrap();
        cx.update_window(second, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.reminders.popup = true;
                app.reminders.raise_pending = true;
                app.close_reminder_popup(cx);
                app.poll_reminders(window, cx)
            })
        })
        .unwrap();
        assert!(
            !main_in_front(cx),
            "a closed reminder raised the main window"
        );
    });
}

#[test]
fn toolbar_and_shortcut_agents_open_in_the_window_they_came_from() {
    with_app(|cx, main| {
        let shown = project(cx, main, "main window");
        let other = project(cx, main, "second window");
        let (main_pane, other_pane) = main
            .update(cx, |app, _, _| {
                (pane(app, shown, None), pane(app, other, None))
            })
            .unwrap();
        let secondary = secondary_window(cx, main, other);
        let app = main.entity(cx).unwrap();
        let in_secondary =
            |cx: &mut TestAppContext,
             run: fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>)| {
                secondary
                    .update(cx, |_, window, cx| {
                        app.update(cx, |app, cx| run(app, window, cx))
                    })
                    .unwrap();
            };
        let set_focus = |cx: &mut TestAppContext, iid: Uuid| {
            main.update(cx, |app, _, _| app.active_instance = Some(iid))
                .unwrap();
        };

        // Focus is in the second window: its toolbar button and Ctrl+Alt+1 open there.
        set_focus(cx, other_pane);
        in_secondary(cx, |app, window, cx| app.new_tab(window, cx));
        in_secondary(cx, |app, window, cx| app.new_agent_preset(1, window, cx));
        // Its toolbar acts on its own project even when focus is in the main window.
        set_focus(cx, main_pane);
        in_secondary(cx, |app, window, cx| app.new_tab(window, cx));
        // And the main window's shortcut acts on the main window's project.
        set_focus(cx, other_pane);
        main.update(cx, |app, window, cx| app.new_agent_preset(1, window, cx))
            .unwrap();

        main.read_with(cx, |app, _| {
            assert_eq!(group(app, other, other_pane).len(), 4);
            assert_eq!(group(app, shown, main_pane).len(), 2);
        })
        .unwrap();
    });
}

#[test]
fn a_file_opened_beside_a_maximized_pane_ends_the_maximize() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        main.update(cx, |app, window, cx| {
            let opener = pane(app, pid, None);
            let beside = pane(app, pid, Some(opener));
            let notes = text_file(app, pid, "notes.txt");
            let open = |app: &mut MuxelApp,
                        window: &mut Window,
                        cx: &mut Context<MuxelApp>,
                        path: &PathBuf,
                        origin: ResourceOrigin| {
                let path = Some(path.clone());
                app.open_editor_at(pid, path, origin, OpenFocus::Focus, window, cx)
                    .unwrap()
            };

            // The file joins the pane beside the opener, which the maximize hides.
            app.active_instance = Some(opener);
            app.maximized = Some(opener);
            let file = open(app, window, cx, &notes, ResourceOrigin::Pane(opener));
            assert_eq!(group(app, pid, file), [beside, file]);
            assert_eq!(app.maximized, None);

            // Opening it again finds it in that same hidden group.
            app.maximized = Some(opener);
            assert_eq!(
                open(app, window, cx, &notes, ResourceOrigin::Pane(opener)),
                file
            );
            assert_eq!(app.maximized, None);

            // A file joining the maximized group itself is already in view.
            app.maximized = Some(file);
            let todo = text_file(app, pid, "todo.txt");
            let near = ResourceOrigin::Chrome { near: Some(file) };
            let second = open(app, window, cx, &todo, near);
            assert_eq!(group(app, pid, second), [beside, file, second]);
            assert_eq!(app.maximized, Some(second));
        })
        .unwrap();
    });
}

/// A PDF isn't text: opened as the file browser opens a file, it shows as a
/// page in the built-in browser, not in a blank editor whose save would write
/// over it. Opening it again finds that page.
#[test]
fn a_pdf_opens_as_a_page_not_in_an_editor() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        main.update(cx, |app, window, cx| {
            let origin = ResourceOrigin::Pane(pane(app, pid, None));
            let pdf = Some(text_file(app, pid, "report.pdf"));
            let page = app
                .open_editor_at(pid, pdf.clone(), origin, OpenFocus::Focus, window, cx)
                .unwrap();
            assert!(app.browsers.contains_key(&page), "the PDF isn't a page");
            assert!(!app.editors.contains_key(&page));
            assert_eq!(
                app.open_editor_at(pid, pdf, origin, OpenFocus::Focus, window, cx),
                Some(page)
            );
        })
        .unwrap();
    });
}

/// Two windows, each with its own focus: the main window shows `shown` with
/// editor A focused (the app's focused pane), and the second window shows
/// `other`, where editor C sits beside terminal pane B and has that window's
/// focus.
struct TwoWindows {
    shown: Uuid,
    other: Uuid,
    secondary: WindowHandle<WorkspaceWindow>,
    a: Uuid,
    b: Uuid,
    c: Uuid,
    a_focus: FocusHandle,
    c_focus: FocusHandle,
}

fn two_windows(cx: &mut TestAppContext, main: WindowHandle<MuxelApp>) -> TwoWindows {
    let shown = project(cx, main, "main window");
    let other = project(cx, main, "second window");
    let (a_path, c_path) = main
        .update(cx, |app, _, _| {
            (
                text_file(app, shown, "a.txt"),
                text_file(app, other, "c.txt"),
            )
        })
        .unwrap();
    let near = ResourceOrigin::Chrome { near: None };
    let a = open_file(cx, main, main, shown, &a_path, near);
    let secondary = secondary_window(cx, main, other);
    let b = main.update(cx, |app, _, _| pane(app, other, None)).unwrap();
    let c = open_file(cx, main, secondary, other, &c_path, ResourceOrigin::Pane(b));
    main.update(cx, |app, window, cx| app.focus_instance(a, window, cx))
        .unwrap();
    let (a_focus, c_focus) = (editor_focus(cx, main, a), editor_focus(cx, main, c));
    assert_eq!(focused(cx, secondary), Some(c_focus.clone()));
    TwoWindows {
        shown,
        other,
        secondary,
        a,
        b,
        c,
        a_focus,
        c_focus,
    }
}

impl TwoWindows {
    /// A middle-click on `url` in pane `from`, shown in `window`.
    fn middle_click(
        &self,
        cx: &mut TestAppContext,
        main: WindowHandle<MuxelApp>,
        window: impl Into<AnyWindowHandle>,
        url: String,
        from: Uuid,
    ) {
        let app = main.entity(cx).unwrap();
        let link = muxel_terminal::OpenLinkBackground { url, pane: from };
        cx.update_window(window.into(), |_, window, cx| {
            app.update(cx, |app, cx| app.on_open_link_background(&link, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// Each window still has its own focus, A is still the app's focused
    /// pane, and C, which has the second window's focus, is still in view.
    fn assert_focus_kept(&self, cx: &mut TestAppContext, main: WindowHandle<MuxelApp>, open: &str) {
        let secondary = focused(cx, self.secondary);
        assert_eq!(
            secondary,
            Some(self.c_focus.clone()),
            "{open}: the second window lost its focus"
        );
        let main_focus = focused(cx, main);
        assert_eq!(
            main_focus,
            Some(self.a_focus.clone()),
            "{open}: the main window lost its focus"
        );
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(self.a), "{open}");
            let front = front_tab(app, self.other, self.c);
            assert_eq!(
                front, self.c,
                "{open}: the second window's focused tab was hidden"
            );
        })
        .unwrap();
    }
}

#[test]
fn ctl_open_waits_for_selection_in_the_window_showing_the_project() {
    use super::control_api::request_tests::ask;
    use serde_json::json;

    with_app(|cx, main| {
        let w = two_windows(cx, main);
        let app = main.entity(cx).unwrap();
        main.update(cx, |app, _, _| {
            app.settings.control_enabled = true;
            app.settings.browser_enabled = true;
        })
        .unwrap();
        to_front(cx, main.into());
        let url = "https://example.test/path";
        let command = json!({"cmd":"open","project":"second window","url":url});
        let reply = ask(cx, main, 17, command.clone());
        assert_eq!(reply["ok"], true, "{reply}");
        let page: Uuid = serde_json::from_value(reply["result"]["uuid"].clone()).unwrap();
        w.secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| {
                    assert_eq!(front_tab(app, w.other, page), w.c);
                    assert!(app.browser_view(page).is_none());
                    // A restore pass visits even the tabs behind the one in front.
                    app.spawn_project_pane(page, window, cx);
                    assert!(app.browser_view(page).is_none());
                })
            })
            .unwrap();
        assert_eq!(reply["result"]["waiting"], true, "{reply}");
        assert_eq!(cx.update(|cx| cx.active_window()), Some(main.into()));
        w.assert_focus_kept(cx, main, "ctl open");

        to_front(cx, w.secondary.into());
        w.secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| app.focus_instance(page, window, cx))
            })
            .unwrap();
        to_front(cx, main.into());
        let again = ask(cx, main, 17, command);
        assert_eq!(again["result"]["uuid"], page.to_string(), "{again}");
        assert_eq!(again["result"]["waiting"], false, "{again}");
        assert_eq!(cx.update(|cx| cx.active_window()), Some(main.into()));
        app.read_with(cx, |app, cx| {
            let view = app.browsers[&page].read(cx);
            assert_eq!(view.url(), url);
            assert_eq!(view.host_window_for_test(), w.secondary.window_id());
            assert_eq!(view.reloads_for_test(), 0);
        });
    });
}

#[test]
fn ctl_open_waits_for_the_window_to_be_active_even_for_the_first_tab() {
    use super::control_api::request_tests::ask_from;
    use serde_json::json;

    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        app.update(cx, |app, _| {
            add_project(app, main, "visible");
            app.settings.control_enabled = true;
            app.settings.browser_enabled = true;
        });
        let other = cx.add_window(|_, _| gpui::Empty);
        to_front(cx, other.into());
        let request = json!({"cmd":"open","project":"visible","url":"https://example.test/path"});
        let reply = ask_from(cx, &app, 17, request.clone(), None, |_| {});
        let page: Uuid = serde_json::from_value(reply["result"]["uuid"].clone()).unwrap();
        app.read_with(cx, |app, _| {
            assert!(app.browser_view(page).is_none());
            assert_eq!(app.workspace.instance(page).unwrap().title, "example.test");
        });
        assert_eq!(reply["result"]["waiting"], true, "{reply}");
        assert_eq!(cx.update(|cx| cx.active_window()), Some(other.into()));
        to_front(cx, main);
        app.read_with(cx, |app, cx| {
            assert_eq!(
                app.browsers[&page].read(cx).url(),
                "https://example.test/path"
            );
        });
        let again = ask_from(cx, &app, 17, request, None, |_| {});
        assert_eq!(again["result"]["uuid"], page.to_string(), "{again}");
        assert_eq!(again["result"]["waiting"], false, "{again}");
    });
}

#[test]
fn ctl_open_does_not_delay_an_ordinary_hidden_page_on_restore() {
    with_app(|cx, main| {
        let pid = project(cx, main, "visible");
        main.update(cx, |app, window, cx| {
            let front = pane(app, pid, None);
            let tab = Instance::browser(pid, "https://saved.test/path".into());
            let page = tab.id;
            app.workspace.add_instance(tab);
            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
            assert!(add_tab(layout, front, page));
            app.workspace.show_tab(front);
            app.spawn_project_pane(page, window, cx);
            assert_eq!(front_tab(app, pid, page), front);
            assert_eq!(app.instance_title(page, cx).as_ref(), "saved.test");
        })
        .unwrap();
    });
}

#[test]
fn ctl_open_a_waiting_tab_does_not_ask_for_the_remote_password_again() {
    use super::control_api::request_tests::ask;
    use muxel_core::{RemoteHost, RemoteRef, SshAuth};
    use serde_json::json;

    with_app(|cx, main| {
        project(cx, main, "visible");
        let pid = project(cx, main, "remote");
        main.update(cx, |app, _, _| {
            app.settings.control_enabled = true;
            app.settings.browser_enabled = true;
        })
        .unwrap();
        let request = json!({"cmd":"open","project":"remote","url":"https://example.test/"});
        let reply = ask(cx, main, 17, request);
        assert_eq!(reply["result"]["waiting"], true, "{reply}");
        main.update(cx, |app, window, cx| {
            // A project whose layout was already reconciled needs no second
            // connection just because its waiting tab has no view.
            let mut host = RemoteHost::new("fixture", "unused.invalid");
            host.auth = SshAuth::Password;
            app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
                host_id: host.id,
                remote_root: "/fixture".into(),
            });
            app.remotes.push(host);
            app.remote_synced.insert(pid);
            app.workspace.active_project = Some(pid);
            app.ensure_project_terminals(pid, window, cx);
            assert!(app.password_prompt.is_none());
        })
        .unwrap();
    });
}

#[test]
fn ctl_open_loads_the_first_tab_only_if_the_project_is_on_screen() {
    use super::control_api::request_tests::ask;
    use serde_json::json;

    with_app(|cx, main| {
        let visible = project(cx, main, "visible");
        project(cx, main, "hidden");
        to_front(cx, main.into());
        main.update(cx, |app, _, _| {
            app.settings.control_enabled = true;
            app.settings.browser_enabled = true;
        })
        .unwrap();
        for (name, waiting) in [("hidden", true), ("visible", false)] {
            let request = json!({"cmd":"open","project":name,"url":"https://example.test/"});
            let reply = ask(cx, main, 17, request);
            assert_eq!(reply["result"]["waiting"], waiting, "{reply}");
            let page: Uuid = serde_json::from_value(reply["result"]["uuid"].clone()).unwrap();
            main.read_with(cx, |app, _| {
                assert_eq!(app.workspace.active_project, Some(visible));
                assert_eq!(app.browser_view(page).is_none(), waiting);
            })
            .unwrap();
        }
    });
}

#[test]
fn a_background_open_leaves_each_windows_focus_its_own() {
    with_app(|cx, main| {
        let w = two_windows(cx, main);
        let d = main
            .update(cx, |app, _, _| text_file(app, w.other, "d.txt"))
            .unwrap();

        // A middle-click on a path in B, in the second window.
        w.middle_click(cx, main, w.secondary, muxel_terminal::file_uri(&d), w.b);
        w.assert_focus_kept(cx, main, "a new file");
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 3, "the link opened no editor");
            assert_eq!(group(app, w.other, w.c).len(), 2, "beside B, in C's group");
        })
        .unwrap();

        // The same path middle-clicked in the main window reuses that file.
        let caller = main
            .update(cx, |app, _, _| pane(app, w.shown, Some(w.a)))
            .unwrap();
        w.middle_click(cx, main, main, muxel_terminal::file_uri(&d), caller);
        w.assert_focus_kept(cx, main, "a reused file");
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 3, "the file opened twice");
        })
        .unwrap();
    });
}

/// Going to a link's line moves the editor's cursor, which focuses the editor
/// in the window the open runs in.
#[test]
fn a_background_link_to_a_line_leaves_each_windows_focus_its_own() {
    with_app(|cx, main| {
        let w = two_windows(cx, main);
        let e = main
            .update(cx, |app, _, _| text_file(app, w.other, "e.txt"))
            .unwrap();
        let url = format!("{}#L2", muxel_terminal::file_uri(&e));

        w.middle_click(cx, main, w.secondary, url.clone(), w.b);
        w.assert_focus_kept(cx, main, "a new file at a line");
        // Again from the main window, where the file is the other window's.
        let caller = main
            .update(cx, |app, _, _| pane(app, w.shown, Some(w.a)))
            .unwrap();
        w.middle_click(cx, main, main, url, caller);
        w.assert_focus_kept(cx, main, "a reused file at a line");
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 3, "the file opened twice");
        })
        .unwrap();
    });
}

/// Reopening a clean file that changed on disk reloads it, which focuses its
/// editor in the window the open runs in.
#[test]
fn a_background_reopen_of_a_changed_file_leaves_each_windows_focus_its_own() {
    with_app(|cx, main| {
        let w = two_windows(cx, main);
        let d = main
            .update(cx, |app, _, _| text_file(app, w.other, "d.txt"))
            .unwrap();
        w.middle_click(cx, main, w.secondary, muxel_terminal::file_uri(&d), w.b);

        std::fs::write(&d, "changed\n").unwrap();
        w.middle_click(cx, main, w.secondary, muxel_terminal::file_uri(&d), w.b);
        w.assert_focus_kept(cx, main, "a reload in the file's window");
        // Again from the main window, where the file is the other window's.
        std::fs::write(&d, "changed again\n").unwrap();
        let caller = main
            .update(cx, |app, _, _| pane(app, w.shown, Some(w.a)))
            .unwrap();
        w.middle_click(cx, main, main, muxel_terminal::file_uri(&d), caller);
        w.assert_focus_kept(cx, main, "a reload from another window");
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 3, "the file opened twice");
        })
        .unwrap();
    });
}

/// A live terminal in `pid`, made in `window`: a shell that prints a line and
/// waits, so its pane draws the terminal rather than the starting cue.
fn live_terminal(
    app: &mut MuxelApp,
    pid: Uuid,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, Entity<TerminalView>) {
    let mut instance = Instance::shell(pid);
    instance.program = Some("cmd.exe".into());
    instance.args = ["/d", "/k", "echo", "ready"].map(String::from).into();
    let iid = instance.id;
    let spec = CommandSpec::program("cmd.exe", instance.args.clone());
    app.workspace.add_instance(instance);
    let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the terminal");
    let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
    app.terminals.insert(iid, view.clone());
    (iid, view)
}

#[test]
fn open_in_new_tab_from_a_terminals_menu_keeps_focus_where_the_menu_leaves_it() {
    with_app_drawing(true, |cx, main| {
        project(cx, main, "main window");
        let pid = project(cx, main, "second window");
        main.update(cx, |app, window, cx| {
            let display = cx.displays().into_iter().next().expect("a test display");
            app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (secondary, f_path) = main
            .read_with(cx, |app, _| {
                let own = app.secondary_windows.iter().find(|s| s.pid == pid);
                let own = own.expect("the project's window").handle;
                (own, text_file(app, pid, "f.txt"))
            })
            .unwrap();
        // Terminal B and file F share a group, with B in front; A, beside
        // them, has the window's focus.
        let near = ResourceOrigin::Chrome { near: None };
        let f = open_file(cx, main, secondary, pid, &f_path, near);
        let app = main.entity(cx).unwrap();
        let (a, b, b_view) = cx
            .update_window(secondary, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (b, b_view) = live_terminal(app, pid, window, cx);
                    let (a, _) = live_terminal(app, pid, window, cx);
                    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                    assert!(add_tab(layout, f, b));
                    assert!(split(layout, b, SplitDirection::Horizontal, a));
                    app.focus_instance(a, window, cx);
                    (a, b, b_view)
                })
            })
            .unwrap();
        // A right-click lands on a drawn terminal. Wait until the window's last
        // frame holds B's terminal under the window's root, so the menu's
        // action has B's node to start from; on a missing node it's a no-op.
        let (root, b_focus) = main
            .read_with(cx, |app, cx| {
                let own = app.secondary_windows.iter().find(|s| s.pid == pid);
                let root = own.unwrap().view.read(cx).focus_handle.clone();
                (root, b_view.read(cx).focus_handle(cx))
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // The real shell and GPUI's virtual paint timers both advance
            // before the pane draws its terminal and the window redraws.
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            let drawn = cx
                .update_window(secondary, |_, window, _| root.contains(&b_focus, window))
                .unwrap();
            if drawn {
                break;
            }
            assert!(Instant::now() < deadline, "B's terminal never drew");
            std::thread::sleep(Duration::from_millis(20));
        }
        let a_focus = main
            .read_with(cx, |app, cx| app.terminals[&a].read(cx).focus_handle(cx))
            .unwrap();
        assert_eq!(focused(cx, secondary), Some(a_focus.clone()));

        // Right-click F's path in B and choose Open in new tab. The item runs
        // inside B's own update with the menu focused, and dismissing the
        // menu then gives the focus back to A.
        let menu = cx.update(|cx| cx.focus_handle());
        let url = muxel_terminal::file_uri(&f_path);
        cx.update_window(secondary, |_, window, cx| {
            b_view.update(cx, |terminal, cx| {
                window.focus(&menu, cx);
                super::open_link_from_menu(terminal, url, true, window, cx);
                window.focus(&a_focus, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();

        assert_eq!(focused(cx, secondary), Some(a_focus));
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 1, "the file opened twice");
            let front = front_tab(app, pid, b);
            let name = [(a, "A"), (b, "B"), (f, "F")]
                .into_iter()
                .find(|(iid, _)| *iid == front)
                .map(|(_, name)| name);
            assert_eq!(
                front, f,
                "the file didn't come forward: {name:?} is in front"
            );
            assert_eq!(app.active_instance, Some(a));
        })
        .unwrap();
    });
}

/// A recording in which nobody speaks, started with the hold key or the button.
pub(super) fn record(app: &mut MuxelApp, held: bool) {
    let pending = app
        .pending_inputs
        .begin(super::pending_input::PendingKind::Dictation, None)
        .unwrap();
    app.stt_recording = Some((crate::stt::Recording::silent(), pending));
    app.stt_state = super::SttState::Recording;
    app.stt_hold = held;
}

/// Stop, and Quit, turn the microphone off in the same call. Here no background
/// job has run yet, as when every worker is busy.
#[test]
fn stopping_a_dictation_turns_the_microphone_off_at_once() {
    with_app(|cx, main| {
        project(cx, main, "main window");
        let on = main
            .update(cx, |app, window, cx| {
                let mut on = Vec::new();
                for how in ["Stop", "Quit"] {
                    record(app, false);
                    let (recording, _) = app.stt_recording.as_ref().unwrap();
                    let off = recording.off();
                    if how == "Stop" {
                        app.toggle_speech(window, cx);
                    } else {
                        app.interrupt_pending_input(cx);
                    }
                    if !off.load(std::sync::atomic::Ordering::Relaxed) {
                        on.push(how);
                    }
                }
                on
            })
            .unwrap();
        assert!(on.is_empty(), "the microphone is still on after {on:?}");
    });
}

/// The words are for an agent in the workspace they were spoken in, also while
/// they are being transcribed. The selector doesn't show that the microphone is
/// on, so there is no recording while it is up.
#[test]
fn a_dictation_ends_with_its_workspace() {
    with_app(|cx, main| {
        project(cx, main, "workspace A");
        let app = main.entity(cx).unwrap();
        let ended = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, _| {
                app.stt_recording.is_none() && app.stt_state == super::SttState::Idle
            })
        };

        let mut kept = Vec::new();
        for (deleting, transcribing) in [(false, false), (false, true), (true, false), (true, true)]
        {
            main.update(cx, |app, window, cx| {
                let workspace = Uuid::new_v4();
                app.enter_workspace(workspace, window, cx);
                assert_eq!(app.current_workspace, Some(workspace));
                record(app, false);
                if transcribing {
                    app.toggle_speech(window, cx);
                    assert!(matches!(app.stt_state, super::SttState::Busy(_)));
                }
                if deleting {
                    // The only workspace there is can't be deleted.
                    app.update_workspaces_index(|index| {
                        let ids = [workspace, Uuid::new_v4()];
                        index
                            .workspaces
                            .extend(ids.map(|id| muxel_core::WorkspaceMeta {
                                id,
                                name: "fixture".into(),
                            }));
                    });
                    app.delete_workspace(workspace, cx);
                } else {
                    app.enter_workspace(Uuid::new_v4(), window, cx);
                }
                assert_ne!(app.current_workspace, Some(workspace));
            })
            .unwrap();
            let at_once = ended(cx);
            // Nothing said there turns up later, and no error does.
            cx.run_until_parked();
            if !(at_once && ended(cx)) {
                let how = if deleting { "deleting" } else { "switching" };
                let what = if transcribing {
                    "transcription"
                } else {
                    "recording"
                };
                kept.push(format!("{how}: {what}"));
            }
        }

        for (held, how) in [(true, "held key"), (false, "button")] {
            app.update(cx, |app, cx| {
                record(app, held);
                app.open_workspace_selector(cx);
            });
            if !ended(cx) {
                kept.push(format!("the selector: {how}"));
            }
        }
        // The shortcut in a project's window. With no agent to dictate to, a try
        // ends in an error before it opens the microphone.
        main.update(cx, |app, window, cx| {
            app.drop_recording();
            app.toggle_speech(window, cx);
        })
        .unwrap();
        if !ended(cx) {
            kept.push("the selector: a new try".into());
        }
        assert!(kept.is_empty(), "still there after {kept:?}");
    });
}

/// The hold-to-talk key, pressed after a dictation that failed. With no agent to
/// dictate to, each try fails before it opens the microphone.
#[test]
fn hold_to_talk_tries_once_per_press_after_an_error() {
    with_app(|cx, main| {
        project(cx, main, "main window");
        // Its window opens without the keyboard, and nobody goes there.
        let pid = project(cx, main, "second window");
        main.update(cx, |app, window, cx| {
            let display = cx.displays().into_iter().next().expect("a test display");
            app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        let app = main.entity(cx).unwrap();
        // Whether the key going down made a new try, in place of the last error.
        let tries = |cx: &mut TestAppContext| {
            app.update(cx, |app, cx| {
                let last = super::SttState::Error {
                    message: "the last one".into(),
                    mic: false,
                };
                app.stt_state = last.clone();
                app.start_hold(cx);
                app.stt_state != last
            })
        };
        let to_front = |cx: &mut TestAppContext| {
            main.update(cx, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
        };
        to_front(cx);
        assert!(tries(cx), "the last error blocks the key");
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(!tries(cx), "a held key tried again");
        main.update(cx, |app, window, cx| app.stop_hold(window, cx))
            .unwrap();
        assert!(tries(cx), "the key came up");

        // Now it comes up in another app.
        leave(cx, main.into());
        to_front(cx);
        assert!(tries(cx), "the key came up in another app");
    });
}

/// Go from `window` to another app and stay there.
fn leave(cx: &mut TestAppContext, window: AnyWindowHandle) {
    gpui::VisualTestContext::from_window(window, cx).deactivate_window();
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
    }
}

/// Started straight into a project's own window, on a desktop that won't bring
/// the main one forward, the main window never has the keyboard.
#[test]
fn leaving_ends_a_hold_when_the_main_window_never_had_the_keyboard() {
    with_app(|cx, main| {
        project(cx, main, "main window");
        let pid = project(cx, main, "second window");
        let second: AnyWindowHandle = secondary_window(cx, main, pid).into();
        cx.update_window(second, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        let app = main.entity(cx).unwrap();
        app.update(cx, |app, cx| app.start_hold(cx));
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(app.read_with(cx, |app, _| app.stt_hold), "nobody left");
        leave(cx, second);
        assert!(!app.read_with(cx, |app, _| app.stt_hold), "still held");
    });
}

/// A page in a project window keeps what the user is typing in its address
/// bar. The tick that syncs the page runs in the main window, where that
/// address bar never has focus, so a sync judged there replaced the typing.
#[test]
fn typing_in_a_project_windows_page_address_bar_survives_the_tick() {
    with_app(|cx, main| {
        project(cx, main, "main window");
        let pid = project(cx, main, "second window");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let secondary = secondary_window(cx, main, pid);
        let app = main.entity(cx).unwrap();
        let page = cx
            .update_window(secondary.into(), |_, window, cx| {
                app.update(cx, |app, cx| {
                    let url = "https://example.test/first".to_string();
                    let near = ResourceOrigin::Pane(caller);
                    app.open_browser_in_project(
                        pid,
                        url,
                        near,
                        None,
                        OpenFocus::Background,
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
            .unwrap();
        let view = main
            .read_with(cx, |app, _| app.browsers[&page].clone())
            .unwrap();

        // The user starts typing an address while the page follows a link.
        cx.update_window(secondary.into(), |_, window, cx| {
            view.update(cx, |view, cx| {
                view.type_address_for_test("example.test/sec", window, cx)
            })
        })
        .unwrap();
        view.update(cx, |view, _| {
            view.commit_for_test("https://example.test/second")
        });
        main.update(cx, |app, window, cx| app.tick(window, cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(
            view.read_with(cx, |view, cx| view.address_for_test(cx)),
            "example.test/sec",
            "the tick replaced what the user was typing"
        );
        let synced = main
            .read_with(cx, |app, _| {
                app.workspace.instance(page).unwrap().browser_url.clone()
            })
            .unwrap();
        assert_eq!(
            synced.as_deref(),
            Some("https://example.test/second"),
            "the tick didn't sync the page"
        );
    });
}

#[test]
fn a_link_in_a_popped_out_terminal_opens_in_its_projects_window() {
    with_app_drawing(true, |cx, main| {
        let shown = project(cx, main, "main window");
        let pid = project(cx, main, "popped out");
        let (term, view) = main
            .update(cx, |app, window, cx| {
                let mut instance = Instance::shell(pid);
                instance.program = Some("cmd.exe".into());
                instance.args = WAIT.map(String::from).into();
                let iid = instance.id;
                let spec = CommandSpec::program("cmd.exe", instance.args.clone());
                app.workspace.add_instance(instance);
                let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the terminal");
                let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                app.terminals.insert(iid, view.clone());
                app.pop_out_instance(iid, window, cx);
                let display = cx.displays().into_iter().next().expect("a test display");
                app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
                (iid, view)
            })
            .unwrap();
        cx.run_until_parked();
        let (popout, secondary) = main
            .read_with(cx, |app, _| {
                let own = app.secondary_windows.iter().find(|s| s.pid == pid);
                (
                    app.popouts[&term].window,
                    own.expect("the project's window").handle,
                )
            })
            .unwrap();
        let drawn = super::POPOUT_TEST_RENDERS.with(|r| r.borrow().get(&term).copied());
        assert!(drawn.is_some(), "the popout never drew its terminal");
        let term_focus = view.read_with(cx, |view, cx| view.focus_handle(cx));
        let (first, second) = main
            .read_with(cx, |app, _| {
                (
                    text_file(app, pid, "first.txt"),
                    text_file(app, pid, "second.txt"),
                )
            })
            .unwrap();
        // A click in the terminal raises the link from its own focus node.
        let click = |cx: &mut TestAppContext, action: &dyn gpui::Action| {
            popout
                .update(cx, |_, window, cx| {
                    term_focus.dispatch_action(action, window, cx)
                })
                .unwrap();
            cx.run_until_parked();
        };

        let link = muxel_terminal::OpenLink {
            url: muxel_terminal::file_uri(&first),
            pane: term,
        };
        click(cx, &link);
        let opened = main
            .read_with(cx, |app, _| {
                assert_eq!(app.editors.len(), 1, "the link opened nothing");
                let opened = *app.editors.keys().next().unwrap();
                assert_eq!(group(app, pid, opened), [opened]);
                assert!(app.workspace.project(shown).unwrap().layout.is_none());
                opened
            })
            .unwrap();
        let opened_focus = editor_focus(cx, main, opened);
        assert_eq!(focused(cx, secondary), Some(opened_focus.clone()));
        assert_eq!(focused(cx, popout), Some(term_focus.clone()));

        // A middle-click opens beside it and moves no focus.
        let link = muxel_terminal::OpenLinkBackground {
            url: muxel_terminal::file_uri(&second),
            pane: term,
        };
        click(cx, &link);
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 2, "the link opened nothing");
            assert_eq!(group(app, pid, opened).len(), 2);
        })
        .unwrap();
        assert_eq!(focused(cx, secondary), Some(opened_focus));
        assert_eq!(focused(cx, popout), Some(term_focus.clone()));
    });
}

#[test]
fn reopening_a_file_from_another_project_shows_its_project() {
    with_app(|cx, main| {
        let first = project(cx, main, "first");
        let second = project(cx, main, "second");
        let notes = main
            .update(cx, |app, _, _| text_file(app, first, "notes.txt"))
            .unwrap();
        let near = ResourceOrigin::Chrome { near: None };
        let open = open_file(cx, main, main, first, &notes, near);
        let caller = main
            .update(cx, |app, window, cx| {
                app.select_project(second, window, cx);
                pane(app, second, None)
            })
            .unwrap();

        // A Ctrl+click on its path in the second project, in the same window.
        main.update(cx, |app, window, cx| {
            let link = muxel_terminal::OpenLink {
                url: muxel_terminal::file_uri(&notes),
                pane: caller,
            };
            app.on_open_link(&link, window, cx);
        })
        .unwrap();

        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 1, "the file opened twice");
            assert_eq!(
                app.workspace.active_project,
                Some(first),
                "the file's project isn't shown"
            );
            assert_eq!(app.active_instance, Some(open));
        })
        .unwrap();
        assert_eq!(focused(cx, main), Some(editor_focus(cx, main, open)));
    });
}

#[test]
fn reopening_a_file_or_diff_shown_in_another_window_focuses_it_there() {
    with_app(|cx, main| {
        let first = project(cx, main, "first");
        let second = project(cx, main, "second");
        let caller = main
            .update(cx, |app, window, cx| {
                app.select_project(second, window, cx);
                pane(app, second, None)
            })
            .unwrap();
        let secondary = secondary_window(cx, main, first);
        let (notes, todo, root) = main
            .update(cx, |app, _, _| {
                let root = app.workspace.project(first).unwrap().root_path.clone();
                let notes = text_file(app, first, "notes.txt");
                (notes, text_file(app, first, "todo.txt"), root)
            })
            .unwrap();
        let seed = ResourceOrigin::Chrome { near: None };
        let notes_editor = open_file(cx, main, secondary, first, &notes, seed);
        let near = ResourceOrigin::Chrome {
            near: Some(notes_editor),
        };
        let app = main.entity(cx).unwrap();
        let diff = secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.open_diff_for_dir(first, root.clone(), near, window, cx);
                    app.active_instance.unwrap()
                })
            })
            .unwrap();
        // The second window's focus moves off both before they're reopened.
        let todo_editor = open_file(cx, main, secondary, first, &todo, near);
        let main_focus = focused(cx, main);

        main.update(cx, |app, window, cx| {
            let link = muxel_terminal::OpenLink {
                url: muxel_terminal::file_uri(&notes),
                pane: caller,
            };
            app.on_open_link(&link, window, cx);
        })
        .unwrap();
        assert_eq!(
            focused(cx, main),
            main_focus,
            "the main window was handed the other window's pane"
        );
        assert_eq!(
            focused(cx, secondary),
            Some(editor_focus(cx, main, notes_editor))
        );
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 3, "the file opened twice");
            assert_eq!(app.workspace.active_project, Some(second));
            assert_eq!(app.active_instance, Some(notes_editor));
        })
        .unwrap();

        // The same for the project diff, reopened from the second project.
        let origin = ResourceOrigin::Pane(caller);
        main.update(cx, |app, window, cx| {
            app.open_diff_for_dir(second, root.clone(), origin, window, cx)
        })
        .unwrap();
        assert_eq!(focused(cx, main), main_focus);
        assert_eq!(focused(cx, secondary), Some(editor_focus(cx, main, diff)));
        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 3, "the diff opened twice");
            assert_eq!(app.active_instance, Some(diff));
        })
        .unwrap();

        // Going to a line, and reloading a changed file, both focus the editor
        // in the window they run in: here, the main window.
        std::fs::write(&todo, "changed\n").unwrap();
        main.update(cx, |app, window, cx| {
            let link = muxel_terminal::OpenLink {
                url: format!("{}#L2", muxel_terminal::file_uri(&todo)),
                pane: caller,
            };
            app.on_open_link(&link, window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            focused(cx, main),
            main_focus,
            "the main window was handed the other window's file"
        );
        assert_eq!(
            focused(cx, secondary),
            Some(editor_focus(cx, main, todo_editor))
        );
    });
}

/// A popped-out file or diff has left the layout but is still open: opening it
/// again focuses it in its own window, which comes to the front, rather than
/// docking a second copy. A link to a line of a changed file reloads it and
/// moves its cursor there, in its own window: the caller keeps its focus.
#[test]
fn reopening_a_popped_out_file_or_diff_focuses_its_window_instead_of_docking_a_copy() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let (caller, notes, root) = main
            .update(cx, |app, _, _| {
                let root = app.workspace.project(pid).unwrap().root_path.clone();
                (pane(app, pid, None), text_file(app, pid, "notes.txt"), root)
            })
            .unwrap();
        let near = ResourceOrigin::Pane(caller);
        let file = open_file(cx, main, main, pid, &notes, near);
        let diff = main
            .update(cx, |app, window, cx| {
                app.open_diff_for_dir(pid, root.clone(), near, window, cx);
                app.active_instance.unwrap()
            })
            .unwrap();
        main.update(cx, |app, window, cx| {
            app.pop_out_instance(file, window, cx);
            app.pop_out_instance(diff, window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        let popped = |cx: &mut TestAppContext, iid: Uuid| {
            main.read_with(cx, |app, cx| {
                let popout = &app.popouts[&iid];
                (popout.window, popout.view.focus_handle(cx))
            })
            .unwrap()
        };
        let (file_window, file_focus) = popped(cx, file);
        let (diff_window, diff_focus) = popped(cx, diff);
        for window in [file_window, diff_window] {
            window.update(cx, |_, window, cx| window.blur(cx)).unwrap();
        }
        let main_focus = focused(cx, main);
        let still_one_of_each = |cx: &mut TestAppContext, what: &str| {
            main.read_with(cx, |app, _| {
                assert!(app.editors.is_empty(), "the {what} was docked again");
                assert_eq!(app.popouts.len(), 2);
                let docked = app.workspace.project(pid).unwrap().instances();
                assert_eq!(docked, [caller], "the {what} was docked again");
            })
            .unwrap();
        };

        let activate_main = |cx: &mut TestAppContext| {
            main.update(cx, |_, window, _| window.activate_window())
                .unwrap();
        };
        let active = |cx: &mut TestAppContext| cx.update(|cx| cx.active_window());

        std::fs::write(&notes, "first\nsecond\n").unwrap();
        activate_main(cx);
        main.update(cx, |app, window, cx| {
            let link = muxel_terminal::OpenLink {
                url: format!("{}#L2", muxel_terminal::file_uri(&notes)),
                pane: caller,
            };
            app.on_open_link(&link, window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        still_one_of_each(cx, "file");
        main.read_with(cx, |app, cx| {
            let editor = app.open_editor_view(file).unwrap();
            assert_eq!(editor.read(cx).text(cx), "first\nsecond\n");
            assert_eq!(editor.read(cx).cursor(cx).line, 1, "the line jump");
        })
        .unwrap();
        assert_eq!(
            focused(cx, main),
            main_focus,
            "the main window was handed the popped-out file"
        );
        assert_eq!(focused(cx, file_window), Some(file_focus));
        assert_eq!(active(cx), Some(file_window.into()));

        activate_main(cx);
        main.update(cx, |app, window, cx| {
            app.open_diff_for_dir(pid, root.clone(), near, window, cx)
        })
        .unwrap();
        cx.run_until_parked();
        still_one_of_each(cx, "diff");
        assert_eq!(focused(cx, diff_window), Some(diff_focus));
        assert_eq!(focused(cx, main), main_focus);
        assert_eq!(active(cx), Some(diff_window.into()));
    });
}

/// A popped-out page is found by the page it shows now: opening that page
/// again focuses the pop-out, whose window comes to the front, rather than
/// docking a copy.
#[test]
fn reopening_the_page_a_popped_out_browser_went_to_focuses_it() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let near = ResourceOrigin::Pane(caller);
        let open = |cx: &mut TestAppContext, url: &str| {
            main.update(cx, |app, window, cx| {
                let url = url.to_string();
                app.open_browser_in_project(pid, url, near, None, OpenFocus::Focus, window, cx)
            })
            .unwrap()
            .unwrap()
        };
        let page = open(cx, "https://example.test/first");
        main.update(cx, |app, window, cx| app.pop_out_instance(page, window, cx))
            .unwrap();
        cx.run_until_parked();
        let (page_window, view) = main
            .read_with(cx, |app, _| {
                let popout = &app.popouts[&page];
                let PaneView::Browser(view) = &popout.view else {
                    panic!("the pop-out isn't a browser");
                };
                (popout.window, view.clone())
            })
            .unwrap();
        // As its address bar does: the page moves on, and its instance's URL
        // stays behind until a tick syncs it.
        view.update(cx, |view, cx| {
            view.navigate("https://example.test/second", cx)
        });
        page_window
            .update(cx, |_, window, cx| window.blur(cx))
            .unwrap();
        let main_focus = focused(cx, main);
        main.update(cx, |_, window, _| window.activate_window())
            .unwrap();

        let reopened = open(cx, "https://example.test/second");
        cx.run_until_parked();
        main.read_with(cx, |app, _| {
            assert_eq!(reopened, page, "the page was docked again");
            assert!(app.browsers.is_empty(), "the page was docked again");
            assert_eq!(app.popouts.len(), 1);
            let docked = app.workspace.project(pid).unwrap().instances();
            assert_eq!(docked, [caller], "the page was docked again");
        })
        .unwrap();
        let page_focus = main
            .read_with(cx, |app, cx| app.popouts[&page].view.focus_handle(cx))
            .unwrap();
        assert_eq!(focused(cx, page_window), Some(page_focus));
        assert_eq!(focused(cx, main), main_focus);
        assert_eq!(cx.update(|cx| cx.active_window()), Some(page_window.into()));
    });
}

/// A link clicked in a page, or a redirect, moves it before the tick syncs
/// that to its instance: a popped-out page is found at the page its webview is
/// on, not the one it left. An address-bar navigation that hasn't committed
/// counts as where it's going. The tick then syncs the page in its own window.
#[test]
fn a_popped_out_page_is_found_where_its_webview_is_before_the_tick() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let near = ResourceOrigin::Pane(caller);
        let open = |cx: &mut TestAppContext, url: &str| {
            main.update(cx, |app, window, cx| {
                let url = url.to_string();
                app.open_browser_in_project(pid, url, near, None, OpenFocus::Focus, window, cx)
            })
            .unwrap()
            .unwrap()
        };
        let page = open(cx, "https://example.test/first");
        main.update(cx, |app, window, cx| app.pop_out_instance(page, window, cx))
            .unwrap();
        cx.run_until_parked();
        let view = main
            .read_with(cx, |app, _| match &app.popouts[&page].view {
                PaneView::Browser(view) => view.clone(),
                _ => panic!("the pop-out isn't a browser"),
            })
            .unwrap();
        let docked = |cx: &mut TestAppContext| {
            main.read_with(cx, |app, _| app.workspace.project(pid).unwrap().instances())
                .unwrap()
        };

        view.update(cx, |view, _| {
            view.commit_for_test("https://example.test/second")
        });
        assert_eq!(
            open(cx, "https://example.test/second"),
            page,
            "the page it went to was docked again"
        );
        assert_eq!(docked(cx), [caller], "the page it went to was docked again");
        assert_ne!(
            open(cx, "https://example.test/first"),
            page,
            "the page it left reopened the page it went to"
        );

        view.update(cx, |view, cx| {
            view.navigate("https://example.test/third", cx)
        });
        assert_eq!(
            open(cx, "https://example.test/third"),
            page,
            "an address-bar navigation that hasn't committed was lost"
        );

        view.update(cx, |view, _| {
            view.commit_for_test("https://example.test/fourth")
        });
        main.update(cx, |app, window, cx| app.tick(window, cx))
            .unwrap();
        cx.run_until_parked();
        main.read_with(cx, |app, cx| {
            let synced = app.workspace.instance(page).unwrap().browser_url.as_deref();
            assert_eq!(
                synced,
                Some("https://example.test/fourth"),
                "the tick didn't sync the popped-out page"
            );
            assert_eq!(view.read(cx).url(), "https://example.test/fourth");
        })
        .unwrap();
    });
}

/// Open `url` beside `caller` and pop it out: the page, its window and its view.
fn popped_out_page(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    pid: Uuid,
    caller: Uuid,
    url: &str,
) -> (Uuid, AnyWindowHandle, Entity<crate::browser::BrowserView>) {
    let page = main
        .update(cx, |app, window, cx| {
            let near = ResourceOrigin::Pane(caller);
            let url = url.to_string();
            app.open_browser_in_project(pid, url, near, None, OpenFocus::Focus, window, cx)
        })
        .unwrap()
        .unwrap();
    main.update(cx, |app, window, cx| app.pop_out_instance(page, window, cx))
        .unwrap();
    cx.run_until_parked();
    main.read_with(cx, |app, _| {
        let popout = &app.popouts[&page];
        match &popout.view {
            PaneView::Browser(view) => (page, popout.window.into(), view.clone()),
            _ => panic!("the pop-out isn't a browser"),
        }
    })
    .unwrap()
}

/// A link in a page that asks for a new window reaches the app as a request
/// the tick takes. From a popped-out page it opens as a link clicked in a
/// popped-out terminal does: docked in the page's project, whose window comes
/// to the front.
#[test]
fn a_popped_out_pages_new_window_opens_in_its_projects_window() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let (page, page_window, view) =
            popped_out_page(cx, main, pid, caller, "https://example.test/first");
        cx.update_window(page_window, |_, window, _| window.activate_window())
            .unwrap();
        assert_eq!(cx.update(|cx| cx.active_window()), Some(page_window));

        view.read_with(cx, |view, _| {
            view.request_window_for_test("https://example.test/popup")
        });
        main.update(cx, |app, window, cx| app.tick(window, cx))
            .unwrap();
        cx.run_until_parked();

        let opened = main
            .read_with(cx, |app, _| {
                let opened: Vec<Uuid> = app.browsers.keys().copied().collect();
                assert_eq!(opened.len(), 1, "the page's new window opened nothing");
                let url = app
                    .workspace
                    .instance(opened[0])
                    .unwrap()
                    .browser_url
                    .clone();
                assert_eq!(url.as_deref(), Some("https://example.test/popup"));
                let docked = app.workspace.project(pid).unwrap().instances();
                assert!(
                    docked.contains(&opened[0]),
                    "the new page isn't in the project"
                );
                assert!(app.popouts.contains_key(&page));
                opened[0]
            })
            .unwrap();
        let opened_focus = main
            .read_with(cx, |app, cx| {
                app.browsers[&opened].read(cx).focus_handle(cx)
            })
            .unwrap();
        assert_eq!(focused(cx, main), Some(opened_focus));
        assert_eq!(
            cx.update(|cx| cx.active_window()),
            Some(main.into()),
            "the new page opened behind the pop-out"
        );
    });
}

#[test]
fn a_docked_pages_new_window_uses_its_secondary_project_window_as_native_host() {
    with_app(|cx, main| {
        project(cx, main, "main window");
        let pid = project(cx, main, "second window");
        let secondary = secondary_window(cx, main, pid);
        let app = main.entity(cx).unwrap();
        let view = secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let page = app
                        .open_browser_in_project(
                            pid,
                            "https://example.test/start".into(),
                            ResourceOrigin::Chrome { near: None },
                            None,
                            OpenFocus::Focus,
                            window,
                            cx,
                        )
                        .unwrap();
                    app.browsers[&page].clone()
                })
            })
            .unwrap();
        let popup = "https://example.test/popup";
        view.read_with(cx, |view, _| view.request_window_for_test(popup));

        main.update(cx, |app, window, cx| app.tick(window, cx))
            .unwrap();
        cx.run_until_parked();

        main.read_with(cx, |app, cx| {
            let opened = app
                .workspace
                .project(pid)
                .unwrap()
                .instances()
                .into_iter()
                .find(|&iid| {
                    app.workspace.instance(iid).unwrap().browser_url.as_deref() == Some(popup)
                })
                .expect("the popup URL should open in the source page's project");
            assert_eq!(
                app.browsers[&opened].read(cx).host_window_for_test(),
                secondary.window_id()
            );
        })
        .unwrap();
    });
}

/// A click into a page never reaches GPUI either. In a popped-out page the tick
/// takes it in the page's window: an address bar that was typed in gives up
/// GPUI's focus, and the main window's focus and active pane stay as they were.
#[test]
fn a_click_into_a_popped_out_page_blurs_its_address_bar() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let (_, page_window, view) =
            popped_out_page(cx, main, pid, caller, "https://example.test/first");
        let address_focused = |cx: &mut TestAppContext| {
            cx.update_window(page_window, |_, window, cx| {
                view.read(cx).address_focused(window, cx)
            })
            .unwrap()
        };
        cx.update_window(page_window, |_, window, cx| {
            view.update(cx, |view, cx| view.focus_address_for_test(window, cx))
        })
        .unwrap();
        assert!(address_focused(cx));
        let main_focus = focused(cx, main);
        let active = main.read_with(cx, |app, _| app.active_instance).unwrap();

        view.read_with(cx, |view, _| view.click_page_for_test());
        main.update(cx, |app, window, cx| app.tick(window, cx))
            .unwrap();
        cx.run_until_parked();

        assert!(
            !address_focused(cx),
            "a click into the page left its address bar focused"
        );
        let page_focus = view.read_with(cx, |view, cx| view.focus_handle(cx));
        assert_eq!(focused(cx, page_window), Some(page_focus));
        assert_eq!(focused(cx, main), main_focus);
        let after = main.read_with(cx, |app, _| app.active_instance).unwrap();
        assert_eq!(
            after, active,
            "a click into the pop-out moved the active pane"
        );
    });
}

const POPUP: &str = "https://example.test/popup";
/// A link wry is still handing over when the page moves: it lands in the old
/// page's queue after the move, since wry sends from a thread of its own.
const LATE: &str = "https://example.test/late";

/// How many times `url` reached project `pid`: the pages it opened, and the
/// reloads of them, which a second delivery of the same link makes.
fn deliveries(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    pid: Uuid,
    url: &str,
) -> usize {
    main.read_with(cx, |app, cx| {
        let instances = app.workspace.instances.iter();
        instances
            .filter(|i| i.project_id == pid && i.browser_url.as_deref() == Some(url))
            .map(|i| {
                let reloads = app
                    .browsers
                    .get(&i.id)
                    .map(|v| v.read(cx).reloads_for_test());
                1 + reloads.unwrap_or(0)
            })
            .sum()
    })
    .unwrap()
}

/// Two of the app's one-second ticks.
fn two_ticks(cx: &mut TestAppContext, main: WindowHandle<MuxelApp>) {
    for _ in 0..2 {
        main.update(cx, |app, window, cx| app.tick(window, cx))
            .unwrap();
        cx.run_until_parked();
    }
}

/// A page's new-window link waits for the tick. A page popped out before then
/// is rebuilt in its own window, and the link goes with it, as does one still on
/// its way: each opens once.
#[test]
fn a_new_window_link_asked_for_just_before_a_page_pops_out_opens_once() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let page = main
            .update(cx, |app, window, cx| {
                let url = "https://example.test/first".to_string();
                let near = ResourceOrigin::Pane(caller);
                app.open_browser_in_project(pid, url, near, None, OpenFocus::Focus, window, cx)
            })
            .unwrap()
            .unwrap();
        let docked = main
            .read_with(cx, |app, _| app.browsers[&page].clone())
            .unwrap();
        docked.read_with(cx, |view, _| view.request_window_for_test(POPUP));

        main.update(cx, |app, window, cx| app.pop_out_instance(page, window, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(
            main.read_with(cx, |app, _| app.popouts.contains_key(&page))
                .unwrap()
        );
        docked.read_with(cx, |view, _| view.request_window_for_test(LATE));
        two_ticks(cx, main);

        let before = deliveries(cx, main, pid, POPUP);
        assert_eq!(
            before, 1,
            "the link asked for before the pop-out arrived {before} times"
        );
        let late = deliveries(cx, main, pid, LATE);
        assert_eq!(
            late, 1,
            "the link on its way at the pop-out arrived {late} times"
        );
    });
}

/// The same for a popped-out page docked back before the tick: it's rebuilt in
/// the main window, and both links go with it.
#[test]
fn a_new_window_link_asked_for_just_before_a_page_docks_opens_once() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let caller = main.update(cx, |app, _, _| pane(app, pid, None)).unwrap();
        let (page, _, view) = popped_out_page(cx, main, pid, caller, "https://example.test/first");
        view.read_with(cx, |view, _| view.request_window_for_test(POPUP));

        // As the pop-out's Dock button does, then the main window's next frame.
        main.update(cx, |app, window, cx| {
            app.redock_popout(page, cx);
            app.drain_browser_redocks(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            main.read_with(cx, |app, _| app.browsers.contains_key(&page))
                .unwrap()
        );
        view.read_with(cx, |view, _| view.request_window_for_test(LATE));
        two_ticks(cx, main);

        let before = deliveries(cx, main, pid, POPUP);
        assert_eq!(
            before, 1,
            "the link asked for before the re-dock arrived {before} times"
        );
        let late = deliveries(cx, main, pid, LATE);
        assert_eq!(
            late, 1,
            "the link on its way at the re-dock arrived {late} times"
        );
    });
}

/// A path names the same file only on the same machine. A remote file or diff
/// popped out of one host's project isn't reused for the same path on another
/// host, while its own host still finds it past the other's docked copy.
#[test]
fn a_remote_file_or_diff_is_reused_only_on_its_own_host() {
    with_app(|cx, main| {
        let (a, b) = (project(cx, main, "a"), project(cx, main, "b"));
        let root = PathBuf::from("/srv/app");
        let file = root.join("main.rs");
        main.update(cx, |app, _, _| {
            for pid in [a, b] {
                app.workspace.project_mut(pid).unwrap().remote = Some(muxel_core::RemoteRef {
                    host_id: Uuid::new_v4(),
                    remote_root: "/srv/app".into(),
                });
            }
        })
        .unwrap();
        let chrome = ResourceOrigin::Chrome { near: None };
        let diffs = |cx: &mut TestAppContext| {
            main.read_with(cx, |app, cx| {
                app.editor_views()
                    .filter(|(_, editor)| editor.read(cx).is_diff())
                    .count()
            })
            .unwrap()
        };
        let file_a = open_file(cx, main, main, a, &file, chrome);
        let diff_a = main
            .update(cx, |app, window, cx| {
                app.open_diff_for_dir(a, root.clone(), chrome, window, cx);
                app.active_instance.unwrap()
            })
            .unwrap();
        main.update(cx, |app, window, cx| {
            app.pop_out_instance(file_a, window, cx);
            app.pop_out_instance(diff_a, window, cx);
        })
        .unwrap();
        cx.run_until_parked();

        let file_b = open_file(cx, main, main, b, &file, chrome);
        assert_ne!(file_b, file_a, "host b's path opened host a's file");
        main.update(cx, |app, window, cx| {
            app.open_diff_for_dir(b, root.clone(), chrome, window, cx)
        })
        .unwrap();
        assert_eq!(diffs(cx), 2, "host b's directory opened host a's diff");

        assert_eq!(
            open_file(cx, main, main, a, &file, chrome),
            file_a,
            "host a's path didn't find its own popped-out file"
        );
    });
}

#[test]
fn reopening_a_file_behind_the_dashboard_shows_it() {
    with_app(|cx, main| {
        let first = project(cx, main, "main window");
        let second = project(cx, main, "second window");
        let notes = main
            .update(cx, |app, _, _| text_file(app, first, "notes.txt"))
            .unwrap();
        let near = ResourceOrigin::Chrome { near: None };
        let open = open_file(cx, main, main, first, &notes, near);
        let caller = main
            .update(cx, |app, _, _| {
                app.main_view = MainView::Dashboard;
                pane(app, second, None)
            })
            .unwrap();
        let secondary = secondary_window(cx, main, second);
        let secondary_focus = focused(cx, secondary);

        // A Ctrl+click on its path in the second window.
        let app = main.entity(cx).unwrap();
        let link = muxel_terminal::OpenLink {
            url: muxel_terminal::file_uri(&notes),
            pane: caller,
        };
        cx.update_window(secondary.into(), |_, window, cx| {
            app.update(cx, |app, cx| app.on_open_link(&link, window, cx))
        })
        .unwrap();
        cx.run_until_parked();

        main.read_with(cx, |app, _| {
            assert_eq!(app.editors.len(), 1, "the file opened twice");
            assert_eq!(
                app.main_view,
                MainView::Panes,
                "the Dashboard hides the file"
            );
            assert_eq!(app.workspace.active_project, Some(first));
        })
        .unwrap();
        assert_eq!(focused(cx, main), Some(editor_focus(cx, main, open)));
        assert_eq!(focused(cx, secondary), secondary_focus);
    });
}

#[test]
fn reopening_a_file_no_window_shows_from_a_second_window_focuses_it_only_in_the_main_window() {
    with_app(|cx, main| {
        let hidden = project(cx, main, "main window, not shown");
        let shown = project(cx, main, "main window");
        let other = project(cx, main, "second window");
        let (notes, readme, todo) = main
            .update(cx, |app, _, _| {
                (
                    text_file(app, hidden, "notes.txt"),
                    text_file(app, shown, "readme.txt"),
                    text_file(app, other, "todo.txt"),
                )
            })
            .unwrap();
        let near = ResourceOrigin::Chrome { near: None };
        let open = open_file(cx, main, main, hidden, &notes, near);
        let secondary = secondary_window(cx, main, other);
        let caller = main.update(cx, |app, _, _| pane(app, other, None)).unwrap();
        let held = open_file(
            cx,
            main,
            secondary,
            other,
            &todo,
            ResourceOrigin::Pane(caller),
        );
        let held_focus = editor_focus(cx, main, held);
        let app = main.entity(cx).unwrap();

        // Going to a line, and reloading a changed file, both focus the editor
        // in the window they run in: here, the second window.
        let line = format!("{}#L2", muxel_terminal::file_uri(&notes));
        for (url, text) in [
            (line, "notes\n"),
            (muxel_terminal::file_uri(&notes), "changed\n"),
        ] {
            // The main window turns to another project's file, so no window
            // shows the notes' project.
            open_file(cx, main, main, shown, &readme, near);
            std::fs::write(&notes, text).unwrap();
            assert_eq!(focused(cx, secondary), Some(held_focus.clone()));

            // A Ctrl+click on its path in the second window.
            let link = muxel_terminal::OpenLink {
                url: url.clone(),
                pane: caller,
            };
            cx.update_window(secondary.into(), |_, window, cx| {
                app.update(cx, |app, cx| app.on_open_link(&link, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            to_front(cx, secondary.into());

            assert_eq!(
                focused(cx, secondary),
                Some(held_focus.clone()),
                "{url}: the second window was handed the main window's file"
            );
            assert_eq!(
                focused(cx, main),
                Some(editor_focus(cx, main, open)),
                "{url}: the main window didn't focus the file"
            );
            main.read_with(cx, |app, cx| {
                assert_eq!(app.editors.len(), 3, "{url}: the file opened twice");
                assert_eq!(app.editors[&open].read(cx).text(cx), text, "{url}");
                assert_eq!(app.workspace.active_project, Some(hidden), "{url}");
            })
            .unwrap();
        }
    });
}

#[test]
fn next_tab_and_next_pane_stay_in_a_project_window() {
    with_app(|cx, main| {
        let shown = project(cx, main, "main window");
        let other = project(cx, main, "second window");
        let (main_first, tab_one, tab_two, neighbour) = main
            .update(cx, |app, _, _| {
                let main_first = pane(app, shown, None);
                pane(app, shown, Some(main_first));

                let tab_one = pane(app, other, None);
                let mut second_tab = Instance::shell(other);
                second_tab.program = Some("cmd.exe".into());
                second_tab.args = WAIT.map(String::from).into();
                let tab_two = second_tab.id;
                app.workspace.add_instance(second_tab);
                let layout = &mut app.workspace.project_mut(other).unwrap().layout;
                assert!(add_tab(layout, tab_one, tab_two));
                let neighbour = pane(app, other, Some(tab_one));
                (main_first, tab_one, tab_two, neighbour)
            })
            .unwrap();
        let secondary = secondary_window(cx, main, other);
        let app = main.entity(cx).unwrap();
        let in_secondary =
            |cx: &mut TestAppContext,
             run: fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>)| {
                secondary
                    .update(cx, |_, window, cx| {
                        app.update(cx, |app, cx| run(app, window, cx))
                    })
                    .unwrap();
            };

        secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| app.focus_instance(tab_one, window, cx))
            })
            .unwrap();

        // Next Tab moves between the two tabs in the project window.
        in_secondary(cx, |app, window, cx| app.cycle_tab(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(tab_two));
            assert_eq!(front_tab(app, other, tab_one), tab_two);
        })
        .unwrap();

        in_secondary(cx, |app, window, cx| app.cycle_tab(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(tab_one));
            assert_eq!(front_tab(app, other, tab_one), tab_one);
        })
        .unwrap();

        // From the second tab, Next Pane moves to the neighbour in the same window.
        in_secondary(cx, |app, window, cx| app.cycle_tab(1, window, cx));
        in_secondary(cx, |app, window, cx| app.focus_sibling(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(neighbour));
            assert_eq!(
                app.workspace
                    .instance(app.active_instance.unwrap())
                    .map(|i| i.project_id),
                Some(other)
            );
        })
        .unwrap();

        // After focusing a main-window pane, returning to the project window
        // without clicking a pane still cycles from the tab it was showing.
        secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| app.focus_instance(tab_two, window, cx))
            })
            .unwrap();
        main.update(cx, |app, window, cx| {
            app.focus_instance(main_first, window, cx)
        })
        .unwrap();
        in_secondary(cx, |app, window, cx| app.cycle_tab(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(tab_one));
            assert_eq!(front_tab(app, other, tab_one), tab_one);
        })
        .unwrap();

        in_secondary(cx, |app, window, cx| app.cycle_tab(1, window, cx));
        main.update(cx, |app, window, cx| {
            app.focus_instance(main_first, window, cx)
        })
        .unwrap();
        in_secondary(cx, |app, window, cx| app.focus_sibling(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(neighbour));
        })
        .unwrap();

        // Both still work in the project window when the main window shows no project.
        main.update(cx, |app, _, _| app.workspace.active_project = None)
            .unwrap();
        in_secondary(cx, |app, window, cx| app.focus_sibling(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(tab_one));
        })
        .unwrap();
        in_secondary(cx, |app, window, cx| app.cycle_tab(1, window, cx));
        main.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(tab_two));
            assert_eq!(front_tab(app, other, tab_one), tab_two);
        })
        .unwrap();
    });
}

/// An agent in `pid`, right of `beside` or alone, that finished with nobody
/// looking. Returns its pane and that pane's focus.
fn waiting_agent(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    pid: Uuid,
    beside: Option<Uuid>,
) -> (Uuid, FocusHandle) {
    main.update(cx, |app, window, cx| {
        let (iid, view) = live_terminal(app, pid, window, cx);
        app.workspace
            .instance_mut(iid)
            .unwrap()
            .activity
            .completed_at = Some(1);
        let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
        match beside {
            Some(beside) => assert!(split(layout, beside, SplitDirection::Horizontal, iid)),
            None => *layout = Some(PaneNode::leaf(iid)),
        }
        (iid, view.read(cx).focus_handle(cx))
    })
    .unwrap()
}

/// Run `pick` in `window`, as a shortcut pressed there does.
fn pick_in(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
    window: impl Into<AnyWindowHandle>,
    pick: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>),
) {
    let app = main.entity(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        app.update(cx, |app, cx| pick(app, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

#[test]
fn a_waiting_agent_in_a_project_off_screen_is_shown() {
    with_app(|cx, main| {
        project(cx, main, "on screen");
        let hidden = project(cx, main, "off screen");
        let (agent, focus) = waiting_agent(cx, main, hidden, None);
        pick_in(cx, main, main, MuxelApp::focus_attention);
        main.read_with(cx, |app, _| {
            assert_eq!(app.workspace.active_project, Some(hidden));
            assert_eq!(app.active_instance, Some(agent));
        })
        .unwrap();
        assert_eq!(focused(cx, main), Some(focus));
    });
}

/// Pick an agent in one window that another one shows. What is typed next has to
/// reach that agent, and not the pane last used beside it.
fn takes_focus_in_its_own_window(
    picked_in_main: bool,
    pick: impl FnOnce(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>),
) {
    with_app(|cx, main| {
        let first = project(cx, main, "main window");
        let second = project(cx, main, "second window");
        let secondary = secondary_window(cx, main, second);
        let (pid, here, picked, shows): (_, _, AnyWindowHandle, AnyWindowHandle) = if picked_in_main
        {
            (second, first, main.into(), secondary.into())
        } else {
            (first, second, secondary.into(), main.into())
        };
        // Each window is on a pane of its own.
        let [(_, own), (beside, _)] = [(picked, here), (shows, pid)].map(|(window, pid)| {
            let (iid, focus) = main
                .update(cx, |app, window, cx| {
                    let (iid, view) = live_terminal(app, pid, window, cx);
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                    (iid, view.read(cx).focus_handle(cx))
                })
                .unwrap();
            cx.update_window(window, |_, window, cx| window.focus(&focus, cx))
                .unwrap();
            (iid, focus)
        });
        let (agent, focus) = waiting_agent(cx, main, pid, Some(beside));
        pick_in(cx, main, picked, |app, window, cx| {
            pick(app, agent, window, cx)
        });
        assert_eq!(focused(cx, shows), Some(focus), "the agent has no focus");
        let raised = cx.update_window(shows, |_, window, _| window.is_window_active());
        assert!(raised.unwrap(), "its window stayed behind");
        let active = main.read_with(cx, |app, _| app.active_instance).unwrap();
        assert_eq!(active, Some(agent), "the pane used there last took over");

        to_front(cx, picked);
        let back = focused(cx, picked);
        assert_eq!(back, Some(own), "the other window lost its own pane");
    });
}

#[test]
fn an_agent_clicked_in_the_sidebar_takes_focus_in_the_window_that_shows_it() {
    for picked_in_main in [true, false] {
        takes_focus_in_its_own_window(picked_in_main, |app, agent, window, cx| {
            app.select_instance(agent, window, cx)
        });
    }
}

#[test]
fn an_agent_picked_in_the_palette_takes_focus_in_its_second_window() {
    takes_focus_in_its_own_window(true, |app, agent, window, cx| {
        app.activate_search_item(super::SearchItem::FocusInstance(agent), window, cx)
    });
}

#[test]
fn a_waiting_agent_in_a_second_window_takes_focus_there() {
    takes_focus_in_its_own_window(true, |app, _, window, cx| app.focus_attention(window, cx));
}

#[test]
fn a_waiting_agent_in_the_main_window_takes_focus_there() {
    takes_focus_in_its_own_window(false, |app, _, window, cx| app.focus_attention(window, cx));
}

#[test]
fn an_agent_whose_notification_is_clicked_takes_focus_in_its_second_window() {
    takes_focus_in_its_own_window(true, |app, agent, window, cx| {
        *super::PENDING_NOTIFICATION_FOCUS.lock().unwrap() = Some(agent);
        app.handle_notification_click(window, cx);
    });
}

/// A popped-out agent is in no project's layout, only in its own window.
#[test]
fn a_popped_out_agent_whose_notification_is_clicked_takes_focus_in_its_window() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let (agent, focus) = waiting_agent(cx, main, pid, None);
        main.update(cx, |app, window, cx| {
            app.pop_out_instance(agent, window, cx)
        })
        .unwrap();
        cx.run_until_parked();
        let popout: AnyWindowHandle = main
            .update(cx, |app, _, _| {
                app.add_notification(agent, NotifKind::Done, "agent", "repo");
                app.popouts[&agent].window.into()
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(popout, |_, window, cx| window.blur(cx))
            .unwrap();
        main.update(cx, |_, window, _| window.activate_window())
            .unwrap();
        pick_in(cx, main, main, |app, window, cx| {
            *super::PENDING_NOTIFICATION_FOCUS.lock().unwrap() = Some(agent);
            app.handle_notification_click(window, cx);
        });
        assert_eq!(focused(cx, popout), Some(focus));
        assert_eq!(cx.update(|cx| cx.active_window()), Some(popout));
        main.read_with(cx, |app, _| {
            let mut left = app.notifications.iter().filter_map(|n| n.instance);
            assert_eq!(left.next(), None, "its notice is still there");
        })
        .unwrap();
    });
}

#[test]
fn a_waiting_agent_behind_the_dashboard_is_shown() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        waiting_agent(cx, main, pid, None);
        main.update(cx, |app, _, _| app.main_view = MainView::Dashboard)
            .unwrap();
        pick_in(cx, main, main, MuxelApp::focus_attention);
        main.read_with(cx, |app, _| assert_eq!(app.main_view, MainView::Panes))
            .unwrap();
    });
}

#[test]
fn a_waiting_agent_behind_a_maximized_pane_is_maximized_instead() {
    with_app(|cx, main| {
        let pid = project(cx, main, "repo");
        let covering = main
            .update(cx, |app, _, _| {
                let covering = pane(app, pid, None);
                app.maximized = Some(covering);
                covering
            })
            .unwrap();
        let (agent, _) = waiting_agent(cx, main, pid, Some(covering));
        pick_in(cx, main, main, MuxelApp::focus_attention);
        main.read_with(cx, |app, _| assert_eq!(app.maximized, Some(agent)))
            .unwrap();
    });
}

/// A window on a live terminal, which has that window's keyboard.
struct OnTerminal {
    window: AnyWindowHandle,
    pid: Uuid,
    iid: Uuid,
    keyboard: FocusHandle,
    session: Arc<TerminalSession>,
}

/// The main window and a second one, each on a terminal of its own that has
/// some scrollback. The second is in front, and was used last.
fn two_terminals(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    main: AnyWindowHandle,
) -> [OnTerminal; 2] {
    let [shown, other] = ["main window", "second window"]
        .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
    cx.update_window(main, |_, window, cx| {
        let display = cx.displays().into_iter().next().expect("a test display");
        app.update(cx, |app, cx| {
            app.settings.confirm_close_terminal = false;
            app.open_project_on_monitor(other, display.id(), display.uuid().unwrap(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let second = app.read_with(cx, |app, _| app.secondary_windows[0].handle);
    [(main, shown), (second, other)].map(|(window, pid)| {
        let (iid, view) = cx
            .update_window(window, |_, window, cx| {
                window.activate_window();
                app.update(cx, |app, cx| {
                    let (iid, view) = live_terminal(app, pid, window, cx);
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                    app.focus_instance(iid, window, cx);
                    (iid, view)
                })
            })
            .unwrap();
        cx.run_until_parked();
        let (keyboard, session) = view.read_with(cx, |view, cx| {
            (view.focus_handle(cx), view.session().clone())
        });
        session.process_probe_output("a line\r\n".repeat(300).as_bytes());
        OnTerminal {
            window,
            pid,
            iid,
            keyboard,
            session,
        }
    })
}

/// Whether each window's terminal still has the scrollback [`two_terminals`] gave
/// it. More than what its shell may still print as it starts.
fn have_history(windows: &[OnTerminal; 2]) -> [bool; 2] {
    windows
        .each_ref()
        .map(|on| on.session.grid_metrics().0 > 100)
}

/// Open something with a text box by pressing `keys` in the second window, then
/// type `text` and Enter. The main window draws the box and is in front by then.
/// All of it has to land in the box, and nothing in an agent but the Enter in
/// those it is meant to reach. That goes for the second window too, which stays
/// in front where the desktop won't let the main one come forward, as Wayland
/// may. Returns what [`have_history`] says afterwards.
fn typed_into(
    keys: &str,
    from_terminal: bool,
    text: &str,
    input: fn(&MuxelApp) -> &Entity<InputState>,
    enter_reaches: [bool; 2],
) -> [bool; 2] {
    let mut history = [false; 2];
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let second = windows[1].window;
        if !from_terminal {
            // As after a click beside the panes.
            let root = app.read_with(cx, |app, cx| {
                app.secondary_windows[0].view.read(cx).focus_handle.clone()
            });
            cx.update_window(second, |_, window, cx| window.focus(&root, cx))
                .unwrap();
            cx.run_until_parked();
        }
        let keyboard = focused(cx, second);
        let received = || windows.each_ref().map(|on| on.session.input_rev());
        let before = received();

        cx.simulate_keystrokes(second, keys);
        assert_eq!(cx.update(|cx| cx.active_window()), Some(main));
        cx.simulate_input(second, text);
        cx.simulate_input(main, text);
        assert_eq!(received(), before, "an agent got what was typed");
        let typed = app.read_with(cx, |app, cx| input(app).read(cx).value().to_string());
        assert_eq!(typed, text);

        cx.simulate_keystrokes(main, "enter");
        let after = received();
        assert_eq!([0, 1].map(|i| after[i] != before[i]), enter_reaches);
        history = have_history(&windows);

        to_front(cx, second);
        let back = focused(cx, second);
        assert_eq!(back, keyboard, "the second window lost its own pane");
    });
    history
}

#[test]
fn the_palette_opened_from_a_second_window_gets_what_is_typed_and_acts_on_that_windows_pane() {
    let history = typed_into(
        "ctrl-shift-p",
        true,
        "clear scrollback",
        |app| &app.search_input,
        [false; 2],
    );
    assert_eq!(history, [true, false]);
}

#[test]
fn find_in_project_opened_from_a_second_window_gets_what_is_typed() {
    typed_into(
        "ctrl-shift-f",
        false,
        "notes",
        |app| &app.find_input,
        [false; 2],
    );
}

#[test]
fn the_broadcast_bar_opened_from_a_second_window_gets_what_is_typed() {
    typed_into(
        "ctrl-shift-i",
        true,
        "hello",
        |app| &app.broadcast_input,
        [true, false],
    );
}

/// What the terminal search bar has in its box, and how many matches it found.
fn searched_for(cx: &TestAppContext, app: &Entity<MuxelApp>) -> (String, usize) {
    app.read_with(cx, |app, cx| {
        let typed = app.term_search_input.read(cx).value().to_string();
        let found = app.term_search.as_ref().map(|search| search.matches.len());
        (typed, found.unwrap_or_default())
    })
}

/// A word in each window's terminal that the other one doesn't have, on three
/// lines above what its shell may still print as it starts.
fn own_words(windows: &[OnTerminal; 2]) -> [&'static str; 2] {
    let words = ["apple", "pear"];
    for (on, word) in windows.iter().zip(words) {
        let lines = format!("{word}\r\n").repeat(3) + &"\r\n".repeat(200);
        on.session.process_probe_output(lines.as_bytes());
    }
    words
}

/// Split `on`'s pane, with a terminal of its own beside it. Focus stays.
fn terminal_beside(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    on: &OnTerminal,
) -> (Uuid, FocusHandle) {
    let beside = cx
        .update_window(on.window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let (beside, view) = live_terminal(app, on.pid, window, cx);
                let layout = &mut app.workspace.project_mut(on.pid).unwrap().layout;
                assert!(split(layout, on.iid, SplitDirection::Horizontal, beside));
                cx.notify();
                (beside, view.read(cx).focus_handle(cx))
            })
        })
        .unwrap();
    cx.run_until_parked();
    beside
}

/// The first bar is still open when the second one opens. Then that one goes, and its
/// window is typed in as after Escape.
#[test]
fn terminal_search_opens_in_the_window_it_is_pressed_in() {
    for move_to_button in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let windows = two_terminals(cx, &app, main);
            let received = || windows.each_ref().map(|on| on.session.input_rev());
            for (on, word) in windows.iter().zip(own_words(&windows)) {
                to_front(cx, on.window);
                let before = received();
                cx.simulate_keystrokes(on.window, "ctrl-shift-f");
                cx.simulate_input(on.window, word);
                assert_eq!(searched_for(cx, &app), (word.to_string(), 3));
                assert_eq!(received(), before, "an agent got what was typed");
                if move_to_button {
                    // Also from one of its buttons.
                    cx.simulate_keystrokes(on.window, "tab");
                }
            }
            let [here, there] = windows;
            assert_eq!(focused(cx, here.window), Some(here.keyboard));
            cx.simulate_keystrokes(there.window, "escape");
            assert!(app.read_with(cx, |app, _| app.term_search.is_none()));
            assert_eq!(focused(cx, there.window), Some(there.keyboard));
        });
    }
}

/// You can click another pane while the bar is open, to read or copy something.
/// The bar's field is partly over the toolbar and partly over a pane. After it
/// you go on in the pane you were in last, also from one of its buttons.
#[test]
fn terminal_search_stays_with_the_pane_it_was_opened_in() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        own_words(&windows);
        let [here, _] = windows;
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-f");
        let (beside, keyboard) = terminal_beside(cx, &app, &here);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.focus_instance(beside, window, cx))
        })
        .unwrap();
        cx.run_until_parked();

        let mut window = gpui::VisualTestContext::from_window(main, cx);
        let field = window.debug_bounds("terminal-search-field");
        let field = field.expect("the search bar is drawn");
        let inset = gpui::px(2.);
        for (y, typed) in [(field.top() + inset, "app"), (field.bottom() - inset, "le")] {
            let end = gpui::point(field.right() - inset, y);
            window.simulate_click(end, gpui::Modifiers::none());
            window.simulate_input(typed);
        }
        assert_eq!(searched_for(cx, &app), ("apple".to_string(), 3));
        let field = focused(cx, main);
        cx.simulate_keystrokes(main, "tab");
        assert_ne!(focused(cx, main), field, "Tab stayed in the field");
        cx.simulate_keystrokes(main, "escape");
        assert_eq!(focused(cx, main), Some(keyboard));
    });
}

/// While you dictate, the active pane is the one you speak to, in whichever
/// window that is.
#[test]
fn terminal_search_leaves_the_pane_you_dictate_to_active() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let [_, word] = own_words(&windows);
        let [spoken_to, searched] = windows;
        to_front(cx, main);
        app.update(cx, |app, _| app.stt_state = SttState::Recording);
        to_front(cx, searched.window);

        cx.simulate_keystrokes(searched.window, "ctrl-shift-f");
        cx.simulate_input(searched.window, word);
        assert_eq!(searched_for(cx, &app), (word.to_string(), 3));
        cx.simulate_keystrokes(searched.window, "escape");
        let active = app.read_with(cx, |app, _| app.active_instance);
        assert_eq!(active, Some(spoken_to.iid), "another agent gets the words");
        app.update(cx, |app, cx| {
            app.stt_state = SttState::Idle;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(focused(cx, searched.window), Some(searched.keyboard));
    });
}

/// Click the X of the search bar in `window`.
fn click_search_away(cx: &mut TestAppContext, window: AnyWindowHandle) {
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    let close = visual.debug_bounds("terminal-search-close");
    let close = close.expect("the search bar is drawn");
    visual.simulate_click(close.center(), gpui::Modifiers::none());
}

/// The bar is drawn above them, and they stay open.
#[test]
fn terminal_search_clicked_away_leaves_the_palette_and_find_the_keyboard() {
    type Open = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);
    type Input = fn(&MuxelApp) -> &Entity<InputState>;
    let boxes: [(Open, Input, &str); 2] = [
        (
            MuxelApp::open_search_palette,
            |app| &app.search_input,
            "clear scrollback",
        ),
        (MuxelApp::open_find_panel, |app| &app.find_input, "notes"),
    ];
    for (open, input, text) in boxes {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let windows = two_terminals(cx, &app, main);
            let received = || windows.each_ref().map(|on| on.session.input_rev());
            to_front(cx, main);
            cx.simulate_keystrokes(main, "ctrl-shift-f");
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| open(app, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            let before = received();

            click_search_away(cx, main);
            assert!(app.read_with(cx, |app, _| app.term_search.is_none()));
            cx.simulate_input(main, text);
            let typed = app.read_with(cx, |app, cx| input(app).read(cx).value().to_string());
            cx.simulate_keystrokes(main, "enter");
            assert_eq!((typed.as_str(), received()), (text, before));
        });
    }
}

/// Find in project and the palette stay open when you click back into the search bar above
/// them. After Escape there you go on in the one that's open, and after its own in the terminal.
#[test]
fn terminal_search_closed_over_find_or_the_palette_leaves_you_in_that() {
    type Input = fn(&MuxelApp) -> &Entity<InputState>;
    let boxes: [(&str, Input); 2] = [
        ("ctrl-shift-f", |app| &app.find_input),
        ("ctrl-p", |app| &app.search_input),
    ];
    let went_on = boxes.map(|(open, input)| {
        let mut went_on = None;
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let windows = two_terminals(cx, &app, main);
            to_front(cx, main);
            cx.simulate_keystrokes(main, "ctrl-shift-f");
            cx.simulate_keystrokes(main, open);
            let mut visual = gpui::VisualTestContext::from_window(main, cx);
            let field = visual.debug_bounds("terminal-search-field");
            let field = field.expect("the search bar is drawn");
            let inset = gpui::px(2.);
            let upper_half = gpui::point(field.right() - inset, field.top() + inset);
            visual.simulate_click(upper_half, gpui::Modifiers::none());

            cx.simulate_keystrokes(main, "escape");
            cx.simulate_input(main, "notes");
            let typed = app.read_with(cx, |app, cx| input(app).read(cx).value().to_string());
            cx.simulate_keystrokes(main, "escape");
            let in_the_terminal = focused(cx, main) == Some(windows[0].keyboard.clone());
            went_on = Some((typed, in_the_terminal));
        });
        went_on.unwrap()
    });
    assert_eq!(went_on, [0, 1].map(|_| ("notes".to_string(), true)));
}

#[test]
fn terminal_search_closed_on_the_dashboard_gives_the_keyboard_to_no_pane() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let received = || windows.each_ref().map(|on| on.session.input_rev());
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-f");
        app.update(cx, |app, cx| {
            app.toggle_dashboard(cx);
            app.add_notification(windows[0].iid, NotifKind::Done, "agent", "repo");
        });
        cx.run_until_parked();
        let before = received();

        click_search_away(cx, main);
        cx.simulate_keystrokes(main, "q enter");
        assert_eq!(
            received(),
            before,
            "an agent nobody sees got what was typed"
        );
        app.read_with(cx, |app, _| {
            let noticed = app.notifications.iter().map(|n| n.instance);
            assert!(noticed.eq([Some(windows[0].iid)]), "its notice was cleared");
        });
        // Shortcuts still work.
        let root = app.read_with(cx, |app, _| app.focus_handle.clone());
        assert_eq!(focused(cx, main), Some(root));
    });
}

/// Its matches mean nothing in another terminal, and pages stay hidden for as
/// long as the bar is open.
#[test]
fn terminal_search_ends_with_its_terminal() {
    type Leave = fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>);
    let leaves: [(&str, Leave); 3] = [
        ("closed", |app, iid, _, cx| {
            app.request_close_instance(iid, cx)
        }),
        ("restarted", |app, iid, window, cx| {
            app.restart_agent(iid, window, cx)
        }),
        ("left with its workspace", |app, _, window, cx| {
            app.enter_workspace(Uuid::new_v4(), window, cx)
        }),
    ];
    for (how, leave) in leaves {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [_, there] = two_terminals(cx, &app, main);
            let overlay =
                |cx: &TestAppContext| app.read_with(cx, |app, cx| app.any_overlay_open(cx));
            cx.simulate_keystrokes(there.window, "ctrl-shift-f");
            assert!(overlay(cx));
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| leave(app, there.iid, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            assert!(!overlay(cx), "it went on after its terminal was {how}");
        });
    }
}

/// Pages stay hidden for as long as something is open above the panes.
#[test]
fn terminal_search_ends_when_its_window_closes() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, there] = two_terminals(cx, &app, main);
        cx.simulate_keystrokes(there.window, "ctrl-shift-f");
        assert!(app.read_with(cx, |app, cx| app.any_overlay_open(cx)));
        cx.update_window(there.window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(app.read_with(cx, |app, cx| !app.any_overlay_open(cx)));
    });
}

#[test]
fn a_pane_that_comes_back_after_a_close_has_no_search_open() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, _] = two_terminals(cx, &app, main);
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-f");
        cx.simulate_input(main, "apple");
        cx.simulate_keystrokes(main, "ctrl-shift-w");
        assert!(app.read_with(cx, |app, _| app.is_closing(here.iid)));
        cx.simulate_keystrokes(main, "ctrl-alt-z");
        app.read_with(cx, |app, _| {
            assert!(!app.is_closing(here.iid), "Undo didn't bring it back");
            assert!(app.term_search.is_none());
        });
        assert_eq!(focused(cx, main), Some(here.keyboard));
    });
}

/// Native pages float above gpui. A search or a change of tab must show or
/// hide them even when neither window has drawn another frame.
#[test]
fn a_project_windows_page_follows_search_and_tab_changes_before_the_next_draw() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, there] = two_terminals(cx, &app, main);
        // Alone in its window, the terminal gets the page beside it, not in a tab.
        let page = cx
            .update_window(there.window, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (near, focus) = (ResourceOrigin::Pane(there.iid), OpenFocus::Focus);
                    let url = "https://example.test/first".to_string();
                    let page =
                        app.open_browser_in_project(there.pid, url, near, None, focus, window, cx);
                    app.focus_instance(there.iid, window, cx);
                    page.unwrap()
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(app.read_with(cx, |app, cx| app.browsers[&page].read(cx).native_visible()));

        // gpui drains deferred work before drawing the test windows. Observe
        // the page in that gap, without forcing a draw to make it catch up.
        let mut check =
            |what: &str, expected: bool, change: &dyn Fn(&mut Window, &mut gpui::App)| {
                let main_renders = || super::MAIN_TEST_RENDERS.with(|count| count.get());
                let before = main_renders();
                let seen = Rc::new(Cell::new(None));
                cx.update_window(there.window, |_, window, cx| {
                    change(window, cx);
                    let (app, seen) = (app.clone(), seen.clone());
                    cx.defer(move |cx| {
                        let shown = app.read(cx).browsers[&page].read(cx).native_visible();
                        seen.set(Some((shown, main_renders())));
                    });
                })
                .unwrap();
                assert_eq!(seen.get(), Some((expected, before)), "{what}");
                cx.run_until_parked();
            };
        check("open search", false, &|window, cx| {
            window.dispatch_keystroke(Keystroke::parse("ctrl-shift-f").unwrap(), cx);
        });
        check("close search", true, &|window, cx| {
            window.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
        });
        check("maximize terminal", false, &|_, cx| {
            app.update(cx, |app, cx| app.toggle_maximize(there.iid, cx));
        });
        check("restore split", true, &|_, cx| {
            app.update(cx, |app, cx| app.toggle_maximize(there.iid, cx));
        });
        check("terminal tab", false, &|window, cx| {
            app.update(cx, |app, cx| {
                app.dock_tab_at(there.iid, page, None, None, window, cx);
            });
        });
        check("browser tab", true, &|window, cx| {
            app.update(cx, |app, cx| app.focus_instance(page, window, cx));
        });
    });
}

/// Bring `window` to the front without a click in a pane, as Alt+Tab does.
fn to_front(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

/// [`two_terminals`], then back to the main one.
fn back_in_the_main_window(
    cx: &mut TestAppContext,
    main: WindowHandle<MuxelApp>,
) -> [OnTerminal; 2] {
    cx.update(|cx| super::install_keybindings(&muxel_core::Settings::default(), cx));
    let app = main.entity(cx).unwrap();
    let windows = two_terminals(cx, &app, main.into());
    to_front(cx, main.into());
    assert_eq!(focused(cx, main), Some(windows[0].keyboard.clone()));
    windows
}

#[test]
fn tab_goes_to_the_terminal_with_the_keyboard_not_to_another_windows() {
    with_app_drawing(true, |cx, main| {
        let [here, there] = back_in_the_main_window(cx, main).map(|on| on.session);
        let (typed_here, typed_there) = (here.input_rev(), there.input_rev());
        cx.simulate_keystrokes(main.into(), "tab shift-tab");
        assert_eq!(here.input_rev(), typed_here + 2);
        assert_eq!(there.input_rev(), typed_there);
    });
}

#[test]
fn clear_terminal_and_close_pane_act_on_the_window_they_are_pressed_in() {
    with_app_drawing(true, |cx, main| {
        let windows = back_in_the_main_window(cx, main);
        cx.simulate_keystrokes(main.into(), "ctrl-shift-k");
        assert_eq!(have_history(&windows), [false, true]);

        cx.simulate_keystrokes(main.into(), "ctrl-shift-w");
        let closing = main
            .read_with(cx, |app, _| {
                windows.each_ref().map(|on| app.is_closing(on.iid))
            })
            .unwrap();
        assert_eq!(closing, [true, false]);
    });
}

#[test]
fn restart_acts_on_the_window_it_is_clicked_in() {
    with_app_drawing(true, |cx, main| {
        let windows = back_in_the_main_window(cx, main);
        let views = |cx: &mut TestAppContext| {
            main.read_with(cx, |app, _| {
                windows
                    .each_ref()
                    .map(|on| app.terminals.get(&on.iid).map(|view| view.entity_id()))
            })
            .unwrap()
        };
        let before = views(cx);
        main.update(cx, |app, window, cx| app.restart_active(window, cx))
            .unwrap();
        let after = views(cx);
        assert_ne!(after[0], before[0], "the agent in front didn't restart");
        assert_eq!(after[1], before[1], "the other window's agent did");
    });
}

#[test]
fn moving_right_stays_in_the_window_it_is_pressed_in() {
    with_app_drawing(true, |cx, main| {
        let [here, there] = back_in_the_main_window(cx, main);
        let right = main
            .update(cx, |app, window, cx| {
                let (right, view) = live_terminal(app, here.pid, window, cx);
                let layout = &mut app.workspace.project_mut(here.pid).unwrap().layout;
                assert!(split(layout, here.iid, SplitDirection::Horizontal, right));
                view.read(cx).focus_handle(cx)
            })
            .unwrap();
        cx.simulate_keystrokes(main.into(), "ctrl-alt-right");
        assert_eq!(focused(cx, main), Some(right));
        assert_eq!(focused(cx, there.window), Some(there.keyboard));
    });
}

#[test]
fn only_the_agent_in_the_window_in_front_is_told_it_has_focus() {
    with_app_drawing(true, |cx, main| {
        let windows = back_in_the_main_window(cx, main);
        let told = || windows.each_ref().map(|on| on.session.is_focused());
        assert_eq!(told(), [true, false]);
        to_front(cx, windows[1].window);
        assert_eq!(told(), [false, true]);
    });
}

/// Two terminals beside each other in `pid`, both started from `window`.
fn two_in_one_project(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    pid: Uuid,
) -> [(Uuid, Arc<TerminalSession>); 2] {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let [a, b] = [(); 2].map(|()| {
                let (iid, view) = live_terminal(app, pid, window, cx);
                (iid, view.read(cx).session().clone())
            });
            let mut layout = Some(PaneNode::leaf(a.0));
            assert!(split(&mut layout, a.0, SplitDirection::Horizontal, b.0));
            app.workspace.project_mut(pid).unwrap().layout = layout;
            [a, b]
        })
    })
    .unwrap()
}

/// Move `pid` from the main window to one of its own.
fn to_its_own_window(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    main: AnyWindowHandle,
    pid: Uuid,
) -> AnyWindowHandle {
    cx.update_window(main, |_, window, cx| {
        let display = cx.displays().into_iter().next().expect("a test display");
        app.update(cx, |app, cx| {
            app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    app.read_with(cx, |app, _| {
        let own = app.secondary_windows.iter().find(|own| own.pid == pid);
        own.expect("the project's window").handle
    })
}

/// Move pane `iid` from `window` to one of its own.
fn to_a_popout(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    iid: Uuid,
) -> AnyWindowHandle {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| app.pop_out_instance(iid, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    app.read_with(cx, |app, _| app.popouts[&iid].window.into())
}

/// Go on in `iid`, as a click on it does.
fn click_on(cx: &mut TestAppContext, app: &Entity<MuxelApp>, window: AnyWindowHandle, iid: Uuid) {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| app.focus_instance(iid, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

/// Agents only call for you while you're elsewhere.
#[test]
fn an_agent_docked_out_of_sight_is_told_it_lost_the_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let pid = app.update(cx, |app, _| add_project(app, main, "repo"));
        let [_, (iid, agent)] = two_in_one_project(cx, &app, main, pid);
        let popout = to_a_popout(cx, &app, main, iid);
        to_front(cx, popout);
        assert!(agent.is_focused());
        app.update(cx, |app, _| app.main_view = MainView::Dashboard);
        dock_behind(cx, &app, popout, iid);
        cx.run_until_parked();
        assert!(!agent.is_focused());
    });
}

/// Another agent can dock it while you're in a third window.
#[test]
fn an_agent_docked_behind_another_window_is_told_once_you_go_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, there] = ["main window", "second window"]
            .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
        let [_, (iid, agent)] = two_in_one_project(cx, &app, main, here);
        let third = to_its_own_window(cx, &app, main, there);
        let popout = to_a_popout(cx, &app, main, iid);
        to_front(cx, popout);
        to_front(cx, third);
        dock_behind(cx, &app, popout, iid);
        cx.run_until_parked();
        let behind = agent.is_focused();
        to_front(cx, main);
        assert_eq!([behind, agent.is_focused()], [false, true]);
    });
}

/// A minimized window draws nothing. gpui compares frames, so if none came in between, it
/// says nothing when the window is back.
#[test]
fn a_pane_has_the_keyboard_again_when_its_window_comes_back() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let pid = app.update(cx, |app, _| add_project(app, main, "repo"));
        let [(popped, there), (docked, here)] = two_in_one_project(cx, &app, main, pid);
        to_front(cx, main);
        click_on(cx, &app, main, docked);
        let popout = to_a_popout(cx, &app, main, popped);
        let told = [(main, here), (popout, there)].map(|(window, agent)| {
            to_front(cx, window);
            let before = agent.is_focused();
            // A test draws a frame after every change, so only what the pane was told
            // as the window left can be played here.
            agent.report_focus(false);
            cx.update_window(window, |_, window, _| window.refresh())
                .unwrap();
            cx.run_until_parked();
            [before, agent.is_focused()]
        });
        assert_eq!(told, [[true, true]; 2]);
    });
}

#[test]
fn clear_terminal_stays_in_its_window_after_a_click_on_the_toolbar() {
    with_app_drawing(true, |cx, main| {
        let windows = back_in_the_main_window(cx, main);
        main.update(cx, |app, window, cx| app.deselect_pane(window, cx))
            .unwrap();
        to_front(cx, windows[1].window);
        to_front(cx, main.into());
        cx.simulate_keystrokes(main.into(), "ctrl-shift-k");
        assert_eq!(have_history(&windows), [false, true]);
    });
}

type Open = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);
type Press = fn(&mut TestAppContext, &Entity<MuxelApp>, AnyWindowHandle);

fn press_clear_and_close(cx: &mut TestAppContext, _: &Entity<MuxelApp>, main: AnyWindowHandle) {
    cx.simulate_keystrokes(main, "ctrl-shift-k ctrl-shift-w");
}

/// Find opens over the palette, and closes back to it.
fn find_over_it(cx: &mut TestAppContext, app: &Entity<MuxelApp>, main: AnyWindowHandle) {
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| app.open_find_panel(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

fn press_them_in_find(cx: &mut TestAppContext, app: &Entity<MuxelApp>, main: AnyWindowHandle) {
    find_over_it(cx, app, main);
    press_clear_and_close(cx, app, main);
    cx.simulate_keystrokes(main, "escape");
}

fn press_them_after_find(cx: &mut TestAppContext, app: &Entity<MuxelApp>, main: AnyWindowHandle) {
    find_over_it(cx, app, main);
    cx.simulate_keystrokes(main, "escape");
    press_clear_and_close(cx, app, main);
}

fn pick_clear(cx: &mut TestAppContext, app: &Entity<MuxelApp>, main: AnyWindowHandle) {
    let clear = SearchItem::RunCommand(PaletteCommand::ClearScrollback);
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| app.activate_search_item(clear, window, cx))
    })
    .unwrap();
}

/// `open` the palette or Find in project in the main window from the one at `from`, whose pane
/// `meanwhile` happens to. Go to the second window and back, then `press`. Returns which of
/// the two panes that cleared, and which it closed.
fn back_from_the_second_window(
    open: Open,
    from: usize,
    meanwhile: Meanwhile,
    press: Press,
) -> ([bool; 2], [bool; 2]) {
    let mut result = Default::default();
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        to_front(cx, windows[from].window);
        cx.update_window(windows[from].window, |_, window, cx| {
            app.update(cx, |app, cx| open(app, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.active_window()), Some(main));
        let field = focused(cx, main);

        to_front(cx, windows[1].window);
        let_happen(cx, &app, &windows[from], meanwhile);
        to_front(cx, main);
        assert_eq!(focused(cx, main), field, "the box lost the keyboard");
        press(cx, &app, main);
        cx.run_until_parked();
        let open = app.read_with(cx, |app, _| app.show_search_palette || app.show_find_panel);
        assert!(
            !open || focused(cx, main) == field,
            "the box lost the keyboard"
        );
        let cleared = have_history(&windows).map(|has| !has);
        let closed = app.read_with(cx, |app, _| {
            windows.each_ref().map(|on| app.is_closing(on.iid))
        });
        result = (cleared, closed);
    });
    result
}

/// The palette is for the pane it was opened on, and Find in project for the main window's own.
/// The shortcuts of Clear scrollback and Close pane only work beside them if that's the active
/// one, which can be one of the window you were in meanwhile. A command in the palette is for
/// its pane all the same.
#[test]
fn clear_and_close_beside_the_palette_or_find_leave_the_window_you_were_in_alone() {
    use Meanwhile::{Closes, Nothing};
    let (palette, find): (Open, Open) = (MuxelApp::open_search_palette, MuxelApp::open_find_panel);
    let (keys, pick): (Press, Press) = (press_clear_and_close, pick_clear);
    let (in_find, after_find): (Press, Press) = (press_them_in_find, press_them_after_find);
    let (here, there, none) = ([true, false], [false, true], [false, false]);
    let expected = [
        ("palette", palette, 0, Nothing, keys, (none, none)),
        ("picked", palette, 0, Nothing, pick, (here, none)),
        ("gone", palette, 0, Closes, keys, (none, none)),
        ("palette there", palette, 1, Nothing, keys, (there, there)),
        ("find over it", palette, 1, Nothing, in_find, (none, none)),
        (
            "find closed",
            palette,
            1,
            Nothing,
            after_find,
            (there, there),
        ),
        ("find", find, 0, Nothing, keys, (none, none)),
        ("find there", find, 1, Nothing, keys, (none, none)),
    ];
    let wrong: Vec<String> = expected
        .into_iter()
        .filter_map(|(name, open, from, meanwhile, press, expected)| {
            let got = back_from_the_second_window(open, from, meanwhile, press);
            (got != expected).then(|| format!("{name}: {got:?}, not {expected:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn closing_the_palette_or_find_leaves_the_main_windows_pane_active() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
        for open in [MuxelApp::open_search_palette, MuxelApp::open_find_panel] {
            to_front(cx, windows[1].window);
            cx.update_window(windows[1].window, |_, window, cx| {
                app.update(cx, |app, cx| open(app, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| cx.active_window()), Some(main));
            assert_eq!(active(cx), Some(windows[1].iid));
            cx.simulate_keystrokes(main, "escape");
            assert_eq!(active(cx), Some(windows[0].iid));
            assert_eq!(focused(cx, main), Some(windows[0].keyboard.clone()));
        }
        cx.simulate_keystrokes(main, "ctrl-shift-k");
        assert_eq!(have_history(&windows), [false, true]);
    });
}

/// The window an agent was picked in types into no agent until it has its own
/// pane back: on coming to the front, or by a click if it never left it.
#[test]
fn a_window_that_picked_an_agent_elsewhere_gets_its_pane_back() {
    with_app_drawing(true, |cx, main| {
        let windows = back_in_the_main_window(cx, main);
        let types_into = |cx: &mut TestAppContext| {
            let received = || windows.each_ref().map(|on| on.session.input_rev());
            let before = received();
            cx.simulate_input(main.into(), "y");
            let after = received();
            [0, 1].map(|i| after[i] != before[i])
        };
        for click in [false, true] {
            assert_eq!(types_into(cx), [true, false]);
            pick_in(cx, main, main, |app, window, cx| {
                app.show_agent(windows[1].iid, window, cx)
            });
            assert_eq!(types_into(cx), [false, false], "click: {click}");
            if click {
                let middle = cx
                    .update_window(main.into(), |_, window, _| {
                        let size = window.viewport_size();
                        gpui::point(size.width / 2., size.height / 2.)
                    })
                    .unwrap();
                gpui::VisualTestContext::from_window(main.into(), cx)
                    .simulate_click(middle, gpui::Modifiers::none());
            } else {
                to_front(cx, main.into());
            }
            assert_eq!(types_into(cx), [true, false], "click: {click}");
            let active = main.read_with(cx, |app, _| app.active_instance).unwrap();
            assert_eq!(active, Some(windows[0].iid), "click: {click}");
        }
    });
}

/// Not on the pane, when it was in a box inside it.
#[test]
fn a_window_that_picked_an_agent_elsewhere_gets_its_address_bar_back() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, there] = two_terminals(cx, &app, main);
        to_front(cx, main);
        let address = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let url = "https://example.test/first".to_string();
                    let near = ResourceOrigin::Pane(here.iid);
                    let focus = OpenFocus::Focus;
                    let page = app
                        .open_browser_in_project(here.pid, url, near, None, focus, window, cx)
                        .unwrap();
                    let page = app.browsers[&page].clone();
                    page.update(cx, |page, cx| page.focus_address_for_test(window, cx));
                    window.focused(cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(address.is_some());
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.show_agent(there.iid, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        assert_ne!(focused(cx, main), address);
        to_front(cx, main);
        assert_eq!(focused(cx, main), address);
    });
}

/// Also with half an address in it, which the tick then replaces with the page's
/// own. The pane in use is the terminal beside it, which gets nothing.
#[test]
fn a_window_gets_back_the_address_bar_a_tick_put_right_meanwhile() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, there] = two_terminals(cx, &app, main);
        to_front(cx, main);
        let address = "https://example.test/first";
        let page = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let near = ResourceOrigin::Pane(here.iid);
                    let focus = OpenFocus::Background;
                    let page = app
                        .open_browser_in_project(
                            here.pid,
                            address.into(),
                            near,
                            Some(PlacementMode::Split(SplitDirection::Horizontal)),
                            focus,
                            window,
                            cx,
                        )
                        .unwrap();
                    app.browsers[&page].clone()
                })
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(main, |_, window, cx| {
            page.update(cx, |page, cx| {
                page.commit_for_test(address);
                page.type_address_for_test("example.test/th", window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let bar = focused(cx, main);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.show_agent(there.iid, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        for _ in 0..2 {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| app.tick(window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        }
        let shown =
            |cx: &mut TestAppContext| page.read_with(cx, |page, cx| page.address_for_test(cx));
        assert_eq!(shown(cx), address);

        to_front(cx, main);
        assert_eq!(focused(cx, main), bar);
        let before = here.session.input_rev();
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("pasted.test".into())));
        cx.simulate_keystrokes(main, "ctrl-v");
        assert_eq!(
            here.session.input_rev(),
            before,
            "the terminal got the paste"
        );
        assert_eq!(shown(cx), "pasted.test");
    });
}

/// A page has a bar in each window it was in. A closed window's would blink on with
/// nobody to stop it.
#[test]
fn a_closed_window_leaves_no_address_bar_behind() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, there] = two_terminals(cx, &app, main);
        let page = cx
            .update_window(there.window, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let near = ResourceOrigin::Pane(there.iid);
                    let url = "https://example.test".into();
                    let place = Some(PlacementMode::Split(SplitDirection::Horizontal));
                    let focus = OpenFocus::Background;
                    let page = app
                        .open_browser_in_project(there.pid, url, near, place, focus, window, cx)
                        .unwrap();
                    app.browsers[&page].clone()
                })
            })
            .unwrap();
        cx.run_until_parked();
        let bars =
            |cx: &mut TestAppContext| page.read_with(cx, |page, _| page.address_windows_for_test());
        assert_eq!(bars(cx), [there.window.window_id()]);

        app.update(cx, |app, cx| app.bring_project_to_main(there.pid, cx));
        cx.run_until_parked();
        assert_eq!(bars(cx), [main.window_id()]);
    });
}

/// Docking a popped-out pane puts it in front of its tab group. The active pane
/// in that group stays on screen all the same, and keeps the keyboard.
#[test]
fn a_pane_with_another_docked_over_it_gives_up_the_keyboard_too() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, on] = two_terminals(cx, &app, main);
        cx.update_window(on.window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let (docked, _) = live_terminal(app, on.pid, window, cx);
                let layout = &mut app.workspace.project_mut(on.pid).unwrap().layout;
                assert!(add_tab(layout, on.iid, docked));
                cx.notify();
            });
        })
        .unwrap();
        cx.run_until_parked();

        let before = on.session.input_rev();
        cx.simulate_keystrokes(on.window, "ctrl-shift-p");
        cx.simulate_input(on.window, "y");
        assert_eq!(on.session.input_rev(), before, "it got what was typed");
        to_front(cx, on.window);
        assert_eq!(focused(cx, on.window), Some(on.keyboard));
    });
}

/// Two live terminals side by side in the main window, the second used last.
fn side_by_side(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    main: AnyWindowHandle,
) -> [OnTerminal; 2] {
    let pid = app.update(cx, |app, _| add_project(app, main, "main window"));
    let made = cx
        .update_window(main, |_, window, cx| {
            window.activate_window();
            app.update(cx, |app, cx| {
                app.settings.confirm_close_terminal = false;
                let made = [(); 2].map(|()| live_terminal(app, pid, window, cx));
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                *layout = Some(PaneNode::leaf(made[0].0));
                let beside = SplitDirection::Horizontal;
                assert!(split(layout, made[0].0, beside, made[1].0));
                app.focus_instance(made[1].0, window, cx);
                made
            })
        })
        .unwrap();
    cx.run_until_parked();
    made.map(|(iid, view)| {
        let (keyboard, session) = view.read_with(cx, |view, cx| {
            (view.focus_handle(cx), view.session().clone())
        });
        OnTerminal {
            window: main,
            pid,
            iid,
            keyboard,
            session,
        }
    })
}

/// Pop `iid` out of the main window, as the button on the pane does. Its own
/// window comes to the front.
fn pop_out(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    main: AnyWindowHandle,
    iid: Uuid,
) -> AnyWindowHandle {
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| app.pop_out_instance(iid, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    let popout = app.read_with(cx, |app, _| app.popouts[&iid].window.into());
    to_front(cx, popout);
    popout
}

/// [`dock_behind`], and the main window comes to the front.
fn dock(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    main: AnyWindowHandle,
    popout: AnyWindowHandle,
    iid: Uuid,
) {
    dock_behind(cx, app, popout, iid);
    to_front(cx, main);
}

/// Dock `iid` as the button in its window does. That window closes.
fn dock_behind(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    popout: AnyWindowHandle,
    iid: Uuid,
) {
    cx.update_window(popout, |_, window, cx| {
        app.update(cx, |app, cx| app.redock_popout(iid, cx));
        window.remove_window();
    })
    .unwrap();
}

/// Type in the main window: which of the two terminals gets it.
fn typed_in_main(cx: &mut TestAppContext, panes: &[OnTerminal; 2]) -> [bool; 2] {
    let received = || panes.each_ref().map(|on| on.session.input_rev());
    let before = received();
    cx.simulate_input(panes[0].window, "y");
    let after = received();
    [0, 1].map(|i| after[i] != before[i])
}

/// Import leads to the pane that has got the conversation since the list was made,
/// also when that pane has a window of its own.
#[test]
fn import_brings_up_the_window_of_the_pane_that_has_the_conversation() {
    use muxel_core::import::{ImportCandidate, ImportSource};
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, holder] = side_by_side(cx, &app, main);
        let popout = pop_out(cx, &app, main, holder.iid);
        to_front(cx, main);
        let session_id = Uuid::new_v4().to_string();
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                let pane = app.workspace.instance_mut(holder.iid).unwrap();
                pane.session_id = Some(session_id.clone());
                let row = ImportCandidate {
                    source: ImportSource::Conversation {
                        session_id,
                        modified: 0,
                    },
                    program: Some("claude".into()),
                    preset_id: None,
                    preset_name: "Claude".into(),
                    cwd: String::new(),
                    in_tree: true,
                    summary: None,
                };
                app.import = Some(super::ImportState {
                    project: holder.pid,
                    found: Some(vec![row]),
                    error: None,
                });
                app.import_candidate(0, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.active_window()), Some(popout));
        assert_eq!(focused(cx, popout), Some(holder.keyboard));
    });
}

/// Text and an Enter, to pick in the palette by typing "zebra".
fn zebra() -> muxel_core::Snippet {
    muxel_core::Snippet {
        id: Uuid::new_v4(),
        name: "Zebra".into(),
        text: "run the tests".into(),
        submit: true,
    }
}

/// What becomes of an agent while the palette is open on it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Meanwhile {
    Nothing,
    Closes,
    Dies,
    Restarts,
    PopsOut,
    /// The Dashboard takes its place.
    Hides,
}

/// Let `meanwhile` happen to the agent of `on`, and wait until the pane shows it.
fn let_happen(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    on: &OnTerminal,
    meanwhile: Meanwhile,
) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| match meanwhile {
            Meanwhile::Nothing => {}
            // As the tick does when its program has ended.
            Meanwhile::Closes => app.close_pane(on.iid, "auto-close (exit)", false, cx),
            Meanwhile::Dies => on.session.kill(),
            Meanwhile::Restarts => {
                let spec = CommandSpec::program("cmd.exe", WAIT.map(String::from).to_vec());
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view =
                    cx.new(|cx| TerminalView::new(launch, on.iid, Instant::now(), window, cx));
                app.terminals.insert(on.iid, view);
            }
            Meanwhile::PopsOut => app.pop_out_instance(on.iid, window, cx),
            Meanwhile::Hides => app.set_main_view(MainView::Dashboard, window, cx),
        });
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while meanwhile == Meanwhile::Dies
        && !app.read_with(cx, |app, cx| app.terminals[&on.iid].read(cx).exited())
    {
        assert!(Instant::now() < deadline, "the pane didn't see the exit");
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Open the palette on the second terminal, let `meanwhile` happen to that, then pick
/// a snippet that presses Enter. Returns how often the first terminal and the second
/// pane were written to, and whether the feed says that nothing was sent.
fn snippet_picked_after(own_window: bool, meanwhile: Meanwhile) -> ([u64; 2], bool) {
    let mut result = ([0; 2], false);
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [beside, on] = if own_window {
            two_terminals(cx, &app, main)
        } else {
            side_by_side(cx, &app, main)
        };
        app.update(cx, |app, _| app.snippets = vec![zebra()]);
        cx.simulate_keystrokes(on.window, "ctrl-shift-p");
        cx.simulate_input(main, "zebra");
        let_happen(cx, &app, &on, meanwhile);
        to_front(cx, main);

        // The one in the pane now, if it's still there.
        let second = app.read_with(cx, |app, cx| {
            let view = app.terminal_view(on.iid);
            view.map_or(on.session.clone(), |view| view.read(cx).session().clone())
        });
        let written = || [&beside.session, &second].map(|session| session.input_rev());
        let before = written();
        cx.simulate_keystrokes(main, "enter");
        cx.run_until_parked();
        let after = written();
        result = app.read_with(cx, |app, _| {
            assert!(!app.show_search_palette, "nothing was picked");
            let said = |note: &super::Notification| note.title == "Snippet not sent";
            (
                [0, 1].map(|i| after[i] - before[i]),
                app.notifications.iter().any(said),
            )
        });
    });
    result
}

/// A snippet is for the agent the palette was opened on, in whatever window that is by
/// now. If it has ended or restarted when you pick, no other one gets the text and the
/// Enter.
#[test]
fn a_snippet_goes_to_the_agent_the_palette_was_opened_on_or_to_none() {
    use Meanwhile::{Closes, Dies, Nothing, PopsOut, Restarts};
    let (sent, kept) = (([0, 2], false), ([0, 0], true));
    let expected = [
        (false, Nothing, sent),
        (false, Closes, kept),
        (false, Dies, kept),
        (false, Restarts, kept),
        (true, Nothing, sent),
        (true, Closes, kept),
        (true, PopsOut, sent),
    ];
    let got = expected.map(|(own_window, meanwhile, _)| {
        let picked = snippet_picked_after(own_window, meanwhile);
        (own_window, meanwhile, picked)
    });
    assert_eq!(got, expected);
}

/// Press the toolbar's Snippets button in `window`.
fn press_snippets(cx: &mut TestAppContext, app: &Entity<MuxelApp>, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.open_snippets_menu(gpui::Point::default(), window, cx)
        })
    })
    .unwrap();
}

/// What the palette's commands change in a pane: whether it closes, what runs in it,
/// whether it still has the scrollback the test gave it, and its reading aloud.
type PaneState = (bool, Option<*const TerminalSession>, bool, ReadState);

fn pane_state(app: &MuxelApp, cx: &gpui::App, iid: Uuid) -> PaneState {
    let session = app
        .terminal_view(iid)
        .map(|view| view.read(cx).session().clone());
    (
        app.is_closing(iid),
        session.as_ref().map(Arc::as_ptr),
        session.is_some_and(|session| session.grid_metrics().0 > 100),
        app.readings.state(iid),
    )
}

/// Why the feed says that commands picked in the palette weren't run.
fn not_run(app: &MuxelApp) -> Vec<&str> {
    let notes = app.notifications.iter();
    let notes = notes.filter(|note| note.title == "Command not run");
    notes.map(|note| note.subtitle.as_str()).collect()
}

/// Open the palette on the second of two panes, let `meanwhile` happen to that, then run
/// `command`. Returns which of the two panes it changed, and why the feed says that it
/// wasn't run.
fn command_run_after(command: PaletteCommand, meanwhile: Meanwhile) -> ([bool; 2], String) {
    let mut result = ([false; 2], String::new());
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        // The palette closes when its pane leaves the main window for one of its own.
        let panes = if meanwhile == Meanwhile::PopsOut {
            two_terminals(cx, &app, main)
        } else {
            side_by_side(cx, &app, main)
        };
        app.update(cx, |app, _| {
            let second = app.workspace.instance_mut(panes[1].iid).unwrap();
            second.custom_name = Some("second".into());
            for on in &panes {
                on.session
                    .process_probe_output("a line\r\n".repeat(300).as_bytes());
                // Paused at its start.
                let pieces = vec!["One.".to_string()];
                let reading = PaneReading { pieces, next: 0 };
                app.readings.panes.insert(on.iid, reading);
            }
        });
        cx.simulate_keystrokes(panes[1].window, "ctrl-shift-p");
        let_happen(cx, &app, &panes[1], meanwhile);
        to_front(cx, main);

        let states =
            |app: &MuxelApp, cx: &gpui::App| panes.each_ref().map(|on| pane_state(app, cx, on.iid));
        // Kept, so that no later session gets its address.
        let (before, _kept) = app.read_with(cx, |app, cx| {
            assert!(app.show_search_palette);
            let view = app.terminal_view(panes[1].iid);
            let second = view.map(|view| view.read(cx).session().clone());
            (states(app, cx), second)
        });
        let read = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.activate_search_item(SearchItem::RunCommand(command), window, cx);
                    let read = panes.each_ref().map(|on| app.readings.state(on.iid));
                    // Before the voice starts, so that no test speaks.
                    app.readings.current = None;
                    read
                })
            })
            .unwrap();
        cx.run_until_parked();
        result = app.read_with(cx, |app, cx| {
            let after = states(app, cx);
            let changed = |i: usize| {
                let (closing, session, lines, _) = after[i];
                (closing, session, lines, read[i]) != before[i]
            };
            ([0, 1].map(changed), not_run(app).concat())
        });
    });
    result
}

/// Close pane, Restart agent and the others are for the pane the palette was opened on.
/// If that has closed or restarted by the time you pick, no other one gets them. A
/// crashed one is still there to be closed or restarted. One you don't see isn't closed,
/// restarted or cleared.
#[test]
fn a_command_in_the_palette_is_for_the_pane_it_was_opened_on_or_for_none() {
    use Meanwhile::{Closes, Dies, Hides, Nothing, PopsOut, Restarts};
    use PaletteCommand::{
        ClearScrollback, ClosePane, ReadAloud, ReadAloudRestart, ReadAloudStop, RestartAgent,
    };
    let run = ([false, true], "");
    let gone = (
        [false, false],
        "The pane it was for has closed or restarted.",
    );
    let hidden = (
        [false, false],
        "“second” in main window is out of sight. Pick it by name in the palette first.",
    );
    let expected = [
        ("restart", RestartAgent, Nothing, run),
        ("read", ReadAloud, Nothing, run),
        ("read from the start", ReadAloudRestart, Nothing, run),
        ("stop reading", ReadAloudStop, Nothing, run),
        ("close", ClosePane, Closes, gone),
        ("restart", RestartAgent, Closes, gone),
        ("clear", ClearScrollback, Closes, gone),
        ("read", ReadAloud, Closes, gone),
        ("read from the start", ReadAloudRestart, Closes, gone),
        // Nothing left to stop, so nothing to say.
        ("stop reading", ReadAloudStop, Closes, ([false, false], "")),
        ("close", ClosePane, Restarts, gone),
        ("restart", RestartAgent, Restarts, gone),
        ("close", ClosePane, Dies, run),
        ("restart", RestartAgent, Dies, run),
        ("close", ClosePane, PopsOut, run),
        ("restart", RestartAgent, PopsOut, run),
        ("clear", ClearScrollback, PopsOut, run),
        ("close", ClosePane, Hides, hidden),
        ("restart", RestartAgent, Hides, hidden),
        ("clear", ClearScrollback, Hides, hidden),
        // It ends nothing, and the shortcut does it too.
        ("read", ReadAloud, Hides, run),
    ];
    let wrong: Vec<String> = expected
        .into_iter()
        .filter_map(|(name, command, meanwhile, expected)| {
            let (changed, why) = command_run_after(command, meanwhile);
            let got = (changed, why.as_str());
            (got != expected).then(|| format!("{name}, {meanwhile:?}: {got:?}, not {expected:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// With no active pane there is nothing for them to do, and they say that too.
#[test]
fn close_restart_and_clear_in_the_palette_say_when_no_pane_is_active() {
    use PaletteCommand::{ClearScrollback, ClosePane, RestartAgent};
    with_visual_app(|app, cx| {
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                add_project(app, window.window_handle(), "main window");
                for command in [ClosePane, RestartAgent, ClearScrollback] {
                    app.open_search_palette(window, cx);
                    app.activate_search_item(SearchItem::RunCommand(command), window, cx);
                }
            })
        });
        let said = app.read_with(cx, |app, _| not_run(app).join(" "));
        assert_eq!(said, ["No pane was active."; 3].join(" "));
    });
}

/// The same for the toolbar's Snippets menu.
#[test]
fn a_snippet_in_the_toolbars_menu_goes_to_no_other_agent_either() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let written = || panes.each_ref().map(|on| on.session.input_rev());
        let before = written();
        let snippet = zebra();
        let id = snippet.id;
        for closes in [false, true] {
            press_snippets(cx, &app, main);
            app.update(cx, |app, cx| {
                app.snippets = vec![snippet.clone()];
                if closes {
                    app.close_pane(panes[1].iid, "auto-close (exit)", false, cx);
                }
            });
            cx.run_until_parked();
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let target = app.snippets_menu_target.clone();
                    app.send_picked_snippet(target, id, window, cx)
                })
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(written(), [before[0], before[1] + 2], "closes: {closes}");
        }
    });
}

/// Wait until a program other than `old` runs in `iid`.
fn started(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    iid: Uuid,
    old: Option<&Arc<TerminalSession>>,
) -> Arc<TerminalSession> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        let session = app.read_with(cx, |app, cx| {
            let view = app.terminals.get(&iid)?;
            Some(view.read(cx).session().clone())
        });
        if let Some(session) = session
            && old.is_none_or(|old| !Arc::ptr_eq(old, &session))
        {
            return session;
        }
        assert!(Instant::now() < deadline, "the program didn't start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// You open a tab and the palette or the menu right after it. The program is there by the
/// time you pick, so it gets the snippet. One that has taken its place by then doesn't.
#[test]
fn a_snippet_goes_to_an_agent_that_was_still_starting() {
    let sent = [false, true].map(|restarts| {
        let mut written = [0; 3];
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [beside, on] = side_by_side(cx, &app, main);
            let snippet = zebra();
            let id = snippet.id;
            app.update(cx, |app, _| app.snippets = vec![snippet]);
            let tab = open_a_tab(cx, &app, &on, Start::NotThereYet);
            press_snippets(cx, &app, main);
            cx.simulate_keystrokes(main, "ctrl-p");
            app.read_with(cx, |app, _| {
                assert!(app.show_search_palette && !app.terminals.contains_key(&tab));
            });
            let mut session = started(cx, &app, tab, None);
            cx.simulate_input(main, "zebra");
            if restarts {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        app.terminals.remove(&tab);
                        session.kill();
                        let reason = muxel_core::TerminalLaunchReason::Restart;
                        app.spawn_terminal_deferred(tab, reason, window, cx);
                    })
                })
                .unwrap();
                session = started(cx, &app, tab, Some(&session));
            }
            let sessions = [&beside.session, &on.session, &session];
            let before = sessions.map(|session| session.input_rev());
            cx.simulate_keystrokes(main, "enter");
            cx.run_until_parked();
            app.read_with(cx, |app, _| assert!(!app.show_search_palette));
            // The menu is still open.
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let target = app.snippets_menu_target.clone();
                    app.send_picked_snippet(target, id, window, cx)
                })
            })
            .unwrap();
            cx.run_until_parked();
            written = [0, 1, 2].map(|i| sessions[i].input_rev() - before[i]);
        });
        written
    });
    assert_eq!(sent, [[0, 0, 4], [0, 0, 0]]);
}

/// The palette is open in the main window, and you open the menu in a project's own one.
#[test]
fn the_palette_and_the_snippets_menu_each_keep_their_agent() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let on = two_terminals(cx, &app, main);
        let snippet = zebra();
        let id = snippet.id;
        app.update(cx, |app, _| app.snippets = vec![snippet]);
        let written = || on.each_ref().map(|on| on.session.input_rev());

        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-p");
        cx.simulate_input(main, "zebra");
        to_front(cx, on[1].window);
        app.read_with(cx, |app, _| {
            assert_eq!(app.active_instance, Some(on[1].iid))
        });
        press_snippets(cx, &app, on[1].window);
        to_front(cx, main);
        let before = written();
        cx.simulate_keystrokes(main, "enter");
        cx.run_until_parked();
        let palette = written();
        assert_eq!(palette, [before[0] + 2, before[1]], "the palette's");
        cx.update_window(on[1].window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let target = app.snippets_menu_target.clone();
                app.send_picked_snippet(target, id, window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(written(), [palette[0], palette[1] + 2], "the menu's");
    });
}

/// The press that brings a window to the front can come before that window knows that it's
/// there. The menu is still for the agent in it.
#[test]
fn the_snippets_menu_is_for_the_window_it_was_opened_in() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let on = two_terminals(cx, &app, main);
        for (here, there) in [(0, 1), (1, 0)] {
            to_front(cx, on[there].window);
            press_snippets(cx, &app, on[here].window);
            app.read_with(cx, |app, cx| {
                assert_eq!(app.active_instance, Some(on[there].iid));
                let target = app.snippets_menu_target.as_ref();
                assert_eq!(app.snippet_pane(target, cx), Some(on[here].iid));
            });
        }
    });
}

/// Back in the main window without a click in a pane, as after Alt+Tab, what is
/// typed is for the pane that is shown as the active one.
#[test]
fn a_pane_that_pops_out_leaves_the_keyboard_to_the_one_active_now() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        assert_eq!(typed_in_main(cx, &panes), [false, true]);
        pop_out(cx, &app, main, panes[1].iid);
        to_front(cx, main);
        assert_eq!(typed_in_main(cx, &panes), [true, false]);
        let active = app.read_with(cx, |app, _| app.active_instance);
        assert_eq!(active, Some(panes[0].iid));
    });
}

/// Also when the main window has had its keyboard on another pane since.
#[test]
fn a_terminal_that_docks_is_the_one_typed_in_and_closed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let popout = pop_out(cx, &app, main, panes[1].iid);
        to_front(cx, main);
        to_front(cx, popout);
        dock(cx, &app, main, popout, panes[1].iid);
        assert_eq!(typed_in_main(cx, &panes), [false, true]);
        cx.simulate_keystrokes(main, "ctrl-shift-w");
        let closing = app.read_with(cx, |app, _| {
            panes.each_ref().map(|on| app.is_closing(on.iid))
        });
        assert_eq!(closing, [false, true]);
    });
}

/// Both are built again for the main window, at its next frame.
#[test]
fn a_file_or_a_page_that_docks_has_the_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let (pid, near) = (panes[1].pid, ResourceOrigin::Pane(panes[1].iid));
        let opened = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let path = Some(text_file(app, pid, "notes.txt"));
                    let focus = OpenFocus::Focus;
                    let file = app.open_editor_at(pid, path, near, focus, window, cx);
                    let url = "https://example.test/first".to_string();
                    let page = app.open_browser_in_project(pid, url, near, None, focus, window, cx);
                    [file.unwrap(), page.unwrap()]
                })
            })
            .unwrap();
        cx.run_until_parked();
        for iid in opened {
            let popout = pop_out(cx, &app, main, iid);
            dock(cx, &app, main, popout, iid);
            let keyboard = cx
                .update_window(main, |_, window, cx| {
                    app.read(cx).pane_with_keyboard(window, cx)
                })
                .unwrap();
            let active = app.read_with(cx, |app, _| app.active_instance);
            assert_eq!([keyboard, active], [Some(iid); 2]);
        }
    });
}

#[test]
fn a_pane_that_docks_leaves_a_box_its_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let popout = pop_out(cx, &app, main, panes[1].iid);
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-i");
        cx.simulate_input(main, "hel");
        to_front(cx, popout);
        dock(cx, &app, main, popout, panes[1].iid);
        cx.simulate_input(main, "lo");
        let typed = app.read_with(cx, |app, cx| {
            let input = app.broadcast_input.read(cx);
            input.value().to_string()
        });
        assert_eq!(typed, "hello");
    });
}

/// Maximized, another pane hides it, and the Dashboard hides them all.
#[test]
fn a_pane_that_docks_out_of_sight_leaves_the_active_one_its_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let [left, right] = panes.each_ref().map(|on| on.iid);
        let cover: [fn(&mut MuxelApp, Uuid); 2] = [
            |app, left| app.maximized = Some(left),
            |app, _| app.main_view = MainView::Dashboard,
        ];
        let docked = cover.map(|cover| {
            let popout = pop_out(cx, &app, main, right);
            to_front(cx, main);
            app.update(cx, |app, cx| {
                cover(app, left);
                cx.notify();
            });
            to_front(cx, popout);
            dock(cx, &app, main, popout, right);
            let typed = typed_in_main(cx, &panes);
            let now = app.update(cx, |app, cx| {
                cx.notify();
                app.main_view = MainView::Panes;
                (app.active_instance, app.maximized.take())
            });
            cx.run_until_parked();
            (typed, now)
        });
        let active = Some(left);
        assert_eq!(
            docked,
            [
                ([true, false], (active, active)),
                ([false, false], (active, None))
            ]
        );
    });
}

/// The palette was opened on the main window's pane, and acts on that. The window the
/// pane docks in has no other, so you go on typing in it there.
#[test]
fn a_pane_that_docks_in_its_own_window_leaves_an_open_palette_its_pane() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, there] = two_terminals(cx, &app, main);
        let popout = pop_out(cx, &app, there.window, there.iid);
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-p");
        to_front(cx, popout);
        dock(cx, &app, main, popout, there.iid);
        app.read_with(cx, |app, _| {
            assert!(app.show_search_palette);
            assert_eq!(app.active_instance, Some(here.iid));
        });
        assert_eq!(focused(cx, there.window), Some(there.keyboard));
    });
}

/// The pane beside it waits for Run again, so the project's own window had its keyboard
/// on nothing. That goes to the docked pane, also while a palette is open elsewhere.
#[test]
fn a_pane_that_docks_beside_one_without_a_terminal_has_the_keyboard() {
    for palette in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [_, there] = two_terminals(cx, &app, main);
            app.update(cx, |app, _| {
                let mut waiting = Instance::shell(there.pid);
                waiting.program = Some("cmd.exe".into());
                waiting.literal_argv = true;
                let iid = waiting.id;
                app.workspace.add_instance(waiting);
                let layout = &mut app.workspace.project_mut(there.pid).unwrap().layout;
                assert!(split(layout, there.iid, SplitDirection::Horizontal, iid));
            });
            cx.run_until_parked();
            let popout = pop_out(cx, &app, there.window, there.iid);
            to_front(cx, there.window);
            if palette {
                to_front(cx, main);
                cx.simulate_keystrokes(main, "ctrl-shift-p");
            }
            to_front(cx, popout);
            dock(cx, &app, main, popout, there.iid);
            assert_eq!(
                focused(cx, there.window),
                Some(there.keyboard),
                "with a palette open: {palette}"
            );
        });
    }
}

/// You went to the palette from a page's address bar, and type on there afterwards.
#[test]
fn a_pane_that_docks_under_an_open_palette_leaves_an_address_bar_its_typing() {
    dock_after_opening_the_palette_from_an_address_bar(false);
}

#[test]
fn a_pane_that_docks_after_the_palette_closed_leaves_an_address_bar_its_typing() {
    dock_after_opening_the_palette_from_an_address_bar(true);
}

fn dock_after_opening_the_palette_from_an_address_bar(closed: bool) {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, there] = two_terminals(cx, &app, main);
        let near = ResourceOrigin::Pane(there.iid);
        let page = cx
            .update_window(there.window, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let url = "https://example.test/first".to_string();
                    let focus = OpenFocus::Focus;
                    app.open_browser_in_project(there.pid, url, near, None, focus, window, cx)
                })
            })
            .unwrap()
            .unwrap();
        cx.run_until_parked();
        let popout = pop_out(cx, &app, there.window, there.iid);
        to_front(cx, there.window);
        let view = app.read_with(cx, |app, _| app.browsers[&page].clone());
        cx.update_window(there.window, |_, window, cx| {
            view.update(cx, |view, cx| view.focus_address_for_test(window, cx))
        })
        .unwrap();
        let bar = focused(cx, there.window);
        cx.simulate_keystrokes(there.window, "ctrl-shift-p");
        assert!(app.read_with(cx, |app, _| app.show_search_palette));
        if closed {
            cx.simulate_keystrokes(main, "escape");
            assert!(app.read_with(cx, |app, _| !app.show_search_palette));
        }
        to_front(cx, popout);
        dock(cx, &app, main, popout, there.iid);
        to_front(cx, there.window);
        assert_eq!(focused(cx, there.window), bar);
    });
}

/// It's built when the main window draws, and you're in another one by then.
#[test]
fn a_file_that_docks_behind_another_window_is_active_once_its_own_is_in_front() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, there] = two_terminals(cx, &app, main);
        to_front(cx, main);
        let near = ResourceOrigin::Pane(here.iid);
        let file = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let path = Some(text_file(app, here.pid, "notes.txt"));
                    app.open_editor_at(here.pid, path, near, OpenFocus::Focus, window, cx)
                })
            })
            .unwrap()
            .unwrap();
        cx.run_until_parked();
        let popout = pop_out(cx, &app, main, file);
        to_front(cx, there.window);
        cx.update_window(popout, |_, window, cx| {
            app.update(cx, |app, cx| app.redock_popout(file, cx));
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
        let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
        assert!(app.read_with(cx, |app, _| app.editors.contains_key(&file)));
        assert_eq!(active(cx), Some(there.iid));
        to_front(cx, main);
        assert_eq!(active(cx), Some(file));
    });
}

/// In the main window and in a project's own.
#[test]
fn a_window_whose_only_pane_pops_out_keeps_its_shortcuts() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let opened = windows.map(|on| {
            to_front(cx, on.window);
            pop_out(cx, &app, on.window, on.iid);
            to_front(cx, on.window);
            cx.simulate_keystrokes(on.window, "ctrl-shift-p");
            app.update(cx, |app, _| std::mem::take(&mut app.show_search_palette))
        });
        assert_eq!(opened, [true; 2]);
    });
}

#[test]
fn a_pane_that_docks_leaves_an_address_bar_and_a_find_bar_the_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let (pid, near) = (panes[0].pid, ResourceOrigin::Pane(panes[0].iid));
        let (page, file) = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let url = "https://example.test/first".to_string();
                    let focus = OpenFocus::Focus;
                    let page = app.open_browser_in_project(pid, url, near, None, focus, window, cx);
                    let path = Some(text_file(app, pid, "notes.txt"));
                    let file = app.open_editor_at(pid, path, near, focus, window, cx);
                    (page.unwrap(), file.unwrap())
                })
            })
            .unwrap();
        cx.run_until_parked();
        for iid in [page, file] {
            let popout = pop_out(cx, &app, main, panes[1].iid);
            to_front(cx, main);
            let of_the_pane = cx
                .update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        app.focus_instance(iid, window, cx);
                        window.focused(cx)
                    })
                })
                .unwrap();
            cx.run_until_parked();
            if iid == file {
                cx.simulate_keystrokes(main, "ctrl-f");
            } else {
                let view = app.read_with(cx, |app, _| app.browsers[&page].clone());
                cx.update_window(main, |_, window, cx| {
                    view.update(cx, |view, cx| view.focus_address_for_test(window, cx))
                })
                .unwrap();
            }
            let bar = focused(cx, main);
            assert_ne!(bar, of_the_pane, "no bar was opened");
            to_front(cx, popout);
            dock(cx, &app, main, popout, panes[1].iid);
            assert_eq!(focused(cx, main), bar);
        }
    });
}

/// Begin a dictation, as the shortcut does, without a microphone.
fn dictate(cx: &mut TestAppContext, app: &Entity<MuxelApp>) {
    app.update(cx, |app, _| record(app, false));
}

/// The words are for the other pane, and so is what you type.
#[test]
fn a_pane_that_docks_beside_the_one_you_dictate_to_leaves_it_the_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let popout = pop_out(cx, &app, main, panes[1].iid);
        to_front(cx, main);
        dictate(cx, &app);
        to_front(cx, popout);
        dock(cx, &app, main, popout, panes[1].iid);
        let active = app.read_with(cx, |app, _| app.active_instance);
        assert_eq!(active, Some(panes[0].iid));
        assert_eq!(typed_in_main(cx, &panes), [true, false]);
    });
}

/// Meanwhile you type in the pane left in the main window, and that is the
/// active one again when the dictation stops, or is forgotten because you go to
/// the workspace selector.
#[test]
fn a_pane_popped_out_while_it_is_dictated_to_gets_the_words() {
    for forgotten in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let panes = side_by_side(cx, &app, main);
            dictate(cx, &app);
            pop_out(cx, &app, main, panes[1].iid);
            to_front(cx, main);
            let typed = typed_in_main(cx, &panes);

            let received = || panes.each_ref().map(|on| on.session.input_rev());
            let before = received();
            let active = cx
                .update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        let target = app.active_instance;
                        if forgotten {
                            app.open_workspace_selector(cx);
                            return [target, app.active_instance];
                        }
                        let words = target.and_then(|iid| app.terminal_input_admission(iid, cx));
                        app.toggle_speech(window, cx);
                        let active = app.active_instance;
                        app.insert_transcript(words, "words", false, window, cx);
                        [target, active]
                    })
                })
                .unwrap();
            let after = received();
            assert_eq!([0, 1].map(|i| after[i] != before[i]), [false, !forgotten]);
            assert_eq!(active, [panes[1].iid, panes[0].iid].map(Some));
            assert_eq!(typed, [true, false]);
            cx.run_until_parked();
        });
    }
}

/// It stays the active one, though there is no pane left to dock it beside.
#[test]
fn a_projects_only_pane_docks_again_while_it_is_dictated_to() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, _] = two_terminals(cx, &app, main);
        to_front(cx, main);
        dictate(cx, &app);
        let popout = pop_out(cx, &app, main, here.iid);
        dock(cx, &app, main, popout, here.iid);
        let panes = app.read_with(cx, |app, _| {
            let layout = &app.workspace.project(here.pid).unwrap().layout;
            layout.as_ref().map(PaneNode::collect_instances)
        });
        assert_eq!(panes, Some(vec![here.iid]));
        assert_eq!(focused(cx, main), Some(here.keyboard));
    });
}

/// The main window is in front already, so nothing follows its keyboard.
#[test]
fn a_popped_out_terminal_restarted_from_the_main_window_is_the_one_typed_in_and_closed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [left, right] = side_by_side(cx, &app, main);
        pop_out(cx, &app, main, right.iid);
        to_front(cx, main);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.restart_agent(right.iid, window, cx))
        })
        .unwrap();
        // Until it prints something its pane says it's starting, and takes no keys.
        let deadline = Instant::now() + Duration::from_secs(30);
        let session = loop {
            cx.executor().advance_clock(Duration::from_millis(250));
            cx.run_until_parked();
            let started = app.read_with(cx, |app, cx| {
                let view = app.terminals.get(&right.iid)?.read(cx);
                view.has_visible_content().then(|| view.session().clone())
            });
            if let Some(session) = started {
                break session;
            }
            assert!(Instant::now() < deadline, "it didn't start again");
            std::thread::sleep(Duration::from_millis(20));
        };
        // The spinner draws the next frame in muxel. A test has no frames of its own.
        app.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let received = || [left.session.input_rev(), session.input_rev()];
        let before = received();
        cx.simulate_input(main, "y");
        let after = received();
        assert_eq!([0, 1].map(|i| after[i] != before[i]), [false, true]);
        cx.simulate_keystrokes(main, "ctrl-shift-w");
        let closing = app.read_with(cx, |app, _| {
            [left.iid, right.iid].map(|iid| app.is_closing(iid))
        });
        assert_eq!(closing, [false, true]);
    });
}

#[test]
fn a_palette_command_leaves_the_pane_of_the_window_in_front_active() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        cx.simulate_keystrokes(windows[1].window, "ctrl-shift-p");
        cx.simulate_input(main, "clear scrollback");
        // The agent there prints something, so that window is the last one drawn.
        cx.update_window(windows[1].window, |_, window, _| window.refresh())
            .unwrap();
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(have_history(&windows), [true, false]);
        let active = app.read_with(cx, |app, _| app.active_instance);
        let [here, _] = windows;
        assert_eq!(
            (active, focused(cx, main)),
            (Some(here.iid), Some(here.keyboard))
        );
    });
}

#[test]
fn a_snippet_picked_in_the_palette_shows_the_agent_it_went_to() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, there] = two_terminals(cx, &app, main);
        let before = there.session.input_rev();
        app.update(cx, |app, _| {
            app.snippets = vec![muxel_core::Snippet {
                id: Uuid::new_v4(),
                name: "Say hello".into(),
                text: "hello".into(),
                submit: false,
            }];
        });
        cx.simulate_keystrokes(there.window, "ctrl-shift-p");
        cx.simulate_input(main, "say hello");
        cx.simulate_keystrokes(main, "enter");
        assert_ne!(
            there.session.input_rev(),
            before,
            "the snippet went nowhere"
        );
        assert_eq!(cx.update(|cx| cx.active_window()), Some(there.window));
        assert_eq!(focused(cx, there.window), Some(there.keyboard));
        let active = app.read_with(cx, |app, _| app.active_instance);
        assert_eq!(active, Some(there.iid));
    });
}

#[test]
fn a_dictation_that_stops_leaves_the_pane_of_the_window_in_front_active() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
        dictate(cx, &app);
        to_front(cx, main);
        assert_eq!(active(cx), Some(windows[1].iid));
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.toggle_speech(window, cx))
        })
        .unwrap();
        assert_eq!(active(cx), Some(windows[0].iid));
        cx.run_until_parked();
    });
}

/// The main window recorded it. By the time the words are there, it is still in
/// front, or you have gone to another app, which must stay in front.
#[test]
fn a_dictation_ends_on_its_agent_in_that_agents_window() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, there] = two_terminals(cx, &app, main);
        // You had clicked its toolbar.
        let root = app.read_with(cx, |app, cx| {
            app.secondary_windows[0].view.read(cx).focus_handle.clone()
        });
        for in_front in [true, false] {
            cx.update_window(there.window, |_, window, cx| window.focus(&root, cx))
                .unwrap();
            to_front(cx, main);
            if !in_front {
                gpui::VisualTestContext::from_window(main, cx).deactivate_window();
            }
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let target = app.terminal_input_admission(there.iid, cx);
                    assert!(target.is_some());
                    app.insert_transcript(target, "words", false, window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(focused(cx, there.window), Some(there.keyboard.clone()));
            let front = cx.update(|cx| cx.active_window());
            assert_eq!(front, in_front.then_some(there.window));
        }
    });
}

#[test]
fn a_dictation_keeps_its_agent_when_it_brings_the_main_window_to_the_front() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        let target = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
        // As the shortcut leaves it, without a microphone.
        app.update(cx, |app, _| app.stt_state = SttState::Recording);
        to_front(cx, main);
        assert_eq!(target(cx), Some(windows[1].iid));

        for open in [MuxelApp::open_search_palette, MuxelApp::open_find_panel] {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| open(app, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            cx.simulate_keystrokes(main, "escape");
            let open = app.read_with(cx, |app, _| app.show_search_palette || app.show_find_panel);
            assert!(!open);
            assert_eq!(target(cx), Some(windows[1].iid));
        }
    });
}

#[test]
fn an_agent_that_launches_behind_another_window_has_the_keyboard_on_coming_back() {
    with_app_drawing(true, |cx, main| {
        let app = main.entity(cx).unwrap();
        let [_, there] = back_in_the_main_window(cx, main);
        let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
        main.update(cx, |app, window, cx| app.new_tab(window, cx))
            .unwrap();
        let new = active(cx).unwrap();
        let launched =
            |cx: &TestAppContext| app.read_with(cx, |app, _| app.terminals.get(&new).cloned());

        cx.update_window(there.window, |_, window, _| window.activate_window())
            .unwrap();
        while active(cx) != Some(there.iid) {
            assert!(cx.executor().tick(), "the second window never took over");
        }
        assert!(launched(cx).is_none(), "it launched too soon to tell");
        let deadline = Instant::now() + Duration::from_secs(30);
        let view = loop {
            if let Some(view) = launched(cx) {
                break view;
            }
            assert!(Instant::now() < deadline, "the new agent never launched");
            cx.executor().advance_clock(Duration::from_millis(250));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        };
        let keyboard = view.read_with(cx, |view, cx| view.focus_handle(cx));
        assert_eq!(focused(cx, main), Some(keyboard));
        assert_eq!(
            active(cx),
            Some(there.iid),
            "the window in front lost its pane"
        );

        to_front(cx, main.into());
        assert_eq!(active(cx), Some(new));
    });
}

/// You have gone on to something else by the time the words are there. They go to
/// their agent, but what is on screen and the keyboard stay as they are.
#[test]
fn a_dictation_doesnt_bring_back_an_agent_you_left() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [here, _] = two_terminals(cx, &app, main);
        to_front(cx, main);
        let before = here.session.input_rev();
        let root = app.read_with(cx, |app, _| app.focus_handle.clone());
        cx.update_window(main, |_, window, cx| {
            window.focus(&root, cx);
            app.update(cx, |app, cx| {
                app.main_view = MainView::Dashboard;
                let target = app.terminal_input_admission(here.iid, cx);
                assert!(target.is_some());
                app.insert_transcript(target, "words", false, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_ne!(here.session.input_rev(), before, "the words went nowhere");
        assert_eq!(focused(cx, main), Some(root));
        app.read_with(cx, |app, _| {
            assert!(
                app.main_view == MainView::Dashboard,
                "it left the Dashboard"
            );
        });
    });
}

/// How far the program in a tab that was just opened has come.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Start {
    NotThereYet,
    Silent,
    Printed,
}

/// In the window and pane of `on`, open a tab with the shortcut, and wait until
/// it is at `start`.
fn open_a_tab(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    on: &OnTerminal,
    start: Start,
) -> Uuid {
    to_front(cx, on.window);
    let args = match start {
        Start::Printed => ["/d", "/k", "echo", "ready"],
        _ => WAIT,
    };
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.presets[0].args = args.map(String::from).into();
            app.focus_instance(on.iid, window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes(on.window, "ctrl-t");
    let tab = app.read_with(cx, |app, _| app.active_instance).unwrap();
    assert_ne!(tab, on.iid, "no tab opened");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let now = app.read_with(cx, |app, cx| match app.terminals.get(&tab) {
            None => Start::NotThereYet,
            Some(view) if view.read(cx).has_visible_content() => Start::Printed,
            Some(_) => Start::Silent,
        });
        if now == start {
            // The spinner draws the next frame in muxel. A test has no frames of its own.
            app.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            return tab;
        }
        assert!(Instant::now() < deadline, "the tab didn't get that far");
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// In the main window and in a project's own one, however far the program is.
#[test]
fn ctrl_tab_leaves_a_tab_that_is_still_starting() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let left = two_terminals(cx, &app, main).map(|on| {
            [Start::NotThereYet, Start::Silent, Start::Printed].map(|start| {
                let tab = open_a_tab(cx, &app, &on, start);
                cx.simulate_keystrokes(on.window, "ctrl-tab");
                let left = app.read_with(cx, |app, _| app.active_instance) != Some(tab);
                if start == Start::Printed && left {
                    app.update(cx, |app, _| {
                        let activity = &mut app.workspace.instance_mut(tab).unwrap().activity;
                        activity.last_attended_at = None;
                        activity.completed_at = Some(100);
                    });
                    click_on(cx, &app, on.window, tab);
                    app.read_with(cx, |app, _| {
                        assert!(app.on_screen(tab));
                        assert!(!app.workspace.instance(tab).unwrap().activity.is_unread());
                    });
                }
                left
            })
        });
        assert_eq!(left, [[true; 3]; 2]);
    });
}

/// Its terminal isn't drawn yet, so nothing but the spinner shows where it went.
#[test]
fn an_agent_that_changes_windows_while_it_starts_is_told_that_you_left() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, own] = two_terminals(cx, &app, main);
        let third = app.update(cx, |app, _| add_project(app, main, "third window"));
        let third = to_its_own_window(cx, &app, main, third);
        let iid = open_a_tab(cx, &app, &own, Start::Silent);
        let agent = app.read_with(cx, |app, cx| app.terminals[&iid].read(cx).session().clone());
        cx.update_window(own.window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, main);
        click_on(cx, &app, main, iid);
        // That you're there waits for its first draw. So say it here, or the test
        // couldn't see that it's taken back.
        agent.report_focus(true);
        to_front(cx, third);
        assert!(!agent.is_focused());
    });
}

/// Nobody can see yet what a key or a paste would answer. Tab doesn't take the
/// keyboard to a button either, where the next Enter would press it. The program
/// hears that it has the keyboard only once it can have asked for that.
#[test]
fn a_tab_takes_no_keys_before_its_program_has_printed_something() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("yes".into())));
        for on in two_terminals(cx, &app, main) {
            for start in [Start::Silent, Start::Printed] {
                let tab = open_a_tab(cx, &app, &on, start);
                let (keyboard, session) = app.read_with(cx, |app, cx| {
                    let view = app.terminals[&tab].read(cx);
                    (view.focus_handle(cx), view.session().clone())
                });
                let beside = on.session.input_rev();
                assert_eq!(session.is_focused(), start == Start::Printed);
                for keys in [
                    "y",
                    "ctrl-v",
                    "ctrl-shift-v",
                    "shift-insert",
                    "tab",
                    "shift-tab",
                    "enter",
                    "ctrl-p",
                ] {
                    let before = session.input_rev();
                    cx.simulate_keystrokes(on.window, keys);
                    let took_it = session.input_rev() != before;
                    assert_eq!(took_it, start == Start::Printed, "{keys} {start:?}");
                    assert_eq!(focused(cx, on.window), Some(keyboard.clone()), "{keys}");
                }
                assert_eq!(on.session.input_rev(), beside);
                assert!(!app.read_with(cx, |app, _| app.show_search_palette));
            }
        }
    });
}

#[test]
fn a_dialog_over_a_tab_that_is_still_starting_leaves_it_the_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let has_it = two_terminals(cx, &app, main).map(|on| {
            let tab = open_a_tab(cx, &app, &on, Start::Silent);
            app.update(cx, |app, cx| {
                app.confirm = Some(PendingConfirm {
                    title: "Close pane?".into(),
                    message: "Running".into(),
                    confirm_label: "Close".into(),
                    details: Vec::new(),
                    action: ConfirmAction::CloseBatch(vec![tab]),
                });
                cx.notify();
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(on.window, "ctrl-tab");
            let active = app.read_with(cx, |app, _| app.active_instance);
            assert_eq!(active, Some(tab), "the dialog let the shortcut through");
            cx.simulate_keystrokes(on.window, "escape");
            let keyboard = app.read_with(cx, |app, cx| {
                assert!(app.confirm.is_none());
                app.terminals[&tab].read(cx).focus_handle(cx)
            });
            focused(cx, on.window) == Some(keyboard)
        });
        assert_eq!(has_it, [true; 2]);
    });
}

#[test]
fn shortcuts_work_after_a_click_on_the_toolbar_of_a_projects_own_window() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let windows = two_terminals(cx, &app, main);
        cx.update_window(windows[1].window, |_, window, cx| {
            app.update(cx, |app, cx| app.deselect_pane(window, cx))
        })
        .unwrap();
        cx.simulate_keystrokes(windows[1].window, "ctrl-shift-k");
        assert_eq!(have_history(&windows), [true, false]);
    });
}

#[test]
fn a_tab_key_pressed_before_the_program_is_there_leaves_its_pane_the_keyboard() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let has_it = two_terminals(cx, &app, main).map(|on| {
            let tab = open_a_tab(cx, &app, &on, Start::NotThereYet);
            cx.simulate_keystrokes(on.window, "tab");
            let deadline = Instant::now() + Duration::from_secs(30);
            let keyboard = loop {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
                let there = app.read_with(cx, |app, cx| {
                    let view = app.terminals.get(&tab)?;
                    Some(view.read(cx).focus_handle(cx))
                });
                if let Some(keyboard) = there {
                    break keyboard;
                }
                assert!(Instant::now() < deadline, "the program didn't start");
                std::thread::sleep(Duration::from_millis(20));
            };
            focused(cx, on.window) == Some(keyboard)
        });
        assert_eq!(has_it, [true; 2]);
    });
}

#[test]
fn ctrl_p_opens_the_palette_before_the_program_is_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let opened = two_terminals(cx, &app, main).map(|on| {
            open_a_tab(cx, &app, &on, Start::NotThereYet);
            cx.simulate_keystrokes(on.window, "ctrl-p");
            let open = app.read_with(cx, |app, _| app.show_search_palette);
            cx.simulate_keystrokes(main, "escape");
            open
        });
        assert_eq!(opened, [true; 2]);
    });
}
