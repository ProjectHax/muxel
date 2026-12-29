// A project's files as rows: folders that open and close, with git's marks.

import type { Changes } from "./proto";

export interface Row {
  /** From the project's folder. */
  path: string;
  name: string;
  depth: number;
  /** Whether it is open, or nothing for a file. */
  open: boolean | null;
}

interface Folder {
  folders: Map<string, Folder>;
  files: string[];
}

const empty = (): Folder => ({ folders: new Map(), files: [] });
const inOrder = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
const byName = (a: string, b: string): number => inOrder.compare(a, b) || (a < b ? -1 : 1);

export function treeOf(files: string[], folders: string[]): Folder {
  const root = empty();
  const folder = (names: string[]): Folder => {
    let at = root;
    for (const name of names) {
      const next = at.folders.get(name) ?? empty();
      at.folders.set(name, next);
      at = next;
    }
    return at;
  };
  for (const path of folders) folder(path.split("/"));
  for (const path of files) {
    const names = path.split("/");
    const name = names.pop();
    if (name) folder(names).files.push(name);
  }
  return root;
}

/** The rows on the screen while the folders in `open` are. */
export function rowsOf(tree: Folder, open: ReadonlySet<string>, below = "", depth = 0): Row[] {
  const folders = [...tree.folders].sort(([a], [b]) => byName(a, b));
  return [
    ...folders.flatMap(([name, folder]) => {
      const path = below + name;
      const isOpen = open.has(path);
      const row = { path, name, depth, open: isOpen };
      return isOpen ? [row, ...rowsOf(folder, open, `${path}/`, depth + 1)] : [row];
    }),
    ...[...tree.files].sort(byName).map((name) => ({ path: below + name, name, depth, open: null })),
  ];
}

/** The kind of a change, and the letter for it. */
export type Mark = { letter: string; kind: "conflict" | "new" | "added" | "modified" | "deleted" | "other" };

export function isConflict([x, y]: string): boolean {
  return x === "U" || y === "U" || (x === y && (x === "D" || x === "A"));
}

/** What the two characters of `git status` come to. */
export function markOf(status: string): Mark {
  const [x = " ", y = " "] = status;
  if (isConflict(status)) return { letter: "!", kind: "conflict" };
  if (x === "?" || y === "?") return { letter: "?", kind: "new" };
  switch (x === " " ? y : x) {
    case "A":
      return { letter: "A", kind: "added" };
    case "M":
    case "T":
      return { letter: "M", kind: "modified" };
    case "D":
      return { letter: "D", kind: "deleted" };
    case "R":
      return { letter: "R", kind: "other" };
    case "C":
      return { letter: "C", kind: "other" };
    default:
      return { letter: "·", kind: "other" };
  }
}

/** Something that isn't staged yet, so there is something to add. */
export const canStage = ([, y]: string): boolean => y !== " " && y !== undefined;
export const canUnstage = (status: string): boolean =>
  !isConflict(status) && status[0] !== " " && status[0] !== "?";

const loudness = (status: string): number =>
  isConflict(status) ? 3 : status.includes("?") ? 2 : 1;

/**
 * The status of each changed file, by its path from the project's folder, and of each
 * folder the loudest one below it: git only speaks of files.
 */
export function statusesOf({ files, listedIn }: Changes): Map<string, string> {
  const prefix = listedIn?.prefix ?? "";
  const found = new Map<string, string>();
  for (const { path, status } of files) {
    if (!path.startsWith(prefix)) continue;
    const names = path.slice(prefix.length).split("/");
    for (let length = names.length; length > 0; length--) {
      const at = names.slice(0, length).join("/");
      const before = found.get(at);
      if (before === undefined || loudness(status) > loudness(before)) found.set(at, status);
    }
  }
  return found;
}

/** Where a changed file is: from the project's folder, or in full if it is outside. */
export function pathOf(path: string, listedIn: Changes["listedIn"]): string | null {
  if (!listedIn) return null;
  return path.startsWith(listedIn.prefix) ? path.slice(listedIn.prefix.length) : `${listedIn.top}/${path}`;
}

export const nameOf = (path: string): string => path.slice(path.search(/[^/\\]*$/));
export const folderOf = (path: string): string => path.slice(0, Math.max(0, path.lastIndexOf("/")));
