import { expect, test } from "vitest";
import { chosenIn, cookieFor, possible } from "../src/letters";

test("the size comes back from the page's cookies", () => {
  const cookie = cookieFor(12.5).split(";")[0];
  expect(chosenIn(`theme=dark; ${cookie}; other-muxel-text-size=20`)).toBe(12.5);
  expect(chosenIn("theme=dark")).toBeNull();
  expect(chosenIn("")).toBeNull();
});

test("nothing makes the letters unreadable or larger than the screen", () => {
  expect(chosenIn("muxel-text-size=900")).toBe(28);
  expect(chosenIn("muxel-text-size=0.1")).toBe(7);
  for (const odd of ["", "-4", "0", "large", "NaN"]) expect(chosenIn(`muxel-text-size=${odd}`)).toBeNull();
  expect(possible(11.26)).toBe(11.5);
});

test("no size of its own removes the cookie", () => {
  expect(cookieFor(null)).toContain("Max-Age=0");
});
