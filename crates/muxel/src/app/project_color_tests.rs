//! Settings → Projects editor tests: the text-color picker's state, overlay
//! gating and persistence, and a remote project's typed folder.

use super::{MuxelApp, Project, RemoteTestState, project_text_color};
use crate::theme;
use gpui::{Point, TestAppContext, WindowHandle, px};
use gpui_component::Colorize as _;
use uuid::Uuid;

fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    let root = std::env::temp_dir().join(format!("muxel-project-color-{}", Uuid::new_v4()));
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

#[test]
fn project_color_picker_updates_color_overlay_flag_and_resets() {
    with_app(|cx, window| {
        window
            .update(cx, |app, window, cx| {
                // Past onboarding screens so any_overlay_open reflects only our popup.
                app.show_terms = false;
                app.show_workspace_selector = false;
                let root = muxel_store::data_dir().unwrap().join("proj-a");
                let pid = app.workspace.add_project(Project::new("alpha", &root));
                assert!(!app.any_overlay_open(cx));
                assert!(project_text_color(app.workspace.project(pid).unwrap()).is_none());

                app.open_project_color_picker(pid, Point::new(px(40.0), px(80.0)), window, cx);
                assert!(app.any_overlay_open(cx));
                assert!(app.project_color_state.read(cx).is_open());

                app.set_project_text_color(pid, Some("#38bdf8".into()), cx);
                let project = app.workspace.project(pid).unwrap();
                assert_eq!(project.text_color.as_deref(), Some("#38BDF8"));
                let parsed = project_text_color(project).expect("valid hex should parse");
                assert_eq!(parsed.to_hex(), "#38BDF8");

                // Opening the Settings project editor syncs the Settings color picker.
                app.open_project_editor(pid, window, cx);
                assert_eq!(
                    app.settings_ui
                        .proj_color
                        .read(cx)
                        .value()
                        .map(|c| c.to_hex()),
                    Some("#38BDF8".to_string())
                );

                // Resetting clears the persisted override back to theme default.
                app.reset_project_text_color(pid, window, cx);
                assert!(app.workspace.project(pid).unwrap().text_color.is_none());
                assert!(project_text_color(app.workspace.project(pid).unwrap()).is_none());

                // Closing clears the overlay flag so native webviews can reappear.
                app.close_project_color_picker(cx);
                assert!(!app.any_overlay_open(cx));
                assert!(!app.project_color_state.read(cx).is_open());
            })
            .unwrap();
    });
}

#[test]
fn a_remote_projects_folder_is_typed_verified_apart_and_moved_on_save() {
    with_app(|cx, window| {
        window
            .update(cx, |app, window, cx| {
                // No saved host has this id, so Verify can't reach it.
                let host_id = Uuid::new_v4();
                let data = muxel_store::data_dir().unwrap();
                let mut remote = |name: &str, root: &str| {
                    let mut project = Project::new(name, data.join(name));
                    project.remote = Some(muxel_core::RemoteRef {
                        host_id,
                        remote_root: root.into(),
                    });
                    app.workspace.add_project(project)
                };
                let a = remote("a", "/srv/a");
                remote("b", "/srv/b");
                let local = app
                    .workspace
                    .add_project(Project::new("local", data.join("local")));
                let root_of = |app: &MuxelApp| {
                    let project = app.workspace.project(a).unwrap();
                    let remote_root = project.remote.as_ref().unwrap().remote_root.clone();
                    (remote_root, project.root_path.clone())
                };
                app.open_project_editor(a, window, cx);
                assert_eq!(app.settings_ui.proj_remote_root.read(cx).value(), "/srv/a");

                // As if a's layout was last synced with /srv/a's shared file.
                app.workspace.project_mut(a).unwrap().layout_synced = Some("f".into());
                app.layout_synced_keys.insert(a, "key".into());
                let synced = |app: &MuxelApp| {
                    let fingerprint = app.workspace.project(a).unwrap().layout_synced.clone();
                    (fingerprint, app.layout_synced_keys.get(&a).cloned())
                };

                // Its own folder respelled moves nothing.
                app.settings_ui
                    .proj_remote_root
                    .update(cx, |s, cx| s.set_value("/srv/a/", window, cx));
                app.save_project(cx);
                assert_eq!(root_of(app).0, "/srv/a");
                assert_eq!(synced(app), (Some("f".into()), Some("key".into())));

                // Another project's folder, however it's spelled, is refused.
                app.settings_ui
                    .proj_remote_root
                    .update(cx, |s, cx| s.set_value("/srv/b/", window, cx));
                assert!(app.remote_root_taken(a, "/srv/b/").is_some());
                app.save_project(cx);
                assert_eq!(root_of(app).0, "/srv/a");
                assert_eq!(synced(app), (Some("f".into()), Some("key".into())));

                // Verify says why a host it can't ask doesn't help, and moves nothing.
                app.settings_ui
                    .proj_remote_root
                    .update(cx, |s, cx| s.set_value("/srv/c", window, cx));
                app.verify_project_root(cx);
                assert!(matches!(
                    app.settings_ui.proj_root_check,
                    RemoteTestState::Failed(_)
                ));
                assert_eq!(root_of(app).0, "/srv/a");

                // Save moves the project, along with the path it shows, and the
                // row goes back to saying where it runs. The new folder's shared
                // layout file is not the one last synced.
                app.save_project(cx);
                assert_eq!(
                    root_of(app),
                    ("/srv/c".to_string(), std::path::PathBuf::from("/srv/c"))
                );
                assert_eq!(synced(app), (None, None));
                assert!(matches!(
                    app.settings_ui.proj_root_check,
                    RemoteTestState::Idle
                ));

                // A local project's folder is picked, so it has nothing typed.
                app.open_project_editor(local, window, cx);
                assert_eq!(app.settings_ui.proj_remote_root.read(cx).value(), "");
            })
            .unwrap();
    });
}
