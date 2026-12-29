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
import { press, run, type } from "./session";
import { projects, statuses, theme } from "./store";
import { terminalTheme } from "./theme";
import { hasFiles, sendFiles } from "./upload";

/** Below this nobody can read it, so it scrolls sideways instead. */
const SMALLEST_FONT = 6;
/** Don't resize a program for every step of a window being dragged. */
const SETTLE = 120;
/** A connection that comes back this soon still has the terminal's size. */
const KEEP_SIZE = 10_000;

export class PaneTerminal implements Viewer {
  /** Its size isn't the one that fits here. */
  readonly foreign = signal<{ cols: number; rows: number } | null>(null);
  readonly over = signal(false);
  /** The bar to search in is open, and what it found: which one of how many. */
  readonly searching = signal(false);
  readonly found = signal<{ at: number; of: number } | null>(null);

  private readonly terminal: Terminal;
  private readonly fit = new FitAddon();
  private readonly finder = new SearchAddon();
  private readonly undo: (() => void)[] = [];
  private readonly holder: HTMLElement;
  /** This browser wants to decide the size, and whether muxel knows. */
  private claim: "none" | "asked" | "held" = "none";
  private settle: ReturnType<typeof setTimeout> | undefined;
  private asked = "";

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
    this.terminal.onBinary((report) => run({ name: "mouse", pane, report }));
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
      effect(() => {
        const current = theme.value;
        if (!current) return;
        this.terminal.options.theme = terminalTheme(current);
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

  reset(cols: number, rows: number): void {
    this.over.value = false;
    // It starts with everything a terminal forgets when it is reset.
    this.terminal.resize(cols, rows);
    this.arrange();
  }

  output(bytes: Uint8Array, drawn: () => void): void {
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
      this.takeSize();
      this.terminal.scrollToBottom();
      press(this.pane, what.press);
    }
    return false;
  }

  private data(data: string): void {
    // Whether the terminal has the focus is the desktop's to say.
    if (data === "\x1b[I" || data === "\x1b[O") return;
    // Keys never come this way, so this is the mouse or the wheel.
    if (data.startsWith("\x1b")) {
      run({ name: "mouse", pane: this.pane, report: data });
      return;
    }
    this.takeSize();
    type(this.pane, data);
  }

  private paste(event: ClipboardEvent): void {
    event.preventDefault();
    event.stopPropagation();
    const { clipboardData } = event;
    const text = clipboardData?.getData("text/plain");
    this.takeSize();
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

  private arrangeSoon(): void {
    clearTimeout(this.settle);
    this.settle = setTimeout(() => this.arrange(), SETTLE);
  }

  /** Ask for the size that fits here, or make the size it has fit. */
  private arrange(): void {
    const font = theme.value?.monoSize ?? 14;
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
