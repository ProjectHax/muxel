//! The custom gpui [`Element`] that paints a terminal grid, plus the
//! [`InputHandler`] that routes typed text to the PTY.
//!
//! Rendering mirrors Zed/okena's approach: adjacent same-style cells are
//! batched into a single shaped text run, and runs of the same background color
//! are merged into rectangles, to keep per-frame draw calls low.

use crate::colors::{TerminalPalette, brighten};
use crate::listener::MuxelListener;
use crate::profile::{self, PaintMode};
use crate::session::{CachedRect, CachedRun, PaintDrawList, PaintMetrics, TerminalSession};
use crate::view::TerminalMouseMode;
use alacritty_terminal::Term;
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::CursorShape as TermCursorShape;
use gpui::*;
use std::collections::HashMap;
use std::rc::Weak;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use uuid::Uuid;

/// The keys that are held to talk to an agent, if the link key is one of them. While they are,
/// the link key is down for that. A click then opens nothing, and no link is underlined.
#[derive(Clone, Default)]
pub struct TalkKeys(Arc<AtomicBool>);

impl Global for TalkKeys {}

impl TalkKeys {
    pub fn set_held(&self, held: bool) {
        self.0.store(held, Ordering::Relaxed);
    }

    pub fn are_held(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// With the link key up, nobody holds it to talk any more. The hold itself may not know that
/// yet: a page in a browser pane that was clicked meanwhile gets its key-up.
fn see_link_key(modifiers: Modifiers, cx: &App) {
    if !modifiers.secondary(cx)
        && let Some(keys) = cx.try_global::<TalkKeys>()
    {
        keys.set_held(false);
    }
}

/// Whether `modifiers` has the key that opens a link with a click, held for that.
fn link_key(modifiers: Modifiers, cx: &App) -> bool {
    let talking = cx.try_global::<TalkKeys>().is_some_and(TalkKeys::are_held);
    modifiers.secondary(cx) && !talking
}

/// gpui element rendering one [`TerminalSession`].
pub struct TerminalElement {
    instance_id: Uuid,
    session: Arc<TerminalSession>,
    /// The owning [`crate::view::TerminalView`] entity. Event handlers repaint by
    /// `cx.notify(view_id)` — NOT `window.request_animation_frame()`, which reads
    /// `current_view()`; that is only set during draw phases and **panics** (empty
    /// entity stack) when called from mouse/modifier dispatch. And not
    /// `window.refresh()`, which bypasses `AnyView::cached` for every terminal.
    view_id: EntityId,
    focus_handle: FocusHandle,
    ime_window: Weak<()>,
    palette: TerminalPalette,
    font_family: SharedString,
    font_size: Pixels,
    mouse_mode: TerminalMouseMode,
}

impl TerminalElement {
    // Render construction already carries the view, terminal, focus, and style;
    // the profiler UUID is diagnostic identity, not another rendering concept.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        instance_id: Uuid,
        session: Arc<TerminalSession>,
        view_id: EntityId,
        focus_handle: FocusHandle,
        ime_window: Weak<()>,
        palette: TerminalPalette,
        font_family: SharedString,
        font_size: Pixels,
        mouse_mode: TerminalMouseMode,
    ) -> Self {
        Self {
            instance_id,
            session,
            view_id,
            focus_handle,
            ime_window,
            palette,
            font_family,
            font_size,
            mouse_mode,
        }
    }
}

/// Font metrics computed during layout and reused while painting.
pub struct TermLayout {
    cell_width: Pixels,
    line_height: Pixels,
    font_size: Pixels,
    font: Font,
    font_bold: Font,
    font_italic: Font,
    font_bold_italic: Font,
}

impl TermLayout {
    /// Draw smaller if a grid this large, which a viewer elsewhere chose, needs it.
    fn shrink_to_fit(&mut self, (cols, rows): (u16, u16), area: Size<Pixels>, window: &Window) {
        // A cell's size is rounded, so one step can fall just short.
        for _ in 0..4 {
            let room = grid_in(area, self.cell_width, self.line_height);
            if room.0 >= cols && room.1 >= rows {
                return;
            }
            let across = f32::from(room.0) / f32::from(cols);
            let down = f32::from(room.1) / f32::from(rows);
            self.font_size = (self.font_size * across.min(down)).max(px(1.0));
            (self.cell_width, self.line_height) = cell_size(window, &self.font, self.font_size);
        }
    }
}

/// Preferred monospace families on Linux/Unix, in priority order.
pub const LINUX_MONO_FONTS: &[&str] = &[
    "Source Code Pro",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
];

/// Pick the first installed Linux monospace family, falling back to
/// `"DejaVu Sans Mono"` when none of the probes report installed (e.g. a
/// headless test stub).
pub fn select_linux_mono_font(is_installed: impl Fn(&str) -> bool) -> &'static str {
    LINUX_MONO_FONTS
        .iter()
        .copied()
        .find(|family| is_installed(family))
        .unwrap_or("DejaVu Sans Mono")
}

/// Resolve the platform's default monospace family (cached once per process on
/// Linux/Unix). Uses the same missing-family probe sentinel as gpui-component
/// so it hits GPUI's font cache without emitting extra startup warnings.
fn resolve_default_mono_font(resolve: impl Fn(&Font) -> gpui::FontId) -> SharedString {
    #[cfg(target_os = "macos")]
    {
        let _ = resolve;
        "Menlo".into()
    }
    #[cfg(target_os = "windows")]
    {
        let _ = resolve;
        "Consolas".into()
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        use std::sync::OnceLock;
        const MISSING: &str = "gpui-kit-font-that-is-not-installed";
        static RESOLVED: OnceLock<SharedString> = OnceLock::new();
        RESOLVED
            .get_or_init(|| {
                let missing = resolve(&gpui::font(MISSING));
                let chosen =
                    select_linux_mono_font(|family| resolve(&gpui::font(family)) != missing);
                SharedString::from(chosen)
            })
            .clone()
    }
}

/// The platform's default monospace family: `"Source Code Pro"` first on Linux
/// when installed (falling back to `"DejaVu Sans Mono"`, `"Liberation Mono"`,
/// `"Noto Sans Mono"`), `"Menlo"` on macOS, `"Consolas"` on Windows.
pub fn default_mono_font(cx: &App) -> SharedString {
    let text_system = cx.text_system();
    resolve_default_mono_font(|font| text_system.resolve_font(font))
}

/// The regular face a terminal grid is measured and drawn in: `family`, or the
/// platform's monospace default when it's empty.
pub(crate) fn terminal_font(family: &SharedString, window: &Window) -> Font {
    // Use a concrete, installed monospace face. The generic "monospace"
    // family does not resolve in gpui's font database and silently falls
    // back to a proportional font, which breaks fixed-width cell layout
    // (glyphs get force-spread to a wrong advance width).
    let family: SharedString = if family.is_empty() {
        let text_system = window.text_system();
        resolve_default_mono_font(|font| text_system.resolve_font(font))
    } else {
        family.clone()
    };
    Font {
        family,
        features: FontFeatures::disable_ligatures(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Source Code Pro".into(),
            "DejaVu Sans Mono".into(),
            "Liberation Mono".into(),
            "Noto Sans Mono".into(),
            "Menlo".into(),
            "Consolas".into(),
        ])),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// One grid cell of `font` at `font_size`: the advance of `m` across, 1.3 ×
/// the font size down.
pub(crate) fn cell_size(window: &Window, font: &Font, font_size: Pixels) -> (Pixels, Pixels) {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(font);
    let cell_width = text_system
        .advance(font_id, font_size, 'm')
        .map(|s| s.width)
        .unwrap_or(font_size * 0.6);
    (cell_width, font_size * 1.3)
}

/// The whole cells, `(cols, rows)`, that fit in `size`; at least one each way.
pub(crate) fn grid_in(size: Size<Pixels>, cell_width: Pixels, line_height: Pixels) -> (u16, u16) {
    let fit = |extent: Pixels, cell: Pixels| {
        ((f32::from(extent) - 0.5) / f32::from(cell))
            .floor()
            .max(1.0) as u16
    };
    (fit(size.width, cell_width), fit(size.height, line_height))
}

impl Element for TerminalElement {
    type RequestLayoutState = TermLayout;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let font_size = self.font_size;
        let font = terminal_font(&self.font_family, window);
        let font_bold = Font {
            weight: FontWeight::BOLD,
            ..font.clone()
        };
        let font_italic = Font {
            style: FontStyle::Italic,
            ..font.clone()
        };
        let font_bold_italic = Font {
            weight: FontWeight::BOLD,
            style: FontStyle::Italic,
            ..font.clone()
        };

        let (cell_width, line_height) = cell_size(window, &font, font_size);

        let style = Style {
            size: Size {
                width: relative(1.0).into(),
                height: relative(1.0).into(),
            },
            ..Default::default()
        };
        let layout_id = window.request_layout(style, [], cx);

        (
            layout_id,
            TermLayout {
                cell_width,
                line_height,
                font_size,
                font,
                font_bold,
                font_italic,
                font_bold_italic,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint_t0 = Instant::now();

        let held = self.session.held_size().map(|held| (held.cols, held.rows));
        if let Some(held) = held {
            state.shrink_to_fit(held, bounds.size, window);
        }
        let cell_width = state.cell_width;
        let line_height = state.line_height;
        let font_size = state.font_size;
        let cell_w = f32::from(cell_width);
        let line_h = f32::from(line_height);

        // Size the PTY/grid to the available area.
        let (cols, rows) = held.unwrap_or_else(|| grid_in(bounds.size, cell_width, line_height));
        // Resize the PTY/grid to fit — but NOT while a pane/tab is being dragged.
        // A drag churns the layout through many intermediate sizes; resizing on
        // each one floods the agent with SIGWINCHes, making it redraw (and often
        // garble) its UI repeatedly. Defer until the drag drops and the layout
        // settles — the post-drop repaint applies the final size. Divider/window
        // resizes don't set an active drag, so they stay live. The debounce still
        // coalesces a settling burst into one resize (frames are re-requested
        // while it settles).
        if !cx.has_active_drag() && self.session.resize(cols, rows) {
            // Per-view frame (not window.refresh — that bypasses AnyView::cached for all terminals).
            window.request_animation_frame();
        }

        let origin = bounds.origin;
        let focused = self.focus_handle.is_focused(window);
        let text_focus = focused && self.ime_window.strong_count() != 0;
        if text_focus {
            let ime_cursor_bounds = self.session.with_term(|term| {
                let grid = term.grid();
                let screen_lines = grid.screen_lines() as i32;
                let display_offset = grid.display_offset() as i32;
                let cursor = grid.cursor.point;
                let cursor_visual = cursor.line.0 + display_offset;
                if cursor_visual >= 0 && cursor_visual < screen_lines {
                    let x = px((f32::from(origin.x) + cursor.column.0 as f32 * cell_w).floor());
                    let y = px((f32::from(origin.y) + cursor_visual as f32 * line_h).floor());
                    Bounds::new(point(x, y), size(cell_width, line_height))
                } else {
                    // Scrolled into history: anchor the IME candidate popup at the
                    // bottom-left of the pane rather than returning None.
                    let y = px(
                        (f32::from(origin.y) + (screen_lines.max(1) - 1) as f32 * line_h).floor(),
                    );
                    Bounds::new(point(origin.x, y), size(cell_width, line_height))
                }
            });

            // Route typed text (and IME) to this terminal while it's focused.
            window.handle_input(
                &self.focus_handle,
                TerminalInputHandler {
                    instance_id: self.instance_id,
                    session: self.session.clone(),
                    view_id: self.view_id,
                    focus_handle: self.focus_handle.clone(),
                    ime_window: self.ime_window.clone(),
                    cursor_bounds: ime_cursor_bounds,
                    pane_left: bounds.origin.x,
                    pane_right: bounds.origin.x + bounds.size.width,
                    cell_width,
                },
                cx,
            );
        }

        window.paint_quad(fill(bounds, self.palette.background_hsla()));

        let palette = self.palette.clone();

        // Overlay scrollbar geometry (right edge of the terminal area).
        let bar_x = f32::from(bounds.origin.x) + f32::from(bounds.size.width) - SCROLLBAR_WIDTH;
        let track_h = f32::from(bounds.size.height);

        self.register_input_handlers(bounds, hitbox, state, cols, rows, window);
        let scrollbar_dragging = self.session.scrollbar_grab().is_some();
        let hovered_link = self.session.hovered_link();
        let link_hitbox = hitbox.clone();
        let bg = palette.background_hsla();
        let metrics = PaintMetrics {
            cell_w,
            line_h,
            font_size: f32::from(font_size),
            cols,
            rows,
            bg: hsla_to_arr(bg),
        };
        let content_gen = self.session.content_generation();

        // Grid baseline from the BASE font. gpui centers each ShapedLine on its
        // own ascent/descent, so a run whose shaping pulled in a fallback face
        // (e.g. "❯", box drawing) or a bold variant would drift its whole text
        // off the row baseline. Terminals have exactly one baseline per row;
        // every run is pinned to this one at paint. (shape_line is cached by
        // the text system, so this reference shape is ~free per frame.)
        let base_ref = window.text_system().shape_line(
            "M".into(),
            font_size,
            &[TextRun {
                len: 1,
                font: state.font.clone(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            Some(cell_width),
        );
        let base_half = (base_ref.ascent - base_ref.descent) * 0.5;

        // Draw-list cache: gen+metrics hit → replay. Miss → full walk with
        // shape retention (keep ShapedLines for unchanged runs).
        let mut paint_mode = PaintMode::Full;
        let mut phases = profile::PaintPhases::default();
        let hit = self
            .session
            .with_paint_list_if_valid(content_gen, metrics, |list| {
                paint_draw_list(list, origin, cell_width, line_height, base_half, window, cx);
            });
        if hit {
            paint_mode = PaintMode::Replay;
        } else {
            let damage = self.session.take_pending_damage();
            let prev = self.session.take_paint_list();
            let t0 = Instant::now();
            // Patching keeps undamaged rows verbatim from the previous list, so
            // it is only valid when *every* metric matches — `same_font` ignores
            // `bg`, `rows`, and `cols`. A theme switch mid-stream (bg changes,
            // damage is partial) would otherwise leave undamaged rows painted in
            // the old palette; a resize would keep rows the grid no longer has.
            // Shape retention below stays on `same_font` — glyph layout really
            // does depend only on font geometry.
            let mut list = match (
                damage.prefer_partial_rebuild(rows as usize),
                prev.as_ref().filter(|p| p.metrics == metrics),
            ) {
                (Some(lines), Some(prev_list)) => patch_draw_list(
                    prev_list,
                    &self.session,
                    &palette,
                    content_gen,
                    metrics,
                    lines,
                ),
                _ => build_draw_list(&self.session, &palette, content_gen, metrics),
            };
            phases.build = t0.elapsed();
            phases.runs = list.runs.len() as u64;
            // Reuse shapes only from a list with the same font geometry — a
            // ShapedLine embeds glyph advances, so retaining across a zoom
            // would paint old-size glyphs (and static content would keep them
            // until the text itself changed).
            if let Some(prev) = prev.as_ref().filter(|p| p.metrics.same_font(&metrics)) {
                phases.runs_reused = retain_shaped_runs(&mut list, prev);
            }
            let t1 = Instant::now();
            shape_draw_list(&mut list, cell_width, font_size, state, window);
            phases.shape = t1.elapsed();
            let t2 = Instant::now();
            // Full submit still required under gpui (element paints whole bounds).
            // Damage cuts rebuild cost; priority scheduling cuts how often we get here.
            paint_draw_list(
                &list,
                origin,
                cell_width,
                line_height,
                base_half,
                window,
                cx,
            );
            phases.submit = t2.elapsed();
            self.session.store_paint_list(list);
        }

        // Cursor, IME preedit, scrollbar, and link hover stay live (not in the draw-list gen).
        let ime_preedit = (text_focus && window.is_window_active())
            .then(|| self.session.ime_preedit())
            .flatten();
        self.session.with_term(|term| {
            let grid = term.grid();
            let screen_lines = grid.screen_lines();
            let history = grid.history_size();
            let display_offset = grid.display_offset() as i32;

            if let Some(link) = hovered_link.as_ref() {
                let visual = link.line + display_offset;
                if visual >= 0 && visual < screen_lines as i32 {
                    let x = px((f32::from(origin.x) + link.start as f32 * cell_w).floor());
                    let y =
                        px((f32::from(origin.y) + (visual as f32 + 1.0) * line_h - 2.0).floor());
                    let w = px((cell_w * (link.end - link.start) as f32).ceil());
                    window.paint_quad(fill(
                        Bounds::new(point(x, y), size(w, px(1.5))),
                        hsla(0.58, 0.9, 0.62, 0.95),
                    ));
                }
                window.set_cursor_style(CursorStyle::PointingHand, &link_hitbox);
            }

            // Cursor & IME composition overlay.
            let cursor = term.grid().cursor.point;
            let cursor_visual = cursor.line.0 + display_offset;
            let cursor_on_screen = cursor_visual >= 0 && cursor_visual < screen_lines as i32;
            let cursor_x = px((f32::from(origin.x) + cursor.column.0 as f32 * cell_w).floor());
            let cursor_y = px((f32::from(origin.y) + cursor_visual as f32 * line_h).floor());

            if let Some(preedit) = ime_preedit.as_ref().filter(|p| !p.text.is_empty())
                && cursor_on_screen
            {
                let fg = palette.foreground_hsla();
                let style = TextRun {
                    len: preedit.text.len(),
                    font: state.font.clone(),
                    color: fg,
                    background_color: None,
                    underline: Some(UnderlineStyle {
                        color: Some(fg),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    strikethrough: None,
                };
                let shaped = window.text_system().shape_line(
                    preedit.text.clone().into(),
                    font_size,
                    &[style],
                    None,
                );
                let box_w = shaped.width.max(cell_width);
                let max_x = (bounds.origin.x + bounds.size.width - box_w).max(bounds.origin.x);
                let preedit_x = cursor_x.min(max_x);
                window.paint_quad(fill(
                    Bounds::new(point(preedit_x, cursor_y), size(box_w, line_height)),
                    bg,
                ));
                let run_half = (shaped.ascent - shaped.descent) * 0.5;
                let text_pos = point(preedit_x, cursor_y + (base_half - run_half));
                let _ = shaped.paint(text_pos, line_height, TextAlign::Left, None, window, cx);

                let caret_utf16 = preedit
                    .selected_range
                    .as_ref()
                    .map(|r| r.end)
                    .unwrap_or_else(|| preedit.text.encode_utf16().count());
                let caret_byte = utf16_offset_to_byte_index(&preedit.text, caret_utf16);
                let caret_x = preedit_x + shaped.x_for_index(caret_byte);
                let mut caret_color = palette.cursor_hsla();
                caret_color.a = 0.9;
                window.paint_quad(fill(
                    Bounds::new(
                        point(caret_x, cursor_y),
                        size(px(2.0).min(cell_width), line_height),
                    ),
                    caret_color,
                ));
            } else if term.mode().contains(TermMode::SHOW_CURSOR) && cursor_on_screen {
                // Cursor — only when the app hasn't hidden it (DECTCEM / CSI ?25l).
                let is_wide_cell = cursor.column.0 < grid.columns()
                    && grid[cursor].flags.contains(Flags::WIDE_CHAR);
                if let Some(spec) = cursor_paint_spec(
                    term.cursor_style().shape,
                    focused,
                    is_wide_cell,
                    point(cursor_x, cursor_y),
                    cell_width,
                    line_height,
                ) {
                    let mut color = palette.cursor_hsla();
                    color.a = spec.alpha;
                    if spec.outline {
                        window.paint_quad(quad(
                            spec.bounds,
                            Corners::default(),
                            Hsla::transparent_black(),
                            Edges::all(px(1.0)),
                            color,
                            BorderStyle::default(),
                        ));
                    } else {
                        window.paint_quad(fill(spec.bounds, color));
                    }
                }
            }

            if let Some(g) = scrollbar_geom(track_h, history, display_offset as usize, screen_lines)
            {
                let x = px(bar_x);
                let mut track_c = palette.foreground_hsla();
                track_c.a = 0.05;
                window.paint_quad(fill(
                    Bounds::new(
                        point(x, origin.y),
                        size(px(SCROLLBAR_WIDTH), bounds.size.height),
                    ),
                    track_c,
                ));
                let mut thumb_c = palette.foreground_hsla();
                thumb_c.a = if scrollbar_dragging { 0.5 } else { 0.3 };
                window.paint_quad(fill(
                    Bounds::new(
                        point(x + px(2.0), px(f32::from(origin.y) + g.thumb_top)),
                        size(px(SCROLLBAR_WIDTH - 4.0), px(g.thumb_height)),
                    ),
                    thumb_c,
                ));
            }
        });
        profile::paint_with_phases(
            self.instance_id,
            paint_t0.elapsed(),
            focused,
            paint_mode,
            phases,
        );
    }
}

/// Steal `shaped` layouts from the previous draw list for runs with identical
/// text + style. Returns how many runs reused a prior shape (shape_line skipped
/// for those).
///
/// Keyed by *content*, not grid position: a `ShapedLine` is position-independent
/// (the paint position is supplied at paint time), so when streaming output
/// scrolls every line up a row, the shifted lines still reuse last frame's
/// shaping. Position-keyed retention got ~0% reuse in exactly that case — the
/// hottest one. Duplicate texts (borders, blank runs) share one entry; the
/// clone is cheap (the glyph layout is refcounted).
fn retain_shaped_runs(list: &mut PaintDrawList, prev: &PaintDrawList) -> u64 {
    #[derive(PartialEq, Eq, Hash)]
    struct ShapeKey<'a> {
        text: &'a str,
        /// bold | italic | underline | wavy | strike | wide, one bit each.
        style: u8,
        /// Hsla as raw bits (f32 isn't Hash; palette colors are exact-stable).
        color: [u32; 4],
    }
    fn key(run: &CachedRun) -> ShapeKey<'_> {
        ShapeKey {
            text: &run.text,
            style: run.bold as u8
                | (run.italic as u8) << 1
                | (run.underline as u8) << 2
                | (run.wavy as u8) << 3
                | (run.strike as u8) << 4
                | (run.wide as u8) << 5,
            color: run.color.map(f32::to_bits),
        }
    }
    let mut shaped: HashMap<ShapeKey<'_>, &gpui::ShapedLine> =
        HashMap::with_capacity(prev.runs.len());
    for old in &prev.runs {
        if let Some(s) = old.shaped.as_ref() {
            shaped.entry(key(old)).or_insert(s);
        }
    }
    let mut reused = 0u64;
    for run in &mut list.runs {
        let hit = shaped.get(&key(run)).map(|s| (*s).clone());
        if let Some(s) = hit {
            run.shaped = Some(s);
            reused += 1;
        }
    }
    reused
}

fn hsla_to_arr(c: Hsla) -> [f32; 4] {
    [c.h, c.s, c.l, c.a]
}

fn arr_to_hsla(c: [f32; 4]) -> Hsla {
    hsla(c[0], c[1], c[2], c[3])
}

fn cached_rect_from_bg(r: &BgRect) -> CachedRect {
    CachedRect {
        line: r.line,
        start_col: r.start_col,
        num_cells: r.num_cells,
        color: hsla_to_arr(r.color),
    }
}

fn paint_cached_rect(
    r: &CachedRect,
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    window: &mut Window,
) {
    let pos = point(
        px((f32::from(origin.x) + r.start_col as f32 * f32::from(cell_width)).floor()),
        origin.y + line_height * r.line as f32,
    );
    let sz = size(
        px((f32::from(cell_width) * r.num_cells as f32).ceil()),
        line_height,
    );
    window.paint_quad(fill(Bounds::new(pos, sz), arr_to_hsla(r.color)));
}

fn paint_draw_list(
    list: &PaintDrawList,
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    base_half: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    for rect in &list.bg_rects {
        paint_cached_rect(rect, origin, cell_width, line_height, window);
    }
    for rect in &list.sel_rects {
        paint_cached_rect(rect, origin, cell_width, line_height, window);
    }
    for rect in &list.search_rects {
        paint_cached_rect(rect, origin, cell_width, line_height, window);
    }
    for run in &list.runs {
        let Some(shaped) = run.shaped.as_ref() else {
            continue;
        };
        // gpui places this run's baseline at y + line_height/2 + (asc-desc)/2
        // using the RUN's own metrics; shift y so every run lands on the base
        // font's baseline instead (one baseline per row, like every terminal).
        let run_half = (shaped.ascent - shaped.descent) * 0.5;
        let pos = Point::new(
            origin.x + run.start_col as f32 * cell_width,
            origin.y + run.start_line as f32 * line_height + (base_half - run_half),
        );
        let _ = shaped.paint(pos, line_height, TextAlign::Left, None, window, cx);
    }
}

/// Shape every run once after a full grid walk. Stored for replay paints.
fn shape_draw_list(
    list: &mut PaintDrawList,
    cell_width: Pixels,
    font_size: Pixels,
    state: &TermLayout,
    window: &mut Window,
) {
    let text_system = window.text_system();
    for run in &mut list.runs {
        if run.shaped.is_some() {
            continue;
        }
        let color = arr_to_hsla(run.color);
        let font = match (run.bold, run.italic) {
            (true, true) => state.font_bold_italic.clone(),
            (true, false) => state.font_bold.clone(),
            (false, true) => state.font_italic.clone(),
            (false, false) => state.font.clone(),
        };
        let underline = if run.underline {
            Some(UnderlineStyle {
                color: Some(color),
                thickness: px(1.0),
                wavy: run.wavy,
            })
        } else {
            None
        };
        let strikethrough = if run.strike {
            Some(StrikethroughStyle {
                color: Some(color),
                thickness: px(1.0),
            })
        } else {
            None
        };
        let style = TextRun {
            len: run.text.len(),
            font,
            color,
            background_color: None,
            underline,
            strikethrough,
        };
        run.shaped = Some(text_system.shape_line(
            run.text.clone().into(),
            font_size,
            &[style],
            (!run.wide).then_some(cell_width),
        ));
    }
}

/// Rebuild only `visual_lines` into a clone of `prev`, dropping old runs/rects
/// on those lines. Used when alacritty reports partial damage.
fn patch_draw_list(
    prev: &PaintDrawList,
    session: &TerminalSession,
    palette: &TerminalPalette,
    content_gen: u64,
    metrics: PaintMetrics,
    visual_lines: &[i32],
) -> PaintDrawList {
    let mut list = prev.clone();
    list.content_gen = content_gen;
    list.metrics = metrics;
    let damaged: std::collections::HashSet<i32> = visual_lines.iter().copied().collect();
    list.runs.retain(|r| !damaged.contains(&r.start_line));
    list.bg_rects.retain(|r| !damaged.contains(&r.line));
    list.sel_rects.retain(|r| !damaged.contains(&r.line));
    list.search_rects.retain(|r| !damaged.contains(&r.line));

    let patch = build_draw_list_rows(session, palette, content_gen, metrics, visual_lines);
    list.runs.extend(patch.runs);
    list.bg_rects.extend(patch.bg_rects);
    list.sel_rects.extend(patch.sel_rects);
    list.search_rects.extend(patch.search_rects);
    // Stable paint order: top-to-bottom, left-to-right.
    list.runs.sort_by_key(|a| (a.start_line, a.start_col));
    list.bg_rects.sort_by_key(|a| (a.line, a.start_col));
    list.sel_rects.sort_by_key(|a| (a.line, a.start_col));
    list.search_rects.sort_by_key(|a| (a.line, a.start_col));
    list
}

fn build_draw_list(
    session: &TerminalSession,
    palette: &TerminalPalette,
    content_gen: u64,
    metrics: PaintMetrics,
) -> PaintDrawList {
    let rows: Vec<i32> = (0..metrics.rows as i32).collect();
    build_draw_list_rows(session, palette, content_gen, metrics, &rows)
}

fn build_draw_list_rows(
    session: &TerminalSession,
    palette: &TerminalPalette,
    content_gen: u64,
    metrics: PaintMetrics,
    visual_rows: &[i32],
) -> PaintDrawList {
    let search_needle = session.search_needle();
    session.with_term(|term| {
        let grid = term.grid();
        let screen_lines = grid.screen_lines() as i32;
        let columns = grid.columns();
        let display_offset = grid.display_offset() as i32;
        let sel_range = term.selection.as_ref().and_then(|s| s.to_range(term));
        let sel_color = palette.selection_hsla();
        let search_color = hsla(0.13, 0.9, 0.5, 0.42);

        let mut runs: Vec<BatchedRun> = Vec::new();
        let mut rects: Vec<BgRect> = Vec::new();
        let mut sel_rects: Vec<BgRect> = Vec::new();
        let mut search_rects: Vec<BgRect> = Vec::new();
        let mut cur_run: Option<BatchedRun> = None;
        let mut cur_rect: Option<BgRect> = None;
        let mut cur_sel: Option<BgRect> = None;
        let mut cur_search: Option<BgRect> = None;

        for &visual_line in visual_rows {
            if visual_line < 0 || visual_line >= screen_lines {
                continue;
            }
            let row = visual_line as usize;
            let visual_line = row as i32;
            let buffer_line = visual_line - display_offset;

            if let Some(run) = cur_run.take() {
                runs.push(run);
            }
            if let Some(rect) = cur_rect.take() {
                rects.push(rect);
            }
            if let Some(sel) = cur_sel.take() {
                sel_rects.push(sel);
            }
            if let Some(s) = cur_search.take() {
                search_rects.push(s);
            }

            let row_matched: Vec<bool> = if search_needle.is_empty() {
                Vec::new()
            } else {
                let chars: Vec<char> = (0..columns)
                    .map(|c| {
                        grid[GridPoint {
                            line: Line(buffer_line),
                            column: Column(c),
                        }]
                        .c
                    })
                    .collect();
                let mut m = vec![false; columns];
                for (s, len) in crate::search::match_ranges(&chars, &search_needle) {
                    for cell in m.iter_mut().take((s + len).min(columns)).skip(s) {
                        *cell = true;
                    }
                }
                m
            };

            for col in 0..columns {
                let cell = &grid[GridPoint {
                    line: Line(buffer_line),
                    column: Column(col),
                }];
                let col_i = col as i32;

                let mut fg = cell.fg;
                let mut bg = cell.bg;
                if cell.flags.contains(Flags::BOLD) {
                    fg = brighten(fg);
                }
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }

                if !palette.is_default_bg(&bg) {
                    let color = palette.color(&bg);
                    let extend = cur_rect.as_ref().is_some_and(|r| {
                        r.line == visual_line
                            && r.start_col + r.num_cells as i32 == col_i
                            && r.color == color
                    });
                    if extend {
                        cur_rect.as_mut().unwrap().num_cells += 1;
                    } else {
                        if let Some(prev) = cur_rect.take() {
                            rects.push(prev);
                        }
                        cur_rect = Some(BgRect {
                            line: visual_line,
                            start_col: col_i,
                            num_cells: 1,
                            color,
                        });
                    }
                } else if let Some(prev) = cur_rect.take() {
                    rects.push(prev);
                }

                let selected = sel_range.as_ref().is_some_and(|r| {
                    r.contains(GridPoint {
                        line: Line(buffer_line),
                        column: Column(col),
                    })
                });
                if selected {
                    let extend = cur_sel.as_ref().is_some_and(|s| {
                        s.line == visual_line && s.start_col + s.num_cells as i32 == col_i
                    });
                    if extend {
                        cur_sel.as_mut().unwrap().num_cells += 1;
                    } else {
                        if let Some(prev) = cur_sel.take() {
                            sel_rects.push(prev);
                        }
                        cur_sel = Some(BgRect {
                            line: visual_line,
                            start_col: col_i,
                            num_cells: 1,
                            color: sel_color,
                        });
                    }
                } else if let Some(prev) = cur_sel.take() {
                    sel_rects.push(prev);
                }

                if row_matched.get(col).copied().unwrap_or(false) {
                    let extend = cur_search.as_ref().is_some_and(|s| {
                        s.line == visual_line && s.start_col + s.num_cells as i32 == col_i
                    });
                    if extend {
                        cur_search.as_mut().unwrap().num_cells += 1;
                    } else {
                        if let Some(prev) = cur_search.take() {
                            search_rects.push(prev);
                        }
                        cur_search = Some(BgRect {
                            line: visual_line,
                            start_col: col_i,
                            num_cells: 1,
                            color: search_color,
                        });
                    }
                } else if let Some(prev) = cur_search.take() {
                    search_rects.push(prev);
                }

                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let zerowidth = cell.zerowidth().unwrap_or(&[]);
                if cell.c == ' '
                    && zerowidth.is_empty()
                    && !cell
                        .flags
                        .intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
                {
                    continue;
                }

                let mut fg_color = palette.color(&fg);
                if cell.flags.contains(Flags::DIM) && !cell.flags.contains(Flags::BOLD) {
                    fg_color.l = (fg_color.l * 0.66).clamp(0.0, 1.0);
                }

                let style = RunStyle {
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    color: fg_color,
                    underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                    wavy: cell.flags.contains(Flags::UNDERCURL),
                    strike: cell.flags.contains(Flags::STRIKEOUT),
                };

                // Double-width glyphs (CJK, wide emoji, Nerd Font wide icons)
                // stay in their own run shaped without a 1-cell `force_width`
                // override so multi-glyph clusters never get split across cells
                // or collide with adjacent narrow glyphs.
                if cell.flags.contains(Flags::WIDE_CHAR) {
                    if let Some(prev) = cur_run.take() {
                        runs.push(prev);
                    }
                    runs.push(BatchedRun::new_wide(
                        visual_line,
                        col_i,
                        cell.c,
                        zerowidth,
                        style,
                    ));
                    continue;
                }

                let append = cur_run
                    .as_ref()
                    .is_some_and(|r| r.can_append(style, visual_line, col_i));
                if append {
                    cur_run.as_mut().unwrap().append(cell.c, zerowidth);
                } else {
                    if let Some(prev) = cur_run.take() {
                        runs.push(prev);
                    }
                    cur_run = Some(BatchedRun::new(
                        visual_line,
                        col_i,
                        cell.c,
                        zerowidth,
                        style,
                    ));
                }
            }
        }
        if let Some(run) = cur_run.take() {
            runs.push(run);
        }
        if let Some(rect) = cur_rect.take() {
            rects.push(rect);
        }
        if let Some(sel) = cur_sel.take() {
            sel_rects.push(sel);
        }
        if let Some(s) = cur_search.take() {
            search_rects.push(s);
        }

        let cached_runs: Vec<CachedRun> = runs
            .into_iter()
            .map(|r| CachedRun {
                start_line: r.start_line,
                start_col: r.start_col,
                text: r.text,
                bold: r.style.bold,
                italic: r.style.italic,
                color: hsla_to_arr(r.style.color),
                underline: r.style.underline,
                wavy: r.style.wavy,
                strike: r.style.strike,
                wide: r.wide,
                shaped: None,
            })
            .collect();

        PaintDrawList {
            content_gen,
            metrics,
            runs: cached_runs,
            bg_rects: rects.iter().map(cached_rect_from_bg).collect(),
            sel_rects: sel_rects.iter().map(cached_rect_from_bg).collect(),
            search_rects: search_rects.iter().map(cached_rect_from_bg).collect(),
        }
    })
}

/// Width of the overlay scrollbar in pixels.
const SCROLLBAR_WIDTH: f32 = 12.0;
/// Minimum thumb height so it stays grabbable even with deep scrollback.
const SCROLLBAR_MIN_THUMB: f32 = 24.0;

/// Thumb position + size for the current scroll state, or `None` when there's
/// no scrollback history to represent.
struct ScrollbarGeom {
    thumb_top: f32,
    thumb_height: f32,
}

fn scrollbar_geom(
    track_h: f32,
    history: usize,
    offset: usize,
    screen_lines: usize,
) -> Option<ScrollbarGeom> {
    if history == 0 || track_h <= 0.0 {
        return None;
    }
    let total = (history + screen_lines) as f32;
    let thumb_height =
        (track_h * screen_lines as f32 / total).clamp(SCROLLBAR_MIN_THUMB.min(track_h), track_h);
    // Fraction from the top: 0 when fully scrolled up, 1 at the live bottom.
    let frac = (history - offset) as f32 / history as f32;
    let thumb_top = (track_h - thumb_height) * frac;
    Some(ScrollbarGeom {
        thumb_top,
        thumb_height,
    })
}

/// Scroll so the thumb's top edge lands at `cursor_y - grab` within the track.
fn apply_scrollbar_drag(session: &TerminalSession, track_h: f32, cursor_y: f32, grab: f32) {
    let (history, _offset, screen_lines) = session.grid_metrics();
    let Some(g) = scrollbar_geom(track_h, history, 0, screen_lines) else {
        return;
    };
    let denom = (track_h - g.thumb_height).max(1.0);
    let thumb_top = (cursor_y - grab).clamp(0.0, denom);
    let frac = thumb_top / denom; // 0 top .. 1 bottom
    let offset = ((1.0 - frac) * history as f32).round() as usize;
    session.set_display_offset(offset.min(history));
}

/// Which link kinds [`link_at`] recognizes. Issue numbers (`#12`, `owner/repo#12`)
/// are only offered on the explicit `Ctrl`/`Cmd` hover and click paths so plain
/// middle-click and right-click keep their existing terminal behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkScope {
    Standard,
    WithIssues,
}

/// Outcome of link hit-testing at a terminal pixel position.
enum LinkHit {
    Found(crate::session::HoveredLink),
    /// A candidate remote file path whose background existence probe hasn't
    /// completed yet. Hover waits for the probe; a fast Ctrl/Cmd+click runs the
    /// probe and opens the link only if the file exists.
    PendingRemote {
        path: String,
        url: String,
    },
    None,
}

enum CheckedUri {
    Ready(String),
    PendingRemote { path: String, url: String },
    None,
}

/// The clickable link under a pixel position (relative to the terminal origin):
/// an OSC 8 hyperlink on the cell (highest priority), an `http(s)` or `file://`
/// URL in the line text, a file path that resolves to an existing file (against
/// the local spawn cwd, or against the SSH host's remote cwd via background
/// probe), and (when `scope` is [`LinkScope::WithIssues`]) an issue number in
/// the repository of a local spawn cwd.
#[allow(clippy::too_many_arguments)]
pub(crate) fn link_at(
    session: &TerminalSession,
    local: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: u16,
    rows: u16,
    scope: LinkScope,
    executor: &gpui::BackgroundExecutor,
) -> Option<crate::session::HoveredLink> {
    match link_at_inner(
        session,
        local,
        cell_width,
        line_height,
        cols,
        rows,
        scope,
        executor,
    ) {
        LinkHit::Found(link) => Some(link),
        LinkHit::PendingRemote { .. } | LinkHit::None => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn link_at_inner(
    session: &TerminalSession,
    local: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: u16,
    rows: u16,
    scope: LinkScope,
    executor: &gpui::BackgroundExecutor,
) -> LinkHit {
    session.with_term(|term| {
        let grid = term.grid();
        let off = grid.display_offset() as i32;
        // Clamp against the LIVE grid. `cols`/`rows` may be a stale cached
        // `PointerHit` — Ctrl pressed without a mouse move after the pane resized
        // — and `grid[point]` below is a raw `Vec` index that panics if the
        // cached width exceeds the current grid.
        let cols = cols.min(grid.columns() as u16);
        let rows = rows.min(grid.screen_lines() as u16);
        let (point, _side) = grid_point(local, cell_width, line_height, cols, rows, off);
        link_in_cell(session, term, point, scope, executor)
    })
}

/// A link in a row of a terminal, for a viewer that draws the terminal itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowLink {
    /// Its columns are `[start, end)`.
    pub start: usize,
    pub end: usize,
    /// An `http(s)://` address or a `file://` one, as [`crate::OpenLink`] has it.
    pub url: String,
}

/// The links in row `line`, counted from the top of the screen, so that history has
/// negative numbers. None if the row doesn't read `text` any more. A file on an SSH host
/// is only among them once the host has said that it is there, which it is asked now.
pub fn links_in_row(
    session: &TerminalSession,
    line: i32,
    text: &str,
    executor: &gpui::BackgroundExecutor,
) -> Vec<RowLink> {
    session.with_term(|term| {
        let grid = term.grid();
        let line = Line(line);
        if line < grid.topmost_line() || line > grid.bottommost_line() {
            return Vec::new();
        }
        let cells = &grid[line];
        let columns = grid.columns();
        let mut reads = String::new();
        for cell in (0..columns).map(|column| &cells[Column(column)]) {
            // The second half of a wide character.
            if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                reads.push(cell.c);
                reads.extend(cell.zerowidth().into_iter().flatten());
            }
        }
        if reads.trim_end() != text.trim_end() {
            return Vec::new();
        }
        let mut links = Vec::new();
        let mut column = 0;
        let mut in_word = false;
        while column < columns {
            // Trying the start of each word is enough: whatever is a link starts there.
            let c = cells[Column(column)].c;
            let word = c.is_alphanumeric() || matches!(c, '.' | '/' | '~' | '_' | '#' | '@' | '-');
            let starts = word && !in_word;
            in_word = word;
            let tried = starts.then(|| {
                let point = GridPoint::new(line, Column(column));
                link_in_cell(session, term, point, LinkScope::WithIssues, executor)
            });
            match tried {
                Some(LinkHit::Found(link)) if link.end > column => {
                    column = link.end;
                    in_word = false;
                    links.push(RowLink {
                        start: link.start,
                        end: link.end,
                        url: link.url,
                    });
                }
                _ => column += 1,
            }
        }
        links
    })
}

/// Whether the terminal itself wrapped `line`, so that the next row is the rest of it.
fn wraps(grid: &Grid<Cell>, line: Line) -> bool {
    grid[line][grid.last_column()]
        .flags
        .contains(Flags::WRAPLINE)
}

/// The characters of row `line`, without a frame around them.
fn framed_text(grid: &Grid<Cell>, line: Line) -> Vec<char> {
    let mut chars: Vec<char> = (0..grid.columns())
        .map(|column| grid[line][Column(column)].c)
        .collect();
    crate::links::strip_box_margins(&mut chars);
    chars
}

/// What a link reads as that has the columns `spans` of the rows from `first` on.
///
/// An agent that wraps its text itself leaves out the space between two words there, so it's put
/// back, unless a path or address was cut.
fn link_text(grid: &Grid<Cell>, first: Line, spans: &[(usize, usize)]) -> String {
    let mut text = String::new();
    for (row, &(start, end)) in spans.iter().enumerate() {
        let line = first + row;
        let mut part = String::new();
        for cell in (start..end).map(|column| &grid[line][Column(column)]) {
            if !cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                part.push(cell.c);
                part.extend(cell.zerowidth().into_iter().flatten());
            }
        }
        if row == 0 || wraps(grid, line - 1) {
            text.push_str(&part);
            continue;
        }
        text.truncate(text.trim_end().len());
        if !crate::links::hard_wraps_to_next(&framed_text(grid, line - 1), start) {
            text.push(' ');
        }
        text.push_str(part.trim_start());
    }
    text.trim().to_string()
}

/// The text of the OSC 8 link at columns `start..end` of `line`, with the rows above and below
/// that it goes on in: those with the same address where one row ends and the next begins.
fn hyperlink_text(grid: &Grid<Cell>, line: Line, start: usize, end: usize) -> String {
    const MAX_ROWS: i32 = 8;
    let columns = grid.columns();
    let uri = |line: Line, column: usize| grid[line][Column(column)].hyperlink();
    let address = uri(line, start);
    let same = |line: Line, column: usize| match (&address, uri(line, column)) {
        (Some(here), Some(there)) => here.uri() == there.uri(),
        _ => false,
    };
    // Where the text of `upper` ends and that of the row below it starts.
    let seam = |upper: Line| {
        if wraps(grid, upper) {
            return Some((columns, 0));
        }
        let (above, below) = (framed_text(grid, upper), framed_text(grid, upper + 1));
        let end = above.iter().rposition(|c| !c.is_whitespace())? + 1;
        Some((end, below.iter().position(|c| !c.is_whitespace())?))
    };
    let mut first = line;
    let mut spans = std::collections::VecDeque::from([(start, end)]);
    while first > grid.topmost_line()
        && line.0 - first.0 < MAX_ROWS
        && let Some((above_end, below_start)) = seam(first - 1)
        && spans[0].0 <= below_start
        && same(first - 1, above_end - 1)
    {
        first -= 1;
        let start = (0..above_end).rfind(|&column| !same(first, column));
        spans.push_front((start.map_or(0, |column| column + 1), above_end));
    }
    let mut last = line;
    let mut last_end = end;
    while last < grid.bottommost_line()
        && last.0 - line.0 < MAX_ROWS
        && let Some((above_end, below_start)) = seam(last)
        && last_end >= above_end
        && same(last + 1, below_start)
    {
        last += 1;
        last_end = (below_start..columns)
            .find(|&column| !same(last, column))
            .unwrap_or(columns);
        spans.push_back((below_start, last_end));
    }
    link_text(grid, first, spans.make_contiguous())
}

/// [`link_at`] for one cell.
fn link_in_cell(
    session: &TerminalSession,
    term: &Term<MuxelListener>,
    point: GridPoint,
    scope: LinkScope,
    executor: &gpui::BackgroundExecutor,
) -> LinkHit {
    use crate::session::HoveredLink;
    let grid = term.grid();
    let columns = grid.columns();
    {
        // OSC 8 hyperlink: underline the contiguous run of cells carrying the
        // same URI (the hyperlink id/uri, not the visible text, is the link).
        // Agents sometimes put a bare relative path in the URI; resolve those
        // the same way as plain path text so the open target is a real file://.
        let mut osc_link = None;
        if let Some(link) = grid[point].hyperlink() {
            let raw_uri = link.uri().to_string();
            let same = |c: usize| {
                grid[GridPoint::new(point.line, Column(c))]
                    .hyperlink()
                    .is_some_and(|h| h.uri() == raw_uri)
            };
            let mut start = point.column.0;
            while start > 0 && same(start - 1) {
                start -= 1;
            }
            let mut end = point.column.0 + 1;
            while end < columns && same(end) {
                end += 1;
            }
            if let CheckedUri::Ready(url) =
                checked_link_uri(&raw_uri, session, scope, true, executor)
            {
                let text = hyperlink_text(grid, point.line, start, end);
                osc_link = Some(HoveredLink {
                    line: point.line.0,
                    start,
                    end,
                    url,
                    text,
                });
            }
            // Grok can emit OSC 8 metadata truncated at its own hard wrap while
            // printing the complete Markdown target across adjacent rows. Defer
            // the OSC candidate until visible-text parsing has had a chance to
            // reconstruct the full target.
        }

        // Reconstruct the logical line around the pointer. Alacritty marks a soft
        // wrap on the final cell; a hard newline has no WRAPLINE flag. Parsing one
        // display row at a time makes a URL/path that crosses the right edge vanish.
        let last_column = Column(columns - 1);
        let first_text_column = |line: Line| {
            (0..columns)
                .find(|&column| !grid[GridPoint::new(line, Column(column))].c.is_whitespace())
                .unwrap_or(columns)
        };
        let last_text_column = |line: Line| {
            (0..columns)
                .rfind(|&column| !grid[GridPoint::new(line, Column(column))].c.is_whitespace())
                .map(|column| column + 1)
                .unwrap_or(0)
        };
        let continues_into = |line: Line| {
            if line >= grid.bottommost_line() {
                return false;
            }
            if grid[GridPoint::new(line, last_column)]
                .flags
                .contains(Flags::WRAPLINE)
            {
                return true;
            }
            // Two panes side by side in tmux have a line between them. The next row starts with
            // the other one's text then.
            let drawn = |line: Line, column: usize| {
                crate::links::is_drawn_line(grid[GridPoint::new(line, Column(column))].c)
            };
            if (0..columns).any(|column| drawn(line, column) && drawn(line + 1, column)) {
                return false;
            }
            // Claude and other TUIs wrap inside a narrower content box, leaving a
            // right margin and a small hanging indent. These are real grid rows,
            // not WRAPLINE rows. Candidate parsing and file existence remain the
            // guards against joining unrelated text.
            let next_text = first_text_column(line + 1);
            let end = last_text_column(line);
            if end == 0 || next_text >= columns {
                return false;
            }
            // Some TUIs hard-wrap a rendered Markdown target inside their own
            // content column. The grid has a real newline, but both fragments
            // remain hyperlink-decorated. That is a stronger continuation
            // signal than proximity to the terminal's right edge.
            if grid[GridPoint::new(line, Column(end - 1))]
                .hyperlink()
                .is_some()
                && grid[GridPoint::new(line + 1, Column(next_text))]
                    .hyperlink()
                    .is_some()
            {
                return true;
            }
            let chars: Vec<char> = (0..end)
                .map(|column| grid[GridPoint::new(line, Column(column))].c)
                .chain(std::iter::repeat_n(' ', columns - end))
                .collect();
            crate::links::hard_wraps_to_next(&chars, next_text)
        };
        let mut first_line = point.line;
        while first_line > grid.topmost_line()
            && continues_into(first_line - 1)
            && point.line.0 - first_line.0 < 8
        {
            first_line -= 1;
        }
        let mut last_line = point.line;
        while continues_into(last_line) && last_line.0 - point.line.0 < 8 {
            last_line += 1;
        }
        let rows: Vec<(Vec<char>, bool)> = (first_line.0..=last_line.0)
            .map(|line_number| {
                let line = Line(line_number);
                let chars = (0..columns)
                    .map(|column| grid[GridPoint::new(line, Column(column))].c)
                    .collect();
                let soft_wrap = grid[GridPoint::new(line, last_column)]
                    .flags
                    .contains(Flags::WRAPLINE);
                (chars, soft_wrap)
            })
            .collect();
        let clicked_row = (point.line.0 - first_line.0) as usize;
        let stitched = crate::links::stitch_rows(&rows, clicked_row, point.column.0);
        if !stitched.clicked_in_content {
            return osc_link.map_or(LinkHit::None, LinkHit::Found);
        }
        let label = |start: usize, end: usize| {
            let (row, spans) = stitched.columns(start, end);
            link_text(grid, first_line + row, &spans)
        };
        let chars = &stitched.chars;
        let logical_column = stitched.clicked_col;
        let row_base = stitched.row_base;
        let row_start = stitched.row_start;
        let row_len = stitched.row_len;
        let hovered = |start: usize, end: usize, url: String| HoveredLink {
            line: point.line.0,
            start: start.max(row_base) - row_base + row_start,
            end: end.min(row_base + row_len) - row_base + row_start,
            url,
            text: chars[start..end].iter().collect(),
        };
        // OSC 8 is authoritative unless visible reconstruction strictly extends
        // its URI. Grok can truncate OSC metadata at a hard wrap; ordinary TUIs
        // more often truncate only the painted label, where OSC must win.
        let prefer_candidate = |candidate: HoveredLink| {
            osc_link.as_ref().map_or(candidate.clone(), |osc| {
                if candidate.url.len() > osc.url.len() && candidate.url.starts_with(&osc.url) {
                    candidate
                } else {
                    osc.clone()
                }
            })
        };
        let mut pending_remote: Option<(String, String)> = None;

        if let Some((start, end, target)) = crate::links::markdown_link_at(chars, logical_column) {
            match checked_link_uri(&target, session, scope, false, executor) {
                CheckedUri::Ready(url) => {
                    return LinkHit::Found(prefer_candidate(HoveredLink {
                        text: label(start, end),
                        ..hovered(start, end, url)
                    }));
                }
                CheckedUri::PendingRemote { path, url } => {
                    pending_remote.get_or_insert((path, url));
                }
                CheckedUri::None => {}
            }
        }
        let mut end_of_label = None;
        if let Some((start, end, target)) =
            crate::links::rendered_markdown_link_at(chars, logical_column)
            && let CheckedUri::Ready(url) =
                checked_link_uri(&target, session, scope, false, executor)
        {
            let link = prefer_candidate(hovered(start, end, url));
            if chars[end - 1] != ']' {
                return LinkHit::Found(link);
            }
            // `guide](https://…)`: the label may have started in a row above, which the
            // paragraph below has too.
            end_of_label = Some(link);
        }

        // Literal Markdown can span real TUI rows whose wrap metadata is not
        // recoverable from terminal margins. Scan the surrounding nonblank
        // paragraph as one bounded token so every destination row carries the
        // complete target.
        let content_chars = |line: Line| framed_text(grid, line);
        let content_is_empty = |line: Line| content_chars(line).iter().all(|c| c.is_whitespace());
        let mut paragraph_first = point.line;
        while paragraph_first > grid.topmost_line()
            && point.line.0 - paragraph_first.0 < 8
            && !content_is_empty(paragraph_first - 1)
        {
            paragraph_first -= 1;
        }
        let mut paragraph_last = point.line;
        while paragraph_last < grid.bottommost_line()
            && paragraph_last.0 - point.line.0 < 8
            && !content_is_empty(paragraph_last + 1)
        {
            paragraph_last += 1;
        }
        let paragraph_rows: Vec<(Vec<char>, bool)> = (paragraph_first.0..=paragraph_last.0)
            .map(|line_number| {
                let line = Line(line_number);
                (content_chars(line), false)
            })
            .collect();
        let paragraph_clicked_row = (point.line.0 - paragraph_first.0) as usize;
        let paragraph =
            crate::links::stitch_rows(&paragraph_rows, paragraph_clicked_row, point.column.0);
        if paragraph.clicked_in_content {
            let paragraph_hovered = |start: usize, end: usize, url: String| HoveredLink {
                line: point.line.0,
                start: start.max(paragraph.row_base) - paragraph.row_base + paragraph.row_start,
                end: end.min(paragraph.row_base + paragraph.row_len) - paragraph.row_base
                    + paragraph.row_start,
                url,
                text: paragraph.chars[start..end].iter().collect(),
            };
            if let Some((start, end, target)) =
                crate::links::markdown_link_at(&paragraph.chars, paragraph.clicked_col)
            {
                match checked_link_uri(&target, session, scope, false, executor) {
                    CheckedUri::Ready(url) => {
                        let (row, spans) = paragraph.columns(start, end);
                        return LinkHit::Found(prefer_candidate(HoveredLink {
                            text: link_text(grid, paragraph_first + row, &spans),
                            ..paragraph_hovered(start, end, url)
                        }));
                    }
                    CheckedUri::PendingRemote { path, url } => {
                        pending_remote.get_or_insert((path, url));
                    }
                    CheckedUri::None => {}
                }
            }
            if let Some((start, end, target)) =
                crate::links::markdown_target_at(&paragraph.chars, paragraph.clicked_col)
            {
                match checked_link_uri(&target, session, scope, false, executor) {
                    CheckedUri::Ready(url) => {
                        return LinkHit::Found(prefer_candidate(paragraph_hovered(
                            start, end, url,
                        )));
                    }
                    CheckedUri::PendingRemote { path, url } => {
                        pending_remote.get_or_insert((path, url));
                    }
                    CheckedUri::None => {}
                }
            }
        }
        if let Some(link) = end_of_label {
            return LinkHit::Found(link);
        }
        if let Some((start, end, url)) = crate::links::url_span_at(chars, logical_column)
            && let CheckedUri::Ready(url) = checked_link_uri(&url, session, scope, false, executor)
        {
            return LinkHit::Found(prefer_candidate(hovered(start, end, url)));
        }
        if let Some(osc) = osc_link {
            return LinkHit::Found(osc);
        }
        if let Some((start, end, raw)) = crate::links::path_span_at(chars, logical_column) {
            if session.cwd().is_some() {
                let home = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(std::path::PathBuf::from);
                if let Some(abs) = crate::links::resolve_path(&raw, session.cwd(), home.as_deref())
                    && abs.exists()
                {
                    let visible: String = chars[start..end].iter().collect();
                    let mut url = crate::links::file_uri(&abs);
                    if let Some(fragment) = crate::links::source_fragment(&visible) {
                        url.push_str(&fragment);
                    }
                    return LinkHit::Found(prefer_candidate(hovered(start, end, url)));
                }
            } else if let Some(remote) = session.remote_cwd() {
                let visible: String = chars[start..end].iter().collect();
                let (raw_path, path_frag) = crate::links::split_path_source_fragment(&raw);
                let frag = path_frag.map(String::from).or_else(|| {
                    crate::links::source_fragment(&visible)
                        .map(|f| f.trim_start_matches('#').to_string())
                });
                if let Some(resolved) =
                    crate::links::resolve_remote_path(raw_path, &remote.path, remote.os)
                {
                    let url = crate::links::remote_file_uri(&resolved, remote.os, frag.as_deref());
                    match session.check_remote_file(
                        &resolved,
                        scope == LinkScope::WithIssues,
                        executor,
                    ) {
                        crate::session::RemoteFileCheck::Exists => {
                            return LinkHit::Found(prefer_candidate(hovered(start, end, url)));
                        }
                        crate::session::RemoteFileCheck::Pending => {
                            pending_remote.get_or_insert((resolved, url));
                        }
                        crate::session::RemoteFileCheck::Absent => {}
                    }
                }
            }
        }
        // The parser requests sources only for a reference under the pointer.
        // Discovery runs once in the background; hit tests only read its result.
        if scope == LinkScope::WithIssues
            && let Some((start, end, url)) =
                crate::links::issue_link_at(chars, logical_column, || {
                    session.load_issue_repo(executor);
                    session.issue_sources()
                })
        {
            return LinkHit::Found(prefer_candidate(hovered(start, end, url)));
        }
        match pending_remote {
            Some((path, url)) => LinkHit::PendingRemote { path, url },
            None => LinkHit::None,
        }
    }
}

/// Re-hit-test the pointer on `ModifiersChangedEvent` (registered on
/// `TerminalView`'s focus-tracked div so it sits on the window's key dispatch
/// path rather than a child element node).
pub(crate) fn handle_modifiers_changed(
    session: &Arc<TerminalSession>,
    view_id: EntityId,
    e: &ModifiersChangedEvent,
    window: &mut Window,
    cx: &mut App,
) {
    see_link_key(e.modifiers, cx);
    if !link_key(e.modifiers, cx) {
        session.set_hover_modifiers_active(false);
        if session.set_hovered_link(None) {
            cx.notify(view_id);
        }
        return;
    }
    // Secondary just went down (or is held through another mod change).
    let Some(hit) = session.pointer_hit() else {
        session.set_hover_modifiers_active(false);
        return;
    };
    session.set_hover_modifiers_active(true);
    let link = match link_at_inner(
        session,
        point(px(hit.local_x), px(hit.local_y)),
        px(hit.cell_width),
        px(hit.line_height),
        hit.cols,
        hit.rows,
        LinkScope::WithIssues,
        cx.background_executor(),
    ) {
        LinkHit::Found(link) => Some(link),
        LinkHit::PendingRemote { .. } => {
            refresh_hover_after_remote_probe(session, view_id, window.window_handle(), cx);
            None
        }
        LinkHit::None => {
            refresh_hover_after_issue_lookup(session, view_id, window.window_handle(), cx);
            None
        }
    };
    if session.set_hovered_link(link) {
        cx.notify(view_id);
    }
}

/// When `Ctrl`/`Cmd`+hover over a remote file path starts a background SSH
/// probe, wait for it to finish and re-hit-test the current pointer position so
/// the underline appears without another mouse move.
fn refresh_hover_after_remote_probe(
    session: &Arc<TerminalSession>,
    view_id: EntityId,
    window_handle: AnyWindowHandle,
    cx: &mut App,
) {
    let Some(waiter) = session.take_remote_probe_waiter() else {
        return;
    };
    let session = session.clone();
    cx.spawn(async move |cx| {
        waiter.wait().await;
        let _ = window_handle.update(cx, |_, window, cx| {
            if !link_key(window.modifiers(), cx) || !session.hover_modifiers_active() {
                return;
            }
            let Some(hit) = session.pointer_hit() else {
                return;
            };
            let result = link_at_inner(
                &session,
                point(px(hit.local_x), px(hit.local_y)),
                px(hit.cell_width),
                px(hit.line_height),
                hit.cols,
                hit.rows,
                LinkScope::WithIssues,
                cx.background_executor(),
            );
            match result {
                LinkHit::Found(link) => {
                    if session.set_hovered_link(Some(link)) {
                        cx.notify(view_id);
                    }
                }
                LinkHit::PendingRemote { .. } => {
                    // Another probe (e.g. pointer moved to a newer candidate) is
                    // still in flight: wait for that one too.
                    refresh_hover_after_remote_probe(&session, view_id, window_handle, cx);
                }
                LinkHit::None => {
                    if session.set_hovered_link(None) {
                        cx.notify(view_id);
                    }
                }
            }
        });
    })
    .detach();
}

/// When the first `Ctrl`/`Cmd`+hover over an issue number starts background
/// repository discovery, wait once for it to complete and re-hit-test the
/// current pointer position so the underline appears without another mouse move.
fn refresh_hover_after_issue_lookup(
    session: &Arc<TerminalSession>,
    view_id: EntityId,
    window_handle: AnyWindowHandle,
    cx: &mut App,
) {
    let Some(lookup) = session.take_issue_hover_lookup() else {
        return;
    };
    let session = session.clone();
    cx.spawn(async move |cx| {
        lookup.wait().await;
        let _ = window_handle.update(cx, |_, window, cx| {
            if !link_key(window.modifiers(), cx) || !session.hover_modifiers_active() {
                return;
            }
            let Some(hit) = session.pointer_hit() else {
                return;
            };
            let link = link_at(
                &session,
                point(px(hit.local_x), px(hit.local_y)),
                px(hit.cell_width),
                px(hit.line_height),
                hit.cols,
                hit.rows,
                LinkScope::WithIssues,
                cx.background_executor(),
            );
            if session.set_hovered_link(link) {
                cx.notify(view_id);
            }
        });
    })
    .detach();
}

/// Turn a raw local OSC 8 / Markdown target into a `file://` URI if it resolves
/// to an existing local file.
fn normalize_local_link_uri(uri: &str, session: &TerminalSession) -> Option<String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    let abs = crate::links::resolve_path(uri, session.cwd(), home.as_deref())?;
    abs.exists().then(|| crate::links::file_uri(&abs))
}

fn checked_link_uri(
    uri: &str,
    session: &TerminalSession,
    scope: LinkScope,
    is_osc8: bool,
    executor: &gpui::BackgroundExecutor,
) -> CheckedUri {
    if uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("mailto:") {
        return CheckedUri::Ready(uri.to_string());
    }
    if uri
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        if session.cwd().is_some() {
            return crate::links::path_from_file_uri(uri)
                .filter(|path| path.exists())
                .map_or(CheckedUri::None, |_| CheckedUri::Ready(uri.to_string()));
        }
        if let Some(remote) = session.remote_cwd() {
            return crate::links::remote_file_target_from_uri(uri, remote.os).map_or(
                CheckedUri::None,
                |target| {
                    let frag = target.effective_fragment();
                    CheckedUri::Ready(crate::links::remote_file_uri(
                        &target.path,
                        remote.os,
                        frag.as_deref(),
                    ))
                },
            );
        }
        return CheckedUri::None;
    }
    if session.cwd().is_some() {
        return normalize_local_link_uri(uri, session).map_or(CheckedUri::None, CheckedUri::Ready);
    }
    if let Some(remote) = session.remote_cwd() {
        let Some((path, fragment)) =
            crate::links::parse_remote_link_target(uri, &remote.path, remote.os)
        else {
            return CheckedUri::None;
        };
        let url = crate::links::remote_file_uri(&path, remote.os, fragment.as_deref());
        // OSC 8 is an explicit hyperlink sequence, never accidental prose.
        if is_osc8 {
            return CheckedUri::Ready(url);
        }
        return match session.check_remote_file(&path, scope == LinkScope::WithIssues, executor) {
            crate::session::RemoteFileCheck::Exists => CheckedUri::Ready(url),
            crate::session::RemoteFileCheck::Pending => CheckedUri::PendingRemote { path, url },
            crate::session::RemoteFileCheck::Absent => CheckedUri::None,
        };
    }
    CheckedUri::None
}

/// Map a pixel position (relative to the terminal origin) to a grid point +
/// cell side, clamped to the visible grid.
fn grid_point(
    pos: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: u16,
    rows: u16,
    display_offset: i32,
) -> (GridPoint, Side) {
    let cw = f32::from(cell_width).max(1.0);
    let lh = f32::from(line_height).max(1.0);
    let x = f32::from(pos.x).max(0.0);
    let y = f32::from(pos.y).max(0.0);
    let col = ((x / cw) as usize).min(cols.saturating_sub(1) as usize);
    let row = ((y / lh) as i32).clamp(0, rows.saturating_sub(1) as i32);
    let side = if x % cw > cw / 2.0 {
        Side::Right
    } else {
        Side::Left
    };
    (
        GridPoint::new(Line(row - display_offset), Column(col)),
        side,
    )
}

/// Everything that distinguishes one text run from the next for batching and
/// shaping. The full gpui `Font`/`TextRun` is only built once per run at shape
/// time (see `shape_draw_list`), not per cell.
#[derive(Clone, Copy, PartialEq)]
struct RunStyle {
    bold: bool,
    italic: bool,
    color: Hsla,
    underline: bool,
    wavy: bool,
    strike: bool,
}

/// Geometry and paint mode for the terminal cursor quad.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CursorPaintSpec {
    bounds: Bounds<Pixels>,
    /// True for a 1px hollow outline (unfocused block or `HollowBlock`), false
    /// for a solid fill.
    outline: bool,
    alpha: f32,
}

fn cursor_paint_spec(
    shape: TermCursorShape,
    focused: bool,
    is_wide_cell: bool,
    cell_origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
) -> Option<CursorPaintSpec> {
    let cursor_w = if is_wide_cell {
        cell_width * 2.0
    } else {
        cell_width
    };
    match shape {
        TermCursorShape::Hidden => None,
        TermCursorShape::Block => Some(CursorPaintSpec {
            bounds: Bounds::new(cell_origin, size(cursor_w, line_height)),
            outline: !focused,
            alpha: if focused { 0.85 } else { 0.5 },
        }),
        TermCursorShape::HollowBlock => Some(CursorPaintSpec {
            bounds: Bounds::new(cell_origin, size(cursor_w, line_height)),
            outline: true,
            alpha: if focused { 0.85 } else { 0.4 },
        }),
        TermCursorShape::Beam => Some(CursorPaintSpec {
            bounds: Bounds::new(cell_origin, size(px(2.0).min(cell_width), line_height)),
            outline: false,
            alpha: if focused { 0.9 } else { 0.4 },
        }),
        TermCursorShape::Underline => {
            let h = px(2.0).min(line_height);
            Some(CursorPaintSpec {
                bounds: Bounds::new(
                    point(cell_origin.x, cell_origin.y + line_height - h),
                    size(cursor_w, h),
                ),
                outline: false,
                alpha: if focused { 0.9 } else { 0.4 },
            })
        }
    }
}

/// Convert a UTF-16 code-unit offset into a valid UTF-8 byte boundary in `text`.
fn utf16_offset_to_byte_index(text: &str, utf16_offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte_idx, ch) in text.char_indices() {
        if utf16 >= utf16_offset {
            return byte_idx;
        }
        utf16 += ch.len_utf16();
    }
    text.len()
}

/// Extract the substring of `text` covered by `range_utf16`, clamped to char
/// boundaries, returning `(slice, actual_utf16_range)`.
fn utf16_slice(
    text: &str,
    range_utf16: std::ops::Range<usize>,
) -> (String, std::ops::Range<usize>) {
    let total_utf16 = text.encode_utf16().count();
    let start_req = range_utf16.start.min(total_utf16);
    let end_req = range_utf16.end.clamp(start_req, total_utf16);
    let start_byte = utf16_offset_to_byte_index(text, start_req);
    let end_byte = utf16_offset_to_byte_index(text, end_req);
    let actual_start = text[..start_byte].encode_utf16().count();
    let actual_end = text[..end_byte].encode_utf16().count();
    (
        text[start_byte..end_byte].to_string(),
        actual_start..actual_end,
    )
}

/// Approximate terminal column advance of `text[..utf16_offset]` for positioning
/// the OS IME candidate popup near the active preedit caret.
fn preedit_prefix_cells(text: &str, utf16_offset: usize) -> usize {
    let byte_idx = utf16_offset_to_byte_index(text, utf16_offset);
    text[..byte_idx]
        .chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum()
}

/// A run of adjacent cells sharing the same style, shaped and painted together.
struct BatchedRun {
    start_line: i32,
    start_col: i32,
    text: String,
    cell_count: usize,
    style: RunStyle,
    wide: bool,
}

impl BatchedRun {
    fn new(start_line: i32, start_col: i32, c: char, zerowidth: &[char], style: RunStyle) -> Self {
        let mut text = String::with_capacity(64);
        text.push(c);
        text.extend(zerowidth);
        Self {
            start_line,
            start_col,
            text,
            cell_count: 1,
            style,
            wide: false,
        }
    }

    fn new_wide(
        start_line: i32,
        start_col: i32,
        c: char,
        zerowidth: &[char],
        style: RunStyle,
    ) -> Self {
        let mut text = String::with_capacity(8);
        text.push(c);
        text.extend(zerowidth);
        Self {
            start_line,
            start_col,
            text,
            cell_count: 2,
            style,
            wide: true,
        }
    }

    fn can_append(&self, other: RunStyle, line: i32, col: i32) -> bool {
        !self.wide
            && self.start_line == line
            && self.start_col + self.cell_count as i32 == col
            && self.style == other
    }

    fn append(&mut self, c: char, zerowidth: &[char]) {
        self.text.push(c);
        self.text.extend(zerowidth);
        self.cell_count += 1;
    }
}

/// A run of adjacent cells sharing a non-default background color.
struct BgRect {
    line: i32,
    start_col: i32,
    num_cells: usize,
    color: Hsla,
}

/// Routes committed text (including IME) to the PTY while holding in-progress
/// IME composition (preedit) text locally until the IME commits or cancels it.
/// Special keys are handled separately via the view's `on_key_down` +
/// `keymap::key_to_bytes`.
pub struct TerminalInputHandler {
    instance_id: Uuid,
    session: Arc<TerminalSession>,
    view_id: EntityId,
    focus_handle: FocusHandle,
    ime_window: Weak<()>,
    cursor_bounds: Bounds<Pixels>,
    pane_left: Pixels,
    pane_right: Pixels,
    cell_width: Pixels,
}

impl TerminalInputHandler {
    fn has_text_focus(&self, window: &Window) -> bool {
        self.ime_window.strong_count() != 0 && self.focus_handle.is_focused(window)
    }
}

impl InputHandler for TerminalInputHandler {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<UTF16Selection> {
        if !self.has_text_focus(window) {
            return None;
        }
        let range = if let Some(preedit) = self.session.ime_preedit() {
            let len = preedit.text.encode_utf16().count();
            preedit
                .selected_range
                .map(|r| r.start.min(len)..r.end.min(len))
                .unwrap_or(len..len)
        } else {
            0..0
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &mut self,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<std::ops::Range<usize>> {
        if !self.has_text_focus(window) {
            return None;
        }
        self.session.ime_preedit().and_then(|preedit| {
            let len = preedit.text.encode_utf16().count();
            (len > 0).then_some(0..len)
        })
    }

    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted: &mut Option<std::ops::Range<usize>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        if !self.has_text_focus(window) {
            return None;
        }
        let preedit = self.session.ime_preedit()?;
        let (slice, actual) = utf16_slice(&preedit.text, range);
        *adjusted = Some(actual);
        Some(slice)
    }

    fn replace_text_in_range(
        &mut self,
        _replacement_range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        // The platform may still call the last painted handler after focus moves.
        if !self.has_text_focus(window) {
            self.unmark_text(window, cx);
            return;
        }
        let had_preedit = self.session.clear_ime_preedit();
        if !text.is_empty() {
            let cleared_selection = self.session.clear_selection();
            let t0 = Instant::now();
            profile::key_started(self.instance_id, t0);
            self.session.write_user_input(text.as_bytes());
            // InputHandler has no is_held; key-repeat for letters often lands here.
            profile::key_finished(false, t0.elapsed());
            crate::present_flag::mark_present_needed();
            if had_preedit || cleared_selection {
                cx.notify(self.view_id);
            }
            window.invalidate_character_coordinates();
        } else if had_preedit {
            crate::present_flag::mark_present_needed();
            cx.notify(self.view_id);
            window.invalidate_character_coordinates();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Marked text can arrive before GPUI processes the activation callback.
        if !self.has_text_focus(window) || cx.active_window() != Some(window.window_handle()) {
            self.unmark_text(window, cx);
            return;
        }
        // Hold IME preedit locally instead of writing to the PTY; otherwise
        // every intermediate composition update (`n`, `ni`, `nih`, `nihao`)
        // would accumulate into the terminal before the final commit.
        let cleared_selection = if !new_text.is_empty() {
            self.session.clear_selection()
        } else {
            false
        };
        let changed = self
            .session
            .set_ime_preedit(new_text.to_string(), new_selected_range);
        if changed || cleared_selection {
            crate::present_flag::mark_present_needed();
            cx.notify(self.view_id);
            window.invalidate_character_coordinates();
        }
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        if self.ime_window.strong_count() != 0 && self.session.clear_ime_preedit() {
            crate::present_flag::mark_present_needed();
            cx.notify(self.view_id);
            window.invalidate_character_coordinates();
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        if !self.has_text_focus(window) {
            return None;
        }
        let mut bounds = self.cursor_bounds;
        if range_utf16.start > 0 {
            let offset_cells = self.session.ime_preedit().map_or(range_utf16.start, |p| {
                preedit_prefix_cells(&p.text, range_utf16.start)
            });
            let max_x = (self.pane_right - self.cell_width).max(self.pane_left);
            bounds.origin.x = (bounds.origin.x + self.cell_width * offset_cells as f32).min(max_x);
        }
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }

    fn accepts_text_input(&mut self, _window: &mut Window, _cx: &mut App) -> bool {
        true
    }
}

impl TerminalElement {
    /// Register this frame's mouse and modifier handlers. gpui re-registers
    /// element listeners on every paint; splitting them out keeps
    /// [`Element::paint`] focused on drawing.
    fn register_input_handlers(
        &self,
        bounds: Bounds<Pixels>,
        hitbox: &Hitbox,
        state: &TermLayout,
        cols: u16,
        rows: u16,
        window: &mut Window,
    ) {
        let cell_width = state.cell_width;
        let line_height = state.line_height;
        let cell_w = f32::from(cell_width);
        let line_h = f32::from(line_height);
        let origin = bounds.origin;
        // Overlay scrollbar geometry (right edge of the terminal area).
        let bar_x = f32::from(bounds.origin.x) + f32::from(bounds.size.width) - SCROLLBAR_WIDTH;
        let track_top = f32::from(bounds.origin.y);
        let track_h = f32::from(bounds.size.height);

        // File drag-and-drop from Explorer is handled on the TerminalView wrapper
        // via InteractiveElement::on_drop::<ExternalPaths> — gpui rewrites OS
        // FileDrop into an internal drag, so FileDropEvent mouse listeners never
        // see Entered/Submit.

        // ---- Ctrl/Cmd+click: open the link (OSC 8 / URL / file path) under the
        // cursor. Dispatched as an action so the app decides where it opens
        // (built-in browser vs the OS, beside this pane).
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let focus = self.focus_handle.clone();
            let pane = self.instance_id;
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !link_key(e.modifiers, cx)
                {
                    return;
                }
                if !hitbox.is_hovered(window) {
                    return;
                }
                match link_at_inner(
                    &session,
                    e.position - origin,
                    cell_width,
                    line_height,
                    cols,
                    rows,
                    LinkScope::WithIssues,
                    cx.background_executor(),
                ) {
                    LinkHit::Found(link) => {
                        let open = crate::view::OpenLink {
                            url: link.url,
                            pane,
                        };
                        focus.dispatch_action(&open, window, cx);
                    }
                    LinkHit::PendingRemote { path, url } => {
                        if let Some(task) =
                            session.probe_remote_file_for_click(path, cx.background_executor())
                        {
                            let focus = focus.clone();
                            // This press may still give the pane the keyboard, so see where
                            // you are once it's through.
                            window.defer(cx, move |window, cx| {
                                let from = (cx.active_window(), window.focused(cx));
                                let window_handle = window.window_handle();
                                cx.spawn(async move |cx| {
                                    if task.await {
                                        let _ = window_handle.update(cx, |_, window, cx| {
                                            // You went on somewhere else meanwhile, so the
                                            // file opens behind.
                                            if (cx.active_window(), window.focused(cx)) != from {
                                                let open =
                                                    crate::view::OpenLinkBackground { url, pane };
                                                return focus.dispatch_action(&open, window, cx);
                                            }
                                            let open = crate::view::OpenLink { url, pane };
                                            focus.dispatch_action(&open, window, cx);
                                        });
                                    }
                                })
                                .detach();
                            });
                        }
                    }
                    LinkHit::None => {}
                }
            });
        }
        // ---- Middle-click: open under the cursor in a background Muxel tab. ----
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let focus = self.focus_handle.clone();
            let pane = self.instance_id;
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Middle
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                if let Some(link) = link_at(
                    &session,
                    e.position - origin,
                    cell_width,
                    line_height,
                    cols,
                    rows,
                    LinkScope::Standard,
                    cx.background_executor(),
                ) {
                    let open = crate::view::OpenLinkBackground {
                        url: link.url,
                        pane,
                    };
                    focus.dispatch_action(&open, window, cx);
                    cx.stop_propagation();
                }
            });
        }
        // ---- Ctrl/Cmd+hover: underline the link under the cursor ----
        // Always remember the pointer so Ctrl pressed *without* a move still
        // hit-tests (users often park the mouse, then press Ctrl).
        let view_id = self.view_id;
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let cw = f32::from(cell_width);
            let lh = f32::from(line_height);
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let local = e.position - origin;
                if hitbox.is_hovered(window) {
                    session.set_pointer_hit(Some(crate::session::PointerHit {
                        local_x: f32::from(local.x),
                        local_y: f32::from(local.y),
                        cell_width: cw,
                        line_height: lh,
                        cols,
                        rows,
                    }));
                } else {
                    session.set_pointer_hit(None);
                }
                // A file dragged in comes as moves with a button down, and without modifiers.
                if e.pressed_button.is_none() {
                    see_link_key(e.modifiers, cx);
                }
                let hover_active = link_key(e.modifiers, cx)
                    && e.pressed_button.is_none()
                    && hitbox.is_hovered(window);
                session.set_hover_modifiers_active(hover_active);
                let hit = if hover_active {
                    link_at_inner(
                        &session,
                        local,
                        cell_width,
                        line_height,
                        cols,
                        rows,
                        LinkScope::WithIssues,
                        cx.background_executor(),
                    )
                } else {
                    LinkHit::None
                };
                let link = match hit {
                    LinkHit::Found(link) => Some(link),
                    LinkHit::PendingRemote { .. } => {
                        refresh_hover_after_remote_probe(
                            &session,
                            view_id,
                            window.window_handle(),
                            cx,
                        );
                        None
                    }
                    LinkHit::None => {
                        if hover_active {
                            refresh_hover_after_issue_lookup(
                                &session,
                                view_id,
                                window.window_handle(),
                                cx,
                            );
                        }
                        None
                    }
                };
                if session.set_hovered_link(link) {
                    cx.notify(view_id);
                }
            });
        }
        // ---- Mouse: forward to the app when it enabled mouse reporting
        // (Grok/Claude/vim); otherwise (or with Shift held) do local selection. ----
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let instance_id = self.instance_id;
            let mouse_mode = self.mouse_mode;
            let cw = f32::from(cell_width);
            let lh = f32::from(line_height);
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.modifiers.secondary(cx)
                    || cx.has_active_drag()
                {
                    return;
                }
                if !hitbox.is_hovered(window) {
                    return;
                }
                profile::pointer_routed(
                    instance_id,
                    "down",
                    session.mouse_reporting(),
                    e.modifiers.shift,
                );
                // Scrollbar owns left-click in its strip.
                if e.button == MouseButton::Left
                    && f32::from(e.position.x) >= bar_x
                    && session.grid_metrics().0 > 0
                {
                    return;
                }
                // Whoever uses it here wants it the size of its pane.
                session.release_size();
                let local = e.position - origin;
                let col = ((f32::from(local.x).max(0.0) / cw) as usize)
                    .min(cols.saturating_sub(1) as usize);
                let row = ((f32::from(local.y).max(0.0) / lh) as usize)
                    .min(rows.saturating_sub(1) as usize);
                let button = match e.button {
                    MouseButton::Left => 0u8,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    _ => return,
                };
                // Mouse-reporting apps get the click (Shift forces local select).
                // In RightClickMenu mode, right-click is reserved for the local
                // Copy/Paste menu (the muxel crate's context-menu wrapper owns it),
                // so don't *also* forward it to the app — that double-fires.
                let right_click_on_link = button == 2
                    && link_at(
                        &session,
                        local,
                        cell_width,
                        line_height,
                        cols,
                        rows,
                        LinkScope::Standard,
                        cx.background_executor(),
                    )
                    .is_some();
                // It may also have copied a selection just now: that handler is below, so it has
                // seen the press first.
                let right_click_owned_by_menu = button == 2
                    && (mouse_mode == TerminalMouseMode::RightClickMenu
                        || right_click_on_link
                        || session.right_click_copied());
                if session.mouse_reporting() && !e.modifiers.shift && !right_click_owned_by_menu {
                    let _ = session.clear_selection();
                    session.report_mouse_button(
                        col,
                        row,
                        button,
                        true,
                        e.modifiers.shift,
                        e.modifiers.alt,
                        e.modifiers.control,
                    );
                    return;
                }
                // Local text selection (left button only).
                if e.button != MouseButton::Left {
                    return;
                }
                session.with_term_mut(|term| {
                    let off = term.grid().display_offset() as i32;
                    let (point, side) = grid_point(
                        e.position - origin,
                        cell_width,
                        line_height,
                        cols,
                        rows,
                        off,
                    );
                    term.selection = Some(Selection::new(SelectionType::Simple, point, side));
                });
                session.start_selecting();
                cx.notify(view_id);
            });
        }
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let cw = f32::from(cell_width);
            let lh = f32::from(line_height);
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || cx.has_active_drag() {
                    return;
                }
                // Forward motion to mouse-aware apps (drag / any-event).
                if session.mouse_reporting()
                    && session.mouse_motion_reporting()
                    && hitbox.is_hovered(window)
                    && !e.modifiers.shift
                    && !session.is_selecting()
                {
                    let local = e.position - origin;
                    let col = ((f32::from(local.x).max(0.0) / cw) as usize)
                        .min(cols.saturating_sub(1) as usize);
                    let row = ((f32::from(local.y).max(0.0) / lh) as usize)
                        .min(rows.saturating_sub(1) as usize);
                    let button = e.pressed_button.map(|button| match button {
                        MouseButton::Left => 0,
                        MouseButton::Middle => 1,
                        MouseButton::Right => 2,
                        // Keep the held gesture even though its report uses the hover code.
                        MouseButton::Navigate(_) => crate::session::NO_BUTTON_CODE,
                    });
                    session.report_mouse_motion(
                        col,
                        row,
                        button,
                        e.modifiers.shift,
                        e.modifiers.alt,
                        e.modifiers.control,
                    );
                    return;
                }
                if e.pressed_button != Some(MouseButton::Left) || !session.is_selecting() {
                    return;
                }
                session.with_term_mut(|term| {
                    let off = term.grid().display_offset() as i32;
                    let (point, side) = grid_point(
                        e.position - origin,
                        cell_width,
                        line_height,
                        cols,
                        rows,
                        off,
                    );
                    if let Some(sel) = term.selection.as_mut() {
                        sel.update(point, side);
                    }
                });
                cx.notify(view_id);
            });
        }
        {
            let session = self.session.clone();
            let mouse_mode = self.mouse_mode;
            let cw = f32::from(cell_width);
            let lh = f32::from(line_height);
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                // Release report: if we forwarded this button's *press* to the app,
                // always send the release — even if the pointer has left the pane or
                // Shift is now held — or the app is stranded with a phantom held
                // button (e.g. a vim visual-drag that ends in a sibling split).
                if let Some(button) = session.mouse_press_pending() {
                    let local = e.position - origin;
                    let col = ((f32::from(local.x).max(0.0) / cw) as usize)
                        .min(cols.saturating_sub(1) as usize);
                    let row = ((f32::from(local.y).max(0.0) / lh) as usize)
                        .min(rows.saturating_sub(1) as usize);
                    session.report_mouse_button(
                        col,
                        row,
                        button,
                        false,
                        e.modifiers.shift,
                        e.modifiers.alt,
                        e.modifiers.control,
                    );
                }
                if e.button == MouseButton::Left {
                    session.stop_selecting();
                    // "Copy on select": the moment a drag-selection ends, put it on
                    // the clipboard (the highlight stays so it's clear what copied).
                    if mouse_mode == TerminalMouseMode::CopyOnSelect
                        && let Some(text) = session.selection_to_string()
                        && !text.is_empty()
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
            });
        }
        // ---- Mouse wheel: scroll history, or forward to a mouse-aware app ----
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let instance_id = self.instance_id;
            window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                // Also under a bar that keeps clicks off the terminal.
                if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                    return;
                }
                profile::pointer_routed(
                    instance_id,
                    "wheel",
                    session.mouse_reporting(),
                    e.modifiers.shift,
                );
                let dy = f32::from(e.delta.pixel_delta(line_height).y);
                // Cell under the pointer — only used when the wheel is forwarded
                // to a mouse-reporting app as a mouse event.
                let local = e.position - origin;
                let col = ((f32::from(local.x).max(0.0) / cell_w) as usize)
                    .min(cols.saturating_sub(1) as usize);
                let row = ((f32::from(local.y).max(0.0) / line_h) as usize)
                    .min(rows.saturating_sub(1) as usize);
                if session.scroll_wheel(dy, line_h, col, row) {
                    cx.notify(view_id);
                }
            });
        }
        // ---- Draggable vertical scrollbar (right edge) ----
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || cx.has_active_drag()
                {
                    return;
                }
                if !hitbox.is_hovered(window) || f32::from(e.position.x) < bar_x {
                    return;
                }
                let (history, offset, screen_lines) = session.grid_metrics();
                let Some(g) = scrollbar_geom(track_h, history, offset, screen_lines) else {
                    return;
                };
                let y = f32::from(e.position.y) - track_top;
                // Grab the thumb where clicked; clicking the track jumps it under
                // the cursor (grab = half the thumb).
                let grab = if y >= g.thumb_top && y <= g.thumb_top + g.thumb_height {
                    y - g.thumb_top
                } else {
                    g.thumb_height / 2.0
                };
                session.scrollbar_drag_start(grab);
                apply_scrollbar_drag(&session, track_h, y, grab);
                cx.notify(view_id);
            });
        }
        {
            let session = self.session.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let Some(grab) = session.scrollbar_grab() else {
                    return;
                };
                apply_scrollbar_drag(&session, track_h, f32::from(e.position.y) - track_top, grab);
                cx.notify(view_id);
            });
        }
        {
            let session = self.session.clone();
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _window, _cx| {
                if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                    session.scrollbar_drag_end();
                }
            });
        }
        // Right-click behavior depends on the mouse mode. (In RightClickMenu mode
        // this handler is a no-op — the muxel crate wraps the view in a Copy/Paste
        // context menu, which owns right-click. We must not consume the event here.)
        {
            let session = self.session.clone();
            let hitbox = hitbox.clone();
            let mouse_mode = self.mouse_mode;
            let cw = f32::from(cell_width);
            let lh = f32::from(line_height);
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Right
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let local = e.position - origin;
                session.set_pointer_hit(Some(crate::session::PointerHit {
                    local_x: f32::from(local.x),
                    local_y: f32::from(local.y),
                    cell_width: cw,
                    line_height: lh,
                    cols,
                    rows,
                }));
                session.set_right_click_copied(false);
                // In CopyPaste mode, copying highlighted text takes precedence
                // over link context menus and mouse-reporting apps.
                if mouse_mode == TerminalMouseMode::CopyPaste
                    && let Some(text) = session.selection_to_string().filter(|t| !t.is_empty())
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    session.clear_selection();
                    // The press goes on, to focus the pane; the handler above keeps it from
                    // the program.
                    session.set_right_click_copied(true);
                    cx.notify(view_id);
                    return;
                }
                // When the app owns the mouse, don't steal right-click for paste
                // (already reported as a mouse event by the click handler).
                if session.mouse_reporting() && !e.modifiers.shift {
                    return;
                }
                if link_at(
                    &session,
                    local,
                    cell_width,
                    line_height,
                    cols,
                    rows,
                    LinkScope::Standard,
                    cx.background_executor(),
                )
                .is_some()
                {
                    return;
                }
                match mouse_mode {
                    // Nothing selected (handled above); paste.
                    TerminalMouseMode::CopyPaste => {
                        crate::view::paste_clipboard_into_session(&session, cx);
                    }
                    // The selection already auto-copied; right-click pastes and
                    // drops the (now stale) selection highlight.
                    TerminalMouseMode::CopyOnSelect => {
                        crate::view::paste_clipboard_into_session(&session, cx);
                        if session.clear_selection() {
                            cx.notify(view_id);
                        }
                    }
                    // Handled by the context menu in the muxel crate.
                    TerminalMouseMode::RightClickMenu => {}
                }
            });
        }
    }
}

#[cfg(test)]
#[path = "ime_focus_tests.rs"]
mod ime_focus_tests;

#[cfg(test)]
mod tests {
    use super::{
        LinkScope, TerminalInputHandler, build_draw_list, cursor_paint_spec, link_at, links_in_row,
        preedit_prefix_cells, utf16_offset_to_byte_index, utf16_slice,
    };
    use crate::colors::TerminalPalette;
    use crate::session::{CommandSpec, PaintMetrics, TerminalSession};
    use alacritty_terminal::vte::ansi::CursorShape as TermCursorShape;
    use gpui::{Bounds, EntityId, InputHandler, TestAppContext, point, px, size};
    use std::sync::Arc;
    use uuid::Uuid;

    fn spawn_fixture() -> Arc<TerminalSession> {
        // The child's own output is never parsed, so the screen holds only
        // bytes fed via `process_output`.
        #[cfg(windows)]
        let spec = CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()]);
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (session, _output) = TerminalSession::spawn(spec, 40, 4).expect("spawn fixture");
        session
    }

    /// The text runs the first row paints, as (column, text), once a screen
    /// has parsed `bytes`.
    fn first_row_runs(bytes: &[u8]) -> Vec<(i32, String)> {
        let session = spawn_fixture();
        session.process_output(bytes);
        let metrics = PaintMetrics {
            cell_w: 8.0,
            line_h: 17.0,
            font_size: 13.0,
            cols: 40,
            rows: 4,
            bg: [0.0; 4],
        };
        let list = build_draw_list(&session, &TerminalPalette::default(), 0, metrics);
        session.kill();
        list.runs
            .iter()
            .filter(|run| run.start_line == 0)
            .map(|run| (run.start_col, run.text.clone()))
            .collect()
    }

    #[test]
    fn every_kind_of_underline_runs_on_under_the_space_between_words() {
        for (kind, sgr) in [
            ("single underline", "4"),
            ("double underline", "4:2"),
            ("curly underline", "4:3"),
            ("dotted underline", "4:4"),
            ("dashed underline", "4:5"),
            ("strike", "9"),
        ] {
            let runs = first_row_runs(format!("\x1b[{sgr}ma b\x1b[0m").as_bytes());
            assert_eq!(
                runs,
                [(0, "a b".to_string())],
                "a {kind} breaks at the space"
            );
        }
        // A space with nothing under or through it paints nothing.
        let plain = first_row_runs(b"a b");
        assert_eq!(plain, [(0, "a".to_string()), (2, "b".to_string())]);
    }

    #[test]
    fn wide_chars_and_zerowidth_combiners_stay_aligned() {
        let session = spawn_fixture();
        // Narrow text, CJK wide chars, narrow text, and a combining acute accent.
        session.process_output("a你好be\u{0301}".as_bytes());
        let metrics = PaintMetrics {
            cell_w: 8.0,
            line_h: 17.0,
            font_size: 13.0,
            cols: 40,
            rows: 4,
            bg: [0.0; 4],
        };
        let list = build_draw_list(&session, &TerminalPalette::default(), 0, metrics);
        session.kill();
        let row0: Vec<(i32, String, bool)> = list
            .runs
            .iter()
            .filter(|run| run.start_line == 0)
            .map(|run| (run.start_col, run.text.clone(), run.wide))
            .collect();
        assert_eq!(
            row0,
            [
                (0, "a".to_string(), false),
                (1, "你".to_string(), true),
                (3, "好".to_string(), true),
                (5, "be\u{0301}".to_string(), false),
            ]
        );
    }

    #[test]
    fn cursor_paint_spec_covers_every_shape_and_wide_cells() {
        let origin = point(px(10.0), px(20.0));
        let cw = px(8.0);
        let lh = px(16.0);

        let focused_block = cursor_paint_spec(TermCursorShape::Block, true, false, origin, cw, lh)
            .expect("visible");
        assert!(!focused_block.outline);
        assert_eq!(focused_block.bounds, Bounds::new(origin, size(cw, lh)));

        let unfocused_block =
            cursor_paint_spec(TermCursorShape::Block, false, false, origin, cw, lh)
                .expect("visible");
        assert!(unfocused_block.outline);
        assert_eq!(unfocused_block.bounds, Bounds::new(origin, size(cw, lh)));

        let wide_block =
            cursor_paint_spec(TermCursorShape::Block, true, true, origin, cw, lh).expect("visible");
        assert_eq!(wide_block.bounds, Bounds::new(origin, size(cw * 2.0, lh)));

        let beam =
            cursor_paint_spec(TermCursorShape::Beam, true, true, origin, cw, lh).expect("visible");
        assert!(!beam.outline);
        assert_eq!(beam.bounds, Bounds::new(origin, size(px(2.0), lh)));

        let underline = cursor_paint_spec(TermCursorShape::Underline, true, true, origin, cw, lh)
            .expect("visible");
        assert!(!underline.outline);
        assert_eq!(
            underline.bounds,
            Bounds::new(point(px(10.0), px(34.0)), size(cw * 2.0, px(2.0)))
        );

        let hollow = cursor_paint_spec(TermCursorShape::HollowBlock, true, false, origin, cw, lh)
            .expect("visible");
        assert!(hollow.outline);

        assert!(cursor_paint_spec(TermCursorShape::Hidden, true, false, origin, cw, lh).is_none());
    }

    #[test]
    fn decscusr_and_default_cursor_shape_interact_without_spurious_titles() {
        let session = spawn_fixture();
        let initial_title_gen = session.title_generation();
        assert_eq!(session.cursor_style().shape, TermCursorShape::Block);

        // Changing the user default updates panes that haven't overridden it.
        session.set_default_cursor_shape(TermCursorShape::Beam);
        assert_eq!(session.cursor_style().shape, TermCursorShape::Beam);
        assert_eq!(
            session.title_generation(),
            initial_title_gen,
            "default cursor update must not emit synthetic title events"
        );

        // Program DECSCUSR overrides the default per pane.
        session.process_output(b"\x1b[4 q");
        assert_eq!(session.cursor_style().shape, TermCursorShape::Underline);

        // Changing the user default keeps the program's explicit override.
        session.set_default_cursor_shape(TermCursorShape::Block);
        assert_eq!(session.cursor_style().shape, TermCursorShape::Underline);

        // CSI 0 SP q resets back to the user's configured default.
        session.process_output(b"\x1b[0 q");
        assert_eq!(session.cursor_style().shape, TermCursorShape::Block);

        // OSC 50 CursorShape also works.
        session.process_output(b"\x1b]50;CursorShape=1\x07");
        assert_eq!(session.cursor_style().shape, TermCursorShape::Beam);

        session.kill();
    }

    #[test]
    fn utf16_preedit_helpers_handle_ascii_cjk_and_emoji() {
        let text = "ni好😀x";
        // UTF-16 code units: n(1) i(1) 好(1) 😀(2) x(1) = 6
        assert_eq!(utf16_offset_to_byte_index(text, 0), 0);
        assert_eq!(utf16_offset_to_byte_index(text, 2), 2);
        assert_eq!(utf16_offset_to_byte_index(text, 3), 2 + "好".len());
        assert_eq!(utf16_offset_to_byte_index(text, 5), 2 + "好😀".len());
        assert_eq!(utf16_offset_to_byte_index(text, 99), text.len());

        let (slice, range) = utf16_slice(text, 2..5);
        assert_eq!(slice, "好😀");
        assert_eq!(range, 2..5);

        assert_eq!(preedit_prefix_cells("ni好", 2), 2);
        assert_eq!(preedit_prefix_cells("ni好", 3), 4);
    }

    #[test]
    fn ime_preedit_holds_composition_locally_and_commits_once() {
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let window = cx.add_window(|_window, _cx| gpui::Empty);
        let focus_handle = window
            .update(&mut cx, |_, window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                window.activate_window();
                focus
            })
            .unwrap();
        cx.run_until_parked();
        let lifetime = std::rc::Rc::new(());
        let session = spawn_fixture();
        let mut handler = TerminalInputHandler {
            instance_id: Uuid::new_v4(),
            session: session.clone(),
            view_id: EntityId::from(1u64),
            focus_handle,
            ime_window: std::rc::Rc::downgrade(&lifetime),
            cursor_bounds: Bounds::new(point(px(20.0), px(40.0)), size(px(8.0), px(16.0))),
            pane_left: px(10.0),
            pane_right: px(300.0),
            cell_width: px(8.0),
        };

        let rev_before = session.input_rev();
        let prompt_before = session.prompt_input_rev();
        window
            .update(&mut cx, |_, window, cx| {
                // Step-by-step Chinese pinyin preedit updates must NOT write to the PTY.
                handler.replace_and_mark_text_in_range(None, "n", Some(1..1), window, cx);
                handler.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
                handler.replace_and_mark_text_in_range(None, "nihao", Some(5..5), window, cx);
                assert_eq!(handler.marked_text_range(window, cx), Some(0..5));
                assert_eq!(
                    handler
                        .selected_text_range(false, window, cx)
                        .map(|s| s.range),
                    Some(5..5)
                );
                let mut adjusted = None;
                assert_eq!(
                    handler.text_for_range(0..5, &mut adjusted, window, cx),
                    Some("nihao".to_string())
                );
                assert_eq!(adjusted, Some(0..5));
                assert_eq!(
                    handler.bounds_for_range(5..5, window, cx),
                    Some(Bounds::new(
                        point(px(60.0), px(40.0)),
                        size(px(8.0), px(16.0))
                    ))
                );
                assert_eq!(
                    session.input_rev(),
                    rev_before,
                    "IME preedit updates must never write intermediate text to the PTY"
                );
                assert_eq!(session.prompt_input_rev(), prompt_before);

                // Cancelling with empty replacement clears preedit without writing.
                handler.replace_text_in_range(None, "", window, cx);
                assert_eq!(handler.marked_text_range(window, cx), None);
                assert_eq!(session.input_rev(), rev_before);
                assert_eq!(session.prompt_input_rev(), prompt_before);

                // Compose again and commit final Chinese text: writes exactly once.
                handler.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                handler.replace_text_in_range(None, "你好", window, cx);
                assert_eq!(handler.marked_text_range(window, cx), None);
                assert_eq!(session.input_rev(), rev_before + 1);
                assert_eq!(session.prompt_input_rev(), prompt_before + 1);
            })
            .unwrap();

        session.kill();
    }

    fn issue_repo_dir(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("muxel-issue-el-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://github.com/acme/widgets.git\n",
        )
        .unwrap();
        root
    }

    fn quiet_spec(cwd: &std::path::Path) -> CommandSpec {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(not(windows))]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        spec.with_cwd(cwd.to_string_lossy())
    }

    #[test]
    fn first_ctrl_hover_underlines_issue_once_background_lookup_finishes_without_second_move() {
        use crate::TerminalLaunch;
        use crate::view::TerminalView;
        use gpui::{
            AppContext as _, Modifiers, ModifiersChangedEvent, MouseMoveEvent, PlatformInput,
        };
        use std::time::Instant;

        let root = issue_repo_dir("first-hover");
        let mut cx = TestAppContext::single();
        let pane = Uuid::new_v4();
        let window = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(quiet_spec(&root), (40, 12)).expect("spawn");
            TerminalView::new(launch, pane, Instant::now(), window, cx)
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.entity(&cx).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());
        session.process_output(b"\x1b[2J\x1b[H#12");
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();

        // Dispatch a single Ctrl+hover MouseMove without running background
        // tasks yet: discovery starts off-thread and returns None synchronously.
        let pos = point(px(10.0), px(10.0));
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
        })
        .unwrap();
        assert!(
            session.hovered_link().is_none(),
            "first hover must not block on Git config discovery"
        );

        // Without another mouse move, completing background tasks must refresh
        // the hover underline automatically.
        cx.run_until_parked();
        assert_eq!(
            session.hovered_link().map(|link| link.url),
            Some("https://github.com/acme/widgets/issues/12".into()),
            "first Ctrl+hover must underline #12 once background lookup finishes"
        );
        session.kill();

        // If Ctrl is released before the lookup finishes, no stale underline appears.
        let pane2 = Uuid::new_v4();
        let window2 = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(quiet_spec(&root), (40, 12)).expect("spawn");
            let view = TerminalView::new(launch, pane2, Instant::now(), window, cx);
            let focus = gpui::Focusable::focus_handle(&view, cx);
            window.focus(&focus, cx);
            view
        });
        let handle2: gpui::AnyWindowHandle = window2.into();
        let view2 = window2.entity(&cx).unwrap();
        let session2 = view2.read_with(&cx, |v, _| v.session().clone());
        session2.process_output(b"\x1b[2J\x1b[H#12");
        cx.update_window(handle2, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.update_window(handle2, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: Modifiers::secondary_key(cx),
                    capslock: gpui::Capslock::default(),
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: Modifiers::none(),
                    capslock: gpui::Capslock::default(),
                }),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            session2.hovered_link().is_none(),
            "releasing Ctrl before lookup completes must not paint a stale underline"
        );

        session2.kill();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The address that a click would open, at `column` of the first row of `screen`.
    fn address_at(screen: &str, column: usize) -> Option<String> {
        link_on(screen, column, 0).map(|hit| hit.url)
    }

    /// The link at `column` of row `row` of `screen`, which is 60 columns wide.
    fn link_on(screen: &str, column: usize, row: usize) -> Option<crate::session::HoveredLink> {
        let cx = TestAppContext::single();
        let executor = cx.background_executor.clone();
        let spec = quiet_spec(&std::env::temp_dir());
        let (session, _receiver) = TerminalSession::spawn(spec, 60, 6).expect("spawn");
        let drawn = format!("\x1b[2J\x1b[H{}", screen.replace('\n', "\r\n"));
        session.process_output(drawn.as_bytes());
        let cell = px(10.0);
        let pointer = point(cell * (column as f32 + 0.5), cell * (row as f32 + 0.5));
        let scope = LinkScope::WithIssues;
        let hit = link_at(&session, pointer, cell, cell, 60, 6, scope, &executor);
        session.kill();
        hit
    }

    /// `text` as a link to `address`, as a program prints it.
    fn hyperlink(address: &str, text: &str) -> String {
        format!("\x1b]8;;{address}\x07{text}\x1b]8;;\x07")
    }

    /// What "Copy link text" takes from `screen`, wherever in the link it's asked: at each of `at`,
    /// as (column, row).
    fn assert_link_text(screen: &str, at: &[(usize, usize)], text: &str) {
        for &(column, row) in at {
            let found = link_on(screen, column, row).map(|link| link.text);
            assert_eq!(
                found.as_deref(),
                Some(text),
                "at {column}, {row} of {screen:?}"
            );
        }
    }

    #[test]
    fn a_links_text_has_no_gaps_after_wide_characters() {
        let screen = hyperlink("https://example.com/a", "日本語 ガイド");
        assert_link_text(&screen, &[(0, 0), (8, 0)], "日本語 ガイド");
        let screen = "[日本語 ガイド](https://example.com/a)";
        assert_link_text(screen, &[(1, 0), (8, 0)], "日本語 ガイド");
        // The last column is too narrow for the next character, which goes to the next row.
        let link = hyperlink("https://example.com/a", "日本語");
        let screen = format!("{}{link}", "x".repeat(57));
        assert_link_text(&screen, &[(57, 0), (0, 1)], "日本語");
    }

    #[test]
    fn a_links_text_goes_on_where_a_program_wrapped_it() {
        let part = |text| hyperlink("https://example.com/a", text);
        let screen = format!("see {}\n  {} now", part("Read the"), part("guide"));
        assert_link_text(&screen, &[(5, 0), (3, 1)], "Read the guide");
        // Without ending the link at the end of the row.
        let screen = format!("see {}", part("Read the \n  guide"));
        assert_link_text(&screen, &[(5, 0), (3, 1)], "Read the guide");
        let screen = "see [Read the\nguide](https://example.com/a)";
        assert_link_text(screen, &[(5, 0), (1, 1)], "Read the guide");
        // In a frame.
        let screen = format!(
            "│ {:<56} │\n│ {:<56} │",
            "[Read the", "guide](https://example.com/a)"
        );
        assert_link_text(&screen, &[(4, 0), (3, 1)], "Read the guide");
        // A path that didn't fit was cut inside a word.
        let start = format!("crates/{}/", "a".repeat(50));
        let screen = format!("{}\n{}", part(&start), part("src/app.rs"));
        assert_link_text(&screen, &[(5, 0), (3, 1)], &format!("{start}src/app.rs"));
    }

    #[test]
    fn a_links_text_leaves_out_other_links_to_the_same_address() {
        let link = hyperlink("https://example.com/a", "page");
        // Two in a table, or beside a line to another tmux pane.
        let screen = format!("1 {link} new\n2 {link} old");
        assert_link_text(&screen, &[(3, 0), (3, 1)], "page");
        let screen = format!("{link} │ left\n{link} │ right");
        assert_link_text(&screen, &[(1, 0), (1, 1)], "page");
    }

    #[test]
    fn a_rows_links_are_found_for_a_viewer_elsewhere() {
        let cx = TestAppContext::single();
        let executor = cx.background_executor.clone();
        let root = std::env::temp_dir().join(format!("muxel-links-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("notes.md"), "").unwrap();
        let (session, _receiver) = TerminalSession::spawn(quiet_spec(&root), 60, 6).expect("spawn");
        let text = "see http://localhost:3000/a 日本 notes.md:12";
        session.process_output(format!("\x1b[2J\x1b[H{text}\r\n").as_bytes());
        let found = links_in_row(&session, 0, text, &executor);
        let columns: Vec<_> = found.iter().map(|link| (link.start, link.end)).collect();
        assert_eq!(columns, [(4, 27), (33, 44)]);
        assert_eq!(found[0].url, "http://localhost:3000/a");
        assert!(found[1].url.starts_with("file://") && found[1].url.ends_with("notes.md#L12"));
        // Something else was printed there since, or there is no such row.
        assert!(links_in_row(&session, 0, "see something else", &executor).is_empty());
        for line in [-1, 6, i32::MAX, i32::MIN] {
            assert!(links_in_row(&session, line, "", &executor).is_empty());
        }
        session.kill();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_address_ends_at_the_line_to_the_next_tmux_pane() {
        let screen = "see https://example.com/page│secret notes\n\
                      left                        │right";
        assert_eq!(
            address_at(screen, 6).as_deref(),
            Some("https://example.com/page")
        );
    }

    #[test]
    fn a_markdown_address_ends_at_the_line_to_the_next_tmux_pane() {
        let screen = "see [page](https://example.com/page│secret)\n\
                      left                               │right";
        assert_eq!(
            address_at(screen, 14).as_deref(),
            Some("https://example.com/page")
        );
    }

    /// The bracket that ends the link can be the other pane's. Some agents print a label with its
    /// brackets, and some without.
    #[test]
    fn a_links_label_opens_nothing_that_goes_on_in_the_next_tmux_pane() {
        for label in ["[page]", "page "] {
            let screen = format!(
                "see {label}(https://example.com/page│secret)\n\
                 left                              │right"
            );
            assert_eq!(address_at(&screen, 6), None, "{label}");
        }
    }

    #[test]
    fn an_address_near_the_right_edge_takes_in_no_row_of_the_left_tmux_pane() {
        let screen = "left                          │ https://example.com/page\n\
                      secret notes                  │ right";
        assert_eq!(
            address_at(screen, 35).as_deref(),
            Some("https://example.com/page")
        );
    }

    #[test]
    fn an_address_ends_above_the_line_to_the_tmux_pane_below() {
        let address = format!("https://example.com/{}", "a".repeat(36));
        let screen = format!("{address}\n{}\nsecret notes", "─".repeat(60));
        assert_eq!(address_at(&screen, 6), Some(address));
    }

    /// A frame's border is no line between two panes, and is taken off before the rows are joined.
    #[test]
    fn a_markdown_link_that_wraps_in_a_frame_stays_whole() {
        let start = format!("https://example.com/{}", "a".repeat(29));
        let screen = format!("│ [page]({start} │\n│ {:<56} │", "/tail)");
        for column in [4, 20] {
            assert_eq!(address_at(&screen, column), Some(format!("{start}/tail")));
        }
    }

    /// Nothing is beside it, so the next row is its own.
    #[test]
    fn an_address_that_wraps_near_the_right_edge_stays_whole() {
        let address = format!("https://example.com/{}", "a".repeat(36));
        let screen = format!("{address}\n/tail");
        assert_eq!(address_at(&screen, 6), Some(format!("{address}/tail")));
    }

    #[test]
    fn middle_click_and_right_click_ignore_issue_numbers() {
        use crate::TerminalLaunch;
        use crate::view::{OpenLink, OpenLinkBackground, TerminalMouseMode, TerminalView};
        use gpui::{
            AppContext as _, ClipboardItem, Context, Entity, InteractiveElement, IntoElement,
            Modifiers, MouseButton, ParentElement, Render, Styled, VisualTestContext, Window, div,
        };
        use parking_lot::Mutex;
        use std::time::Instant;

        struct Host {
            view: Entity<TerminalView>,
            opened: Arc<Mutex<Vec<String>>>,
            opened_bg: Arc<Mutex<Vec<String>>>,
        }

        impl Render for Host {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let opened = self.opened.clone();
                let opened_bg = self.opened_bg.clone();
                div()
                    .size_full()
                    .on_action(move |action: &OpenLink, _, _| {
                        opened.lock().push(action.url.clone());
                    })
                    .on_action(move |action: &OpenLinkBackground, _, _| {
                        opened_bg.lock().push(action.url.clone());
                    })
                    .child(self.view.clone())
            }
        }

        let root = issue_repo_dir("click-scope");
        let mut cx = TestAppContext::single();
        let opened = Arc::new(Mutex::new(Vec::<String>::new()));
        let opened_bg = Arc::new(Mutex::new(Vec::<String>::new()));
        let pane = Uuid::new_v4();
        let window = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(quiet_spec(&root), (40, 12)).expect("spawn");
            let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
            Host {
                view,
                opened: opened.clone(),
                opened_bg: opened_bg.clone(),
            }
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.read_with(&cx, |host, _| host.view.clone()).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());
        session.process_output(b"\x1b[2J\x1b[H#12");
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();

        let pos = point(px(10.0), px(10.0));
        // Warm the background GitHub lookup via Ctrl+hover.
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(pos, None, cx.read(Modifiers::secondary_key));
        }
        cx.run_until_parked();
        assert_eq!(
            session.hovered_link().map(|link| link.url),
            Some("https://github.com/acme/widgets/issues/12".into())
        );

        // 1. Ctrl/Cmd+left-click opens the issue link.
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_down(pos, MouseButton::Left, cx.read(Modifiers::secondary_key));
            visual.simulate_mouse_up(pos, MouseButton::Left, cx.read(Modifiers::secondary_key));
        }
        assert_eq!(
            opened.lock().as_slice(),
            ["https://github.com/acme/widgets/issues/12"]
        );

        // 2. Plain middle-click on `#12` does NOT open an issue link.
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_down(pos, MouseButton::Middle, Modifiers::none());
            visual.simulate_mouse_up(pos, MouseButton::Middle, Modifiers::none());
        }
        assert!(
            opened_bg.lock().is_empty(),
            "plain middle-click on #12 must not open a GitHub issue"
        );

        // 3. Right-click context menu (`link_at_pointer`) ignores `#12`.
        assert_eq!(
            view.read_with(&cx, |v, cx| v.link_at_pointer(cx)),
            None,
            "right-click menu must not treat #12 as a link"
        );

        // 4. Right-click in CopyPaste mode still pastes on `#12`.
        cx.write_to_clipboard(ClipboardItem::new_string("pasted".into()));
        view.update(&mut cx, |v, cx| {
            v.set_mouse_mode(TerminalMouseMode::CopyPaste);
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        let rev_before_paste = session.input_rev();
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(pos, None, Modifiers::none());
            visual.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
        }
        assert!(
            session.input_rev() > rev_before_paste,
            "right-click on #12 in CopyPaste mode must still paste"
        );

        // 5. Right-click with mouse reporting enabled still reaches the PTY program.
        session.process_output(b"\x1b[?1000h");
        assert!(session.mouse_reporting());
        let rev_before_report = session.input_rev();
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
        }
        assert!(
            session.mouse_press_pending() == Some(2) && session.input_rev() > rev_before_report,
            "right-click on #12 must still reach a mouse-reporting program"
        );

        session.kill();
        let _ = std::fs::remove_dir_all(&root);
    }

    fn remote_spec(
        remote_cwd: &str,
        os: muxel_core::RemoteOs,
        probe: impl Fn(&str) -> Option<bool> + Send + Sync + 'static,
    ) -> CommandSpec {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(not(windows))]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        spec.with_remote_cwd(remote_cwd, os)
            .with_remote_file_probe(crate::RemoteFileProbe::new(probe))
    }

    #[test]
    fn remote_terminal_recognizes_explicit_file_links_and_probed_paths() {
        use crate::TerminalLaunch;
        use crate::view::{OpenLink, OpenLinkBackground, TerminalView};
        use gpui::{
            AppContext as _, Context, Entity, InteractiveElement, IntoElement, Modifiers,
            MouseButton, MouseMoveEvent, ParentElement, PlatformInput, Render, Styled,
            VisualTestContext, Window, div,
        };
        use muxel_core::RemoteOs;
        use parking_lot::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;

        struct Host {
            view: Entity<TerminalView>,
            opened: Arc<Mutex<Vec<String>>>,
            opened_bg: Arc<Mutex<Vec<String>>>,
        }

        impl Render for Host {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let opened = self.opened.clone();
                let opened_bg = self.opened_bg.clone();
                div()
                    .size_full()
                    .on_action(move |action: &OpenLink, _, _| {
                        opened.lock().push(action.url.clone());
                    })
                    .on_action(move |action: &OpenLinkBackground, _, _| {
                        opened_bg.lock().push(action.url.clone());
                    })
                    .child(self.view.clone())
            }
        }

        let probe_calls = Arc::new(AtomicUsize::new(0));
        let calls_for_probe = probe_calls.clone();
        let spec = remote_spec("/srv/app", RemoteOs::Unix, move |path| {
            calls_for_probe.fetch_add(1, Ordering::SeqCst);
            Some(matches!(path, "/srv/app/src/app.rs" | "/srv/app/fast.rs"))
        });

        let mut cx = TestAppContext::single();
        let opened = Arc::new(Mutex::new(Vec::<String>::new()));
        let opened_bg = Arc::new(Mutex::new(Vec::<String>::new()));
        let pane = Uuid::new_v4();
        let window = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 12)).expect("spawn");
            let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
            Host {
                view,
                opened: opened.clone(),
                opened_bg: opened_bg.clone(),
            }
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.read_with(&cx, |host, _| host.view.clone()).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());
        assert!(session.cwd().is_none());

        // Row 0: explicit Markdown file:/// link (immediate, zero SSH probe)
        // Row 1: plain remote path with :line:col (uses background SSH probe)
        // Row 2: non-existent prose token + arr[i](arg) (must never link)
        // Row 3: fast-click remote path (clicked before hover finishes)
        // Row 4: OSC 8 bare relative path (explicit hyperlink, immediate)
        // Row 5: unsafe UNC file:// URI (must be refused)
        session.process_output(
            b"\x1b[2J\x1b[H\
            [report](file:///srv/app/report.html#top)\r\n\
            see src/app.rs:42:7 here\r\n\
            use arr[i](arg) or missing/file.rs\r\n\
            check fast.rs:9 now\r\n\
            open \x1b]8;;docs/plan.md#L3\x07plan\x1b]8;;\x07\r\n\
            bad file://evil/share/secret.txt",
        );
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();

        // Read actual painted cell dimensions and origin inset.
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(point(px(20.0), px(20.0)), None, Modifiers::none());
        }
        let hit = session.pointer_hit().expect("pointer hit recorded");
        let origin_x = 20.0 - hit.local_x;
        let origin_y = 20.0 - hit.local_y;
        let at_cell = |col: usize, row: usize| {
            point(
                px(origin_x + (col as f32 + 0.5) * hit.cell_width),
                px(origin_y + (row as f32 + 0.5) * hit.line_height),
            )
        };

        // 1. Explicit Markdown `file:///` link underlines and middle-/right-clicks
        // immediately without invoking the remote probe.
        let md_pos = at_cell(2, 0);
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: md_pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
        })
        .unwrap();
        assert_eq!(
            session.hovered_link().map(|l| l.url),
            Some("file:///srv/app/report.html#top".into())
        );
        assert_eq!(
            probe_calls.load(Ordering::SeqCst),
            0,
            "explicit file:// link must not wait on SSH probe"
        );
        assert_eq!(
            view.read_with(&cx, |v, cx| v.link_at_pointer(cx)),
            Some(crate::TerminalLink {
                url: "file:///srv/app/report.html#top".into(),
                text: "report".into(),
            })
        );
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_down(md_pos, MouseButton::Middle, Modifiers::none());
            visual.simulate_mouse_up(md_pos, MouseButton::Middle, Modifiers::none());
        }
        assert_eq!(
            opened_bg.lock().as_slice(),
            ["file:///srv/app/report.html#top"]
        );

        // 2. Plain remote path `src/app.rs:42:7`: first Ctrl+hover starts the
        // background probe without blocking; once it completes, the underline
        // appears automatically with no second mouse move.
        let path_pos = at_cell(7, 1);
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: path_pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
        })
        .unwrap();
        assert!(
            session.hovered_link().is_none(),
            "uncached remote plain path must not block UI thread"
        );
        cx.run_until_parked();
        assert_eq!(
            session.hovered_link().map(|l| l.url),
            Some("file:///srv/app/src/app.rs#L42C7".into()),
            "completed remote probe must underline without another mouse move"
        );
        assert_eq!(
            view.read_with(&cx, |v, cx| v.link_at_pointer(cx)),
            Some(crate::TerminalLink {
                url: "file:///srv/app/src/app.rs#L42C7".into(),
                text: "src/app.rs:42:7".into(),
            })
        );

        // 3. `arr[i](arg)` and `missing/file.rs` do not underline or open.
        for col in [8, 22] {
            let pos = at_cell(col, 2);
            cx.update_window(handle, |_, window, cx| {
                let _ = window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: pos,
                        pressed_button: None,
                        modifiers: Modifiers::secondary_key(cx),
                    }),
                    cx,
                );
            })
            .unwrap();
            cx.run_until_parked();
            assert!(
                session.hovered_link().is_none(),
                "non-existent remote token at col {col} must not link"
            );
        }

        // 4. Fast Ctrl+click on an uncached existing path (`fast.rs:9`) probes
        // in the background and dispatches OpenLink once confirmed.
        let fast_pos = at_cell(8, 3);
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_down(
                fast_pos,
                MouseButton::Left,
                cx.read(Modifiers::secondary_key),
            );
            visual.simulate_mouse_up(
                fast_pos,
                MouseButton::Left,
                cx.read(Modifiers::secondary_key),
            );
        }
        cx.run_until_parked();
        assert_eq!(opened.lock().as_slice(), ["file:///srv/app/fast.rs#L9"]);

        // 5. OSC 8 bare relative path resolves immediately against remote_cwd.
        let osc_pos = at_cell(6, 4);
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: osc_pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
        })
        .unwrap();
        assert_eq!(
            session.hovered_link().map(|l| l.url),
            Some("file:///srv/app/docs/plan.md#L3".into())
        );

        // 6. Foreign-host / UNC file:// URI is refused on remote sessions.
        let bad_pos = at_cell(10, 5);
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: bad_pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
        })
        .unwrap();
        assert!(session.hovered_link().is_none());

        session.kill();
    }

    #[test]
    fn releasing_ctrl_before_remote_probe_completes_leaves_no_stale_underline() {
        use crate::TerminalLaunch;
        use crate::view::TerminalView;
        use gpui::{
            AppContext as _, Modifiers, ModifiersChangedEvent, MouseMoveEvent, PlatformInput,
            VisualTestContext,
        };
        use muxel_core::RemoteOs;
        use std::time::Instant;

        let probed = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let probed_for_cb = probed.clone();
        let spec = remote_spec("C:/dev/repo", RemoteOs::Windows, move |path| {
            probed_for_cb.lock().push(path.to_string());
            Some(path == "C:/dev/repo/src/lib.rs")
        });
        let mut cx = TestAppContext::single();
        let pane = Uuid::new_v4();
        let window = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 12)).expect("spawn");
            let view = TerminalView::new(launch, pane, Instant::now(), window, cx);
            let focus = gpui::Focusable::focus_handle(&view, cx);
            window.focus(&focus, cx);
            view
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.entity(&cx).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());
        session.process_output(b"\x1b[2J\x1b[Hsee src\\lib.rs:10 here");
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();

        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(point(px(20.0), px(20.0)), None, Modifiers::none());
        }
        let hit = session.pointer_hit().expect("pointer hit recorded");
        let origin_x = 20.0 - hit.local_x;
        let origin_y = 20.0 - hit.local_y;
        let pos = point(
            px(origin_x + 7.5 * hit.cell_width),
            px(origin_y + 0.5 * hit.line_height),
        );
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: Modifiers::secondary_key(cx),
                    capslock: gpui::Capslock::default(),
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Modifiers::secondary_key(cx),
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: Modifiers::none(),
                    capslock: gpui::Capslock::default(),
                }),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            probed.lock().as_slice(),
            ["C:/dev/repo/src/lib.rs"],
            "the background remote probe must have checked the resolved Windows path"
        );
        assert!(
            !session.hover_modifiers_active(),
            "ModifiersChanged(none) must clear hover_modifiers_active"
        );
        assert!(
            session.hovered_link().is_none(),
            "releasing Ctrl before remote probe completes must not leave a stale underline"
        );

        // Pressing Ctrl again over the cached Windows remote path underlines immediately.
        cx.update_window(handle, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: Modifiers::secondary_key(cx),
                    capslock: gpui::Capslock::default(),
                }),
                cx,
            );
        })
        .unwrap();
        assert!(
            session.hover_modifiers_active(),
            "ModifiersChanged(secondary) must re-activate hover modifiers"
        );
        assert_eq!(
            session.hovered_link().map(|l| l.url),
            Some("file:///C:/dev/repo/src/lib.rs#L10".into())
        );
        assert_eq!(
            probed.lock().len(),
            1,
            "second hover must reuse the cached remote probe result"
        );

        session.kill();
    }

    #[test]
    fn link_at_pointer_reports_visible_link_text_for_hyperlinks_and_file_urls() {
        use crate::TerminalLaunch;
        use crate::view::{TerminalLink, TerminalView};
        use gpui::{AppContext as _, Modifiers, VisualTestContext};
        use std::time::Instant;

        let root = std::env::temp_dir().join(format!("muxel-link-text-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("notes.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let file_url = crate::links::file_uri(&file);

        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        )
        .with_cwd(root.to_string_lossy().into_owned());
        #[cfg(not(windows))]
        let spec =
            CommandSpec::program("/bin/cat", vec![]).with_cwd(root.to_string_lossy().into_owned());

        let mut cx = TestAppContext::single();
        let pane = Uuid::new_v4();
        let window = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 12)).expect("spawn");
            TerminalView::new(launch, pane, Instant::now(), window, cx)
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.entity(&cx).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());

        // Draw once first, so the pointer finds the terminal.
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(point(px(20.0), px(20.0)), None, Modifiers::none());
        }
        let hit = session.pointer_hit().expect("pointer hit recorded");
        // Not the pointer's column count: that is the size the grid is about to be given.
        let cols = usize::from(session.size().0);
        assert!(cols >= 20, "unexpectedly narrow grid: {cols}");
        let pad_len = cols.saturating_sub(10);
        let pad = "a".repeat(pad_len);
        let wrapped_text = format!("start_{pad}_end");

        // Row 0: OSC 8 web hyperlink with custom label
        // Row 1: OSC 8 file:// hyperlink with custom label
        // Row 2: plain file:// URL (followed by a word so TUI hard-wrap doesn't join the next
        // line). It takes more rows where the temp folder's path is long, as on macOS.
        // Then: plain https:// URL
        // Then: plain relative file path with line suffix
        // Last two: soft-wrapped OSC 8 hyperlink spanning two rows
        let plain_file = format!("{file_url} ok");
        let below = 2 + plain_file.chars().count().div_ceil(cols);
        let screen = format!(
            "\x1b[2J\x1b[H\
             \x1b]8;;https://example.com/docs\x07Example Docs\x1b]8;;\x07\r\n\
             \x1b]8;;{file_url}\x07My Notes\x1b]8;;\x07\r\n\
             {plain_file}\r\n\
             https://example.com/plain\r\n\
             see notes.txt:12 here\r\n\
             prefix \x1b]8;;https://example.com/wrap\x07{wrapped_text}\x1b]8;;\x07"
        );
        session.process_output(screen.as_bytes());
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();

        let origin_x = 20.0 - hit.local_x;
        let origin_y = 20.0 - hit.local_y;
        let at_cell = |col: usize, row: usize| {
            point(
                px(origin_x + (col as f32 + 0.5) * hit.cell_width),
                px(origin_y + (row as f32 + 0.5) * hit.line_height),
            )
        };
        let link_at_cell = |cx: &mut TestAppContext, col: usize, row: usize| {
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.simulate_mouse_move(at_cell(col, row), None, Modifiers::none());
            drop(visual);
            view.read_with(cx, |v, cx| v.link_at_pointer(cx))
        };

        assert_eq!(
            link_at_cell(&mut cx, 3, 0),
            Some(TerminalLink {
                url: "https://example.com/docs".into(),
                text: "Example Docs".into(),
            })
        );
        assert_eq!(
            link_at_cell(&mut cx, 3, 1),
            Some(TerminalLink {
                url: file_url.clone(),
                text: "My Notes".into(),
            })
        );
        assert_eq!(
            link_at_cell(&mut cx, 10, 2),
            Some(TerminalLink {
                url: file_url.clone(),
                text: file_url.clone(),
            })
        );
        assert_eq!(
            link_at_cell(&mut cx, 10, below),
            Some(TerminalLink {
                url: "https://example.com/plain".into(),
                text: "https://example.com/plain".into(),
            })
        );
        assert_eq!(
            link_at_cell(&mut cx, 6, below + 1),
            Some(TerminalLink {
                url: format!("{file_url}#L12"),
                text: "notes.txt:12".into(),
            })
        );
        // Wrapped OSC 8 link should return its full visible text from either row.
        assert_eq!(
            link_at_cell(&mut cx, 10, below + 2),
            Some(TerminalLink {
                url: "https://example.com/wrap".into(),
                text: wrapped_text.clone(),
            })
        );
        assert_eq!(
            link_at_cell(&mut cx, 2, below + 3),
            Some(TerminalLink {
                url: "https://example.com/wrap".into(),
                text: wrapped_text,
            })
        );

        session.kill();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn right_click_with_selection_in_copy_paste_mode_copies_even_over_a_link() {
        use crate::TerminalLaunch;
        use crate::view::{TerminalMouseMode, TerminalView};
        use gpui::{AppContext as _, ClipboardItem, Modifiers, MouseButton, VisualTestContext};
        use std::time::Instant;

        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(not(windows))]
        let spec = CommandSpec::program("/bin/cat", vec![]);

        let mut cx = TestAppContext::single();
        let pane = Uuid::new_v4();
        let window = cx.add_window(|window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 10)).expect("spawn");
            TerminalView::new(launch, pane, Instant::now(), window, cx)
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.entity(&cx).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());

        session.process_output(
            b"\x1b[2J\x1b[Hvisit \x1b]8;;https://example.com\x07Example\x1b]8;;\x07 now",
        );
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();

        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(point(px(20.0), px(20.0)), None, Modifiers::none());
        }
        let hit = session.pointer_hit().expect("pointer hit recorded");
        let origin_x = 20.0 - hit.local_x;
        let origin_y = 20.0 - hit.local_y;
        let at_cell = |col: usize, row: usize| {
            point(
                px(origin_x + (col as f32 + 0.5) * hit.cell_width),
                px(origin_y + (row as f32 + 0.5) * hit.line_height),
            )
        };
        let drag_select = |cx: &mut TestAppContext, modifiers: Modifiers| {
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.simulate_mouse_down(at_cell(0, 0), MouseButton::Left, modifiers);
            visual.simulate_mouse_move(at_cell(12, 0), Some(MouseButton::Left), modifiers);
            visual.simulate_mouse_up(at_cell(12, 0), MouseButton::Left, modifiers);
        };

        // 1. CopyPaste mode (default): highlight across the link, then right-click
        // on the link. It must copy, clear selection, and mark right_click_copied.
        cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
        drag_select(&mut cx, Modifiers::none());
        let expected = session.selection_to_string().expect("selection active");
        assert!(expected.contains("Example"), "selected {expected:?}");
        let rev_before = session.input_rev();
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(at_cell(8, 0), None, Modifiers::none());
            visual.simulate_mouse_down(at_cell(8, 0), MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(at_cell(8, 0), MouseButton::Right, Modifiers::none());
        }
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some(expected.clone())
        );
        assert!(
            session.selection_to_string().is_none(),
            "selection must clear after right-click copy"
        );
        assert!(
            view.read_with(&cx, |v, _| v.take_right_click_copied()),
            "must signal context menu to stay closed"
        );
        assert!(
            !view.read_with(&cx, |v, _| v.take_right_click_copied()),
            "right_click_copied flag must reset after take"
        );
        assert_eq!(
            session.input_rev(),
            rev_before,
            "right-click copy must not paste into the PTY"
        );

        // 2. Without a selection, right-clicking the link leaves right_click_copied
        // false (allowing the link menu) and does not paste.
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(at_cell(8, 0), None, Modifiers::none());
            visual.simulate_mouse_down(at_cell(8, 0), MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(at_cell(8, 0), MouseButton::Right, Modifiers::none());
        }
        assert!(
            !view.read_with(&cx, |v, _| v.take_right_click_copied()),
            "right-clicking a link without selection must allow the link menu"
        );
        assert_eq!(
            session.input_rev(),
            rev_before,
            "right-clicking a link without selection must not paste"
        );

        // 3. With mouse reporting active, Shift+drag creates a local selection;
        // right-clicking copies it without forwarding the click to the PTY.
        session.process_output(b"\x1b[?1000h");
        assert!(session.mouse_reporting());
        cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
        drag_select(&mut cx, Modifiers::shift());
        assert!(session.selection_to_string().is_some());
        let rev_before_mouse_report = session.input_rev();
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(at_cell(8, 0), None, Modifiers::none());
            visual.simulate_mouse_down(at_cell(8, 0), MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(at_cell(8, 0), MouseButton::Right, Modifiers::none());
        }
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some(expected)
        );
        assert!(view.read_with(&cx, |v, _| v.take_right_click_copied()));
        assert_eq!(
            session.input_rev(),
            rev_before_mouse_report,
            "right-click copy must not forward a mouse press to the PTY"
        );

        // 4. RightClickMenu mode keeps its Copy/Paste menu even with a selection.
        session.process_output(b"\x1b[?1000l");
        view.update(&mut cx, |v, cx| {
            v.set_mouse_mode(TerminalMouseMode::RightClickMenu);
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.write_to_clipboard(ClipboardItem::new_string("unchanged".into()));
        drag_select(&mut cx, Modifiers::none());
        assert!(session.selection_to_string().is_some());
        {
            let mut visual = VisualTestContext::from_window(handle, &cx);
            visual.simulate_mouse_move(at_cell(8, 0), None, Modifiers::none());
            visual.simulate_mouse_down(at_cell(8, 0), MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(at_cell(8, 0), MouseButton::Right, Modifiers::none());
        }
        assert!(
            !view.read_with(&cx, |v, _| v.take_right_click_copied()),
            "RightClickMenu mode must not suppress its context menu"
        );
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some("unchanged".into())
        );

        session.kill();
    }

    /// As any other press in it does.
    #[test]
    fn a_right_click_that_copies_still_focuses_the_pane() {
        use crate::TerminalLaunch;
        use crate::view::TerminalView;
        use gpui::{Focusable as _, Modifiers, MouseButton, VisualTestContext};
        use std::time::Instant;

        let mut cx = TestAppContext::single();
        let window = cx.add_window(|window, cx| {
            let spec = quiet_spec(&std::env::temp_dir());
            let launch = TerminalLaunch::spawn(spec, (80, 10)).expect("spawn");
            TerminalView::new(launch, Uuid::new_v4(), Instant::now(), window, cx)
        });
        let handle: gpui::AnyWindowHandle = window.into();
        let view = window.entity(&cx).unwrap();
        let session = view.read_with(&cx, |v, _| v.session().clone());
        let mut visual = VisualTestContext::from_window(handle, &cx);
        session.process_output(b"\x1b[2J\x1b[Hsome words here");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let (from, to) = (point(px(12.0), px(12.0)), point(px(90.0), px(12.0)));
        let none = Modifiers::none();
        visual.simulate_mouse_down(from, MouseButton::Left, none);
        visual.simulate_mouse_move(to, Some(MouseButton::Left), none);
        visual.simulate_mouse_up(to, MouseButton::Left, none);
        let selected = session.selection_to_string().expect("selected");

        // You went on somewhere else meanwhile.
        visual.update(|window, cx| window.blur(cx));
        visual.simulate_mouse_down(from, MouseButton::Right, none);
        visual.simulate_mouse_up(from, MouseButton::Right, none);
        let copied = visual.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied, Some(selected));
        let focus = view.read_with(&visual.cx, |v, cx| v.focus_handle(cx));
        assert!(visual.update(|window, _| focus.is_focused(window)));
        session.kill();
    }

    #[test]
    fn linux_mono_font_prefers_source_code_pro_then_falls_back() {
        use super::select_linux_mono_font;

        assert_eq!(
            select_linux_mono_font(|f| matches!(f, "Source Code Pro" | "DejaVu Sans Mono")),
            "Source Code Pro"
        );
        assert_eq!(
            select_linux_mono_font(|f| matches!(f, "DejaVu Sans Mono" | "Liberation Mono")),
            "DejaVu Sans Mono"
        );
        assert_eq!(
            select_linux_mono_font(|f| f == "Liberation Mono"),
            "Liberation Mono"
        );
        assert_eq!(
            select_linux_mono_font(|f| f == "Noto Sans Mono"),
            "Noto Sans Mono"
        );
        assert_eq!(select_linux_mono_font(|_| false), "DejaVu Sans Mono");
    }
}
