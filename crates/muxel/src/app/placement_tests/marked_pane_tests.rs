//! One pane is shown as the active one. What is typed goes to it, and Close pane
//! closes it, also after a pane beside it closed.

use super::super::hotbar::MainView;
use super::super::popout_lifecycle_tests::with_visual_app;
use super::super::reminders_ui::Ringing;
use super::super::remote_reconnect_tests::Probes;
use super::super::{
    ConfirmAction, FindHit, GitModalKind, LaunchTicket, OpenFocus, PasswordAction,
    RemoteRestartCompletion, ResourceOrigin, WorktreeDispose, libraries_ui::LibraryDialog,
    steps_into,
};
use super::{
    Meanwhile, MuxelApp, OnTerminal, PaletteCommand, PaneReading, PaneView, ReadState, SearchItem,
    WAIT, add_project, dictate, focused, let_happen, live_terminal, not_run, pane, pop_out,
    text_file, to_front,
};
use crate::integrations::edit_reminders;
use crate::settings_view::SettingsSection;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable,
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, Pixels,
    PlatformInput, Point, TestAppContext, VisualTestContext, Window, point, px, size,
};
use gpui_component::input::InputState;
use muxel_core::library::hub::{JobKind, JobOutcome};
use muxel_core::library::{LibItemKey, LibKind, LibLoop, LoopContent, ParsedLibrary};
use muxel_core::reminders::{LocalZone, Reminder};
use muxel_core::tmux::{RemoteSession, Socket};
use muxel_core::workflow::Workflow;
use muxel_core::{
    Instance, LoopSchedule, PaneNode, PostRunAction, Project, RemoteHost, RemoteLayout, RemoteRef,
    Runner, SplitDirection, StartupAgent, TerminalLaunchReason, Workspace, Worktree, add_tab,
    split,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const CLOSE_PANE: &str = "ctrl-shift-w";
const DASHBOARD: &str = "ctrl-shift-e";
const SEARCH: &str = "ctrl-shift-f";
const PALETTE: &str = "ctrl-shift-p";

/// Named live terminals, in the main window and a project's own.
struct Panes {
    app: Entity<MuxelApp>,
    all: Vec<(&'static str, OnTerminal)>,
}

impl Panes {
    fn get(&self, name: &str) -> &OnTerminal {
        let found = self.all.iter().find(|(known, _)| *known == name);
        &found.expect("a pane of this test").1
    }

    /// Show `groups` of tabs side by side in `window`. The last one has the
    /// keyboard.
    fn fill(
        &mut self,
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        pid: Uuid,
        groups: &[&[&'static str]],
    ) {
        let app = self.app.clone();
        let made = cx
            .update_window(window, |_, window, cx| {
                window.activate_window();
                app.update(cx, |app, cx| {
                    app.settings.confirm_close_terminal = false;
                    app._status_timer = gpui::Task::ready(());
                    let mut made = Vec::new();
                    let mut last = None;
                    for group in groups {
                        let mut front = None;
                        for &name in *group {
                            let (iid, view) = live_terminal(app, pid, window, cx);
                            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                            match (front, last) {
                                (Some(front), _) => assert!(add_tab(layout, front, iid)),
                                (None, Some(last)) => {
                                    assert!(split(layout, last, SplitDirection::Horizontal, iid))
                                }
                                (None, None) => *layout = Some(PaneNode::leaf(iid)),
                            }
                            front = Some(iid);
                            last = Some(iid);
                            made.push((name, iid, view));
                        }
                    }
                    app.focus_instance(last.unwrap(), window, cx);
                    made
                })
            })
            .unwrap();
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(1600.0), px(900.0)));
        cx.run_until_parked();
        for (name, iid, view) in made {
            let (keyboard, session) = view.read_with(cx, |view, cx| {
                (view.focus_handle(cx), view.session().clone())
            });
            let on = OnTerminal {
                window,
                pid,
                iid,
                keyboard,
                session,
            };
            self.all.push((name, on));
        }
    }

    /// The pane shown as the active one, the one that gets what is typed in
    /// `window`, and those that were closed.
    fn look(&self, cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
        let active = self.app.read_with(cx, |app, _| app.active_instance);
        let active = self.all.iter().find(|(_, on)| Some(on.iid) == active);
        let active = active.map_or("none", |(name, _)| *name);
        // A pane that was launched again has another session.
        let received = |cx: &TestAppContext| {
            self.app.read_with(cx, |app, cx| {
                let all = self.all.iter();
                all.map(|(_, on)| match app.terminals.get(&on.iid) {
                    Some(view) => view.read(cx).session().input_rev(),
                    None => on.session.input_rev(),
                })
                .collect::<Vec<_>>()
            })
        };
        let before = received(cx);
        cx.simulate_input(window, "y");
        let typed = received(cx).into_iter().zip(before);
        let typed = self.all.iter().zip(typed);
        let typed: Vec<_> = typed
            .filter(|(_, (after, before))| after != before)
            .map(|((name, _), _)| *name)
            .collect();
        format!(
            "active: {active}, typed in: {}, {}",
            if typed.is_empty() {
                "none".to_string()
            } else {
                typed.join(" ")
            },
            self.closed(cx),
        )
    }

    /// Those with no more history than what their shell may still print as it starts.
    fn cleared(&self) -> String {
        let all = self.all.iter();
        let cleared = all.filter(|(_, on)| on.session.grid_metrics().0 <= 100);
        let cleared: Vec<_> = cleared.map(|(name, _)| *name).collect();
        cleared.join(" ")
    }

    fn closed(&self, cx: &mut TestAppContext) -> String {
        let closed: Vec<_> = self.app.read_with(cx, |app, _| {
            let gone = |iid| app.is_closing(iid) || app.workspace.instance(iid).is_none();
            let all = self.all.iter().filter(|(_, on)| gone(on.iid));
            all.map(|(name, _)| *name).collect()
        });
        format!("closed: {}", closed.join(" "))
    }
}

fn open_its_own_window(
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
    app.read_with(cx, |app, _| app.secondary_windows[0].handle)
}

/// "one" beside "two" in the main window, and "three" beside "four" in a
/// project's own, which is in front.
fn two_windows(cx: &mut TestAppContext, app: &Entity<MuxelApp>, main: AnyWindowHandle) -> Panes {
    let mut panes = Panes {
        app: app.clone(),
        all: Vec::new(),
    };
    let [shown, other] = ["main window", "second window"]
        .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
    panes.fill(cx, main, shown, &[&["one"], &["two"]]);
    let own = open_its_own_window(cx, app, main, other);
    panes.fill(cx, own, other, &[&["three"], &["four"]]);
    panes
}

/// Run `test` with these panes in the main window, and no other window.
fn in_the_main_window(
    groups: &[&[&'static str]],
    test: impl FnOnce(&mut TestAppContext, AnyWindowHandle, &Panes),
) {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let pid = app.update(cx, |app, _| add_project(app, main, "main window"));
        let mut panes = Panes {
            app,
            all: Vec::new(),
        };
        panes.fill(cx, main, pid, groups);
        test(cx, main, &panes);
    });
}

/// Run `test` with [`two_windows`], and hand it the project's own.
fn in_its_own_window(test: impl FnOnce(&mut TestAppContext, AnyWindowHandle, &Panes)) {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = two_windows(cx, &app, main);
        test(cx, panes.get("four").window, &panes);
    });
}

/// As a click on the empty part of the toolbar does.
fn click_beside_the_panes(cx: &mut TestAppContext, window: AnyWindowHandle, panes: &Panes) {
    cx.update_window(window, |_, window, cx| {
        panes
            .app
            .update(cx, |app, cx| app.deselect_pane(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

/// Pick pane `name`, as a click on its row in the sidebar does.
fn pick(cx: &mut TestAppContext, panes: &Panes, name: &str) {
    let on = panes.get(name);
    cx.update_window(on.window, |_, window, cx| {
        panes
            .app
            .update(cx, |app, cx| app.focus_instance(on.iid, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

/// Open a file near the pane `on`, and be in it.
fn open_a_file(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let (near, focus) = (ResourceOrigin::Pane(on.iid), OpenFocus::Focus);
            let path = Some(text_file(app, on.pid, "notes.txt"));
            app.open_editor_at(on.pid, path, near, focus, window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
}

/// Where `id` of the pane or tab `on` is drawn.
fn drawn(cx: &mut TestAppContext, id: &str, on: &OnTerminal) -> Bounds<Pixels> {
    drawn_in(cx, on.window, format!("{id}-{}", on.iid.simple()))
}

fn drawn_in(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) -> Bounds<Pixels> {
    let mut visual = VisualTestContext::from_window(window, cx);
    for _ in 0..8 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    let bounds = visual.debug_bounds(id.clone().leak());
    bounds.unwrap_or_else(|| panic!("{id} isn't drawn"))
}

fn press(cx: &mut TestAppContext, on: &OnTerminal, at: Point<Pixels>, button: MouseButton) {
    let mut visual = VisualTestContext::from_window(on.window, cx);
    visual.simulate_mouse_down(at, button, Modifiers::none());
    visual.simulate_mouse_up(at, button, Modifiers::none());
    cx.run_until_parked();
}

#[test]
fn closing_a_pane_leaves_the_keyboard_to_the_one_beside_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, CLOSE_PANE);
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: one, closed: two"
        );
    });
}

#[test]
fn closing_a_tab_leaves_the_keyboard_to_the_next_one_in_its_pane() {
    in_the_main_window(&[&["one"], &["two", "three"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, CLOSE_PANE);
        assert_eq!(
            panes.look(cx, main),
            "active: two, typed in: two, closed: three"
        );
    });
}

/// You close its panes when you discard a worktree.
#[test]
fn discarding_a_worktree_leaves_the_keyboard_to_the_pane_beside_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two");
        let wid = Uuid::new_v4();
        let app = panes.app.clone();
        app.update(cx, |app, cx| {
            let root = &app.workspace.project(two.pid).unwrap().root_path;
            let worktree = Worktree {
                id: wid,
                project_id: two.pid,
                name: "discarded".into(),
                path: root.join("discarded"),
                branch: "muxel/discarded-keyboard-test".into(),
                color: 0,
                detached: false,
                base: None,
            };
            app.workspace.add_worktree(worktree);
            app.workspace.instance_mut(two.iid).unwrap().worktree_id = Some(wid);
            let discard = ConfirmAction::DiscardWorktree(wid);
            app.request_confirm("Discard worktree?", "", "Discard", discard, cx);
        });
        cx.run_until_parked();
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.run_confirm(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: one, closed: two"
        );
    });
}

/// Look up a shortcut in the middle of an address, and type on.
#[test]
fn the_shortcut_list_leaves_half_an_address_alone() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two");
        let app = panes.app.clone();
        let page = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (near, focus) = (ResourceOrigin::Pane(two.iid), OpenFocus::Focus);
                    let url = "https://example.test/first".to_string();
                    let page = app
                        .open_browser_in_project(two.pid, url, near, None, focus, window, cx)
                        .unwrap();
                    app.browsers[&page].clone()
                })
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(main, |_, window, cx| {
            page.update(cx, |page, cx| page.focus_address_for_test(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let field = page.read_with(cx, |page, _| page.address_input_for_test());
        let address =
            |cx: &TestAppContext| field.read_with(cx, |field, _| field.value().to_string());
        cx.simulate_input(main, "exam");
        assert!(address(cx).ends_with("exam"), "{}", address(cx));
        let whole = format!("{}ple", address(cx));
        for open in [true, false] {
            cx.simulate_keystrokes(main, "ctrl-?");
            assert_eq!(app.read_with(cx, |app, _| app.show_keys), open);
        }
        cx.simulate_input(main, "ple");
        assert_eq!(address(cx), whole);
    });
}

/// Its program ended in the middle of a sentence. The rest of what is typed must
/// not land in the agent beside it.
#[test]
fn a_pane_that_goes_by_itself_leaves_its_typing_to_no_other_one() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let [one, two] = ["one", "two"].map(|name| panes.get(name));
        let before = one.session.input_rev();
        cx.simulate_input(main, "half a sen");
        let app = panes.app.clone();
        app.update(cx, |app, cx| app.close_instance(two.iid, cx));
        cx.run_until_parked();
        cx.simulate_input(main, "tence");
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(one.session.input_rev(), before);
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: two"
        );
        cx.simulate_keystrokes(main, DASHBOARD);
        assert!(app.read_with(cx, |app, _| app.main_panes_covered()));
    });
}

fn finish_workflow_pane(cx: &mut TestAppContext, main: AnyWindowHandle, panes: &Panes, iid: Uuid) {
    use crate::workflow_engine::Host as _;

    cx.update_window(main, |_, window, cx| {
        panes.app.update(cx, |app, cx| {
            app.with_workflow_engine(window, cx, |_, host, _| host.close_pane(iid))
                .unwrap();
        })
    })
    .unwrap();
    cx.run_until_parked();
}

#[test]
fn a_finished_workflow_popout_does_not_pass_typing_to_the_main_window() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let iid = panes.get("two").iid;
        let own = pop_out(cx, &panes.app, main, iid);
        cx.simulate_input(own, "half a sen");
        finish_workflow_pane(cx, main, panes, iid);
        to_front(cx, main);
        let session = &panes.get("one").session;
        let before = session.input_rev();
        cx.simulate_input(main, "tence");
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(session.input_rev(), before, "the main pane received input");
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: two"
        );
    });
}

#[test]
fn pressing_maximize_leaves_a_popped_out_terminal_the_keyboard() {
    use gpui_component::TITLE_BAR_HEIGHT;

    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let one = panes.get("one");
        let own = pop_out(cx, &panes.app, main, one.iid);
        let mut visual = VisualTestContext::from_window(own, cx);
        // The Windows controls are square, with Maximize next to Close.
        let maximize = visual.update(|window, _| {
            let side = TITLE_BAR_HEIGHT;
            point(window.viewport_size().width - side * 1.5, side / 2.)
        });
        visual.simulate_click(maximize, Modifiers::none());
        cx.run_until_parked();
        let before = one.session.input_rev();
        cx.simulate_input(own, "x");
        assert_ne!(
            one.session.input_rev(),
            before,
            "Maximize took the keyboard"
        );
    });
}

#[test]
fn another_popout_waits_until_you_return_after_a_workflow_closes_its_window() {
    in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
        let [other, yours] =
            ["one", "two"].map(|name| pop_out(cx, &panes.app, main, panes.get(name).iid));
        cx.simulate_input(yours, "half a sen");
        finish_workflow_pane(cx, main, panes, panes.get("two").iid);
        let session = &panes.get("one").session;
        let typed = |cx: &mut TestAppContext| {
            ["tab", "shift-tab", "enter"].map(|key| {
                let before = session.input_rev();
                cx.simulate_keystrokes(other, key);
                session.input_rev() != before
            })
        };
        to_front(cx, other);
        assert_eq!(typed(cx), [false; 3], "Tab, Shift+Tab, Enter on handoff");
        to_front(cx, main);
        to_front(cx, other);
        assert_eq!(typed(cx), [true; 3], "Tab, Shift+Tab, Enter on return");
    });
}

fn check_popout_field_after_workflow(editor: bool) {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let step = panes.get("two");
        let iid = cx
            .update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let (pid, near) = (step.pid, ResourceOrigin::Pane(step.iid));
                    let focus = OpenFocus::Focus;
                    if editor {
                        let path = Some(text_file(app, pid, "notes.txt"));
                        app.open_editor_at(pid, path, near, focus, window, cx)
                    } else {
                        let url = "https://example.test/first".to_string();
                        app.open_browser_in_project(pid, url, near, None, focus, window, cx)
                    }
                    .unwrap()
                })
            })
            .unwrap();
        cx.run_until_parked();
        let other = pop_out(cx, &panes.app, main, iid);
        let view = panes
            .app
            .read_with(cx, |app, _| app.popouts[&iid].view.clone());
        if let PaneView::Browser(page) = &view {
            cx.update_window(other, |_, window, cx| {
                page.update(cx, |page, cx| page.focus_address_for_test(window, cx))
            })
            .unwrap();
        } else {
            cx.simulate_keystrokes(other, "ctrl-f");
        }
        cx.run_until_parked();
        let in_field = |cx: &mut TestAppContext| {
            cx.update_window(other, |_, window, cx| match &view {
                PaneView::Browser(page) => page.read(cx).address_focused(window, cx),
                PaneView::Editor(file) => file.read(cx).find_bar_focused(window, cx),
                PaneView::Terminal(_) => unreachable!(),
            })
            .unwrap()
        };
        assert!(in_field(cx), "field did not open");
        let own = pop_out(cx, &panes.app, main, step.iid);
        cx.simulate_input(own, "half a sen");
        finish_workflow_pane(cx, main, panes, step.iid);
        to_front(cx, other);
        assert!(in_field(cx), "field lost the keyboard on handoff");
        to_front(cx, main);
        to_front(cx, other);
        assert!(in_field(cx), "field lost the keyboard on return");
        if let PaneView::Editor(file) = &view {
            cx.simulate_input(other, "needle");
            check_find(cx, file, "needle");
        }
    });
}

fn check_find(cx: &TestAppContext, file: &Entity<super::super::EditorView>, query: &str) {
    file.read_with(cx, |file, cx| {
        assert_eq!(file.text(cx), "notes\n");
        assert_eq!(file.input_for_test().read(cx).search_session().query, query);
    });
}

#[test]
fn closing_broadcast_returns_typing_to_find() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        open_a_file(cx, &panes.app, one);
        let file = panes.app.read_with(cx, |app, _| {
            app.editors[&app.active_instance.unwrap()].clone()
        });
        cx.simulate_keystrokes(main, "ctrl-f");
        cx.simulate_input(main, "nee");
        check_find(cx, &file, "nee");
        cx.simulate_keystrokes(main, "ctrl-shift-i");
        let close = drawn_in(cx, main, "broadcast-close".into()).center();
        press(cx, one, close, MouseButton::Left);
        assert!(!panes.app.read_with(cx, |app, _| app.broadcasting));
        cx.simulate_input(main, "dle");
        check_find(cx, &file, "needle");
    });
}

#[test]
fn closing_broadcast_after_switching_to_raw_types_in_the_file() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        let file = cx
            .update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let path = text_file(app, one.pid, "notes.md");
                    let near = ResourceOrigin::Pane(one.iid);
                    let iid = app
                        .open_editor_at(one.pid, Some(path), near, OpenFocus::Focus, window, cx)
                        .unwrap();
                    app.editors[&iid].clone()
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(file.read_with(cx, |file, _| file.show_rendered()));
        cx.simulate_keystrokes(main, "ctrl-shift-i");
        let raw = drawn_in(cx, main, "toggle-rendered".into()).center();
        press(cx, one, raw, MouseButton::Left);
        assert!(!file.read_with(cx, |file, _| file.show_rendered()));
        let close = drawn_in(cx, main, "broadcast-close".into()).center();
        press(cx, one, close, MouseButton::Left);
        cx.simulate_input(main, "typed");
        assert_eq!(file.read_with(cx, |file, cx| file.text(cx)), "typednotes\n");
    });
}

#[test]
fn closing_the_palette_returns_typing_to_a_file_that_became_readable() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        let (path, file) = cx
            .update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let path = text_file(app, one.pid, "notes.txt");
                    std::fs::write(&path, [0xff]).unwrap();
                    let near = ResourceOrigin::Pane(one.iid);
                    let iid = app
                        .open_editor_at(
                            one.pid,
                            Some(path.clone()),
                            near,
                            OpenFocus::Focus,
                            window,
                            cx,
                        )
                        .unwrap();
                    (path, app.editors[&iid].clone())
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(file.read_with(cx, |file, _| file.unreadable().is_some()));
        cx.update_window(main, |_, window, cx| {
            panes
                .app
                .update(cx, |app, cx| app.open_search_palette(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        std::fs::write(path, "notes\n").unwrap();
        cx.update_window(main, |_, window, cx| {
            file.update(cx, |file, cx| file.reload_if_clean(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "escape");
        cx.simulate_input(main, "typed");
        assert_eq!(file.read_with(cx, |file, cx| file.text(cx)), "typednotes\n");
    });
}

#[test]
fn clicking_the_padding_of_a_text_field_accepts_typing() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        cx.simulate_keystrokes(main, "ctrl-shift-i");
        click_beside_the_panes(cx, main, panes);
        let field = drawn_in(cx, main, "broadcast-field".into());
        press(
            cx,
            one,
            point(field.left() + px(3.), field.center().y),
            MouseButton::Left,
        );
        cx.simulate_input(main, "draft");
        let typed = panes.app.read_with(cx, |app, cx| {
            app.broadcast_input.read(cx).value().to_string()
        });
        assert_eq!(typed, "draft");
    });
}

#[test]
fn a_press_at_the_edge_of_the_editor_frame_keeps_typing_in_the_file() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        open_a_file(cx, &panes.app, one);
        click_beside_the_panes(cx, main, panes);
        let frame = drawn_in(cx, main, "editor-frame".into());
        let edge = point(frame.left() + px(1.), frame.center().y);
        press(cx, one, edge, MouseButton::Left);
        cx.simulate_input(main, "typed");
        panes.app.read_with(cx, |app, cx| {
            let file = &app.editors[&app.active_instance.unwrap()];
            assert!(file.read(cx).text(cx).contains("typed"));
        });
    });
}

#[test]
fn a_popped_out_address_bar_keeps_the_keyboard_when_a_workflow_closes() {
    check_popout_field_after_workflow(false);
}

#[test]
fn a_popped_out_find_bar_keeps_the_keyboard_when_a_workflow_closes() {
    check_popout_field_after_workflow(true);
}

#[test]
fn two_popouts_can_wait_for_the_keyboard_independently() {
    in_the_main_window(
        &[
            &["one"],
            &["two"],
            &["first step"],
            &["second step"],
            &["main"],
        ],
        |cx, main, panes| {
            let [one, two, first, second] = ["one", "two", "first step", "second step"]
                .map(|name| pop_out(cx, &panes.app, main, panes.get(name).iid));
            let typed = |cx: &mut TestAppContext, window, name| {
                let session = &panes.get(name).session;
                let before = session.input_rev();
                cx.simulate_keystrokes(window, "enter");
                session.input_rev() != before
            };
            to_front(cx, first);
            finish_workflow_pane(cx, main, panes, panes.get("first step").iid);
            to_front(cx, one);
            assert!(!typed(cx, one, "one"));
            to_front(cx, second);
            finish_workflow_pane(cx, main, panes, panes.get("second step").iid);
            to_front(cx, two);
            assert!(!typed(cx, two, "two"), "second pop-out took Enter");
            assert_ne!(focused(cx, one), Some(panes.get("one").keyboard.clone()));
            to_front(cx, one);
            assert!(typed(cx, one, "one"));
            assert_ne!(focused(cx, two), Some(panes.get("two").keyboard.clone()));
            to_front(cx, two);
            assert!(typed(cx, two, "two"));
        },
    );
}

#[test]
fn undo_close_works_while_a_popout_waits_for_the_keyboard() {
    in_the_main_window(
        &[&["main"], &["other"], &["step"], &["mine"]],
        |cx, main, panes| {
            cx.simulate_keystrokes(main, CLOSE_PANE);
            assert_eq!(panes.closed(cx), "closed: mine");
            let other = pop_out(cx, &panes.app, main, panes.get("other").iid);
            let step = panes.get("step").iid;
            pop_out(cx, &panes.app, main, step);
            finish_workflow_pane(cx, main, panes, step);
            to_front(cx, other);
            cx.simulate_keystrokes(other, "ctrl-alt-z");
            assert_eq!(panes.closed(cx), "closed: step");
            assert_eq!(focused(cx, main), Some(panes.get("mine").keyboard.clone()));
        },
    );
}

/// A project window is already open behind the workflow. Only a close in
/// front of it should interrupt input, and only when it brings us forward.
fn enter_in_project_after_close(background: bool, delay: Duration) -> bool {
    let mut typed = false;
    in_its_own_window(|cx, project, panes| {
        let step = panes.get("two");
        let own = pop_out(cx, &panes.app, step.window, step.iid);
        cx.simulate_input(own, "half a sen");
        if background {
            to_front(cx, step.window);
        }
        finish_workflow_pane(cx, step.window, panes, step.iid);
        if !delay.is_zero() {
            cx.executor().advance_clock(delay);
            cx.run_until_parked();
        }
        to_front(cx, project);
        let session = &panes.get("four").session;
        let before = session.input_rev();
        cx.simulate_keystrokes(project, "enter");
        typed = session.input_rev() != before;
    });
    typed
}

#[test]
fn only_the_front_workflow_popout_can_cut_off_a_project_windows_typing() {
    let typed =
        [false, true].map(|background| enter_in_project_after_close(background, Duration::ZERO));
    assert_eq!(typed, [false, true]);
}

#[test]
fn a_workflow_popout_handoff_expires_if_no_window_came_forward() {
    let typed =
        [500, 2000].map(|ms| enter_in_project_after_close(false, Duration::from_millis(ms)));
    assert_eq!(typed, [false, true]);
}

#[test]
fn a_popped_out_editor_saves_but_takes_no_typing_when_a_workflow_closes() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let step = panes.get("two");
        let (file, iid) = cx
            .update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let file = text_file(app, step.pid, "edited.txt");
                    let origin = ResourceOrigin::Pane(step.iid);
                    let iid = app.open_editor_at(
                        step.pid,
                        Some(file.clone()),
                        origin,
                        OpenFocus::Focus,
                        window,
                        cx,
                    );
                    (file, iid.unwrap())
                })
            })
            .unwrap();
        cx.run_until_parked();
        let editor = pop_out(cx, &panes.app, main, iid);
        cx.simulate_input(editor, "save this ");
        let own = pop_out(cx, &panes.app, main, step.iid);
        cx.simulate_input(own, "half a sen");
        finish_workflow_pane(cx, main, panes, step.iid);
        to_front(cx, editor);
        cx.simulate_input(editor, "tence");
        cx.simulate_keystrokes(editor, "ctrl-s");
        cx.run_until_parked();
        let saved = std::fs::read_to_string(file).unwrap();
        assert!(saved.contains("save this "), "{saved}");
        assert!(!saved.contains("tence"), "{saved}");
    });
}

#[test]
fn a_finished_loop_popout_keeps_enter_out_of_the_main_window() {
    use super::super::{LoopLaunch, LoopRun, MAX_LOOP_RUNTIME, PostRunAction};
    use muxel_terminal::{CommandSpec, LaunchBinding, TerminalLaunch, TerminalView};

    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let iid = panes.get("two").iid;
        // A loop owns its launch only if the first submission had a known recipient.
        cx.update_window(main, |_, window, cx| {
            panes.app.update(cx, |app, cx| {
                let args = super::WAIT.map(String::from).into();
                let spec = CommandSpec::program("cmd.exe", args);
                let spec = spec.with_binding(LaunchBinding::Known(None));
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
                let session = view.read(cx).session();
                session.mark_prompt_submitted();
                let owned = LoopLaunch::Installed(session.id);
                let mut run = LoopRun::new(Uuid::new_v4(), owned, PostRunAction::Exit);
                run.started -= MAX_LOOP_RUNTIME;
                app.running_loops.insert(iid, run);
                app.terminals.insert(iid, view);
            })
        })
        .unwrap();
        pop_out(cx, &panes.app, main, iid);
        panes
            .app
            .update(cx, |app, cx| app.process_running_loops(cx));
        cx.run_until_parked();
        assert_eq!(panes.closed(cx), "closed: two");
        to_front(cx, main);
        let session = &panes.get("one").session;
        let before = session.input_rev();
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(session.input_rev(), before);
    });
}

#[test]
fn a_workflow_discarding_its_unchanged_worktree_keeps_enter_out_of_the_main_window() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("notes.txt", "notes")], "initial");
        let path = repo.path().join("clean");
        let branch = "muxel/clean";
        repo.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            path.to_str().unwrap(),
        ]);
        let step = panes.get("two");
        let wid = Uuid::new_v4();
        panes.app.update(cx, |app, _| {
            let project = app.workspace.project_mut(step.pid).unwrap();
            project.root_path = repo.path().to_path_buf();
            app.workspace.add_worktree(Worktree {
                id: wid,
                project_id: step.pid,
                name: "clean".into(),
                path,
                branch: branch.into(),
                color: 0,
                detached: false,
                base: Some("main".into()),
            });
            app.workspace.instance_mut(step.iid).unwrap().worktree_id = Some(wid);
        });
        let own = pop_out(cx, &panes.app, main, step.iid);
        cx.simulate_input(own, "half a sen");
        // Removal waits for the check of the other terminal's folder.
        panes.app.update(cx, |app, cx| {
            app.discard_run_worktree(wid, cx);
        });
        cx.run_until_parked();
        assert!(
            panes
                .app
                .read_with(cx, |app, _| app.workspace.worktree(wid).is_none())
        );
        assert_eq!(panes.closed(cx), "closed: two");
        to_front(cx, main);
        let session = &panes.get("one").session;
        let before = session.input_rev();
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(session.input_rev(), before);
    });
}

#[test]
fn a_pane_that_goes_by_itself_in_a_projects_own_window_leaves_its_shortcuts_there() {
    in_its_own_window(|cx, own, panes| {
        let (app, four) = (panes.app.clone(), panes.get("four").iid);
        app.update(cx, |app, cx| app.close_instance(four, cx));
        cx.run_until_parked();
        let once = panes.look(cx, own);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(
            [once, panes.closed(cx)],
            [
                "active: three, typed in: none, closed: four",
                "closed: three four"
            ]
        );
    });
}

/// You go on in the box you were in, not in the text or the page beside it.
#[test]
fn a_box_in_a_pane_is_typed_in_again_after_the_dashboard() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two");
        let app = panes.app.clone();
        let (page, file) = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (pid, near) = (two.pid, ResourceOrigin::Pane(two.iid));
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
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| app.focus_instance(iid, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            let of_the_pane = focused(cx, main);
            if iid == file {
                cx.simulate_keystrokes(main, "ctrl-f");
            } else {
                let view = app.read_with(cx, |app, _| app.browsers[&page].clone());
                cx.update_window(main, |_, window, cx| {
                    view.update(cx, |view, cx| view.focus_address_for_test(window, cx))
                })
                .unwrap();
            }
            cx.run_until_parked();
            let bar = focused(cx, main);
            assert_ne!(bar, of_the_pane, "no bar was opened");
            for covered in [true, false] {
                cx.simulate_keystrokes(main, DASHBOARD);
                assert_eq!(
                    app.read_with(cx, |app, _| app.main_panes_covered()),
                    covered
                );
                assert_eq!(focused(cx, main) == bar, !covered);
            }
        }
    });
}

/// The message for a commit, in the Changes panel beside the panes.
fn a_commit_message(app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>) {
    app.show_git_diff = true;
    let field = app.git_diff_commit_input.read(cx).focus_handle(cx);
    window.focus(&field, cx);
    cx.notify();
}

fn hide_or_show_behind_the_selector(app: &mut MuxelApp, cx: &mut Context<MuxelApp>) {
    if app.show_workspace_selector {
        app.leave_workspace_selector(cx);
    } else {
        app.open_workspace_selector(cx);
    }
}

/// Switch workspace and the Dashboard only hide it. You come back, and write on.
#[test]
fn a_text_field_that_was_hidden_is_typed_in_again() {
    type Open = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);
    type Field = fn(&MuxelApp) -> &Entity<InputState>;
    type Toggle = fn(&mut MuxelApp, &mut Context<MuxelApp>);
    let behind: [(Open, Field, Toggle); 3] = [
        (
            MuxelApp::open_term_search,
            |app| &app.term_search_input,
            hide_or_show_behind_the_selector,
        ),
        (
            MuxelApp::toggle_broadcast,
            |app| &app.broadcast_input,
            hide_or_show_behind_the_selector,
        ),
        (
            a_commit_message,
            |app| &app.git_diff_commit_input,
            MuxelApp::toggle_dashboard,
        ),
    ];
    let written = behind.map(|(open, field, toggle)| {
        let mut written = String::new();
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let app = panes.app.clone();
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| open(app, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            cx.simulate_input(main, "half");
            for _ in ["hide", "show"] {
                app.update(cx, toggle);
                cx.run_until_parked();
            }
            cx.simulate_input(main, " of it");
            written = app.read_with(cx, |app, cx| field(app).read(cx).value().to_string());
        });
        written
    });
    assert_eq!(written, ["half of it"; 3]);
}

/// Quit closes the workspace selector and asks over the workspace. What you type then is for
/// nobody. After Cancel you go on in the field, unless you were in another one in between.
#[test]
fn a_text_field_that_was_hidden_isnt_typed_in_behind_a_question() {
    for name_it in [false, true] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let app = panes.app.clone();
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.current_workspace = Some(Uuid::new_v4());
                    app.toggle_broadcast(window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
            cx.simulate_input(main, "half");
            app.update(cx, |app, cx| app.open_workspace_selector(cx));
            cx.run_until_parked();
            if name_it {
                let name = app.read_with(cx, |app, cx| {
                    app.workspace_name_input.read(cx).focus_handle(cx)
                });
                cx.update_window(main, |_, window, cx| window.focus(&name, cx))
                    .unwrap();
                cx.run_until_parked();
            }
            app.update(cx, |app, cx| app.quit_or_ask(cx));
            cx.run_until_parked();
            assert!(app.read_with(cx, |app, _| app.main_draws_quit()
                && !app.show_workspace_selector));
            let sent = || ["one", "two"].map(|name| panes.get(name).session.input_rev());
            let before = sent();
            cx.simulate_keystrokes(main, "enter");
            assert_eq!(sent(), before, "every agent got half a message");
            app.update(cx, |app, cx| {
                app.cancel_quit_dialog();
                cx.notify();
            });
            cx.run_until_parked();
            cx.simulate_input(main, " of it");
            let written = app.read_with(cx, |app, cx| {
                app.broadcast_input.read(cx).value().to_string()
            });
            assert_eq!(written, if name_it { "half" } else { "half of it" });
        });
    }
}

#[test]
fn escape_repeating_after_cancel_does_not_interrupt_the_agent() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        panes.app.update(cx, |app, cx| {
            let action = ConfirmAction::DeleteProject(one.pid);
            app.request_confirm("Remove?", "", "Remove", action, cx);
        });
        cx.run_until_parked();
        let before = one.session.input_rev();
        let mut visual = VisualTestContext::from_window(main, cx);
        let escape = |is_held| KeyDownEvent {
            keystroke: Keystroke::parse("escape").unwrap(),
            is_held,
            prefer_character_input: false,
        };
        visual.simulate_event(escape(false));
        assert!(panes.app.read_with(&visual, |app, _| app.confirm.is_none()));
        assert_eq!(one.session.input_rev(), before);
        visual.simulate_event(escape(true));
        assert_eq!(one.session.input_rev(), before, "repeat reached the agent");
    });
}

#[test]
fn an_enter_held_over_a_question_does_not_submit_a_draft_after_cancel() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let one = panes.get("one");
        press_enter(cx, main);
        cx.simulate_input(main, "draft");
        let before = one.session.input_rev();
        panes.app.update(cx, |app, cx| {
            let action = ConfirmAction::DeleteProject(one.pid);
            app.request_confirm("Remove?", "", "Remove", action, cx);
        });
        cx.run_until_parked();
        let enter = |is_held| KeyDownEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
            is_held,
            prefer_character_input: false,
        };
        VisualTestContext::from_window(main, cx).simulate_event(enter(false));
        assert!(panes.app.read_with(cx, |app, _| app.confirm.is_some()));
        panes.app.update(cx, |app, cx| app.cancel_confirm(cx));
        cx.run_until_parked();
        assert_eq!(one.session.input_rev(), before);
        let mut visual = VisualTestContext::from_window(main, cx);
        visual.simulate_event(enter(true));
        assert_eq!(
            one.session.input_rev(),
            before,
            "held Enter reached the draft"
        );
        visual.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        });
        // A new press in the terminal still repeats there.
        for is_held in [false, true] {
            let before = one.session.input_rev();
            visual.simulate_event(enter(is_held));
            assert_ne!(one.session.input_rev(), before);
        }
    });
}

/// Hold Escape in the terminal, release it, then hold it again to dismiss
/// a question. Nothing else is typed between the two holds.
fn two_escape_holds(
    cx: &mut TestAppContext,
    panes: &Panes,
    terminal: &OnTerminal,
    release_in: AnyWindowHandle,
) {
    let main = terminal.window;
    to_front(cx, main);
    let escape = |is_held| KeyDownEvent {
        keystroke: Keystroke::parse("escape").unwrap(),
        is_held,
        prefer_character_input: false,
    };
    for is_held in [false, true] {
        let before = terminal.session.input_rev();
        VisualTestContext::from_window(main, cx).simulate_event(escape(is_held));
        assert_ne!(terminal.session.input_rev(), before);
    }
    if release_in != main {
        to_front(cx, release_in);
    }
    VisualTestContext::from_window(release_in, cx).simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("escape").unwrap(),
    });
    if release_in != main {
        to_front(cx, main);
    }
    let before = terminal.session.input_rev();
    panes.app.update(cx, |app, cx| {
        let action = ConfirmAction::DeleteProject(terminal.pid);
        app.request_confirm("Remove?", "", "Remove", action, cx);
    });
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(main, cx);
    visual.simulate_event(escape(false));
    assert!(panes.app.read_with(&visual, |app, _| app.confirm.is_none()));
    assert_eq!(terminal.session.input_rev(), before);
    visual.simulate_event(escape(true));
    assert_eq!(
        terminal.session.input_rev(),
        before,
        "the second hold leaked"
    );
}

#[test]
fn a_released_escape_does_not_allow_the_next_hold_through_a_question() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        two_escape_holds(cx, panes, panes.get("one"), main);
    });
}

#[test]
fn releasing_escape_in_another_window_ends_the_terminals_hold() {
    in_its_own_window(|cx, project, panes| {
        two_escape_holds(cx, panes, panes.get("two"), project);
    });
}

/// Enter on the button that has the keyboard. That's pressed once the key goes up.
fn press_enter(cx: &mut TestAppContext, window: AnyWindowHandle) {
    press_key(cx, window, "enter");
}

fn press_key(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    let mut visual = VisualTestContext::from_window(window, cx);
    let keystroke = Keystroke::parse_with_os(key, cx.read(|cx| cx.platform_info().os)).unwrap();
    visual.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(KeyUpEvent { keystroke });
}

/// Everything `key`, Tab or Shift+Tab, goes to until it comes round again.
fn stops(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) -> Vec<FocusHandle> {
    let mut stops = Vec::new();
    loop {
        cx.simulate_keystrokes(window, key);
        let stop = focused(cx, window).unwrap();
        if stops.contains(&stop) {
            return stops;
        }
        stops.push(stop);
    }
}

/// The toolbar's button that is off while `file` is the active one: Restart agent. Tab goes
/// there while `agent` is.
fn restart_button(
    cx: &mut TestAppContext,
    main: AnyWindowHandle,
    panes: &Panes,
    file: Uuid,
    agent: Uuid,
) -> gpui::WeakFocusHandle {
    let app = &panes.app;
    let pick = |cx: &mut TestAppContext, iid: Uuid| {
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.focus_instance(iid, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        click_beside_the_panes(cx, main, panes);
    };
    pick(cx, agent);
    let buttons = stops(cx, main, "tab");
    pick(cx, file);
    let root = app.read_with(cx, |app, _| app.focus_handle.clone());
    let off = cx.update_window(main, |_, window, _| {
        buttons.iter().position(|stop| !root.contains(stop, window))
    });
    let index = off.unwrap().expect("every button works on a file");
    // Restart has a fresh focus handle when it comes back. The test mustn't
    // keep it alive when the button goes away again.
    pick(cx, agent);
    stops(cx, main, "tab")[index].downgrade()
}

/// You go to Restart agent with Tab, and then close that agent with the mouse. A file comes
/// next, which can't be restarted, and then another agent. Your Enter doesn't restart that one.
#[test]
fn a_button_that_was_off_for_a_while_isnt_pressed_by_the_next_enter() {
    for closed in [false, true] {
        in_the_main_window(&[&["one", "two"]], |cx, main, panes| {
            let (app, one, two) = (panes.app.clone(), panes.get("one"), panes.get("two"));
            open_a_file(cx, &app, two);
            let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
            let file = active(cx).unwrap();
            app.update(cx, |app, _| {
                let layout = &mut app.workspace.project_mut(two.pid).unwrap().layout;
                *layout = Some(PaneNode::leaf(two.iid));
                assert!(add_tab(layout, two.iid, file) && add_tab(layout, two.iid, one.iid));
            });
            let button = restart_button(cx, main, panes, file, two.iid);
            cx.update_window(main, |_, window, cx| {
                window.focus(&button.upgrade().unwrap(), cx)
            })
            .unwrap();
            cx.run_until_parked();
            let on_restart = |cx: &mut TestAppContext| {
                button
                    .upgrade()
                    .is_some_and(|b| focused(cx, main) == Some(b))
            };
            assert!(on_restart(cx));
            if closed {
                for next in [file, one.iid] {
                    let close = drawn_in(cx, main, "toolbar-close".into()).center();
                    press(cx, two, close, MouseButton::Left);
                    assert_eq!(active(cx), Some(next));
                }
            }
            assert_eq!(on_restart(cx), !closed);
            press_enter(cx, main);
            let still_runs = |on: &OnTerminal| {
                app.read_with(cx, |app, cx| {
                    let view = app.terminals.get(&on.iid);
                    view.is_some_and(|view| Arc::ptr_eq(view.read(cx).session(), &on.session))
                })
            };
            if closed {
                assert!(still_runs(one), "the other agent was restarted");
            } else {
                assert!(!still_runs(two), "that wasn't Restart agent");
            }
        });
    }
}

/// You had clicked the toolbar before, so you weren't typing.
#[test]
fn the_pane_is_typed_in_after_the_workspace_selector_and_the_palette() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        click_beside_the_panes(cx, main, panes);
        for _ in ["hide", "show"] {
            panes.app.update(cx, hide_or_show_behind_the_selector);
            cx.run_until_parked();
        }
        open_and_close_a_box(cx, main, panes);
        assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
    });
}

pub(super) fn open_run_task(app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>) {
    app.runners = vec![Runner {
        id: Uuid::new_v4(),
        name: "Review".into(),
        prompt: "Review {{input}}".into(),
        preset_id: None,
        auto_mode_presses: 0,
        placement: muxel_core::RunnerPlacement::default(),
        require_input: false,
    }];
    app.open_run_dialog(0, window, cx);
    assert!(app.show_run_dialog);
}

/// The buttons of the window are still drawn behind it. The next Enter would press one that
/// you don't see.
#[test]
fn tab_in_an_open_dialog_reaches_none_of_the_buttons_behind_it() {
    type Open = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);
    let new_branch: Open = |app, window, cx| {
        let pid = app.workspace.active_project.unwrap();
        app.open_git_modal(pid, GitModalKind::NewBranch, window, cx);
    };
    let auto_message: Open = |app, window, cx| {
        let iid = app.active_instance.unwrap();
        app.open_auto_message_popup(iid, window, cx);
    };
    let reached = |cx: &mut TestAppContext, panes: &Panes, on: &str, open: Open| {
        let window = panes.get(on).window;
        click_beside_the_panes(cx, window, panes);
        let behind = stops(cx, window, "tab");
        pick(cx, panes, on);
        cx.update_window(window, |_, window, cx| {
            panes.app.update(cx, |app, cx| open(app, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let field = focused(cx, window).unwrap();
        ["tab", "shift-tab"].map(|key| {
            let inside = stops(cx, window, key);
            let covered = inside.iter().filter(|stop| behind.contains(stop)).count();
            (covered, inside.contains(&field), inside.len() > 1)
        })
    };
    for (name, open, has_buttons) in [
        ("palette", MuxelApp::open_search_palette as Open, false),
        ("find", MuxelApp::open_find_panel, false),
        ("run task", open_run_task, true),
        ("new branch", new_branch, true),
        ("auto message", auto_message, true),
    ] {
        in_the_main_window(&[&["one"], &["two"]], |cx, _, panes| {
            let expected = [(0, true, has_buttons); 2];
            assert_eq!(reached(cx, panes, "two", open), expected, "{name}");
        });
    }
    in_its_own_window(|cx, _, panes| {
        let expected = [(0, true, true); 2];
        assert_eq!(reached(cx, panes, "four", auto_message), expected);
    });
}

/// Show Settings in the main window, on the page `section`, with the keyboard in its search.
fn open_docked_settings(
    cx: &mut TestAppContext,
    main: AnyWindowHandle,
    app: &Entity<MuxelApp>,
    section: SettingsSection,
) {
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.settings.settings_floating = false;
            app.settings_ui.section = section;
            app.toggle_settings(window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    go_to(cx, main, app, |app| &app.settings_ui.search);
}

fn show_the_list_of_shortcuts(cx: &mut TestAppContext, app: &Entity<MuxelApp>) {
    app.update(cx, |app, cx| {
        app.show_keys = true;
        cx.notify();
    });
    cx.run_until_parked();
}

/// Go to a text field that is drawn in `window`.
fn go_to<M: gpui_component::input::InputModeKind>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    app: &Entity<MuxelApp>,
    field: fn(&MuxelApp) -> &Entity<gpui_base::input::InputBaseState<M>>,
) {
    let field = app.read_with(cx, |app, cx| field(app).read(cx).focus_handle(cx));
    cx.update_window(window, |_, window, cx| window.focus(&field, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(focused(cx, window), Some(field));
}

#[test]
fn enter_after_revert_does_not_undo_a_new_settings_change() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let app = &panes.app;
        open_docked_settings(cx, main, app, SettingsSection::Editor);
        let wraps = |cx: &TestAppContext| app.read_with(cx, |app, _| app.settings.editor_soft_wrap);
        let before = wraps(cx);
        let usual = stops(cx, main, "tab");
        let toggle = |cx: &mut TestAppContext| {
            // Revert also restores the font size, so the switch can move.
            let switch = drawn_in(cx, main, "ed-wrap".into()).center();
            press(cx, panes.get("one"), switch, MouseButton::Left);
        };
        toggle(cx);
        assert_ne!(wraps(cx), before);
        // Revert changes is the only new stop.
        steps_into(|| {
            cx.simulate_keystrokes(main, "tab");
            let at = focused(cx, main).unwrap();
            let new = !usual.contains(&at);
            (at, new)
        })
        .expect("Tab did not reach Revert changes");
        press_enter(cx, main);
        assert_eq!(wraps(cx), before);
        toggle(cx);
        assert_ne!(wraps(cx), before);
        press_enter(cx, main);
        assert_ne!(wraps(cx), before, "Enter reverted the new change");
    });
}

#[test]
fn ctrl_enter_adds_a_line_to_a_snippet() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let app = &panes.app;
        open_docked_settings(cx, main, app, SettingsSection::Snippets);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_snippet_editor(app.snippets[0].id, window, cx);
                app.settings_ui
                    .sn_text
                    .update(cx, |s, cx| s.set_value("", window, cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        go_to(cx, main, app, |app| &app.settings_ui.sn_text);
        cx.simulate_input(main, "one");
        cx.simulate_keystrokes(main, "ctrl-enter");
        cx.simulate_input(main, "two");
        let text = app.read_with(cx, |app, cx| app.settings_ui.sn_text.read(cx).value());
        assert_eq!(text, "one\ntwo");
    });
}

/// The reminder leaves the keyboard on Commit & close. Discard is underneath as well, and
/// deletes the work.
#[test]
fn tab_and_enter_snooze_a_reminder_that_opened_over_a_worktrees_question() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, pid) = (panes.app.clone(), panes.get("two").pid);
        // The file keeps the time to the minute.
        let due = chrono::Local::now().timestamp() / 60 * 60;
        let saved = app.update(cx, |app, cx| {
            let root = app.workspace.project(pid).unwrap().root_path.clone();
            let place = app.repo_loc(pid).unwrap();
            let saved = edit_reminders(&place, &LocalZone, |list| {
                list.push(Reminder::new(due, "Stand up", None));
            })
            .unwrap();
            app.pending_worktree_dispose.push_back(WorktreeDispose {
                project_id: pid,
                close_after: Vec::new(),
                close_rest: Vec::new(),
                wid: Uuid::new_v4(),
                name: "kept".into(),
                color: 0,
                path: root.join("kept"),
                root,
                branch: "muxel/kept-keyboard-test".into(),
                changed: 1,
                unmerged: 0,
                base_label: "main".into(),
            });
            cx.notify();
            saved
        });
        cx.run_until_parked();
        go_to(cx, main, &app, |app| &app.dispose_commit_input);
        // Past Keep and Discard.
        cx.simulate_keystrokes(main, "tab tab tab");
        app.update(cx, |app, cx| {
            app.reminders.ringing.push(Ringing {
                pid,
                id: saved[0].id(),
                due,
                message: "Stand up".into(),
                agent: None,
            });
            app.open_reminder_popup(cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "tab tab tab");
        press_enter(cx, main);
        cx.run_until_parked();
        app.read_with(cx, |app, _| {
            assert_eq!(app.pending_worktree_dispose.len(), 1);
            assert!(app.reminders.ringing.is_empty());
            // It comes back later. Dismissed, it would be off the list.
            let list = &app.reminders.lists[&pid].entries;
            let later: Vec<_> = list.iter().map(|r| r.due > Some(due)).collect();
            assert_eq!(later, [true]);
        });
    });
}

/// Pressed with Enter, Switch on… keeps the keyboard, and the question covers it.
#[test]
fn tab_goes_into_a_question_that_opened_over_the_settings() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let app = panes.app.clone();
        let shown = LoopContent {
            prompt: "Review".into(),
            preset: None,
            auto_mode_presses: 0,
            schedule: LoopSchedule::default(),
            post_run: PostRunAction::Leave,
        };
        let library = app.update(cx, |app, _| {
            let hub = &mut app.library_hub;
            let id = hub.add("file:///a", "", "team").unwrap();
            let kind = JobKind::Update;
            hub.begin(id, kind, 1).unwrap();
            let read = ParsedLibrary {
                loops: vec![LibLoop {
                    name: "Review".into(),
                    content: shown.clone(),
                }],
                ..ParsedLibrary::default()
            };
            let done = JobOutcome {
                id,
                kind,
                git: Ok(()),
                read: Ok(read),
            };
            hub.finish(done, 1);
            id
        });
        open_docked_settings(cx, main, &app, SettingsSection::Loops);
        let covered = stops(cx, main, "tab");
        app.update(cx, |app, cx| {
            app.library_dialog = Some(LibraryDialog::LoopSwitchOn {
                key: LibItemKey {
                    library,
                    kind: LibKind::Loop,
                    name: "Review".into(),
                },
                shown,
                project: Some(panes.get("two").pid),
                agent: Some(app.presets[0].id),
            });
            cx.notify();
        });
        cx.run_until_parked();
        // Cancel and Turn on.
        for key in ["shift-tab", "tab"] {
            let inside = stops(cx, main, key);
            assert_eq!(inside.len(), 2, "{key}");
            assert!(!inside.iter().any(|stop| covered.contains(stop)), "{key}");
        }
        press_enter(cx, main);
        cx.run_until_parked();
        app.read_with(cx, |app, _| {
            assert!(app.show_settings && app.library_dialog.is_none());
            let on = &app.library_hub.shared_loops;
            assert!(on.is_empty(), "Turn on was pressed");
        });
    });
}

/// The list of shortcuts is drawn over a dialog and has nothing to go to. Shift+Tab goes on to
/// the toolbar then, and the next Enter presses nothing of what the list covers.
#[test]
fn shift_tab_in_the_list_of_shortcuts_reaches_nothing_in_the_dialog_under_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let app = panes.app.clone();
        open_docked_settings(cx, main, &app, SettingsSection::Snippets);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_snippet_editor(app.snippets[0].id, window, cx);
                let text = app.settings_ui.sn_text.clone();
                text.update(cx, |text, cx| text.set_value("not saved yet", window, cx));
            })
        })
        .unwrap();
        show_the_list_of_shortcuts(cx, &app);
        // Discard changes is the last but one of the Settings.
        cx.simulate_keystrokes(main, "shift-tab shift-tab");
        press_enter(cx, main);
        cx.run_until_parked();
        let text = app.read_with(cx, |app, cx| app.settings_ui.sn_text.read(cx).value());
        assert_eq!(text, "not saved yet");
    });
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, two) = (panes.app.clone(), panes.get("two"));
        cx.simulate_keystrokes(main, PALETTE);
        cx.simulate_input(main, "restart agent");
        show_the_list_of_shortcuts(cx, &app);
        cx.simulate_keystrokes(main, "shift-tab");
        press_enter(cx, main);
        cx.run_until_parked();
        let still_runs = app.read_with(cx, |app, cx| {
            app.terminal_view(two.iid)
                .is_some_and(|view| Arc::ptr_eq(view.read(cx).session(), &two.session))
        });
        assert!(still_runs, "the agent was restarted");
    });
}

/// The stops of a window in the order of the key, each by its number, and 0 is in the dialog in
/// front. One that is drawn twice is gone on from as gpui does: from the place that Shift+Tab gets
/// to first, whichever it came to.
#[test]
fn the_look_for_the_dialog_in_front_comes_to_an_end() {
    let rows: [(&str, &[u32], u32, Option<usize>); 6] = [
        ("next to it", &[7, 0, 1, 2], 7, Some(1)),
        ("behind what it covers", &[7, 1, 2, 0], 7, Some(3)),
        ("back to the only one there", &[0, 1, 2], 0, Some(3)),
        ("nothing there", &[1, 2, 3], 1, None),
        ("nothing at all to go to", &[1], 1, None),
        (
            "two draw 5, and never back at 0",
            &[0, 9, 5, 4, 3, 5, 2],
            0,
            None,
        ),
    ];
    for (name, order, from, expected) in rows {
        let (mut at, mut taken) = (from, 0);
        let steps = steps_into(|| {
            taken += 1;
            assert!(taken <= order.len() + 1, "{name}: it goes round");
            let place = order.iter().position(|stop| *stop == at).unwrap();
            at = order[(place + 1) % order.len()];
            (at, at == 0)
        });
        assert_eq!(steps, expected, "{name}");
    }
}

/// The Workflows view and the Settings over it both show the workflow you edit, in the same
/// text fields. gpui goes on from the last place a field is drawn in, so Tab can go round without
/// coming back to where it was.
#[test]
fn tab_comes_to_an_end_when_two_places_show_the_same_text_field() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let app = panes.app.clone();
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                let workflow = Workflow::new("Nightly", panes.get("two").pid);
                let id = workflow.id;
                app.workflows = vec![workflow];
                app.edit_workflow_in_view(id, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        open_docked_settings(cx, main, &app, SettingsSection::Workflows);
        app.read_with(cx, |app, _| {
            assert!(
                app.workflows_editing().is_some(),
                "the view shows its cards"
            );
        });

        // Nothing to go to in the list. gpui's own next stop is right behind the search.
        let search = focused(cx, main);
        let next = cx.update_window(main, |_, window, cx| {
            window.focus_next(cx);
            window.focused(cx)
        });
        go_to(cx, main, &app, |app| &app.settings_ui.search);
        show_the_list_of_shortcuts(cx, &app);
        cx.simulate_keystrokes(main, "tab");
        assert_ne!(focused(cx, main), search);
        assert_eq!(focused(cx, main), next.unwrap());
        app.update(cx, |app, cx| {
            app.show_keys = false;
            cx.notify();
        });
        cx.run_until_parked();

        cx.simulate_keystrokes(main, PALETTE);
        let field = focused(cx, main);
        assert!(app.read_with(cx, |app, _| app.show_search_palette));
        for key in ["shift-tab", "tab"] {
            cx.simulate_keystrokes(main, key);
            assert_eq!(focused(cx, main), field, "{key}");
        }
    });
}

/// Clicked, the picker has the keyboard itself, and nothing in it does yet.
#[test]
fn tab_goes_into_the_color_picker_that_was_clicked_in_the_settings() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, two) = (panes.app.clone(), panes.get("two"));
        open_docked_settings(cx, main, &app, SettingsSection::Projects);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.open_project_editor(two.pid, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let row = drawn_in(cx, main, "project-text-color".into());
        let swatch = point(row.left() + px(8.0), row.center().y);
        press(cx, two, swatch, MouseButton::Left);
        assert!(app.read_with(cx, |app, cx| app.settings_ui.proj_color.read(cx).is_open()));
        cx.simulate_keystrokes(main, "tab secondary-a");
        cx.simulate_input(main, "#38bdf8");
        cx.simulate_keystrokes(main, "enter");
        let color = app.read_with(cx, |app, _| {
            app.workspace.project(two.pid).unwrap().text_color.clone()
        });
        assert_eq!(color.as_deref(), Some("#38BDF8"));
    });
}

/// The picker has a text field that is drawn over everything, but it's part of the Settings.
#[test]
fn tab_in_the_palette_doesnt_go_to_the_color_picker_of_the_settings_under_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let app = panes.app.clone();
        open_docked_settings(cx, main, &app, SettingsSection::Projects);
        let [without, with] = [false, true].map(|open| {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.open_project_editor(panes.get("two").pid, window, cx);
                    let picker = app.settings_ui.proj_color.clone();
                    picker.update(cx, |picker, cx| picker.set_open(open, cx));
                })
            })
            .unwrap();
            cx.run_until_parked();
            stops(cx, main, "tab").len()
        });
        assert!(with > without, "the picker isn't drawn");
        cx.simulate_keystrokes(main, PALETTE);
        let field = focused(cx, main);
        assert!(app.read_with(cx, |app, _| app.show_search_palette));
        for key in ["tab", "shift-tab"] {
            cx.simulate_keystrokes(main, key);
            assert_eq!(focused(cx, main), field, "{key}");
        }
    });
}

#[test]
fn tab_and_space_in_the_palette_dont_restart_the_agent_behind_it() {
    in_the_main_window(&[&["one", "two"]], |cx, main, panes| {
        let (app, two) = (panes.app.clone(), panes.get("two"));
        open_a_file(cx, &app, two);
        let file = app.read_with(cx, |app, _| app.active_instance).unwrap();
        let restart = restart_button(cx, main, panes, file, two.iid);
        let all = stops(cx, main, "tab").len();
        pick(cx, panes, "two");
        cx.simulate_keystrokes(main, PALETTE);
        for _ in 0..=all {
            if focused(cx, main) == Some(restart.upgrade().expect("Restart disappeared")) {
                break;
            }
            cx.simulate_keystrokes(main, "tab");
        }
        press_key(cx, main, "space");
        let still_runs = app.read_with(cx, |app, cx| {
            let view = app.terminals.get(&two.iid);
            view.is_some_and(|view| Arc::ptr_eq(view.read(cx).session(), &two.session))
        });
        assert!(still_runs, "the agent was restarted");
    });
}

/// Closing the palette, Find in project, Run task or the terminal search gives the
/// keyboard back to the pane you were in. If that ended meanwhile, no other one gets it.
#[test]
fn a_pane_that_ends_behind_the_palette_leaves_its_typing_to_no_other_one() {
    for open in [
        MuxelApp::open_search_palette,
        MuxelApp::open_find_panel,
        open_run_task,
        MuxelApp::open_term_search,
    ] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let two = panes.get("two").iid;
            let app = panes.app.clone();
            let seen = [false, true].map(|ends| {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| open(app, window, cx))
                })
                .unwrap();
                cx.run_until_parked();
                if ends {
                    app.update(cx, |app, cx| app.close_instance(two, cx));
                    cx.run_until_parked();
                }
                cx.simulate_keystrokes(main, "escape");
                panes.look(cx, main)
            });
            assert_eq!(
                seen,
                [
                    "active: two, typed in: two, closed: ",
                    "active: one, typed in: none, closed: two"
                ]
            );
        });
    }
}

/// The palette opens in the main window. Its own one is in front again later.
#[test]
fn a_pane_that_ends_behind_the_palette_of_another_window_leaves_its_typing_to_no_other_one() {
    in_its_own_window(|cx, own, panes| {
        let (app, four) = (panes.app.clone(), panes.get("four").iid);
        let main = panes.get("one").window;
        let seen = [false, true].map(|ends| {
            cx.simulate_keystrokes(own, "ctrl-shift-p");
            assert!(app.read_with(cx, |app, _| app.show_search_palette));
            if ends {
                app.update(cx, |app, cx| app.close_instance(four, cx));
                cx.run_until_parked();
            }
            cx.simulate_keystrokes(main, "escape");
            to_front(cx, own);
            panes.look(cx, own)
        });
        assert_eq!(
            seen,
            [
                "active: four, typed in: four, closed: ",
                "active: three, typed in: none, closed: four"
            ]
        );
    });
}

#[test]
fn closing_twice_in_a_projects_own_window_closes_its_two_panes() {
    in_its_own_window(|cx, own, panes| {
        cx.simulate_keystrokes(own, CLOSE_PANE);
        let once = panes.look(cx, own);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(
            [once, panes.closed(cx)],
            [
                "active: three, typed in: three, closed: four",
                "closed: three four"
            ]
        );
    });
}

/// It's open in the main window, and has the keyboard of a terminal there.
#[test]
fn the_shortcut_list_leaves_a_projects_own_window_alone() {
    in_its_own_window(|cx, own, panes| {
        let main = panes.get("one").window;
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-?");
        assert!(panes.app.read_with(cx, |app, _| app.show_keys));
        to_front(cx, own);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(
            panes.look(cx, own),
            "active: three, typed in: three, closed: four"
        );
        cx.simulate_keystrokes(own, "ctrl-alt-z");
        cx.run_until_parked();
        assert_eq!(
            panes.look(cx, own),
            "active: four, typed in: four, closed: "
        );
    });
}

#[test]
fn closing_twice_after_a_click_beside_the_panes_stays_in_that_window() {
    in_its_own_window(|cx, own, panes| {
        click_beside_the_panes(cx, own, panes);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        let once = panes.closed(cx);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(
            [once, panes.closed(cx)],
            ["closed: four", "closed: three four"]
        );
    });
}

#[test]
fn closing_again_after_the_first_close_asked_stays_in_that_window() {
    in_its_own_window(|cx, own, panes| {
        let four = panes.get("four").iid;
        let app = panes.app.clone();
        app.update(cx, |app, cx| {
            let close = ConfirmAction::CloseBatch(vec![four]);
            app.request_confirm("Close terminals?", "", "Close", close, cx);
        });
        cx.run_until_parked();
        cx.update_window(own, |_, window, cx| {
            app.update(cx, |app, cx| app.run_confirm(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let once = panes.closed(cx);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(
            [once, panes.closed(cx)],
            ["closed: four", "closed: three four"]
        );
    });
}

#[test]
fn a_panes_close_button_in_a_projects_own_window_leaves_the_keyboard_there() {
    in_its_own_window(|cx, own, panes| {
        let four = panes.get("four");
        let button = drawn(cx, "close", four).center();
        press(cx, four, button, MouseButton::Left);
        assert_eq!(
            panes.look(cx, own),
            "active: three, typed in: three, closed: four"
        );
    });
}

#[test]
fn windows_keep_their_keyboard_after_a_close_in_one_of_them() {
    in_its_own_window(|cx, own, panes| {
        cx.simulate_keystrokes(own, CLOSE_PANE);
        let main = panes.get("one").window;
        to_front(cx, main);
        let there = panes.look(cx, main);
        to_front(cx, own);
        assert_eq!(
            [there, panes.look(cx, own)],
            [
                "active: two, typed in: two, closed: four",
                "active: three, typed in: three, closed: four"
            ]
        );
    });
}

#[test]
fn picking_a_page_keeps_the_keyboard_on_its_native_child() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let (app, one) = (panes.app.clone(), panes.get("one"));
        let (page, view, child) = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let page = app
                        .open_browser_in_project(
                            one.pid,
                            "https://example.test/".into(),
                            ResourceOrigin::Pane(one.iid),
                            None,
                            OpenFocus::Focus,
                            window,
                            cx,
                        )
                        .unwrap();
                    let view = app.browsers[&page].clone();
                    let child = view.update(cx, |view, cx| view.install_page_for_test(window, cx));
                    (page, view, child)
                })
            })
            .unwrap();
        cx.run_until_parked();
        pick(cx, panes, "one");
        cx.update_window(main, |_, window, cx| {
            // The Mac webview takes focus before Muxel reads its click.
            window.activate_window();
            window.focus(&child, cx);
            app.update(cx, |app, cx| app.take_page_focus(page, &view, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(focused(cx, main), Some(child));
        cx.update_window(main, |_, window, cx| {
            assert_eq!(app.read(cx).pane_with_keyboard(window, cx), Some(page));
        })
        .unwrap();

        let mut visual = VisualTestContext::from_window(main, cx);
        let switch_back = |cx: &mut VisualTestContext| {
            cx.deactivate_window();
            cx.run_until_parked();
            view.read_with(cx, |view, _| view.native_focus_calls.set(0));
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            view.read_with(cx, |view, _| view.native_focus_calls.get())
        };
        assert_eq!(
            switch_back(&mut visual),
            1,
            "typing should return to the page"
        );
        visual.update(|window, cx| window.focus(&view.read(cx).focus_handle(cx), cx));
        visual.run_until_parked();
        assert_eq!(switch_back(&mut visual), 0, "the pane keeps its shortcuts");
    });
}

/// Then it's the one you go on in after the palette.
#[test]
fn a_page_left_by_a_pane_that_went_by_itself_is_picked_by_a_click_into_it() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let (app, one) = (panes.app.clone(), panes.get("one"));
        let page = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let near = ResourceOrigin::Pane(one.iid);
                    let url = "https://example.test/first".to_string();
                    let focus = OpenFocus::Focus;
                    app.open_browser_in_project(one.pid, url, near, None, focus, window, cx)
                })
            })
            .unwrap()
            .unwrap();
        pick(cx, panes, "one");
        app.update(cx, |app, cx| app.close_instance(one.iid, cx));
        cx.run_until_parked();
        let active = app.read_with(cx, |app, _| app.active_instance);
        assert_eq!(active, Some(page));
        let view = app.read_with(cx, |app, _| app.browsers[&page].clone());
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.take_page_focus(page, &view, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "ctrl-shift-p");
        assert!(app.read_with(cx, |app, _| app.show_search_palette));
        cx.simulate_keystrokes(main, "escape");
        let keyboard = view.read_with(cx, |view, cx| view.focus_handle(cx));
        assert_eq!(focused(cx, main), Some(keyboard));
    });
}

#[test]
fn the_toolbars_close_button_leaves_the_keyboard_to_the_next_pane() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let button = drawn_in(cx, main, "toolbar-close".into()).center();
        press(cx, panes.get("two"), button, MouseButton::Left);
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: one, closed: two"
        );
    });
}

/// Open a menu with a press at `at` in the window of `on`.
fn open_a_menu(cx: &mut TestAppContext, on: &OnTerminal, at: Point<Pixels>, button: MouseButton) {
    // gpui-component never lets go of a menu it opened, so gpui's leak check would fail the
    // test when the app is dropped.
    std::mem::forget(cx.clone());
    press(cx, on, at, button);
    let opened = cx.update_window(on.window, |_, window, _| {
        let in_it = window.context_stack();
        in_it.iter().any(|c| c.contains("PopupMenu"))
    });
    assert!(opened.unwrap(), "no menu was opened");
}

/// From the menu of its tab, or of its row in the sidebar. Closing it is the last item in
/// both.
#[test]
fn a_pane_closed_from_its_menu_leaves_the_keyboard_to_the_next_one() {
    for place in ["tab", "inst-row"] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let two = panes.get("two");
            let at = drawn(cx, place, two).center();
            open_a_menu(cx, two, at, MouseButton::Right);
            for keys in ["up", "enter"] {
                cx.simulate_keystrokes(main, keys);
            }
            assert_eq!(
                panes.look(cx, main),
                "active: one, typed in: one, closed: two",
                "{place}"
            );
        });
    }
}

/// You are about to pick something in the tab's menu when its pane ends. The Enter must not
/// send what is half written in the one you were in.
#[test]
fn an_enter_for_the_menu_of_a_tab_that_ends_sends_nothing_in_another_pane() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (one, two) = (panes.get("one"), panes.get("two"));
        cx.simulate_input(main, "half a prompt");
        let tab = drawn(cx, "tab", one).center();
        open_a_menu(cx, one, tab, MouseButton::Right);
        cx.simulate_keystrokes(main, "down");
        panes
            .app
            .update(cx, |app, cx| app.close_instance(one.iid, cx));
        cx.run_until_parked();
        let before = two.session.input_rev();
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(two.session.input_rev(), before, "it got the Enter");
    });
}

#[test]
fn closing_a_projects_own_window_leaves_the_keyboard_to_its_pane_in_the_main_one() {
    in_its_own_window(|cx, own, panes| {
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        let main = panes.get("one").window;
        to_front(cx, main);
        assert_eq!(
            panes.look(cx, main),
            "active: four, typed in: four, closed: "
        );
    });
}

/// The one typed in there had gone by itself. You go on in the project you
/// brought back, not in what is left of the other one.
#[test]
fn a_project_that_comes_back_to_the_main_window_is_typed_in_there() {
    in_its_own_window(|cx, own, panes| {
        let two = panes.get("two");
        let app = panes.app.clone();
        app.update(cx, |app, cx| app.close_instance(two.iid, cx));
        cx.run_until_parked();
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, two.window);
        assert_eq!(
            panes.look(cx, two.window),
            "active: four, typed in: four, closed: two"
        );
    });
}

/// It isn't the one shown in the main window, and the file is all it has.
#[test]
fn the_only_file_of_a_project_that_gets_its_own_window_is_typed_in_there() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let (app, shown) = (panes.app.clone(), panes.get("one").pid);
        let (other, file) = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let other = add_project(app, main, "other");
                    let path = Some(text_file(app, other, "notes.txt"));
                    let near = ResourceOrigin::Chrome { near: None };
                    let focus = OpenFocus::Focus;
                    let file = app.open_editor_at(other, path, near, focus, window, cx);
                    app.select_project(shown, window, cx);
                    (other, file.unwrap())
                })
            })
            .unwrap();
        cx.run_until_parked();
        let own = open_its_own_window(cx, &app, main, other);
        to_front(cx, own);
        cx.simulate_input(own, "y");
        let text = app.read_with(cx, |app, cx| app.editors[&file].read(cx).text(cx));
        assert!(text.contains('y'), "{text}");
    });
}

/// The one typed in there had gone by itself, and nobody got the rest. Closing the window
/// ends that.
#[test]
fn a_project_that_comes_back_without_the_pane_typed_in_is_typed_in_again() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (panes.app.clone(), panes.get("one").window);
        app.update(cx, |app, cx| app.close_instance(panes.get("four").iid, cx));
        cx.run_until_parked();
        let there = panes.look(cx, own);
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, main);
        assert_eq!(
            [there, panes.look(cx, main)],
            [
                "active: three, typed in: none, closed: four",
                "active: three, typed in: three, closed: four"
            ]
        );
    });
}

/// Its search closed with the window, and you go on in the pane you were in.
#[test]
fn a_project_that_comes_back_is_typed_in_after_its_search() {
    in_its_own_window(|cx, own, panes| {
        let app = panes.app.clone();
        let main = panes.get("one").window;
        to_front(cx, main);
        click_beside_the_panes(cx, main, panes);
        to_front(cx, own);
        cx.simulate_keystrokes(own, SEARCH);
        assert!(app.read_with(cx, |app, _| app.term_search.is_some()));
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, main);
        assert!(app.read_with(cx, |app, _| app.term_search.is_none()));
        assert_eq!(
            panes.look(cx, main),
            "active: four, typed in: four, closed: "
        );
    });
}

#[test]
fn a_project_that_gets_its_own_window_is_typed_in_there() {
    for (before, expected) in [
        ("nothing", "active: two, typed in: two, closed: "),
        ("a file", "active: two, typed in: two, closed: "),
        ("it ends", "active: one, typed in: one, closed: two"),
    ] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let (app, two) = (panes.app.clone(), panes.get("two"));
            match before {
                "a file" => {
                    open_a_file(cx, &app, two);
                    pick(cx, panes, "two");
                }
                "it ends" => app.update(cx, |app, cx| app.close_instance(two.iid, cx)),
                _ => {}
            }
            cx.run_until_parked();
            let own = open_its_own_window(cx, &app, main, two.pid);
            to_front(cx, own);
            assert_eq!(panes.look(cx, own), expected);
        });
    }
}

/// "three" goes by itself.
fn cut_off_after_three(cx: &mut TestAppContext, main: AnyWindowHandle, panes: &Panes) {
    let (app, three) = (panes.app.clone(), panes.get("three").iid);
    app.update(cx, |app, cx| app.close_instance(three, cx));
    cx.run_until_parked();
    assert_eq!(
        panes.look(cx, main),
        "active: one, typed in: none, closed: three"
    );
}

/// Tab would take the keyboard on to a button of the title bar, and the Enter meant for the
/// pane that went would press it.
#[test]
fn tab_and_enter_after_a_pane_went_by_itself_press_nothing() {
    for keys in [["tab", "enter"], ["shift-tab", "enter"], ["tab", "space"]] {
        in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
            cut_off_after_three(cx, main, panes);
            let on_nothing = focused(cx, main);
            let one = panes.get("one");
            let before = one.session.input_rev();
            for key in keys {
                cx.simulate_keystrokes(main, key);
                assert_eq!(focused(cx, main), on_nothing, "{keys:?}: {key}");
            }
            assert_eq!(one.session.input_rev(), before, "{keys:?}");
            assert_eq!(
                panes.look(cx, main),
                "active: one, typed in: none, closed: three"
            );
        });
        in_its_own_window(|cx, own, panes| {
            let (app, four) = (panes.app.clone(), panes.get("four").iid);
            app.update(cx, |app, cx| app.close_instance(four, cx));
            cx.run_until_parked();
            let on_nothing = focused(cx, own);
            for key in keys {
                cx.simulate_keystrokes(own, key);
                assert_eq!(focused(cx, own), on_nothing, "own window, {keys:?}: {key}");
            }
        });
    }
}

#[test]
fn the_pane_you_pick_after_one_went_by_itself_is_typed_in() {
    for how in ["a click into it", "its row in the sidebar", "a shortcut"] {
        in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
            cut_off_after_three(cx, main, panes);
            let two = panes.get("two");
            match how {
                "a click into it" => {
                    let tab = drawn(cx, "tab", two);
                    let inside = point(tab.left() + px(50.0), tab.bottom() + px(300.0));
                    press(cx, two, inside, MouseButton::Left);
                }
                "its row in the sidebar" => {
                    let row = drawn(cx, "inst-row", two).center();
                    press(cx, two, row, MouseButton::Left);
                }
                _ => cx.simulate_keystrokes(main, "ctrl-alt-right"),
            }
            let look = panes.look(cx, main);
            assert_eq!(look, "active: two, typed in: two, closed: three", "{how}");
        });
    }
}

/// You clicked the toolbar, so you're not in the middle of a sentence any more. The palette
/// gives the keyboard to the pane you see then.
#[test]
fn a_click_beside_the_panes_ends_what_a_pane_that_went_cut_off() {
    in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
        cut_off_after_three(cx, main, panes);
        let close = drawn_in(cx, main, "toolbar-close".into()).center();
        let toolbar = point(px(1000.0), close.y);
        press(cx, panes.get("one"), toolbar, MouseButton::Left);
        let after_it = panes.look(cx, main);
        open_and_close_a_box(cx, main, panes);
        assert_eq!(
            [after_it, panes.look(cx, main)],
            [
                "active: one, typed in: none, closed: three",
                "active: one, typed in: one, closed: three"
            ]
        );
    });
}

/// The shade behind it covers the window, and it closes with your click there.
#[test]
fn a_click_beside_the_palette_ends_what_a_pane_that_went_cut_off() {
    for open in [MuxelApp::open_search_palette, MuxelApp::open_find_panel] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let (app, two) = (panes.app.clone(), panes.get("two").iid);
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| open(app, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            app.update(cx, |app, cx| app.close_instance(two, cx));
            cx.run_until_parked();
            let shade = point(px(5.0), px(300.0));
            press(cx, panes.get("one"), shade, MouseButton::Left);
            assert!(!app.read_with(cx, |app, _| app.show_search_palette || app.show_find_panel));
            assert_eq!(
                panes.look(cx, main),
                "active: one, typed in: one, closed: two"
            );
        });
    }
}

#[test]
fn the_pane_you_open_after_one_went_by_itself_is_typed_in() {
    in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
        cut_off_after_three(cx, main, panes);
        let app = panes.app.clone();
        let new = cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.new_agent(window, cx);
                app.workspace.instances.last().unwrap().id
            })
        });
        assert_eq!(launched(cx, panes, new.unwrap()), focused(cx, main));
    });
}

/// The keyboard of pane `iid`, once its terminal is there.
fn launched(cx: &mut TestAppContext, panes: &Panes, iid: Uuid) -> Option<FocusHandle> {
    wait_until(cx, panes, |app, _| app.terminals.contains_key(&iid));
    cx.run_until_parked();
    let view = panes
        .app
        .read_with(cx, |app, _| app.terminals[&iid].clone());
    Some(view.read_with(cx, |view, cx| view.focus_handle(cx)))
}

/// As one that comes with the project's shared layout. You had clicked the toolbar before
/// you went to that project, or the pane you were in had gone by itself.
#[test]
fn the_first_pane_in_an_empty_project_is_typed_in() {
    for cut_off in [false, true] {
        in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
            if cut_off {
                cut_off_after_three(cx, main, panes);
            } else {
                click_beside_the_panes(cx, main, panes);
            }
            let app = panes.app.clone();
            let mut on_app =
                |change: &mut dyn FnMut(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>)| {
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| change(app, window, cx))
                    })
                    .unwrap();
                    cx.run_until_parked();
                };
            let (mut empty, mut first) = (Uuid::nil(), Uuid::nil());
            on_app(&mut |app, window, cx| {
                empty = add_project(app, main, "empty");
                app.select_project(empty, window, cx);
            });
            on_app(&mut |app, window, cx| {
                first = pane(app, empty, None);
                app.active_instance = Some(first);
                app.ensure_project_terminals_deferred(empty, window, cx);
            });
            assert_eq!(launched(cx, panes, first), focused(cx, main), "{cut_off}");
        });
    }
}

/// Its shortcut works there, and brings the panes back.
#[test]
fn a_pane_behind_the_dashboard_is_typed_in_again_after_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let seen = [true, false].map(|covered| {
            cx.simulate_keystrokes(main, DASHBOARD);
            let now = panes.app.read_with(cx, |app, _| app.main_panes_covered());
            assert_eq!(now, covered);
            panes.look(cx, main)
        });
        assert_eq!(
            seen,
            [
                "active: two, typed in: none, closed: ",
                "active: two, typed in: two, closed: "
            ]
        );
    });
}

/// Fill the history of every pane, press the shortcuts for Clear and for Close, and see whom
/// they hit.
fn clear_and_close(cx: &mut TestAppContext, window: AnyWindowHandle, panes: &Panes) -> String {
    for (_, on) in &panes.all {
        let lines = "a line\r\n".repeat(300);
        on.session.process_probe_output(lines.as_bytes());
        assert!(on.session.grid_metrics().0 > 100, "no history");
    }
    cx.simulate_keystrokes(window, "ctrl-shift-k");
    let cleared = panes.cleared();
    cx.simulate_keystrokes(window, CLOSE_PANE);
    format!("cleared: {cleared}, {}", panes.closed(cx))
}

/// Put `view` in the place of the panes, or show them again.
fn show(cx: &mut TestAppContext, panes: &Panes, view: MainView) {
    let main = panes.get("two").window;
    cx.update_window(main, |_, window, cx| {
        panes
            .app
            .update(cx, |app, cx| app.set_main_view(view, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

/// "two" is the active pane. Cleared history doesn't come back. Once you see "two" again, both
/// shortcuts work on it.
#[test]
fn clear_and_close_leave_a_pane_alone_that_you_dont_see() {
    let (nobody, two) = ("cleared: , closed: ", "cleared: two, closed: two");
    let mut seen = Vec::new();
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let one = panes.get("one");
        let maximize = |cx: &mut TestAppContext| {
            let button = drawn(cx, "max", one).center();
            press(cx, one, button, MouseButton::Left);
            panes.app.read_with(cx, |app, _| app.maximized)
        };
        assert_eq!(maximize(cx), Some(one.iid));
        let hidden = clear_and_close(cx, main, panes);
        assert!(panes.look(cx, main).contains("typed in: none"));
        assert_eq!(maximize(cx), None);
        let shown = clear_and_close(cx, main, panes);
        seen.push(("another one is maximized".to_string(), hidden, shown));
    });
    for view in MainView::HOTBAR {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            show(cx, panes, view);
            let hidden = clear_and_close(cx, main, panes);
            assert!(panes.look(cx, main).contains("typed in: none"), "{view:?}");
            show(cx, panes, MainView::Panes);
            let shown = clear_and_close(cx, main, panes);
            seen.push((format!("{view:?}"), hidden, shown));
        });
    }
    let expected = seen
        .iter()
        .map(|(name, ..)| (name.clone(), nobody.into(), two.into()));
    let expected: Vec<(String, String, String)> = expected.collect();
    assert_eq!(seen, expected);
}

#[test]
fn clear_and_close_hit_the_pane_you_see() {
    let rows: [(&str, &[&[&'static str]], bool); 3] = [
        ("side by side", &[&["one"], &["two"]], false),
        ("it's maximized", &[&["one"], &["two"]], true),
        ("it's in front", &[&["one", "two"]], false),
    ];
    for (name, groups, maximized) in rows {
        in_the_main_window(groups, |cx, main, panes| {
            if maximized {
                let two = panes.get("two");
                let button = drawn(cx, "max", two).center();
                press(cx, two, button, MouseButton::Left);
                let maximized = panes.app.read_with(cx, |app, _| app.maximized);
                assert_eq!(maximized, Some(two.iid));
            }
            assert_eq!(
                clear_and_close(cx, main, panes),
                "cleared: two, closed: two",
                "{name}"
            );
        });
    }
}

/// You see it in its own window, and dictate to it.
#[test]
fn close_still_hits_a_popped_out_pane() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        dictate(cx, &panes.app);
        pop_out(cx, &panes.app, main, panes.get("two").iid);
        to_front(cx, main);
        assert_eq!(
            clear_and_close(cx, main, panes),
            "cleared: two, closed: two"
        );
    });
}

/// You went nowhere, so the active pane is the one they're for.
#[test]
fn clear_and_close_hit_the_active_pane_beside_the_palette_or_find() {
    for open in [MuxelApp::open_search_palette, MuxelApp::open_find_panel] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            cx.update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| open(app, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            let hit = clear_and_close(cx, main, panes);
            assert_eq!(hit, "cleared: two, closed: two");
        });
    }
}

/// Find is open in the main window, and drawn over the palette that you open on "three" from
/// its own window. Then you pick "four" there.
#[test]
fn clear_and_close_hit_no_pane_when_the_palette_is_hidden_behind_find() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (&panes.app, panes.get("one").window);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.open_find_panel(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        to_front(cx, own);
        pick(cx, panes, "three");
        cx.simulate_keystrokes(own, PALETTE);
        to_front(cx, own);
        pick(cx, panes, "four");
        to_front(cx, main);
        let open = app.read_with(cx, |app, _| (app.show_search_palette, app.show_find_panel));
        assert_eq!(open, (true, true));
        assert_eq!(clear_and_close(cx, main, panes), "cleared: , closed: ");
    });
}

/// A saved task.
fn review() -> Runner {
    Runner {
        id: Uuid::new_v4(),
        name: "Review".into(),
        prompt: "Review".into(),
        preset_id: None,
        auto_mode_presses: 0,
        placement: muxel_core::RunnerPlacement::default(),
        require_input: false,
    }
}

/// Go to the palette in the main window, pick what `typed` finds first, and wait for it.
fn pick_in_the_palette(cx: &mut TestAppContext, main: AnyWindowHandle, panes: &Panes, typed: &str) {
    to_front(cx, main);
    cx.simulate_input(main, typed);
    cx.simulate_keystrokes(main, "enter");
    cx.run_until_parked();
    assert!(!panes.app.read_with(cx, |app, _| app.show_search_palette));
}

/// It's open on "two" when you go to the window of "four". Its shortcut leaves it on "two" if
/// you press that back in the main window, and moves it to "four" if you press it there.
#[test]
fn the_palette_opened_again_in_its_window_is_still_for_its_pane() {
    for (back_first, expected) in [(true, "two"), (false, "four")] {
        in_its_own_window(|cx, own, panes| {
            let main = panes.get("one").window;
            to_front(cx, main);
            cx.simulate_keystrokes(main, PALETTE);
            to_front(cx, own);
            let from = if back_first { main } else { own };
            to_front(cx, from);
            cx.simulate_keystrokes(from, PALETTE);
            cx.run_until_parked();
            for (_, on) in &panes.all {
                let lines = "a line\r\n".repeat(300);
                on.session.process_probe_output(lines.as_bytes());
            }
            pick_in_the_palette(cx, main, panes, "clear scrollback");
            assert_eq!(panes.cleared(), expected);
        });
    }
}

/// The palette stays open when "two" closes. Its shortcut opens it afresh then.
#[test]
fn the_palette_opened_again_after_its_pane_closed_is_for_the_active_one() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, PALETTE);
        let_happen(cx, &panes.app, panes.get("two"), Meanwhile::Closes);
        cx.run_until_parked();
        assert!(palette_is_open(cx, panes));
        cx.simulate_keystrokes(main, PALETTE);
        for (_, on) in &panes.all {
            let lines = "a line\r\n".repeat(300);
            on.session.process_probe_output(lines.as_bytes());
        }
        pick_in_the_palette(cx, main, panes, "clear scrollback");
        assert_eq!(panes.cleared(), "one");
    });
}

fn palette_is_open(cx: &TestAppContext, panes: &Panes) -> bool {
    panes.app.read_with(cx, |app, _| app.show_search_palette)
}

/// Those whose program isn't the one they started with.
fn restarted(cx: &TestAppContext, panes: &Panes) -> Vec<&'static str> {
    panes.app.read_with(cx, |app, cx| {
        let all = panes.all.iter();
        let restarted = all.filter(|(_, on)| {
            let now = app.terminal_view(on.iid);
            now.is_none_or(|now| !Arc::ptr_eq(now.read(cx).session(), &on.session))
        });
        restarted.map(|(name, _)| *name).collect()
    })
}

/// The palette was opened on "one". Ctrl+Alt+Right takes you on to "two" beside it.
#[test]
fn the_palette_closes_when_you_go_to_another_pane_in_its_window() {
    for again in [false, true] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            pick(cx, panes, "one");
            cx.simulate_keystrokes(main, PALETTE);
            cx.simulate_keystrokes(main, "ctrl-alt-right");
            assert!(!palette_is_open(cx, panes));
            if again {
                cx.simulate_keystrokes(main, PALETTE);
                pick_in_the_palette(cx, main, panes, "restart agent");
                assert_eq!(restarted(cx, panes), ["two"]);
            } else {
                let hit = clear_and_close(cx, main, panes);
                assert_eq!(hit, "cleared: two, closed: two");
            }
        });
    }
}

/// Something else makes "one" the active pane, as `muxel ctl new` does with the pane it opens.
#[test]
fn the_palette_closes_when_another_pane_in_its_window_becomes_active_by_itself() {
    for opened_on in ["two", "four"] {
        in_its_own_window(|cx, _, panes| {
            let (app, one, on) = (&panes.app, panes.get("one"), panes.get(opened_on));
            to_front(cx, on.window);
            pick(cx, panes, opened_on);
            cx.simulate_keystrokes(on.window, PALETTE);
            cx.simulate_input(one.window, "restart agent");
            assert!(palette_is_open(cx, panes));
            cx.update_window(one.window, |_, window, cx| {
                app.update(cx, |app, cx| app.focus_instance(one.iid, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            assert!(!palette_is_open(cx, panes), "opened on {opened_on}");
            let before = on.session.input_rev();
            cx.simulate_keystrokes(one.window, "enter");
            cx.run_until_parked();
            assert!(restarted(cx, panes).is_empty(), "opened on {opened_on}");
            assert_eq!(on.session.input_rev(), before, "opened on {opened_on}");
        });
    }
}

/// The palette was opened on "one", and "two" is the active pane by now. That isn't drawn yet
/// when you click Restart agent, so the click hits the row for "one".
#[test]
fn a_click_on_a_row_of_a_palette_that_closed_runs_nothing() {
    for again in [false, true] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            pick(cx, panes, "one");
            cx.simulate_keystrokes(main, PALETTE);
            cx.simulate_input(main, "restart agent");
            let position = drawn_in(cx, main, "pal-0".into()).center();
            cx.update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    app.focus_instance(panes.get("two").iid, window, cx);
                    app.close_search_palette(window, cx);
                    if again {
                        app.open_search_palette(window, cx);
                    }
                });
                let click = MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                window.dispatch_event(PlatformInput::MouseDown(click), cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert!(restarted(cx, panes).is_empty(), "opened again: {again}");
        });
    }
}

/// The only project has a window of its own, so the main one is empty. The project comes back
/// when that window closes.
#[test]
fn the_palette_closes_when_a_project_comes_to_an_empty_main_window() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let project = app.update(cx, |app, _| add_project(app, main, "project"));
        let own = open_its_own_window(cx, &app, main, project);
        to_front(cx, main);
        // With no pane, nothing there has had the keyboard yet. A click gives it to the window.
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.deselect_pane(window, cx))
        })
        .unwrap();
        cx.simulate_keystrokes(main, PALETTE);
        let state = |cx: &TestAppContext| {
            app.read_with(cx, |app, _| {
                (app.show_search_palette, app.workspace.active_project)
            })
        };
        assert_eq!(state(cx), (true, None));
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(state(cx), (false, Some(project)));
    });
}

/// "two" moves to a window of its own while you type a command for it. "one" is the active pane
/// then, and what you type next isn't for that.
#[test]
fn nobody_gets_the_rest_of_a_command_when_the_palette_closes_by_itself() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, PALETTE);
        cx.simulate_input(main, "restart");
        pop_out(cx, &panes.app, main, panes.get("two").iid);
        assert!(!palette_is_open(cx, panes));
        to_front(cx, main);
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: "
        );
    });
}

/// Ctrl+2 takes you to a project that has "two", or no pane.
#[test]
fn the_palette_closes_when_you_go_to_another_project_in_its_window() {
    for empty in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let mut panes = Panes {
                app: app.clone(),
                all: Vec::new(),
            };
            let [first, second] = ["first", "second"]
                .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
            if !empty {
                panes.fill(cx, main, second, &[&["two"]]);
            }
            panes.fill(cx, main, first, &[&["one"]]);
            app.update(cx, |app, _| app.runners = vec![review()]);
            cx.simulate_keystrokes(main, PALETTE);
            cx.simulate_keystrokes(main, "ctrl-2");
            assert!(!palette_is_open(cx, &panes));
            cx.simulate_keystrokes(main, PALETTE);
            pick_in_the_palette(cx, main, &panes, "run: review");
            let now = app.read_with(cx, |app, _| {
                [first, second].map(|pid| app.workspace.project(pid).unwrap().instances().len())
            });
            assert_eq!(now, [1, if empty { 1 } else { 2 }]);
        });
    }
}

/// Find in project was opened over it, and you click a match there.
#[test]
fn the_palette_closes_when_you_go_to_a_file_you_find() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let (app, pid) = (&panes.app, panes.get("one").pid);
        cx.simulate_keystrokes(main, PALETTE);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_find_panel(window, cx);
                let path = text_file(app, pid, "notes.txt");
                let (line, text) = (0, "notes".to_string());
                app.activate_find_hit(FindHit { path, line, text }, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let file = app.read_with(cx, |app, _| app.active_instance.unwrap());
        assert_ne!(file, panes.get("one").iid);
        assert!(!palette_is_open(cx, panes));
        cx.simulate_keystrokes(main, PALETTE);
        pick_in_the_palette(cx, main, panes, "close pane");
        assert_eq!(panes.closed(cx), "closed: ");
        app.read_with(cx, |app, _| {
            assert!(app.is_closing(file) || app.workspace.instance(file).is_none())
        });
    });
}

/// You go to the window of "three" and "four" while the palette is open, and the panes that
/// `closes` names close.
#[test]
fn a_task_picked_in_the_palette_runs_beside_the_pane_it_was_opened_on() {
    let expected: [(&str, &[&str], [&str; 2]); 4] = [
        ("one", &[], ["one new two", "three four"]),
        ("one", &["one"], ["two new", "three four"]),
        ("three", &[], ["one two", "three new four"]),
        ("three", &["three", "four"], ["one two", "new"]),
    ];
    for (opened_on, closes, expected) in expected {
        in_its_own_window(|cx, own, panes| {
            let (app, main) = (&panes.app, panes.get("one").window);
            app.update(cx, |app, _| {
                app.runners = vec![review()];
            });
            let from = panes.get(opened_on).window;
            to_front(cx, from);
            pick(cx, panes, opened_on);
            cx.simulate_keystrokes(from, PALETTE);
            to_front(cx, own);
            for name in closes {
                let iid = panes.get(name).iid;
                app.update(cx, |app, cx| {
                    app.close_instance_inner(iid, "close (test)", cx)
                });
            }
            pick_in_the_palette(cx, main, panes, "run: review");

            let now = app.read_with(cx, |app, _| {
                ["one", "three"].map(|name| {
                    let project = app.workspace.project(panes.get(name).pid).unwrap();
                    let names = project.instances().into_iter().map(|iid| {
                        let known = panes.all.iter().find(|(_, on)| on.iid == iid);
                        known.map_or("new", |(name, _)| *name)
                    });
                    names.collect::<Vec<_>>().join(" ")
                })
            });
            assert_eq!(now, expected, "opened on {opened_on}, closed: {closes:?}");
            assert!(cx.update(|cx| cx.active_window()) == Some(from));
        });
    }
}

/// Each window's project has a repository of its own. The palette is opened on a file, and you
/// go to the second window meanwhile.
#[test]
fn an_issue_number_in_the_palette_is_for_the_project_it_was_opened_in() {
    for (opened_on, expected) in [("two", "main"), ("four", "second")] {
        in_its_own_window(|cx, own, panes| {
            let (app, main) = (&panes.app, panes.get("two").window);
            for (name, repo) in [("two", "main"), ("four", "second")] {
                let pid = panes.get(name).pid;
                let root = app.read_with(cx, |app, _| {
                    app.workspace.project(pid).unwrap().root_path.clone()
                });
                std::fs::create_dir_all(root.join(".git")).unwrap();
                let url = format!("https://github.com/acme/{repo}.git");
                let config = format!("[remote \"origin\"]\n url = {url}\n");
                std::fs::write(root.join(".git/config"), config).unwrap();
            }
            let on = panes.get(opened_on);
            to_front(cx, on.window);
            open_a_file(cx, app, on);
            cx.simulate_keystrokes(on.window, PALETTE);
            to_front(cx, own);
            to_front(cx, main);
            cx.simulate_input(main, "#12");
            cx.run_until_parked();
            let first = app.read_with(cx, |app, _| match app.search_results.first() {
                Some(SearchItem::OpenIssue { url, .. }) => url.clone(),
                _ => "no issue".into(),
            });
            assert_eq!(
                first,
                format!("https://github.com/acme/{expected}/issues/12")
            );
        });
    }
}

/// The palette was opened on "four", in a project's own window. If that closes while you're
/// in the palette, "three" becomes the active pane, but the shortcuts aren't for it.
#[test]
fn a_shortcut_in_the_palette_isnt_for_the_pane_that_is_active_once_its_own_closed() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (&panes.app, panes.get("one").window);
        cx.simulate_keystrokes(own, PALETTE);
        let four = panes.get("four").iid;
        app.update(cx, |app, cx| app.close_instance(four, cx));
        cx.run_until_parked();
        let active = app.read_with(cx, |app, _| app.active_instance);
        assert_eq!(active, Some(panes.get("three").iid));
        let hit = clear_and_close(cx, main, panes);
        assert_eq!(hit, "cleared: , closed: four");
    });
}

/// The palette was opened on "four", in a project's own window. You go there and pick "three",
/// whose tab hides it. Back in the palette, that tab stays in front, and nothing you do there
/// hits either.
#[test]
fn going_back_to_the_palette_doesnt_bring_the_tab_it_was_opened_on_to_the_front() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let mut panes = Panes {
            app: app.clone(),
            all: Vec::new(),
        };
        let [shown, other] = ["main window", "second window"]
            .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
        panes.fill(cx, main, shown, &[&["one"]]);
        let own = open_its_own_window(cx, &app, main, other);
        panes.fill(cx, own, other, &[&["three", "four"]]);
        cx.simulate_keystrokes(own, PALETTE);
        to_front(cx, own);
        pick(cx, &panes, "three");
        to_front(cx, main);
        let in_sight = |cx: &TestAppContext| {
            let ids = ["three", "four"].map(|name| panes.get(name).iid);
            app.read_with(cx, |app, _| ids.map(|iid| app.on_screen(iid)))
        };
        assert_eq!(in_sight(cx), [true, false]);
        assert_eq!(clear_and_close(cx, main, &panes), "cleared: , closed: ");

        let restart = SearchItem::RunCommand(PaletteCommand::RestartAgent);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.activate_search_item(restart, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(in_sight(cx), [true, false]);
        app.read_with(cx, |app, cx| {
            assert_eq!(not_run(app).len(), 1);
            for (name, on) in &panes.all {
                let now = app.terminals[&on.iid].read(cx).session();
                assert!(Arc::ptr_eq(now, &on.session), "{name} was started again");
            }
        });
    });
}

/// Leaving the broadcast bar puts the keyboard on nothing, with the palette still open. The
/// shortcuts work then too if its pane is the active one.
#[test]
fn a_shortcut_beside_the_palette_is_for_its_pane_or_for_none() {
    for (opened_on, hit) in [
        ("four", "cleared: four, closed: four"),
        ("two", "cleared: , closed: "),
    ] {
        in_its_own_window(|cx, own, panes| {
            let (main, from) = (panes.get("one").window, panes.get(opened_on).window);
            to_front(cx, from);
            cx.simulate_keystrokes(from, PALETTE);
            to_front(cx, own);
            to_front(cx, main);
            open_and_leave_broadcast(cx, main, panes);
            assert_eq!(clear_and_close(cx, main, panes), hit, "{opened_on}");
        });
    }
}

/// With the palette open.
fn open_and_leave_broadcast(cx: &mut TestAppContext, main: AnyWindowHandle, panes: &Panes) {
    let shown = |cx: &TestAppContext| {
        let app = &panes.app;
        app.read_with(cx, |app, _| (app.show_search_palette, app.broadcasting))
    };
    let field = focused(cx, main);
    cx.simulate_keystrokes(main, "ctrl-shift-i");
    assert_eq!(shown(cx), (true, true));
    cx.simulate_keystrokes(main, "escape");
    assert_eq!(shown(cx), (true, false));
    assert_ne!(focused(cx, main), field, "the palette has the keyboard");
}

/// Both windows show a file with edits. The palette was opened on the one in a project's own.
#[test]
fn save_beside_the_palette_writes_the_file_it_was_opened_on() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (&panes.app, panes.get("one").window);
        for (window, near) in [(main, "two"), (own, "four")] {
            to_front(cx, window);
            open_a_file(cx, app, panes.get(near));
            cx.simulate_input(window, "typed ");
        }
        cx.simulate_keystrokes(own, PALETTE);
        open_and_leave_broadcast(cx, main, panes);
        cx.simulate_keystrokes(main, "ctrl-s");
        cx.run_until_parked();
        let on_disk = ["two", "four"].map(|near| file_near(cx, panes, near));
        assert_eq!(on_disk, ["notes\n", "typed notes\n"]);
    });
}

/// What [`open_a_file`] opened near the pane `name`, as it is on disk.
fn file_near(cx: &mut TestAppContext, panes: &Panes, name: &str) -> String {
    let pid = panes.get(name).pid;
    let root = panes.app.read_with(cx, |app, _| {
        app.workspace.project(pid).unwrap().root_path.clone()
    });
    std::fs::read_to_string(root.join("notes.txt")).unwrap()
}

/// Pause a reading in "one" and in "two", and let `happen` happen. Returns which of them are
/// still paused once you press the shortcut for Stop reading. No test speaks.
fn stop_reading_after(
    happen: impl FnOnce(&mut TestAppContext, AnyWindowHandle, &Panes),
) -> [bool; 2] {
    let mut paused = [false; 2];
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let app = &panes.app;
        app.update(cx, |app, _| {
            for (_, on) in &panes.all {
                let pieces = vec!["One.".to_string()];
                let reading = PaneReading { pieces, next: 0 };
                app.readings.panes.insert(on.iid, reading);
            }
        });
        happen(cx, main, panes);
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-alt-s");
        paused = app.read_with(cx, |app, _| {
            ["one", "two"].map(|name| app.readings.state(panes.get(name).iid) == ReadState::Paused)
        });
    });
    paused
}

/// The palette was opened on "two". When that closes, "one" becomes the active pane.
#[test]
fn stop_reading_in_the_palette_leaves_the_pane_beside_its_own_alone() {
    let [one, _] = stop_reading_after(|cx, main, panes| {
        cx.simulate_keystrokes(main, PALETTE);
        let_happen(cx, &panes.app, panes.get("two"), Meanwhile::Closes);
    });
    assert!(one, "its reading was dropped");
}

/// You dictate to it, so it stays the active pane in a window of its own.
#[test]
fn stop_reading_is_for_the_active_pane_in_another_window_too() {
    let paused = stop_reading_after(|cx, main, panes| {
        dictate(cx, &panes.app);
        pop_out(cx, &panes.app, main, panes.get("two").iid);
    });
    assert_eq!(paused, [true, false]);
}

/// You were in the file meanwhile, and its edits are for you to save.
#[test]
fn save_in_the_palette_doesnt_write_a_file_of_the_window_you_were_in() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (&panes.app, panes.get("one").window);
        to_front(cx, main);
        cx.simulate_keystrokes(main, PALETTE);
        to_front(cx, own);
        open_a_file(cx, app, panes.get("four"));
        cx.simulate_input(own, "typed ");
        let mut saved_in = |window| {
            to_front(cx, window);
            cx.simulate_keystrokes(window, "ctrl-s");
            cx.run_until_parked();
            file_near(cx, panes, "four")
        };
        assert_eq!(saved_in(main), "notes\n");
        assert_eq!(saved_in(own), "typed notes\n");
    });
}

/// Open the palette and leave it again. It had the keyboard, and it's gone.
fn open_and_close_a_box(cx: &mut TestAppContext, main: AnyWindowHandle, panes: &Panes) {
    let open = |cx: &TestAppContext| panes.app.read_with(cx, |app, _| app.show_search_palette);
    cx.simulate_keystrokes(main, PALETTE);
    assert!(open(cx));
    cx.simulate_keystrokes(main, "escape");
    assert!(!open(cx));
}

/// Escape closes it, also from one of its buttons.
#[test]
fn a_pane_is_typed_in_again_after_its_search() {
    for on_a_button in [false, true] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            cx.simulate_keystrokes(main, SEARCH);
            if on_a_button {
                let field = focused(cx, main);
                cx.simulate_keystrokes(main, "tab");
                assert_ne!(focused(cx, main), field, "Tab stayed in the field");
            }
            cx.simulate_keystrokes(main, "escape");
            assert!(panes.app.read_with(cx, |app, _| app.term_search.is_none()));
            assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
        });
    }
}

/// Its search bar stays in the main window.
#[test]
fn the_pane_beside_one_that_popped_out_is_typed_in_after_the_search() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, SEARCH);
        pop_out(cx, &panes.app, main, panes.get("two").iid);
        to_front(cx, main);
        let searching =
            |cx: &TestAppContext| panes.app.read_with(cx, |app, _| app.term_search.is_some());
        assert!(searching(cx));
        cx.simulate_keystrokes(main, "escape");
        assert!(!searching(cx));
        assert_eq!(panes.look(cx, main), "active: one, typed in: one, closed: ");
    });
}

/// It asks in the popped-out window. You leave it open and go on in the main one.
#[test]
fn a_question_in_a_popped_out_window_keeps_the_keyboard_from_no_other_pane() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, two) = (panes.app.clone(), panes.get("two").iid);
        pop_out(cx, &app, main, two);
        app.update(cx, |app, cx| {
            let close = ConfirmAction::CloseBatch(vec![two]);
            app.request_confirm("Close terminals?", "", "Close", close, cx);
        });
        to_front(cx, main);
        pick(cx, panes, "one");
        for keys in [SEARCH, "escape"] {
            cx.simulate_keystrokes(main, keys);
        }
        assert!(app.read_with(cx, |app, _| app.confirm.is_some()));
        assert_eq!(panes.look(cx, main), "active: one, typed in: one, closed: ");
    });
}

/// What you type for it must not run in the shell you opened it from.
#[test]
fn a_search_from_a_projects_own_window_is_typed_in_no_pane() {
    in_its_own_window(|cx, own, panes| {
        cx.simulate_keystrokes(own, SEARCH);
        assert!(panes.app.read_with(cx, |app, _| app.term_search.is_some()));
        let searching = panes.look(cx, own);
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(
            [searching, panes.closed(cx)],
            ["active: four, typed in: none, closed: ", "closed: four"]
        );
    });
}

/// An editor is a text field itself. This one didn't go by itself.
#[test]
fn closing_an_editor_leaves_the_keyboard_to_the_pane_beside_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        open_a_file(cx, &panes.app, panes.get("two"));
        cx.simulate_keystrokes(main, CLOSE_PANE);
        let look = panes.look(cx, main);
        assert!(!look.contains("typed in: none"), "{look}");
    });
}

/// You leave Run task from its Cancel button and go on in the search bar, which is still
/// there. It must not run in the shell.
#[test]
fn a_search_under_run_task_is_typed_in_no_pane_after_its_cancel_button() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, two) = (panes.app.clone(), panes.get("two"));
        cx.simulate_input(main, "half a prompt");
        cx.simulate_keystrokes(main, SEARCH);
        cx.simulate_input(main, "half a que");
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| open_run_task(app, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        for keys in ["tab", "escape"] {
            cx.simulate_keystrokes(main, keys);
        }
        assert!(app.read_with(cx, |app, _| app.term_search.is_some()
            && !app.show_run_dialog));
        let before = two.session.input_rev();
        cx.simulate_input(main, "ry");
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(two.session.input_rev(), before, "it got the search");
    });
}

/// You are in `stays` and write the message for `ends`, whose program ends before you
/// are done. Its dialog goes, also when you have just opened the palette over it, or are
/// away in another program. Or you open and close the palette after it.
fn typed_after_the_auto_message(
    cx: &mut TestAppContext,
    main: AnyWindowHandle,
    panes: &Panes,
    [stays, ends]: [&str; 2],
    then: &str,
) -> bool {
    pick(cx, panes, stays);
    let (on, ends, app) = (panes.get(stays), panes.get(ends), panes.app.clone());
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.open_auto_message_popup(ends.iid, window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let before = on.session.input_rev();
    cx.simulate_input(on.window, "half a sen");
    match then {
        "palette over it" => {
            cx.simulate_keystrokes(on.window, PALETTE);
            assert!(app.read_with(cx, |app, _| app.show_search_palette));
        }
        "away" => {
            VisualTestContext::from_window(on.window, cx).deactivate_window();
            cx.run_until_parked();
            let here = cx.update_window(on.window, |_, window, _| window.is_window_active());
            assert!(!here.unwrap());
        }
        _ => {}
    }
    app.update(cx, |app, cx| app.close_instance(ends.iid, cx));
    cx.run_until_parked();
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| app.tick(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| app.auto_message_popup.is_none()));
    match then {
        "palette over it" => cx.simulate_keystrokes(main, "escape"),
        "palette after it" => open_and_close_a_box(cx, main, panes),
        "away" => to_front(cx, on.window),
        _ => {}
    }
    assert!(!app.read_with(cx, |app, _| app.show_search_palette));
    cx.simulate_input(on.window, "tence");
    cx.simulate_keystrokes(on.window, "enter");
    on.session.input_rev() != before
}

#[test]
fn the_message_for_a_pane_that_ends_is_typed_in_no_other_one() {
    let mut typed = Vec::new();
    for then in ["write on", "palette over it", "palette after it", "away"] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let after = typed_after_the_auto_message(cx, main, panes, ["two", "one"], then);
            typed.push(after);
        });
    }
    in_its_own_window(|cx, _, panes| {
        let main = panes.get("one").window;
        let after = typed_after_the_auto_message(cx, main, panes, ["four", "three"], "write on");
        typed.push(after);
    });
    assert_eq!(typed, [false; 5]);
}

/// You wrote the message for "one" and are on a button of its dialog when "one" ends. The
/// Enter was for that button. It must not send what is half written in "two".
#[test]
fn an_enter_for_the_message_of_a_pane_that_ends_sends_nothing_in_another_one() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, one, two) = (panes.app.clone(), panes.get("one"), panes.get("two"));
        cx.simulate_input(main, "half a prompt");
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_auto_message_popup(one.iid, window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
        let field = focused(cx, main);
        for keys in ["tab", "tab"] {
            cx.simulate_keystrokes(main, keys);
        }
        assert_ne!(focused(cx, main), field, "Tab stayed in the field");
        app.update(cx, |app, cx| app.close_instance(one.iid, cx));
        cx.run_until_parked();
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.tick(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        assert!(app.read_with(cx, |app, _| app.auto_message_popup.is_none()));
        let before = two.session.input_rev();
        cx.simulate_keystrokes(main, "enter");
        assert_eq!(two.session.input_rev(), before, "it got the Enter");
    });
}

/// You write the message for pane `name`, and muxel launches that one again after a
/// lost connection. Its dialog goes with the old terminal. What is typed in once the
/// new one is there, if you write on, close the palette you had just opened over it, or
/// pick the pane before that.
fn typed_after_its_pane_reconnects(
    cx: &mut TestAppContext,
    main: AnyWindowHandle,
    panes: &Panes,
    name: &str,
    then: &str,
) -> String {
    let (on, app) = (panes.get(name), panes.app.clone());
    pick(cx, panes, name);
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.open_auto_message_popup(on.iid, window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.simulate_input(on.window, "half a sen");
    if then == "close the palette" {
        cx.simulate_keystrokes(on.window, PALETTE);
        assert!(app.read_with(cx, |app, _| app.show_search_palette));
    }
    end(cx, panes, name);
    // As the status tick does for a Claude pane.
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.terminals.remove(&on.iid);
            app.spawn_terminal_deferred(on.iid, TerminalLaunchReason::Recovery, window, cx);
            app.tick(window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| app.auto_message_popup.is_none()));
    match then {
        "close the palette" => cx.simulate_keystrokes(main, "escape"),
        "pick it" => pick(cx, panes, name),
        _ => {}
    }
    assert!(!app.read_with(cx, |app, _| app.show_search_palette));
    wait_until_launched(cx, panes, name);
    panes.look(cx, on.window)
}

#[test]
fn the_message_for_a_pane_that_reconnects_isnt_typed_in_it() {
    let mut seen = Vec::new();
    for then in ["write on", "close the palette", "pick it"] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let after = typed_after_its_pane_reconnects(cx, main, panes, "two", then);
            seen.push((then, after));
        });
    }
    for then in ["write on", "pick it"] {
        in_its_own_window(|cx, _, panes| {
            let main = panes.get("one").window;
            let after = typed_after_its_pane_reconnects(cx, main, panes, "four", then);
            seen.push((then, after));
        });
    }
    let after = [
        ("write on", "active: two, typed in: none, closed: "),
        ("close the palette", "active: two, typed in: none, closed: "),
        ("pick it", "active: two, typed in: two, closed: "),
        ("write on", "active: four, typed in: none, closed: "),
        ("pick it", "active: four, typed in: four, closed: "),
    ];
    assert_eq!(seen, after.map(|(then, after)| (then, after.to_string())));
}

/// You picked another one there, which is still being launched. The one you left
/// doesn't get the keyboard back.
#[test]
fn a_pane_picked_behind_the_dashboard_is_the_active_one_after_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let one = panes.get("one");
        cx.simulate_keystrokes(main, DASHBOARD);
        let app = panes.app.clone();
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                one.session.kill();
                app.terminals.remove(&one.iid);
                app.focus_instance(one.iid, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(main, DASHBOARD);
        assert!(!app.read_with(cx, |app, _| app.main_panes_covered()));
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: "
        );
    });
}

/// Close pane `goes`, with a dialog about `stays` over the panes, and see what is
/// typed in behind it and after it. So it is when the close asks what to do with
/// the files.
fn behind_a_dialog(cx: &mut TestAppContext, panes: &Panes, goes: &str, stays: &str) -> [String; 2] {
    let window = panes.get(goes).window;
    let [goes, stays] = [goes, stays].map(|name| panes.get(name).iid);
    let app = panes.app.clone();
    app.update(cx, |app, cx| {
        app.request_close_instance(goes, cx);
        let close = ConfirmAction::CloseBatch(vec![stays]);
        app.request_confirm("Close terminals?", "", "Close", close, cx);
    });
    cx.run_until_parked();
    let asked = panes.look(cx, window);
    app.update(cx, |app, cx| {
        app.confirm = None;
        cx.notify();
    });
    cx.run_until_parked();
    [asked, panes.look(cx, window)]
}

#[test]
fn a_pane_behind_a_dialog_is_typed_in_once_that_is_gone() {
    in_the_main_window(&[&["one"], &["two"]], |cx, _, panes| {
        assert_eq!(
            behind_a_dialog(cx, panes, "two", "one"),
            [
                "active: one, typed in: none, closed: two",
                "active: one, typed in: one, closed: two"
            ]
        );
    });
}

#[test]
fn a_pane_behind_a_dialog_in_a_projects_own_window_is_typed_in_once_that_is_gone() {
    in_its_own_window(|cx, _, panes| {
        assert_eq!(
            behind_a_dialog(cx, panes, "four", "three"),
            [
                "active: three, typed in: none, closed: four",
                "active: three, typed in: three, closed: four"
            ]
        );
    });
}

fn wait_until(cx: &mut TestAppContext, panes: &Panes, done: impl Fn(&MuxelApp, &App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !panes.app.read_with(cx, |app, cx| done(app, cx)) {
        assert!(Instant::now() < deadline, "it never came to that");
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The program in pane `name` ends.
fn end(cx: &mut TestAppContext, panes: &Panes, name: &str) {
    let on = panes.get(name);
    on.session.kill();
    wait_until(cx, panes, |app, cx| {
        app.terminals[&on.iid].read(cx).exited()
    });
}

/// Until pane `name` shows what a program that was launched again prints.
fn wait_until_launched(cx: &mut TestAppContext, panes: &Panes, name: &str) {
    let on = panes.get(name);
    wait_until(cx, panes, |app, cx| {
        app.terminals.get(&on.iid).is_some_and(|view| {
            let view = view.read(cx);
            !Arc::ptr_eq(view.session(), &on.session) && view.has_visible_content()
        })
    });
}

#[test]
fn host_connect_returns_the_keyboard_after_enter_in_the_password_box() {
    for (cut_off, expected) in [
        (false, "active: one, typed in: one, closed: "),
        (true, "active: one, typed in: none, closed: "),
    ] {
        in_the_main_window(&[&["one"]], |cx, main, panes| {
            let one = panes.get("one");
            cx.update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    one.session.kill();
                    app.terminals.remove(&one.iid);
                    app.focus_instance(one.iid, window, cx);
                    if cut_off {
                        app.cut_off_typing(window, cx);
                    }
                    // Enter starts the project's deferred launch, here a local shell.
                    let action = PasswordAction::Connect(one.pid);
                    app.prompt_password(Uuid::new_v4(), action, window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
            cx.simulate_keystrokes(main, "p w enter");
            cx.run_until_parked();
            cx.update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    assert!(app.password_prompt.is_none());
                    app.focus_after_connect(one.pid, window, cx);
                })
            })
            .unwrap();
            wait_until_launched(cx, panes, "one");
            assert_eq!(panes.look(cx, main), expected);
        });
    }
}

/// A host answered after the person had already picked a tab or opened the palette.
#[test]
fn host_connect_keeps_the_picked_tab_and_the_palette() {
    for palette in [false, true] {
        in_the_main_window(&[&["one", "two"]], |cx, main, panes| {
            let two = panes.get("two");
            if palette {
                cx.simulate_keystrokes(main, PALETTE);
            }
            let before = focused(cx, main);
            cx.update_window(main, |_, window, cx| {
                panes
                    .app
                    .update(cx, |app, cx| app.focus_after_connect(two.pid, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(focused(cx, main), before);
            if palette {
                cx.simulate_keystrokes(main, "escape");
            }
            assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
        });
    }
}

#[test]
fn host_connect_keeps_the_file_picked_before_its_view_is_ready() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        let (app, one) = (&panes.app, panes.get("one"));
        open_a_file(cx, app, one);
        let file = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let file = app.active_instance.unwrap();
                    app.editors.remove(&file).unwrap();
                    app.focus_instance(file, window, cx);
                    app.spawn_project_terminals_deferred(one.pid, cx);
                    app.focus_after_connect(one.pid, window, cx);
                    file
                })
            })
            .unwrap();
        wait_until(cx, panes, |app, _| app.editors.contains_key(&file));
        cx.run_until_parked();
        let editor = app.read_with(cx, |app, cx| app.editors[&file].read(cx).focus_handle(cx));
        assert_eq!(focused(cx, main), Some(editor));
    });
}

/// The toolbar acts on the active pane, even when the shortcut can't see it.
#[test]
fn host_connect_leaves_the_toolbar_close_button_on_the_visible_project() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let hidden = cx
            .update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let pid = add_project(app, main, "other");
                    let local = app.sync_capture(pid, 1).unwrap();
                    let hidden = pane(app, pid, None);
                    let remote = app.sync_capture(pid, 2).unwrap();
                    app.pull_remote_layout(pid, local, remote, window, cx);
                    app.focus_after_connect(pid, window, cx);
                    hidden
                })
            })
            .unwrap();
        cx.run_until_parked();
        let button = drawn_in(cx, main, "toolbar-close".into()).center();
        press(cx, panes.get("two"), button, MouseButton::Left);
        assert!(panes.app.read_with(cx, |app, _| {
            app.workspace.instance(hidden).is_some() && !app.is_closing(hidden)
        }));
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: one, closed: two"
        );
    });
}

#[test]
fn host_connect_attaches_an_agent_without_selecting_it() {
    for shown in [true, false] {
        // Stop at session discovery, before a real SSH client could start.
        let probes = Probes::install();
        in_the_main_window(&[&["one", "two"]], |cx, main, panes| {
            cx.update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let pid = if shown {
                        panes.get("one").pid
                    } else {
                        add_project(app, main, "other")
                    };
                    let host = RemoteHost::new("fixture", "unused.invalid");
                    let project = app.workspace.project_mut(pid).unwrap();
                    let before = project.instances().len();
                    project.remote = Some(RemoteRef {
                        host_id: host.id,
                        remote_root: "/srv/app".into(),
                    });
                    app.remotes.push(host);
                    app.remote_branch_poll_inflight = true;
                    let session = RemoteSession {
                        name: "muxel_app_0123abcd".into(),
                        socket: Socket::Default,
                        path: "/srv/app".into(),
                        command: "bash".into(),
                        title: String::new(),
                    };
                    app.adopt_remote_sessions(pid, &[session], window, cx);
                    app.focus_after_connect(pid, window, cx);
                    assert_eq!(
                        app.workspace.project(pid).unwrap().instances().len(),
                        before + 1
                    );
                })
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(probes.count(), 1);
            assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
        });
    }
}

#[test]
fn host_connect_in_a_window_behind_an_empty_project_leaves_no_pane_active() {
    in_its_own_window(|cx, own, panes| {
        let main = panes.get("one").window;
        let four = panes.get("four");
        cx.update_window(main, |_, window, cx| {
            panes.app.update(cx, |app, cx| {
                let empty = add_project(app, main, "empty");
                app.select_project(empty, window, cx);
            })
        })
        .unwrap();
        to_front(cx, main);
        cx.update_window(own, |_, window, cx| {
            panes.app.update(cx, |app, cx| {
                let pid = four.pid;
                let [local, remote] = [1, 2].map(|at| app.sync_capture(pid, at).unwrap());
                app.pull_remote_layout(pid, local, remote, window, cx);
                app.focus_after_connect(pid, window, cx);
                reconnect_to_its_host(app, four.iid, window, cx);
            })
        })
        .unwrap();
        wait_until_launched(cx, panes, "four");
        cx.simulate_keystrokes(main, CLOSE_PANE);
        assert_eq!(
            panes.look(cx, main),
            "active: none, typed in: none, closed: "
        );
    });
}

#[test]
fn host_connect_doesnt_pass_typing_to_a_pane_beside_a_popout() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let one = panes.get("one");
        panes.app.update(cx, |app, _| {
            one.session.kill();
            app.terminals.remove(&one.iid);
        });
        click_beside_the_panes(cx, main, panes);
        pop_out(cx, &panes.app, main, panes.get("two").iid);
        to_front(cx, main);
        cx.update_window(main, |_, window, cx| {
            panes.app.update(cx, |app, cx| {
                app.spawn_project_terminals_deferred(one.pid, cx);
                app.focus_after_connect(one.pid, window, cx);
            })
        })
        .unwrap();
        wait_until_launched(cx, panes, "one");
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: "
        );
    });
}

#[test]
fn host_connect_replaces_a_missing_selection_but_doesnt_redirect_typing() {
    for (typing, expected) in [
        (false, "active: one, typed in: one, closed: two"),
        (true, "active: one, typed in: none, closed: two"),
    ] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let two = panes.get("two");
            if !typing {
                panes.app.update(cx, |app, _| {
                    two.session.kill();
                    app.terminals.remove(&two.iid);
                });
                pick(cx, panes, "two");
            }
            cx.update_window(main, |_, window, cx| {
                panes.app.update(cx, |app, cx| {
                    let [local, mut remote] =
                        [1, 2].map(|at| app.sync_capture(two.pid, at).unwrap());
                    assert!(muxel_core::remove(&mut remote.layout, two.iid));
                    remote.instances.retain(|pane| pane.id != two.iid);
                    app.pull_remote_layout(two.pid, local, remote, window, cx);
                    app.spawn_project_terminals_now(two.pid, window, cx);
                    app.focus_after_connect(two.pid, window, cx);
                })
            })
            .unwrap();
            wait_until_launched(cx, panes, "one");
            assert_eq!(panes.look(cx, main), expected);
        });
    }
}

/// The program in the pane that has the keyboard ends, `launch` starts it again,
/// and someone goes on typing.
fn typed_after(launch: fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>)) -> String {
    let mut seen = String::new();
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        end(cx, panes, "two");
        let (app, two) = (panes.app.clone(), panes.get("two").iid);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| launch(app, two, window, cx))
        })
        .unwrap();
        wait_until_launched(cx, panes, "two");
        seen = panes.look(cx, main);
    });
    seen
}

/// As `resolve_remote_tmux_owner` goes on for a pane on a host, once that has named
/// its session. The ended terminal is on screen until the new one is there.
fn reconnect_to_its_host(
    app: &mut MuxelApp,
    iid: Uuid,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    let reason = TerminalLaunchReason::Recovery;
    app.next_terminal_launch_token += 1;
    let token = app.next_terminal_launch_token;
    app.terminal_launching.insert(
        iid,
        LaunchTicket {
            token,
            reason,
            since: Instant::now(),
            startup: None,
            pending_startup: None,
            suppress_startup: false,
        },
    );
    app.spawn_reserved_terminal_deferred(iid, token, reason, window, cx);
}

#[test]
fn a_pane_that_was_restarted_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| app.restart_agent(iid, window, cx));
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}

/// From the menu of its row in the sidebar of the main window. That one gets no letters any
/// more, also where a desktop keeps it in front.
#[test]
fn a_copy_of_a_pane_in_another_window_is_typed_in_there() {
    in_its_own_window(|cx, own, panes| {
        let (app, two, four) = (panes.app.clone(), panes.get("two"), panes.get("four"));
        let main = two.window;
        to_front(cx, main);
        let row = drawn_in(cx, main, format!("inst-row-{}", four.iid.simple()));
        open_a_menu(cx, two, row.center(), MouseButton::Right);
        for keys in ["up", "up", "enter"] {
            cx.simulate_keystrokes(main, keys);
        }
        let front = cx.update(|cx| cx.active_window()).unwrap();
        // The copy has no name here.
        assert_eq!(
            panes.look(cx, front),
            "active: none, typed in: none, closed: "
        );
        let copy = app.read_with(cx, |app, cx| {
            let view = &app.terminals[&app.active_instance.unwrap()];
            view.read(cx).focus_handle(cx)
        });
        assert_eq!((front, focused(cx, own)), (own, Some(copy)));
        assert_eq!(
            panes.look(cx, main),
            "active: none, typed in: none, closed: "
        );
    });
}

/// The palette is in the main window, where you were writing a commit message. You write on.
#[test]
fn an_agent_in_another_window_restarted_from_the_palette_leaves_you_in_your_text_field() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (panes.app.clone(), panes.get("one").window);
        to_front(cx, main);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| a_commit_message(app, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_input(main, "half");
        to_front(cx, own);
        let sent = || ["one", "two"].map(|name| panes.get(name).session.input_rev());
        let before = sent();
        cx.simulate_keystrokes(own, PALETTE);
        cx.simulate_input(main, "restart agent");
        cx.simulate_keystrokes(main, "enter");
        cx.simulate_input(main, " of it");
        assert_eq!(sent(), before, "an agent got the rest");
        let (written, restarted) = app.read_with(cx, |app, cx| {
            let four = panes.get("four");
            let view = app.terminals[&four.iid].read(cx);
            assert!(!Arc::ptr_eq(view.session(), &four.session));
            let message = app.git_diff_commit_input.read(cx).value().to_string();
            (message, view.focus_handle(cx))
        });
        assert_eq!(written, "half of it");
        assert_eq!(focused(cx, own), Some(restarted));
    });
}

/// From the sidebar of the main window, also when it has a pane already.
#[test]
fn every_startup_agent_of_a_project_in_its_own_window_starts() {
    for has in [0, 1] {
        in_the_main_window(&[&["one"]], |cx, main, panes| {
            let app = panes.app.clone();
            let other = app.update(cx, |app, _| add_project(app, main, "second window"));
            open_its_own_window(cx, &app, main, other);
            to_front(cx, main);
            let shown = cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    for _ in 0..has {
                        pane(app, other, None);
                    }
                    let agent = StartupAgent {
                        preset_id: Some(app.presets[0].id),
                        use_worktree: false,
                    };
                    let project = app.workspace.project_mut(other).unwrap();
                    project.startup = vec![agent.clone(), agent];
                    app.launch_project_startup(other, window, cx);
                    app.workspace.project(other).unwrap().instances().len()
                })
            });
            assert_eq!(shown.unwrap(), has + 2);
        });
    }
}

/// You dictate in the window of "three" and "four", and go back to the main one meanwhile.
#[test]
fn a_shortcut_for_another_pane_goes_by_the_window_you_press_it_in() {
    type Groups = [&'static [&'static str]];
    let beside: [&Groups; 2] = [&[&["one"], &["two"]], &[&["three"], &["four"]]];
    let tabs: [&Groups; 2] = [&[&["one", "two"]], &[&["three", "four"]]];
    for (keys, [here, there]) in [("ctrl-alt-left", beside), ("alt-1", tabs)] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let mut panes = Panes {
                app: app.clone(),
                all: Vec::new(),
            };
            let [shown, other] = ["main window", "second window"]
                .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
            panes.fill(cx, main, shown, here);
            let own = open_its_own_window(cx, &app, main, other);
            panes.fill(cx, own, other, there);
            dictate(cx, &app);
            to_front(cx, main);
            cx.simulate_keystrokes(main, keys);
            assert_eq!(
                panes.look(cx, main),
                "active: one, typed in: one, closed: ",
                "{keys}"
            );
            let last = app.read_with(cx, |app, _| {
                app.workspace.project(other).unwrap().last_focused_instance
            });
            assert_eq!(last, Some(panes.get("four").iid), "{keys}");
        });
    }
}

/// From its worktree in the sidebar of the main window, where a command waits for its Enter.
#[test]
fn a_review_started_in_another_window_is_typed_in_there() {
    in_its_own_window(|cx, own, panes| {
        let (app, two, four) = (panes.app.clone(), panes.get("two"), panes.get("four"));
        to_front(cx, two.window);
        cx.simulate_input(two.window, "echo two");
        cx.update_window(two.window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let (review, worktree) = (Uuid::new_v4(), Uuid::new_v4());
                app.runners = vec![Runner {
                    id: review,
                    name: "Review".into(),
                    prompt: "Review".into(),
                    preset_id: None,
                    auto_mode_presses: 0,
                    placement: muxel_core::RunnerPlacement::default(),
                    require_input: false,
                }];
                let path = app.workspace.project(four.pid).unwrap().root_path.clone();
                app.workspace.add_worktree(Worktree {
                    id: worktree,
                    project_id: four.pid,
                    name: "reviewed".into(),
                    path,
                    branch: "muxel/reviewed-keyboard-test".into(),
                    color: 0,
                    detached: false,
                    base: None,
                });
                app.workspace.instance_mut(four.iid).unwrap().worktree_id = Some(worktree);
                app.run_runner_in_worktree(review, worktree, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let front = cx.update(|cx| cx.active_window()).unwrap();
        let before = two.session.input_rev();
        cx.simulate_keystrokes(front, "enter");
        assert_eq!(two.session.input_rev(), before, "it got the Enter");
        assert!(front == own);
        let active = app.read_with(cx, |app, _| {
            let shown = app.workspace.project(four.pid).unwrap().instances();
            assert_eq!(shown.len(), 3);
            app.active_instance
        });
        // The agent has no name here.
        assert!(!panes.all.iter().any(|(_, on)| Some(on.iid) == active));
    });
}

/// The main window shows the new project, and stays behind. What you type next can be for
/// its agent, so the pane you were in doesn't get it.
#[test]
fn a_project_added_behind_a_projects_own_window_leaves_its_typing_to_no_pane() {
    in_its_own_window(|cx, own, panes| {
        let app = panes.app.clone();
        cx.update_window(own, |_, window, cx| {
            app.update(cx, |app, cx| {
                let shown = app.workspace.project(panes.get("four").pid).unwrap();
                let folder = shown.root_path.join("added");
                std::fs::create_dir_all(&folder).unwrap();
                app.create_project_at(folder, "added".into(), window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            panes.look(cx, own),
            "active: four, typed in: none, closed: "
        );
        cx.simulate_keystrokes(own, CLOSE_PANE);
        assert_eq!(panes.closed(cx), "closed: four");
    });
}

/// Its last pane was closed before the project was removed, so the layout saved in the folder
/// has none. Another computer can open one there while muxel still waits to save yours.
#[test]
fn a_folder_added_again_keeps_its_panes_when_you_come_back_to_it() {
    for opened_elsewhere in [false, true] {
        in_the_main_window(&[&["one"]], |cx, main, panes| {
            let (app, first) = (&panes.app, panes.get("one").pid);
            let folder = app.read_with(cx, |app, _| {
                app.workspace
                    .project(first)
                    .unwrap()
                    .root_path
                    .join("again")
            });
            std::fs::create_dir_all(folder.join(".muxel")).unwrap();
            let save = |pane: Option<Instance>, revision: u64| {
                let mut project = Project::new("again", &folder);
                let mut workspace = Workspace::default();
                if let Some(pane) = pane {
                    project.layout = Some(PaneNode::leaf(pane.id));
                    workspace.add_instance(pane);
                }
                let layout = RemoteLayout::capture(&project, &workspace, revision);
                std::fs::write(folder.join(".muxel/workspace.json"), layout.to_json()).unwrap();
            };
            save(None, 50);

            let again = cx
                .update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        // Layouts are saved with tmux on. The agent runs without it here.
                        (app.use_tmux, app.tmux_available) = (true, false);
                        app.create_project_at(folder.clone(), "again".into(), window, cx)
                    })
                })
                .unwrap();
            cx.run_until_parked();
            let agent = app.read_with(cx, |app, _| app.active_instance.unwrap());
            wait_until(cx, panes, |app, _| app.terminals.contains_key(&agent));
            let session = app.read_with(cx, |app, cx| {
                app.terminals[&agent].read(cx).session().clone()
            });
            let file = cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (near, focus) = (ResourceOrigin::Pane(agent), OpenFocus::Focus);
                    let path = Some(text_file(app, again, "notes.txt"));
                    app.open_editor_at(again, path, near, focus, window, cx)
                })
            });
            let file = file.unwrap().unwrap();
            cx.run_until_parked();
            cx.simulate_input(main, "typed ");

            let mut other = Instance::shell(again);
            (other.program, other.literal_argv) = (Some("cmd.exe".into()), true);
            other.args = WAIT.map(String::from).into();
            let theirs = other.id;
            if opened_elsewhere {
                // The first tick sees your panes, and a later one saves them.
                let tick = |cx: &mut TestAppContext| {
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| app.tick_remote_sync(window, cx))
                    })
                    .unwrap();
                    cx.run_until_parked();
                };
                tick(cx);
                save(Some(other), u64::from(u32::MAX));
                app.update(cx, |app, _| {
                    let due = app.remote_push_due.get_mut(&again);
                    *due.expect("nothing to save") = Instant::now();
                });
                tick(cx);
            }
            for shown in [first, again] {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| app.select_project(shown, window, cx))
                })
                .unwrap();
                cx.run_until_parked();
            }
            app.read_with(cx, |app, cx| {
                let runs = app.terminals.get(&agent).is_some_and(|view| {
                    let view = view.read(cx);
                    Arc::ptr_eq(view.session(), &session) && !view.exited()
                });
                let text = app.editors.get(&file).map(|file| file.read(cx).text(cx));
                let expected = (true, Some("typed notes\n"));
                let left = (runs, text.as_deref());
                assert_eq!(left, expected, "opened elsewhere: {opened_elsewhere}");
                let panes = app.workspace.project(again).unwrap().instances();
                assert_eq!(panes.contains(&theirs), opened_elsewhere);
            });
        });
    }
}

/// It showed an empty project since muxel started.
#[test]
fn a_file_that_comes_back_to_a_main_window_nobody_was_in_is_typed_in_and_saved_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, other] = ["main window", "second window"]
            .map(|name| app.update(cx, |app, _| add_project(app, main, name)));
        let own = open_its_own_window(cx, &app, main, other);
        let file = cx.update_window(own, |_, window, cx| {
            app.update(cx, |app, cx| {
                let file = text_file(app, other, "notes.txt");
                let (near, focus) = (ResourceOrigin::Chrome { near: None }, OpenFocus::Focus);
                app.open_editor_at(other, Some(file.clone()), near, focus, window, cx);
                file
            })
        });
        to_front(cx, own);
        cx.simulate_input(own, "here ");
        assert_eq!(focused(cx, main), None);
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, main);
        cx.simulate_input(main, "and there ");
        cx.simulate_keystrokes(main, "ctrl-s");
        cx.run_until_parked();
        let saved = std::fs::read_to_string(file.unwrap()).unwrap();
        assert!(saved.contains("here and there "), "{saved}");
    });
}

/// As for a Claude pane, whose ended terminal goes first. Tab would take the keyboard
/// to a button there, and the next Enter would press it. The same after a click beside
/// the panes meanwhile.
#[test]
fn tab_leaves_the_keyboard_to_a_pane_that_reconnects_in_a_projects_own_window() {
    for click in [false, true] {
        in_its_own_window(|cx, own, panes| {
            end(cx, panes, "four");
            let (app, four) = (panes.app.clone(), panes.get("four").iid);
            cx.update_window(own, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.terminals.remove(&four);
                    app.spawn_terminal_deferred(four, TerminalLaunchReason::Recovery, window, cx);
                    // The status tick notifies after scheduling recovery. The
                    // window must draw the empty pane before Tab reaches it.
                    cx.notify();
                })
            })
            .unwrap();
            cx.run_until_parked();
            if click {
                click_beside_the_panes(cx, own, panes);
            }
            assert!(app.read_with(cx, |app, _| app.terminal_launching.contains_key(&four)));
            for keys in ["tab", "enter"] {
                cx.simulate_keystrokes(own, keys);
            }
            wait_until_launched(cx, panes, "four");
            assert_eq!(
                panes.look(cx, own),
                "active: four, typed in: four, closed: "
            );
        });
    }
}

/// As the status tick does for a local tmux pane.
#[test]
fn a_pane_that_reconnected_by_itself_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| app.spawn_terminal(iid, window, cx));
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}

#[test]
fn a_pane_on_a_host_that_reconnected_by_itself_is_still_typed_in() {
    let seen = typed_after(reconnect_to_its_host);
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}

/// The host was away. "two" had ended there, and "one" is back a moment later.
#[test]
fn a_pane_that_reconnects_doesnt_get_the_typing_of_one_that_went() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        end(cx, panes, "one");
        let app = panes.app.clone();
        let [one, two] = ["one", "two"].map(|name| panes.get(name).iid);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                reconnect_to_its_host(app, one, window, cx);
                app.close_instance(two, cx);
            })
        })
        .unwrap();
        wait_until_launched(cx, panes, "one");
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: two"
        );
    });
}

fn restart_on_host(cx: &mut TestAppContext, panes: &Panes) -> RemoteRestartCompletion {
    let two = panes.get("two");
    let restart = panes.app.update(cx, |app, _| {
        let instance = app.workspace.instance(two.iid).unwrap().clone();
        RemoteRestartCompletion {
            instance: two.iid,
            project: two.pid,
            workspace: app.current_workspace,
            token: app.terminal_restarts.begin(&instance).unwrap(),
            owner_generation: app.terminal_restarts.owner_generation(two.iid),
            host: "test host".into(),
            session: "test session".into(),
            killed: Ok(()),
            asker: None,
        }
    });
    // As the restart does when it's asked for.
    pick(cx, panes, "two");
    restart
}

#[test]
fn host_connect_leaves_the_palette_alone_when_a_restart_finishes() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let restart = restart_on_host(cx, panes);
        cx.simulate_keystrokes(main, PALETTE);
        let before = focused(cx, main);
        MuxelApp::complete_remote_restart(&panes.app.downgrade(), restart, cx);
        wait_until_launched(cx, panes, "two");
        assert_eq!(focused(cx, main), before);
        cx.simulate_keystrokes(main, "escape");
        assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
    });
}

/// "two" is restarted on its host, which takes a while. You go on in "one"
/// meanwhile, and that ends.
#[test]
fn a_pane_restarted_on_its_host_doesnt_get_the_typing_of_one_that_went() {
    for (goes_on, expected) in [
        (false, "active: two, typed in: two, closed: "),
        (true, "active: two, typed in: none, closed: one"),
    ] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let app = panes.app.clone();
            let one = panes.get("one");
            let restart = restart_on_host(cx, panes);
            if goes_on {
                pick(cx, panes, "one");
                app.update(cx, |app, cx| app.close_instance(one.iid, cx));
                cx.run_until_parked();
            }
            MuxelApp::complete_remote_restart(&app.downgrade(), restart, cx);
            wait_until_launched(cx, panes, "two");
            assert_eq!(panes.look(cx, main), expected);
        });
    }
}

/// As for a Claude pane, whose ended terminal goes before its conversation is
/// looked up. No terminal is there to have the keyboard until the new one is.
#[test]
fn a_claude_pane_that_reconnected_by_itself_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| {
        app.terminals.remove(&iid);
        app.spawn_terminal_deferred(iid, TerminalLaunchReason::Recovery, window, cx);
        cx.notify();
    });
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}
