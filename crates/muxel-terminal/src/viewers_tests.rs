use super::{FEED_CAPACITY, MouseInput, Unfinished, ViewerEvent, Viewers};
use crate::snapshot::write_screen;
use alacritty_terminal::Term;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Grid, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::Processor;

struct Screen {
    term: Term<VoidListener>,
    processor: Processor,
    unfinished: Unfinished,
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            term: Term::new(Config::default(), &TermSize::new(cols, rows), VoidListener),
            processor: Processor::new(),
            unfinished: Unfinished::default(),
        }
    }

    fn print(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
        self.unfinished.read(bytes);
    }

    /// A cursor that was put back outside the scroll region while rows count from
    /// there. No output places one like that, except where it was saved.
    fn is_out_of_reach(&mut self) -> bool {
        let line = self.term.grid().cursor.point.line.0 as usize;
        let (top, bottom) = crate::snapshot::scroll_region(&mut self.term);
        self.term.mode().contains(TermMode::ORIGIN) && !(top..=bottom).contains(&line)
    }

    /// Something that no output leaves an emulator with, and that isn't seen until
    /// later: a viewer that joins now is right, and may differ after reading on.
    fn has_a_past(&mut self) -> bool {
        let mut past = grid_has_a_past(self.term.grid());
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            crate::snapshot::with_primary(&mut self.term, |primary| {
                past |= grid_has_a_past(primary);
            });
        }
        past
    }

    fn holds_a_frame(&self) -> bool {
        self.processor.sync_timeout().sync_timeout().is_some()
    }

    /// A viewer that joins now.
    fn joined(&mut self) -> Self {
        let mut screen = write_screen(&mut self.term, 10_000);
        screen.extend_from_slice(self.unfinished.bytes());
        let mut viewer = Self::new(self.term.columns(), self.term.screen_lines());
        viewer.print(&screen);
        viewer
    }

    /// Everything that can be seen, or that decides what the program's next
    /// output will look like.
    fn state(&mut self) -> Vec<String> {
        let mut state = vec![format!("mode {:?}", *self.term.mode() & !TermMode::VI)];
        state.extend(grid_state(self.term.grid()));
        state.push(format!("cursor style {:?}", self.term.cursor_style()));
        let hidden = crate::snapshot::hidden_state(&mut self.term);
        state.push(hidden);
        state
    }
}

fn grid_has_a_past(grid: &Grid<Cell>) -> bool {
    let last = grid.columns() - 1;
    let runs_on = |line: Line| grid[line][Column(last)].flags.contains(Flags::WRAPLINE);
    let cursor = &grid.cursor;
    // The last row runs on to one that is gone, or the cursor waits again at
    // the end of a row that ran on.
    runs_on(Line(grid.screen_lines() as i32 - 1))
        || (cursor.input_needs_wrap && runs_on(cursor.point.line))
        // It waits to wrap, but was moved away by a back tab.
        || [cursor, &grid.saved_cursor]
            .iter()
            .any(|cursor| cursor.input_needs_wrap && cursor.point.column.0 != last)
        // Writing over what is left of a wide character blanks its neighbour.
        || (0..grid.screen_lines()).any(|line| {
            let row = &grid[Line(line as i32)];
            (0..=last).any(|column| stranded_half(row, column))
        })
}

fn grid_state(grid: &Grid<Cell>) -> Vec<String> {
    let last = grid.screen_lines() as i32 - 1;
    let mut state: Vec<String> = (-(grid.history_size() as i32)..=last)
        .map(|line| {
            let row = &grid[Line(line)];
            // Only the last column says that a row runs on; shifting text can
            // leave that in another. Nothing is below the last row. And a cursor
            // that waits to wrap (again, after a restore) says it when it does.
            let cursor = &grid.cursor;
            let waits = cursor.input_needs_wrap && cursor.point.column.0 == grid.columns() - 1;
            let ends = line == last || (waits && cursor.point.line == Line(line));
            let mut text = format!("{line:>3} ");
            for column in 0..grid.columns() {
                let mut cell = row[Column(column)].clone();
                if stranded_half(row, column) {
                    cell.c = ' ';
                    cell.flags.remove(HALVES);
                }
                text += &cell_state(&cell, ends || column + 1 < grid.columns());
            }
            text.trim_end().to_string()
        })
        .collect();
    for (name, cursor) in [("cursor", &grid.cursor), ("saved", &grid.saved_cursor)] {
        let last = grid.columns() - 1;
        let waits = cursor.input_needs_wrap && cursor.point.column.0 == last;
        state.push(format!(
            "{name} {:?} waits {waits} {:?} {}",
            cursor.point,
            cursor.charsets,
            cell_state(&cursor.template, false),
        ));
    }
    state
}

const HALVES: Flags = Flags::WIDE_CHAR
    .union(Flags::WIDE_CHAR_SPACER)
    .union(Flags::LEADING_WIDE_CHAR_SPACER);

/// Half of a wide character whose other half was pushed off the row or drawn
/// over. Nothing a program can print makes one, so a viewer gets a blank.
fn stranded_half(row: &Row<Cell>, column: usize) -> bool {
    let has = |at: usize, flag| at < row.len() && row[Column(at)].flags.contains(flag);
    if has(column, Flags::WIDE_CHAR) {
        !has(column + 1, Flags::WIDE_CHAR_SPACER)
    } else if has(column, Flags::WIDE_CHAR_SPACER) {
        column == 0 || !has(column - 1, Flags::WIDE_CHAR)
    } else {
        // The gap before one that didn't fit in the row.
        has(column, Flags::LEADING_WIDE_CHAR_SPACER)
    }
}

fn cell_state(cell: &Cell, ends: bool) -> String {
    let mut flags = cell.flags;
    if ends {
        flags.remove(Flags::WRAPLINE);
    }
    let c = if cell.c == '\t' { ' ' } else { cell.c };
    if c == ' ' {
        // A blank looks the same in every weight.
        flags.remove(Flags::BOLD | Flags::ITALIC | Flags::DIM);
    }
    let plain = Cell::default();
    let mut text = c.to_string();
    text.extend(cell.zerowidth().into_iter().flatten());
    if (cell.fg, cell.bg, flags) != (plain.fg, plain.bg, plain.flags)
        || cell.hyperlink().is_some()
        || cell.underline_color().is_some()
    {
        text += &format!(
            "<{:?} {:?} {flags:?} {:?} {:?}>",
            cell.fg,
            cell.bg,
            cell.hyperlink().map(|link| link.uri().to_string()),
            cell.underline_color(),
        );
    }
    text
}

fn assert_same(host: &mut Screen, viewer: &mut Screen, when: &str) {
    let (host, viewer) = (host.state(), viewer.state());
    for (host, viewer) in host.iter().zip(&viewer) {
        assert_eq!(host, viewer, "{when}");
    }
    assert_eq!(host.len(), viewer.len(), "{when}");
}

/// Join at every byte of `output`; each viewer then reads the rest.
fn join_everywhere(cols: usize, rows: usize, output: &[u8], name: &str) {
    let mut host = Screen::new(cols, rows);
    let mut viewers: Vec<(usize, Screen)> = Vec::new();
    for (at, byte) in output.iter().enumerate() {
        if !host.holds_a_frame() && !host.is_out_of_reach() {
            let mut viewer = host.joined();
            let when = format!("{name}: joined at {at} of {}", output.len());
            // Joining changes nothing for the terminal itself.
            assert_same(&mut host, &mut viewer, &when);
            // A few of them read on; all of them would take long.
            if at % 7 == 0 && !host.has_a_past() {
                viewers.push((at, viewer));
            }
        }
        host.print(&[*byte]);
        for (_, viewer) in &mut viewers {
            viewer.print(&[*byte]);
        }
    }
    host.processor.stop_sync(&mut host.term);
    for (at, mut viewer) in viewers {
        viewer.processor.stop_sync(&mut viewer.term);
        let when = format!("{name}: joined at {at}, read to the end");
        assert_same(&mut host, &mut viewer, &when);
    }
}

#[test]
fn a_viewer_can_join_anywhere_in_a_shell_session() {
    let output = "$ ls\r\n\x1b[1;34msrc\x1b[0m  \x1b[38;2;10;200;30mmain.rs\x1b[m\tnotes 日本語テキスト.md\r\n\
        a line that is long enough to run on to the next row and the one after it\r\n\
        e\u{301}a\u{308} \u{1f600} \x1b]8;;https://example.com/a?b=c;d\x1b\\a link\x1b]8;;\x07 after\r\n\
        \x1b]0;a title\x07\x1b[?2004h\x1b[7minverse\x1b[27m \x1b[4:3;58;5;9mcurly\x1b[0m $ ";
    join_everywhere(24, 6, output.as_bytes(), "shell");
}

#[test]
fn a_viewer_can_join_a_full_screen_program() {
    let output = "before\r\nmore before\r\n\x1b[32mgreen \x1b[?1049h\x1b[2J\x1b[H\x1b[?1h\x1b=\x1b[?1002h\x1b[?1006h\
        \x1b[44m header \x1b[K\x1b[m\r\n\x1b[2;5r\x1b[5;1Hone\r\ntwo\r\nthree\x1b7\x1b[1;1H\x1b[1mbold\x1b8!\
        \x1b[r\x1b[6;1Hstatus\x1b[?25l\x1b[5 q\x1b[?1049lafter\r\n";
    join_everywhere(20, 6, output.as_bytes(), "full screen");
}

#[test]
fn a_viewer_waits_for_a_synchronized_update_to_end() {
    let mut host = Screen::new(20, 4);
    host.print(b"before\x1b[?2026h\x1b[Hafter ");
    assert!(host.holds_a_frame());
    host.print(b"\x1b[?2026l");
    assert!(!host.holds_a_frame());
    let output =
        "x\x1b[?2026h\x1b[2J\x1b[Hframe one\x1b[?2026ly\x1b[?2026h\x1b[Hframe two\x1b[?2026lz";
    join_everywhere(20, 4, output.as_bytes(), "synchronized");
}

/// A small deterministic generator, so that a failure can be run again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }

    fn output(&mut self, pieces: usize, cols: u64, rows: u64) -> String {
        let mut out = String::new();
        for _ in 0..pieces {
            let (a, b) = (self.roll(rows) + 1, self.roll(cols) + 1);
            let few = self.roll(4) + 1;
            match self.roll(44) {
                0..=7 => {
                    for _ in 0..self.roll(cols * 2) {
                        out.push((b'a' + self.roll(26) as u8) as char);
                    }
                }
                8 => out += "日本",
                9 => out += "e\u{301}",
                10 => out += "\u{1f600}x",
                11..=13 => out += "\r\n",
                14 => out += "\t",
                15 => out += "\r",
                16 => out += "\x08",
                17..=19 => out += &format!("\x1b[{a};{b}H"),
                20 => out += &format!("\x1b[{}J", self.roll(3)),
                21 => out += &format!("\x1b[{}K", self.roll(3)),
                22 => out += &format!("\x1b[3{};4{}m", self.roll(8), self.roll(8)),
                23 => out += &format!("\x1b[38;5;{};48;2;{a};{b};9m", self.roll(256)),
                24 => out += "\x1b[m",
                25 => out += &format!("\x1b[{}m", [1, 2, 3, 4, 7, 8, 9, 21][self.roll(8) as usize]),
                26 => out += &format!("\x1b[{a};{}r", (a + few).min(rows)),
                27 => out += "\x1b[r",
                28 => {
                    out += &format!(
                        "\x1b[{few}{}",
                        ['L', 'M', '@', 'P', 'X'][self.roll(5) as usize]
                    )
                }
                29 => out += &format!("\x1b[{few}{}", ['S', 'T'][self.roll(2) as usize]),
                30 => out += "\x1bM",
                31 => out += "\x1bD",
                32 => out += "\x1b7",
                33 => out += "\x1b8",
                34 => out += "\x1b[?1049h",
                35 => out += "\x1b[?1049l",
                36 => out += ["\x1bH", "\x1b[g", "\x1b[3g", "\x1b[Z"][self.roll(4) as usize],
                37 => out += ["\x1b(0", "\x1b(B", "\x1b)0", "\x0e", "\x0f"][self.roll(5) as usize],
                38 => out += ["\x1b[4h", "\x1b[4l", "\x1b[20h", "\x1b[20l"][self.roll(4) as usize],
                39 => {
                    out += ["\x1b[?6h", "\x1b[?6l", "\x1b[?7l", "\x1b[?7h"][self.roll(4) as usize]
                }
                40 => {
                    out += ["\x1b[?25l", "\x1b[?1000h", "\x1b[?1003h", "\x1b[?1l"]
                        [self.roll(4) as usize]
                }
                41 => out += &format!("\x1b]8;id=k{few};http://h/{a}\x1b\\ln\x1b]8;;\x1b\\"),
                42 => out += "\x1b[?2026h\x1b[Hq\x1b[?2026l",
                _ => out += "\x1b]52;c;aGVsbG8=\x07\x1bP+q544e\x1b\\",
            }
        }
        out
    }
}

#[test]
fn a_viewer_can_join_anywhere_in_random_output() {
    for seed in 1..=400u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (cols, rows) = (6 + dice.roll(16), 3 + dice.roll(5));
        let output = dice.output(40, cols, rows);
        join_everywhere(
            cols as usize,
            rows as usize,
            output.as_bytes(),
            &format!("seed {seed} at {cols}x{rows}"),
        );
    }
}

/// Recorded output of real programs, named in `MUXEL_VIEWER_RECORDINGS` as
/// `COLSxROWS:FILE` with commas between them.
#[test]
#[ignore = "reads recordings that aren't in the repository"]
fn a_viewer_can_join_anywhere_in_recordings() {
    let list = std::env::var("MUXEL_VIEWER_RECORDINGS").expect("MUXEL_VIEWER_RECORDINGS");
    for item in list.split(',') {
        let (size, file) = item.split_once(':').unwrap();
        let (cols, rows) = size.split_once('x').unwrap();
        let (cols, rows) = (cols.parse().unwrap(), rows.parse().unwrap());
        let output = std::fs::read(file).unwrap();
        let mut host = Screen::new(cols, rows);
        let mut viewers = Vec::new();
        let mut joins = 0;
        for (at, byte) in output.iter().enumerate() {
            // Near every sequence, and now and then in between.
            if !host.holds_a_frame() && (at % 97 == 0 || (at < 6000 && at % 5 == 0)) {
                let mut viewer = host.joined();
                assert_same(&mut host, &mut viewer, &format!("{file}: joined at {at}"));
                joins += 1;
                if joins % 50 == 1 {
                    viewers.push((at, viewer));
                }
            }
            host.print(&[*byte]);
            for (_, viewer) in &mut viewers {
                viewer.print(&[*byte]);
            }
        }
        for (at, mut viewer) in viewers {
            assert_same(
                &mut host,
                &mut viewer,
                &format!("{file}: read on from {at}"),
            );
        }
        println!("{file}: {} bytes, {joins} joins", output.len());
    }
}

fn events(feed: &super::Feed) -> Vec<&'static str> {
    feed.events
        .iter()
        .map(|event| match event {
            ViewerEvent::Screen { .. } => "screen",
            ViewerEvent::Output(_) => "output",
        })
        .collect()
}

#[test]
fn a_viewer_that_falls_behind_gets_the_screen_again() {
    let viewers = Viewers::default();
    let (feed, _woken) = viewers.join(100);
    feed.lock().asked = true;
    viewers.printed(b"missed: the screen will show it");
    assert!(viewers.wanted());
    viewers.serve(80, 24, |scrollback| {
        assert_eq!(scrollback, 100);
        b"screen".to_vec()
    });
    viewers.printed(b"more");
    assert_eq!(events(&feed.lock()), ["screen", "output"]);

    // It takes nothing for a while. What waits stays within the limit.
    let chunk = vec![b'x'; 64 * 1024];
    for _ in 0..100 {
        viewers.printed(&chunk);
        assert!(feed.lock().waiting <= FEED_CAPACITY);
    }
    let behind = feed.lock().needs_screen;
    assert!(behind, "it can't have been handed all of that");
    assert!(events(&feed.lock()).is_empty());
    // And nothing is drawn for it until it asks.
    assert!(!viewers.wanted());
    feed.lock().asked = true;
    assert!(viewers.wanted());
}

#[test]
fn a_viewer_can_be_served_from_another_thread() {
    fn crosses_threads<T: Send + 'static>() {}
    crosses_threads::<crate::TerminalViewer>();
    crosses_threads::<std::sync::Arc<crate::TerminalSession>>();
}

#[test]
fn only_the_mouse_passes_for_the_mouse() {
    let kind = |input: &[u8]| MouseInput::parse(input);
    assert_eq!(kind(b"\x1b[<0;12;3M"), Some(MouseInput::Report));
    assert_eq!(
        kind(b"\x1b[<65;1;1M\x1b[<65;1;1M"),
        Some(MouseInput::Report)
    );
    assert_eq!(kind(b"\x1b[M !!"), Some(MouseInput::Report));
    assert_eq!(kind(b"\x1b[A\x1b[A"), Some(MouseInput::Arrows));
    assert_eq!(kind(b"\x1bOB"), Some(MouseInput::Arrows));
    for other in [
        &b""[..],
        b"ls\r",
        b"\x1b",
        b"\x1b[<0;12M",
        b"\x1b[<0;12;3;4M",
        b"\x1b[<0;12;3Mls\r",
        b"\x1b[<0;;3M",
        b"\x1b[M !",
        b"\x1b[C",
        b"\x1b[A\x1b[<0;1;1M",
    ] {
        assert_eq!(kind(other), None, "{other:?}");
    }
    let back = [&b"\x1b[<64;5;5M"[..], b"\x1b[M`!!"];
    assert!(back.into_iter().all(MouseInput::turns_back));
    let others = [&b"\x1b[<65;5;5M"[..], b"\x1b[<0;64;5M", b"\x1b[Ma!!"];
    assert!(!others.into_iter().any(MouseInput::turns_back));
}
