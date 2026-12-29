// The text of an editor pane. It outlives the pane's place on the page, so that
// nothing typed is lost by looking at something else.

import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { bracketMatching, indentOnInput, LanguageDescription, syntaxHighlighting } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { highlightSelectionMatches, openSearchPanel, search, searchKeymap } from "@codemirror/search";
import { Compartment, EditorState, type Extension, Text } from "@codemirror/state";
import {
  drawSelection,
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import { classHighlighter } from "@lezer/highlight";
import { effect, signal } from "@preact/signals";
import { difference, type Known, lineEnd, whatNow } from "./draft";
import { look } from "./look";
import { markUnsaved } from "./open";
import { narrow, textSize } from "./screen";
import { nameOf } from "./tree";

const looks = EditorView.theme({
  "&": { height: "100%", fontSize: "var(--code-size, 13px)", backgroundColor: "var(--mx-background)" },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": { fontFamily: "var(--mx-mono, ui-monospace), Menlo, Consolas, monospace", lineHeight: "1.5" },
  ".cm-content": { caretColor: "var(--mx-foreground)" },
  ".cm-cursor": { borderLeftColor: "var(--mx-foreground)" },
  ".cm-gutters": { backgroundColor: "transparent", color: "var(--mx-muted-foreground)", border: "none" },
  ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "color-mix(in srgb, var(--mx-muted) 60%, transparent)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground": {
    backgroundColor: "var(--mx-selection, var(--mx-muted))",
  },
  ".cm-panels": { backgroundColor: "var(--mx-secondary)", color: "var(--mx-foreground)" },
  ".cm-textfield, .cm-button": {
    backgroundColor: "var(--mx-background)",
    backgroundImage: "none",
    border: "1px solid var(--mx-border)",
  },
  ".cm-searchMatch": { backgroundColor: "color-mix(in srgb, var(--mx-warning) 35%, transparent)" },
  ".cm-searchMatch-selected": { backgroundColor: "color-mix(in srgb, var(--mx-warning) 70%, transparent)" },
});

const kept = new Map<string, Code>();

/** The text of `pane`, whose file holds `known`: the one that is here already, if any. */
export function codeOf(pane: string, path: string | null, known: Known): Code {
  const there = kept.get(pane);
  if (there) {
    there.goesBy(path);
    return there;
  }
  const code = new Code(pane, path, known);
  kept.set(pane, code);
  return code;
}

/** What was typed in a closed pane and not saved stays, for when closing it is undone. */
export function forgetAllBut(panes: ReadonlySet<string>): void {
  for (const [pane, code] of kept) if (!panes.has(pane) && !code.dirty.value) kept.delete(pane);
}

export class Code {
  readonly dirty = signal(false);
  /** What someone else wrote while there are edits here. */
  readonly theirs = signal<Known | null>(null);
  /** With fingers a file is there to be read first: scrolling through it must not bring up the
      keyboard, and an iPhone needs larger letters for what is typed in. */
  readonly writing = signal(true);
  /** Goes up with every edit. */
  readonly edits = signal(0);
  private known: Known;
  private saved: Text;
  private state: EditorState;
  private view: EditorView | null = null;
  private scrolled: ReturnType<EditorView["scrollSnapshot"]> | null = null;
  private readonly language = new Compartment();
  private readonly editable = new Compartment();
  private spoken: Extension = [];
  private saving = false;

  constructor(
    private readonly pane: string,
    private path: string | null,
    known: Known,
  ) {
    this.known = known;
    this.writing.value = !known.text || !matchMedia("(pointer: coarse)").matches;
    this.state = this.stateOf(known.text);
    this.saved = this.state.doc;
    void this.learn();
  }

  text(): string {
    return this.now().sliceDoc();
  }

  /** Put it on the page until the returned function is called. */
  show(holder: HTMLElement): () => void {
    const view = new EditorView({
      state: this.state,
      parent: holder,
      scrollTo: this.scrolled ?? undefined,
    });
    this.view = view;
    const stop = effect(() => {
      if (textSize.value) view.requestMeasure();
    });
    return () => {
      stop();
      this.state = view.state;
      this.scrolled = view.scrollSnapshot();
      view.destroy();
      if (this.view === view) this.view = null;
    };
  }

  focus(): void {
    this.view?.focus();
  }

  write(): void {
    this.writing.value = true;
    const effects = this.editable.reconfigure(EditorView.editable.of(true));
    if (this.view) this.view.dispatch({ effects });
    else this.state = this.state.update({ effects }).state;
    this.focus();
  }

  search(): void {
    if (this.view) openSearchPanel(this.view);
  }

  goTo(line: number): void {
    const { doc } = this.now();
    const { from } = doc.line(Math.min(Math.max(line, 1), doc.lines));
    const effects = EditorView.scrollIntoView(from, { y: "center" });
    if (this.view) this.view.dispatch({ selection: { anchor: from }, effects });
    else {
      this.state = this.state.update({ selection: { anchor: from } }).state;
      this.scrolled = effects as typeof this.scrolled;
    }
  }

  goesBy(path: string | null): void {
    if (path === this.path) return;
    this.path = path;
    void this.learn();
  }

  /** The file holds this now. */
  heard(now: Known): void {
    if (this.saving) return;
    switch (whatNow(this.known, this.text(), now)) {
      case "take":
        this.known = now;
        this.replace(now.text);
        this.settled(this.now().doc);
        break;
      case "same":
        this.known = now;
        this.settled(this.now().doc);
        break;
      case "ask":
        if (this.theirs.value?.version !== now.version) this.theirs.value = now;
        break;
      case "nothing":
        this.theirs.value = null;
    }
  }

  /** The file is gone, so saving is writing it anew. */
  isGone(): void {
    this.known = { ...this.known, version: null };
  }

  takeTheirs(): void {
    const { value: theirs } = this.theirs;
    if (!theirs) return;
    this.known = theirs;
    this.replace(theirs.text);
    this.settled(this.now().doc);
  }

  /** Having seen what they wrote, the next save replaces it. */
  keepMine(): void {
    const { value: theirs } = this.theirs;
    if (!theirs) return;
    this.known = theirs;
    this.theirs.value = null;
  }

  /** Put in `text`, as something typed here. */
  replace(text: string): void {
    const end = lineEnd(text);
    if (end !== this.now().lineBreak && text.includes("\n")) {
      this.state = this.stateOf(text);
      this.view?.setState(this.state);
    } else {
      const { from, to, insert } = difference(this.now().doc.toString(), text.split(end).join("\n"));
      const change = { changes: { from, to, insert: Text.of(insert.split("\n")) } };
      if (this.view) this.view.dispatch(change);
      else this.state = this.state.update(change).state;
    }
    this.edited();
  }

  /** `name` is for a file that has none yet. Rejects with a reason to show. */
  async save(name: string | null): Promise<void> {
    if (this.saving) return;
    this.saving = true;
    const { doc } = this.now();
    const text = this.text();
    try {
      const { version } = this.known;
      const saved = await look({ about: "save", pane: this.pane, text, version, name });
      if (saved.theirs !== null) {
        this.theirs.value = { text: saved.theirs, version: saved.version };
        return;
      }
      this.known = { text, version: saved.version };
      // More may have been typed meanwhile.
      this.settled(doc);
    } finally {
      this.saving = false;
    }
  }

  private now(): EditorState {
    return this.view?.state ?? this.state;
  }

  private settled(saved: Text): void {
    this.saved = saved;
    this.theirs.value = null;
    this.edited();
  }

  private edited(): void {
    this.dirty.value = !this.now().doc.eq(this.saved);
    markUnsaved(this.pane, this.dirty.value);
    this.edits.value++;
  }

  private stateOf(text: string): EditorState {
    return EditorState.create({
      doc: text,
      extensions: [
        // Before the text is taken apart into lines.
        EditorState.lineSeparator.of(lineEnd(text)),
        lineNumbers(),
        highlightActiveLine(),
        highlightActiveLineGutter(),
        highlightSpecialChars(),
        history(),
        drawSelection(),
        indentOnInput(),
        bracketMatching(),
        highlightSelectionMatches(),
        search({ top: true }),
        syntaxHighlighting(classHighlighter),
        keymap.of([...defaultKeymap, ...searchKeymap, ...historyKeymap, indentWithTab]),
        narrow.value ? EditorView.lineWrapping : [],
        this.language.of(this.spoken),
        this.editable.of(EditorView.editable.of(this.writing.peek())),
        looks,
        EditorView.updateListener.of(({ docChanged }) => docChanged && this.edited()),
      ],
    });
  }

  /** Fetch the colours for this kind of file. Without them it is plain text. */
  private async learn(): Promise<void> {
    const found = this.path && LanguageDescription.matchFilename(languages, nameOf(this.path));
    const spoken = found ? await found.load().catch(() => []) : [];
    this.spoken = spoken;
    const effects = this.language.reconfigure(spoken);
    if (this.view) this.view.dispatch({ effects });
    else this.state = this.state.update({ effects }).state;
  }
}
