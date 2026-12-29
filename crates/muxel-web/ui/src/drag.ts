// Dragging tabs, whole groups of them, and the dividers between panes.

import { signal } from "@preact/signals";
import type { Layout, Spot } from "./proto";
import { run } from "./session";

/** Where what is being dragged would go: a group of tabs, by its id, and where in it. */
export const drop = signal<{ group: string; spot: Spot } | null>(null);

/** A press that moves less than this is a click. */
const STARTS = 6;
/** The middle of a pane, as on the desktop. */
const MIDDLE = 0.35;

interface Moved {
  pane: string;
  /** Its whole group goes, not only this tab. */
  whole: boolean;
}

/** Start here on `pointerdown`. */
export function dragPane(event: PointerEvent, what: Moved): void {
  if (event.button !== 0 || event.pointerType === "touch") return;
  const from = { x: event.clientX, y: event.clientY };
  let target: { beside: string; group: string; spot: Spot } | null = null;
  let dragging = false;
  const move = (now: PointerEvent): void => {
    if (!dragging && Math.hypot(now.clientX - from.x, now.clientY - from.y) < STARTS) return;
    if (!dragging) {
      dragging = true;
      // A terminal would take the moves for a selection.
      document.body.classList.add("dragging");
    }
    target = under(now, what);
    const { group, spot } = target ?? {};
    drop.value = group && spot ? { group, spot } : null;
  };
  const end = (): void => {
    stop();
    if (!target) return;
    const { beside, spot } = target;
    run(
      what.whole
        ? { name: "moveGroup", pane: what.pane, beside, to: spot }
        : { name: "moveTab", pane: what.pane, beside, to: spot },
    );
  };
  const stop = follow(move, end, () => {
    drop.value = null;
    document.body.classList.remove("dragging");
    // What the press would do as a click, once the drag is over.
    if (dragging) addEventListener("click", swallow, { capture: true, once: true });
    setTimeout(() => removeEventListener("click", swallow, { capture: true }), 0);
  });
}

function swallow(event: Event): void {
  event.preventDefault();
  event.stopPropagation();
}

/** Listen until the pointer is let go. The returned function stops it early. */
function follow(move: (event: PointerEvent) => void, end: () => void, after: () => void): () => void {
  const cancel = (event?: Event): void => {
    if (event instanceof KeyboardEvent && event.key !== "Escape") return;
    removeEventListener("pointermove", move);
    removeEventListener("pointerup", end);
    removeEventListener("pointercancel", cancel);
    removeEventListener("keydown", cancel, { capture: true });
    after();
  };
  addEventListener("pointermove", move);
  addEventListener("pointerup", end);
  addEventListener("pointercancel", cancel);
  addEventListener("keydown", cancel, { capture: true });
  return cancel;
}

function under(event: PointerEvent, what: Moved): { beside: string; group: string; spot: Spot } | null {
  const there = document.elementFromPoint(event.clientX, event.clientY);
  const group = there?.closest<HTMLElement>("[data-group]");
  const [id, beside] = [group?.dataset.group, group?.dataset.pane];
  if (!group || !id || !beside) return null;
  const tabs = [...group.querySelectorAll<HTMLElement>("[data-tab]")];
  const own = tabs.some(({ dataset }) => dataset.tab === what.pane);
  if (there?.closest("[role=tablist]") && !what.whole) {
    return { beside, group: id, spot: { kind: "tab", before: gap(tabs, event.clientX) } };
  }
  const spot = side(group.getBoundingClientRect(), event.clientX, event.clientY);
  // Beside itself is nowhere new, unless a tab leaves the others.
  if (own && (what.whole || tabs.length === 1 || spot.kind === "middle")) return null;
  return { beside, group: id, spot };
}

/** The number of the tab that `x` is in front of. */
function gap(tabs: HTMLElement[], x: number): number {
  const before = tabs.findIndex((tab) => {
    const { left, width } = tab.getBoundingClientRect();
    return x < left + width / 2;
  });
  return before < 0 ? tabs.length : before;
}

export function side(box: Pick<DOMRect, "left" | "top" | "width" | "height">, x: number, y: number): Spot {
  const across = (x - box.left) / Math.max(1, box.width);
  const down = (y - box.top) / Math.max(1, box.height);
  const inside = (part: number): boolean => part >= MIDDLE && part <= 1 - MIDDLE;
  if (inside(across) && inside(down)) return { kind: "middle" };
  const edges = [
    ["left", across],
    ["right", 1 - across],
    ["above", down],
    ["below", 1 - down],
  ] as const;
  return { kind: edges.reduce((near, edge) => (edge[1] < near[1] ? edge : near))[0] };
}

/** Move the divider after part `index`. `show` gets the sizes on the way. */
export function dragDivider(
  event: PointerEvent,
  parts: number[],
  least: number[],
  index: number,
  stacked: boolean,
  show: (sizes: number[] | null) => void,
  done: (sizes: number[]) => void,
): void {
  if (event.button !== 0) return;
  event.preventDefault();
  const from = stacked ? event.clientY : event.clientX;
  let sizes = parts;
  let dropped = false;
  document.body.classList.add("dragging");
  const stop = follow(
    (now) => {
      sizes = moved(parts, least, index, (stacked ? now.clientY : now.clientX) - from);
      show(sizes);
    },
    () => {
      dropped = true;
      stop();
      if (sizes !== parts) done(sizes);
    },
    () => {
      document.body.classList.remove("dragging");
      if (!dropped) show(null);
    },
  );
}

/** The desktop's own: an agent can't be used in less. */
const SMALLEST = { width: 340, height: 120 };

/** The pixels that a part of the layout needs, with everything in it. */
export function smallest(layout: Layout, side: "width" | "height"): number {
  if (layout.kind === "tabs") return SMALLEST[side];
  const parts = layout.parts.map((part) => smallest(part, side));
  const beside = layout.stacked === (side === "height");
  return beside ? parts.reduce((sum, part) => sum + part, 0) : Math.max(...parts);
}

export function moved(parts: number[], needed: number[], index: number, by: number): number[] {
  const [before, after] = [parts[index], parts[index + 1]];
  if (before === undefined || after === undefined) return parts;
  const spare = (size: number, at: number): number => Math.max(0, size - (needed[at] ?? 0));
  const step = Math.max(-spare(before, index), Math.min(spare(after, index + 1), by));
  return parts.map((size, at) => (at === index ? size + step : at === index + 1 ? size - step : size));
}
