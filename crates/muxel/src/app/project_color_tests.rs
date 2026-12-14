//! Project text-color picker state, overlay gating, and persistence tests.

use super::{MuxelApp, Project, project_text_color};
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
