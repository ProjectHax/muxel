// Where a link in a document leads.

export type Target =
  | { kind: "web"; url: string }
  | { kind: "heading"; id: string }
  | { kind: "file"; path: string; line: number | null };

/** `path` from `folder`, without `.` and `..`. Windows takes `/` as well. */
export function resolve(folder: string, path: string): string {
  if (/^([/\\]|[a-z]:)/i.test(path)) return path;
  const names = `${folder}/${path}`.split(folder.includes("/") ? "/" : /[/\\]/);
  const found: string[] = [];
  names.forEach((name, index) => {
    if (name === "..") found.length > 1 && found.pop();
    else if (name !== "." && (name !== "" || index === 0)) found.push(name);
  });
  return found.join("/");
}

/** `href` in the document at `from`. Nothing for what muxel doesn't open. */
export function targetOf(href: string, from: string | null): Target | null {
  if (href.startsWith("#")) return { kind: "heading", id: decoded(href.slice(1)) };
  if (/^(https?|mailto):/i.test(href)) return { kind: "web", url: href };
  if (from === null || !href || href.startsWith("//")) return null;
  const at = /^(.+?):(\d+)(?::\d+)?$/.exec(href);
  // `C:` is a drive, and anything longer some other program's address.
  if (!at && /^[a-z][a-z\d+.-]+:/i.test(href)) return null;
  const [, path = "", line] = at ?? [];
  const [bare = "", after = ""] = (at ? path : href).split("#", 2);
  const anchor = /^L(\d+)/.exec(after)?.[1];
  const folder = from.replace(/[/\\]?[^/\\]*$/, "");
  const file = decoded(bare.replace(/\?.*$/, ""));
  if (!file) return null;
  return { kind: "file", path: resolve(folder, file), line: Number(line ?? anchor) || null };
}

function decoded(text: string): string {
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}

/** The name that GitHub gives a heading. */
export const headingId = (text: string): string =>
  text
    .trim()
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\p{M}_\- ]/gu, "")
    .replaceAll(" ", "-");
