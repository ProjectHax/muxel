// Scrolling a terminal back: with a finger, which xterm.js leaves to us, and in programs
// that scroll themselves and only say so on the screen.

/** Turns movement in pixels into whole steps, and keeps the rest. */
export class Steps {
  private rest = 0;

  add(pixels: number): void {
    this.rest += pixels;
  }

  /** How many steps of `size` there are by now. */
  take(size: number): number {
    const steps = Math.trunc(this.rest / size);
    this.rest -= steps * size;
    return steps;
  }

  clear(): void {
    this.rest = 0;
  }
}

/** Only the end of a movement tells how fast a finger was when it left. */
const REMEMBERED = 100;
/** One that rested this long before it left didn't throw anything. */
const RESTED = 60;

export class Speed {
  private seen: { at: number; y: number }[] = [];

  add(at: number, y: number): void {
    this.seen = [...this.seen.filter((one) => at - one.at < REMEMBERED), { at, y }];
  }

  /** In pixels a millisecond. */
  when(left: number): number {
    const [first] = this.seen;
    const last = this.seen.at(-1);
    if (!first || !last || last.at === first.at || left - last.at > RESTED) return 0;
    return (last.y - first.y) / (last.at - first.at);
  }
}

/** The time in which it loses most of its speed, in milliseconds. */
const SLOWS = 325;
/** Slower than this it stands still. */
const STANDS = 0.03;

/** How far something thrown at `speed` has come after `elapsed`. */
export const glided = (speed: number, elapsed: number): number =>
  speed * SLOWS * (1 - Math.exp(-elapsed / SLOWS));

export const glides = (speed: number, elapsed: number): boolean =>
  Math.abs(speed) * Math.exp(-elapsed / SLOWS) > STANDS;

/** A finger that moves less than this taps. */
const STARTS = 8;

/** How far a finger goes sideways before that means the next pane. */
const SWIPES = 60;

export interface Heard {
  /** How far a finger goes up or down, and glides on, and where it is. */
  scroll(pixels: number, at: { x: number; y: number }): void;
  /** It went sideways: to the one after, or the one before. */
  aside(by: 1 | -1): void;
  /** Two of them are on it. What this returns hears how many times as far apart they are. */
  pinch(): (times: number) => void;
}

/** What fingers do on something. */
export function followFinger(on: HTMLElement, { scroll, aside, pinch }: Heard): () => void {
  let from: { x: number; y: number } | null = null;
  let last = 0;
  let scrolling = false;
  /** How far it is sideways. */
  let gone: number | null = null;
  /** How far two were apart, and who hears of it. */
  let apart = 0;
  let pinched: (times: number) => void = () => {};
  let speed = new Speed();
  let frame = 0;

  const stop = (): void => {
    cancelAnimationFrame(frame);
    frame = 0;
  };
  const start = (event: TouchEvent): void => {
    // A finger on something that glides only stops it.
    if (frame) event.preventDefault();
    stop();
    scrolling = false;
    gone = null;
    const [touch] = event.touches;
    apart = event.touches.length === 2 ? between(event.touches) : 0;
    if (apart) pinched = pinch();
    from = touch && event.touches.length === 1 ? { x: touch.clientX, y: touch.clientY } : null;
    speed = new Speed();
  };
  const move = (event: TouchEvent): void => {
    const [touch] = event.touches;
    if (apart && event.touches.length === 2) {
      event.preventDefault();
      pinched(between(event.touches) / apart);
      return;
    }
    if (!from || !touch) return;
    const { clientX: x, clientY: y } = touch;
    if (gone !== null) {
      gone = x - from.x;
      return;
    }
    if (!scrolling) {
      const [across, along] = [Math.abs(x - from.x), Math.abs(y - from.y)];
      if (Math.max(across, along) < STARTS) return;
      if (across > along) {
        // What is wider than the screen moves by itself.
        if (on.scrollWidth > on.clientWidth + 1) from = null;
        else gone = x - from.x;
        return;
      }
      scrolling = true;
      last = y;
    }
    event.preventDefault();
    speed.add(event.timeStamp, y);
    scroll(y - last, { x, y });
    last = y;
  };
  const end = (event: TouchEvent): void => {
    apart = 0;
    if (gone !== null) {
      if (event.type === "touchend" && Math.abs(gone) > SWIPES) aside(gone < 0 ? 1 : -1);
      gone = null;
      from = null;
      return;
    }
    if (!scrolling || !from) return;
    scrolling = false;
    event.preventDefault();
    const at = { x: from.x, y: last };
    const thrown = speed.when(event.timeStamp);
    const since = performance.now();
    let done = 0;
    const glide = (): void => {
      const elapsed = performance.now() - since;
      const now = glided(thrown, elapsed);
      scroll(now - done, at);
      done = now;
      frame = glides(thrown, elapsed) ? requestAnimationFrame(glide) : 0;
    };
    if (glides(thrown, 0)) frame = requestAnimationFrame(glide);
  };
  // Somebody who presses something else, such as the button that goes to the end, is done with it.
  const elsewhere = ({ target }: PointerEvent): void => {
    if (!on.contains(target as Node)) stop();
  };
  addEventListener("pointerdown", elsewhere, true);
  const heard = [
    ["touchstart", start],
    ["touchmove", move],
    ["touchend", end],
    ["touchcancel", end],
  ] as const;
  for (const [name, hear] of heard) on.addEventListener(name, hear, { passive: false });
  return () => {
    stop();
    removeEventListener("pointerdown", elsewhere, true);
    for (const [name, hear] of heard) on.removeEventListener(name, hear);
  };
}

/** Tell `aside` when a finger swipes over something that scrolls and selects by itself. */
export function followSwipe(on: HTMLElement, aside: (by: 1 | -1) => void): () => void {
  let from: { x: number; y: number } | null = null;
  const start = ({ touches, target }: TouchEvent): void => {
    const [touch] = touches;
    from = touch && touches.length === 1 && !movesAside(target, on) ? { x: touch.clientX, y: touch.clientY } : null;
  };
  const end = ({ changedTouches }: TouchEvent): void => {
    const [touch] = changedTouches;
    if (!touch || !from || getSelection()?.type === "Range") return;
    const [across, along] = [touch.clientX - from.x, touch.clientY - from.y];
    from = null;
    if (Math.abs(across) > SWIPES && Math.abs(across) > 2 * Math.abs(along)) aside(across < 0 ? 1 : -1);
  };
  on.addEventListener("touchstart", start, { passive: true });
  on.addEventListener("touchend", end, { passive: true });
  return () => {
    on.removeEventListener("touchstart", start);
    on.removeEventListener("touchend", end);
  };
}

/** Whether something between `target` and `on` is wider than there is room for. */
function movesAside(target: EventTarget | null, on: HTMLElement): boolean {
  for (let at = target as Element | null; at && at !== on; at = at.parentElement) {
    if (at.scrollWidth > at.clientWidth + 1 && /auto|scroll/.test(getComputedStyle(at).overflowX)) return true;
  }
  return false;
}

function between({ 0: one, 1: other }: TouchList): number {
  return one && other ? Math.hypot(one.clientX - other.clientX, one.clientY - other.clientY) : 0;
}

/** Which way a mouse report turns the wheel, if it does. */
export function wheelOf(report: string): "back" | "on" | null {
  const sgr = /^\x1b\[<(\d+);/.exec(report);
  const button = sgr ? Number(sgr[1]) : report.startsWith("\x1b[M") ? report.charCodeAt(3) - 32 : 0;
  if (button < 64 || button > 127 || (button & 3) > 1) return null;
  return button & 1 ? "on" : "back";
}

/** The same report with the wheel turned the other way, for one that turns it back. */
export function turnedOn(report: string): string {
  const sgr = /^\x1b\[<(\d+)(;.*)$/.exec(report);
  if (sgr) return `\x1b[<${Number(sgr[1]) + 1}${sgr[2]}`;
  return report.slice(0, 3) + String.fromCharCode(report.charCodeAt(3) + 1) + report.slice(4);
}

/** Who scrolled back: tmux, by so many rows, or a program that Ctrl+End brings down again. */
export type Shown = { by: "tmux"; rows: number } | { by: "keys" };

/** What `rows`, the screen in `cols` columns, say about being scrolled back. */
export function scrolledBack(rows: string[], cols: number): Shown | null {
  // tmux's copy mode has it at the right end, below its bar if that is at the top.
  for (const row of rows.slice(0, 3)) {
    const place = /\[(\d+)\/(\d+)\]$/.exec(row.trimEnd());
    if (place && row.trimEnd().length + 2 >= cols && Number(place[1]) <= Number(place[2])) {
      return { by: "tmux", rows: Number(place[1]) };
    }
  }
  // Claude Code: "Jump to bottom (ctrl+end) ↓".
  return rows.some((row) => /\(ctrl\+end\) ↓/.test(row)) ? { by: "keys" } : null;
}
