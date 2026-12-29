// How much room there is.

import { signal } from "@preact/signals";
import { freeOf } from "./free";

const isNarrow = matchMedia("(max-width: 767px), (pointer: coarse) and (max-height: 500px)");

/** One pane at a time, as on a phone. */
export const narrow = signal(isNarrow.matches);
const isTouched = matchMedia("(pointer: coarse)");
/** Used with a finger. */
export const byFinger = signal(isTouched.matches);
isTouched.addEventListener("change", ({ matches }) => (byFinger.value = matches));
const TEXT_SIZE = "muxel-text-size";
/** How large the letters in terminals are on a touch screen, once two fingers have changed it. */
export const textSize = signal<number | null>(rememberedSize());

function rememberedSize(): number | null {
  try {
    return Number(localStorage.getItem(TEXT_SIZE)) || null;
  } catch {
    return null;
  }
}

let kept = 0;
/** Two fingers are so many times as far apart as when `usual` letters were right. */
export function resizeText(from: number, times: number): void {
  // Halves of a pixel are the smallest steps that look different.
  textSize.value = Math.max(7, Math.min(28, Math.round(from * times * 2) / 2));
  clearTimeout(kept);
  kept = window.setTimeout(() => {
    try {
      localStorage.setItem(TEXT_SIZE, String(textSize.value));
    } catch {
      // It is only for as long as the page is open then.
    }
  }, 500);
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
