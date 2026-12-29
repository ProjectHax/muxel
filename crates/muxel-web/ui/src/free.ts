// What a phone's keyboard leaves free of the page.

/** No bar of a browser that comes and goes is as tall. */
const LEAST_KEYBOARD = 150;

export interface Free {
  height: number;
  top: number;
  below: number;
  keyboard: boolean;
}

/**
 * `seen` is the browser's `visualViewport`: an iPhone's keyboard lies over the page, and only that
 * tells. `page` is how tall the page is, and `tallest` what was free of it at most.
 */
export function freeOf(
  seen: { height: number; offsetTop: number; scale: number },
  page: number,
  tallest: number,
): Free {
  // Somebody who has zoomed in sees less of a page that stays as it is.
  const height = Math.min(page, Math.round(seen.height * seen.scale));
  const top = seen.scale > 1.01 ? 0 : Math.max(0, Math.min(Math.round(seen.offsetTop), page - height));
  return { height, top, below: page - height - top, keyboard: tallest - height > LEAST_KEYBOARD };
}
