//! Where a shell's prompt ends on its screen, and whether anything follows
//! it there: the line Enter would send.
//!
//! The screen records the cursor as each prompt's end mark (OSC 133 B) is
//! parsed. ConPTY can paint the last of cmd's prompt after passing that mark
//! on, so until the user writes anything the end follows the cursor: what
//! the shell prints then is its own (a late cell, a repaint, a job notice),
//! not the line. The first input fixes it, and keys typed ahead before the
//! prompt fix it at the mark, since the shell echoes them after it.
//! Cells already painted to the right of that point belong to the prompt
//! too. Only new or changed non-blank cells there count toward the line.
//!
//! The line is read as a yes or no, never as text. It reads
//! [`PromptLine::Unchecked`] whenever the answer could be wrong the other
//! way: the screen hasn't parsed everything the reader has; the line hasn't
//! changed since the latest input was written, so its echo may be on its
//! way (the parse stops at that byte to see the line as it was); a blank
//! line after input, since a change can't prove the latest key echoed; the
//! alternate screen is up; the parser is holding a synchronized frame, or
//! held one when the end was found or the line was taken; or the prompt has
//! moved since its end was found (a resize, a scroll with full history, a
//! cleared screen), which the rows it was found on no longer match.

use super::input_hold::{Mark, Progress, ShellMarks};
use muxel_core::prompt_marks::PromptToken;
use muxel_core::recoverable_close::PromptLine;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};

/// The grid as the prompt's end reads it. Rows are absolute: history
/// included, the oldest row kept first.
pub(crate) trait Screen {
    /// The cursor's (row, column).
    fn cursor(&self) -> (i64, usize);
    fn columns(&self) -> usize;
    /// How many rows there are, history and screen.
    fn rows(&self) -> i64;
    /// The character in a cell; blank is a space.
    fn cell(&self, row: i64, column: usize) -> char;
    fn alternate(&self) -> bool;
    /// The parser is holding a synchronized frame it hasn't drawn, so the
    /// cursor isn't yet where the bytes parsed so far put it.
    fn held(&self) -> bool;
}

struct Point {
    row: i64,
    column: usize,
    /// The prompt's cells before the end and the row above it, hashed, so a
    /// prompt that has moved isn't read from where it was.
    anchor: u64,
    columns: usize,
    /// Positions and hashes of non-blank cells to the right of the prompt.
    right: Vec<(usize, u64)>,
    right_hash: RandomState,
    /// Found inside a held frame, so the cursor may not have reached the end.
    held: bool,
}

/// The line as it read when the latest input was written. A changed,
/// non-blank line counts as text; a blank line can't prove the latest key
/// echoed, since an earlier erase may have blanked it.
#[derive(Clone, Copy, Debug)]
struct Before {
    /// The [`Progress::read_at_input`] it was taken at.
    input: u64,
    line: Line,
    /// Taken inside a held frame, so it may not be the screen at that byte.
    held: bool,
}

/// Where the parser stops in a run of bytes: just past a prompt mark, or at
/// the byte the latest input was written after.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stop {
    mark: Option<Mark>,
    /// Bytes parsed at the stop, counted as [`Progress::read`] counts them.
    at: u64,
}

/// The screen's side of the prompt line: its own pass over the marks, the
/// latest prompt's end, the line before the latest input, and how many
/// bytes it has parsed.
#[derive(Default)]
pub(crate) struct PromptEnd {
    marks: ShellMarks,
    point: Option<Point>,
    before_input: Option<Before>,
    parsed: u64,
    token: Option<PromptToken>,
}

impl PromptEnd {
    pub fn new(token: Option<PromptToken>) -> Self {
        Self {
            token,
            ..Self::default()
        }
    }

    /// Where to stop in `bytes`, the next run the parser parses, each with
    /// its offset in `bytes`, in order: just past every prompt mark, and at
    /// the byte the latest input was written after, if the line hasn't been
    /// taken there yet.
    pub fn stops_in(&mut self, bytes: &[u8], progress: Progress) -> Vec<(usize, Stop)> {
        let start = self.parsed;
        let mut stops = Vec::new();
        self.marks.scan(bytes, self.token.as_ref(), |end, mark| {
            stops.push((
                end,
                Stop {
                    mark: Some(mark),
                    at: start + end as u64,
                },
            ));
        });
        let input = progress
            .read_at_input
            .checked_sub(start)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&offset| offset <= bytes.len() && !self.remembers(progress));
        if let Some(offset) = input {
            // After a mark at the same byte: the reader had read the mark
            // when the input was written.
            let index = stops.partition_point(|&(end, _)| end <= offset);
            let at = start + offset as u64;
            stops.insert(index, (offset, Stop { mark: None, at }));
        }
        stops
    }

    /// The parser has parsed up to `stop`. At a prompt's end, the end is
    /// where the cursor is now; any other mark starts or leaves a prompt,
    /// which has no end yet. At or past the latest input's byte, the line is
    /// taken as it was before that input, unless it already has been.
    pub fn stopped(&mut self, stop: Stop, progress: Progress, screen: &impl Screen) {
        if let Some(mark) = stop.mark {
            self.point = mark.end(self.token.is_some()).then(|| point(screen));
            self.before_input = None;
        }
        if stop.at >= progress.read_at_input && !self.remembers(progress) {
            self.remember(progress, screen);
        }
    }

    /// The parser has parsed `bytes` more of what the reader read.
    pub fn parsed(&mut self, bytes: usize) {
        self.parsed = self.parsed.wrapping_add(bytes as u64);
    }

    /// After a parse or a resize: while nothing has been written since the
    /// prompt's end, and the screen has caught up with the reader, the end
    /// is where the shell left the cursor. Otherwise, if the latest input
    /// came with nothing after it parsed yet, the line is taken as it was.
    pub fn settle(&mut self, progress: Progress, screen: &impl Screen) {
        if self.point.is_some()
            && progress.follow
            && self.caught_up(progress)
            && !screen.held()
            && !screen.alternate()
        {
            self.point = Some(point(screen));
            self.before_input = None;
        } else if !progress.follow
            && self.parsed == progress.read_at_input
            && !self.remembers(progress)
        {
            self.remember(progress, screen);
        }
    }

    pub fn caught_up(&self, progress: Progress) -> bool {
        self.parsed == progress.read && (self.token.is_none() || !self.marks.could_be_shell_mark())
    }

    fn remembers(&self, progress: Progress) -> bool {
        self.before_input
            .is_some_and(|before| before.input == progress.read_at_input)
    }

    fn remember(&mut self, progress: Progress, screen: &impl Screen) {
        self.before_input = self.point.as_ref().map(|point| Before {
            input: progress.read_at_input,
            line: line_after(point, screen),
            held: screen.held(),
        });
    }

    /// What the line after the prompt's end holds, or `None` when no end is
    /// known, so the input's account stands.
    pub fn line(&self, progress: Progress, screen: &impl Screen) -> Option<PromptLine> {
        let point = self.point.as_ref()?;
        let cursor = screen.cursor();
        let trusted = self.caught_up(progress)
            && !screen.alternate()
            && !screen.held()
            && !point.held
            && (0..screen.rows()).contains(&point.row)
            && screen.columns() == point.columns
            && (point.row, point.column) <= cursor
            && anchor(point.row, point.column, screen) == point.anchor;
        if !trusted {
            return Some(PromptLine::Unchecked);
        }
        let now = line_after(point, screen);
        // A changed line can show text, but can't prove nothing is pending:
        // an earlier erase may have echoed while the latest key hasn't.
        let echoed = progress.follow
            || self.before_input.is_some_and(|before| {
                before.input == progress.read_at_input && !before.held && before.line != now
            });
        Some(if !echoed {
            PromptLine::Unchecked
        } else if now.text {
            PromptLine::Text
        } else if progress.follow {
            PromptLine::Empty
        } else {
            PromptLine::Unchecked
        })
    }
}

/// The line after a prompt's end as a comparison needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Line {
    /// Something non-blank follows the end.
    text: bool,
    /// Every non-blank cell after the end with its place, hashed: a blank
    /// line hashes the same however many rows follow it.
    cells: u64,
}

/// To the end of the screen, not the cursor: Home over typed text, or a
/// second line the cursor moved up from, is still the line.
fn line_after(point: &Point, screen: &impl Screen) -> Line {
    let mut hash = DefaultHasher::new();
    let mut text = false;
    let mut right = point.right.iter().peekable();
    for row in point.row..screen.rows() {
        let from = if row == point.row { point.column } else { 0 };
        for column in from..screen.columns() {
            let c = screen.cell(row, column);
            let baseline = if row == point.row {
                right.next_if(|&&(at, _)| at == column)
            } else {
                None
            };
            if blank(c)
                || baseline.is_some_and(|&(_, hash)| hash == point.right_hash.hash_one((column, c)))
            {
                continue;
            }
            text = true;
            (row - point.row, column, c).hash(&mut hash);
        }
    }
    Line {
        text,
        cells: hash.finish(),
    }
}

fn point(screen: &impl Screen) -> Point {
    let (row, column) = screen.cursor();
    let right_hash = RandomState::new();
    Point {
        row,
        column,
        anchor: anchor(row, column, screen),
        columns: screen.columns(),
        right: (column..screen.columns())
            .filter_map(|at| {
                let c = screen.cell(row, at);
                (!blank(c)).then(|| (at, right_hash.hash_one((at, c))))
            })
            .collect(),
        right_hash,
        held: screen.held(),
    }
}

fn anchor(row: i64, column: usize, screen: &impl Screen) -> u64 {
    let mut hash = DefaultHasher::new();
    if row > 0 {
        for at in 0..screen.columns() {
            screen.cell(row - 1, at).hash(&mut hash);
        }
    }
    for at in 0..column.min(screen.columns()) {
        screen.cell(row, at).hash(&mut hash);
    }
    hash.finish()
}

fn blank(c: char) -> bool {
    c == ' ' || c == '\0'
}

#[test]
fn the_grid_uses_this_launchs_end_mark_and_waits_for_a_partial_escape() {
    let mut end = PromptEnd::new(Some(*b"0123456789abcdef0123456789abcdef"));
    let bytes = concat!(
        "\x1b]133;B;muxel=idle\x07",
        "\x1b]133;B;muxel=idle;0123456789abcdef0123456789abcdee\x07",
        "\x1b]133;B;muxel=idle;0123456789abcdef0123456789abcdef\x07",
        "\x1b",
    )
    .as_bytes();
    let mut progress = Progress {
        read: bytes.len() as u64,
        ..Progress::default()
    };
    let stops = end.stops_in(bytes, progress);
    let ends: Vec<_> = stops
        .iter()
        .filter_map(|(_, stop)| stop.mark)
        .map(|mark| mark.end(true))
        .collect();
    assert_eq!(ends, [false, false, true]);
    end.parsed(bytes.len());
    assert!(!end.caught_up(progress));

    let continuation = b"[?25h";
    progress.read += continuation.len() as u64;
    assert!(end.stops_in(continuation, progress).is_empty());
    end.parsed(continuation.len());
    assert!(end.caught_up(progress));
}

#[cfg(test)]
mod tests {
    use super::{Progress, PromptEnd, PromptLine, Screen};

    struct FakeScreen {
        row: Vec<char>,
        cursor: usize,
        alternate: bool,
        held: bool,
    }

    impl Screen for FakeScreen {
        fn cursor(&self) -> (i64, usize) {
            (0, self.cursor)
        }

        fn columns(&self) -> usize {
            self.row.len()
        }

        fn rows(&self) -> i64 {
            1
        }

        fn cell(&self, _: i64, column: usize) -> char {
            self.row[column]
        }

        fn alternate(&self) -> bool {
            self.alternate
        }

        fn held(&self) -> bool {
            self.held
        }
    }

    fn at_prompt(row: &str) -> (PromptEnd, Progress, FakeScreen) {
        let mut end = PromptEnd::default();
        let mark = b"\x1b]133;B\x07";
        let progress = Progress {
            read: mark.len() as u64,
            follow: true,
            ..Progress::default()
        };
        let screen = FakeScreen {
            row: row.chars().collect(),
            cursor: 2,
            alternate: false,
            held: false,
        };
        for (_, stop) in end.stops_in(mark, progress) {
            end.stopped(stop, progress, &screen);
        }
        end.parsed(mark.len());
        end.settle(progress, &screen);
        (end, progress, screen)
    }

    fn write_input(end: &mut PromptEnd, progress: &mut Progress, screen: &FakeScreen) {
        progress.follow = false;
        progress.read_at_input = progress.read;
        end.settle(*progress, screen);
    }

    fn echo(end: &mut PromptEnd, progress: &mut Progress, screen: &FakeScreen) {
        progress.read += 1;
        end.parsed(1);
        end.settle(*progress, screen);
    }

    #[test]
    fn a_right_prompt_is_empty_until_input_changes_the_line() {
        let (mut end, mut progress, mut screen) = at_prompt("$        abc");
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Empty));

        // A right-prompt redraw before input becomes the new baseline.
        screen.row[9..].copy_from_slice(&['x', 'y', 'z']);
        echo(&mut end, &mut progress, &screen);
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Empty));

        write_input(&mut end, &mut progress, &screen);
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Unchecked));
        screen.row[2] = 'a';
        echo(&mut end, &mut progress, &screen);
        // The cursor is back at the start, as after Home.
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Text));

        // Ctrl+U removes the draft. A partially erased right prompt is
        // still not input, and a blank draft cannot confirm the last echo.
        write_input(&mut end, &mut progress, &screen);
        screen.row[2] = ' ';
        screen.row[9] = ' ';
        echo(&mut end, &mut progress, &screen);
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Unchecked));
    }

    #[test]
    fn an_ordinary_prompt_requires_a_trustworthy_screen() {
        let (mut end, mut progress, mut screen) = at_prompt("$     ");
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Empty));
        write_input(&mut end, &mut progress, &screen);
        screen.row[2] = 'a';
        echo(&mut end, &mut progress, &screen);
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Text));

        screen.alternate = true;
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Unchecked));
        screen.alternate = false;
        screen.held = true;
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Unchecked));
        screen.held = false;
        screen.row.push(' ');
        assert_eq!(end.line(progress, &screen), Some(PromptLine::Unchecked));
    }
}
