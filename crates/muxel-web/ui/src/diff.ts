// What git prints as a diff, taken apart into files and lines.

export interface Line {
  kind: "same" | "added" | "removed" | "hunk" | "note";
  text: string;
  /** Its number in the file before, and after. */
  old: number | null;
  new: number | null;
}

export interface FileDiff {
  /** Nothing for lines that belong to no file, such as why there is no diff. */
  path: string | null;
  lines: Line[];
  added: number;
  removed: number;
}

export function parseDiff(text: string): FileDiff[] {
  const files: FileDiff[] = [];
  let file: FileDiff | null = null;
  /** How many lines of the hunk are still to come, before and after. */
  let left = { old: 0, new: 0 };
  let at = { old: 0, new: 0 };
  const open = (path: string | null): FileDiff => {
    file = { path, lines: [], added: 0, removed: 0 };
    files.push(file);
    return file;
  };
  const rows = text.split("\n");
  if (rows.at(-1) === "") rows.pop();
  for (const row of rows) {
    const here: FileDiff | null = file;
    if (here && (left.old > 0 || left.new > 0)) {
      const sign = row[0];
      const line = { text: row.slice(1), old: null, new: null };
      if (sign === "+") {
        left.new--;
        (here as FileDiff).added++;
        (here as FileDiff).lines.push({ ...line, kind: "added", new: at.new++ });
      } else if (sign === "-") {
        left.old--;
        (here as FileDiff).removed++;
        (here as FileDiff).lines.push({ ...line, kind: "removed", old: at.old++ });
      } else if (sign === "\\") {
        (here as FileDiff).lines.push({ ...line, kind: "note", text: row });
      } else {
        left.old--;
        left.new--;
        (here as FileDiff).lines.push({ ...line, kind: "same", old: at.old++, new: at.new++ });
      }
      continue;
    }
    const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(row);
    if (hunk) {
      at = { old: Number(hunk[1]), new: Number(hunk[3]) };
      left = { old: Number(hunk[2] ?? 1), new: Number(hunk[4] ?? 1) };
      (here ?? open(null)).lines.push({ kind: "hunk", text: row, old: null, new: null });
    } else if (row.startsWith("diff --")) {
      open(pathIn(row));
    } else if (here && (row.startsWith("+++ ") || row.startsWith("--- "))) {
      const path = quoted(row.slice(4).replace(/\t.*$/, ""));
      if (path !== "/dev/null") (here as FileDiff).path = path.replace(/^[a-z]\//, "");
    } else if (row.startsWith("index ")) {
      // Of no use to a reader.
    } else {
      (here ?? open(null)).lines.push({ kind: "note", text: row, old: null, new: null });
    }
  }
  return files;
}

/** The file of `diff --git a/x b/x`, for one that has no lines to say it. */
function pathIn(row: string): string {
  const combined = /^diff --(?:cc|combined) (.*)$/.exec(row);
  if (combined) return quoted(combined[1] ?? "");
  const both = row.replace(/^diff --git /, "");
  const last = /("(?:[^"\\]|\\.)*")$/.exec(both)?.[1];
  if (last) return quoted(last).replace(/^b\//, "");
  // Both are the same unless it was renamed, and then the notes have the names.
  const half = both.slice((both.length + 1) / 2);
  return (both.length % 2 ? half : (both.split(" b/").at(-1) ?? both)).replace(/^b\//, "");
}

/** A name with unusual characters, as git writes it: `"a\303\244"`. */
function quoted(name: string): string {
  if (!name.startsWith('"')) return name;
  const named: Record<string, number> = { a: 7, b: 8, t: 9, n: 10, v: 11, f: 12, r: 13 };
  const bytes: number[] = [];
  const inside = name.slice(1, -1);
  for (const [part, octal, plain] of inside.matchAll(/\\([0-7]{3})|\\(.)|[^\\]/gsu)) {
    if (octal) bytes.push(parseInt(octal, 8));
    else if (plain && named[plain]) bytes.push(named[plain]);
    else bytes.push(...new TextEncoder().encode(plain ?? part));
  }
  return new TextDecoder().decode(new Uint8Array(bytes));
}

export interface Pair {
  left: Line | null;
  right: Line | null;
}

/** The lines side by side: what was removed next to what came in its place. */
export function sideBySide(lines: Line[]): Pair[] {
  const pairs: Pair[] = [];
  let removed: Line[] = [];
  let added: Line[] = [];
  const flush = (): void => {
    for (let at = 0; at < Math.max(removed.length, added.length); at++) {
      pairs.push({ left: removed[at] ?? null, right: added[at] ?? null });
    }
    removed = [];
    added = [];
  };
  for (const line of lines) {
    if (line.kind === "removed") {
      if (added.length) flush();
      removed.push(line);
    } else if (line.kind === "added") added.push(line);
    else {
      flush();
      pairs.push({ left: line, right: line });
    }
  }
  flush();
  return pairs;
}
