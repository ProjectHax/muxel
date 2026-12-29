// The desktop's shortcuts, on the page. Browsers keep some for themselves, such as
// Ctrl+T and Ctrl+Shift+W: those never get here, and the same things are in menus.

import { effect, signal } from "@preact/signals";
import { closePanes, newPane, presetItems, sendToAll, show } from "./actions";
import { dictation, finishDictation, startDictation, toggleDictation } from "./dictation";
import { t } from "./i18n";
import { isMac } from "./keys";
import { paletteOpen } from "./palette";
import { editing } from "./open";
import { typingIn } from "./panes";
import { readingNow, restartReading, stopReading, toggleReading } from "./reading";
import { drawer } from "./screen";
import { run } from "./session";
import {
  closing,
  findPane,
  focused,
  groups,
  launcher,
  project,
  projects,
  selectPane,
  selectProject,
  statuses,
  toggleView,
} from "./store";
import { parse, pressed, type Shortcut, written } from "./shortcut";

export const keysOpen = signal(false);

/** What each action does here, with its name for the list. */
const actions: Record<string, { label: () => string; act(number: number): void; release?(): void }> = {
  GlobalSearch: { label: () => t("Search panes and commands"), act: () => toggle(paletteOpen) },
  SplitRight: { label: () => t("Split right"), act: () => split("right") },
  SplitDown: { label: () => t("Split down"), act: () => split("below") },
  NewPane: { label: () => t("New pane"), act: () => split("right") },
  NewTab: { label: () => t("New tab"), act: () => split("tab") },
  NewAgent: { label: () => t("New agent from a preset"), act: (number) => launch(number) },
  ClosePane: { label: () => t("Close"), act: () => focused.value && closePanes([focused.value]) },
  UndoClose: {
    label: () => t("Undo close"),
    act: () => closing.value[0] && run({ name: "undoClose", close: closing.value[0].id }),
  },
  TabNext: { label: () => t("Next tab"), act: () => stepTab(1) },
  TabPrev: { label: () => t("Previous tab"), act: () => stepTab(-1) },
  JumpToTab: { label: () => t("Go to tab"), act: (number) => goToTab(number - 1) },
  JumpToProject: { label: () => t("Go to project"), act: (number) => goToProject(number - 1) },
  FocusNext: { label: () => t("Next pane"), act: () => stepGroup(1) },
  FocusPrev: { label: () => t("Previous pane"), act: () => stepGroup(-1) },
  FocusLeft: { label: () => t("Pane to the left"), act: () => stepTowards(-1, 0) },
  FocusRight: { label: () => t("Pane to the right"), act: () => stepTowards(1, 0) },
  FocusUp: { label: () => t("Pane above"), act: () => stepTowards(0, -1) },
  FocusDown: { label: () => t("Pane below"), act: () => stepTowards(0, 1) },
  FocusAttention: { label: () => t("Next agent needing attention"), act: () => goToAttention() },
  SearchTerminal: {
    label: () => t("Search in the terminal or file"),
    act: () => (editing.value ?? typingIn.value)?.search(),
  },
  SaveFile: { label: () => t("Save the file"), act: () => editing.value?.save() },
  SaveFileAs: { label: () => t("Save the file as…"), act: () => editing.value?.saveAs() },
  FindInProject: { label: () => t("Find in the project's files"), act: () => show("files") },
  ClearTerminal: {
    label: () => t("Clear scrollback"),
    act: () => focused.value && run({ name: "clearScrollback", pane: focused.value }),
  },
  ToggleBroadcast: { label: () => t("Send to every agent…"), act: () => project.value && sendToAll(project.value) },
  ToggleWorktree: {
    label: () => t("New agents get a git worktree"),
    act: () => launcher.value && run({ name: "useWorktree", on: !launcher.value.useWorktree }),
  },
  ToggleSidebar: { label: () => t("Sidebar"), act: () => toggle(drawer) },
  ToggleDashboard: { label: () => t("All agents"), act: () => toggleView("dashboard") },
  ToggleSettings: { label: () => t("Settings"), act: () => toggleView("settings") },
  ToggleSpeechToText: {
    label: () => t("Dictate"),
    act: () => focused.value && toggleDictation({ pane: focused.value }),
  },
  HoldSpeechToText: {
    label: () => t("Dictate while held"),
    act: () => focused.value && void startDictation({ pane: focused.value }),
    release: () => dictation.value.is !== "transcribing" && finishDictation(),
  },
  ReadAloud: { label: () => t("Read the last reply aloud"), act: () => reads(toggleReading) },
  ReadAloudRestart: { label: () => t("Read from the start"), act: () => reads(restartReading) },
  ReadAloudStop: { label: () => t("Stop reading"), act: () => stopReading(focused.value) },
  ShowKeys: { label: () => t("Keyboard shortcuts"), act: () => toggle(keysOpen) },
};

/** On a Mac, Command is free for this where Ctrl+Shift is far to reach. */
const EXTRA: [string, string][] = isMac ? [["GlobalSearch", "cmd-k"]] : [];

/** What is read now, or else the pane in front. */
function reads(act: (pane: string) => void): void {
  const pane = readingNow() ?? focused.value;
  if (pane) act(pane);
}

/** What to do once this key is let go. */
let holding: { code: string; release(): void } | null = null;

function letGo(event?: KeyboardEvent): void {
  if (event && event.code !== holding?.code) return;
  holding?.release();
  holding = null;
}
// The key isn't seen going up in another window.
const left = (): void => letGo();

let known: { action: string; number: number; shortcut: Shortcut }[] = [];

/** `JumpToTab3` is `JumpToTab` with a 3. */
function numbered(name: string): { action: string; number: number } {
  const [, action = name, number = "0"] = /^(.*?)(\d*)$/.exec(name) ?? [];
  return { action, number: Number(number) };
}

/** Every shortcut that works here, for the list. */
export function shortcutList(): { label: string; keys: string }[] {
  const shortcuts = Object.entries(launcher.value?.shortcuts ?? {});
  return Object.entries(actions).flatMap(([action, { label }]) => {
    const own = shortcuts.filter(([name, keys]) => keys && numbered(name).action === action);
    const [first, last] = [own[0], own.at(-1)];
    if (!first || !last) return [];
    if (own.length === 1) return [{ label: label(), keys: written(first[1]) }];
    // `alt-1` to `alt-9` in one row, unless some were changed.
    const usual = own.every(([name, keys]) => keys === first[1].slice(0, -1) + numbered(name).number);
    if (usual) return [{ label: label(), keys: `${written(first[1])} … ${last[1].slice(-1)}` }];
    return own.map(([name, keys]) => ({ label: `${label()} ${numbered(name).number}`, keys: written(keys) }));
  });
}

export function listenForShortcuts(): () => void {
  const stop = effect(() => {
    const all = [...EXTRA, ...Object.entries(launcher.value?.shortcuts ?? {})];
    known = all.flatMap(([name, keys]) => {
      const { action, number } = numbered(name);
      const shortcut = parse(keys);
      return shortcut && actions[action] ? [{ action, number, shortcut }] : [];
    });
  });
  addEventListener("keydown", heard, { capture: true });
  addEventListener("keyup", letGo, { capture: true });
  addEventListener("blur", left);
  return () => {
    stop();
    removeEventListener("keydown", heard, { capture: true });
    removeEventListener("keyup", letGo, { capture: true });
    removeEventListener("blur", left);
  };
}

function heard(event: KeyboardEvent): void {
  // A dialog, a menu or the palette has the keyboard.
  if (event.isComposing || paletteOpen.value || document.querySelector("dialog[open], [role=menu]")) return;
  const inTerminal = event.target instanceof Element && event.target.closest(".xterm") !== null;
  const found = known.find(({ action, shortcut }) => {
    if (!pressed(shortcut, event)) return false;
    // Agents and shells use Ctrl with a letter themselves, as on the desktop.
    return !(inTerminal && shortcut.plainLetter && action !== "NewTab");
  });
  if (!found) return;
  event.preventDefault();
  event.stopImmediatePropagation();
  if (event.repeat) return;
  const action = actions[found.action];
  action?.act(found.number);
  if (action?.release) holding = { code: event.code, release: action.release };
}

function toggle(what: { value: boolean }): void {
  what.value = !what.value;
}

function split(place: "right" | "below" | "tab"): void {
  if (project.value) newPane(project.value.id, focused.value, place, null);
}

function launch(number: number): void {
  const here = project.value;
  const known = launcher.value;
  if (here && known) presetItems(here, focused.value, known.place)[number - 1]?.act();
}

function here() {
  const shown = project.value;
  const all = shown ? groups(shown.layout) : [];
  return { shown, all, group: all.find(({ panes }) => panes.includes(focused.value ?? "")) };
}

function stepTab(by: number): void {
  const { shown, group } = here();
  if (!shown || !group) return;
  const { panes } = group;
  const next = panes[(panes.indexOf(focused.value ?? "") + by + panes.length) % panes.length];
  if (next) selectPane(shown, next);
}

function goToTab(index: number): void {
  const { shown, group } = here();
  const pane = group?.panes[index];
  if (shown && pane) selectPane(shown, pane);
}

function goToProject(index: number): void {
  const there = projects.value?.[index];
  if (there) selectProject(there.id);
}

/** The groups as they are on the page: what is in front in each, and where. */
function onPage(): { pane: string; box: DOMRect }[] {
  return [...document.querySelectorAll<HTMLElement>("[data-group]")].map((group) => ({
    pane: group.dataset.pane ?? "",
    box: group.getBoundingClientRect(),
  }));
}

function stepGroup(by: number): void {
  const shown = project.value;
  const all = onPage();
  const next = all[(all.findIndex(({ pane }) => pane === focused.value) + by + all.length) % all.length];
  if (shown && next) selectPane(shown, next.pane);
}

function stepTowards(x: number, y: number): void {
  const shown = project.value;
  const all = onPage();
  const from = all.find(({ pane }) => pane === focused.value)?.box;
  if (!shown || !from) return;
  const middle = (box: DOMRect) => ({ x: box.left + box.width / 2, y: box.top + box.height / 2 });
  const start = middle(from);
  const ahead = all
    .map(({ pane, box }) => {
      const to = middle(box);
      const along = (to.x - start.x) * x + (to.y - start.y) * y;
      const aside = Math.abs((to.x - start.x) * y) + Math.abs((to.y - start.y) * x);
      return { pane, along, far: along + aside * 2 };
    })
    .filter(({ along }) => along > 1)
    .sort((a, b) => a.far - b.far)[0];
  if (ahead) selectPane(shown, ahead.pane);
}

/** Blocked ones first, then those that are done, starting after the pane in front. */
function goToAttention(): void {
  const all = (projects.value ?? []).flatMap((inProject) =>
    inProject.panes.map(({ id }) => ({ inProject, id })),
  );
  const from = all.findIndex(({ id }) => id === focused.value) + 1;
  const inOrder = [...all.slice(from), ...all.slice(0, from)];
  const wants = (id: string, status: string): boolean => {
    const now = statuses.value[id];
    return now?.status === status && !now.seen;
  };
  const next =
    inOrder.find(({ id }) => wants(id, "blocked")) ?? inOrder.find(({ id }) => wants(id, "done"));
  if (next && findPane(next.inProject, next.id)) selectPane(next.inProject, next.id);
}
