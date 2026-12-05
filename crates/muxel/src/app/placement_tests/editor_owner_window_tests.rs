use super::super::{FindHit, MuxelApp, OpenFocus, ResourceOrigin, WorkspaceWindow};
use super::{open_file, pane, project, secondary_window, text_file, with_app};
use gpui::{TestAppContext, WindowHandle};
use std::path::PathBuf;
use uuid::Uuid;

struct EditorInSecondary {
    main_project: Uuid,
    caller: Uuid,
    owner: WindowHandle<WorkspaceWindow>,
    editor: Uuid,
    path: PathBuf,
}

fn editor_in_secondary(cx: &mut TestAppContext, main: WindowHandle<MuxelApp>) -> EditorInSecondary {
    let main_project = project(cx, main, "main");
    let secondary_project = project(cx, main, "secondary");
    let owner = secondary_window(cx, main, secondary_project);
    let (caller, path) = main
        .update(cx, |app, _, _| {
            (
                pane(app, main_project, None),
                // The main project's Find can return this path even though
                // the secondary window already has an editor open for it.
                text_file(app, main_project, "notes.txt"),
            )
        })
        .unwrap();
    std::fs::write(&path, "first\nsecond\nthird\n").unwrap();
    let editor = open_file(
        cx,
        main,
        owner,
        secondary_project,
        &path,
        ResourceOrigin::Chrome { near: None },
    );
    EditorInSecondary {
        main_project,
        caller,
        owner,
        editor,
        path,
    }
}

#[test]
fn a_link_jumps_to_its_position_in_the_editors_secondary_window() {
    with_app(|cx, main| {
        let file = editor_in_secondary(cx, main);
        main.update(cx, |app, window, cx| {
            let link = muxel_terminal::OpenLink {
                url: format!("{}#L2C3", muxel_terminal::file_uri(&file.path)),
                pane: file.caller,
            };
            app.on_open_link(&link, window, cx);
            let editor = app.editors[&file.editor].read(cx);
            assert_eq!(editor.cursor(cx).line, 1);
            assert_eq!(editor.cursor(cx).character, 2);
            assert_eq!(
                editor.last_input_window_for_test(),
                Some(file.owner.window_id()),
                "the line jump used the link caller's window"
            );
        })
        .unwrap();
    });
}

#[test]
fn reopening_a_changed_file_reloads_it_in_the_editors_secondary_window() {
    with_app(|cx, main| {
        let file = editor_in_secondary(cx, main);
        let contents = "changed on disk\n";
        std::fs::write(&file.path, contents).unwrap();
        main.update(cx, |app, window, cx| {
            let reused = app.open_editor_at(
                file.main_project,
                Some(file.path),
                ResourceOrigin::Pane(file.caller),
                OpenFocus::Focus,
                window,
                cx,
            );
            assert_eq!(reused, Some(file.editor));
            let editor = app.editors[&file.editor].read(cx);
            assert_eq!(editor.text(cx), contents);
            assert_eq!(
                editor.last_input_window_for_test(),
                Some(file.owner.window_id()),
                "the reload used the caller's window"
            );
        })
        .unwrap();
    });
}

#[test]
fn a_find_hit_jumps_to_its_line_in_the_editors_secondary_window() {
    with_app(|cx, main| {
        let file = editor_in_secondary(cx, main);
        main.update(cx, |app, window, cx| {
            app.activate_find_hit(
                FindHit {
                    path: file.path,
                    line: 2,
                    text: "third".into(),
                },
                window,
                cx,
            );
            let editor = app.editors[&file.editor].read(cx);
            assert_eq!(editor.cursor(cx).line, 2);
            assert_eq!(
                editor.last_input_window_for_test(),
                Some(file.owner.window_id()),
                "the find jump used the caller's window"
            );
        })
        .unwrap();
    });
}
