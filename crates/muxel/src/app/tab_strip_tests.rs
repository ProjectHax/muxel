//! Exercise the actual pane strip, popup actions and browser overlay ownership.

use super::popout_lifecycle_tests::with_visual_app as with_app;
use super::{
    Instance, MuxelApp, PaneNode, Project, RenameOrigin, SecondaryWindow, WorkspaceWindow,
};
use gpui::{
    AppContext, Bounds, Context, Entity, Focusable, IntoElement, Keystroke, Modifiers, MouseButton,
    ParentElement, Pixels, Render, ScrollDelta, ScrollWheelEvent, Styled, TouchPhase,
    VisualTestContext, Window, div, point, px, size,
};
use gpui_component::input::{Input, InputState};
use muxel_core::{SplitDirection, add_tab, remove, set_tab_order, split};
use std::{cell::Cell, rc::Rc};
use uuid::Uuid;

fn fixture(cx: &mut VisualTestContext, app: &Entity<MuxelApp>, count: usize) -> (Uuid, Vec<Uuid>) {
    cx.simulate_resize(size(px(1400.0), px(800.0)));
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.sidebar_collapsed = false;
            app.current_workspace = Some(Uuid::new_v4());
            app.main_window = Some(window.window_handle());
            let root = muxel_store::data_dir().unwrap().join("tabs");
            std::fs::create_dir_all(&root).unwrap();
            let project = app.workspace.add_project(Project::new("Tabs", root));
            app.workspace.active_project = Some(project);
            let mut tabs = Vec::new();
            for index in 0..count {
                let mut instance = Instance::editor(project, None);
                instance.custom_name = Some(format!("Readable page {index:02}"));
                instance.pinned = index == 0;
                let iid = instance.id;
                app.workspace.add_instance(instance);
                let layout = &mut app.workspace.project_mut(project).unwrap().layout;
                if let Some(&first) = tabs.first() {
                    assert!(add_tab(layout, first, iid));
                } else {
                    *layout = Some(PaneNode::leaf(iid));
                }
                tabs.push(iid);
            }
            app.focus_instance_from_pointer(*tabs.last().unwrap(), window, cx);
            let pane = match app
                .workspace
                .project(project)
                .unwrap()
                .layout
                .as_ref()
                .unwrap()
            {
                PaneNode::Leaf(leaf) => leaf.pane_id,
                _ => unreachable!(),
            };
            cx.notify();
            (pane, tabs)
        })
    })
}

fn frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn frames(cx: &mut VisualTestContext) {
    for _ in 0..8 {
        frame(cx);
    }
}

fn bounds(cx: &mut VisualTestContext, id: String) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(id.leak())
}

fn overlay(cx: &mut VisualTestContext, app: &Entity<MuxelApp>) -> bool {
    cx.update(|_, cx| app.read(cx).any_overlay_open(cx))
}

fn wheel(cx: &mut VisualTestContext, viewport: Bounds<Pixels>, delta: Pixels) {
    cx.simulate_event(ScrollWheelEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), delta)),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
    });
    frames(cx);
}

fn scroll_away_from_first(
    cx: &mut VisualTestContext,
    app: &Entity<MuxelApp>,
) -> (Vec<Uuid>, Bounds<Pixels>) {
    let (_, tabs) = fixture(cx, app, 14);
    cx.simulate_resize(size(px(1000.0), px(800.0)));
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.focus_instance_from_pointer(tabs[0], window, cx)
        })
    });
    frames(cx);
    let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
    wheel(cx, row, px(-10000.0));
    let first = bounds(cx, format!("tab-{}", tabs[0].simple())).unwrap();
    assert!(first.right() < row.left());
    (tabs, row)
}

#[test]
fn closing_a_distant_background_tab_keeps_the_scrolled_end_in_view() {
    with_app(|app, cx| {
        let (tabs, row) = scroll_away_from_first(cx, &app);
        let close = bounds(cx, format!("tabx-{}", tabs[11].simple())).expect("visible close");
        cx.simulate_click(close.center(), Modifiers::none());
        frames(cx);
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert!(app.workspace.instance(tabs[11]).is_none());
            assert_eq!(app.active_instance, Some(tabs[0]));
        });
        let last = bounds(cx, format!("tab-{}", tabs[13].simple())).unwrap();
        assert!(
            (last.right() - row.right()).abs() < px(1.0),
            "jumped after closing: {last:?}"
        );
    });
}

#[test]
fn renaming_a_background_tab_keeps_the_focused_field_in_view() {
    with_app(|app, cx| {
        let (tabs, row) = scroll_away_from_first(cx, &app);
        let last = tabs[13];
        // Invoke the tab context menu's Rename action without selecting the tab.
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.start_rename_instance(last, RenameOrigin::PaneTab, window, cx)
            })
        });
        frames(cx);
        cx.update(|window, cx| {
            let app = app.read(cx);
            assert!(
                app.rename_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert_eq!(app.active_instance, Some(tabs[0]));
        });
        let edit = bounds(cx, format!("tab-{}", last.simple())).unwrap();
        assert!(
            edit.left() >= row.left() && edit.right() <= row.right() + px(0.5),
            "focused rename outside the row: {edit:?}"
        );
        cx.simulate_keystrokes("enter");
        frames(cx);
        assert!(cx.update(|_, cx| app.read(cx).rename.is_none()));
        assert!(
            bounds(cx, format!("tab-{}", tabs[0].simple()))
                .unwrap()
                .right()
                < row.left()
        );
    });
}

#[test]
fn closing_the_first_tab_keeps_the_menu_and_the_offset_on_every_frame() {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        cx.simulate_resize(size(px(1000.0), px(800.0)));
        frames(cx);
        let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        wheel(cx, row, px(10000.0));
        wheel(cx, row, px(-20.0));
        let before = bounds(cx, format!("tab-{}", tabs[0].simple())).unwrap();
        assert!((row.left() - before.left() - px(20.0)).abs() < px(0.5));
        let close = bounds(cx, format!("tabx-{}", tabs[0].simple())).unwrap();
        cx.simulate_click(close.center(), Modifiers::none());
        assert!(cx.update(|_, cx| app.read(cx).workspace.instance(tabs[0]).is_none()));
        for _ in 0..6 {
            frame(cx);
            assert!(
                bounds(cx, format!("tab-overflow-{pane}")).is_some(),
                "menu blinked"
            );
            let after = bounds(cx, format!("tab-{}", tabs[1].simple())).unwrap();
            assert!(
                (after.left() - before.left()).abs() < px(0.5),
                "lost offset: {after:?}"
            );
        }
        assert!(bounds(cx, format!("tabrow-{}", tabs[1].simple())).is_some());
        open(cx, pane);
        assert!(overlay(cx, &app));
        let first = bounds(cx, format!("tab-overflow-row-{}", tabs[1])).unwrap();
        cx.simulate_click(first.center(), Modifiers::none());
        frames(cx);
        assert!(!overlay(cx, &app));
        assert_eq!(
            cx.update(|_, cx| app.read(cx).active_instance),
            Some(tabs[1])
        );
        right_click_input(cx);
    });
}

/// Open an empty editor in a pane of its own without selecting it.
fn split_off(
    cx: &mut VisualTestContext,
    app: &Entity<MuxelApp>,
    target: Uuid,
    direction: SplitDirection,
) -> Uuid {
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            let pid = app.workspace.instance(target).unwrap().project_id;
            let instance = Instance::editor(pid, None);
            let iid = instance.id;
            app.workspace.add_instance(instance);
            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
            assert!(split(layout, target, direction, iid));
            cx.notify();
            iid
        })
    })
}

/// How far the row is scrolled.
fn place(cx: &mut VisualTestContext, first: Uuid) -> Pixels {
    let row = bounds(cx, format!("tabrow-{}", first.simple())).unwrap();
    let tab = bounds(cx, format!("tab-{}", first.simple())).unwrap();
    row.left() - tab.left()
}

/// Scroll a crowded pane away from its selected last tab, change what is around
/// it, and expect the same place and a count that never went away.
fn keeps_its_place(change: impl FnOnce(&mut VisualTestContext, &Entity<MuxelApp>, Uuid, Uuid)) {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        let neighbor = split_off(cx, &app, tabs[13], SplitDirection::Horizontal);
        frames(cx);
        let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        wheel(cx, row, px(250.0));
        let before = place(cx, tabs[0]);
        let last = bounds(cx, format!("tab-{}", tabs[13].simple())).unwrap();
        assert!(before > px(0.0) && last.left() > row.right());
        change(cx, &app, tabs[13], neighbor);
        let mut blinked = false;
        for _ in 0..8 {
            frame(cx);
            blinked |= bounds(cx, format!("tab-overflow-{pane}")).is_none();
        }
        let after = place(cx, tabs[0]);
        assert!(
            (after - before).abs() < px(0.5),
            "scrolled to {before:?}, came back at {after:?}"
        );
        assert!(!blinked, "the count went away");
    });
}

#[test]
fn switching_projects_keeps_the_scrolled_place() {
    keeps_its_place(|cx, app, _, _| {
        for back in [false, true] {
            cx.update(|window, cx| {
                app.update(cx, |app, cx| {
                    let pid = if back {
                        app.workspace.projects[0].id
                    } else {
                        let root = muxel_store::data_dir().unwrap();
                        app.workspace.add_project(Project::new("Other", root))
                    };
                    app.select_project(pid, window, cx);
                })
            });
            if !back {
                frames(cx);
            }
        }
    });
}

#[test]
fn maximizing_and_restoring_keeps_the_scrolled_place() {
    keeps_its_place(|cx, app, tab, _| {
        let narrow = bounds(cx, format!("tab-{}", tab.simple())).unwrap();
        cx.update(|window, cx| app.update(cx, |app, cx| app.toggle_maximize(tab, window, cx)));
        frames(cx);
        // The wide row can't scroll as far, so its end is in view.
        let wide = bounds(cx, format!("tab-{}", tab.simple())).unwrap();
        assert!(wide.left() != narrow.left());
        cx.update(|window, cx| app.update(cx, |app, cx| app.toggle_maximize(tab, window, cx)));
    });
}

#[test]
fn splitting_a_neighbor_keeps_the_scrolled_place() {
    keeps_its_place(|cx, app, _, neighbor| {
        split_off(cx, app, neighbor, SplitDirection::Vertical);
    });
}

#[test]
fn closing_a_neighbor_keeps_the_scrolled_place() {
    // Three panes, so the crowded one keeps its width when one closes.
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        let neighbor = split_off(cx, &app, tabs[13], SplitDirection::Horizontal);
        let below = split_off(cx, &app, neighbor, SplitDirection::Vertical);
        frames(cx);
        let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        wheel(cx, row, px(250.0));
        let before = place(cx, tabs[0]);
        cx.update(|_, cx| app.update(cx, |app, cx| app.request_close_instance(below, cx)));
        frame(cx);
        assert!(cx.update(|_, cx| app.read(cx).workspace.instance(below).is_none()));
        let blinked = bounds(cx, format!("tab-overflow-{pane}")).is_none();
        frames(cx);
        let after = place(cx, tabs[0]);
        assert!(
            (after - before).abs() < px(0.5),
            "scrolled to {before:?}, came back at {after:?}"
        );
        assert!(!blinked, "the count went away");
    });
}

#[test]
fn choosing_a_tab_from_another_project_brings_it_into_view() {
    with_app(|app, cx| {
        let (tabs, row) = scroll_away_from_first(cx, &app);
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let root = muxel_store::data_dir().unwrap();
                let other = app.workspace.add_project(Project::new("Other", root));
                app.select_project(other, window, cx);
            })
        });
        frames(cx);
        // The sidebar row of the tab its pane already shows.
        cx.update(|window, cx| app.update(cx, |app, cx| app.select_instance(tabs[0], window, cx)));
        frames(cx);
        let first = bounds(cx, format!("tab-{}", tabs[0].simple())).unwrap();
        assert!(first.left() >= row.left() && first.right() <= row.right());
    });
}

#[test]
fn fourteen_tabs_keep_readable_titles_and_reveal_the_last_selection() {
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 14);
        frames(cx);
        let rem = cx.update(|window, _| window.rem_size());
        for tab in &tabs {
            let title = bounds(cx, format!("tab-name-{tab}")).unwrap();
            // The title container includes its quarter-rem inset.
            assert!(
                title.size.width + px(0.5) >= rem * 3.75,
                "less than 3.5 rem for the title: {title:?}"
            );
        }
        let viewport = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        let last = bounds(cx, format!("tab-{}", tabs[13].simple())).unwrap();
        assert!(last.left() >= viewport.left() && last.right() <= viewport.right() + px(0.5));
        let plus = bounds(cx, format!("newtab-{}", tabs[13].simple())).unwrap();
        assert!(plus.left() >= viewport.right() - px(0.5) && plus.right() <= px(1400.0));
        wheel(cx, viewport, px(10000.0));
        assert_eq!(
            bounds(cx, format!("newtab-{}", tabs[13].simple())),
            Some(plus)
        );
    });
}

#[test]
fn the_overflow_menu_lists_all_tabs_in_order_selects_and_marks_the_overlay() {
    with_app(|app, visual| {
        let (pane, tabs) = fixture(visual, &app, 14);
        frames(visual);
        assert!(!overlay(visual, &app));
        let button = bounds(visual, format!("tab-overflow-{pane}")).expect("overflow menu button");
        visual.simulate_click(button.center(), Modifiers::none());
        frames(visual);
        assert!(overlay(visual, &app));
        let mut previous = px(-1.0);
        for tab in &tabs {
            let row = bounds(visual, format!("tab-overflow-row-{tab}")).expect("every tab in menu");
            assert!(row.top() > previous, "strip order changed");
            previous = row.top();
        }
        let first = bounds(visual, format!("tab-overflow-row-{}", tabs[0])).unwrap();
        visual.simulate_click(first.center(), Modifiers::none());
        frames(visual);
        assert_eq!(
            visual.update(|_, cx| app.read(cx).active_instance),
            Some(tabs[0])
        );
        assert!(!overlay(visual, &app));
        let order = visual.update(|_, cx| {
            app.read(cx)
                .workspace
                .active()
                .unwrap()
                .layout
                .as_ref()
                .unwrap()
                .tab_group(tabs[0])
                .unwrap()
                .to_vec()
        });
        assert_eq!(
            order, tabs,
            "selecting from the menu must not reorder the group"
        );
        let first = bounds(visual, format!("tab-{}", tabs[0].simple())).unwrap();
        let viewport = bounds(visual, format!("tabrow-{}", tabs[0].simple())).unwrap();
        assert!(first.left() >= viewport.left() && first.right() <= viewport.right() + px(0.5));

        let button = bounds(visual, format!("tab-overflow-{pane}")).unwrap();
        visual.simulate_click(button.center(), Modifiers::none());
        frames(visual);
        visual.simulate_keystrokes("escape");
        frames(visual);
        assert!(
            !overlay(visual, &app),
            "Escape must clear the browser overlay flag"
        );

        visual.simulate_click(button.center(), Modifiers::none());
        frames(visual);
        visual.simulate_click(gpui::point(px(10.0), px(100.0)), Modifiers::none());
        frames(visual);
        assert!(
            !overlay(visual, &app),
            "outside click must clear the browser overlay flag"
        );
    });
}

fn open(cx: &mut VisualTestContext, pane: Uuid) {
    let button = bounds(cx, format!("tab-overflow-{pane}")).expect("overflow button");
    cx.simulate_click(button.center(), Modifiers::none());
    frames(cx);
}

fn remove_tab(app: &mut MuxelApp, iid: Uuid) {
    let pid = app.workspace.instance(iid).unwrap().project_id;
    assert!(remove(
        &mut app.workspace.project_mut(pid).unwrap().layout,
        iid
    ));
    app.workspace.remove_instance_meta(iid);
}

struct ContextInput {
    input: Entity<InputState>,
    opened: Rc<Cell<usize>>,
}

impl Render for ContextInput {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let opened = self.opened.clone();
        div()
            .size_full()
            .child(Input::new(&self.input).context_menu(move |menu, _, _| {
                opened.set(opened.get() + 1);
                menu
            }))
    }
}

fn right_click_input(cx: &mut VisualTestContext) {
    let opened = Rc::new(Cell::new(0));
    let observed = opened.clone();
    let handle = cx.cx.add_window(|window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx));
        let view = cx.new(|_| ContextInput { input, opened });
        gpui_component::Root::new(view, window, cx)
    });
    let mut input = VisualTestContext::from_window(handle.into(), &cx.cx);
    input.simulate_resize(size(px(400.0), px(200.0)));
    frames(&mut input);
    input.simulate_mouse_down(
        point(px(30.0), px(15.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    input.simulate_mouse_up(
        point(px(30.0), px(15.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    frames(&mut input);
    assert_eq!(
        observed.get(),
        1,
        "text input must open its right-click menu after tab-menu teardown"
    );
}

fn teardown(change: impl FnOnce(&mut MuxelApp, &[Uuid])) {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        frames(cx);
        open(cx, pane);
        assert!(overlay(cx, &app));
        cx.update(|_, cx| {
            app.update(cx, |app, cx| {
                change(app, &tabs);
                cx.notify();
            })
        });
        frames(cx);
        assert!(bounds(cx, format!("tab-overflow-{pane}")).is_none());
        assert!(!overlay(cx, &app), "removed menu must release its overlay");
        right_click_input(cx);
    });
}

#[test]
fn tab_menu_releases_its_overlay_when_tabs_close_until_they_fit() {
    teardown(|app, tabs| {
        for iid in &tabs[..13] {
            remove_tab(app, *iid);
        }
    });
}

#[test]
fn tab_menu_releases_its_overlay_when_the_group_is_removed() {
    teardown(|app, tabs| {
        for iid in tabs {
            remove_tab(app, *iid);
        }
        app.active_instance = None;
    });
}

#[test]
fn tab_menu_releases_its_overlay_on_project_switch() {
    teardown(|app, _| {
        let pid = app
            .workspace
            .add_project(Project::new("Other", muxel_store::data_dir().unwrap()));
        app.workspace.active_project = Some(pid);
        app.active_instance = None;
    });
}

fn secondary(cx: &mut VisualTestContext, app: &Entity<MuxelApp>) -> (Uuid, VisualTestContext) {
    let original = cx.update(|_, cx| app.read(cx).workspace.active_project);
    let (pane, tabs) = fixture(cx, app, 14);
    (pane, move_to_second_window(cx, app, tabs[0], original))
}

fn move_to_second_window(
    cx: &mut VisualTestContext,
    app: &Entity<MuxelApp>,
    tab: Uuid,
    original: Option<Uuid>,
) -> VisualTestContext {
    let pid = cx.update(|_, cx| app.read(cx).workspace.instance(tab).unwrap().project_id);
    let weak = app.downgrade();
    let display = Uuid::new_v4();
    let handle = cx.cx.add_window(|window, cx| {
        let view = cx.new(|cx| WorkspaceWindow::new(weak, pid, display, window, cx));
        app.update(cx, |app, cx| {
            app.workspace.active_project = original;
            app.secondary_windows.push(SecondaryWindow {
                pid,
                display_uuid: display,
                handle: window.window_handle(),
                window_id: window.window_handle().window_id(),
                focus_handle: view.read(cx).focus_handle.clone(),
                view: view.clone(),
                active: false,
            });
            cx.notify();
        });
        gpui_component::Root::new(view, window, cx)
    });
    let mut other = VisualTestContext::from_window(handle.into(), &cx.cx);
    other.simulate_resize(size(px(1400.0), px(800.0)));
    frames(cx);
    frames(&mut other);
    other
}

#[test]
fn moving_a_project_to_another_window_keeps_the_scrolled_place() {
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 14);
        frames(cx);
        let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        wheel(cx, row, px(10000.0));
        wheel(cx, row, px(-60.0));
        assert!((place(cx, tabs[0]) - px(60.0)).abs() < px(0.5));
        let mut other = move_to_second_window(cx, &app, tabs[0], None);
        let after = place(&mut other, tabs[0]);
        assert!((after - px(60.0)).abs() < px(0.5), "came back at {after:?}");
    });
}

/// How many frames the windows still ask for once nothing happens. Each gets the
/// frames it asks for, and GPUI draws only the windows those change.
fn idle_frames(windows: &mut [&mut VisualTestContext]) -> usize {
    for cx in windows.iter_mut() {
        // The fixture's tabs have no file loaded, so their pane shows a spinner,
        // which would ask for a frame on every draw. The strip's own requests
        // don't depend on this.
        cx.update(|_, cx| cx.set_reduce_motion(true));
        frame(cx);
    }
    let mut asked = 0;
    for round in 0..12 {
        for cx in windows.iter_mut() {
            let pending = cx.update(|window, cx| window.simulate_next_frame(cx));
            if round >= 8 {
                asked += pending;
            }
        }
    }
    asked
}

fn check_undo_with_two_windows(undo_in_main: bool) {
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 14);
        let shown = cx.update(|_, cx| {
            app.update(cx, |app, _| {
                let root = muxel_store::data_dir().unwrap();
                app.workspace.add_project(Project::new("Other", root))
            })
        });
        let mut other = move_to_second_window(cx, &app, tabs[0], Some(shown));
        assert_eq!(idle_frames(&mut [&mut *cx, &mut other]), 0);

        let group = cx.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.hold_closes(vec![(tabs[5], false)], None, cx).unwrap()
            })
        });
        let undo = if undo_in_main { &mut *cx } else { &mut other };
        undo.update(|window, cx| {
            app.update(cx, |app, cx| app.undo_close(group, window, cx));
        });
        cx.run_until_parked();

        // Its own window keeps the project and has the tab back in place. The
        // main window stays on the project it was showing.
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert_eq!(app.active_instance, Some(tabs[5]));
            assert_eq!(app.workspace.active_project, Some(shown));
            let pid = app.workspace.instance(tabs[5]).unwrap().project_id;
            assert_eq!(app.workspace.project(pid).unwrap().instances(), tabs);
        });
        assert_eq!(idle_frames(&mut [&mut *cx, &mut other]), 0);
        let row = format!("tabrow-{}", tabs[0].simple());
        assert!(bounds(cx, row.clone()).is_none());
        assert!(bounds(&mut other, row).is_some());
    });
}

#[test]
fn undoing_from_the_main_window_leaves_a_project_in_its_own() {
    check_undo_with_two_windows(true);
}

#[test]
fn undoing_from_a_project_window_leaves_the_main_one_alone() {
    check_undo_with_two_windows(false);
}

#[test]
fn a_closed_pane_leaves_nothing_behind() {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        frames(cx);
        let kept = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                app.update(cx, |app, cx| {
                    app.tick(window, cx);
                    app.tab_strips.contains_key(&pane)
                })
            })
        };
        assert!(kept(cx));
        cx.update(|_, cx| {
            app.update(cx, |app, _| {
                for iid in &tabs {
                    remove_tab(app, *iid);
                }
            })
        });
        assert!(!kept(cx));
    });
}

#[test]
fn tab_menus_in_two_windows_hold_independent_overlay_ownership() {
    with_app(|app, cx| {
        let (first, _) = fixture(cx, &app, 14);
        let (second, mut other) = secondary(cx, &app);
        open(cx, first);
        open(&mut other, second);
        assert!(overlay(cx, &app));
        cx.simulate_keystrokes("escape");
        frames(cx);
        assert!(
            overlay(cx, &app),
            "closing one menu must keep the other window's overlay"
        );
        other.simulate_keystrokes("escape");
        frames(&mut other);
        assert!(!overlay(cx, &app));
    });
}

#[test]
fn tab_menu_releases_overlay_when_its_window_closes() {
    with_app(|app, cx| {
        fixture(cx, &app, 1);
        let (pane, mut other) = secondary(cx, &app);
        open(&mut other, pane);
        assert!(overlay(cx, &app));
        other.update(|window, _| window.remove_window());
        frames(cx);
        assert!(
            !overlay(cx, &app),
            "closed window must release its menu overlay"
        );
        right_click_input(cx);
    });
}

fn stale_row(change: impl FnOnce(&mut MuxelApp, &[Uuid])) {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        frames(cx);
        open(cx, pane);
        // Confirm the fourth cached row in the same event turn as the
        // mutation, before a repaint can remove the source menu. This tests
        // its retained action, rather than only testing popover teardown.
        cx.simulate_keystrokes("down down down down");
        frames(cx);
        let previous = cx.update(|_, cx| app.read(cx).active_instance);
        cx.update(|window, cx| {
            app.update(cx, |app, _| change(app, &tabs));
            window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
        });
        frames(cx);
        assert_eq!(
            cx.update(|_, cx| app.read(cx).active_instance),
            previous,
            "stale row changed application focus"
        );
        assert!(!overlay(cx, &app));
    });
}

#[test]
fn a_cached_tab_menu_row_cannot_select_a_closed_instance() {
    stale_row(|app, tabs| remove_tab(app, tabs[3]));
}

#[test]
fn a_cached_tab_menu_row_cannot_select_a_tab_moved_to_another_group() {
    stale_row(|app, tabs| {
        let pid = app.workspace.instance(tabs[3]).unwrap().project_id;
        let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
        assert!(remove(layout, tabs[3]));
        assert!(split(layout, tabs[13], SplitDirection::Horizontal, tabs[3]));
    });
}

#[test]
fn a_cached_tab_menu_row_cannot_select_a_project_that_left_its_window() {
    stale_row(|app, _| app.workspace.active_project = None);
}

#[test]
fn choosing_the_active_tab_from_the_menu_reveals_it_after_manual_scroll() {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        frames(cx);
        let viewport = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        wheel(cx, viewport, px(10000.0));
        let last = *tabs.last().unwrap();
        assert!(
            bounds(cx, format!("tab-{}", last.simple()))
                .unwrap()
                .right()
                > viewport.right()
        );
        open(cx, pane);
        let row = bounds(cx, format!("tab-overflow-row-{last}")).unwrap();
        cx.simulate_click(row.center(), Modifiers::none());
        frames(cx);
        let active = bounds(cx, format!("tab-{}", last.simple())).unwrap();
        assert!(
            active.left() >= viewport.left() && active.right() <= viewport.right() + px(0.5),
            "menu choice must reveal even the unchanged active tab"
        );
    });
}

#[test]
fn short_tab_names_keep_their_original_intrinsic_width_and_fit() {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 6);
        cx.update(|_, cx| {
            app.update(cx, |app, cx| {
                for iid in &tabs {
                    let instance = app.workspace.instance_mut(*iid).unwrap();
                    instance.custom_name = Some("A".into());
                    instance.pinned = false;
                }
                cx.notify();
            })
        });
        cx.simulate_resize(size(px(800.0), px(800.0)));
        frames(cx);
        let rem = cx.update(|window, _| window.rem_size());
        for tab in &tabs {
            let title = bounds(cx, format!("tab-name-{tab}")).unwrap();
            assert!(
                title.size.width < rem * 2.0,
                "short title padded: {title:?}"
            );
        }
        let last = bounds(cx, format!("tab-{}", tabs[5].simple())).unwrap();
        let plus = bounds(cx, format!("newtab-{}", tabs[5].simple())).unwrap();
        assert!((plus.left() - last.right()).abs() <= px(0.5));
        assert!(
            bounds(cx, format!("tab-overflow-{pane}")).is_none(),
            "short names manufactured overflow"
        );
    });
}

#[test]
fn short_tab_names_are_not_cut_when_the_row_is_crowded() {
    let names = ["api", "todo", "db", "notes", "ui"];
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 20);
        cx.update(|_, cx| {
            app.update(cx, |app, cx| {
                for (index, iid) in tabs.iter().enumerate() {
                    let instance = app.workspace.instance_mut(*iid).unwrap();
                    instance.custom_name = Some(names[index % names.len()].into());
                }
                cx.notify();
            })
        });
        // Odd sizes put the icon, gaps and buttons between device pixels too.
        for rem in [13.0, 14.0, 15.4, 17.0] {
            cx.update(|_, cx| crate::theme::set_ui_font_size(rem, cx));
            cx.simulate_resize(size(px(900.0), px(800.0)));
            frames(cx);
            let (rem, widths) = cx.update(|window, _| {
                let rem = window.rem_size();
                let widths = names.map(|name| {
                    let run = window.text_style().to_run(name.len());
                    let text = window.text_system();
                    text.shape_line(name.into(), rem * 0.75, &[run], None).width
                });
                (rem, widths)
            });
            let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
            let last = bounds(cx, format!("tab-{}", tabs[19].simple())).unwrap();
            let first = bounds(cx, format!("tab-{}", tabs[0].simple())).unwrap();
            assert!(
                last.right() - first.left() > row.size.width,
                "row not crowded"
            );
            for (index, tab) in tabs.iter().enumerate() {
                let title = bounds(cx, format!("tab-name-{tab}")).unwrap();
                let inset = cx.update(|window, _| window.pixel_snap(rem * 0.25));
                let (name, width) = (names[index % names.len()], widths[index % names.len()]);
                // GPUI swaps in an ellipsis as soon as the text is any wider.
                assert!(
                    title.size.width - inset >= width,
                    "{name:?} needs {width:?} at {rem:?}, got {:?}",
                    title.size.width - inset
                );
            }
        }
    });
}

#[test]
fn close_targets_are_present_only_when_the_whole_button_fits() {
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 14);
        cx.simulate_resize(size(px(870.0), px(800.0)));
        frames(cx);
        let viewport = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        let tab = tabs[6];
        let pill = || format!("tab-{}", tab.simple());
        let close = || format!("tabx-{}", tab.simple());
        let initial = bounds(cx, pill()).unwrap();
        wheel(cx, viewport, viewport.left() - px(1.0) - initial.left());
        let partial = bounds(cx, pill()).unwrap();
        assert!((partial.left() - viewport.left() + px(1.0)).abs() < px(0.5));
        let button = bounds(cx, close()).expect("the whole close button is visible");
        let inset = button.center().x - partial.left();
        for edge in [viewport.left(), viewport.right()] {
            let before = bounds(cx, pill()).unwrap();
            wheel(cx, viewport, edge - before.left() - inset);
            let after = bounds(cx, pill()).unwrap();
            assert!((after.left() + inset - edge).abs() < px(1.0));
            assert!(
                bounds(cx, close()).is_none(),
                "partial close target at {edge:?}"
            );
        }
    });
}

// Drive pending layout and focus work without forcing a refresh.
fn draw_frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

fn load_editor(app: &mut MuxelApp, id: Uuid, window: &mut Window, cx: &mut Context<MuxelApp>) {
    let path = muxel_store::data_dir()
        .unwrap()
        .join("tabs")
        .join(format!("{id}.txt"));
    let text = "first\nsecond\nthird\nfourth\nfifth\nsixth";
    std::fs::write(&path, text).unwrap();
    app.workspace.instance_mut(id).unwrap().editor_path = Some(path.clone());
    let config = app.editor_config();
    let editor = cx.new(|cx| crate::editor::EditorView::open(Some(path), config, window, cx));
    assert_eq!(editor.read(cx).text(cx), text);
    editor.update(cx, |ed, cx| ed.goto_position(4, 1, window, cx));
    app.editors.insert(id, editor);
}

fn assert_editor_input(cx: &mut VisualTestContext, app: &Entity<MuxelApp>, id: Uuid, line: u32) {
    cx.update(|window, cx| {
        let app = app.read(cx);
        assert_eq!(app.active_instance, Some(id));
        assert!(app.shown_layout_tabs().contains(&id));
        let editor = app.editors[&id].read(cx);
        let input = editor.input_for_test();
        assert!(input.read(cx).focus_handle(cx).is_focused(window));
        assert_eq!(editor.cursor(cx).line + 1, line);
    });
}

fn open_list_over_editor(
    cx: &mut VisualTestContext,
    app: &Entity<MuxelApp>,
    button: Bounds<Pixels>,
    first: Uuid,
    prior: Uuid,
) {
    cx.simulate_click(button.center(), Modifiers::none());
    draw_frames(cx, 8);
    cx.simulate_keystrokes("up");
    draw_frames(cx, 2);
    assert!(bounds(cx, format!("tab-overflow-row-{first}")).is_some());
    assert!(overlay(cx, app));
    cx.update(|window, cx| {
        assert!(
            window
                .context_stack()
                .iter()
                .any(|c| c.contains("PopupMenu"))
        );
        assert_eq!(app.read(cx).editors[&prior].read(cx).cursor(cx).line + 1, 4);
    });
}

enum TabChange {
    Widen,
    WidenWithoutList,
    Narrow,
    Escape,
    Next,
    Palette,
}

fn check_editor_input(change: TabChange) {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        let first = tabs[0];
        let last = *tabs.last().unwrap();
        let narrow = matches!(change, TabChange::Narrow);
        cx.update(|window, cx| {
            if narrow {
                // This test app owns its theme. Zoom the controls within the minimum pane.
                window.activate_window();
                crate::theme::set_ui_scale(3.5, cx);
            }
            app.update(cx, |app, cx| {
                for id in [first, last] {
                    load_editor(app, id, window, cx);
                }
                app.focus_instance_from_pointer(last, window, cx);
                cx.notify();
            });
        });
        if narrow {
            cx.run_until_parked();
            cx.simulate_resize(size(px(1800.0), px(1400.0)));
        }
        draw_frames(cx, 8);
        assert_editor_input(cx, &app, last, 5);
        cx.simulate_keystrokes("up");
        draw_frames(cx, 2);
        assert_editor_input(cx, &app, last, 4);
        let trigger = || format!("tab-overflow-{pane}");
        let row = |id| format!("tab-overflow-row-{id}");
        let button = bounds(cx, trigger()).expect("overflow before transition");
        if !matches!(change, TabChange::WidenWithoutList) {
            open_list_over_editor(cx, &app, button, first, last);
        }

        match change {
            TabChange::Widen | TabChange::WidenWithoutList => {
                cx.simulate_resize(size(px(2000.0), px(800.0)))
            }
            TabChange::Narrow => cx.simulate_resize(size(px(260.0), px(1400.0))),
            TabChange::Escape => cx.simulate_keystrokes("escape"),
            TabChange::Next => cx.simulate_keystrokes("ctrl-tab"),
            TabChange::Palette => {
                cx.simulate_keystrokes("ctrl-shift-p");
                cx.update(|_, cx| assert!(app.read(cx).show_search_palette));
                cx.simulate_keystrokes("escape");
            }
        }
        // Probe the first frame without the trigger (resize) or list (key).
        // A later pointer event could repair lost focus and mask the failure.
        let keep_trigger = matches!(
            change,
            TabChange::Escape | TabChange::Next | TabChange::Palette
        );
        for _ in 0..8 {
            draw_frames(cx, 1);
            let disappearing = if keep_trigger { row(first) } else { trigger() };
            if bounds(cx, disappearing).is_none() {
                break;
            }
        }
        let strip = bounds(cx, format!("tabrow-{}", first.simple())).unwrap();
        match change {
            TabChange::Widen | TabChange::WidenWithoutList => {
                assert!(strip.right() > button.right())
            }
            TabChange::Narrow => {
                let controls = bounds(cx, format!("split-h-{}", last.simple())).unwrap();
                let available = controls.left() - strip.left();
                let compact = cx.update(|window, _| window.rem_size() * 1.5);
                assert!(
                    available < compact,
                    "header has {available:?}, needs {compact:?}"
                );
            }
            _ => {}
        }
        assert_eq!(bounds(cx, trigger()).is_some(), keep_trigger);
        assert!(bounds(cx, row(first)).is_none());
        assert!(bounds(cx, row(last)).is_none());
        assert!(!overlay(cx, &app));
        let (target, line) = if matches!(change, TabChange::Next) {
            (first, 5)
        } else {
            (last, 4)
        };
        assert_editor_input(cx, &app, target, line);
        cx.simulate_keystrokes("up");
        draw_frames(cx, 8);
        assert_editor_input(cx, &app, target, line - 1);
        assert!(!overlay(cx, &app));
        if matches!(change, TabChange::Widen | TabChange::Next) {
            right_click_input(cx);
        }
    });
}

#[test]
fn resizing_to_fit_dismisses_the_tab_list_and_restores_input_menus() {
    check_editor_input(TabChange::Widen);
}

#[test]
fn losing_space_for_the_tab_button_restores_editor_input() {
    check_editor_input(TabChange::Narrow);
}

#[test]
fn ctrl_tab_leaves_the_new_editor_focused_and_dismisses_the_list() {
    check_editor_input(TabChange::Next);
}

#[test]
fn resizing_without_the_tab_list_keeps_editor_input() {
    check_editor_input(TabChange::WidenWithoutList);
}

#[test]
fn escape_from_the_tab_list_restores_editor_input() {
    check_editor_input(TabChange::Escape);
}

#[test]
fn escape_from_the_palette_over_the_tab_list_restores_editor_input() {
    check_editor_input(TabChange::Palette);
}

enum SplitClose {
    Sibling,
    MenuGroup,
    MoveToChrome,
}

fn check_split_close(change: SplitClose) {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        let first = tabs[0];
        let last = *tabs.last().unwrap();
        let group = matches!(change, SplitClose::MenuGroup);
        let (sibling, prior) = cx.update(|window, cx| {
            // GPUI's TestWindow starts inactive.
            window.activate_window();
            app.update(cx, |app, cx| {
                let pid = app.workspace.instance(last).unwrap().project_id;
                let editor = Instance::editor(pid, None);
                let sibling = editor.id;
                app.workspace.add_instance(editor);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                assert!(split(layout, last, SplitDirection::Horizontal, sibling));
                for id in [first, last, sibling] {
                    load_editor(app, id, window, cx);
                }
                let prior = if group { sibling } else { last };
                app.focus_instance_from_pointer(prior, window, cx);
                cx.notify();
                (sibling, prior)
            })
        });
        cx.run_until_parked();
        draw_frames(cx, 8);
        assert_editor_input(cx, &app, prior, 5);
        cx.simulate_keystrokes("up");
        draw_frames(cx, 2);
        assert_editor_input(cx, &app, prior, 4);
        let button = bounds(cx, format!("tab-overflow-{pane}")).unwrap();
        open_list_over_editor(cx, &app, button, first, prior);

        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                if group {
                    app.request_recoverable_close(tabs, cx);
                } else {
                    app.request_close_instance(sibling, cx);
                    if matches!(change, SplitClose::MoveToChrome) {
                        // Before the split redraw releases the owner, deliberately
                        // move focus while keeping the same editor selected.
                        app.deselect_pane(window, cx);
                    }
                }
            })
        });
        draw_frames(cx, 1);
        assert!(!overlay(cx, &app));
        assert!(bounds(cx, format!("tab-overflow-row-{first}")).is_none());
        cx.update(|_, cx| {
            let closed = if group { last } else { sibling };
            assert!(app.read(cx).workspace.instance(closed).is_none());
        });
        if matches!(change, SplitClose::MoveToChrome) {
            cx.update(|window, cx| {
                let app = app.read(cx);
                assert_eq!(app.active_instance, Some(prior));
                assert!(app.shown_layout_tabs().contains(&prior));
                assert!(app.focus_handle.is_focused(window));
            });
        } else {
            assert_editor_input(cx, &app, prior, 4);
            cx.simulate_keystrokes("up");
            draw_frames(cx, 8);
            assert_editor_input(cx, &app, prior, 3);
        }
    });
}

#[test]
fn closing_a_sibling_with_the_tab_list_open_restores_editor_input() {
    check_split_close(SplitClose::Sibling);
}

#[test]
fn closing_the_inactive_tab_list_group_restores_the_other_editor() {
    check_split_close(SplitClose::MenuGroup);
}

#[test]
fn closing_a_split_with_the_tab_list_open_respects_chrome_focus() {
    check_split_close(SplitClose::MoveToChrome);
}

#[test]
fn a_stationary_drag_at_the_left_edge_reaches_earlier_drop_slots() {
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 14);
        cx.simulate_resize(size(px(1000.0), px(800.0)));
        frames(cx);
        // A persistent strip must still dock against its new first tab.
        cx.update(|_, cx| app.update(cx, |app, cx| app.request_close_instance(tabs[0], cx)));
        frames(cx);
        let viewport = bounds(cx, format!("tabrow-{}", tabs[1].simple())).unwrap();
        let last = bounds(cx, format!("tab-{}", tabs[13].simple())).unwrap();
        let start = last.center();
        let edge = point(viewport.left() + px(3.0), start.y);
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            point(start.x - px(30.0), start.y),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(edge, MouseButton::Left, Modifiers::none());
        let slot = |cx: &mut VisualTestContext| {
            let (anchor, slot) = cx.update(|_, cx| app.read(cx).tab_drop.expect("drop slot"));
            assert_eq!(anchor, tabs[1]);
            slot
        };
        let before = slot(cx);
        for _ in 0..14 {
            cx.cx
                .executor()
                .advance_clock(std::time::Duration::from_millis(40));
            frame(cx);
        }
        let moved = bounds(cx, format!("tab-{}", tabs[13].simple())).unwrap();
        assert!(moved.left() > last.left() + px(100.0));
        let target = slot(cx);
        assert!(target < before);
        cx.simulate_mouse_up(edge, MouseButton::Left, Modifiers::none());
        cx.update(|_, cx| {
            let layout = app
                .read(cx)
                .workspace
                .active()
                .unwrap()
                .layout
                .as_ref()
                .unwrap();
            assert_eq!(layout.tab_group(tabs[1]).unwrap()[target], tabs[13]);
        });
    });
}

/// Drag a tab onto the count or the +, look at the marker, and let go.
fn check_drop_at_the_end(onto_count: bool, end_in_view: bool) {
    with_app(|app, cx| {
        let (pane, tabs) = fixture(cx, &app, 14);
        cx.simulate_resize(size(px(1000.0), px(800.0)));
        frames(cx);
        let row = bounds(cx, format!("tabrow-{}", tabs[0].simple())).unwrap();
        wheel(cx, row, px(if end_in_view { -10000.0 } else { 10000.0 }));
        let last = || format!("tab-{}", tabs[13].simple());
        let before = bounds(cx, last()).unwrap();
        assert_eq!(before.right() <= row.right() + px(0.5), end_in_view);
        let count = bounds(cx, format!("tab-overflow-{pane}")).unwrap();
        let plus = bounds(cx, format!("newtab-{}", tabs[13].simple())).unwrap();

        let dragged = tabs[if end_in_view { 11 } else { 1 }];
        let tab = bounds(cx, format!("tab-{}", dragged.simple())).unwrap();
        let target = if onto_count { count } else { plus }.center();
        cx.simulate_mouse_down(tab.center(), MouseButton::Left, Modifiers::none());
        for position in [tab.center() + point(px(30.0), px(0.0)), target] {
            cx.simulate_mouse_move(position, MouseButton::Left, Modifiers::none());
        }
        frames(cx);
        let marker = bounds(cx, "tab-drop".into()).expect("a marker for the drop");
        if end_in_view {
            assert!((marker.right() - before.right()).abs() < px(1.5));
        } else {
            assert!(
                marker.left() > count.center().x && marker.right() <= plus.left() + px(0.5),
                "the marker is at {marker:?}, the row ends at {:?}",
                row.right()
            );
        }
        assert_eq!(bounds(cx, last()), Some(before), "the row moved");

        cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
        cx.update(|_, cx| {
            let project = app.read(cx).workspace.active().unwrap();
            let layout = project.layout.as_ref().unwrap();
            assert_eq!(layout.tab_group(dragged).unwrap().last(), Some(&dragged));
        });
    });
}

#[test]
fn a_tab_dragged_onto_the_count_is_marked_past_the_hidden_tabs() {
    check_drop_at_the_end(true, false);
}

#[test]
fn a_tab_dragged_onto_plus_is_marked_past_the_hidden_tabs() {
    check_drop_at_the_end(false, false);
}

#[test]
fn a_tab_dragged_onto_plus_is_marked_on_a_last_tab_in_view() {
    check_drop_at_the_end(false, true);
}

/// Drag a tab onto the left or right half of another. The marker stands in the
/// given gap and the drop leaves the given order.
fn check_landing(
    cx: &mut VisualTestContext,
    app: &Entity<MuxelApp>,
    dragged: Uuid,
    (target, right_half): (Uuid, bool),
    gap: usize,
    expected: &[Uuid],
) {
    let of = |tab: Uuid| format!("tab-{}", tab.simple());
    let row = cx.update(|_, cx| {
        let project = app.read(cx).workspace.active().unwrap();
        let layout = project.layout.as_ref().unwrap();
        layout.tab_group(target).unwrap().to_vec()
    });
    let marked = match row.get(gap) {
        Some(&tab) => bounds(cx, of(tab)).unwrap().left(),
        None => bounds(cx, of(*row.last().unwrap())).unwrap().right(),
    };
    let start = bounds(cx, of(dragged)).unwrap().center();
    let onto = bounds(cx, of(target)).unwrap();
    let across = onto.size.width * if right_half { 0.75 } else { 0.25 };
    let end = point(onto.left() + across, onto.center().y);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for position in [start + point(px(12.0), px(0.0)), end] {
        cx.simulate_mouse_move(position, MouseButton::Left, Modifiers::none());
    }
    frames(cx);
    let marker = bounds(cx, "tab-drop".into()).expect("a marker for the drop");
    let off = (marker.left() - marked)
        .abs()
        .min((marker.right() - marked).abs());
    assert!(
        off < px(1.5),
        "marker at {marker:?}, gap {gap} at {marked:?}"
    );
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    frames(cx);
    cx.update(|_, cx| {
        let project = app.read(cx).workspace.active().unwrap();
        let layout = project.layout.as_ref().unwrap();
        assert_eq!(layout.tab_group(target).unwrap(), expected, "gap {gap}");
    });
}

#[test]
fn a_dragged_tab_lands_where_the_marker_is() {
    with_app(|app, cx| {
        // The first tab is pinned.
        let (_, tabs) = fixture(cx, &app, 4);
        let [a, b, c, d] = tabs[..] else {
            unreachable!()
        };
        frames(cx);
        for (dragged, onto, gap, expected) in [
            // To the right, then to the left.
            (b, (d, false), 3, [a, c, b, d]),
            (b, (d, true), 4, [a, c, d, b]),
            (d, (b, false), 1, [a, d, b, c]),
            (d, (b, true), 2, [a, b, d, c]),
            // Its own two halves.
            (c, (c, false), 2, [a, b, c, d]),
            (c, (c, true), 3, [a, b, c, d]),
            (a, (a, true), 1, [a, b, c, d]),
            // Held over the pinned tab.
            (d, (a, false), 1, [a, d, b, c]),
        ] {
            check_landing(cx, &app, dragged, onto, gap, &expected);
            cx.update(|_, cx| {
                app.update(cx, |app, cx| {
                    assert!(app.tab_is_pinned(a));
                    let project = app.workspace.active_project.unwrap();
                    let layout = &mut app.workspace.project_mut(project).unwrap().layout;
                    set_tab_order(layout, a, &tabs);
                    cx.notify();
                })
            });
            frames(cx);
        }
    });
}

#[test]
fn a_tab_from_another_pane_lands_where_the_marker_is() {
    for (onto, gap) in [((2, false), 2), ((3, true), 4), ((0, false), 1)] {
        with_app(|app, cx| {
            let (_, tabs) = fixture(cx, &app, 4);
            let neighbor = split_off(cx, &app, tabs[3], SplitDirection::Horizontal);
            frames(cx);
            let mut expected = tabs.clone();
            expected.insert(gap, neighbor);
            let onto = (tabs[onto.0], onto.1);
            check_landing(cx, &app, neighbor, onto, gap, &expected);
        });
    }
}

#[test]
fn a_copy_of_a_pinned_tab_goes_after_the_pinned_ones() {
    with_app(|app, cx| {
        let (_, tabs) = fixture(cx, &app, 5);
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                for &tab in &tabs[..3] {
                    app.workspace.instance_mut(tab).unwrap().pinned = true;
                }
                app.duplicate_instance(tabs[0], window, cx);
                let copy = app.active_instance.unwrap();
                assert!(!tabs.contains(&copy) && !app.tab_is_pinned(copy));
                let layout = app.workspace.active().unwrap().layout.as_ref().unwrap();
                let order = layout.tab_group(copy).unwrap();
                assert_eq!(order, [tabs[0], tabs[1], tabs[2], copy, tabs[3], tabs[4]]);
            })
        });
    });
}
