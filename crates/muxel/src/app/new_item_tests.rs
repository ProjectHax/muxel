//! Making files and folders by typing their name in the file browser's tree, or
//! a path in the command palette.

use super::remote_editor_tests::{remote_project, with_app};
use super::{MuxelApp, RenameTarget, SearchItem};
use crate::theme;
use gpui::{
    AppContext as _, Context, Focusable as _, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, Window, WindowHandle, point, px,
};
use gpui_component::input::InputEvent;
use muxel_core::Project;
use std::path::{Path, PathBuf};
use uuid::Uuid;

type AppWindow = WindowHandle<MuxelApp>;

/// Run with the browser on a project in an empty folder, removed afterwards.
fn in_browser(run: impl FnOnce(&mut TestAppContext, AppWindow, &Path)) {
    with_app(|cx, window| {
        let root = std::env::temp_dir().join(format!("muxel-new-item-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        update(cx, window, |app, _, cx| {
            let pid = app.workspace.add_project(Project::new("project", &root));
            app.workspace.active_project = Some(pid);
            app.load_file_browser(pid, cx);
        });
        run(cx, window, &root);
        let _ = std::fs::remove_dir_all(&root);
    });
}

fn update<R>(
    cx: &mut TestAppContext,
    window: AppWindow,
    update: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> R,
) -> R {
    let result = window.update(cx, update).unwrap();
    cx.run_until_parked();
    result
}

/// Type `name` for a new item in `folder`, then end the typing with `event`.
fn type_item(
    cx: &mut TestAppContext,
    window: AppWindow,
    (folder, name, is_dir): (&Path, &str, bool),
    event: InputEvent,
) {
    update(cx, window, |app, window, cx| {
        app.start_new_item(folder.to_path_buf(), is_dir, window, cx);
        assert_eq!(
            app.file_browser_rows
                .iter()
                .filter(|r| r.is_draft())
                .count(),
            1
        );
        app.rename_input.update(cx, |input, cx| {
            input.set_value(name.to_string(), window, cx);
            cx.emit(event);
        });
    });
    update(cx, window, |app, _, _| {
        assert!(app.rename.is_none());
        assert!(!app.file_browser_rows.iter().any(|row| row.is_draft()));
    });
}

fn enter() -> InputEvent {
    InputEvent::PressEnter {
        secondary: false,
        shift: false,
    }
}

fn tree(cx: &mut TestAppContext, window: AppWindow) -> Vec<(String, usize, bool)> {
    update(cx, window, |app, _, _| {
        let rows = app.file_browser_rows.iter();
        rows.map(|r| (r.name.clone(), r.depth, r.is_dir)).collect()
    })
}

/// The reason the newest event in the feed gives for not making `name`.
fn refusal(cx: &mut TestAppContext, window: AppWindow, name: &str) -> Option<String> {
    update(cx, window, |app, _, _| {
        let events = std::mem::take(&mut app.notifications);
        let event = events.into_iter().next()?;
        (event.title == format!("Couldn't create “{name}”")).then_some(event.subtitle)
    })
}

#[test]
fn a_file_typed_in_the_tree_is_made_and_opens_ready_to_type_in() {
    in_browser(|cx, window, root| {
        // Started from a search's results, which the tree takes over from.
        update(cx, window, |app, window, cx| {
            app.file_browser_input
                .update(cx, |input, cx| input.set_value("zzz", window, cx));
        });
        type_item(cx, window, (root, "docs/notes.md", false), enter());
        let file = root.join("docs/notes.md");
        assert_eq!(std::fs::read(&file).unwrap(), b"");
        let shown = [("docs".into(), 0, true), ("notes.md".into(), 1, false)];
        assert_eq!(tree(cx, window), shown);
        update(cx, window, |app, window, cx| {
            let editor = app.editors[&app.active_instance.unwrap()].read(cx);
            assert_eq!(editor.path(), Some(file.as_path()));
            assert!(!editor.show_rendered(), "Markdown opens in Raw");
            let input = editor.input_for_test().read(cx).focus_handle(cx);
            assert!(input.is_focused(window));
        });

        // The same name again, and one that isn't in the folder it's typed in.
        std::fs::write(&file, "kept").unwrap();
        for is_dir in [false, true] {
            type_item(
                cx,
                window,
                (&root.join("docs"), "notes.md", is_dir),
                enter(),
            );
            let reason = refusal(cx, window, "notes.md").unwrap();
            assert_eq!(reason, "There is already a file or folder with that name.");
            type_item(cx, window, (root, "../beside", is_dir), enter());
            assert!(refusal(cx, window, "../beside").is_some());
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"kept");
        assert!(!root.with_file_name("beside").exists());
    });
}

#[test]
fn clicking_away_escape_or_no_name_makes_nothing() {
    in_browser(|cx, window, root| {
        // The window losing focus, to another app, isn't clicking away.
        update(cx, window, |app, window, cx| {
            assert!(!window.is_window_active());
            app.start_new_item(root.to_path_buf(), false, window, cx);
            app.rename_input
                .update(cx, |_, cx| cx.emit(InputEvent::Blur));
        });
        update(cx, window, |app, window, _| {
            assert!(app.rename.is_some());
            window.activate_window();
        });
        type_item(cx, window, (root, "a.md", false), InputEvent::Blur);
        type_item(cx, window, (root, " ", true), enter());
        update(cx, window, |app, window, cx| {
            app.start_new_item(root.to_path_buf(), true, window, cx);
            app.cancel_rename(cx);
        });
        assert_eq!(tree(cx, window), []);
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
        update(cx, window, |app, _, _| {
            assert!(app.notifications.is_empty())
        });
    });
}

#[test]
fn a_new_folder_shows_while_empty_and_follows_a_rename() {
    in_browser(|cx, window, root| {
        type_item(cx, window, (root, "empty", true), enter());
        assert!(root.join("empty").is_dir());
        assert_eq!(tree(cx, window), [("empty".into(), 0, true)]);
        update(cx, window, |app, _, cx| {
            app.rename_file_on_disk(&root.join("empty"), "renamed", cx);
        });
        assert_eq!(tree(cx, window), [("renamed".into(), 0, true)]);
    });
}

/// The palette's "＋ Create" row for `typed`, chosen.
fn create_in_palette(cx: &mut TestAppContext, window: AppWindow, typed: &str) -> PathBuf {
    update(cx, window, |app, window, cx| {
        app.update_search_results(typed.into(), cx);
        let Some(SearchItem::CreateFile(path)) = app.search_results.last().cloned() else {
            panic!("{typed} isn't offered");
        };
        app.activate_search_item(SearchItem::CreateFile(path.clone()), window, cx);
        path
    })
}

#[test]
fn the_palette_makes_a_new_file_and_opens_one_it_doesnt_list() {
    in_browser(|cx, window, root| {
        assert_eq!(
            create_in_palette(cx, window, "new/page.md"),
            root.join("new/page.md")
        );
        assert_eq!(std::fs::read(root.join("new/page.md")).unwrap(), b"");

        // As a file git ignores.
        std::fs::write(root.join(".env"), "KEY=1").unwrap();
        create_in_palette(cx, window, ".env");
        update(cx, window, |app, _, cx| {
            let editor = app.editors[&app.active_instance.unwrap()].read(cx);
            assert_eq!(editor.text(cx), "KEY=1");
            assert!(app.notifications.is_empty());

            app.update_search_results("../beside.md".into(), cx);
            let last = app.search_results.last();
            assert!(matches!(last, Some(SearchItem::OpenFile(_))), "outside");
        });
        assert_eq!(std::fs::read(root.join(".env")).unwrap(), b"KEY=1");
    });
}

#[test]
fn a_remote_file_just_made_can_be_saved_before_it_is_read() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        for new in [true, false] {
            let path = PathBuf::from(format!("/remote-project/{new}.md"));
            update(cx, window, |app, window, cx| {
                app.open_created_file(pid, path, new, window, cx);
                let editor = app.editors[&app.active_instance.unwrap()].read(cx);
                assert_eq!(editor.remote_pending(), !new);
                assert_eq!(editor.show_rendered(), !new);
            });
        }
        // Spelled as the host does, on a Windows client too.
        update(cx, window, |app, _, cx| {
            app.update_search_results("docs/a.md".into(), cx);
            let Some(SearchItem::CreateFile(path)) = app.search_results.last() else {
                panic!("not offered");
            };
            assert_eq!(path.to_str(), Some("/remote-project/docs/a.md"));
        });
    });
}

/// The menus open in a window that is drawn, in the `Root` an input needs there.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_right_click_on_blank_space_makes_an_item_in_the_projects_folder() {
    let root = std::env::temp_dir().join(format!("muxel-new-item-{}", Uuid::new_v4()));
    let project = root.join("project");
    let docs = project.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let storage = muxel_store::test_support::set_root(root.clone());
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let mut app = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| MuxelApp::new(window, cx));
        app = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let app = app.unwrap();
    let mut visual = VisualTestContext::from_window(window.into(), &cx);
    app.update(&mut visual, |app, cx| {
        app.show_terms = false;
        app.show_workspace_selector = false;
        app.current_workspace = Some(Uuid::new_v4());
        let pid = app.workspace.add_project(Project::new("project", &project));
        app.workspace.active_project = Some(pid);
        app.show_file_browser = true;
        app.load_file_browser(pid, cx);
    });
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(&mut visual);
    let tree = app.read_with(&visual, |app, _| {
        app.file_browser_scroll.0.borrow().base_handle.bounds()
    });
    for (place, at, folder) in [
        ("a name", tree.origin + point(px(20.), px(10.)), &docs),
        (
            "beside",
            tree.top_right() + point(px(-5.), px(10.)),
            &project,
        ),
        (
            "below",
            tree.bottom_left() + point(px(20.), px(-10.)),
            &project,
        ),
    ] {
        visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        draw(&mut visual);
        visual.simulate_keystrokes("down enter");
        app.update(&mut visual, |app, cx| {
            let made_in = match &app.rename {
                Some(RenameTarget::NewItem { folder, .. }) => Some(folder),
                _ => None,
            };
            assert_eq!(made_in, Some(folder), "{place}");
            app.cancel_rename(cx);
        });
        // A second menu, opened behind that one, would take these.
        draw(&mut visual);
        visual.simulate_keystrokes("down enter");
        app.read_with(&visual, |app, _| {
            assert!(app.rename.is_none(), "{place}: two menus");
        });
    }
    // gpui-component never lets go of a menu it opened, so gpui's leak check
    // would fail this test when the app is dropped.
    std::mem::forget(cx);
    let _ = std::fs::remove_dir_all(root);
    drop(storage);
}

#[test]
fn a_new_folder_git_ignores_stays_in_the_tree() {
    in_browser(|cx, window, root| {
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "dist*\n").unwrap();
        type_item(cx, window, (root, "dist", true), enter());
        let folders = |cx: &mut TestAppContext| {
            let rows = tree(cx, window).into_iter();
            rows.filter(|row| row.2)
                .map(|row| row.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(folders(cx), ["dist"]);
        update(cx, window, |app, _, cx| {
            app.rename_file_on_disk(&root.join("dist"), "dist2", cx);
            app.load_file_browser(app.file_browser_pid.unwrap(), cx);
        });
        assert_eq!(folders(cx), ["dist2"]);
        std::fs::remove_dir(root.join("dist2")).unwrap();
        update(cx, window, |app, _, cx| {
            app.load_file_browser(app.file_browser_pid.unwrap(), cx)
        });
        assert!(folders(cx).is_empty(), "it shows a folder that's gone");
    });
}

/// `.venv` and the like ignore everything in them. The tree has nothing to list
/// there, and showing them as empty folders would be wrong.
#[test]
fn only_an_empty_folder_shows_as_one() {
    in_browser(|cx, window, root| {
        for folder in ["cache/deep", "outer/inner", "src"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("cache/.gitignore"), "*\n").unwrap();
        std::fs::write(root.join("cache/deep/blob"), "").unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        update(cx, window, |app, _, cx| {
            app.load_file_browser(app.file_browser_pid.unwrap(), cx)
        });
        let rows = tree(cx, window);
        let names: Vec<&str> = rows.iter().map(|row| row.0.as_str()).collect();
        assert_eq!(names, ["outer", "src"]);
    });
}

/// Both use one input, which can't be drawn in two places.
#[test]
fn renaming_something_else_ends_the_naming_of_a_new_item() {
    in_browser(|cx, window, root| {
        update(cx, window, |app, window, cx| {
            app.start_new_item(root.to_path_buf(), false, window, cx);
            assert!(app.file_browser_rows.iter().any(|row| row.is_draft()));
            app.start_rename_project(app.file_browser_pid.unwrap(), window, cx);
            assert!(!app.file_browser_rows.iter().any(|row| row.is_draft()));
        });
    });
}
