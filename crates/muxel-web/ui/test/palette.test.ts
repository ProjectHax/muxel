import { expect, test } from "vitest";
import { matches } from "../src/matches";

test("every word has to be somewhere, in any order", () => {
  const item = { label: "Split right", mark: "Panes" };
  expect(matches(item, "")).toBe(true);
  expect(matches(item, "right SPL")).toBe(true);
  expect(matches(item, "panes split")).toBe(true);
  expect(matches(item, "split left")).toBe(false);
});
