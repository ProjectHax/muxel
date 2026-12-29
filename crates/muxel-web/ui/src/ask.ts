// Requests to muxel, and what shows that this page may make them.

import type { SignedIn } from "./proto";

/**
 * Half of the session. The other half is a cookie, and a browser sends those to
 * every port of a computer. Storage belongs to this address and port alone.
 */
const NAME = "muxel-key";
/** For a browser that has no storage for this page. */
let kept: string | null = null;

function key(): string | null {
  try {
    // Read each time: another tab may have signed in since.
    return localStorage.getItem(NAME) ?? kept;
  } catch {
    return kept;
  }
}

export function keep(session: SignedIn | null): void {
  kept = session && session.key;
  try {
    if (kept === null) localStorage.removeItem(NAME);
    else localStorage.setItem(NAME, kept);
  } catch {
    // `kept` has it until the page is closed.
  }
}

export function ask(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  const shown = key();
  if (shown !== null) headers.set("X-Muxel-Key", shown);
  return fetch(path, { ...init, headers });
}

/** Where the live connection to a workspace is. It can't carry a header. */
export function live(workspace: string): string {
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const shown = key();
  const query = shown === null ? "" : `?key=${encodeURIComponent(shown)}`;
  return `${scheme}://${location.host}/w/${workspace}/live${query}`;
}
