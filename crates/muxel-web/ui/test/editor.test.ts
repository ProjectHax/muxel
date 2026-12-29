import { expect, test } from "vitest";
import { difference, lineEnd, whatNow } from "../src/draft";
import { headingId, resolve, targetOf } from "../src/links";

test("a file that changed is only taken over what wasn't edited", () => {
  const known = { text: "one", version: "1" };
  const now = { text: "two", version: "2" };
  expect(whatNow(known, "one", known)).toBe("nothing");
  expect(whatNow(known, "mine", known)).toBe("nothing");
  expect(whatNow(known, "one", now)).toBe("take");
  expect(whatNow(known, "two", now)).toBe("same");
  expect(whatNow(known, "mine", now)).toBe("ask");
});

test("only the part that differs is replaced", () => {
  const cases: [string, string][] = [
    ["", ""],
    ["abc", "abc"],
    ["", "new"],
    ["old", ""],
    ["one two three", "one 2 three"],
    ["aaa", "aa"],
    ["aa", "aaa"],
    ["abab", "ab"],
  ];
  for (const [before, after] of cases) {
    const { from, to, insert } = difference(before, after);
    expect(before.slice(0, from) + insert + before.slice(to), `${before} → ${after}`).toBe(after);
    expect(from).toBeLessThanOrEqual(to);
  }
  expect(difference("one two three", "one 2 three")).toEqual({ from: 4, to: 7, insert: "2" });
});

test("a file keeps the ends of its lines", () => {
  expect([lineEnd(""), lineEnd("a\nb\n"), lineEnd("a\r\nb\r\n"), lineEnd("a\r\nb\n")]).toEqual(["\n", "\n", "\r\n", "\n"]);
});

test("a link in a document leads to a page, a heading or a file beside it", () => {
  const from = "/srv/app/docs/guide.md";
  const file = (path: string, line: number | null = null) => ({ kind: "file", path, line });
  const cases: [string, unknown][] = [
    ["https://a.dev/x", { kind: "web", url: "https://a.dev/x" }],
    ["mailto:a@b.dev", { kind: "web", url: "mailto:a@b.dev" }],
    ["#set-up", { kind: "heading", id: "set-up" }],
    ["setup.md", file("/srv/app/docs/setup.md")],
    ["setup.md#install", file("/srv/app/docs/setup.md")],
    ["../src/main.rs#L10C4", file("/srv/app/src/main.rs", 10)],
    ["main.rs:10:5", file("/srv/app/docs/main.rs", 10)],
    ["./a%20b.md?raw=1", file("/srv/app/docs/a b.md")],
    ["/etc/hosts", file("/etc/hosts")],
    ["javascript:alert(1)", null],
    ["vscode://file/x", null],
    ["//server/share", null],
    ["", null],
  ];
  for (const [href, target] of cases) expect(targetOf(href, from), href).toEqual(target);
  // A chat has no folder to start from.
  expect(targetOf("setup.md", null)).toBeNull();
});

test("paths are put together the way the computer with the file writes them", () => {
  expect(resolve("C:\\app\\docs", "../src/a.rs")).toBe("C:/app/src/a.rs");
  expect(resolve("/a", "../../../b")).toBe("/b");
  expect(resolve("/a/b", "C:/x")).toBe("C:/x");
});

test("a heading is called what GitHub calls it", () => {
  expect(headingId("Set up: the `web` panel!")).toBe("set-up-the-web-panel");
  expect(headingId("Größe")).toBe("größe");
});
