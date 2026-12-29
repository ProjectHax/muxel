import { expect, test } from "vitest";
import { glided, glides, scrolledBack, Speed, Steps, turnedOn, wheelOf } from "../src/touch";

test("movement becomes whole rows, and nothing of it is lost", () => {
  const steps = new Steps();
  let rows = 0;
  for (let i = 0; i < 100; i++) {
    steps.add(1.75);
    rows += steps.take(17.5);
  }
  expect(rows).toBe(10);
  steps.add(-34);
  expect(steps.take(17)).toBe(-2);
  steps.add(16);
  steps.clear();
  steps.add(16);
  expect(steps.take(17)).toBe(0);
});

test("a finger throws with the speed it has when it leaves", () => {
  const speed = new Speed();
  expect(speed.when(0)).toBe(0);
  for (let at = 0; at <= 200; at += 10) speed.add(at, at < 100 ? 0 : (at - 100) * 2);
  expect(speed.when(205)).toBeCloseTo(2);
  // It rested first.
  expect(speed.when(300)).toBe(0);
});

test("what is thrown slows down and stops", () => {
  expect(glided(2, 0)).toBe(0);
  expect(glided(2, 100)).toBeLessThan(200);
  expect(glided(-2, 5000)).toBeCloseTo(-650, 0);
  expect(glides(2, 100)).toBe(true);
  expect(glides(-2, 5000)).toBe(false);
  expect(glides(0, 0)).toBe(false);
});

test("the wheel is told from the rest of the mouse", () => {
  expect(wheelOf("\x1b[<64;20;11M")).toBe("back");
  expect(wheelOf("\x1b[<65;20;11M")).toBe("on");
  expect(wheelOf("\x1b[M`!!")).toBe("back");
  expect(wheelOf("\x1b[Ma!!")).toBe("on");
  for (const other of ["\x1b[<0;64;11M", "\x1b[<66;1;1M", "\x1b[M !!", "\x1b[A", "x"]) {
    expect(wheelOf(other)).toBe(null);
  }
  expect(turnedOn("\x1b[<64;20;11M")).toBe("\x1b[<65;20;11M");
  expect(turnedOn("\x1b[M`!!")).toBe("\x1b[Ma!!");
});

test("the screen says who scrolled back", () => {
  const row = (text: string) => text.padStart(39);
  const [first, bar] = ["271", "[muxel_Dem<m>\"host\" 21:24 28-Dec-26"];
  expect(scrolledBack([row("21:22:52 [10/281]"), first, bar], 39)).toEqual({ by: "tmux", rows: 10 });
  expect(scrolledBack([bar, row("[0/281]"), first], 39)).toEqual({ by: "tmux", rows: 0 });
  expect(scrolledBack([first, "  - line  Jump to bottom (ctrl+end) ↓ ", bar], 39)).toEqual({ by: "keys" });
  for (const rows of [["Compiling [3/10]"], [row("[9/3]")], [first, first, first, row("[1/2]")], []]) {
    expect(scrolledBack(rows, 39)).toBe(null);
  }
});
