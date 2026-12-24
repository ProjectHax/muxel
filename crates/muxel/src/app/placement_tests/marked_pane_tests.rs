//! One pane is shown as the active one. What is typed goes to it, and Close pane
//! closes it, also after a pane beside it closed.

use super::super::ConfirmAction;
use super::super::popout_lifecycle_tests::with_visual_app;
use super::{MuxelApp, OnTerminal, add_project, live_terminal, to_front};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Entity, Focusable, Modifiers, MouseButton,
    Pixels, Point, TestAppContext, VisualTestContext, Window, px, size,
};
use muxel_core::{PaneNode, SplitDirection, TerminalLaunchReason, add_tab, split};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const CLOSE_PANE: &str = "ctrl-shift-w";
const DASHBOARD: &str = "ctrl-shift-e";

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

    fn closed(&self, cx: &mut TestAppContext) -> String {
        let closed: Vec<_> = self.app.read_with(cx, |app, _| {
            let gone = |iid| app.is_closing(iid) || app.workspace.instance(iid).is_none();
            let all = self.all.iter().filter(|(_, on)| gone(on.iid));
            all.map(|(name, _)| *name).collect()
        });
        format!("closed: {}", closed.join(" "))
    }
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
    cx.update_window(main, |_, window, cx| {
        let display = cx.displays().into_iter().next().expect("a test display");
        app.update(cx, |app, cx| {
            app.open_project_on_monitor(other, display.id(), display.uuid().unwrap(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let own = app.read_with(cx, |app, _| app.secondary_windows[0].handle);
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

/// As a click beside the panes does.
fn click_beside_the_panes(cx: &mut TestAppContext, window: AnyWindowHandle, panes: &Panes) {
    cx.update_window(window, |_, window, cx| {
        let app = panes.app.read(cx);
        let here = window.window_handle();
        let own = app.secondary_windows.iter().find(|own| own.handle == here);
        let root = own.map_or(&app.focus_handle, |own| &own.view.read(cx).focus_handle);
        let root = root.clone();
        window.focus(&root, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Where `id` of the pane or tab `on` is drawn.
fn drawn(cx: &mut TestAppContext, id: &str, on: &OnTerminal) -> Bounds<Pixels> {
    let mut visual = VisualTestContext::from_window(on.window, cx);
    for _ in 0..8 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    let id = format!("{id}-{}", on.iid.simple());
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

#[test]
fn a_program_that_ends_leaves_the_keyboard_to_the_pane_beside_it() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two").iid;
        let app = panes.app.clone();
        app.update(cx, |app, cx| app.close_instance(two, cx));
        cx.run_until_parked();
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: one, closed: two"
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

/// The program in "two" ends by itself while you are asked something.
#[test]
fn a_pane_behind_a_dialog_is_typed_in_once_that_is_gone() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let [one, two] = ["one", "two"].map(|name| panes.get(name).iid);
        let app = panes.app.clone();
        app.update(cx, |app, cx| {
            let close = ConfirmAction::CloseBatch(vec![one]);
            app.request_confirm("Close terminals?", "", "Close", close, cx);
            app.close_instance(two, cx);
        });
        cx.run_until_parked();
        let asked = panes.look(cx, main);
        app.update(cx, |app, cx| {
            app.confirm = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            [asked, panes.look(cx, main)],
            [
                "active: one, typed in: none, closed: two",
                "active: one, typed in: one, closed: two"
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

/// The program in the pane that has the keyboard ends, `launch` starts it again,
/// and someone goes on typing.
fn typed_after(launch: fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>)) -> String {
    let mut seen = String::new();
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two");
        two.session.kill();
        wait_until(cx, panes, |app, cx| {
            app.terminals[&two.iid].read(cx).exited()
        });
        let app = panes.app.clone();
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| launch(app, two.iid, window, cx))
        })
        .unwrap();
        wait_until(cx, panes, |app, cx| {
            app.terminals.get(&two.iid).is_some_and(|view| {
                let view = view.read(cx);
                !Arc::ptr_eq(view.session(), &two.session) && view.has_visible_content()
            })
        });
        seen = panes.look(cx, main);
    });
    seen
}

#[test]
fn a_pane_that_was_restarted_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| app.restart_agent(iid, window, cx));
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}

/// As the status tick does for a local tmux pane.
#[test]
fn a_pane_that_reconnected_by_itself_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| app.spawn_terminal(iid, window, cx));
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}

/// As it goes on for a pane on a host, once that has named its session.
#[test]
fn a_pane_on_a_host_that_reconnected_by_itself_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| {
        app.spawn_terminal_deferred(iid, TerminalLaunchReason::Recovery, window, cx)
    });
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}
