import { expect, test } from "vitest";
import { freeOf } from "../src/free";

test("a keyboard over the page leaves what is above it", () => {
  const before = freeOf({ height: 660, offsetTop: 0, scale: 1 }, 660, 660);
  expect(before).toEqual({ height: 660, top: 0, below: 0, keyboard: false });
  const over = freeOf({ height: 324, offsetTop: 0, scale: 1 }, 660, 660);
  expect(over).toEqual({ height: 324, top: 0, below: 336, keyboard: true });
  // The browser moved it to show the field.
  const moved = freeOf({ height: 324, offsetTop: 120, scale: 1 }, 660, 660);
  expect(moved).toEqual({ height: 324, top: 120, below: 216, keyboard: true });
});

test("a keyboard that makes the page smaller leaves all of it", () => {
  const over = freeOf({ height: 380, offsetTop: 0, scale: 1 }, 380, 700);
  expect(over).toEqual({ height: 380, top: 0, below: 0, keyboard: true });
});

test("neither zooming in nor the browser's own bar is a keyboard", () => {
  const near = freeOf({ height: 330, offsetTop: 200, scale: 2 }, 660, 660);
  expect(near).toEqual({ height: 660, top: 0, below: 0, keyboard: false });
  expect(freeOf({ height: 576, offsetTop: 0, scale: 1 }, 660, 660).keyboard).toBe(false);
});
