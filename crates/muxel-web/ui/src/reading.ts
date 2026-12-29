// Agents' replies, read aloud from this browser's speakers. One voice at a time: a
// pane that is read keeps its place when another one starts.

import { signal } from "@preact/signals";
import { t } from "./i18n";
import { fetchSpeech, look } from "./look";
import type { SpokenReply } from "./proto";
import { report } from "./session";
import { play, type Playing } from "./sound";

interface Reading {
  reply: SpokenReply;
  /** The piece that is spoken now, or that it goes on with. */
  at: number;
}

const readings = new Map<string, Reading>();
/** The pane that is read now. */
const speaking = signal<string | null>(null);
/** Panes that have a place to go on from. */
const paused = signal<ReadonlySet<string>>(new Set());
/** New replies that wait for their turn. */
let waiting: string[] = [];
/** Goes up when something else is to be heard: what was going on stops at that. */
let turn = 0;
let sound: Playing | null = null;

export type ReadState = "idle" | "playing" | "paused";

export const readState = (pane: string): ReadState =>
  speaking.value === pane ? "playing" : paused.value.has(pane) ? "paused" : "idle";

/** Read a pane's last reply, or pause that, or go on with it. */
export function toggleReading(pane: string): void {
  if (speaking.value === pane) return hush();
  void read(pane, readings.get(pane) ?? null);
}

export function restartReading(pane: string): void {
  hush();
  const known = readings.get(pane);
  if (known) known.at = 0;
  void read(pane, known ?? null);
}

/** Whatever is being read, or else what `pane` would go on with. */
export function stopReading(pane: string | null): void {
  const gone = speaking.value ?? pane;
  waiting = [];
  hush();
  if (gone) forget(gone);
}

/** The pane that is read now, for a button that is there wherever one is. */
export const readingNow = (): string | null => speaking.value;

/** A new reply. It is read once what is ahead of it is done. */
export function readNext(pane: string): void {
  forget(pane);
  if (speaking.value === null) void read(pane, null);
  else if (!waiting.includes(pane)) waiting.push(pane);
}

function hush(): void {
  turn++;
  sound?.stop();
  sound = null;
  if ("speechSynthesis" in window) speechSynthesis.cancel();
  const pane = speaking.value;
  speaking.value = null;
  if (pane && readings.has(pane)) paused.value = new Set([...paused.value, pane]);
}

function forget(pane: string): void {
  readings.delete(pane);
  if (!paused.value.has(pane)) return;
  const left = new Set(paused.value);
  left.delete(pane);
  paused.value = left;
}

async function read(pane: string, known: Reading | null): Promise<void> {
  hush();
  const mine = ++turn;
  speaking.value = pane;
  try {
    const reading = known ?? { reply: await look({ about: "reply", pane }), at: 0 };
    if (mine !== turn) return;
    readings.set(pane, reading);
    // The next piece is on its way while this one is heard.
    let ahead: Promise<Blob> | null = null;
    const { reply } = reading;
    let byMuxel = reply.byMuxel;
    for (; reading.at < reply.pieces.length; reading.at++) {
      const piece = reply.pieces[reading.at] ?? "";
      if (byMuxel) {
        const bytes: Blob | null = await (ahead ?? fetchSpeech(piece)).catch((error: unknown) => {
          // As on the desktop, where the system's voice goes on for one that can't.
          if (!("speechSynthesis" in window)) throw error;
          if (mine === turn) report(error);
          return null;
        });
        if (mine !== turn) return;
        byMuxel = bytes !== null;
        const next = reply.pieces[reading.at + 1];
        ahead = bytes === null || next === undefined ? null : fetchSpeech(next);
        // Whoever stops in between isn't told of it.
        ahead?.catch(() => {});
        if (bytes) {
          const playing = await play(bytes);
          if (mine !== turn) return playing.stop();
          sound = playing;
          await playing.done;
        }
      }
      if (!byMuxel) await say(piece, reply.rate);
      if (mine !== turn) return;
    }
  } catch (error) {
    if (mine !== turn) return;
    report(error);
  }
  speaking.value = null;
  forget(pane);
  const next = waiting.shift();
  if (next) void read(next, null);
}

function say(text: string, rate: number): Promise<void> {
  if (!("speechSynthesis" in window)) return Promise.reject(new Error(t("This browser has no voice of its own")));
  return new Promise((resolve, reject) => {
    const words = new SpeechSynthesisUtterance(text);
    words.rate = rate;
    words.onend = () => resolve();
    words.onerror = ({ error }) =>
      error === "canceled" || error === "interrupted"
        ? resolve()
        : reject(new Error(t("This browser couldn't read that aloud")));
    speechSynthesis.speak(words);
  });
}
