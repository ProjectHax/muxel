// Which key presses go to a terminal as keys, and which are left to the browser.

import type { Key } from "./proto";

export const isMac = /Mac|iPhone|iPad/.test(navigator.platform);

/** The browser's names for keys, as GPUI calls them. */
const NAMED: Record<string, string> = {
  Enter: "enter",
  Tab: "tab",
  Backspace: "backspace",
  Delete: "delete",
  Escape: "escape",
  Insert: "insert",
  Home: "home",
  End: "end",
  PageUp: "pageup",
  PageDown: "pagedown",
  ArrowUp: "up",
  ArrowDown: "down",
  ArrowLeft: "left",
  ArrowRight: "right",
};

/** The parts of a `KeyboardEvent` that matter here. */
export type Pressed = Pick<
  KeyboardEvent,
  "key" | "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey" | "isComposing"
> & { getModifierState(name: string): boolean };

/** What to do with a key press in a terminal. */
export type Meaning =
  /** Send this key. */
  | { press: Key }
  /** Just characters: they arrive as input. */
  | "text"
  /** The browser copies, pastes or does whatever it does. */
  | "browser";

export function meaning(event: Pressed, mac: boolean, hasSelection: boolean): Meaning {
  // An on-screen keyboard or an input method says no more than this.
  const unnamed = ["Dead", "Process", "Unidentified"].includes(event.key);
  if (event.isComposing || unnamed) return "text";
  const { ctrlKey: ctrl, altKey: alt, shiftKey: shift, metaKey: platform } = event;
  const send = (key: string): Meaning => ({ press: { key, ctrl, alt, shift, platform } });

  const named = NAMED[event.key] ?? (/^F\d{1,2}$/.test(event.key) ? event.key.toLowerCase() : null);
  if (named) return platform && !mac ? "browser" : send(named);
  // Shift, Control and the like by themselves.
  if (event.key.length > 1 && !/[^\x00-\x7f]/.test(event.key)) return "browser";

  // Command on a Mac, and Ctrl+Shift elsewhere, are for the browser: copy, paste,
  // a new tab. Ctrl+C copies when something is selected, Ctrl+V always pastes.
  if (platform) return "browser";
  // AltGr types characters, though Windows calls it Ctrl+Alt.
  if (event.getModifierState("AltGraph")) return "text";
  if (ctrl && !mac && !alt) {
    const letter = event.key.toLowerCase();
    if (shift || letter === "v" || (letter === "c" && hasSelection)) return "browser";
  }
  if (ctrl) return send(plainKey(event));
  // Option on a Mac types characters such as å; anywhere else Alt is a prefix.
  if (alt && !(mac && /[^\x00-\x7f]/.test(event.key))) return send(plainKey(event));
  return "text";
}

/** The key without what Shift, Alt or another alphabet make of it. */
function plainKey(event: Pressed): string {
  if (/^[\x21-\x7e]$/.test(event.key)) return event.key.toLowerCase();
  if (event.key === " ") return "space";
  const letter = /^(?:Key|Digit)(.)$/.exec(event.code)?.[1];
  return (letter ?? event.key).toLowerCase();
}
