//! Every rename uses one box. Two windows that draw it have each other draw again without end.

use super::diff_refresh_tests::{Fixture, Main, with_app};
use super::{OpenFocus, Project, RenameOrigin, ResourceOrigin};
use gpui::{
    AnyWindowHandle, Focusable as _, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext,
};
use muxel_core::Worktree;
use std::cell::Cell;
use uuid::Uuid;

/// What you give a name in the sidebar.
#[derive(Clone, Copy, Debug)]
enum Named {
    Project,
    Pane,
    Worktree,
}

/// The sidebar is open in the main window and in the project's own.
struct TwoSidebars {
    own: AnyWindowHandle,
    pid: Uuid,
    pane: Uuid,
    worktree: Uuid,
}

impl TwoSidebars {
    fn open(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> Self {
        let (pid, worktree) = (fx.pid, Uuid::new_v4());
        let pane = main.update(cx, |app, window, cx| {
            let file = fx.a.path().join("notes.txt");
            let near = ResourceOrigin::Chrome { near: None };
            let pane = app
                .open_editor_at(pid, Some(file), near, OpenFocus::Focus, window, cx)
                .unwrap();
            app.workspace.add_worktree(Worktree {
                id: worktree,
                project_id: pid,
                name: "worktree".into(),
                path: fx.a.path().to_path_buf(),
                branch: "muxel/wt".into(),
                color: 0,
                detached: false,
                base: None,
            });
            app.workspace.instance_mut(pane).unwrap().worktree_id = Some(worktree);
            app.workspace
                .add_project(Project::new("other", fx.b.path()));
            app.secondary_sidebar_shown.insert(pid);
            let display = cx.displays().remove(0);
            app.open_project_on_monitor(pid, display.id(), display.uuid().unwrap(), window, cx);
            pane
        });
        cx.run_until_parked();
        let (own, input) = main.update(cx, |app, _, _| {
            (app.secondary_windows[0].handle, app.rename_input.clone())
        });
        // The box tells of each time it's drawn, and this ends a test that would go on.
        let drawn = Cell::new(0);
        cx.update(|cx| {
            cx.observe(&input, move |_, _| {
                drawn.set(drawn.get() + 1);
                assert!(drawn.get() < 500, "two windows draw one box without end");
            })
            .detach();
        });
        Self {
            own,
            pid,
            pane,
            worktree,
        }
    }

    /// Begin to rename `what` in the sidebar of `window`, and type `name`.
    fn type_name(
        &self,
        cx: &mut TestAppContext,
        main: &Main,
        window: AnyWindowHandle,
        what: Named,
        name: &str,
    ) {
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| {
                main.app.update(cx, |app, cx| match what {
                    Named::Project => app.start_rename_project(self.pid, window, cx),
                    Named::Pane => {
                        let origin = RenameOrigin::InstanceSidebar;
                        app.start_rename_instance(self.pane, origin, window, cx);
                    }
                    Named::Worktree => {
                        let origin = RenameOrigin::WorktreeHeader;
                        app.start_rename_worktree(self.worktree, origin, window, cx);
                    }
                });
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_input(window, name);
    }

    fn name(&self, cx: &mut TestAppContext, main: &Main, what: Named) -> String {
        main.update(cx, |app, _, _| match what {
            Named::Project => app.workspace.project(self.pid).unwrap().name.clone(),
            Named::Pane => {
                let pane = app.workspace.instance(self.pane).unwrap();
                pane.display_name().to_string()
            }
            Named::Worktree => app.workspace.worktree(self.worktree).unwrap().name.clone(),
        })
    }
}

#[test]
fn a_name_is_typed_in_one_of_two_sidebars() {
    with_app(|cx, main, fx| {
        let sidebars = TwoSidebars::open(cx, main, fx);
        for (window, name) in [(main.window.into(), "first"), (sidebars.own, "second")] {
            for what in [Named::Project, Named::Pane, Named::Worktree] {
                sidebars.type_name(cx, main, window, what, name);
                cx.simulate_keystrokes(window, "enter");
                let now = sidebars.name(cx, main, what);
                assert!(now.contains(name), "{what:?}: {now}");
            }
        }
    });
}

/// The same name double-clicked in the other sidebar doesn't begin again: you go on typing.
#[test]
fn a_half_typed_name_goes_along_to_the_other_sidebar() {
    with_app(|cx, main, fx| {
        let sidebars = TwoSidebars::open(cx, main, fx);
        sidebars.type_name(cx, main, sidebars.own, Named::Worktree, "half");

        let window: AnyWindowHandle = main.window.into();
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        let mut mouse = VisualTestContext::from_window(window, cx);
        let row: &'static str = format!("wt-hdr-{}", sidebars.worktree).leak();
        let row = mouse.debug_bounds(row).expect("the worktree's name");
        for click_count in [1, 2] {
            mouse.simulate_event(MouseDownEvent {
                position: row.center(),
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
            mouse.simulate_event(MouseUpEvent {
                position: row.center(),
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
        }
        cx.simulate_input(window, "-name");
        cx.simulate_keystrokes(window, "enter");
        let now = sidebars.name(cx, main, Named::Worktree);
        assert!(now.contains("half-name"), "{now}");
    });
}

/// It isn't lost with the window.
#[test]
fn a_rename_goes_on_in_the_main_window_after_its_own_has_closed() {
    with_app(|cx, main, fx| {
        let sidebars = TwoSidebars::open(cx, main, fx);
        sidebars.type_name(cx, main, sidebars.own, Named::Project, "begun");
        let own = sidebars.own;
        own.update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        main.update(cx, |app, window, cx| {
            window.activate_window();
            assert!(app.secondary_windows.is_empty());
            let typed = app.rename_input.read(cx).value();
            assert!(typed.contains("begun"), "{typed}");
            // As a click in the box does.
            app.rename_input.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input(main.window.into(), "finished");
        cx.simulate_keystrokes(main.window.into(), "enter");
        let now = sidebars.name(cx, main, Named::Project);
        assert!(now.contains("finished"), "{now}");
    });
}
