// How large the letters in terminals are. Each device has its own size, in a cookie. The
// desktop's isn't used: its size and zoom are for the screen it is on.

/** muxel keeps it for longer than Safari would by itself, and from the pages it passes on. */
const COOKIE = "muxel-text-size";
const KEPT_SECONDS = 400 * 24 * 60 * 60;
export const SMALLEST = 7;
export const LARGEST = 28;

/** Halves of a pixel are the smallest steps that look different. */
export const possible = (size: number): number =>
  Math.max(SMALLEST, Math.min(LARGEST, Math.round(size * 2) / 2));

/** The size among all of the page's `cookies`, unless none was chosen. */
export function chosenIn(cookies: string): number | null {
  const kept = cookies.split(";").find((cookie) => cookie.trim().startsWith(`${COOKIE}=`));
  const size = Number(kept?.split("=")[1]);
  return size > 0 ? possible(size) : null;
}

export const cookieFor = (size: number | null): string =>
  `${COOKIE}=${size ?? ""}; Path=/; SameSite=Strict; Max-Age=${size === null ? 0 : KEPT_SECONDS}`;
