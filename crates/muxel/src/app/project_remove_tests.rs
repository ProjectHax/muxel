//! Removing a project closes its editors, and deleting the workspace you're in takes away
//! the way back to them. The question before it names what was typed in them.

use super::diff_refresh_tests::{Main, with_app};
use super::{OpenFocus, Project, ResourceOrigin, WorkspaceMeta};
use gpui::{EntityInputHandler as _, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use uuid::Uuid;

const NOTES: &str = "diff fixture: notes.txt";

/// Open the project's `notes.txt` in a pane.
fn open_notes(cx: &mut TestAppContext, main: &Main, pid: Uuid) -> Uuid {
    let iid = main.update(cx, |app, window, cx| {
        let root = app.workspace.project(pid).unwrap().root_path.clone();
        let near = ResourceOrigin::Chrome { near: None };
        let file = Some(root.join("notes.txt"));
        app.open_editor_at(pid, file, near, OpenFocus::Focus, window, cx)
            .unwrap()
    });
    cx.run_until_parked();
    iid
}

/// Also what you do in a pane's own window, which a question in this one doesn't cover.
fn type_in(cx: &mut TestAppContext, main: &Main, pane: Uuid) {
    main.update(cx, |app, window, cx| {
        let input = app.editors[&pane].read(cx).input_for_test();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(None, "typed, ", window, cx);
        });
    });
    cx.run_until_parked();
}

/// What is in the pane, or `None` once it's closed.
fn text(cx: &mut TestAppContext, main: &Main, pane: Uuid) -> Option<String> {
    main.update(cx, |app, _, cx| {
        app.editors.get(&pane).map(|pane| pane.read(cx).text(cx))
    })
}

fn drawn(cx: &mut TestAppContext, main: &Main) -> VisualTestContext {
    let mut visual = VisualTestContext::from_window(main.window.into(), cx);
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual
}

/// Click what is on screen as `name`.
fn click(cx: &mut TestAppContext, main: &Main, name: &'static str) {
    let mut visual = drawn(cx, main);
    let at = visual.debug_bounds(name).expect(name).center();
    visual.simulate_click(at, Modifiers::none());
    visual.run_until_parked();
}

/// Choose **Remove**, the last item in the menu of the first project in the sidebar.
fn choose_remove(cx: &mut TestAppContext, main: &Main) {
    // gpui-component never lets go of a menu it opened, so gpui's leak check would fail
    // this test when the app is dropped.
    std::mem::forget(cx.clone());
    let mut visual = drawn(cx, main);
    let row = visual.debug_bounds("proj-row-0").expect("the row is drawn");
    visual.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    drawn(cx, main).simulate_keystrokes("up enter");
    cx.run_until_parked();
}

/// Whether a question is on screen and names `row`.
fn names(cx: &mut TestAppContext, main: &Main, row: &'static str) -> bool {
    let mut visual = drawn(cx, main);
    let asked = visual.debug_bounds("confirm-ok").is_some();
    assert!(asked, "no question");
    visual.debug_bounds(row).is_some()
}

#[test]
fn removing_a_project_names_its_unsaved_text() {
    with_app(|cx, main, fx| {
        let other = main.update(cx, |app, _, _| {
            app.workspace
                .add_project(Project::new("other", fx.b.path()))
        });
        let [others, notes] = [other, fx.pid].map(|pid| {
            let pane = open_notes(cx, main, pid);
            type_in(cx, main, pane);
            pane
        });
        let typed = Some("typed, first\n".to_string());
        assert_eq!(text(cx, main, notes), typed);

        choose_remove(cx, main);
        assert!(names(cx, main, NOTES));
        assert!(!names(cx, main, "other: notes.txt"));
        click(cx, main, "confirm-cancel");
        assert_eq!(text(cx, main, notes), typed);

        choose_remove(cx, main);
        click(cx, main, "confirm-ok");
        assert_eq!(text(cx, main, notes), None);
        assert_eq!(text(cx, main, others), typed);
    });
}

#[test]
fn text_typed_while_muxel_asks_about_a_project_is_named_before_it_goes() {
    with_app(|cx, main, fx| {
        let notes = open_notes(cx, main, fx.pid);
        choose_remove(cx, main);
        assert!(!names(cx, main, NOTES));
        // The second time, the question already names the file.
        for _ in 0..2 {
            type_in(cx, main, notes);
            click(cx, main, "confirm-ok");
            assert!(text(cx, main, notes).is_some(), "the text is gone");
            assert!(names(cx, main, NOTES));
        }
        click(cx, main, "confirm-ok");
        assert_eq!(text(cx, main, notes), None);
    });
}

#[test]
fn a_project_with_everything_saved_is_removed_after_one_question() {
    with_app(|cx, main, fx| {
        let notes = open_notes(cx, main, fx.pid);
        choose_remove(cx, main);
        assert!(!names(cx, main, "unsaved-editors"));
        click(cx, main, "confirm-ok");
        assert_eq!(text(cx, main, notes), None);
        main.update(cx, |app, _, _| {
            assert!(app.workspace.project(fx.pid).is_none())
        });
    });
}

#[test]
fn deleting_the_workspace_you_are_in_names_its_unsaved_text() {
    with_app(|cx, main, fx| {
        let notes = open_notes(cx, main, fx.pid);
        type_in(cx, main, notes);
        let [here, other] = main.update(cx, |app, _, cx| {
            let ids = [app.current_workspace.unwrap(), Uuid::new_v4()];
            app.update_workspaces_index(|index| {
                index.workspaces.extend(ids.map(|id| WorkspaceMeta {
                    id,
                    name: "fixture".into(),
                }));
            });
            app.open_workspace_selector(cx);
            ids.map(|id| -> &'static str { format!("del-workspace-{id}").leak() })
        });
        click(cx, main, other);
        assert!(!names(cx, main, "unsaved-editors"));
        click(cx, main, "confirm-cancel");

        click(cx, main, here);
        assert!(names(cx, main, NOTES));
        type_in(cx, main, notes);
        click(cx, main, "confirm-ok");
        assert!(names(cx, main, NOTES));
        main.update(cx, |app, _, _| {
            assert!(app.current_workspace.is_some(), "it's deleted")
        });
        click(cx, main, "confirm-ok");
        main.update(cx, |app, _, _| assert_eq!(app.current_workspace, None));
    });
}
