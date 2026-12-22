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

/// Where a tab row was left, and when to bring its selected tab into view.
/// Only a scroll, or a reveal that moves the row, puts the place somewhere new.
#[derive(Default)]
pub struct TabStripScroll {
    selection: Option<uuid::Uuid>,
    place: f32,
    // The row's width when it was left there.
    place_viewport: f32,
    // The selected tab was in view when the row was left.
    following: bool,
    focused: bool,
}

impl TabStripScroll {
    /// Returning to a group makes its selected tab active again, even when
    /// that group's saved selection did not change while another group had focus.
    pub fn set_focused(&mut self, focused: bool) {
        if focused && !self.focused {
            self.reveal_again();
        }
        self.focused = focused;
    }

    /// Bring the selected tab into view even if the row was scrolled from it.
    pub fn reveal_again(&mut self) {
        self.selection = None;
    }

    /// Leave the row at `offset`. It follows the selected tab from there only
    /// if that is in view. A scroll that can't move the row changes nothing.
    pub fn scroll_to(&mut self, active: usize, widths: &[f32], viewport: f32, offset: f32) -> f32 {
        let viewport = viewport.max(0.0);
        let shown = self.shown(widths, viewport);
        let max = (widths.iter().sum::<f32>() - viewport).max(0.0);
        let place = offset.clamp(0.0, max);
        // GPUI rounds the row's end to two decimals.
        if (place - shown).abs() <= 0.01 {
            return shown;
        }
        self.place = place;
        self.place_viewport = viewport;
        let reveal = reveal_from(widths, active, viewport, place);
        self.following = (reveal - place).abs() <= 0.5;
        place
    }

    /// The place, as far as the row can scroll now. A wider row can't scroll as
    /// far, but the place waits for it to narrow. It gives way only when the
    /// tabs left can't reach it, at the width it was left at or a narrower one.
    pub fn shown(&mut self, widths: &[f32], viewport: f32) -> f32 {
        let viewport = viewport.max(0.0);
        let total: f32 = widths.iter().sum();
        let narrowest = viewport.min(self.place_viewport);
        self.place = self.place.min((total - narrowest).max(0.0));
        // The tabs left may only just reach it. From then on a wider row
        // doesn't take it away.
        self.place_viewport = self.place_viewport.min(total - self.place);
        self.place.min((total - viewport).max(0.0))
    }

    /// Follow a visible selection through layout changes. A person scrolling
    /// away from it keeps their place until they select or return to the tab.
    pub fn reveal_if_changed(
        &mut self,
        active: uuid::Uuid,
        index: usize,
        widths: &[f32],
        viewport: f32,
    ) -> f32 {
        let shown = self.shown(widths, viewport);
        if self.selection.replace(active) == Some(active) && !self.following {
            return shown;
        }
        self.following = true;
        let reveal = reveal_from(widths, index, viewport.max(0.0), shown);
        self.scroll_to(index, widths, viewport, reveal)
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

    const FIRST: uuid::Uuid = uuid::Uuid::from_u128(1);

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
        let widths = [100.0; 14];
        assert_eq!(strip.reveal_if_changed(last, 13, &widths, 400.0), 1000.0);
        // Wheel away from the active tab, then redraw without a selection change.
        assert_eq!(strip.scroll_to(13, &widths, 400.0, 200.0), 200.0);
        assert_eq!(strip.reveal_if_changed(last, 13, &widths, 400.0), 200.0);
        let mut renamed = widths;
        renamed[0] = 120.0;
        assert_eq!(strip.reveal_if_changed(last, 13, &renamed, 400.0), 200.0);
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &renamed, 400.0), 0.0);
    }

    #[test]
    fn removing_a_tab_before_an_offscreen_selection_only_clamps_the_scroll() {
        let mut strip = TabStripScroll::default();
        let last = uuid::Uuid::from_u128(14);
        let widths = [100.0; 14];
        strip.reveal_if_changed(last, 13, &widths, 400.0);
        strip.scroll_to(13, &widths, 400.0, 0.0);
        let offset = strip.reveal_if_changed(last, 12, &widths[..13], 400.0);
        assert_eq!(offset, 0.0);

        strip.reveal_if_changed(FIRST, 0, &widths[..13], 400.0);
        strip.scroll_to(0, &widths[..13], 400.0, 900.0);
        let offset = strip.reveal_if_changed(FIRST, 0, &widths[..12], 400.0);
        assert_eq!(offset, 800.0);
    }

    /// Fourteen 100 px tabs in a 400 px row, the first one selected, scrolled
    /// to `place`.
    fn scrolled_to(place: f32) -> TabStripScroll {
        let mut strip = TabStripScroll::default();
        let widths = [100.0; 14];
        strip.reveal_if_changed(FIRST, 0, &widths, 400.0);
        assert_eq!(strip.scroll_to(0, &widths, 400.0, place), place);
        strip
    }

    #[test]
    fn keep_a_visible_selection_in_view_when_the_row_or_titles_resize() {
        let mut strip = TabStripScroll::default();
        let last = uuid::Uuid::from_u128(14);
        let widths = [100.0; 14];
        assert_eq!(strip.reveal_if_changed(last, 13, &widths, 400.0), 1000.0);
        assert_eq!(strip.reveal_if_changed(last, 13, &widths, 160.0), 1240.0);
        let mut renamed = widths;
        renamed[0] = 120.0;
        assert_eq!(strip.reveal_if_changed(last, 13, &renamed, 160.0), 1260.0);
    }

    #[test]
    fn a_wider_row_gives_the_place_back_when_it_narrows_again() {
        let widths = [100.0; 14];
        // Maximized until less of the row overflows or all of it fits.
        for (wide, clamped) in [(1000.0, 400.0), (1400.0, 0.0)] {
            let mut strip = scrolled_to(700.0);
            for _ in 0..2 {
                assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, wide), clamped);
            }
            assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 400.0), 700.0);
        }
        // Scrolling in the wide row makes a new place.
        let mut strip = scrolled_to(700.0);
        strip.reveal_if_changed(FIRST, 0, &widths, 1000.0);
        strip.scroll_to(0, &widths, 1000.0, 200.0);
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 400.0), 200.0);
    }

    #[test]
    fn a_scroll_that_cannot_move_the_row_keeps_the_place() {
        let widths = [100.0; 14];
        // Pushed against the end, resting there, and with every tab in view.
        for (wide, to, shown) in [
            (1000.0, 460.0, 400.0),
            (1000.0, 399.995, 400.0),
            (1400.0, 60.0, 0.0),
            (1400.0, -60.0, 0.0),
        ] {
            let mut strip = scrolled_to(700.0);
            assert_eq!(strip.scroll_to(0, &widths, wide, to), shown);
            assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 400.0), 700.0);
        }
        // A small step is still a scroll.
        let mut strip = scrolled_to(700.0);
        strip.scroll_to(0, &widths, 1000.0, 399.75);
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 400.0), 399.75);
    }

    #[test]
    fn dragging_a_divider_wide_and_back_keeps_the_place() {
        // A drag shows the place on every frame and looks at the selection
        // again only once it ends.
        let widths = [100.0; 14];
        let mut strip = scrolled_to(700.0);
        for (viewport, offset) in [(600.0, 700.0), (1000.0, 400.0), (1500.0, 0.0)] {
            assert_eq!(strip.shown(&widths, viewport), offset);
        }
        assert_eq!(strip.shown(&widths, 400.0), 700.0);
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 400.0), 700.0);
    }

    #[test]
    fn closing_tabs_leaves_the_row_where_it_ends_up() {
        let widths = [100.0; 14];
        let mut longer = [100.0; 13];
        longer[12] = 140.0;
        // Scrolled to the end, then a background tab closes, in the same row
        // or while it is wide enough for every tab.
        for wide in [400.0, 1400.0] {
            let mut strip = scrolled_to(1000.0);
            strip.reveal_if_changed(FIRST, 0, &widths, wide);
            strip.reveal_if_changed(FIRST, 0, &widths[..13], wide);
            assert_eq!(
                strip.reveal_if_changed(FIRST, 0, &widths[..13], 400.0),
                900.0
            );
            // A longer title or a new tab doesn't pull it on to where it was.
            for tabs in [&longer[..], &widths[..]] {
                for viewport in [400.0, 420.0, 400.0] {
                    assert_eq!(strip.reveal_if_changed(FIRST, 0, tabs, viewport), 900.0);
                }
            }
        }
    }

    #[test]
    fn a_narrower_row_keeps_what_it_can_still_reach() {
        // Thirteen tabs in 300 px still scroll to 1000, and twelve to 900.
        let widths = [100.0; 14];
        let mut strip = scrolled_to(900.0);
        for tabs in [14, 13, 12] {
            assert_eq!(
                strip.reveal_if_changed(FIRST, 0, &widths[..tabs], 300.0),
                900.0
            );
        }
        // Twelve only just reach it. Maximized and restored, it's still there.
        for (viewport, offset) in [(1000.0, 200.0), (300.0, 900.0)] {
            assert_eq!(
                strip.reveal_if_changed(FIRST, 0, &widths[..12], viewport),
                offset
            );
        }
        // One more is the first that takes the place away. The wider row it
        // came from shows less of it and gives it back.
        for (viewport, offset) in [(300.0, 800.0), (400.0, 700.0), (300.0, 800.0)] {
            assert_eq!(
                strip.reveal_if_changed(FIRST, 0, &widths[..11], viewport),
                offset
            );
        }
    }

    #[test]
    fn a_tab_opened_in_the_background_keeps_the_place() {
        let widths = [100.0; 15];
        let mut strip = scrolled_to(700.0);
        // The wide row shows every tab, and then all but one.
        assert_eq!(
            strip.reveal_if_changed(FIRST, 0, &widths[..14], 1400.0),
            0.0
        );
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 1400.0), 100.0);
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 400.0), 700.0);
        // It doesn't start following the selected tab either.
        assert_eq!(strip.reveal_if_changed(FIRST, 0, &widths, 380.0), 700.0);
    }

    #[test]
    fn a_count_that_gains_or_loses_a_digit_keeps_the_place() {
        // The count is 8 px wider from ten tabs on, and the row that much
        // narrower.
        let widths = [100.0; 10];
        let mut strip = TabStripScroll::default();
        strip.reveal_if_changed(FIRST, 0, &widths[..9], 400.0);
        strip.scroll_to(0, &widths[..9], 400.0, 500.0);
        for (tabs, viewport, offset) in [(9, 700.0, 200.0), (10, 692.0, 308.0), (10, 392.0, 500.0)]
        {
            assert_eq!(
                strip.reveal_if_changed(FIRST, 0, &widths[..tabs], viewport),
                offset
            );
        }
        // At the end of ten, one closes and another opens. The row doesn't go
        // back to an end it no longer had.
        strip.scroll_to(0, &widths, 392.0, 608.0);
        for (tabs, viewport, offset) in [(10, 392.0, 608.0), (9, 400.0, 500.0), (10, 392.0, 508.0)]
        {
            assert_eq!(
                strip.reveal_if_changed(FIRST, 0, &widths[..tabs], viewport),
                offset
            );
        }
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
        let widths = [100.0; 14];
        strip.set_focused(true);
        assert_eq!(strip.reveal_if_changed(active, 13, &widths, 400.0), 1000.0);
        strip.set_focused(false);
        strip.scroll_to(13, &widths, 400.0, 200.0);
        assert_eq!(strip.reveal_if_changed(active, 13, &widths, 400.0), 200.0);
        strip.set_focused(true);
        assert_eq!(strip.reveal_if_changed(active, 13, &widths, 400.0), 1000.0);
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
