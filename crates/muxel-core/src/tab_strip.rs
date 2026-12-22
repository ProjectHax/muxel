//! Horizontal tab-strip geometry, in logical pixels and positive scroll offsets.

#[derive(Debug, PartialEq)]
pub struct TabVisibility {
    pub fully_visible: Vec<bool>,
    pub hidden_count: usize,
}

/// Partly clipped tabs count as hidden, at either end of the viewport.
pub fn tab_visibility(widths: &[f32], viewport: f32, offset: f32) -> TabVisibility {
    let mut left = 0.0;
    let mut hidden_count = 0;
    let fully_visible = widths
        .iter()
        .map(|width| {
            let right = left + width;
            let visible =
                viewport > 0.0 && left >= offset - 0.5 && right <= offset + viewport + 0.5;
            left = right;
            hidden_count += usize::from(!visible);
            visible
        })
        .collect();
    TabVisibility {
        fully_visible,
        hidden_count,
    }
}

/// Scroll the smallest distance that fully reveals `active`. A tab wider than
/// the viewport is aligned at its leading edge. Invalid indices only clamp the
/// current offset to the remaining content (for example after closing tabs).
pub fn reveal_tab(widths: &[f32], active: usize, viewport: f32, offset: f32) -> f32 {
    let viewport = viewport.max(0.0);
    let max = (widths.iter().sum::<f32>() - viewport).max(0.0);
    reveal_from(widths, active, viewport, offset.clamp(0.0, max))
}

// The starting offset is already in bounds. Aligning a clipped edge moves
// no farther than the last possible scroll position.
fn reveal_from(widths: &[f32], active: usize, viewport: f32, offset: f32) -> f32 {
    let Some(&width) = widths.get(active) else {
        return offset;
    };
    let left: f32 = widths[..active].iter().sum();
    let right = left + width;
    if width > viewport || left < offset {
        left
    } else if right > offset + viewport {
        right - viewport
    } else {
        offset
    }
}

/// Follow a visible selection through layout changes. A person scrolling
/// away from it keeps their place until they select or return to the tab.
#[derive(Default)]
pub struct TabStripScroll {
    selection: Option<uuid::Uuid>,
    offset: f32,
    following: bool,
    focused: bool,
}

impl TabStripScroll {
    /// Returning to a group makes its selected tab active again, even when
    /// that group's saved selection did not change while another group had focus.
    pub fn set_focused(&mut self, focused: bool) {
        if focused && !self.focused {
            self.selection = None;
        }
        self.focused = focused;
    }

    pub fn reveal_if_changed(
        &mut self,
        active: uuid::Uuid,
        index: usize,
        widths: &[f32],
        viewport: f32,
        offset: f32,
    ) -> f32 {
        // The scroll handle may already have clamped the previous offset
        // after a close or resize. Only additional movement is a scroll.
        let viewport = viewport.max(0.0);
        let max = (widths.iter().sum::<f32>() - viewport).max(0.0);
        let current = offset.clamp(0.0, max);
        let scrolled = (current - self.offset.min(max)).abs() > 0.01;
        let reveal = reveal_from(widths, index, viewport, current);
        self.offset = if self.selection != Some(active) || (self.following && !scrolled) {
            reveal
        } else {
            current
        };
        self.selection = Some(active);
        self.following = (self.offset - reveal).abs() <= 0.5;
        self.offset
    }
}

/// The insertion slot under a pointer in content coordinates, including after
/// edge scrolling without a new pointer event. Each pill's midpoint divides
/// its before/after targets.
pub fn insertion_index(widths: &[f32], pointer: f32) -> usize {
    let mut left = 0.0;
    for (index, width) in widths.iter().enumerate() {
        if pointer < left + width / 2.0 {
            return index;
        }
        left += width;
    }
    widths.len()
}

#[cfg(test)]
mod tests {
    use super::{TabStripScroll, insertion_index, reveal_tab, tab_visibility};

    #[test]
    fn hidden_count_includes_partly_clipped_tabs_at_both_ends() {
        for (offset, viewport, visible, hidden) in [
            (0.0, 200.0, vec![true, true, false, false], 2),
            (50.0, 200.0, vec![false, true, false, false], 3),
            (200.0, 200.0, vec![false, false, true, true], 2),
            (0.0, 400.0, vec![true; 4], 0),
            (0.0, 50.0, vec![false; 4], 4),
        ] {
            let state = tab_visibility(&[100.0; 4], viewport, offset);
            assert_eq!(state.fully_visible, visible);
            assert_eq!(state.hidden_count, hidden);
        }
        assert_eq!(tab_visibility(&[], 100.0, 0.0).hidden_count, 0);
    }

    #[test]
    fn manual_scroll_survives_title_changes_until_an_explicit_selection() {
        let mut strip = TabStripScroll::default();
        let last = uuid::Uuid::from_u128(14);
        let first = uuid::Uuid::from_u128(1);
        let widths = [100.0; 14];
        assert_eq!(
            strip.reveal_if_changed(last, 13, &widths, 400.0, 0.0),
            1000.0
        );
        // Wheel away from the active tab, then redraw without a selection change.
        assert_eq!(
            strip.reveal_if_changed(last, 13, &widths, 400.0, 200.0),
            200.0
        );
        let mut renamed = widths;
        renamed[0] = 120.0;
        assert_eq!(
            strip.reveal_if_changed(last, 13, &renamed, 400.0, 200.0),
            200.0
        );
        assert_eq!(
            strip.reveal_if_changed(first, 0, &renamed, 400.0, 200.0),
            0.0
        );
    }

    #[test]
    fn removing_a_tab_before_an_offscreen_selection_only_clamps_the_scroll() {
        let mut strip = TabStripScroll::default();
        let last = uuid::Uuid::from_u128(14);
        strip.reveal_if_changed(last, 13, &[100.0; 14], 400.0, 0.0);
        strip.reveal_if_changed(last, 13, &[100.0; 14], 400.0, 0.0);
        assert_eq!(
            strip.reveal_if_changed(last, 12, &[100.0; 13], 400.0, 0.0),
            0.0
        );

        let first = uuid::Uuid::from_u128(1);
        strip.reveal_if_changed(first, 0, &[100.0; 13], 400.0, 0.0);
        strip.reveal_if_changed(first, 0, &[100.0; 13], 400.0, 900.0);
        assert_eq!(
            strip.reveal_if_changed(first, 0, &[100.0; 12], 400.0, 900.0),
            800.0
        );
    }

    #[test]
    fn keep_a_visible_selection_in_view_when_the_row_or_titles_resize() {
        let mut strip = TabStripScroll::default();
        let last = uuid::Uuid::from_u128(14);
        let widths = [100.0; 14];
        assert_eq!(
            strip.reveal_if_changed(last, 13, &widths, 400.0, 0.0),
            1000.0
        );
        assert_eq!(
            strip.reveal_if_changed(last, 13, &widths, 160.0, 1000.0),
            1240.0
        );
        let mut renamed = widths;
        renamed[0] = 120.0;
        assert_eq!(
            strip.reveal_if_changed(last, 13, &renamed, 160.0, 1240.0),
            1260.0
        );
    }

    #[test]
    fn insertion_follows_the_content_under_a_stationary_pointer() {
        let widths = [60.0, 140.0, 80.0];
        assert_eq!(insertion_index(&widths, 20.0), 0);
        assert_eq!(insertion_index(&widths, 30.0), 1);
        assert_eq!(insertion_index(&widths, 129.0), 1);
        assert_eq!(insertion_index(&widths, 130.0), 2);
        assert_eq!(insertion_index(&widths, 239.0), 2);
        assert_eq!(insertion_index(&widths, 240.0), 3);
        assert_eq!(insertion_index(&[], 20.0), 0);
    }

    #[test]
    fn returning_focus_to_a_group_reveals_its_existing_selection() {
        let mut strip = TabStripScroll::default();
        let active = uuid::Uuid::from_u128(14);
        strip.set_focused(true);
        assert_eq!(
            strip.reveal_if_changed(active, 13, &[100.0; 14], 400.0, 0.0),
            1000.0
        );
        strip.set_focused(false);
        assert_eq!(
            strip.reveal_if_changed(active, 13, &[100.0; 14], 400.0, 200.0),
            200.0
        );
        strip.set_focused(true);
        assert_eq!(
            strip.reveal_if_changed(active, 13, &[100.0; 14], 400.0, 200.0),
            1000.0
        );
    }

    #[test]
    fn reveals_only_the_clipped_part_at_either_end() {
        let widths = [60.0, 140.0, 80.0, 120.0];
        assert_eq!(reveal_tab(&widths, 2, 200.0, 50.0), 80.0);
        assert_eq!(reveal_tab(&widths, 1, 200.0, 100.0), 60.0);
        assert_eq!(reveal_tab(&widths, 2, 200.0, 100.0), 100.0);
    }

    #[test]
    fn resize_close_and_oversized_tab_have_bounded_offsets() {
        assert_eq!(reveal_tab(&[100.0; 14], 13, 160.0, 1000.0), 1240.0);
        assert_eq!(reveal_tab(&[100.0; 3], 2, 200.0, 1000.0), 100.0);
        assert_eq!(reveal_tab(&[60.0, 320.0, 80.0], 1, 100.0, 0.0), 60.0);
        assert_eq!(reveal_tab(&[60.0, 320.0, 80.0], 1, 100.0, 300.0), 60.0);
        assert_eq!(reveal_tab(&[], 0, 200.0, 80.0), 0.0);
        assert_eq!(reveal_tab(&[60.0], 9, 200.0, -10.0), 0.0);
    }
}
