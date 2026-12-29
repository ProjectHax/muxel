// Pages that are served on the computer muxel runs on. This browser may be elsewhere,
// so muxel relays them, each at a port of its own above the panel's.

import { ask } from "./ask";
import { t } from "./i18n";
import { answerOf } from "./look";
import type { RelayedPage } from "./proto";

/** Whether `url` is an address that only the computer muxel runs on can open. */
export function isLocal(url: string): boolean {
  try {
    const { protocol, hostname } = new URL(url);
    if (protocol !== "http:" && protocol !== "https:") return false;
    return /^(localhost|.+\.localhost|127(\.\d+){3}|0\.0\.0\.0|\[::1?\])$/.test(hostname);
  } catch {
    return false;
  }
}

/** What someone typed, as an address: `:3000`, `localhost:3000/docs` or a whole one. */
export function addressOf(typed: string): string | null {
  const text = typed.trim();
  if (!text) return null;
  if (/^:?\d{2,5}(\/|$)/.test(text)) return `http://localhost:${text.replace(/^:/, "")}`;
  const whole = /^[a-z][a-z\d+.-]*:\/\//i.test(text);
  const address = whole ? text : `${isLocal(`http://${text}`) ? "http" : "https"}://${text}`;
  try {
    const { protocol, href } = new URL(address);
    return protocol === "http:" || protocol === "https:" ? href : null;
  } catch {
    return null;
  }
}

/** Where this browser finds a local page, and whether something answers there. */
export async function relayed(url: string): Promise<{ address: string; answers: boolean }> {
  if (/^https:/i.test(url)) throw new Error(t("muxel only relays pages with an http:// address"));
  const init = { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ url }) };
  const { port, rest, answers } = (await (await answerOf(ask("/api/relay", init))).json()) as RelayedPage;
  return { address: `${location.protocol}//${location.hostname}:${port}${rest}`, answers };
}

/** `url` for a link, if it is a web page's: it can come from a repository or a tool. */
export const webLink = (url: string): string | undefined => (/^https?:\/\//i.test(url) ? url : undefined);
