//! A pane's row in the sidebar is built only near the view. Whatever moves, what
//! is in view is there, at the latest one draw later.

use super::diff_refresh_tests::{Main, with_app};
use super::{Instance, NotifKind, PaneNode, Project, RenameOrigin, add_tab};
use gpui::{
    Bounds, Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext,
    TouchPhase, VisualTestContext, point, px,
};
use uuid::Uuid;

/// The main window's sidebar, with the panes a test gave it.
struct Sidebar<'a> {
    main: &'a Main,
    cx: VisualTestContext,
}

impl<'a> Sidebar<'a> {
    fn new(cx: &mut TestAppContext, main: &'a Main) -> Self {
        let cx = VisualTestContext::from_window(main.window.into(), cx);
        Self { main, cx }
    }

    /// Add a project with `count` panes. They start nothing.
    fn project(&mut self, name: &str, count: usize) -> (Uuid, Vec<Uuid>) {
        self.main.update(&mut self.cx, |app, _, _| {
            let root = std::env::temp_dir().join(name);
            let pid = app.workspace.add_project(Project::new(name, root));
            let mut panes: Vec<Uuid> = Vec::new();
            for n in 0..count {
                let mut pane = Instance::shell(pid);
                pane.custom_name = Some(format!("{name} {n}"));
                let iid = pane.id;
                app.workspace.add_instance(pane);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                match panes.last() {
                    Some(&last) => assert!(add_tab(layout, last, iid)),
                    None => *layout = Some(PaneNode::leaf(iid)),
                }
                panes.push(iid);
            }
            (pid, panes)
        })
    }

    /// Draw it often enough to know where each row sits.
    fn settle(&mut self) {
        for _ in 0..2 {
            self.main.update(&mut self.cx, |_, _, cx| cx.notify());
            self.cx.run_until_parked();
        }
    }

    /// Change something and draw it. How many draws it took.
    fn draws(
        &mut self,
        change: impl FnOnce(&mut super::MuxelApp, &mut gpui::Context<super::MuxelApp>),
    ) -> usize {
        let frames = || super::MAIN_TEST_RENDERS.with(|count| count.get());
        let before = frames();
        self.main.update(&mut self.cx, |app, _, cx| {
            change(app, cx);
            cx.notify();
        });
        self.cx.run_until_parked();
        frames() - before
    }

    /// Change something that a single draw shows.
    fn change(
        &mut self,
        change: impl FnOnce(&mut super::MuxelApp, &mut gpui::Context<super::MuxelApp>),
    ) {
        assert_eq!(self.draws(change), 1, "drawn once");
    }

    fn view(&mut self) -> Bounds<Pixels> {
        self.cx.debug_bounds("sidebar").expect("the sidebar shows")
    }

    /// Where `pane`'s row is, if the last draw built it.
    fn row(&mut self, pane: Uuid) -> Option<Bounds<Pixels>> {
        let name = format!("inst-row-{}", pane.simple());
        self.cx.debug_bounds(name.leak())
    }

    fn in_view(&mut self, pane: Uuid) -> bool {
        let view = self.view();
        self.row(pane).is_some_and(|row| row.intersects(&view))
    }

    /// Turn the wheel over the sidebar.
    fn wheel(&mut self, down: f32) {
        let position = self.view().center();
        self.cx.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-down))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        self.cx.run_until_parked();
    }

    /// Further than it goes.
    fn wheel_to_the_end(&mut self) {
        self.wheel(100_000.0);
    }

    /// Drag the sidebar's edge until it is `width` wide, and hold it there. The
    /// pointer is where this says.
    fn drag_edge_to(&mut self, width: f32) -> Point<Pixels> {
        let view = self.view();
        let at = |x| point(x, view.center().y);
        let (edge, to) = (view.right(), view.left() + px(width));
        let none = Modifiers::none();
        self.cx
            .simulate_mouse_down(at(edge), MouseButton::Left, none);
        // The first move starts the drag.
        for x in [edge + (to - edge) / 2.0, to] {
            self.cx.simulate_mouse_move(at(x), MouseButton::Left, none);
        }
        self.cx.run_until_parked();
        at(to)
    }
}

#[test]
fn a_long_sidebar_builds_only_the_rows_near_its_view() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        let (first, last) = (panes[0], panes[129]);
        sidebar.settle();
        assert!(sidebar.in_view(first));
        assert_eq!(sidebar.row(last), None, "the far end is built");

        sidebar.wheel_to_the_end();
        assert!(sidebar.in_view(last));
        assert_eq!(sidebar.row(first), None, "the far end is built");
    });
}

/// Collapsing the project at the end leaves less to scroll, so the list comes
/// down to rows that were far above.
#[test]
fn collapsing_a_project_shows_the_rows_above_it_at_once() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, upper) = sidebar.project("upper", 80);
        let (lower, _) = sidebar.project("lower", 80);
        sidebar.settle();
        sidebar.wheel_to_the_end();
        assert_eq!(
            sidebar.row(upper[79]),
            None,
            "the upper project is far away"
        );

        sidebar.change(|app, cx| app.toggle_collapse(lower, cx));
        assert!(sidebar.in_view(upper[79]), "there is a gap");
    });
}

/// The feed holds as many entries as before, and the rows below still move.
#[test]
fn a_long_error_that_clears_shows_the_rows_below_it_at_once() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        let entry = Uuid::new_v4();
        sidebar.change(|app, _| {
            app.put_event(entry, NotifKind::Error, "Failed", "a line\n".repeat(300));
        });
        sidebar.settle();
        assert_eq!(sidebar.row(panes[0]), None, "the error fills the view");

        sidebar.change(|app, _| app.put_event(entry, NotifKind::Success, "Done", "again"));
        assert!(sidebar.in_view(panes[0]), "there is a gap");
    });
}

#[test]
fn a_right_click_below_the_rows_does_not_reopen_the_last_menu() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("short", 1);
        sidebar.settle();
        let row = sidebar.row(panes[0]).unwrap();
        let below = sidebar.view().center();
        assert!(below.y > row.bottom());
        for (at, expected) in [(row.center(), true), (below, false)] {
            let cx = &mut sidebar.cx;
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            let open = cx.update(|w, _| w.context_stack().iter().any(|c| c.contains("PopupMenu")));
            assert_eq!(open, expected);
            cx.simulate_keystrokes("escape");
        }
    });
}

/// An open menu keeps the wheel from the list, but not news from the feed above.
#[test]
fn a_rows_menu_stays_open_when_an_error_pushes_the_row_away() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        sidebar.main.update(&mut sidebar.cx, |app, _, _| {
            app.settings.confirm_close_terminal = false;
        });
        sidebar.settle();
        let at = sidebar.row(panes[0]).unwrap().center();
        let none = Modifiers::none();
        sidebar.cx.simulate_mouse_down(at, MouseButton::Right, none);
        sidebar.cx.simulate_mouse_up(at, MouseButton::Right, none);
        sidebar.cx.run_until_parked();
        let long = "a line\n".repeat(300);
        sidebar.change(|app, _| app.add_event(NotifKind::Error, "Failed", long));
        sidebar.settle();
        assert!(!sidebar.in_view(panes[0]), "the row is still in view");

        // Kill is the menu's last item.
        sidebar.cx.simulate_keystrokes("up enter");
        let open = sidebar.main.update(&mut sidebar.cx, |app, _, _| {
            app.workspace.instance(panes[0]).is_some()
        });
        assert!(!open, "the menu went with its row");
    });
}

#[test]
fn a_name_being_edited_takes_text_after_its_row_scrolls_away() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        sidebar.settle();
        sidebar.main.update(&mut sidebar.cx, |app, window, cx| {
            app.start_rename_instance(panes[0], RenameOrigin::InstanceSidebar, window, cx);
        });
        sidebar.settle();
        sidebar.wheel_to_the_end();
        sidebar.settle();

        sidebar.cx.simulate_input("typed");
        let text = sidebar.main.update(&mut sidebar.cx, |app, _, cx| {
            app.rename_input.read(cx).value().to_string()
        });
        assert!(text.contains("typed"), "the name reads {text:?}");
    });
}

/// GPUI shows every line of a text while each fits, and cuts it all down to one
/// when the first is too long.
#[test]
fn an_error_cut_short_by_a_narrower_sidebar_leaves_no_gap() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        let error = format!(
            "a first line that needs its width\n{}",
            "short\n".repeat(40)
        );
        sidebar.change(|app, _| app.add_event(NotifKind::Error, "Failed", error));
        let edge = sidebar.drag_edge_to(400.0);
        let none = Modifiers::none();
        sidebar.cx.simulate_mouse_up(edge, MouseButton::Left, none);
        sidebar.settle();
        let wide = sidebar.row(panes[0]).unwrap().top();

        // The button is still down, so nothing is saved yet.
        sidebar.drag_edge_to(160.0);
        let narrow = sidebar.row(panes[0]).unwrap().top();
        assert!(
            wide - narrow > px(200.0),
            "the error went from {wide} to {narrow}"
        );
        let view = sidebar.view();
        let rows = panes.iter().filter_map(|pane| sidebar.row(*pane));
        let lowest = rows.map(|row| row.bottom()).max().unwrap();
        assert!(
            lowest >= view.bottom(),
            "the rows end at {lowest} in {view:?}"
        );
    });
}

/// A name of many lines, which nothing but a test gives a pane, stands for
/// whatever else can move the rows.
#[test]
fn a_gap_that_nothing_announced_is_filled_by_one_more_draw() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        let name = |app: &mut super::MuxelApp, name: &str| {
            app.workspace.instance_mut(panes[0]).unwrap().custom_name = Some(name.into());
        };
        sidebar.draws(|app, _| name(app, &"a line\n".repeat(300)));
        sidebar.settle();
        assert_eq!(sidebar.row(panes[1]), None, "the name fills the view");

        assert_eq!(sidebar.draws(|app, _| name(app, "short")), 2);
        assert!(sidebar.in_view(panes[1]), "there is a gap");
    });
}

#[test]
fn a_sidebar_without_a_gap_is_drawn_no_more_than_asked() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("long", 130);
        for size in [11.0, 12.0, 13.0, 14.0, 15.0, 17.0, 20.0] {
            sidebar
                .cx
                .update(|_, cx| crate::theme::set_ui_font_size(size, cx));
            sidebar.wheel(-100_000.0);
            sidebar.settle();
            for _ in 0..12 {
                assert_eq!(sidebar.draws(|_, _| {}), 1, "at a text size of {size}");
                let built = panes.iter().filter(|pane| sidebar.row(**pane).is_some());
                assert!(built.count() < 130, "at a text size of {size}");
                sidebar.wheel(317.3);
            }
        }
    });
}
