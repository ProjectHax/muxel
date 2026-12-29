import { expect, test } from "vitest";
import { canStage, canUnstage, folderOf, markOf, nameOf, pathOf, rowsOf, statusesOf, treeOf } from "../src/tree";

test("folders come first, and only open ones show what is in them", () => {
  const tree = treeOf(["b.md", "a10.txt", "a9.txt", "src/main.rs", "src/ui/app.rs"], ["new/empty"]);
  const shown = (open: string[]) =>
    rowsOf(tree, new Set(open)).map(({ path, depth, open }) => `${depth}${open === null ? "" : open ? "-" : "+"}${path}`);
  expect(shown([])).toEqual(["0+new", "0+src", "0a9.txt", "0a10.txt", "0b.md"]);
  expect(shown(["src", "new", "src/gone"])).toEqual([
    "0-new",
    "1+new/empty",
    "0-src",
    "1+src/ui",
    "1src/main.rs",
    "0a9.txt",
    "0a10.txt",
    "0b.md",
  ]);
});

test("a folder has the loudest mark below it", () => {
  const change = (status: string, path: string) => ({ status, path, was: null });
  const found = statusesOf({
    listedIn: { top: "/repo", prefix: "app/" },
    files: [change(" M", "app/src/a.rs"), change("??", "app/src/ui/new.rs"), change("UU", "other/x")],
  });
  expect(Object.fromEntries(found)).toEqual({
    "src/a.rs": " M",
    src: "??",
    "src/ui": "??",
    "src/ui/new.rs": "??",
  });
});

test("git's two characters come to one letter, and to what can be done", () => {
  const table: [string, string, boolean, boolean][] = [
    ["UU", "!", true, false],
    ["DD", "!", true, false],
    ["??", "?", true, false],
    ["A ", "A", false, true],
    [" M", "M", true, false],
    ["MM", "M", true, true],
    ["R ", "R", false, true],
    [" D", "D", true, false],
  ];
  for (const [status, letter, stage, unstage] of table) {
    expect([markOf(status).letter, canStage(status), canUnstage(status)], status).toEqual([letter, stage, unstage]);
  }
});

test("paths come apart at the last slash", () => {
  expect([nameOf("a/b.txt"), folderOf("a/b.txt"), nameOf("b"), folderOf("b")]).toEqual(["b.txt", "a", "b", ""]);
});

test("a changed file is in the project's folder, or beside it", () => {
  const listedIn = { top: "/repo", prefix: "app/" };
  expect(pathOf("app/src/a.rs", listedIn)).toBe("src/a.rs");
  expect(pathOf("other/x", listedIn)).toBe("/repo/other/x");
  expect(pathOf("x", null)).toBeNull();
});
