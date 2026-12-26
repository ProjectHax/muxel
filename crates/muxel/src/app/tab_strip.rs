//! Horizontal scrolling and the per-pane list of tabs. A narrow pane can
//! cap the selected tab and the rename field to the visible row.

use super::{DragInstance, DragPane, InstanceKind, MuxelApp, PaneNode, ReadState, instance_icon};
use crate::i18n::tf;
use gpui::{
    Anchor, AnyElement, App, AppContext, Bounds, Context, DismissEvent, DragMoveEvent, Element,
    ElementId, Entity, Focusable, GlobalElementId, InspectorElementId, InteractiveElement,
    IntoElement, LayoutId, ParentElement, Pixels, Point, RenderOnce, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, point, px, svg,
};
use gpui_component::{
    ActiveTheme, IconName, Side, Sizable,
    button::{Button, ButtonVariants},
    menu::{PopupMenu, PopupMenuItem},
    popover::{Popover, PopoverState},
};
use muxel_core::tab_strip::{TabStripScroll, insertion_index, reveal_tab, tab_visibility};
use std::{collections::HashSet, time::Instant};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct MenuTab {
    pub id: Uuid,
    pub name: SharedString,
    pub program: Option<String>,
    pub worktree: Option<gpui::Hsla>,
    pub pinned: bool,
    pub kind: InstanceKind,
    pub reading: ReadState,
    pub editing: bool,
    pub active: bool,
}

impl MenuTab {
    // The label can shrink to 3.5 rem, or its natural width for short names.
    // Account for the icon, padding, gaps, title inset and close button first.
    fn minimum(&self, window: &Window) -> f32 {
        // GPUI rounds each of those to a device pixel by itself, so their sum
        // has to be built from the rounded parts.
        let snap = |size: Pixels| f32::from(window.pixel_snap(size));
        if self.editing {
            return snap(px(180.0));
        }
        let rem = window.rem_size();
        let (gap, button) = (snap(rem * 0.25), snap(rem * 1.25));
        let mut chrome = snap(px(12.0)) + 5.0 * gap + button;
        if !self.active {
            chrome += snap(px(1.0));
        }
        if self.worktree.is_some() {
            chrome += snap(px(6.0)) + gap;
        }
        if self.pinned {
            chrome += snap(px(10.0)) + gap;
        }
        if self.reading != ReadState::Idle {
            chrome += button + gap;
        }
        // File names can contain line breaks. Shape only the displayed line.
        let name = if self.name.contains('\n') {
            SharedString::from(self.name.lines().next().unwrap_or_default().to_owned())
        } else {
            self.name.clone()
        };
        let run = window.text_style().to_run(name.len());
        let line = window
            .text_system()
            .shape_line(name, rem * 0.75, &[run], None);
        // Round the name up, never to nearest: a fraction of a pixel too
        // little and GPUI cuts a name that should fit to an ellipsis.
        let scale = window.scale_factor();
        chrome + (f32::from(line.width.min(rem * 3.5)) * scale).ceil() / scale
    }

    fn render(self, visible: bool, cx: &App) -> AnyElement {
        let fg = if visible {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        };
        div()
            .debug_selector(move || format!("tab-overflow-row-{}", self.id))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .text_color(fg)
            .child(instance_icon(
                self.kind,
                self.program.as_deref(),
                px(12.0),
                fg,
            ))
            .children(
                self.worktree
                    .map(|color| div().size(px(6.0)).rounded_full().flex_none().bg(color)),
            )
            .children(self.pinned.then(|| {
                svg()
                    .path("icons/pin.svg")
                    .size(px(10.0))
                    .flex_none()
                    .text_color(fg)
            }))
            .child(div().flex_1().min_w_0().child(self.name))
            .children((self.reading != ReadState::Idle).then(|| {
                svg()
                    .path(if self.reading == ReadState::Playing {
                        "icons/volume-2.svg"
                    } else {
                        "icons/pause.svg"
                    })
                    .size(px(12.0))
                    .flex_none()
                    .text_color(fg)
            }))
            .into_any_element()
    }
}

pub(super) struct TabPill {
    tab: MenuTab,
    render: Box<dyn FnOnce(f32, f32, Pixels) -> AnyElement>,
}

impl TabPill {
    pub fn new<E: Styled + IntoElement + 'static>(tab: MenuTab, pill: E) -> Self {
        let divider = if tab.active && !tab.editing {
            0.0_f32
        } else {
            1.0
        };
        Self {
            tab,
            render: Box::new(move |minimum, cap, rem| {
                // Even padding and the divider must yield at very large scales.
                let border = divider.min(cap);
                let padding = (f32::from(rem) * 0.25).min((cap - border) / 2.0);
                pill.min_w(px(minimum.min(cap)))
                    .max_w(px(minimum.max(180.0).min(cap)))
                    .px(px(padding))
                    .border_r(px(border))
                    .overflow_hidden()
                    .into_any_element()
            }),
        }
    }
}

/// Keep the close button's layout slot. A partially clipped button must never
/// paint or register a hitbox, including on the first frame after scrolling.
pub(super) struct VisibleClose(pub AnyElement);

impl IntoElement for VisibleClose {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for VisibleClose {
    type RequestLayoutState = ();
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.0.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let mask = window.content_mask().bounds;
        let visible = bounds.left() >= mask.left() && bounds.right() <= mask.right();
        if visible {
            self.0.prepaint(window, cx);
        }
        visible
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        visible: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *visible {
            self.0.paint(window, cx);
        }
    }
}

/// A worktree name yields to tabs and fixed controls in a crowded header.
pub(super) struct HeaderBadge {
    editing: bool,
    render: Box<dyn FnOnce(f32) -> AnyElement>,
}

impl HeaderBadge {
    pub fn new<E: Styled + IntoElement + 'static>(element: E, editing: bool) -> Self {
        Self {
            editing,
            render: Box::new(move |cap| {
                element
                    .min_w_0()
                    .max_w(px(cap))
                    .overflow_hidden()
                    .into_any_element()
            }),
        }
    }
}

#[derive(Default)]
pub(super) struct StripState {
    scroll: ScrollHandle,
    reveal: TabStripScroll,
    // Space left by the pane controls, before and after the worktree badge.
    available: Option<(f32, f32)>,
    overflowing: bool,
    show_menu: bool,
    visibility: Vec<bool>,
    hidden_count: usize,
    // The tab dragged over the row, and where.
    drag: Option<(Uuid, Point<Pixels>)>,
    edge_tick: Option<Instant>,
}

impl StripState {
    fn widths(&self) -> Vec<f32> {
        (0..self.scroll.children_count())
            .filter_map(|i| self.scroll.bounds_for_item(i))
            .map(|bounds| f32::from(bounds.size.width))
            .collect()
    }

    fn edge_scroll(&mut self, x: f32, viewport: f32, now: Instant) -> f32 {
        let edge = 20.0_f32.min(viewport / 2.0);
        let direction = if x < edge {
            -1.0
        } else if x > viewport - edge {
            1.0
        } else {
            self.edge_tick = None;
            return 0.0;
        };
        let elapsed = self.edge_tick.replace(now).map_or(0.016, |last| {
            now.duration_since(last).as_secs_f32().min(0.05)
        });
        direction * elapsed * 320.0
    }
}

#[derive(IntoElement)]
pub(super) struct TabStrip {
    pub pane: Uuid,
    pub focused: bool,
    pub pills: Vec<TabPill>,
    pub plus: AnyElement,
    pub badge: Option<HeaderBadge>,
    pub controls: AnyElement,
    pub app: WeakEntity<MuxelApp>,
    /// A dragged tab would land after the last one.
    pub drop_at_end: bool,
}

impl RenderOnce for TabStrip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pane = self.pane;
        // GPUI drops its own keyed state when a pane's ancestors change:
        // another project, a maximize, a neighbor that opens or closes.
        let state = self
            .app
            .update(cx, |app, cx| app.tab_strip_state(pane, cx))
            .unwrap_or_else(|_| cx.new(|_| StripState::default()));
        let scroll = state.read(cx).scroll.clone();
        let (header, available) = state.read(cx).available.unwrap_or((f32::MAX, f32::MAX));
        let rem = window.rem_size();
        let count = self.pills.len();
        let anchor = self.pills[0].tab.id;
        // Reserve for the widest count so scrolling never changes the viewport.
        // These are the widths GPUI lays out, rounded to device pixels.
        let snap = |rems: f32| f32::from(window.pixel_snap(rem * rems));
        let digits = count.to_string().len() as f32 * 0.5;
        let menu_width = snap(1.75 + digits);
        let plus_width = snap(1.25);
        let compact = snap((0.5 + digits).max(1.25));
        // The fixed controls already have their space. Keep both tab buttons
        // when possible, dropping the chevron before giving up the +.
        let button_width = if !state.read(cx).show_menu {
            0.0
        } else if available >= menu_width + plus_width {
            menu_width
        } else if available >= compact + plus_width {
            compact
        } else {
            menu_width.min(available)
        };
        let show_plus = available >= button_width + plus_width;
        let cap = (available - button_width - if show_plus { plus_width } else { 0.0 }).max(0.0);
        let mut menu_tabs = Vec::new();
        let mut selected = anchor;
        let mut active = 0;
        let mut active_required = 0.0;
        let mut required = 0.0;
        let mut rename = None;
        let mut pills = Vec::with_capacity(count);
        for (index, pill) in self.pills.into_iter().enumerate() {
            let minimum = pill.tab.minimum(window);
            required += minimum;
            if pill.tab.editing {
                rename = Some(index);
            }
            if pill.tab.active {
                active = index;
                selected = pill.tab.id;
                active_required = minimum;
            }
            let limit = if pill.tab.active || pill.tab.editing {
                cap
            } else {
                f32::MAX
            };
            pills.push((pill.render)(minimum, limit, rem));
            if button_width > 0.0 {
                menu_tabs.push(pill.tab);
            }
        }
        let badge = self.badge.and_then(|badge| {
            // The worktree label yields before a readable tab or a fixed control.
            let header = (header - plus_width).max(0.0);
            let reserve = active_required + if count > 1 { menu_width } else { 0.0 };
            let cap = if badge.editing {
                header
            } else {
                (header - reserve).max(0.0)
            };
            (badge.editing || cap >= 8.0 + 2.75 * f32::from(rem)).then(|| (badge.render)(cap))
        });
        let measured = state.clone();
        let slots = self.app.clone();
        let row = div()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .children(pills)
            .on_children_prepainted(move |_, window, cx| {
                measured.update(cx, |state, cx| {
                    let bounds = state.scroll.bounds();
                    let viewport = f32::from(bounds.size.width).max(0.0);
                    let widths = state.widths();
                    // Tabs shrink to their minimums before the row overflows.
                    // Compare those, not the widths just laid out, with the
                    // space *before* reserving the button. The laid-out widths
                    // depend on whether the button shows, so deciding from them
                    // can show and hide it on alternate frames without end.
                    let overflow = count > 1 && required > available - plus_width + 0.5;
                    let current = -f32::from(state.scroll.offset().x);
                    let mut next = state.reveal.shown(&widths, viewport);
                    if !cx.has_active_drag() {
                        state.drag = None;
                        state.edge_tick = None;
                        state.reveal.set_focused(self.focused);
                        // A background rename focuses its input. Reveal that
                        // field without treating it as a new tab selection.
                        if let Some(index) = rename {
                            let field = reveal_tab(&widths, index, viewport, next);
                            next = state.reveal.scroll_to(active, &widths, viewport, field);
                        } else {
                            next = state
                                .reveal
                                .reveal_if_changed(selected, active, &widths, viewport);
                        }
                    } else if let Some((dragged, pointer)) =
                        state.drag.filter(|(_, pointer)| bounds.contains(pointer))
                    {
                        let x = f32::from(pointer.x - bounds.left());
                        let delta = state.edge_scroll(x, viewport, cx.background_executor().now());
                        next = state
                            .reveal
                            .scroll_to(active, &widths, viewport, next + delta);
                        let gap = insertion_index(&widths, x + next);
                        let _ = slots
                            .update(cx, |app, cx| app.update_tab_drop(dragged, anchor, gap, cx));
                    } else {
                        state.edge_tick = None;
                    }
                    // GPUI rounds its own limit and moves the row back to it.
                    // Asking for more would redraw without end.
                    let next = next.min(f32::from(state.scroll.max_offset().x));
                    let visibility = tab_visibility(&widths, viewport, next);
                    let moved = (next - current).abs() > 0.01;
                    if moved {
                        state.scroll.set_offset(point(px(-next), px(0.0)));
                    }
                    state.overflowing = overflow;
                    if moved || state.visibility != visibility.fully_visible {
                        state.visibility = visibility.fully_visible;
                        state.hidden_count = visibility.hidden_count;
                        window.request_animation_frame();
                    }
                });
            })
            .id(SharedString::from(format!("tabrow-{}", pane.simple())))
            .debug_selector(move || format!("tabrow-{}", anchor.simple()))
            .overflow_x_scroll()
            .track_scroll(&scroll);

        let menu = (button_width > 0.0).then(|| {
            overflow_menu(
                pane,
                (button_width, button_width < menu_width),
                menu_tabs,
                &state,
                self.app.clone(),
                window,
                cx,
            )
        });
        let menu_owner = menu
            .as_ref()
            .map(|menu| (menu.owner.clone(), self.app.clone()));
        // With the last tab out of view, the end of the row is past the count
        // that stands for it. Mark it there, so the row can stay still.
        let end_hidden = state.read(cx).visibility.last() == Some(&false);
        let end = self.drop_at_end.then(|| {
            div()
                .relative()
                .flex_none()
                .h_full()
                .child(drop_marker(cx.theme().primary).right_0())
        });
        let (end, hidden_end) = if end_hidden { (None, end) } else { (end, None) };
        let dragging = state.clone();
        let pane_drag = state.clone();
        let area = div()
            .id(SharedString::from(format!("tab-area-{pane}")))
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .on_drag_move::<DragInstance>(move |ev: &DragMoveEvent<DragInstance>, _, cx| {
                // A drop can precede the next frame. Set its gap immediately,
                // then update it as content moves under a stationary pointer.
                let pointer = ev.event.position;
                let dragged = ev.drag(cx).iid;
                let gap = dragging.update(cx, |state, _| {
                    let bounds = state.scroll.bounds();
                    state.drag = bounds.contains(&pointer).then_some((dragged, pointer));
                    if state.drag.is_some() {
                        let x = f32::from(pointer.x - bounds.left() - state.scroll.offset().x);
                        Some(insertion_index(&state.widths(), x))
                    } else {
                        ev.bounds.contains(&pointer).then_some(count)
                    }
                });
                if let Some(gap) = gap {
                    let _ = self
                        .app
                        .update(cx, |app, cx| app.update_tab_drop(dragged, anchor, gap, cx));
                }
            })
            .on_drag_move::<DragPane>(move |_, _, cx| {
                pane_drag.update(cx, |state, _| state.drag = None);
            })
            .child(row)
            .children(end)
            .children(menu)
            .children(hidden_end)
            .children(show_plus.then_some(self.plus));

        let has_badge = badge.is_some();
        let wheeled = state.clone();
        div()
            .size_full()
            .min_w_0()
            .flex()
            .items_center()
            .child(area)
            .children(badge)
            .child(self.controls)
            .on_children_prepainted(move |bounds, window, cx| {
                // Measure the whole flexible area, including any space after
                // the + button. A fitting row keeps + next to its last tab.
                let width = f32::from(bounds[0].size.width);
                let badge = if has_badge {
                    f32::from(bounds[1].size.width)
                } else {
                    0.0
                };
                let measured = (width + badge, width);
                // Decide here for the next draw, even if the minimum button
                // width itself changed with the scale or number of tabs.
                let show_menu = state.update(cx, |state, _| {
                    let show_menu = state.overflowing && width >= compact;
                    if state.available != Some(measured) || state.show_menu != show_menu {
                        state.available = Some(measured);
                        state.show_menu = show_menu;
                        window.request_animation_frame();
                    }
                    show_menu
                });
                // The current draw still includes the popover's focus path.
                if let Some((owner, app)) = &menu_owner {
                    MenuState::check_dismissal(owner, app, !show_menu, window, cx);
                }
            })
            .id(SharedString::from(format!("tab-header-{pane}")))
            // GPUI redirects the row's vertical wheel horizontally. Elsewhere
            // on the header do the same, and contain it at either end.
            .on_scroll_wheel(move |event, window, cx| {
                let max = scroll.max_offset().x;
                if max <= px(0.0) {
                    return;
                }
                // Over the row, GPUI has scrolled it by now.
                let mut offset = scroll.offset().x;
                if !scroll.bounds().contains(&event.position) {
                    let delta = event.delta.pixel_delta(window.line_height());
                    offset += if delta.x != px(0.0) { delta.x } else { delta.y };
                    window.refresh();
                }
                scroll.set_offset(point(offset.clamp(-max, px(0.0)), px(0.0)));
                wheeled.update(cx, |state, _| {
                    let viewport = f32::from(state.scroll.bounds().size.width);
                    let widths = state.widths();
                    state
                        .reveal
                        .scroll_to(active, &widths, viewport, -f32::from(offset));
                });
                cx.stop_propagation();
            })
    }
}

impl MuxelApp {
    pub(super) fn tab_strip_state(&mut self, pane: Uuid, cx: &mut App) -> Entity<StripState> {
        self.tab_strips
            .entry(pane)
            .or_insert_with(|| cx.new(|_| StripState::default()))
            .clone()
    }

    /// Forget the strips of panes that left every layout, and that Undo can't
    /// bring back.
    pub(super) fn prune_tab_strips(&mut self) {
        let mut panes = HashSet::new();
        let shown = self.workspace.projects.iter().map(|p| &p.layout);
        let closing = self.close_groups.iter().flat_map(|g| g.layouts.values());
        for layout in shown.chain(closing).flatten() {
            layout.visit_leaves(&mut |leaf| {
                panes.insert(leaf.pane_id);
            });
        }
        self.tab_strips.retain(|pane, _| panes.contains(pane));
    }

    /// Choosing a tab by name brings it into view, even when its pane already
    /// shows it and its row was scrolled away.
    pub(super) fn reveal_in_strip(&self, iid: Uuid, cx: &mut App) {
        let leaf = self
            .workspace
            .instance(iid)
            .and_then(|instance| self.workspace.project(instance.project_id))
            .and_then(|project| project.layout.as_ref())
            .and_then(|layout| layout.leaf_containing(iid));
        if let Some(PaneNode::Leaf(leaf)) = leaf
            && let Some(strip) = self.tab_strips.get(&leaf.pane_id)
        {
            strip.update(cx, |strip, _| strip.reveal.reveal_again());
        }
    }

    // Called only on a trigger press and after owner release, outside render.
    // A live handle can belong to a hidden field. Require a path from this
    // window's distinct workspace root to the selected pane's actual input.
    fn tab_menu_input(&self, window: &Window, cx: &App) -> Option<(Uuid, gpui::FocusHandle)> {
        let id = window.window_handle().window_id();
        let (pid, root) = if self.main_window.is_some_and(|w| w.window_id() == id) {
            if self.main_panes_covered() {
                return None;
            }
            (self.workspace.active_project?, &self.focus_handle)
        } else {
            let secondary = self.secondary_windows.iter().find(|s| s.window_id == id)?;
            (secondary.pid, &secondary.focus_handle)
        };
        let project = self.workspace.project(pid)?;
        let iid = self.window_active_instance(project)?;
        if self.popouts.contains_key(&iid)
            || !project
                .layout
                .as_ref()?
                .shown_tabs(self.active_instance, self.maximized)
                .contains(&iid)
        {
            return None;
        }
        let input = if let Some(terminal) = self.terminals.get(&iid) {
            terminal.focus_handle(cx)
        } else {
            let editor = self.editors.get(&iid)?.read(cx);
            if editor.show_rendered() && editor.is_renderable() {
                return None;
            }
            editor.focus_handle(cx)
        };
        (root != &input && root.contains(&input, window)).then_some((iid, input))
    }

    /// A cached menu row may outlive a tab, its group or the owning window.
    fn select_tab_from_menu(
        &mut self,
        pane: Uuid,
        iid: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(instance) = self.workspace.instance(iid) else {
            return;
        };
        let pid = instance.project_id;
        let member = self
            .workspace
            .project(pid)
            .and_then(|p| p.layout.as_ref())
            .and_then(|layout| layout.leaf_containing(iid))
            .is_some_and(|node| matches!(node, PaneNode::Leaf(leaf) if leaf.pane_id == pane));
        let owner = self.editor_secondary_window(iid).or(self.main_window);
        if !member
            || owner.is_none_or(|owner| owner.window_id() != window.window_handle().window_id())
            || (self.is_main_window(window)
                && (self.workspace.active_project != Some(pid) || self.main_panes_covered()))
        {
            return;
        }
        self.focus_instance_from_pointer(iid, window, cx);
        self.reveal_in_strip(iid, cx);
    }

    fn tab_menu_open(&mut self, id: gpui::EntityId, open: bool, cx: &mut Context<Self>) {
        let changed = if open {
            self.open_tab_menus.insert(id)
        } else {
            self.open_tab_menus.remove(&id)
        };
        if changed {
            cx.notify();
        }
    }
}

// Conditional keyed state is released when a row fits or its pane disappears.
#[derive(Default)]
struct MenuState {
    menu: Option<Entity<PopupMenu>>,
    popover: Option<WeakEntity<PopoverState>>,
    prior_input: Option<(Uuid, gpui::WeakFocusHandle)>,
    /// What had the keyboard before the list, whatever that was.
    opened_over: Option<gpui::WeakFocusHandle>,
}

impl MenuState {
    fn restore_input(
        &self,
        app: &MuxelApp,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::FocusHandle> {
        let (iid, prior) = self.prior_input.as_ref()?;
        if !window.is_window_active()
            || !self.menu.as_ref()?.focus_handle(cx).is_focused(window)
            || app.any_overlay_open(cx)
        {
            return None;
        }
        let (selected, input) = app.tab_menu_input(window, cx)?;
        (*iid == selected && prior == &input).then_some(input)
    }

    fn check_dismissal(
        owner: &Entity<Self>,
        app: &WeakEntity<MuxelApp>,
        removing: bool,
        window: &Window,
        cx: &mut App,
    ) {
        let Some(menu) = &owner.read(cx).menu else {
            return;
        };
        let opening = menu.entity_id();
        let list = menu.focus_handle(cx);
        let (owner, app) = (owner.downgrade(), app.clone());
        window.defer(cx, move |window, cx| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let state = owner.read(cx);
            if state
                .menu
                .as_ref()
                .is_none_or(|menu| menu.entity_id() != opening)
            {
                return;
            }
            let Some(popover) = state.popover.as_ref().and_then(WeakEntity::upgrade) else {
                return;
            };
            let opened_over = state.opened_over.clone();
            // Only a new target in this window counts as moving away. The
            // component restores focus only if it still owns the focus path.
            let focus = popover.read(cx).focus_handle(cx);
            if removing
                || window
                    .focused(cx)
                    .is_some_and(|target| !focus.contains(&target, window))
            {
                if let Some(before) = opened_over {
                    let _ = app.update(cx, |app, _| app.leave_tab_list(&list, before, window));
                }
                popover.update(cx, |state, cx| state.dismiss(window, cx));
            }
        });
    }
}

/// Bind the component's actual keyed state before its trigger can open it.
#[derive(IntoElement)]
struct MenuPopover {
    id: SharedString,
    owner: Entity<MenuState>,
    popover: Popover,
}

impl RenderOnce for MenuPopover {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let popover = window.use_keyed_state(self.id, cx, |_, cx| PopoverState::new(false, cx));
        self.owner
            .update(cx, |owner, _| owner.popover = Some(popover.downgrade()));
        self.popover.render(window, cx)
    }
}

fn overflow_menu(
    pane: Uuid,
    (width, compact): (f32, bool),
    tabs: Vec<MenuTab>,
    strip: &Entity<StripState>,
    app: WeakEntity<MuxelApp>,
    window: &mut Window,
    cx: &mut App,
) -> MenuPopover {
    let released = app.clone();
    let owner = window.use_keyed_state(
        SharedString::from(format!("tab-overflow-owner-{pane}")),
        cx,
        |window, cx| {
            let handle = window.window_handle();
            let id = cx.entity_id();
            cx.on_release(move |owner: &mut MenuState, cx| {
                // Replacing a split can release the owner without a final
                // prepaint. Keep this opening alive until we check whether
                // its menu still owns focus. Dropping it first blurs GPUI.
                let opening = std::mem::take(owner);
                cx.defer(move |cx| {
                    let _ = released.update(cx, |app, cx| app.tab_menu_open(id, false, cx));
                    let Some(popover) = opening.popover.as_ref().and_then(WeakEntity::upgrade)
                    else {
                        return;
                    };
                    // Dismiss the component too. Its global deferred entry
                    // otherwise blocks context menus on text inputs.
                    let dismiss = |_: gpui::AnyView, window: &mut Window, cx: &mut App| {
                        popover.update(cx, |state, cx| state.dismiss(window, cx));
                    };
                    if handle
                        .update(cx, |view, window, cx| {
                            dismiss(view, window, cx);
                            if let Some(app) = released.upgrade()
                                && let Some(input) = opening.restore_input(app.read(cx), window, cx)
                            {
                                window.focus(&input, cx);
                            }
                        })
                        .is_err()
                        && let Some(window) = cx.windows().into_iter().next()
                    {
                        // A closed window needs component cleanup only.
                        let _ = window.update(cx, dismiss);
                    }
                });
            })
            .detach();
            MenuState::default()
        },
    );
    let owner_id = owner.entity_id();
    let on_change = app.clone();
    let weak_owner = owner.downgrade();
    let pointer = owner.downgrade();
    let pressed = app.clone();
    let keyboard = owner.downgrade();
    let menu_state = owner.clone();
    let visible = strip.read(cx).visibility.clone();
    let hidden = strip.read(cx).hidden_count;
    let id = SharedString::from(format!("tab-overflow-popover-{pane}"));
    let button = Button::new(SharedString::from(format!("tab-overflow-{pane}")));
    let button = if compact {
        button.px_0()
    } else {
        button.icon(IconName::ChevronDown)
    };
    let popover = Popover::new(id.clone())
        .appearance(false)
        .overlay_closable(false)
        .anchor(Anchor::TopRight)
        .trigger(
            button
                .debug_selector(move || format!("tab-overflow-{pane}"))
                .tooltip(tf(
                    "Show all tabs ({count} out of view)",
                    &[("count", &hidden.to_string())],
                ))
                .ghost()
                .xsmall()
                .label(hidden.to_string())
                .w(px(width))
                .flex_none()
                // The button gets the press before the surrounding popover
                // moves focus. The prior input can be in another pane.
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    let prior = pressed
                        .upgrade()
                        .and_then(|app| app.read(cx).tab_menu_input(window, cx))
                        .filter(|(_, input)| input.is_focused(window))
                        .map(|(iid, input)| (iid, input.downgrade()));
                    let before = window.focused(cx).map(|focus| focus.downgrade());
                    let _ = pointer.update(cx, |owner, _| {
                        (owner.prior_input, owner.opened_over) = (prior, before);
                    });
                })
                .on_click(move |event, window, cx| {
                    // Popover handles pointer presses on its trigger. A tab-stop
                    // activation sends a click without a preceding mouse down.
                    let before = window.focused(cx).map(|focus| focus.downgrade());
                    if matches!(event, gpui::ClickEvent::Keyboard(_))
                        && let Some(owner) = keyboard.upgrade()
                        && let Some(popover) = owner.update(cx, |owner, _| {
                            (owner.prior_input, owner.opened_over) = (None, before);
                            owner.popover.as_ref().and_then(WeakEntity::upgrade)
                        })
                    {
                        popover.update(cx, |state, cx| state.show(window, cx));
                    }
                }),
        )
        .on_open_change(move |open, _, cx| {
            if !open {
                let _ = weak_owner.update(cx, |owner, _| {
                    owner.menu = None;
                    (owner.prior_input, owner.opened_over) = (None, None);
                });
            }
            let _ = on_change.update(cx, |app, cx| app.tab_menu_open(owner_id, *open, cx));
        })
        .content(move |_, window, cx| {
            if let Some(menu) = menu_state.read(cx).menu.clone() {
                return menu;
            }
            let menu = PopupMenu::build(window, cx, |mut menu, _, _| {
                menu = menu
                    .check_side(Side::Right)
                    .scrollable(true)
                    .min_w(px(320.0))
                    .max_w(px(500.0));
                for (index, tab) in tabs.iter().enumerate() {
                    let row = tab.clone();
                    let visible = visible.get(index).copied().unwrap_or(false);
                    let app = app.clone();
                    let id = tab.id;
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| row.clone().render(visible, cx))
                            .checked(tab.active)
                            .on_click(move |_, window, cx| {
                                let _ = app.update(cx, |app, cx| {
                                    app.select_tab_from_menu(pane, id, window, cx)
                                });
                            }),
                    );
                }
                menu
            });
            menu_state.update(cx, |state, _| state.menu = Some(menu.clone()));
            menu.focus_handle(cx).focus(window, cx);
            let popover = cx.weak_entity();
            window
                .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
                    let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                })
                .detach();
            menu
        });
    MenuPopover { id, owner, popover }
}

/// Drop markers overlay their neighbor so dragging does not change tab widths.
pub(super) fn drop_marker(color: gpui::Hsla) -> gpui::Div {
    div()
        .debug_selector(|| "tab-drop".into())
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(2.0))
        .bg(color)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use gpui::{Render, VisualTestContext, size};

    // Isolate the strip so any pending frames come from its layout, without
    // a caret, terminal or the rest of the application requesting redraws.
    struct NarrowStrip {
        app: WeakEntity<MuxelApp>,
        rename: bool,
        count: usize,
    }

    impl Render for NarrowStrip {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let pills = (0..self.count)
                .map(|index| {
                    let editing = self.rename && index == 0;
                    let tab = MenuTab {
                        id: Uuid::from_u128(index as u128 + 1),
                        name: "Long selected title".into(),
                        program: None,
                        worktree: None,
                        pinned: false,
                        kind: InstanceKind::Editor,
                        reading: ReadState::Idle,
                        editing,
                        active: index + 1 == self.count,
                    };
                    TabPill::new(tab, div().w(px(180.0)).h_full())
                })
                .collect();
            TabStrip {
                app: self.app.clone(),
                pane: Uuid::nil(),
                focused: true,
                pills,
                plus: div()
                    .debug_selector(|| "plus".into())
                    .size_5()
                    .flex_none()
                    .into_any_element(),
                badge: None,
                controls: div()
                    .debug_selector(|| "controls".into())
                    .w(px(120.0))
                    .flex_none()
                    .into_any_element(),
                drop_at_end: false,
            }
        }
    }

    fn resize_and_settle(cx: &mut VisualTestContext, width: Pixels) {
        cx.simulate_resize(size(width, px(400.0)));
        for frame in 0..12 {
            let pending = cx.update(|window, cx| {
                let pending = window.simulate_next_frame(cx);
                window.refresh();
                window.draw(cx).clear(cx);
                pending
            });
            if frame >= 8 {
                assert_eq!(pending, 0, "strip did not settle at {width:?}");
            }
        }
    }

    #[test]
    fn narrow_headers_keep_the_pane_controls_and_only_whole_tab_buttons() {
        super::super::popout_lifecycle_tests::with_visual_app(|app, main| {
            for rem in [16.0, 32.0] {
                let (_, cx) = main.cx.add_window_view(|window, _| {
                    window.set_rem_size(px(rem));
                    NarrowStrip {
                        app: app.downgrade(),
                        rename: false,
                        count: 3,
                    }
                });
                let menu_id: &str = format!("tab-overflow-{}", Uuid::nil()).leak();
                // The same fixed pane controls leave space for zero, one,
                // two compact buttons, or a fitting row.
                for (space, menu, plus) in [
                    (1.875 * rem, true, false),
                    (rem, false, false),
                    (2.75 * rem, true, true),
                    (4.0 * rem, true, true),
                    (800.0, false, true),
                ] {
                    let width = px(120.0 + space);
                    resize_and_settle(cx, width);
                    let controls = cx.debug_bounds("controls").unwrap();
                    assert_eq!(controls.size.width, px(120.0));
                    assert_eq!(
                        controls.right(),
                        width,
                        "pane controls clipped at {width:?}"
                    );
                    let mut right = px(0.0);
                    for (id, shown) in [(menu_id, menu), ("plus", plus)] {
                        let button = cx.debug_bounds(id);
                        assert_eq!(button.is_some(), shown, "{id} at {width:?}");
                        if let Some(button) = button {
                            assert!(button.left() >= right && button.right() <= controls.left());
                            assert!(button.size.width >= px(1.25 * rem));
                            right = button.right();
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn a_narrow_single_tab_and_an_inactive_rename_stop_requesting_frames() {
        super::super::popout_lifecycle_tests::with_visual_app(|app, main| {
            for (rename, rem, width) in [
                (false, 16.0, 140.0),
                (false, 16.0, 155.0),
                (true, 16.0, 340.0),
                (true, 96.0, 530.0),
            ] {
                let (_, cx) = main.cx.add_window_view(|window, _| {
                    window.set_rem_size(px(rem));
                    NarrowStrip {
                        app: app.downgrade(),
                        rename,
                        count: if rename { 2 } else { 1 },
                    }
                });
                for width in [2000.0, width] {
                    resize_and_settle(cx, px(width));
                }
            }
        });
    }
}
