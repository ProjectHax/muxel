// Speaking to an agent: this browser's microphone, and muxel's choice of who turns it
// into text.

import { signal } from "@preact/signals";
import { t } from "./i18n";
import { dictate } from "./look";
import { report } from "./session";

export type Dictation =
  | { is: "idle" }
  | { is: "asking" }
  | { is: "recording"; since: number }
  | { is: "transcribing" };

export const dictation = signal<Dictation>({ is: "idle" });

/** What gets the words: a pane's agent, or whatever has a text field. */
export type Listener = { pane: string } | { take(words: string): void };

/** What speech recognition works with. */
const RATE = 16_000;
/** muxel takes no more than this at once. */
const LONGEST = 10 * 60 * 1000;

let recorder: MediaRecorder | null = null;
let listener: Listener | null = null;
let turn = 0;
let limit: ReturnType<typeof setTimeout> | undefined;

/** Without a listener there is nothing to start, but what goes on can be ended. */
export function toggleDictation(to: Listener | null): void {
  if (dictation.value.is === "recording") finishDictation();
  else if (dictation.value.is !== "idle") return;
  else if (to) void startDictation(to);
  else report(t("Choose an agent's pane to dictate to"));
}

export async function startDictation(to: Listener): Promise<void> {
  if (dictation.value.is !== "idle") return;
  if (!navigator.mediaDevices) return report(t("Your browser only lets muxel use the microphone over HTTPS"));
  const mine = ++turn;
  listener = to;
  dictation.value = { is: "asking" };
  let microphone: MediaStream;
  try {
    microphone = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (error) {
    if (mine !== turn) return;
    dictation.value = { is: "idle" };
    const missing = error instanceof DOMException && error.name === "NotFoundError";
    return report(missing ? t("This device has no microphone") : t("The browser wasn't allowed to use the microphone"));
  }
  const off = (): void => microphone.getTracks().forEach((track) => track.stop());
  if (mine !== turn) return off();
  const said: Blob[] = [];
  const recording = new MediaRecorder(microphone);
  recording.ondataavailable = ({ data }) => said.push(data);
  recording.onstop = () => {
    off();
    clearTimeout(limit);
    if (mine === turn) void transcribe(mine, new Blob(said, { type: recording.mimeType }));
  };
  recorder = recording;
  recording.start();
  limit = setTimeout(finishDictation, LONGEST);
  dictation.value = { is: "recording", since: Date.now() };
}

/** Enough was said. */
export function finishDictation(): void {
  if (dictation.value.is === "asking") return dropDictation();
  if (dictation.value.is !== "recording") return;
  dictation.value = { is: "transcribing" };
  recorder?.stop();
}

/** Forget what was said. */
export function dropDictation(): void {
  turn++;
  if (recorder && recorder.state !== "inactive") recorder.stop();
  recorder = null;
  listener = null;
  dictation.value = { is: "idle" };
}

async function transcribe(mine: number, said: Blob): Promise<void> {
  const to = listener;
  try {
    const samples = await samplesOf(said);
    if (mine !== turn || !to) return;
    const words = await dictate(samples, "pane" in to ? to.pane : null);
    if (mine === turn && words && "take" in to) to.take(words);
  } catch (error) {
    if (mine === turn) report(error);
  } finally {
    if (mine === turn) dropDictation();
  }
}

/** One channel at the rate that is wanted, two bytes for each sample. */
async function samplesOf(said: Blob): Promise<Blob> {
  // Decoding for a context brings it to the context's rate.
  const at = new OfflineAudioContext(1, 1, RATE);
  const sound = await at.decodeAudioData(await said.arrayBuffer());
  const channels = Array.from({ length: sound.numberOfChannels }, (_, one) => sound.getChannelData(one));
  const samples = new DataView(new ArrayBuffer(sound.length * 2));
  for (let index = 0; index < sound.length; index++) {
    const all = channels.reduce((sum, channel) => sum + (channel[index] ?? 0), 0) / channels.length;
    samples.setInt16(index * 2, Math.round(Math.max(-1, Math.min(1, all)) * 0x7fff), true);
  }
  return new Blob([samples]);
}
