// The connection of this page, and what can be said over it from anywhere.

import { signal } from "@preact/signals";
import { Connection, type News } from "./connection";
import type { Command, Key, Question } from "./proto";
import { content, drafts } from "./drafts";
import { clear, goTo, show } from "./store";

export const connection = signal<Connection | null>(null);
/** What muxel wants to know before it goes on with something asked for here. */
export const question = signal<Question | null>(null);

/** What this browser alerts about, once something listens for that. */
let hear: (news: News) => void = () => {};
export const listenForNews = (heard: (news: News) => void): void => void (hear = heard);

export function connect(workspace: string): void {
  disconnect();
  connection.value = new Connection(
    workspace,
    show,
    (asked) => (question.value = asked),
    (news) => hear(news),
  );
}

export function disconnect(): void {
  connection.value?.close();
  connection.value = null;
  clear();
  content.value = null;
  drafts.value = {};
}

export const problem = signal<string | null>(null);
let hide: ReturnType<typeof setTimeout> | undefined;

export function report(error: unknown): void {
  problem.value = error instanceof Error ? error.message : String(error);
  clearTimeout(hide);
  hide = setTimeout(() => (problem.value = null), 6000);
}

/** Goes up when something done here may have changed files, or what git says of them. */
export const touched = signal(0);
const touches = new Set<Command["name"]>([
  "addAccomplishment",
  "addLibrary",
  "addReminder",
  "addTask",
  "addToGit",
  "answer",
  "copyShared",
  "defaultPreset",
  "deleteAccomplishment",
  "deleteChat",
  "deleteItem",
  "discardFile",
  "dismissReminders",
  "dismissWorkflow",
  "forWorktree",
  "git",
  "library",
  "listChatModels",
  "pauseWorkflows",
  "newItem",
  "reminder",
  "removeTeamWorkflow",
  "renameChat",
  "renameFile",
  "retryChat",
  "runWorkflow",
  "setProject",
  "shareItem",
  "stage",
  "stopChat",
  "stopWorkflow",
  "switchOffLoop",
  "switchOffTeamWorkflow",
  "switchOnLoop",
  "switchOnTeamWorkflow",
  "switchWorkflow",
  "task",
  "unstage",
]);

/** Do something in the app, and tell the user if it can't be done. `then` is for when it was. */
export function run(command: Command, then?: () => void, otherwise?: () => void): void {
  connection.value
    ?.run(command)
    .then((pane) => {
      if (pane) goTo(pane);
      then?.();
    })
    .catch((why) => {
      report(why);
      otherwise?.();
    })
    .finally(() => touches.has(command.name) && touched.value++);
}

/** Ctrl or Alt tapped on the phone's key bar, for the next key. */
export const held = signal({ ctrl: false, alt: false });

export function press(pane: string, key: Partial<Key> & { key: string }): void {
  const { ctrl, alt } = held.value;
  held.value = { ctrl: false, alt: false };
  run({
    name: "press",
    pane,
    key: { ctrl, alt, shift: false, platform: false, ...key },
  });
}

/** Characters from the keyboard, or an input method, or a phone's dictation. */
export function type(pane: string, text: string): void {
  if (text === "\r" || text === "\n") return press(pane, { key: "enter" });
  if (text === "\x7f") return press(pane, { key: "backspace" });
  const { ctrl, alt } = held.value;
  if ((ctrl || alt) && text.length === 1) {
    return press(pane, { key: text === " " ? "space" : text.toLowerCase() });
  }
  // Several lines at once would otherwise be sent one by one.
  if (/[\r\n]/.test(text)) return run({ name: "paste", pane, text });
  const plain = text.replace(/[\x00-\x1f\x7f]/g, "");
  if (plain) run({ name: "type", pane, text: plain });
}
