//! One pane is shown as the active one, and Close pane closes it, also after a
//! pane beside it closed.

use super::super::popout_lifecycle_tests::with_visual_app;
use super::{MuxelApp, OnTerminal, add_project, live_terminal};
use gpui::{
    AnyWindowHandle, AppContext, Entity, Focusable, TestAppContext, VisualTestContext, px, size,
};
use muxel_core::{PaneNode, SplitDirection, add_tab, split};
use uuid::Uuid;

const CLOSE_PANE: &str = "ctrl-shift-w";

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
