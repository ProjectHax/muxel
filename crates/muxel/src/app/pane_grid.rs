//! The grid each pane gives its terminal, measured where the pane is laid out.
//!
//! A terminal's PTY opens before its view exists, and the view isn't painted
//! until the program has drawn something visible: until then the pane shows
//! "Starting terminal…". A shell's first prompt is therefore drawn at whatever
//! size the PTY opened with. A prompt drawn at any other width than its pane's
//! is reflowed by the later resize, and PowerShell's line editor then draws the
//! first command over it. So a launch opens its PTY at the size measured here,
//! waiting at most one frame for its pane to be laid out.

use gpui::{App, Bounds, IntoElement, Pixels, SharedString, Styled, Window, canvas, px};
use muxel_terminal::TerminalSession;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// The longest a launch waits for its project's next layout. A shown project
/// is laid out in its window's next frame, so this only bounds a window that
/// draws nothing (one started hidden, say); the launch then opens at its best
/// earlier guess, as it always did.
pub(super) const PANE_LAYOUT_WAIT: Duration = Duration::from_millis(250);

/// Shared with the measuring elements, which run while a window draws.
pub(super) type SharedPaneGrids = Rc<RefCell<PaneGrids>>;

#[derive(Default)]
pub(super) struct PaneGrids {
    /// The grid each tab's pane gave its terminal at the pane's latest layout.
    grids: HashMap<Uuid, (u16, u16)>,
    /// The tabs whose pane was in sight at that layout.
    in_sight: HashSet<Uuid>,
    /// Launches waiting for their project's next layout, by project. Dropping
    /// a sender wakes its launch.
    waiting: HashMap<Uuid, Vec<async_channel::Sender<()>>>,
}

impl PaneGrids {
    /// The grid `iid`'s pane gave its terminal when it was last laid out.
    pub(super) fn grid(&self, iid: Uuid) -> Option<(u16, u16)> {
        self.grids.get(&iid).copied()
    }

    /// Whether one could see what is typed in `iid`'s pane when it was last laid out.
    pub(super) fn in_sight(&self, iid: Uuid) -> bool {
        self.in_sight.contains(&iid)
    }

    /// Resolves once `pid`'s panes have next been laid out.
    pub(super) fn next_layout(&mut self, pid: Uuid) -> async_channel::Receiver<()> {
        let (wake, woken) = async_channel::bounded(1);
        self.waiting.entry(pid).or_default().push(wake);
        woken
    }

    /// Forget panes that no longer exist, and launches that stopped waiting: one
    /// that timed out (its window drew nothing) dropped its receiver, and its
    /// project may never draw again to clear it.
    pub(super) fn prune(&mut self, live: &HashSet<Uuid>) {
        self.grids.retain(|iid, _| live.contains(iid));
        self.in_sight.retain(|iid| live.contains(iid));
        self.waiting.retain(|_, wakes| {
            wakes.retain(|wake| !wake.is_closed());
            !wakes.is_empty()
        });
    }
}

/// Whether all of `pane` is in `shown`, the part of the window that panes are drawn in. They
/// can need more room than that has: rows scroll sideways then, and the end of a column is cut
/// off. Whatever is hidden of a terminal could be the line that is typed in.
fn is_in_sight(pane: Bounds<Pixels>, shown: Bounds<Pixels>) -> bool {
    let seen = pane.intersect(&shown).size;
    // Edges can be off by a fraction of a pixel.
    let slack = px(1.0);
    !pane.is_empty()
        && seen.width + slack >= pane.size.width
        && seen.height + slack >= pane.size.height
}

/// Measures a pane's body as it is laid out: records the grid its tabs'
/// terminals get there and whether it's in sight, and moves any of its
/// terminals that hasn't drawn yet to that size, so a pane resized while its
/// program starts still opens at the right size. Place it inside the pane body,
/// which must be `relative`.
pub(super) fn measure_pane(
    grids: SharedPaneGrids,
    tabs: Vec<Uuid>,
    starting: Vec<Arc<TerminalSession>>,
    font_family: SharedString,
    font_size: f32,
) -> impl IntoElement {
    canvas(
        move |bounds, window: &mut Window, cx: &mut App| {
            let grid = muxel_terminal::pane_grid(window, &font_family, font_size, bounds.size);
            let in_sight = is_in_sight(bounds, window.content_mask().bounds);
            let mut state = grids.borrow_mut();
            for tab in tabs {
                state.grids.insert(tab, grid);
                if in_sight {
                    state.in_sight.insert(tab);
                } else {
                    state.in_sight.remove(&tab);
                }
            }
            drop(state);
            // A drag churns the layout; the terminal element waits it out too.
            if cx.has_active_drag() {
                return;
            }
            let mut settling = false;
            for session in starting {
                settling |= session.resize(grid.0, grid.1);
            }
            if settling {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    // Over the body. With no place of its own it would come after what's in there.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Wakes the launches waiting on `pid`'s layout. Place it after the pane area
/// in the element tree: elements are measured in tree order, so every pane the
/// window shows has been measured by the time this runs.
pub(super) fn layout_done(grids: SharedPaneGrids, pid: Uuid) -> impl IntoElement {
    canvas(
        move |_, _, _| {
            grids.borrow_mut().waiting.remove(&pid);
        },
        |_, _, _, _| {},
    )
    .absolute()
}

#[cfg(test)]
mod tests {
    use super::{PaneGrids, is_in_sight};
    use gpui::{Bounds, point, px, size};
    use std::collections::HashSet;
    use uuid::Uuid;

    #[test]
    fn a_pane_is_in_sight_only_as_a_whole() {
        let at = |x: f32, y: f32, width: f32, height: f32| {
            Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
        };
        let shown = at(200.0, 50.0, 668.0, 400.0);
        for (pane, whole) in [
            (at(200.0, 50.0, 668.0, 400.0), true),
            (at(199.5, 50.0, 340.0, 400.5), true),
            (at(188.0, 50.0, 340.0, 400.0), false),
            (at(540.0, 50.0, 340.0, 400.0), false),
            (at(200.0, 340.0, 340.0, 120.0), false),
            (at(900.0, 50.0, 340.0, 400.0), false),
            // A window too low for the pane's body leaves it no height.
            (at(200.0, 50.0, 668.0, 0.0), false),
        ] {
            assert_eq!(is_in_sight(pane, shown), whole, "{pane:?}");
        }
    }

    #[test]
    fn pruning_forgets_gone_panes_and_launches_that_stopped_waiting() {
        let mut grids = PaneGrids::default();
        let (kept, gone) = (Uuid::new_v4(), Uuid::new_v4());
        grids.grids.insert(kept, (120, 30));
        grids.grids.insert(gone, (120, 30));
        let project = Uuid::new_v4();
        let waiting = grids.next_layout(project);
        // A launch whose window drew nothing gives up and drops its receiver.
        drop(grids.next_layout(project));
        let live = HashSet::from([kept]);

        grids.prune(&live);
        assert_eq!(grids.grid(kept), Some((120, 30)));
        assert_eq!(grids.grid(gone), None);
        assert_eq!(grids.waiting.get(&project).map(Vec::len), Some(1));

        drop(waiting);
        grids.prune(&live);
        assert!(grids.waiting.is_empty());
    }
}
