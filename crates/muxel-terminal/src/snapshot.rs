//! The live screen written out as the escape sequences that draw it again.
//!
//! Another viewer of a terminal (the web panel) has an emulator of its own and
//! joins while the program is running, so it needs everything the program has
//! done so far: both screens with their scrollback, the cursors, the modes, the
//! scroll region, the tab stops and the character sets. [`write_screen`] turns
//! that into bytes which bring an emulator of the same size, straight after a
//! reset, to the same state. From then on it can read what the program prints.
//!
//! alacritty keeps some of that state private. [`probe`] reads it by moving the
//! cursor the way a program would, and puts everything back.

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Cursor, Dimensions, Grid, GridCell, Row};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape, Handler, NamedColor, NamedPrivateMode, PrivateMode,
    StandardCharset,
};
use std::fmt::Write as _;

/// No colours, no link and ASCII in both character sets.
const PLAIN: &str = "\x1b[m\x1b]8;;\x1b\\\x1b(B\x1b)B\x0f";

/// What alacritty doesn't show from outside.
struct Hidden {
    /// The scroll region's first and last row, counted from 0.
    region: (usize, usize),
    /// The columns a tab stops at.
    tabs: Vec<usize>,
    /// Whether text goes through the character set in G1 rather than in G0.
    shifted_out: bool,
}

/// Bytes that bring an emulator of `term`'s size to `term`'s state, with up to
/// `scrollback` rows of history. `term` is left as it was, apart from its damage.
pub(crate) fn write_screen<T: EventListener>(term: &mut Term<T>, scrollback: usize) -> Vec<u8> {
    let hidden = probe(term);
    let mode = *term.mode();
    let mut out = String::with_capacity(64 * 1024);
    out.push_str("\x1bc");

    if mode.contains(TermMode::ALT_SCREEN) {
        with_primary(term, |primary| {
            write_grid(&mut out, primary, scrollback);
            write_cursor(&mut out, &primary.cursor, 0, primary);
        });
        // This saves the cursor with its colours, and fills the alternate screen
        // with them.
        out.push_str("\x1b[?1049h");
        out.push_str(PLAIN);
        out.push_str("\x1b[2J\x1b[H");
    } else {
        let alternate = cleared_alternate(term);
        if alternate.saved_cursor != Cursor::default() {
            out.push_str("\x1b[?1049h");
            write_saved_cursor(&mut out, &alternate);
            out.push_str("\x1b[?1049l");
            out.push_str(PLAIN);
        }
    }
    let grid = term.grid();
    write_grid(&mut out, grid, scrollback);
    write_saved_cursor(&mut out, grid);

    // Tab stops are set at the cursor, so before the cursor is.
    let columns = grid.columns();
    if hidden.tabs != default_tabs(columns) {
        out.push_str("\x1b[3g");
        for column in &hidden.tabs {
            let _ = write!(out, "\x1b[1;{}H\x1bH", column + 1);
        }
    }
    let whole = (0, grid.screen_lines().saturating_sub(1));
    if hidden.region != whole {
        let (top, bottom) = hidden.region;
        let _ = write!(out, "\x1b[{};{}r", top + 1, bottom + 1);
    }

    let mut top = 0;
    if mode.contains(TermMode::ORIGIN) {
        // Rows count from the scroll region from here on.
        out.push_str("\x1b[?6h");
        top = hidden.region.0;
    }
    write_cursor(&mut out, &grid.cursor, top, grid);
    if hidden.shifted_out {
        out.push('\x0e');
    }
    write_modes(&mut out, term);
    out.into_bytes()
}

/// Run `read` on the primary screen while the alternate one is shown.
/// `swap_alt` is the only way to it, and clears the alternate screen on the way
/// back, so that is kept aside.
pub(crate) fn with_primary<T: EventListener>(term: &mut Term<T>, read: impl FnOnce(&Grid<Cell>)) {
    let shown = term.grid().clone();
    let selection = term.selection.take();
    term.swap_alt();
    read(term.grid());
    term.swap_alt();
    *term.grid_mut() = shown;
    term.selection = selection;
}

/// The alternate screen as a program finds it that turns to it now: empty, but with
/// the cursor that was last saved on it. The primary screen has to be shown.
fn cleared_alternate<T: EventListener>(term: &mut Term<T>) -> Grid<Cell> {
    // Turning to the alternate screen forgets the primary one's.
    let kept = term.grid().saved_cursor.clone();
    let selection = term.selection.take();
    term.swap_alt();
    let alternate = term.grid().clone();
    term.swap_alt();
    term.grid_mut().saved_cursor = kept;
    term.selection = selection;
    alternate
}

fn probe<T: EventListener>(term: &mut Term<T>) -> Hidden {
    let cursor = term.grid().cursor.clone();
    let origin = term.mode().contains(TermMode::ORIGIN);
    let insert = term.mode().contains(TermMode::INSERT);

    if !origin {
        term.set_private_mode(PrivateMode::Named(NamedPrivateMode::Origin));
    }
    term.goto(0, 0);
    let top = term.grid().cursor.point.line.0.max(0) as usize;
    term.goto(i32::from(u16::MAX), 0);
    let bottom = term.grid().cursor.point.line.0.max(0) as usize;
    if !origin {
        term.unset_private_mode(PrivateMode::Named(NamedPrivateMode::Origin));
    }

    let last = term.columns().saturating_sub(1);
    let mut tabs = Vec::new();
    if last > 0 {
        // Without a stop in the first column, a back tab doesn't reach it.
        term.grid_mut().cursor.point = Point::new(Line(0), Column(1));
        term.move_backward_tabs(1);
        if term.grid().cursor.point.column == Column(0) {
            tabs.push(0);
        }
    }
    term.grid_mut().cursor.point = Point::new(Line(0), Column(0));
    loop {
        term.move_forward_tabs(1);
        let column = term.grid().cursor.point.column.0;
        // The last column is where a tab ends without a stop as well.
        if column >= last {
            break;
        }
        tabs.push(column);
    }

    // Which set is in use shows in what a character comes out as.
    let row = term.grid()[Line(0)].clone();
    let above = (term.grid().history_size() > 0).then(|| term.grid()[Line(-1)].clone());
    {
        let cursor = &mut term.grid_mut().cursor;
        cursor.point = Point::new(Line(0), Column(0));
        cursor.input_needs_wrap = false;
        cursor.charsets[CharsetIndex::G0] = StandardCharset::Ascii;
        cursor.charsets[CharsetIndex::G1] = StandardCharset::SpecialCharacterAndLineDrawing;
    }
    if insert {
        use alacritty_terminal::vte::ansi::{Mode, NamedMode};
        term.unset_mode(Mode::Named(NamedMode::Insert));
        term.input('q');
        term.set_mode(Mode::Named(NamedMode::Insert));
    } else {
        term.input('q');
    }
    let shifted_out = term.grid()[Line(0)][Column(0)].c != 'q';
    term.grid_mut()[Line(0)] = row;
    if let Some(above) = above {
        term.grid_mut()[Line(-1)] = above;
    }

    term.grid_mut().cursor = cursor;
    Hidden {
        region: (top, bottom),
        tabs,
        shifted_out,
    }
}

#[cfg(test)]
pub(crate) fn scroll_region<T: EventListener>(term: &mut Term<T>) -> (usize, usize) {
    probe(term).region
}

/// What [`probe`] finds, for tests that compare two terminals.
#[cfg(test)]
pub(crate) fn hidden_state<T: EventListener>(term: &mut Term<T>) -> String {
    let hidden = probe(term);
    format!(
        "region {:?} tabs {:?} shifted out {}",
        hidden.region, hidden.tabs, hidden.shifted_out
    )
}

/// The stops a new screen has, without the last column.
fn default_tabs(columns: usize) -> Vec<usize> {
    (0..columns.saturating_sub(1)).step_by(8).collect()
}

/// The history and the screen, from the top, ending on the screen's last row.
fn write_grid(out: &mut String, grid: &Grid<Cell>, scrollback: usize) {
    let mut pen = Pen::default();
    let first = -(grid.history_size().min(scrollback) as i32);
    let last = grid.screen_lines() as i32 - 1;
    let mut wrapped = false;
    for line in first..=last {
        let row = &grid[Line(line)];
        let columns = grid.columns();
        let wraps = row[Column(columns - 1)].flags.contains(Flags::WRAPLINE) && line < last;
        // A row that scrolls in is filled with the background in use, which is
        // the first cell's when the text ran on to it.
        let filled = wrapped && !default_background(&row[Column(0)]);
        let mut end = columns;
        if !wraps && !filled {
            while end > 0 && is_blank(&row[Column(end - 1)]) {
                end -= 1;
            }
        }
        if wrapped {
            // Something has to be written for the row above to run on.
            end = end.max(1);
        }
        for column in 0..end {
            let cell = &row[Column(column)];
            let wide = |at: usize| row[Column(at)].flags.contains(Flags::WIDE_CHAR);
            let spacer = |at: usize| row[Column(at)].flags.contains(Flags::WIDE_CHAR_SPACER);
            // The second half of a wide character, or the gap that one leaves at
            // the end of a row it doesn't fit in: it draws both itself.
            let drawn_already = spacer(column) && column > 0 && wide(column - 1);
            let next_draws_it = || {
                let next = &grid[Line(line + 1)][Column(0)];
                next.flags.contains(Flags::WIDE_CHAR) && Pen::of(next) == Pen::of(cell)
            };
            let gap = cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER);
            if drawn_already || (gap && wraps && column == columns - 1 && next_draws_it()) {
                continue;
            }
            pen.set(out, cell);
            write_text(out, row, column);
        }
        if line < last && !wraps {
            pen.reset_background(out);
            out.push_str("\r\n");
        }
        wrapped = wraps;
    }
    pen.reset(out);
}

/// Whether nothing is lost by leaving `cell` out at the end of a row.
fn is_blank(cell: &Cell) -> bool {
    cell.is_empty() && cell.hyperlink().is_none()
}

fn write_text(out: &mut String, row: &Row<Cell>, column: usize) {
    let cell = &row[Column(column)];
    let has = |at: usize, flag: Flags| at < row.len() && row[Column(at)].flags.contains(flag);
    if has(column, Flags::WIDE_CHAR) && !has(column + 1, Flags::WIDE_CHAR_SPACER) {
        // Half of a wide character that lost the other half.
        out.push(' ');
        return;
    }
    // A tab is kept in the cell it was typed at, and would move the cursor.
    out.push(if cell.c.is_control() { ' ' } else { cell.c });
    out.extend(cell.zerowidth().into_iter().flatten());
}

fn default_background(cell: &Cell) -> bool {
    cell.bg == Color::Named(NamedColor::Background)
}

/// The row and column of a cursor on `grid`, and whether it waits past the last
/// column: the next character then goes to the next row. Moving back by a tab takes
/// the cursor away from there without alacritty forgetting that it waited.
fn position(cursor: &Cursor<Cell>, grid: &Grid<Cell>) -> (usize, usize, bool) {
    let last = grid.columns() - 1;
    let line = (cursor.point.line.0.max(0) as usize).min(grid.screen_lines() - 1);
    let column = cursor.point.column.0.min(last);
    (line, column, cursor.input_needs_wrap && column == last)
}

/// Place the cursor with its colours and character sets. Rows count from `top`.
/// One that waits past the last column gets there by writing that column again.
fn write_cursor(out: &mut String, cursor: &Cursor<Cell>, top: usize, grid: &Grid<Cell>) {
    let (line, mut column, waits) = position(cursor, grid);
    let row = &grid[Line(line as i32)];
    let has = |at: usize, flag: Flags| row[Column(at)].flags.contains(flag);
    if waits
        && column > 0
        && has(column, Flags::WIDE_CHAR_SPACER)
        && has(column - 1, Flags::WIDE_CHAR)
    {
        column -= 1;
    }
    out.push_str(PLAIN);
    let _ = write!(out, "\x1b[{};{}H", line.saturating_sub(top) + 1, column + 1);
    let mut pen = Pen::default();
    if waits {
        pen.set(out, &row[Column(column)]);
        write_text(out, row, column);
    }
    pen.set(out, &cursor.template);
    for (index, name) in [(CharsetIndex::G0, '('), (CharsetIndex::G1, ')')] {
        let set = match cursor.charsets[index] {
            StandardCharset::Ascii => 'B',
            StandardCharset::SpecialCharacterAndLineDrawing => '0',
        };
        let _ = write!(out, "\x1b{name}{set}");
    }
}

/// Save the cursor that `grid` has saved. Its text has to be in place, and nothing
/// else yet.
fn write_saved_cursor(out: &mut String, grid: &Grid<Cell>) {
    write_cursor(out, &grid.saved_cursor, 0, grid);
    out.push_str("\x1b7");
    let (line, column, waits) = position(&grid.saved_cursor, grid);
    let runs_on = |line: usize| {
        let end = &grid[Line(line as i32)][Column(column)];
        line + 1 < grid.screen_lines() && end.flags.contains(Flags::WRAPLINE)
    };
    if waits && runs_on(line) {
        // The last column was written again, so the row only runs on to the next
        // one when that is, too.
        let next = &grid[Line(line as i32 + 1)];
        out.push_str(PLAIN);
        Pen::default().set(out, &next[Column(0)]);
        write_text(out, next, 0);
    }
}

fn write_modes<T: EventListener>(out: &mut String, term: &Term<T>) {
    let mode = term.mode();
    let mut set = |flag: TermMode, on: &str| {
        if mode.contains(flag) {
            out.push_str(on);
        }
    };
    set(TermMode::INSERT, "\x1b[4h");
    set(TermMode::LINE_FEED_NEW_LINE, "\x1b[20h");
    set(TermMode::APP_CURSOR, "\x1b[?1h");
    set(TermMode::APP_KEYPAD, "\x1b=");
    set(TermMode::BRACKETED_PASTE, "\x1b[?2004h");
    set(TermMode::FOCUS_IN_OUT, "\x1b[?1004h");
    set(TermMode::MOUSE_REPORT_CLICK, "\x1b[?1000h");
    set(TermMode::MOUSE_DRAG, "\x1b[?1002h");
    set(TermMode::MOUSE_MOTION, "\x1b[?1003h");
    set(TermMode::UTF8_MOUSE, "\x1b[?1005h");
    set(TermMode::SGR_MOUSE, "\x1b[?1006h");
    let mut unset = |flag: TermMode, off: &str| {
        if !mode.contains(flag) {
            out.push_str(off);
        }
    };
    unset(TermMode::LINE_WRAP, "\x1b[?7l");
    unset(TermMode::ALTERNATE_SCROLL, "\x1b[?1007l");
    unset(TermMode::SHOW_CURSOR, "\x1b[?25l");

    let style = term.cursor_style();
    let steady = u8::from(!style.blinking);
    let shape = match style.shape {
        CursorShape::Underline => 3 + steady,
        CursorShape::Beam => 5 + steady,
        _ => 1 + steady,
    };
    let _ = write!(out, "\x1b[{shape} q");
}

/// The attributes in use, so that only a change is written.
#[derive(PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
    link: Option<Hyperlink>,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
            underline: None,
            link: None,
        }
    }
}

impl Pen {
    /// The flags that are attributes rather than notes about the layout.
    const STYLE: Flags = Flags::INVERSE
        .union(Flags::BOLD_ITALIC)
        .union(Flags::DIM)
        .union(Flags::HIDDEN)
        .union(Flags::STRIKEOUT)
        .union(Flags::ALL_UNDERLINES);

    /// The attributes `cell` was written with.
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags & Self::STYLE,
            underline: cell.underline_color(),
            link: cell.hyperlink(),
        }
    }

    fn set(&mut self, out: &mut String, cell: &Cell) {
        let new = Self::of(cell);
        if new.link != self.link {
            match &new.link {
                Some(link) => {
                    let _ = write!(out, "\x1b]8;id={};{}\x1b\\", link.id(), link.uri());
                }
                None => out.push_str("\x1b]8;;\x1b\\"),
            }
            self.link.clone_from(&new.link);
        }
        if new == *self {
            return;
        }
        let Self {
            flags, underline, ..
        } = new;
        *self = new;
        out.push_str("\x1b[0");
        for (flag, code) in [
            (Flags::BOLD, ";1"),
            (Flags::DIM, ";2"),
            (Flags::ITALIC, ";3"),
            (Flags::UNDERLINE, ";4"),
            (Flags::DOUBLE_UNDERLINE, ";4:2"),
            (Flags::UNDERCURL, ";4:3"),
            (Flags::DOTTED_UNDERLINE, ";4:4"),
            (Flags::DASHED_UNDERLINE, ";4:5"),
            (Flags::INVERSE, ";7"),
            (Flags::HIDDEN, ";8"),
            (Flags::STRIKEOUT, ";9"),
        ] {
            if flags.contains(flag) {
                out.push_str(code);
            }
        }
        write_color(out, cell.fg, 30, 38);
        write_color(out, cell.bg, 40, 48);
        if let Some(color) = underline {
            write_color(out, color, 0, 58);
        }
        out.push('m');
    }

    fn reset_background(&mut self, out: &mut String) {
        if self.bg != Color::Named(NamedColor::Background) {
            self.reset(out);
        }
    }

    fn reset(&mut self, out: &mut String) {
        self.set(out, &Cell::default());
    }
}

/// `base` is the code of the first of the eight basic colours, `extended` the one
/// that takes a colour number or red, green and blue.
fn write_color(out: &mut String, color: Color, base: usize, extended: usize) {
    let _ = match color {
        Color::Named(name) => match name as usize {
            basic @ 0..=7 if base > 0 => write!(out, ";{}", base + basic),
            bright @ 8..=15 if base > 0 => write!(out, ";{}", base + 60 + bright - 8),
            index @ 0..=15 => write!(out, ";{extended};5;{index}"),
            _ => Ok(()),
        },
        Color::Indexed(index) => write!(out, ";{extended};5;{index}"),
        Color::Spec(rgb) => write!(out, ";{extended};2;{};{};{}", rgb.r, rgb.g, rgb.b),
    };
}
