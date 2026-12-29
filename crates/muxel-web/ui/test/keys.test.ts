import { expect, test } from "vitest";
import { meaning, type Pressed } from "../src/keys";

function key(name: string, more: Partial<Pressed> & { altGraph?: boolean } = {}): Pressed {
  return {
    key: name,
    code: "",
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    isComposing: false,
    getModifierState: (modifier) => modifier === "AltGraph" && more.altGraph === true,
    ...more,
  };
}

const plain = { ctrl: false, alt: false, shift: false, platform: false };
const elsewhere = (event: Pressed, selected = false) => meaning(event, false, selected);
const onMac = (event: Pressed) => meaning(event, true, false);

test("characters are text, whatever makes them", () => {
  expect(elsewhere(key("a"))).toBe("text");
  expect(elsewhere(key("É", { shiftKey: true }))).toBe("text");
  expect(elsewhere(key("Dead"))).toBe("text");
  expect(elsewhere(key("Unidentified"))).toBe("text");
  expect(elsewhere(key("Enter", { isComposing: true }))).toBe("text");
  expect(elsewhere(key("@", { ctrlKey: true, altKey: true, altGraph: true }))).toBe("text");
  expect(onMac(key("å", { altKey: true, code: "KeyA" }))).toBe("text");
});

test("other keys are sent by name", () => {
  expect(elsewhere(key("Enter", { shiftKey: true }))).toEqual({
    press: { ...plain, key: "enter", shift: true },
  });
  expect(elsewhere(key("F12"))).toEqual({ press: { ...plain, key: "f12" } });
  expect(elsewhere(key("c", { ctrlKey: true }))).toEqual({
    press: { ...plain, key: "c", ctrl: true },
  });
  expect(elsewhere(key("b", { altKey: true }))).toEqual({
    press: { ...plain, key: "b", alt: true },
  });
  // Ctrl works on the key, not on the letter another alphabet has there.
  expect(elsewhere(key("с", { ctrlKey: true, code: "KeyC" }))).toEqual({
    press: { ...plain, key: "c", ctrl: true },
  });
});

test("the browser keeps its shortcuts, and copying and pasting", () => {
  expect(elsewhere(key("Shift", { shiftKey: true }))).toBe("browser");
  expect(elsewhere(key("c", { ctrlKey: true }), true)).toBe("browser");
  expect(elsewhere(key("v", { ctrlKey: true }))).toBe("browser");
  expect(elsewhere(key("C", { ctrlKey: true, shiftKey: true }))).toBe("browser");
  expect(onMac(key("c", { metaKey: true }))).toBe("browser");
  // On a Mac those are with Command, so Ctrl is the terminal's.
  expect(onMac(key("v", { ctrlKey: true }))).toEqual({
    press: { ...plain, key: "v", ctrl: true },
  });
});
