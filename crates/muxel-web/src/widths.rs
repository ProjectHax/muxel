//! How many cells characters take. xterm.js has its own idea of that, and where
//! it differs from muxel's terminal, the rest of a line would be out of place. So
//! the page gets a table of the widths muxel uses.

use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar as _;

/// `ui/src/widths.ts`. `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` writes it.
#[test]
fn the_page_measures_characters_as_muxel_does() {
    let mut text = String::from(
        "// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from the widths that\n\
         // muxel's terminal uses. First and last of each range, in order.\n",
    );
    for (name, width) in [("zero", 0), ("wide", 2)] {
        write!(text, "\nconst {name} = [").unwrap();
        for (at, (first, last)) in ranges(width).into_iter().enumerate() {
            text += if at % 5 == 0 { "\n  " } else { " " };
            write!(text, "{first:#x}, {last:#x},").unwrap();
        }
        text += "\n];\n";
    }
    text += "
function within(ranges: number[], code: number): boolean {
  let low = 0;
  let high = ranges.length / 2 - 1;
  while (low <= high) {
    const middle = (low + high) >> 1;
    if (code < ranges[middle * 2]!) high = middle - 1;
    else if (code > ranges[middle * 2 + 1]!) low = middle + 1;
    else return true;
  }
  return false;
}

export const isZero = (code: number): boolean => within(zero, code);
export const isWide = (code: number): boolean => within(wide, code);
";
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/src/widths.ts");
    if std::env::var_os("MUXEL_WRITE_TYPES").is_some() {
        std::fs::write(path, &text).unwrap();
    }
    let saved = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    assert_eq!(saved, text, "run with MUXEL_WRITE_TYPES=1");
}

/// The characters that take `width` cells, as ranges.
fn ranges(width: usize) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    // Control characters have no width, and never reach a cell.
    for c in (' '..=char::MAX).filter(|c| c.width() == Some(width)) {
        let code = u32::from(c);
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == code => *last = code,
            _ => ranges.push((code, code)),
        }
    }
    ranges
}
