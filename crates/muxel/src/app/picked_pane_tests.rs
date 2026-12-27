//! What you type after picking a pane with the mouse, outside the pane, goes into it.

use super::diff_refresh_tests::{Fixture, Main, with_app};
use super::hotbar::MainView;
use super::{NotifKind, OpenFocus, Project, ResourceOrigin};
use gpui::{
    App, AppContext as _, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, Size, TestAppContext, VisualTestContext, Window, point, px, size,
};
use muxel_core::{PaneNode, SplitDirection};
use uuid::Uuid;

/// Open a file of the project in a pane, and be in it.
fn open_file(cx: &mut TestAppContext, main: &Main, pid: Uuid, name: &str) -> Uuid {
    main.update(cx, |app, window, cx| {
        let file = app.workspace.project(pid).unwrap().root_path.join(name);
        let near = ResourceOrigin::Chrome { near: None };
        app.open_editor_at(pid, Some(file), near, OpenFocus::Focus, window, cx)
            .unwrap()
    })
}

/// Two projects with a file open in each. The second one is on screen, and you're in its pane.
fn two_projects(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> [(Uuid, Uuid); 2] {
    let first = open_file(cx, main, fx.pid, "notes.txt");
    let other = main.update(cx, |app, window, cx| {
        let other = Project::new("other", fx.b.path());
        let other = app.workspace.add_project(other);
        app.select_project(other, window, cx);
        other
    });
    let second = open_file(cx, main, other, "notes.txt");
    assert_eq!(type_a_letter(cx, main, second), 1);
    [(fx.pid, first), (other, second)]
}

/// Type an x in the window. Returns how many `pane` has then.
fn type_a_letter(cx: &mut TestAppContext, main: &Main, pane: Uuid) -> usize {
    cx.simulate_input(main.window.into(), "x");
    cx.run_until_parked();
    letters(cx, main, pane)
}

fn letters(cx: &mut TestAppContext, main: &Main, pane: Uuid) -> usize {
    main.update(cx, |app, _, cx| {
        app.editors[&pane].read(cx).text(cx).matches('x').count()
    })
}

/// What's drawn as `name`, and a mouse to press it with.
fn find(cx: &mut TestAppContext, main: &Main, name: String) -> (VisualTestContext, Point<Pixels>) {
    cx.run_until_parked();
    let mut cx = VisualTestContext::from_window(main.window.into(), cx);
    let at = cx.debug_bounds(name.leak()).expect("it's drawn").center();
    (cx, at)
}

fn click(cx: &mut TestAppContext, main: &Main, name: String) {
    let (mut mouse, at) = find(cx, main, name);
    mouse.simulate_click(at, Modifiers::none());
}

#[test]
fn you_can_type_after_a_click_on_a_projects_name() {
    with_app(|cx, main, fx| {
        let projects = two_projects(cx, main, fx);
        // The second time it's on screen already.
        for (row, letters) in [(0, 1), (0, 2), (1, 2)] {
            click(cx, main, format!("proj-row-{row}"));
            let (pid, pane) = projects[row];
            main.update(cx, |app, _, _| {
                assert_eq!(app.workspace.active_project, Some(pid));
                assert_eq!(app.active_instance, Some(pane));
            });
            assert_eq!(type_a_letter(cx, main, pane), letters, "row {row}");
        }
    });
}

/// The press selects it, so it's the one you are in after moving it.
#[test]
fn you_can_type_in_a_project_after_dragging_it() {
    with_app(|cx, main, fx| {
        let [(first, pane), (second, _)] = two_projects(cx, main, fx);
        let (_, to) = find(cx, main, "proj-row-1".into());
        let (mut mouse, from) = find(cx, main, "proj-row-0".into());
        mouse.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        for at in [from + point(px(0.0), px(8.0)), to] {
            mouse.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
        }
        mouse.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            let projects = app.workspace.projects.iter().map(|project| project.id);
            assert_eq!(projects.collect::<Vec<_>>(), [second, first]);
            assert_eq!(app.workspace.active_project, Some(first));
        });
        assert_eq!(type_a_letter(cx, main, pane), 1);
    });
}

#[test]
fn you_can_type_after_a_click_on_a_notification() {
    with_app(|cx, main, fx| {
        let [(_, pane), _] = two_projects(cx, main, fx);
        let note = main.update(cx, |app, _, cx| {
            app.add_notification(pane, NotifKind::Blocked, "Agent", "project");
            cx.notify();
            app.notifications.last().unwrap().id
        });
        click(cx, main, format!("notification {}", note.simple()));
        main.update(cx, |app, _, _| assert_eq!(app.active_instance, Some(pane)));
        assert_eq!(type_a_letter(cx, main, pane), 1);
    });
}

#[test]
fn you_can_type_after_a_click_in_the_dashboard() {
    with_app(|cx, main, fx| {
        let [(_, pane), _] = two_projects(cx, main, fx);
        main.update(cx, |app, _, cx| {
            app.main_view = MainView::Dashboard;
            cx.notify();
        });
        click(cx, main, format!("dashboard {}", pane.simple()));
        main.update(cx, |app, _, _| assert_eq!(app.active_instance, Some(pane)));
        assert_eq!(type_a_letter(cx, main, pane), 1);
    });
}

/// A click before the window is drawn again, as when muxel is busy.
fn click_undrawn(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let down = MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    };
    let up = MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    };
    window.dispatch_event(PlatformInput::MouseDown(down), cx);
    window.dispatch_event(PlatformInput::MouseUp(up), cx);
}

/// What you type arrives as a whole or not at all: with its first key missing, a line can
/// be another command.
#[test]
fn a_key_before_the_pane_is_drawn_leaves_the_keyboard_with_the_window() {
    #[derive(Debug)]
    enum Then {
        Nothing,
        Key,
        PressElsewhere,
    }
    with_app(|cx, main, fx| {
        let [(_, pane), _] = two_projects(cx, main, fx);
        for (then, gets) in [
            (Then::Nothing, 1),
            (Then::Key, 0),
            (Then::PressElsewhere, 0),
        ] {
            click(cx, main, "proj-row-1".into());
            let before = letters(cx, main, pane);
            let (_, at) = find(cx, main, "proj-row-0".into());
            cx.update_window(main.window.into(), |_, window, cx| {
                click_undrawn(at, window, cx);
                match then {
                    Then::Nothing => {}
                    Then::Key => {
                        window.dispatch_keystroke(Keystroke::parse("x").unwrap(), cx);
                    }
                    // Below the projects.
                    Then::PressElsewhere => {
                        click_undrawn(at + point(px(0.0), px(300.0)), window, cx);
                    }
                }
            })
            .unwrap();
            cx.run_until_parked();
            main.update(cx, |app, _, _| assert_eq!(app.active_instance, Some(pane)));
            let now = type_a_letter(cx, main, pane);
            assert_eq!(now - before, gets, "{then:?}");
        }
    });
}

/// Its sizes are those of a bigger window, as after dragging the border between panes there.
fn lined_up(direction: SplitDirection, children: Vec<PaneNode>) -> PaneNode {
    PaneNode::Split {
        direction,
        sizes: vec![1000.0; children.len()],
        children,
    }
}

/// A selected pane, how far the panes are scrolled, the room for them, and how many letters
/// the pane gets.
type Case = (usize, f32, Size<Pixels>, usize);

/// The first project has a file open in each of four panes. For each case, go to the other
/// project, change the window's size there, click the first one's name and type a letter.
fn click_and_type(layout: impl Fn([PaneNode; 4]) -> PaneNode, cases: &[Case]) {
    with_app(|cx, main, fx| {
        let [(pid, first), _] = two_projects(cx, main, fx);
        let panes = [
            first,
            open_file(cx, main, pid, "second.txt"),
            open_file(cx, main, pid, "third.txt"),
            open_file(cx, main, pid, "fourth.txt"),
        ];
        main.update(cx, |app, _, cx| {
            app.workspace.project_mut(pid).unwrap().layout =
                Some(layout(panes.map(PaneNode::leaf)));
            cx.notify();
        });
        cx.run_until_parked();
        let around = main.update(cx, |app, window, _| {
            window.viewport_size() - app.panes_scroll[&pid].bounds().size
        });

        for &(ix, scrolled, room, gets) in cases {
            let case = format!("pane {ix}, scrolled by {scrolled}, {room:?}");
            main.update(cx, |app, window, cx| {
                app.focus_instance(panes[ix], window, cx);
                app.panes_scroll[&pid].set_offset(point(px(scrolled), px(0.0)));
            });
            click(cx, main, "proj-row-1".into());
            VisualTestContext::from_window(main.window.into(), cx).simulate_resize(around + room);
            click(cx, main, "proj-row-0".into());
            main.update(cx, |app, _, _| {
                assert_eq!(app.active_instance, Some(panes[ix]), "{case}");
                let off = app.panes_scroll[&pid].bounds().size - room;
                assert!(
                    off.width.abs() < px(1.0) && off.height.abs() < px(1.0),
                    "{case}"
                );
            });
            let mut expected = panes.map(|pane| letters(cx, main, pane));
            expected[ix] += gets;
            type_a_letter(cx, main, panes[ix]);
            let now = panes.map(|pane| letters(cx, main, pane));
            assert_eq!(now, expected, "{case}");
        }
    });
}

/// Each pane is all in sight when there's room for all, also in a window that is smaller or
/// bigger than the last time they were drawn, and with edges between two pixels.
#[test]
fn a_pane_that_fits_gets_the_keys_after_a_click() {
    let grid = |[a, b, c, d]: [PaneNode; 4]| {
        let above = lined_up(SplitDirection::Horizontal, vec![a, b]);
        let below = lined_up(SplitDirection::Horizontal, vec![c, d]);
        lined_up(SplitDirection::Vertical, vec![above, below])
    };
    let rooms = [
        (1200.0, 600.0),
        (683.3, 251.7),
        (1000.8, 500.4),
        (701.6, 333.1),
    ];
    let mut cases = Vec::new();
    for pane in [3, 1, 2, 0] {
        for (width, height) in rooms {
            cases.push((pane, 0.0, size(px(width), px(height)), 1));
        }
    }
    click_and_type(grid, &cases);
}

/// Panes side by side scroll when there's no room for all. One that is cut off just a bit gets
/// no keys either: the window keeps them until you click into the pane, on purpose.
#[test]
fn a_pane_partly_out_of_sight_in_a_row_gets_no_keys_after_a_click() {
    let row = |panes: [PaneNode; 4]| lined_up(SplitDirection::Horizontal, panes.into());
    let room = size(px(668.0), px(400.0));
    let (start, a_bit, end) = (0.0, -12.0, -1000.0);
    let cases = [
        (0, start, room, 1),
        (1, start, room, 0),
        (1, a_bit, room, 1),
        (2, start, room, 0),
        (3, end, room, 1),
        (2, end, room, 0),
        (0, end, room, 0),
    ];
    click_and_type(row, &cases);
}

/// The one below scrolls with the row above it, and its lines begin at its left edge.
#[test]
fn a_wide_pane_below_a_row_gets_no_keys_after_a_click() {
    let mixed = |[a, b, c, below]: [PaneNode; 4]| {
        let row = lined_up(SplitDirection::Horizontal, vec![a, b, c]);
        lined_up(SplitDirection::Vertical, vec![row, below])
    };
    let room = size(px(668.0), px(400.0));
    let (start, end) = (0.0, -1000.0);
    let cases = [
        (0, start, room, 1),
        (3, start, room, 0),
        (3, end, room, 0),
        (2, end, room, 1),
    ];
    click_and_type(mixed, &cases);
}

/// Nothing scrolls downwards. Of the last pane there's only the top, without the line you
/// would type in.
#[test]
fn a_pane_cut_off_at_the_bottom_gets_no_keys_after_a_click() {
    let column = |panes: [PaneNode; 4]| lined_up(SplitDirection::Vertical, panes.into());
    let room = size(px(668.0), px(396.0));
    let cases = [(0, 0.0, room, 1), (2, 0.0, room, 1), (3, 0.0, room, 0)];
    click_and_type(column, &cases);
}

/// The Broadcast bar stays open over the panes, and can cover the line you would type in.
#[test]
fn no_pane_gets_keys_after_a_click_with_broadcast_open() {
    with_app(|cx, main, fx| {
        let [(pid, pane), (_, other)] = two_projects(cx, main, fx);
        for (open, gets) in [(true, 0), (false, 1)] {
            main.update(cx, |app, window, cx| app.toggle_broadcast(window, cx));
            click(cx, main, "proj-row-0".into());
            main.update(cx, |app, _, _| {
                assert_eq!(app.broadcasting, open);
                assert_eq!(app.workspace.active_project, Some(pid));
                assert_eq!(app.active_instance, Some(pane));
            });
            assert_eq!(type_a_letter(cx, main, pane), gets, "open: {open}");
            assert_eq!(letters(cx, main, other), 1);
        }
    });
}
