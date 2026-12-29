import { expect, test } from "vitest";
import { parseDiff, sideBySide } from "../src/diff";

const DIFF = `diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,4 @@ fn main
 one
-two
+TWO
+2.5
 three
@@ -10 +11 @@
--- not a header
+++ nor this
\\ No newline at end of file
diff --git a/pic.png b/pic.png
index 1..2 100644
Binary files a/pic.png and b/pic.png differ
diff --git "a/\\303\\244.txt" "b/\\303\\244.txt"
deleted file mode 100644
--- "a/\\303\\244.txt"
+++ /dev/null
@@ -1 +0,0 @@
-x
`;

test("a diff is files with numbered lines", () => {
  const files = parseDiff(DIFF);
  expect(files.map(({ path, added, removed }) => [path, added, removed])).toEqual([
    ["src/a.rs", 3, 2],
    ["pic.png", 0, 0],
    ["ä.txt", 0, 1],
  ]);
  const lines = files[0]?.lines.map(({ kind, old, new: now, text }) => [kind, old, now, text]);
  expect(lines).toEqual([
    ["hunk", null, null, "@@ -1,3 +1,4 @@ fn main"],
    ["same", 1, 1, "one"],
    ["removed", 2, null, "two"],
    ["added", null, 2, "TWO"],
    ["added", null, 3, "2.5"],
    ["same", 3, 4, "three"],
    ["hunk", null, null, "@@ -10 +11 @@"],
    ["removed", 10, null, "-- not a header"],
    ["added", null, 11, "++ nor this"],
    ["note", null, null, "\\ No newline at end of file"],
  ]);
  expect(files[1]?.lines.map(({ text }) => text)).toEqual(["Binary files a/pic.png and b/pic.png differ"]);
});

test("text that is no diff is shown as it is", () => {
  const files = parseDiff("There are no changes\n");
  expect(files).toHaveLength(1);
  expect(files[0]?.path).toBeNull();
  expect(files[0]?.lines[0]?.text).toBe("There are no changes");
  expect(parseDiff("")).toEqual([]);
});

test("a renamed file has the name it got", () => {
  const [file] = parseDiff("diff --git a/old name b/new\nsimilarity index 100%\nrename from old name\nrename to new\n");
  expect(file?.path).toBe("new");
});

test("what was removed stands next to what replaced it", () => {
  const [file] = parseDiff(DIFF);
  const pairs = sideBySide(file?.lines ?? []).map(({ left, right }) => [left?.text ?? null, right?.text ?? null]);
  expect(pairs.slice(1, 5)).toEqual([
    ["one", "one"],
    ["two", "TWO"],
    [null, "2.5"],
    ["three", "three"],
  ]);
});
