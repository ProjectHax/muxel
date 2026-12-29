// What to do when a file changes while it is open.

export interface Known {
  text: string;
  /** What muxel calls this text. Nothing if there is no file. */
  version: string | null;
}

/**
 * `known` is what `mine` was made from, and `now` what the file holds.
 *
 * - `nothing`: it is still the same file.
 * - `same`: someone wrote what is here.
 * - `take`: nothing was typed here, so the new text can be shown.
 * - `ask`: both changed.
 */
export function whatNow(known: Known, mine: string, now: Known): "nothing" | "same" | "take" | "ask" {
  if (known.version === now.version) return "nothing";
  if (mine === now.text) return "same";
  return mine === known.text ? "take" : "ask";
}

/** The one part that turns `before` into `after`, so that the cursor can stay. */
export function difference(before: string, after: string): { from: number; to: number; insert: string } {
  let from = 0;
  const shorter = Math.min(before.length, after.length);
  while (from < shorter && before[from] === after[from]) from++;
  let end = 0;
  while (end < shorter - from && before[before.length - 1 - end] === after[after.length - 1 - end]) end++;
  return { from, to: before.length - end, insert: after.slice(from, after.length - end) };
}

/**
 * How lines end, so that saving a file changes no other line. One that mixes both keeps
 * its `\r` as characters.
 */
export function lineEnd(text: string): "\n" | "\r\n" {
  const all = text.split("\n").length - 1;
  return all > 0 && text.split("\r\n").length - 1 === all ? "\r\n" : "\n";
}
