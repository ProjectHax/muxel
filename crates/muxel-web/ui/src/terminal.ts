// A terminal on the page. muxel has the real one: this draws the same bytes, and
// sends what is typed as keys, which muxel turns into what the program expects.

import { effect, signal } from "@preact/signals";
import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import { type ILink, Terminal } from "@xterm/xterm";
import { answerNothing, useOurWidths } from "./answers";
import type { Connection, Viewer } from "./connection";
import { isMac, meaning } from "./keys";
import { look } from "./look";
import { openFile } from "./open";
import { openPage } from "./preview";
import type { LinkTo } from "./proto";
import { byFinger, narrow, resizeText, textSize } from "./screen";
import { press, run, type } from "./session";
import { goBeside, projects, statuses, theme } from "./store";
import { terminalTheme } from "./theme";
import { followFinger, scrolledBack, type Shown, Steps, turnedOn, wheelOf } from "./touch";
import { hasFiles, sendFiles } from "./upload";

/** Below this nobody can read it, so it scrolls sideways instead. */
const SMALLEST_FONT = 6;
/** Don't resize a program for every step of a window being dragged. */
const SETTLE = 120;
/** A connection that comes back this soon still has the terminal's size. */
const KEEP_SIZE = 10_000;
/** A program that draws nothing for this long after the wheel turned had nowhere to go. */
const ANSWERS = 500;
/** How long a finger waits to see how far a turn of the wheel goes. */
const LOOKS = 150;
/** More would only keep tmux busy: a turn is five of its rows, unless somebody changed that. */
const MOST_TURNS = 1000;
/** Rows at the bottom of the screen where a program says that there is more below. */
const NOTE_ROWS = 12;

export class PaneTerminal implements Viewer {
  /** Its size isn't the one that fits here. */
  readonly foreign = signal<{ cols: number; rows: number } | null>(null);
  readonly over = signal(false);
  /** The bar to search in is open, and what it found: which one of how many. */
  readonly searching = signal(false);
  readonly found = signal<{ at: number; of: number } | null>(null);
  /** It shows something older than the end. */
  readonly back = signal(false);

  private readonly terminal: Terminal;
  private readonly fit = new FitAddon();
  private readonly finder = new SearchAddon();
  private readonly undo: (() => void)[] = [];
  private readonly holder: HTMLElement;
  /** This browser wants to decide the size, and whether muxel knows. */
  private claim: "none" | "asked" | "held" = "none";
  private settle: ReturnType<typeof setTimeout> | undefined;
  private asked = "";
  private readonly steps = new Steps();
  /** What the screen says about being scrolled back. */
  private shown: Shown | null = null;
  /** How far the wheel was turned back in a program that has the mouse. */
  private turns = 0;
  /** The last of those reports, and what a program hasn't answered yet, since when. */
  private turned = "";
  private waiting = { turns: 0, since: 0 };

  constructor(
    private readonly pane: string,
    private readonly connection: Connection,
    holder: HTMLElement,
  ) {
    this.holder = holder;
    this.terminal = new Terminal({
      allowProposedApi: true,
      cursorInactiveStyle: "outline",
      drawBoldTextInBrightColors: false,
      fontFamily: fontFamily(),
      fontSize: theme.value?.monoSize ?? 14,
      linkHandler: { activate: (_event, uri) => openLink(uri) },
      macOptionIsMeta: false,
      scrollback: 10_000,
      ...(theme.value && { theme: terminalTheme(theme.value) }),
    });
    answerNothing(this.terminal);
    useOurWidths(this.terminal);
    this.terminal.loadAddon(this.fit);
    this.terminal.loadAddon(this.finder);
    this.finder.onDidChangeResults(({ resultIndex, resultCount }) => {
      this.found.value = { at: resultIndex + 1, of: resultCount };
    });
    this.terminal.registerLinkProvider({
      provideLinks: (row, found) => void this.links(row).then(found, () => found(undefined)),
    });
    // For what goes on in the next row, and while muxel can't be asked.
    this.terminal.loadAddon(new WebLinksAddon((_event, uri) => openLink(uri)));
    this.terminal.open(holder);
    this.drawFast();

    this.terminal.attachCustomKeyEventHandler((event) => this.key(event));
    this.terminal.onData((data) => this.data(data));
    this.terminal.onBinary((report) => this.mouse(report));
    this.terminal.onRender(() => this.see());
    this.listen("paste", (event) => this.paste(event as ClipboardEvent));
    this.listen("click", () => this.takeSize());
    this.listen("dragover", (event) => hasFiles(event as DragEvent) && event.preventDefault());
    this.listen("drop", (event) => {
      const { dataTransfer } = event as DragEvent;
      if (!dataTransfer?.files.length) return;
      event.preventDefault();
      void sendFiles({ pane }, dataTransfer.files);
    });

    const observer = new ResizeObserver(() => this.arrangeSoon());
    observer.observe(holder);
    this.undo.push(
      () => observer.disconnect(),
      connection.watch(pane, this),
      followFinger(holder, {
        scroll: (pixels, at) => this.drag(pixels, at),
        aside: (by) => narrow.value && goBeside(pane, by),
        pinch: () => {
          const size = this.usualSize();
          return (times) => resizeText(size, times);
        },
      }),
      effect(() => {
        if (!theme.value) return;
        // Between two fingers it shows at once.
        if (textSize.value && this.claim !== "none") this.terminal.options.fontSize = this.usualSize();
        this.paint();
        this.terminal.options.fontFamily = fontFamily();
        this.arrangeSoon();
      }),
      this.followSize(),
    );
  }

  dispose(): void {
    clearTimeout(this.settle);
    for (const undo of this.undo) undo();
    this.terminal.dispose();
  }

  focus(): void {
    this.terminal.focus();
  }

  search(): void {
    this.searching.value = true;
  }

  /** Go to the next place with `text`, or the one before. */
  find(text: string, back: boolean, typing: boolean): void {
    if (!text) {
      this.finder.clearDecorations();
      this.found.value = null;
      return;
    }
    const ansi = theme.value?.terminal.ansi ?? [];
    const [all, one] = [ansi[8] ?? "#666666", ansi[3] ?? "#c0a000"];
    const options = {
      incremental: typing,
      decorations: {
        matchBackground: all,
        matchOverviewRuler: all,
        activeMatchBackground: one,
        activeMatchColorOverviewRuler: one,
      },
    };
    if (back) this.finder.findPrevious(text, options);
    else this.finder.findNext(text, options);
  }

  endSearch(): void {
    this.searching.value = false;
    this.found.value = null;
    this.finder.clearDecorations();
    this.terminal.clearSelection();
    this.focus();
  }

  /** Make it fit here. The desktop then shows it in this size. */
  takeSize(): void {
    if (this.claim !== "none") return;
    this.claim = "asked";
    this.asked = "";
    this.arrange();
  }

  /** Before something is typed: it is for the program, at the end and in this size. */
  used(): void {
    this.takeSize();
    this.terminal.scrollToBottom();
  }

  toEnd(): void {
    const { shown, turns } = this;
    this.turns = 0;
    this.terminal.scrollToBottom();
    if (shown?.by === "keys") {
      press(this.pane, { key: "end", ctrl: true });
    } else if (shown || turns > 0) {
      const on = turnedOn(this.turned || "\x1b[<64;1;2M");
      // Programs can turn slower downwards, and at the end the rest does nothing.
      const times = shown ? shown.rows + 1 : turns * 2 + 5;
      const report = on.repeat(Math.min(times, MOST_TURNS));
      run({ name: "mouse", pane: this.pane, report });
    }
    this.back.value = false;
  }

  reset(cols: number, rows: number): void {
    this.over.value = false;
    // It starts with everything a terminal forgets when it is reset.
    this.terminal.resize(cols, rows);
    this.arrange();
  }

  output(bytes: Uint8Array, drawn: () => void): void {
    const { turns, since } = this.waiting;
    if (turns && performance.now() - since < ANSWERS) this.turns = Math.max(0, this.turns + turns);
    this.waiting = { turns: 0, since: 0 };
    this.terminal.write(bytes, drawn);
  }

  ended(): void {
    this.over.value = true;
  }

  /** Files, pages and issues in a row, which muxel finds as it does on the desktop. */
  private async links(row: number): Promise<ILink[] | undefined> {
    const buffer = this.terminal.buffer.active;
    const text = buffer.getLine(row - 1)?.translateToString(true) ?? "";
    if (!text.trim()) return undefined;
    const line = row - 1 - buffer.baseY;
    const { links } = await look({ about: "links", pane: this.pane, line, text });
    return links.map(({ start, end, to }) => ({
      text: to.kind === "page" ? to.url : to.path,
      range: { start: { x: start + 1, y: row }, end: { x: end, y: row } },
      activate: () => this.follow(to),
    }));
  }

  private follow(to: LinkTo): void {
    if (to.kind === "page") return openLink(to.url);
    const inProject = projects.value?.find(({ panes }) => panes.some(({ id }) => id === this.pane));
    if (inProject) openFile({ kind: "project", id: inProject.id }, to.path, to.line);
  }

  private listen(name: string, heard: (event: Event) => void): void {
    this.holder.addEventListener(name, heard, { capture: true });
    this.undo.push(() => this.holder.removeEventListener(name, heard, { capture: true }));
  }

  private key(event: KeyboardEvent): boolean {
    const what = meaning(event, isMac, this.terminal.hasSelection());
    if (what === "text") return true;
    if (what === "browser") return false;
    event.preventDefault();
    if (event.type === "keydown") {
      this.used();
      press(this.pane, what.press);
    }
    return false;
  }

  private data(data: string): void {
    // Whether the terminal has the focus is the desktop's to say.
    if (data === "\x1b[I" || data === "\x1b[O") return;
    // Keys never come this way, so this is the mouse or the wheel.
    if (data.startsWith("\x1b")) return this.mouse(data);
    this.used();
    type(this.pane, data);
  }

  private mouse(report: string): void {
    const way = wheelOf(report);
    if (way) {
      if (way === "back") this.turned = report;
      const turns = this.waiting.turns + (way === "back" ? 1 : -1);
      this.waiting = { turns, since: performance.now() };
    }
    run({ name: "mouse", pane: this.pane, report });
  }

  /** A finger went down by so many pixels, or up, and pulls the text along. */
  private drag(pixels: number, at: { x: number; y: number }): void {
    // First what doesn't fit in here of a terminal with another's size.
    const before = this.holder.scrollTop;
    this.holder.scrollTop = before - pixels;
    this.steps.add(pixels - (before - this.holder.scrollTop));
    const screen = this.holder.querySelector(".xterm-screen");
    if (!screen?.clientHeight) return;
    const row = screen.clientHeight / this.terminal.rows;
    const { buffer, modes } = this.terminal;
    if (buffer.active.type === "normal" && modes.mouseTrackingMode === "none") {
      const rows = this.steps.take(row);
      if (rows) this.terminal.scrollLines(-rows);
      return;
    }
    if (this.waiting.turns && performance.now() - this.waiting.since < LOOKS) return;
    const turns = this.steps.take(row * this.rowsATurn());
    const box = screen.getBoundingClientRect();
    const within = (value: number, from: number, to: number) => Math.max(from, Math.min(value, to));
    const wheel: WheelEventInit = {
      deltaY: -Math.sign(turns),
      deltaMode: WheelEvent.DOM_DELTA_LINE,
      clientX: within(at.x, box.left + 1, box.right - 1),
      // In tmux's bar it would go to another window.
      clientY: within(at.y, box.top + row * 1.5, box.bottom - row * 1.5),
      bubbles: true,
      cancelable: true,
    };
    // xterm.js knows how the program wants to hear of it.
    for (let i = 0; i < Math.abs(turns); i++) screen.dispatchEvent(new WheelEvent("wheel", wheel));
  }

  private rowsATurn(): number {
    if (this.shown?.by === "tmux") return 5;
    if (this.terminal.modes.mouseTrackingMode === "none") return 1;
    const panes = projects.value?.flatMap((project) => project.panes);
    return panes?.find(({ id }) => id === this.pane)?.icon.includes("claude") ? 1 : 3;
  }

  /** Whether what was just drawn is older than the end. */
  private see(): void {
    const { cols, rows, modes } = this.terminal;
    const { active } = this.terminal.buffer;
    let shown: Shown | null = null;
    if (modes.mouseTrackingMode === "none") {
      this.turns = 0;
    } else {
      const row = (at: number) => active.getLine(active.baseY + at)?.translateToString(true) ?? "";
      const last = Math.max(3, rows - NOTE_ROWS);
      const seen = [0, 1, 2, ...Array.from({ length: Math.max(0, rows - last) }, (_, i) => last + i)];
      shown = scrolledBack(seen.map(row), cols);
      // What said so and doesn't any longer is at the end.
      if (this.shown && !shown) this.turns = 0;
    }
    const copies = shown?.by === "tmux";
    const changed = copies !== (this.shown?.by === "tmux");
    this.shown = shown;
    if (changed) this.paint();
    const older = shown ? shown.by === "keys" || shown.rows > 0 : this.turns > 0;
    this.back.value = active.viewportY < active.baseY || older;
  }

  private paint(): void {
    if (!theme.value) return;
    const colors = terminalTheme(theme.value);
    // tmux's own cursor stands somewhere in the old text, where nothing can be typed.
    const { background: cursor, foreground: cursorAccent } = colors;
    const copies = this.shown?.by === "tmux";
    this.terminal.options.theme = copies ? { ...colors, cursor, cursorAccent } : colors;
  }

  private paste(event: ClipboardEvent): void {
    event.preventDefault();
    event.stopPropagation();
    const { clipboardData } = event;
    const text = clipboardData?.getData("text/plain");
    this.used();
    if (!text) {
      // A picture, or files: the agent gets their paths.
      void sendFiles({ pane: this.pane }, clipboardData?.files ?? []);
      return;
    }
    run({ name: "paste", pane: this.pane, text });
  }

  /** Give the size up when someone uses the terminal elsewhere. */
  private followSize(): () => void {
    let lostAt = 0;
    return effect(() => {
      const me = this.connection.browser.value;
      const by = statuses.value[this.pane]?.sizedBy ?? null;
      if (me === null) {
        if (this.claim !== "none") lostAt ||= Date.now();
        return;
      }
      if (lostAt) {
        const soon = Date.now() - lostAt < KEEP_SIZE && document.visibilityState === "visible";
        lostAt = 0;
        this.claim = soon ? "asked" : "none";
        this.asked = "";
      } else if (by === me) {
        this.claim = "held";
      } else if (this.claim === "held") {
        this.claim = "none";
      }
      this.arrangeSoon();
    });
  }

  private usualSize(): number {
    return (byFinger.value && textSize.value) || (theme.value?.monoSize ?? 14);
  }

  private arrangeSoon(): void {
    clearTimeout(this.settle);
    this.settle = setTimeout(() => this.arrange(), SETTLE);
  }

  /** Ask for the size that fits here, or make the size it has fit. */
  private arrange(): void {
    const font = this.usualSize();
    this.terminal.options.fontSize = font;
    const fits = this.fit.proposeDimensions();
    if (!fits || !this.holder.offsetWidth) return;
    const { cols, rows } = this.terminal;
    if (this.claim !== "none") {
      this.foreign.value = null;
      const size = `${fits.cols}x${fits.rows}`;
      if (size !== this.asked && this.connection.browser.value !== null) {
        this.asked = size;
        run({ name: "takeSize", pane: this.pane, cols: fits.cols, rows: fits.rows });
      }
      return;
    }
    const scale = Math.min(1, fits.cols / cols, fits.rows / rows);
    // Halves of a pixel are the smallest steps that look different.
    this.terminal.options.fontSize = Math.max(SMALLEST_FONT, Math.floor(font * scale * 2) / 2);
    this.foreign.value = fits.cols === cols && fits.rows === rows ? null : { cols, rows };
  }

  /** With the graphics card, unless there is none or it goes away. */
  private drawFast(): void {
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      this.terminal.loadAddon(webgl);
    } catch {
      // It draws with elements instead, only slower.
    }
  }
}

function fontFamily(): string {
  const mono = "ui-monospace, Menlo, Consolas, 'DejaVu Sans Mono', monospace";
  const name = theme.value?.monoFont.replaceAll('"', "");
  return name ? `"${name}", ${mono}` : mono;
}

function openLink(uri: string): void {
  if (/^https?:\/\//i.test(uri)) openPage(uri);
}
