//! Remote editor loading and save-guard regressions: opening, restoring,
//! reopening, pop-out snapshotting, and closing unloaded remote files.

use super::{EditorSnapshot, Instance, MuxelApp, OpenFocus, PaneNode, Project, ResourceOrigin};
use crate::theme;
use gpui::{EntityInputHandler, TestAppContext, WindowHandle};
use std::path::PathBuf;
use uuid::Uuid;

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    let root = std::env::temp_dir().join(format!("muxel-remote-editor-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap_or(root);
    let _storage = muxel_store::test_support::set_root(root.clone());
    let mut cx = TestAppContext::single();
    cx.skip_drawing();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    run(&mut cx, window);
    drop(cx);
    let _ = std::fs::remove_dir_all(&root);
}

pub(super) fn remote_project(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    window
        .update(cx, |app, _, _| {
            let root = muxel_store::data_dir().unwrap().join("remote-proj");
            let mut project = Project::new("remote", &root);
            project.remote = Some(muxel_core::RemoteRef {
                host_id: Uuid::new_v4(),
                remote_root: "/remote-project".into(),
            });
            let pid = app.workspace.add_project(project);
            app.workspace.active_project = Some(pid);
            pid
        })
        .unwrap()
}

#[test]
fn reopening_a_loaded_remote_editor_keeps_it_saveable_while_refreshing() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        let remote_path = PathBuf::from("/remote-project/main.rs");
        let (iid, editor) = window
            .update(cx, |app, window, cx| {
                let iid = app
                    .open_editor_at(
                        pid,
                        Some(remote_path.clone()),
                        ResourceOrigin::Chrome { near: None },
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                let editor = app.editors[&iid].clone();
                assert!(
                    editor.read(cx).remote_pending(),
                    "newly opened remote editor must block saving until loaded"
                );
                app.save_active_editor(window, cx);
                assert!(
                    app.notifications.iter().any(|n| {
                        n.subtitle
                            .contains("This file hasn't loaded from the remote host yet.")
                    }),
                    "saving a pending remote editor should report why it was refused"
                );
                app.apply_remote_editor_content(
                    iid,
                    "/remote-project/main.rs",
                    Some("loaded\n".into()),
                    window,
                    cx,
                );
                assert!(!editor.read(cx).remote_pending());
                assert_eq!(editor.read(cx).text(cx), "loaded\n");

                // Reopening an already-loaded remote editor must not re-arm
                // `remote_pending`, even if a refresh fails or the user starts
                // typing before it finishes.
                app.notifications.clear();
                let reused = app
                    .open_editor_at(
                        pid,
                        Some(remote_path.clone()),
                        ResourceOrigin::Chrome { near: None },
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                assert_eq!(reused, iid);
                assert!(
                    !editor.read(cx).remote_pending(),
                    "reopening a loaded remote editor re-armed remote_pending"
                );
                app.apply_remote_editor_content(iid, "/remote-project/main.rs", None, window, cx);
                assert!(!editor.read(cx).remote_pending());
                assert!(
                    app.notifications
                        .iter()
                        .any(|n| n.title == "Couldn't open file")
                );

                // Typing while a refresh is in flight keeps the edits and stays saveable.
                editor.read(cx).input_for_test().update(cx, |input, cx| {
                    input.replace_text_in_range(None, "edited ", window, cx);
                });
                (iid, editor)
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                assert!(editor.read(cx).is_dirty(cx));
                app.apply_remote_editor_content(
                    iid,
                    "/remote-project/main.rs",
                    Some("remote v2\n".into()),
                    window,
                    cx,
                );
                assert_eq!(editor.read(cx).text(cx), "edited loaded\n");
                assert!(
                    !editor.read(cx).remote_pending(),
                    "typing during refresh must not lock out saving"
                );
            })
            .unwrap();
    });
}

#[test]
fn save_before_close_refuses_an_unloaded_remote_editor() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        let iid = window
            .update(cx, |app, window, cx| {
                let instance = Instance::editor(pid, Some(PathBuf::from("/remote-project/a.rs")));
                let iid = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                app.spawn_project_pane(iid, window, cx);
                let editor = app.editors[&iid].clone();
                assert!(editor.read(cx).remote_pending());
                editor.read(cx).input_for_test().update(cx, |input, cx| {
                    input.replace_text_in_range(None, "draft", window, cx);
                });
                iid
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                app.notifications.clear();
                app.save_editor_before_close(iid, Vec::new(), cx);
                assert!(
                    app.workspace.instance(iid).is_some(),
                    "unloaded remote editor must stay open when save-before-close is refused"
                );
                assert!(
                    app.notifications.iter().any(|n| {
                        n.subtitle
                            .contains("This file hasn't loaded from the remote host yet.")
                    }),
                    "save-before-close should report why the remote save was refused"
                );
            })
            .unwrap();
    });
}

#[test]
fn remote_editor_fetch_updates_a_rebuilt_view_and_ignores_a_closed_pane() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let iid = app
                    .open_editor_at(
                        pid,
                        Some(PathBuf::from("/remote-project/pop.rs")),
                        ResourceOrigin::Chrome { near: None },
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                let original = app.editors[&iid].clone();
                let snapshot = EditorSnapshot::capture(&original, cx);
                assert!(
                    snapshot.remote_pending,
                    "pop-out snapshot must preserve remote_pending"
                );
                let rebuilt = snapshot.build(app.editor_config(), window, cx);
                assert!(rebuilt.read(cx).remote_pending());
                app.editors.insert(iid, rebuilt.clone());

                app.apply_remote_editor_content(
                    iid,
                    "/remote-project/pop.rs",
                    Some("from ssh\n".into()),
                    window,
                    cx,
                );
                assert_eq!(rebuilt.read(cx).text(cx), "from ssh\n");
                assert!(!rebuilt.read(cx).remote_pending());

                // Closing the pane before a fetch finishes suppresses error toasts.
                app.editors.remove(&iid);
                app.notifications.clear();
                app.apply_remote_editor_content(iid, "/remote-project/pop.rs", None, window, cx);
                assert!(
                    app.notifications.is_empty(),
                    "closed pane should not emit a remote read failure notification"
                );
            })
            .unwrap();
    });
}
