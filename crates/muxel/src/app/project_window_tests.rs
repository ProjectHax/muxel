//! A project in a window of its own, and what outlives its panes being away.
use super::diff_refresh_tests::{Fixture, Main, with_app};
use super::{SecondaryWindow, WorkspaceWindow};
use gpui::{AnyWindowHandle, AppContext, TestAppContext};
use muxel_core::{Instance, Project};
use uuid::Uuid;

/// Show project `pid` in a window of its own, with the main window on another.
pub(super) fn own_window(cx: &mut TestAppContext, main: &Main, pid: Uuid) -> AnyWindowHandle {
    let app = main.app.clone();
    let display = Uuid::new_v4();
    let handle = cx.add_window(|window, cx| {
        let weak = app.downgrade();
        let view = cx.new(|cx| WorkspaceWindow::new(weak, pid, display, window, cx));
        app.update(cx, |app, cx| {
            let other = Project::new("other", muxel_store::data_dir().unwrap());
            app.workspace.active_project = Some(app.workspace.add_project(other));
            app.secondary_windows.push(SecondaryWindow {
                pid,
                display_uuid: display,
                handle: window.window_handle(),
                window_id: window.window_handle().window_id(),
                focus_handle: view.read(cx).focus_handle.clone(),
                view: view.clone(),
                active: false,
            });
        });
        gpui_component::Root::new(view, window, cx)
    });
    cx.run_until_parked();
    handle.into()
}

/// The sidebar in the project's own window has **Bring back to main window** too, so
/// it can be chosen from inside that window's update.
#[test]
fn a_project_comes_home_from_its_own_window() {
    for from_its_own in [false, true] {
        with_app(|cx, main, fx: &Fixture| {
            let own = own_window(cx, main, fx.pid);
            let app = main.app.clone();
            let asked_in = if from_its_own {
                own
            } else {
                main.window.into()
            };
            let _ = asked_in.update(cx, |_, _, cx| {
                app.update(cx, |app, cx| app.bring_project_to_main(fx.pid, cx));
            });
            cx.run_until_parked();
            assert!(own.update(cx, |_, _, _| ()).is_err(), "its window closed");
            main.update(cx, |app, _, _| {
                assert!(app.secondary_windows.is_empty());
                assert_eq!(app.workspace.active_project, Some(fx.pid));
            });
        });
    }
}

/// A closed pane is in no layout until Undo puts it back.
#[test]
fn a_tab_row_is_kept_while_undo_can_bring_its_pane_back() {
    with_app(|cx, main, fx: &Fixture| {
        main.update(cx, |app, window, cx| {
            let shell = Instance::shell(fx.pid);
            let iid = shell.id;
            app.workspace.add_instance(shell);
            let project = app.workspace.project_mut(fx.pid).unwrap();
            project.layout = Some(muxel_core::PaneNode::leaf(iid));
            let mut pane = None;
            let layout = project.layout.as_ref().unwrap();
            layout.visit_leaves(&mut |leaf| pane = Some(leaf.pane_id));
            app.tab_strip_state(pane.unwrap(), cx);

            app.hold_closes(vec![(iid, true)], None, cx).unwrap();
            assert!(app.workspace.project(fx.pid).unwrap().layout.is_none());
            app.prune_tab_strips();
            assert_eq!(app.tab_strips.len(), 1, "Undo can still bring it back");

            app.undo_latest_close(window, cx);
            app.prune_tab_strips();
            assert_eq!(app.tab_strips.len(), 1, "it is back");
            app.workspace.project_mut(fx.pid).unwrap().layout = None;
            app.prune_tab_strips();
            assert!(app.tab_strips.is_empty(), "it is gone for good");
        });
    });
}
