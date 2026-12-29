// The live connection to the window that has the workspace open.

import { signal } from "@preact/signals";
import { ask, live } from "./ask";
import { t } from "./i18n";
import type { Command, FromPage, Question, State, ToPage } from "./proto";

/** Someone who wants to see what a terminal prints. */
export interface Viewer {
  /** Start again with an empty terminal of this size. */
  reset(cols: number, rows: number): void;
  /** Call `drawn` once these bytes are on the screen. */
  output(bytes: Uint8Array, drawn: () => void): void;
  ended(): void;
}

/** What muxel says for this browser to ring, show or read. */
export type News = Extract<ToPage, { kind: "notify" | "chime" | "replied" }>;

export type Link = "connecting" | "open" | "signedOut" | "notOpen";

/** What a frame from muxel starts with, and how long that is. */
const RESET = 0;
const HEADER = 5;
/** Drawn bytes are reported in steps, not for every frame. */
const REPORT_EVERY = 128 * 1024;
const FIRST_RETRY = 250;
const LAST_RETRY = 5000;

interface Feed {
  pane: string;
  viewer: Viewer;
  unreported: number;
}

export class Connection {
  readonly link = signal<Link>("connecting");
  /** This browser's id, for as long as the connection lasts. */
  readonly browser = signal<string | null>(null);

  private socket: WebSocket | null = null;
  private retry = FIRST_RETRY;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private closed = false;
  private feeds = new Map<number, Feed>();
  private nextFeed = 1;
  private asked = new Map<number, (error: string | null, pane: string | null) => void>();
  private nextAsk = 1;

  constructor(
    readonly workspace: string,
    private readonly show: (state: State) => void,
    private readonly ask: (question: Question | null) => void,
    private readonly tell: (news: News) => void,
  ) {
    this.open();
    // A phone that wakes up shouldn't sit out the rest of a pause.
    document.addEventListener("visibilitychange", this.hurry);
    window.addEventListener("online", this.hurry);
  }

  close(): void {
    this.closed = true;
    clearTimeout(this.timer);
    document.removeEventListener("visibilitychange", this.hurry);
    window.removeEventListener("online", this.hurry);
    this.socket?.close();
  }

  /** Do something in the app: the pane it opened, if any. Rejects with a reason to show. */
  run(command: Command): Promise<string | null> {
    if (this.link.value !== "open") {
      return Promise.reject(new Error(t("Not connected to muxel")));
    }
    const id = this.nextAsk++;
    return new Promise((resolve, reject) => {
      this.asked.set(id, (error, pane) =>
        error === null ? resolve(pane) : reject(new Error(error)),
      );
      this.say({ kind: "do", id, command });
    });
  }

  /** Follow a terminal until the returned function is called. */
  watch(pane: string, viewer: Viewer): () => void {
    const feed = this.nextFeed++;
    this.feeds.set(feed, { pane, viewer, unreported: 0 });
    if (this.link.value === "open") this.say({ kind: "watch", feed, pane });
    return () => {
      if (this.feeds.delete(feed) && this.link.value === "open") {
        this.say({ kind: "unwatch", feed });
      }
    };
  }

  private readonly hurry = (): void => {
    if (document.visibilityState !== "visible" || this.socket || this.closed) return;
    clearTimeout(this.timer);
    this.retry = FIRST_RETRY;
    this.open();
  };

  private open(): void {
    const socket = new WebSocket(live(this.workspace));
    socket.binaryType = "arraybuffer";
    this.socket = socket;
    socket.onopen = () => {
      this.retry = FIRST_RETRY;
      this.link.value = "open";
      for (const [feed, { pane }] of this.feeds) this.say({ kind: "watch", feed, pane });
    };
    socket.onmessage = ({ data }) => {
      if (typeof data === "string") this.told(JSON.parse(data) as ToPage);
      else this.printed(new Uint8Array(data as ArrayBuffer));
    };
    socket.onclose = () => void this.lost(socket);
  }

  private async lost(socket: WebSocket): Promise<void> {
    if (this.socket !== socket) return;
    this.socket = null;
    this.browser.value = null;
    const asked = [...this.asked.values()];
    this.asked.clear();
    for (const answer of asked) answer(t("Lost the connection to muxel"), null);
    // muxel takes a question back when the browser that has it goes.
    this.ask(null);
    for (const feed of this.feeds.values()) feed.unreported = 0;
    if (this.closed) return;
    this.link.value = "connecting";
    // A browser doesn't say why a live connection was refused, so ask.
    const why = await reasonFor(this.workspace);
    if (this.closed || this.socket) return;
    if (why === "signedOut") {
      this.link.value = why;
      return;
    }
    this.link.value = why;
    this.timer = setTimeout(() => this.open(), this.retry);
    this.retry = Math.min(this.retry * 2, LAST_RETRY);
  }

  private say(message: FromPage): void {
    if (this.socket?.readyState === WebSocket.OPEN) this.socket.send(JSON.stringify(message));
  }

  private told(message: ToPage): void {
    switch (message.kind) {
      case "hello":
        this.browser.value = message.browser;
        break;
      case "state":
        this.show(message);
        break;
      case "done": {
        const answer = this.asked.get(message.id);
        this.asked.delete(message.id);
        answer?.(message.error, message.pane);
        break;
      }
      case "question":
        this.ask(message.question);
        break;
      case "ended":
        this.feeds.get(message.feed)?.viewer.ended();
        break;
      case "notify":
      case "chime":
      case "replied":
        this.tell(message);
        break;
    }
  }

  private printed(frame: Uint8Array): void {
    const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
    const id = view.getUint32(1);
    const feed = this.feeds.get(id);
    if (!feed) return;
    if (view.getUint8(0) === RESET) {
      feed.viewer.reset(view.getUint16(HEADER), view.getUint16(HEADER + 2));
      return;
    }
    const bytes = frame.subarray(HEADER);
    const socket = this.socket;
    feed.viewer.output(bytes, () => {
      // Drawn for a connection that is gone: the new one never sent these.
      if (this.socket !== socket) return;
      feed.unreported += bytes.length;
      if (feed.unreported >= REPORT_EVERY) {
        this.say({ kind: "drew", feed: id, bytes: feed.unreported });
        feed.unreported = 0;
      }
    });
  }
}

async function reasonFor(workspace: string): Promise<Link> {
  try {
    const answer = await ask("/api/workspaces");
    if (answer.status === 401) return "signedOut";
    const list = (await answer.json()) as { id: string; open: boolean }[];
    return list.some(({ id, open }) => id === workspace && open) ? "connecting" : "notOpen";
  } catch {
    return "connecting";
  }
}
