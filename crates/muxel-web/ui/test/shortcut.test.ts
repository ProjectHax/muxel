import { expect, test } from "vitest";
import type { Pressed } from "../src/keys";
import { parse, pressed, written } from "../src/shortcut";

const press = (key: string, code: string, ...held: string[]): Pressed => ({
  key,
  code,
  ctrlKey: held.includes("ctrl"),
  altKey: held.includes("alt"),
  shiftKey: held.includes("shift"),
  metaKey: held.includes("meta"),
  isComposing: false,
  getModifierState: () => false,
});
const is = (text: string, event: Pressed): boolean => {
  const shortcut = parse(text);
  return shortcut !== null && pressed(shortcut, event);
};

test("a shortcut needs exactly its modifiers", () => {
  expect(is("ctrl-shift-p", press("P", "KeyP", "ctrl", "shift"))).toBe(true);
  expect(is("ctrl-shift-p", press("p", "KeyP", "ctrl"))).toBe(false);
  expect(is("ctrl-p", press("P", "KeyP", "ctrl", "shift"))).toBe(false);
  expect(is("cmd-k", press("k", "KeyK", "meta"))).toBe(true);
});

test("symbols are named by what is typed", () => {
  expect(is("ctrl-}", press("}", "BracketRight", "ctrl", "shift"))).toBe(true);
  expect(is("ctrl-?", press("?", "Minus", "ctrl", "shift"))).toBe(true);
  expect(is("ctrl--", press("-", "Minus", "ctrl"))).toBe(true);
});

test("keys count where they are when Alt or an alphabet changes them", () => {
  expect(is("alt-1", press("¡", "Digit1", "alt"))).toBe(true);
  expect(is("ctrl-shift-l", press("Д", "KeyL", "ctrl", "shift"))).toBe(true);
  expect(is("ctrl-alt-left", press("ArrowLeft", "ArrowLeft", "ctrl", "alt"))).toBe(true);
});

test("what Option or AltGr types is no shortcut", () => {
  // German keyboards: Option+5 on a Mac, AltGr+7 elsewhere.
  expect(is("alt-5", press("[", "Digit5", "alt"))).toBe(false);
  const altGr = { ...press("{", "Digit7", "ctrl", "alt"), getModifierState: () => true };
  expect(is("ctrl-alt-7", altGr)).toBe(false);
  expect(is("ctrl-alt-7", press("{", "Digit7", "ctrl", "alt"))).toBe(true);
});

test("terminals keep Ctrl with a letter", () => {
  expect(parse("ctrl-s")?.plainLetter).toBe(true);
  expect(parse("ctrl-shift-s")?.plainLetter).toBe(false);
  expect(parse("ctrl-1")?.plainLetter).toBe(false);
});

test("they are written for people", () => {
  expect(written("ctrl-shift-p")).toBe("Ctrl+Shift+P");
  expect(written("ctrl--")).toBe("Ctrl+-");
});
