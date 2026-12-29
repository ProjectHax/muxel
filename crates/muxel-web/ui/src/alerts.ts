// What this browser says of an agent that finished or waits, and of what else muxel
// alerts about. muxel decides when: it knows which pane this browser is looking at.

import { effect } from "@preact/signals";
import { notes, readsNew, sounds } from "./device";
import { fetchSound } from "./look";
import type { Note, Sound, ToPage } from "./proto";
import { readNext } from "./reading";
import { connection } from "./session";
import { type Playing, play } from "./sound";
import { alarm, focused, projects, selectPane, view } from "./store";
import { t } from "./i18n";

/** Somebody is looking at the page. */
const attended = (): boolean => document.visibilityState === "visible" && document.hasFocus();

/** Keep muxel told which pane is being looked at, if any. */
export function sayWhatIsSeen(): () => void {
  let said: string | null | undefined;
  let to: string | null = null;
  const say = (): void => {
    const link = connection.value;
    const me = link?.browser.value ?? null;
    const pane = attended() && view.value === "panes" ? focused.value : null;
    if (!link || !me) return;
    if (me === to && pane === said) return;
    [to, said] = [me, pane];
    link.run({ name: "lookAt", pane }).catch(() => {});
  };
  const stop = effect(say);
  document.addEventListener("visibilitychange", say);
  addEventListener("focus", say);
  addEventListener("blur", say);
  return () => {
    stop();
    document.removeEventListener("visibilitychange", say);
    removeEventListener("focus", say);
    removeEventListener("blur", say);
  };
}

/** What muxel says for this browser to make known. */
export function heard(told: Extract<ToPage, { kind: "notify" | "chime" | "replied" }>): void {
  switch (told.kind) {
    case "notify":
      return void notify(told.note);
    case "chime":
      return void ring(told.sound);
    case "replied": {
      const wanted = readsNew.value;
      if (wanted === "all" || (wanted === "focused" && attended() && focused.value === told.pane)) readNext(told.pane);
    }
  }
}

let chime: Playing | null = null;

/** `toTry` rings though this browser keeps quiet otherwise. */
export async function ring(sound: Sound, toTry = false): Promise<void> {
  if (sounds.value === "off" && !toTry) return;
  try {
    const bytes = await fetchSound(sound);
    chime?.stop();
    chime = await play(bytes);
  } catch {
    // The page hasn't been touched yet, or muxel has just gone. What it was about is
    // still to be seen.
  }
}

/** As long as muxel sounds for them, and as often. */
const AGAIN = 3000;

export function ringForReminders(): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let ringing = false;
  const next = async (): Promise<void> => {
    await ring("reminder");
    await chime?.done;
    if (ringing) timer = setTimeout(() => void next(), AGAIN);
  };
  let known: ReadonlySet<string> = new Set(alarm.peek().ringing.map(({ id }) => id));
  const stopNotes = effect(() => {
    const { ringing } = alarm.value;
    for (const { id, message } of ringing) {
      if (!known.has(id)) void notify({ title: t("Reminder"), text: message, pane: null });
    }
    known = new Set(ringing.map(({ id }) => id));
  });
  const stop = effect(() => {
    const now = alarm.value.sounding && alarm.value.ringing.length > 0 && sounds.value === "on";
    if (now === ringing) return;
    ringing = now;
    clearTimeout(timer);
    if (now) void next();
    else chime?.stop();
  });
  return () => {
    stop();
    stopNotes();
    ringing = false;
    clearTimeout(timer);
  };
}

export const canNotify = (): boolean => "Notification" in window && window.isSecureContext;

/** Ask the user's leave, which browsers only allow after a press. */
export async function allowNotes(): Promise<boolean> {
  if (!canNotify()) return false;
  if ((await Notification.requestPermission()) !== "granted") return false;
  await helper();
  return true;
}

/** Phones only show those of a worker. It needs a certificate that the device trusts. */
async function helper(): Promise<ServiceWorkerRegistration | null> {
  try {
    await navigator.serviceWorker.register("/notes.js");
    return await navigator.serviceWorker.ready;
  } catch {
    return null;
  }
}

export async function notify({ title, text, pane }: Note): Promise<void> {
  if (notes.value === "off" || !canNotify() || Notification.permission !== "granted" || attended()) return;
  // muxel's own chime is for the same thing.
  const options: NotificationOptions = { body: text, icon: "/muxel.svg", silent: true, tag: pane ?? title };
  try {
    const note = new Notification(title, options);
    note.onclick = () => {
      window.focus();
      note.close();
      goToPane(pane);
    };
  } catch {
    const worker = await helper();
    await worker?.showNotification(title, { ...options, data: { pane } }).catch(() => {});
  }
}

function goToPane(pane: string | null): void {
  const there = projects.value?.find(({ panes }) => panes.some(({ id }) => id === pane));
  if (there && pane) selectPane(there, pane);
}

/** A press on one that a worker showed. */
export function listenForNotes(): () => void {
  const heard = ({ data }: MessageEvent): void => goToPane((data as { pane?: string }).pane ?? null);
  navigator.serviceWorker?.addEventListener("message", heard);
  return () => navigator.serviceWorker?.removeEventListener("message", heard);
}
