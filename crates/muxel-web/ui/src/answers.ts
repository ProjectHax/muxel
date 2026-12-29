// What makes xterm.js behave as a second screen of muxel's terminal.

import type { Terminal } from "@xterm/xterm";
import { isWide, isZero } from "./widths";

/**
 * muxel's own terminal answers what programs ask. A second answer from here would
 * arrive as if it had been typed. Colours that programs set are ignored, as muxel
 * does.
 */
export function answerNothing(terminal: Pick<Terminal, "parser">): void {
  const { parser } = terminal;
  const swallow = () => true;
  for (const id of [
    { final: "c" },
    { prefix: ">", final: "c" },
    { prefix: "=", final: "c" },
    { final: "n" },
    { prefix: "?", final: "n" },
    { final: "t" },
    { prefix: ">", final: "q" },
    { prefix: "?", final: "u" },
    { intermediates: "$", final: "p" },
    { prefix: "?", intermediates: "$", final: "p" },
  ]) {
    parser.registerCsiHandler(id, swallow);
  }
  for (const ident of [4, 10, 11, 12, 52, 104, 110, 111, 112]) {
    parser.registerOscHandler(ident, swallow);
  }
  parser.registerDcsHandler({ intermediates: "$", final: "q" }, swallow);
  parser.registerDcsHandler({ intermediates: "+", final: "q" }, swallow);
}

/** Give each character as many cells as muxel does, or lines stop matching up. */
export function useOurWidths(terminal: Pick<Terminal, "unicode">): void {
  const wcwidth = (code: number): 0 | 1 | 2 => (isZero(code) ? 0 : isWide(code) ? 2 : 1);
  terminal.unicode.register({
    version: "muxel",
    wcwidth,
    // One bit for "belongs to the character before", then two for the width.
    charProperties(code, preceding) {
      const before = (preceding >> 1) & 3;
      const width = wcwidth(code);
      return width === 0 && before !== 0 ? (before << 1) | 1 : width << 1;
    },
  });
  terminal.unicode.activeVersion = "muxel";
}
