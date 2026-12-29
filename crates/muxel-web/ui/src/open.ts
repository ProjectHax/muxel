// Opening files, from wherever the page names one.

import { signal } from "@preact/signals";
import { previewPdf } from "./pdf";
import type { Repo } from "./proto";
import { connection, report } from "./session";
import { focused, goTo } from "./store";

/** A line to go to in an editor that is about to be shown. */
export const jump = signal<{ pane: string; line: number } | null>(null);

export const isPdf = (path: string): boolean => /\.pdf$/i.test(path);

/** `path` is from the folder of `at`, or an absolute one. */
export function openFile(at: Repo, path: string, line: number | null = null): void {
  if (isPdf(path)) return previewPdf(at, path);
  connection.value
    ?.run({ name: "openFile", at, path, beside: focused.value })
    .then((pane) => {
      if (!pane) return;
      if (line) jump.value = { pane, line };
      goTo(pane);
    })
    .catch(report);
}

/** The editor that typing goes to, for shortcuts. */
export const editing = signal<{ save(): void; saveAs(): void; search(): void } | null>(null);
/** Panes with text that was typed here and isn't saved. */
export const unsaved = signal<ReadonlySet<string>>(new Set());

export function markUnsaved(pane: string, is: boolean): void {
  if (unsaved.value.has(pane) === is) return;
  const next = new Set(unsaved.value);
  if (is) next.add(pane);
  else next.delete(pane);
  unsaved.value = next;
}
