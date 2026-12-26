//! One pane is shown as the active one. What is typed goes to it, and Close pane
//! closes it, also after a pane beside it closed, was maximized or was moved.

use super::super::popout_lifecycle_tests::with_visual_app;
use super::super::{
    ConfirmAction, LaunchTicket, OpenFocus, RemoteRestartCompletion, ResourceOrigin,
};
use super::{
    MuxelApp, OnTerminal, add_project, focused, live_terminal, pop_out, text_file, to_front,
};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Entity, Focusable, Modifiers, MouseButton,
    Pixels, Point, TestAppContext, VisualTestContext, Window, point, px, size,
};
use muxel_core::{
    PaneNode, Runner, SplitDirection, TerminalLaunchReason, Worktree, add_tab, split,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const CLOSE_PANE: &str = "ctrl-shift-w";
const DASHBOARD: &str = "ctrl-shift-e";
const SEARCH: &str = "ctrl-shift-f";
const BROADCAST: &str = "ctrl-shift-i";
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

/// The part of the pane's strip between its last tab and its buttons.
fn empty_strip(cx: &mut TestAppContext, on: &OnTerminal) -> Point<Pixels> {
    let (plus, controls) = (drawn(cx, "newtab", on), drawn(cx, "split-h", on));
    let middle = point((plus.right() + controls.left()) / 2.0, plus.center().y);
    assert!(controls.left() - plus.right() > px(20.0), "no room there");
    middle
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

fn open_run_task(app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>) {
    app.runners = vec![Runner {
        id: Uuid::new_v4(),
        name: "Review".into(),
        prompt: "Review {{input}}".into(),
        preset_id: None,
        auto_mode_presses: 0,
    }];
    app.open_run_dialog(0, window, cx);
    assert!(app.show_run_dialog);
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
fn a_pane_that_is_maximized_is_the_one_typed_in_and_closed() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let one = panes.get("one");
        let button = drawn(cx, "max", one).center();
        press(cx, one, button, MouseButton::Left);
        let maximized = panes.app.read_with(cx, |app, _| app.maximized);
        assert_eq!(maximized, Some(one.iid));
        let shown = panes.look(cx, main);
        cx.simulate_keystrokes(main, CLOSE_PANE);
        assert_eq!(
            [shown, panes.closed(cx)],
            ["active: one, typed in: one, closed: ", "closed: one"]
        );
    });
}

/// It was the active one before the click, but only because "three" went.
#[test]
fn a_pane_left_by_one_that_went_by_itself_is_typed_in_once_it_is_maximized() {
    in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
        let (one, three) = (panes.get("one"), panes.get("three").iid);
        let app = panes.app.clone();
        app.update(cx, |app, cx| app.close_instance(three, cx));
        cx.run_until_parked();
        let left = panes.look(cx, main);
        let button = drawn(cx, "max", one).center();
        press(cx, one, button, MouseButton::Left);
        assert_eq!(
            [left, panes.look(cx, main)],
            [
                "active: one, typed in: none, closed: three",
                "active: one, typed in: one, closed: three"
            ]
        );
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
fn close_pane_never_closes_one_hidden_behind_a_maximized_pane() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let one = panes.get("one");
        let button = drawn(cx, "max", one).center();
        press(cx, one, button, MouseButton::Left);
        click_beside_the_panes(cx, main, panes);
        cx.simulate_keystrokes(main, CLOSE_PANE);
        assert_eq!(panes.closed(cx), "closed: one");
    });
}

/// Behind the maximized one it would be the active pane, and Close pane would close it
/// unseen.
#[test]
fn a_pane_that_comes_back_after_a_close_takes_the_maximize_along() {
    in_the_main_window(&[&["one"], &["two"], &["three"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, CLOSE_PANE);
        let one = panes.get("one");
        let button = drawn(cx, "max", one).center();
        press(cx, one, button, MouseButton::Left);
        cx.simulate_keystrokes(main, "ctrl-alt-z");
        let maximized = panes.app.read_with(cx, |app, _| app.maximized);
        assert_eq!(maximized, Some(panes.get("three").iid));
        assert_eq!(
            panes.look(cx, main),
            "active: three, typed in: three, closed: "
        );
    });
}

/// It was the active one already, but the keyboard was on nothing.
#[test]
fn a_pane_you_maximize_after_a_click_beside_the_panes_is_typed_in() {
    let maximized = |cx: &mut TestAppContext, panes: &Panes, name: &str| {
        let on = panes.get(name);
        click_beside_the_panes(cx, on.window, panes);
        let button = drawn(cx, "max", on).center();
        press(cx, on, button, MouseButton::Left);
        panes.look(cx, on.window)
    };
    in_the_main_window(&[&["one"], &["two"]], |cx, _, panes| {
        let look = maximized(cx, panes, "two");
        assert_eq!(look, "active: two, typed in: two, closed: ");
    });
    in_its_own_window(|cx, _, panes| {
        let look = maximized(cx, panes, "four");
        assert_eq!(look, "active: four, typed in: four, closed: ");
    });
}

/// Otherwise the shortcut would pick one that is hidden, and Close pane would
/// close that.
#[test]
fn the_maximize_goes_along_to_the_pane_a_shortcut_picks() {
    for shortcut in ["ctrl-alt-right", "ctrl-}"] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let one = panes.get("one");
            let button = drawn(cx, "max", one).center();
            press(cx, one, button, MouseButton::Left);
            cx.simulate_keystrokes(main, shortcut);
            let maximized = panes.app.read_with(cx, |app, _| app.maximized);
            let picked = panes.look(cx, main);
            cx.simulate_keystrokes(main, CLOSE_PANE);
            assert_eq!(
                [picked, panes.closed(cx)],
                ["active: two, typed in: two, closed: ", "closed: two"]
            );
            assert_eq!(maximized, Some(panes.get("two").iid));
        });
    }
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
fn a_middle_click_that_closes_a_tab_leaves_the_active_one_its_keyboard() {
    in_the_main_window(&[&["one", "two"]], |cx, main, panes| {
        let one = panes.get("one");
        let tab = drawn(cx, "tab", one).center();
        press(cx, one, tab, MouseButton::Middle);
        assert_eq!(
            panes.look(cx, main),
            "active: two, typed in: two, closed: one"
        );
    });
}

/// The same close by the tab's own button.
#[test]
fn a_tabs_close_button_leaves_the_active_one_its_keyboard() {
    in_the_main_window(&[&["one", "two"]], |cx, main, panes| {
        let one = panes.get("one");
        let button = drawn(cx, "tabx", one).center();
        press(cx, one, button, MouseButton::Left);
        assert_eq!(
            panes.look(cx, main),
            "active: two, typed in: two, closed: one"
        );
    });
}

#[test]
fn a_click_on_the_empty_part_of_the_active_panes_strip_leaves_it_the_keyboard() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two");
        let strip = empty_strip(cx, two);
        press(cx, two, strip, MouseButton::Left);
        assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
    });
}

#[test]
fn a_pane_moved_by_its_strip_is_still_the_one_typed_in() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let [one, two] = ["one", "two"].map(|name| panes.get(name));
        let order = |cx: &mut TestAppContext| {
            panes.app.read_with(cx, |app, _| {
                app.workspace.project(two.pid).unwrap().instances()
            })
        };
        assert_eq!(order(cx), [one.iid, two.iid]);
        let start = empty_strip(cx, two);
        let onto = drawn(cx, "tab", one);
        let end = point(onto.left() + px(300.0), onto.bottom() + px(400.0));
        let mut visual = VisualTestContext::from_window(main, cx);
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        for at in [start - point(px(30.0), px(0.0)), end, end] {
            visual.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
            visual.run_until_parked();
        }
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(order(cx), [two.iid, one.iid], "it wasn't moved");
        assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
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

/// The one typed in went by itself in the project's own window. In the main one the rest
/// must not land in the agent beside it either.
#[test]
fn a_project_that_comes_back_without_the_pane_typed_in_is_typed_in_nowhere() {
    in_its_own_window(|cx, own, panes| {
        let (app, main) = (panes.app.clone(), panes.get("one").window);
        app.update(cx, |app, cx| app.close_instance(panes.get("four").iid, cx));
        cx.run_until_parked();
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, main);
        let back = panes.look(cx, main);
        cx.simulate_keystrokes(main, CLOSE_PANE);
        assert_eq!(
            [back, panes.closed(cx)],
            [
                "active: three, typed in: none, closed: four",
                "closed: three four"
            ]
        );
    });
}

/// You were in its search, and that is drawn in the main window. You go on there.
#[test]
fn a_project_that_comes_back_with_its_search_is_typed_in_nowhere() {
    in_its_own_window(|cx, own, panes| {
        let main = panes.get("one").window;
        to_front(cx, main);
        click_beside_the_panes(cx, main, panes);
        to_front(cx, own);
        cx.simulate_keystrokes(own, SEARCH);
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        to_front(cx, main);
        assert!(panes.app.read_with(cx, |app, _| app.term_search.is_some()));
        assert_eq!(
            panes.look(cx, main),
            "active: four, typed in: none, closed: "
        );
    });
}

#[test]
fn a_project_that_gets_its_own_window_is_typed_in_there_as_before() {
    for (before, expected) in [
        ("nothing", "active: two, typed in: two, closed: "),
        ("a file", "active: two, typed in: two, closed: "),
        ("it ends", "active: one, typed in: none, closed: two"),
        ("Broadcast", "active: two, typed in: none, closed: "),
    ] {
        in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
            let (app, two) = (panes.app.clone(), panes.get("two"));
            match before {
                "a file" => {
                    open_a_file(cx, &app, two);
                    pick(cx, panes, "two");
                }
                "it ends" => app.update(cx, |app, cx| app.close_instance(two.iid, cx)),
                "Broadcast" => {
                    cx.simulate_keystrokes(main, BROADCAST);
                    cx.simulate_keystrokes(main, "escape");
                }
                _ => {}
            }
            cx.run_until_parked();
            let own = open_its_own_window(cx, &app, main, two.pid);
            to_front(cx, own);
            assert_eq!(panes.look(cx, own), expected);
        });
    }
}

/// You brought it back behind the Dashboard, and it ended before you were back
/// from there.
#[test]
fn a_pane_that_came_back_and_went_by_itself_leaves_its_typing_to_no_other_one() {
    in_its_own_window(|cx, own, panes| {
        let main = panes.get("one").window;
        to_front(cx, main);
        cx.simulate_keystrokes(main, DASHBOARD);
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        let (app, four) = (panes.app.clone(), panes.get("four").iid);
        assert!(app.read_with(cx, |app, _| app.main_panes_covered()));
        app.update(cx, |app, cx| app.close_instance(four, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes(main, DASHBOARD);
        assert!(!app.read_with(cx, |app, _| app.main_panes_covered()));
        assert_eq!(
            panes.look(cx, main),
            "active: three, typed in: none, closed: four"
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

/// Close pane works there too, so the next one gets the keyboard after it.
#[test]
fn a_pane_closed_behind_the_dashboard_leaves_the_keyboard_to_the_next_one() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, DASHBOARD);
        cx.simulate_keystrokes(main, CLOSE_PANE);
        let behind = panes.look(cx, main);
        cx.simulate_keystrokes(main, DASHBOARD);
        assert_eq!(
            [behind, panes.look(cx, main)],
            [
                "active: one, typed in: none, closed: two",
                "active: one, typed in: one, closed: two"
            ]
        );
    });
}

/// Start an agent where the last pane, `closed`, was, as a loop does: nobody picks it.
fn started_by_a_loop(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    closed: &OnTerminal,
) -> Arc<TerminalSession> {
    let (window, pid) = (closed.window, closed.pid);
    let empty = |app: &MuxelApp| app.workspace.project(pid).unwrap().is_empty();
    assert!(app.read_with(cx, |app, _| empty(app)));
    let started = cx
        .update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let (iid, view) = live_terminal(app, pid, window, cx);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                cx.notify();
                view.read(cx).session().clone()
            })
        })
        .unwrap();
    cx.run_until_parked();
    started
}

/// It was the last one. Much later something else starts an agent there, as a loop
/// does.
#[test]
fn an_agent_started_after_the_last_pane_closed_doesnt_get_the_keyboard() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, DASHBOARD);
        cx.simulate_keystrokes(main, CLOSE_PANE);
        let started = started_by_a_loop(cx, &panes.app, panes.get("one"));
        cx.simulate_keystrokes(main, DASHBOARD);
        let app = &panes.app;
        assert!(!app.read_with(cx, |app, _| app.main_panes_covered()));
        let before = started.input_rev();
        cx.simulate_input(main, "y");
        assert_eq!(started.input_rev(), before, "it got what was typed");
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

#[test]
fn a_box_that_goes_leaves_its_keyboard_to_no_agent_a_loop_started() {
    in_the_main_window(&[&["one"]], |cx, main, panes| {
        cx.simulate_keystrokes(main, CLOSE_PANE);
        let started = started_by_a_loop(cx, &panes.app, panes.get("one"));
        let before = started.input_rev();
        open_and_close_a_box(cx, main, panes);
        cx.simulate_input(main, "y");
        assert_eq!(started.input_rev(), before, "it got what was typed");
        cx.simulate_keystrokes(main, DASHBOARD);
        let app = &panes.app;
        assert!(app.read_with(cx, |app, _| app.main_panes_covered()));
    });
}

/// You clicked the toolbar before you popped "two" out, so "one" didn't get the
/// keyboard then.
#[test]
fn a_box_that_goes_leaves_its_keyboard_to_no_pane_beside_one_that_popped_out() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        click_beside_the_panes(cx, main, panes);
        pop_out(cx, &panes.app, main, panes.get("two").iid);
        to_front(cx, main);
        open_and_close_a_box(cx, main, panes);
        assert_eq!(
            panes.look(cx, main),
            "active: one, typed in: none, closed: "
        );
    });
}

/// The bar is drawn in the main window. What you type for it must not run in the shell
/// you opened it from.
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

/// You are on a button of Broadcast, over half a search. You open the toolbar's menu of
/// agents there and close Broadcast under it. The search bar is still there.
fn open_a_menu_over_a_search(cx: &mut TestAppContext, panes: &Panes) {
    let (app, two) = (&panes.app, panes.get("two"));
    let main = two.window;
    cx.simulate_keystrokes(main, SEARCH);
    cx.simulate_input(main, "half a que");
    cx.simulate_keystrokes(main, BROADCAST);
    let field = focused(cx, main);
    cx.simulate_keystrokes(main, "tab");
    assert_ne!(focused(cx, main), field, "Tab stayed in the field");
    // The arrow that opens the menu is right beside this one.
    let agent = drawn_in(cx, main, "preset-run".into());
    let arrow = point(agent.right() + px(8.0), agent.center().y);
    open_a_menu(cx, two, arrow, MouseButton::Left);
    cx.simulate_keystrokes(main, BROADCAST);
    assert!(app.read_with(cx, |app, _| app.term_search.is_some() && !app.broadcasting));
}

/// You close the menu and go on in the search. It must not run in the shell.
#[test]
fn a_search_under_a_menu_over_broadcast_is_typed_in_no_pane() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        open_a_menu_over_a_search(cx, panes);
        cx.simulate_keystrokes(main, "escape");
        let look = panes.look(cx, main);
        assert_eq!(look, "active: two, typed in: none, closed: ");
    });
}

/// Before you close the menu, you close a project's own window. Its panes come back beside
/// the search, and must not get the rest of that either.
#[test]
fn a_search_under_a_menu_is_typed_in_no_pane_of_a_project_that_comes_back() {
    in_its_own_window(|cx, own, panes| {
        let main = panes.get("two").window;
        to_front(cx, main);
        open_a_menu_over_a_search(cx, panes);
        cx.update_window(own, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(main, "escape");
        assert!(panes.app.read_with(cx, |app, _| app.term_search.is_some()));
        let look = panes.look(cx, main);
        assert_eq!(look, "active: four, typed in: none, closed: ");
    });
}

/// Its shortcut also works over the palette. That one goes back to the pane then.
#[test]
fn a_pane_is_typed_in_again_after_broadcast_closed_under_the_palette() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        for keys in [BROADCAST, PALETTE, BROADCAST, "escape"] {
            cx.simulate_keystrokes(main, keys);
        }
        let open = panes
            .app
            .read_with(cx, |app, _| app.broadcasting || app.show_search_palette);
        assert!(!open);
        assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
    });
}

/// You go on in the search bar, which is still there. It must not run in the shell.
#[test]
fn a_search_under_broadcast_is_typed_in_no_pane_after_the_palette() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        for keys in [SEARCH, BROADCAST, "escape"] {
            cx.simulate_keystrokes(main, keys);
        }
        open_and_close_a_box(cx, main, panes);
        let searching = panes
            .app
            .read_with(cx, |app, _| app.term_search.is_some() && !app.broadcasting);
        assert!(searching);
        let look = panes.look(cx, main);
        assert_eq!(look, "active: two, typed in: none, closed: ");
        pick(cx, panes, "two");
        assert_eq!(panes.look(cx, main), "active: two, typed in: two, closed: ");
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
            let [one, two] = ["one", "two"].map(|name| panes.get(name));
            let restart = app.update(cx, |app, _| {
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
                }
            });
            // As the restart does when it's asked for.
            pick(cx, panes, "two");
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

/// You clicked the toolbar and popped "two" out. "one" is the active pane since
/// then, but you didn't pick it, and it's started only now.
#[test]
fn a_pane_launched_after_the_one_typed_in_popped_out_doesnt_get_the_keyboard() {
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let (app, one) = (panes.app.clone(), panes.get("one"));
        app.update(cx, |app, _| {
            one.session.kill();
            app.terminals.remove(&one.iid);
        });
        click_beside_the_panes(cx, main, panes);
        pop_out(cx, &app, main, panes.get("two").iid);
        to_front(cx, main);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.ensure_project_terminals_deferred(one.pid, window, cx)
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

/// As for a Claude pane, whose ended terminal goes before its conversation is
/// looked up. No terminal is there to have the keyboard until the new one is.
#[test]
fn a_claude_pane_that_reconnected_by_itself_is_still_typed_in() {
    let seen = typed_after(|app, iid, window, cx| {
        app.terminals.remove(&iid);
        app.spawn_terminal_deferred(iid, TerminalLaunchReason::Recovery, window, cx);
    });
    assert_eq!(seen, "active: two, typed in: two, closed: ");
}

/// Whether an agent in pane "two" gets a card when it finishes after `first`.
fn card_after(first: impl FnOnce(&mut TestAppContext, AnyWindowHandle, &Panes)) -> bool {
    let mut card = false;
    in_the_main_window(&[&["one"], &["two"]], |cx, main, panes| {
        let two = panes.get("two").iid;
        let app = panes.app.clone();
        let session = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let args = ["/d", "/q", "/c", "more"].map(String::from).into();
                    let spec = CommandSpec::program("cmd.exe", args)
                        .with_status_program(Some("codex".into()));
                    let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the agent");
                    let view =
                        cx.new(|cx| TerminalView::new(launch, two, Instant::now(), window, cx));
                    let session = view.read(cx).session().clone();
                    if let Some(shell) = app.terminals.insert(two, view) {
                        shell.read(cx).session().kill();
                    }
                    app.notifications_enabled = false;
                    app.settings.sound_volume = 0;
                    app.focus_instance(two, window, cx);
                    session
                })
            })
            .unwrap();
        cx.run_until_parked();
        first(cx, main, panes);
        for output in [
            "\x1b]0;019f95d7-db31-7db0-904d-9e08330e0001 | Working\x07\x1b]7501;state=working\x07",
            "\x1b]7501;state=done\x07",
        ] {
            session.process_probe_output(output.as_bytes());
            // The view reads it now, as it does with output from the PTY.
            session.clear_bell();
            cx.run_until_parked();
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| app.tick(window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        }
        card = app.read_with(cx, |app, _| {
            app.notifications.iter().any(|n| n.instance == Some(two))
        });
    });
    card
}

#[test]
fn an_agent_that_finishes_behind_a_maximized_pane_gets_its_card() {
    let watched = card_after(|_, _, _| {});
    let beside = card_after(|cx, _, panes| pick(cx, panes, "one"));
    let hidden = card_after(|cx, _, panes| {
        let one = panes.get("one");
        let button = drawn(cx, "max", one).center();
        press(cx, one, button, MouseButton::Left);
        let maximized = panes.app.read_with(cx, |app, _| app.maximized);
        assert_eq!(maximized, Some(one.iid));
    });
    assert_eq!([watched, beside, hidden], [false, true, true]);
}

/// Nobody was watching it: it's the active one only because the other one ended. Also if
/// you closed a text field before that.
#[test]
fn an_agent_beside_one_that_went_by_itself_gets_its_card() {
    for before in [&[DASHBOARD][..], &[BROADCAST, "escape"]] {
        let card = card_after(|cx, main, panes| {
            pick(cx, panes, "one");
            for keys in before {
                cx.simulate_keystrokes(main, keys);
            }
            let [one, two] = ["one", "two"].map(|name| panes.get(name).iid);
            let app = panes.app.clone();
            app.update(cx, |app, cx| app.close_instance(one, cx));
            cx.run_until_parked();
            let active = app.read_with(cx, |app, _| app.active_instance);
            assert_eq!(active, Some(two));
        });
        assert!(card, "after {before:?}");
    }
}

/// You closed a text field, and the pane you were in before is still the one you see.
#[test]
fn an_agent_you_still_see_after_broadcast_gets_no_card() {
    let card = card_after(|cx, main, panes| {
        cx.simulate_keystrokes(main, BROADCAST);
        cx.simulate_keystrokes(main, "escape");
        assert!(!panes.app.read_with(cx, |app, _| app.broadcasting));
    });
    assert!(!card);
}

/// You closed the other one yourself and see this one now. It isn't typed in until you
/// pick it.
#[test]
fn an_agent_beside_one_you_closed_after_broadcast_gets_no_card() {
    let card = card_after(|cx, main, panes| {
        pick(cx, panes, "one");
        for keys in [BROADCAST, "escape", CLOSE_PANE] {
            cx.simulate_keystrokes(main, keys);
        }
        let look = panes.look(cx, main);
        assert_eq!(look, "active: two, typed in: none, closed: one");
    });
    assert!(!card);
}
