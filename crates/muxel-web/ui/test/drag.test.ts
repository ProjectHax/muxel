import { expect, test } from "vitest";
import { moved, side, smallest } from "../src/drag";
import type { Layout } from "../src/proto";

const box = { left: 100, top: 50, width: 200, height: 100 };

test("a drop goes to the nearest edge, or the middle", () => {
  expect(side(box, 200, 100).kind).toBe("middle");
  expect(side(box, 105, 100).kind).toBe("left");
  expect(side(box, 295, 100).kind).toBe("right");
  expect(side(box, 200, 52).kind).toBe("above");
  expect(side(box, 200, 148).kind).toBe("below");
});

test("a divider moves only the panes beside it, and leaves both what they need", () => {
  const needed = [100, 100, 100];
  expect(moved([300, 300, 300], needed, 0, 50)).toEqual([350, 250, 300]);
  expect(moved([300, 300], needed, 0, -1000)).toEqual([100, 500]);
  expect(moved([300, 300], needed, 0, 1000)).toEqual([500, 100]);
  // One that is smaller already doesn't jump.
  expect(moved([40, 300], needed, 0, 0)).toEqual([40, 300]);
  expect(moved([40, 300], needed, 0, -10)).toEqual([40, 300]);
});

test("panes side by side need the width of all, and stacked ones that of the widest", () => {
  const pane: Layout = { kind: "tabs", id: "a", panes: ["a"], active: 0 };
  const split = (stacked: boolean, ...parts: Layout[]): Layout => ({
    kind: "split",
    key: "k",
    stacked,
    sizes: parts.map(() => 1),
    parts,
  });
  expect(smallest(split(false, pane, pane), "width")).toBe(680);
  expect(smallest(split(true, pane, pane), "width")).toBe(340);
  expect(smallest(split(true, split(false, pane, pane), pane), "width")).toBe(680);
  expect(smallest(split(true, pane, split(true, pane, pane)), "height")).toBe(360);
});
