// How much room there is.

import { signal } from "@preact/signals";

const isNarrow = matchMedia("(max-width: 767px), (pointer: coarse) and (max-height: 500px)");

/** One pane at a time, as on a phone. */
export const narrow = signal(isNarrow.matches);
/** The sidebar: a drawer on a narrow screen, and there until closed on a wide one. */
export const drawer = signal(false);
/** The project's files on the left, and what changed in it on the right. */
export const filesOpen = signal(false);
export const changesOpen = signal(false);

isNarrow.addEventListener("change", ({ matches }) => (narrow.value = matches));
