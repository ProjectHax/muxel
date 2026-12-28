//! What was typed in an editor goes along when its project leaves its own window, also when the
//! main window is minimized or hidden. It isn't drawn then, and neither is it here.

use super::{
    ConfirmAction, MuxelApp, SecondaryWindow, WorkspaceWindow, remote_editor_tests::with_app,
};
use gpui::{AppContext as _, Context, EntityInputHandler, Window};
use muxel_core::{Instance, PaneNode, Project};
use std::time::Duration;
use uuid::Uuid;

/// How the project leaves its window.
#[derive(Clone, Copy, Debug)]
enum Leaves {
    /// The window is closed.
    Closed,
    /// It shows another project.
    ForAnother,
    /// It shows another project, and then this one again.
    AndComesBack,
}

/// Give project `pid` a window of its own.
pub(super) fn give_window(
    app: &mut MuxelApp,
    pid: Uuid,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    let (this, display_uuid) = (cx.weak_entity(), Uuid::new_v4());
    let view = cx.new(|cx| WorkspaceWindow::new(this, pid, display_uuid, window, cx));
    let handle = window.window_handle();
    app.secondary_windows.push(SecondaryWindow {
        pid,
        display_uuid,
        handle,
        window_id: handle.window_id(),
        focus_handle: view.read(cx).focus_handle.clone(),
        view,
        active: false,
    });
}

#[test]
fn what_was_typed_goes_along_when_its_project_leaves_its_window() {
    for leaves in [Leaves::Closed, Leaves::ForAnother, Leaves::AndComesBack] {
        with_app(|cx, window| {
            let root = muxel_store::data_dir().unwrap().join("project");
            std::fs::create_dir_all(&root).unwrap();
            let (file, copy) = (root.join("notes.md"), root.join("copy.md"));
            std::fs::write(&file, "saved").unwrap();
            let (pid, notes) = window
                .update(cx, |app, window, cx| {
                    app._status_timer = gpui::Task::ready(());
                    let pid = app.workspace.add_project(Project::new("project", &root));
                    let other = Project::new("other", root.join("other"));
                    let other = app.workspace.add_project(other);
                    let pane = Instance::editor(pid, Some(file.clone()));
                    let notes = pane.id;
                    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(notes));
                    app.workspace.add_instance(pane);
                    app.spawn_project_pane(notes, window, cx);
                    let input = app.editors[&notes].read(cx).input_for_test();
                    input.update(cx, |input, cx| {
                        input.replace_text_in_range(None, "typed, ", window, cx);
                    });
                    give_window(app, pid, window, cx);
                    // You haven't picked the name yet when the project moves.
                    app.save_editor_as(notes, cx);
                    let id = window.window_handle().window_id();
                    match leaves {
                        Leaves::Closed => app.handle_secondary_closed(id, cx),
                        _ => app.repoint_secondary_window(id, other, window, cx),
                    }
                    (pid, notes)
                })
                .unwrap();
            cx.run_until_parked();
            if matches!(leaves, Leaves::AndComesBack) {
                window
                    .update(cx, |app, window, cx| {
                        let id = window.window_handle().window_id();
                        app.repoint_secondary_window(id, pid, window, cx);
                    })
                    .unwrap();
            }
            // Long enough for the project's missing panes to start.
            for _ in 0..10 {
                cx.run_until_parked();
                cx.executor().advance_clock(Duration::from_millis(200));
            }
            cx.run_until_parked();
            window
                .update(cx, |app, _, cx| {
                    let editor = app
                        .editors
                        .get(&notes)
                        .map(|editor| editor.read(cx).text(cx));
                    assert_eq!(editor.as_deref(), Some("typed, saved"), "{leaves:?}");
                    app.request_close_instance(notes, cx);
                    let asked = app.confirm.take().map(|confirm| confirm.action);
                    assert!(matches!(
                        asked,
                        Some(ConfirmAction::SaveEditorBeforeClose { iid, .. }) if iid == notes
                    ));
                })
                .unwrap();
            let picked = copy.clone();
            cx.simulate_new_path_selection(|_| Some(picked));
            cx.run_until_parked();
            let copied = std::fs::read_to_string(&copy).unwrap();
            assert_eq!(copied, "typed, saved", "{leaves:?}");
        });
    }
}
