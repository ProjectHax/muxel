// How much room there is.

import { computed, effect, signal } from "@preact/signals";
import { freeOf } from "./free";
import { chosenIn, cookieFor, possible } from "./letters";

const isNarrow = matchMedia("(max-width: 767px), (pointer: coarse) and (max-height: 500px)");

/** One pane at a time, as on a phone. */
export const narrow = signal(isNarrow.matches);
const isTouched = matchMedia("(pointer: coarse)");
/** Used with a finger. */
export const byFinger = signal(isTouched.matches);
isTouched.addEventListener("change", ({ matches }) => (byFinger.value = matches));
/** How large the letters in terminals and code are, if that was chosen on this device. */
export const chosenSize = signal(chosenIn(document.cookie));
/** Small enough on a phone for the lines that agents write. */
export const usualSize = computed(() => (narrow.value ? 11 : 13));
export const textSize = computed(() => chosenSize.value ?? usualSize.value);
effect(() => document.documentElement.style.setProperty("--code-size", `${textSize.value}px`));

let kept = 0;
/** Nothing goes back to the usual size. */
export function resizeText(to: number | null): void {
  chosenSize.value = to === null ? null : possible(to);
  // Two fingers change it many times on their way.
  clearTimeout(kept);
  kept = window.setTimeout(() => (document.cookie = cookieFor(chosenSize.value)), 300);
}

/** A phone's keyboard is up. */
export const keyboardUp = signal(false);

/** How long a browser moves the page about to show a field. */
const MOVES = 120;

/** Lay the page out in what the keyboard leaves of it, for as long as it is up. */
export function keepAboveKeyboard(): () => void {
  const seen = window.visualViewport;
  if (!seen) return () => {};
  const root = document.documentElement;
  let tallest = 0;
  let width = 0;
  let later = 0;
  const fit = (): void => {
    if (!byFinger.value) return;
    if (root.clientWidth !== width) tallest = 0;
    width = root.clientWidth;
    tallest = Math.max(tallest, freeOf(seen, root.clientHeight, 0).height);
    const { height, top, below, keyboard } = freeOf(seen, root.clientHeight, tallest);
    const style = { "--free": height, "--free-top": top, "--free-below": below, "--free-edge": 0 };
    for (const [name, value] of Object.entries(style)) {
      if (keyboard) root.style.setProperty(name, `${value}px`);
      else root.style.removeProperty(name);
    }
    if (keyboard && !keyboardUp.value) requestAnimationFrame(showField);
    keyboardUp.value = keyboard;
    clearTimeout(later);
    // It fits now, so there is nothing to move it for.
    later = window.setTimeout(() => {
      if (seen.scale < 1.01 && (seen.offsetTop > 0 || scrollY > 0)) scrollTo(0, 0);
    }, MOVES);
  };
  fit();
  seen.addEventListener("resize", fit);
  seen.addEventListener("scroll", fit);
  return () => {
    seen.removeEventListener("resize", fit);
    seen.removeEventListener("scroll", fit);
  };
}

/** What is typed in can be further down in a list that has just become shorter. */
function showField(): void {
  const field = document.activeElement;
  if (field && !field.closest(".xterm")) field.scrollIntoView({ block: "nearest" });
}

/** The page is in front, and not behind another app or a locked screen. */
export const pageSeen = signal(document.visibilityState === "visible");
document.addEventListener("visibilitychange", () => (pageSeen.value = document.visibilityState === "visible"));

/** The sidebar: a drawer on a narrow screen, and there until closed on a wide one. */
export const drawer = signal(false);
/** The project's files on the left, and what changed in it on the right. */
export const filesOpen = signal(false);
export const changesOpen = signal(false);

isNarrow.addEventListener("change", ({ matches }) => (narrow.value = matches));
