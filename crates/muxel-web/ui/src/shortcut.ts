// Shortcuts as GPUI writes them: `ctrl-shift-p`, `ctrl-}`, `alt-1`.

import type { Pressed } from "./keys";

export interface Shortcut {
  key: string;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  /** Ctrl and a letter with nothing else, which terminals use themselves. */
  plainLetter: boolean;
}

const NAMED: Record<string, string> = {
  up: "arrowup",
  down: "arrowdown",
  left: "arrowleft",
  right: "arrowright",
  space: " ",
};

export function parse(text: string): Shortcut | null {
  // One press only. The desktop has no others by default.
  if (!text || text.includes(" ")) return null;
  // The key can be a minus itself: `ctrl--`.
  const parts = text.endsWith("--") ? [...text.slice(0, -2).split("-"), "-"] : text.split("-");
  const key = parts.pop()?.toLowerCase();
  if (!key) return null;
  const has = (...names: string[]): boolean => parts.some((part) => names.includes(part));
  const [ctrl, alt, shift, meta] = [has("ctrl"), has("alt"), has("shift"), has("cmd", "super", "win")];
  const plainLetter = /^[a-z]$/.test(key) && ctrl && !alt && !shift && !meta;
  return { key: NAMED[key] ?? key, ctrl, alt, shift, meta, plainLetter };
}

export function pressed(wanted: Shortcut, event: Pressed): boolean {
  if (wanted.ctrl !== event.ctrlKey || wanted.alt !== event.altKey || wanted.meta !== event.metaKey) {
    return false;
  }
  // AltGr types characters, though Windows calls it Ctrl+Alt.
  if (event.getModifierState("AltGraph")) return false;
  const key = event.key.toLowerCase();
  // A symbol is what the key types, with Shift or without: that isn't mentioned.
  if (/^[^a-z0-9\s]$/.test(wanted.key) && !wanted.shift) return key === wanted.key;
  if (wanted.shift !== event.shiftKey) return false;
  // With Alt, or in another alphabet, a key types something else.
  const plain = /^(?:Key|Digit)(.)$/.exec(event.code)?.[1]?.toLowerCase();
  // Option with a digit is how some keyboards on a Mac type `[` or `|`.
  const types = event.altKey && !event.ctrlKey && /^[!-/:-@[-`{-~]$/.test(key);
  return key === wanted.key || (plain === wanted.key && !types);
}

/** For reading: `Ctrl+Shift+P`. */
export function written(text: string): string {
  const shortcut = parse(text);
  if (!shortcut) return text;
  const name = text.endsWith("--") ? "-" : (text.split("-").pop() ?? "");
  return [
    shortcut.ctrl && "Ctrl",
    shortcut.alt && "Alt",
    shortcut.shift && "Shift",
    shortcut.meta && "Cmd",
    name.charAt(0).toUpperCase() + name.slice(1),
  ]
    .filter(Boolean)
    .join("+");
}
