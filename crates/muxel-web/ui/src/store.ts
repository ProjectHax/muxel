// What muxel said it shows, and what this browser itself has selected.

import { batch, computed, signal } from "@preact/signals";
import type {
  Alarm,
  Closing,
  Launcher,
  Layout,
  Notification,
  Pane,
  PaneStatus,
  Project,
  Repos,
  State,
  Theme,
  Update,
  Workspace,
} from "./proto";

export const workspace = signal<Workspace | null>(null);
export const theme = signal<Theme | null>(null);
/** `null` until muxel has said. */
export const projects = signal<Project[] | null>(null);
export const statuses = signal<Record<string, PaneStatus>>({});
export const launcher = signal<Launcher | null>(null);
export const notifications = signal<Notification[]>([]);
export const closing = signal<Closing[]>([]);
const noRepos: Repos = { branches: {}, changed: {}, pullRequests: false };
export const repos = signal<Repos>(noRepos);

const noAlarm: Alarm = { sounding: false, ringing: [] };
export const alarm = signal<Alarm>(noAlarm);
export const update = signal<Update | null>(null);

const chosenProject = signal<string | null>(null);
/** The pane chosen last in each project. */
const chosenPane = signal<Record<string, string>>({});
/** The tab chosen in each group of tabs. */
const chosenTab = signal<Record<string, string>>({});

export const project = computed<Project | null>(() => {
  const all = projects.value ?? [];
  return all.find(({ id }) => id === chosenProject.value) ?? all[0] ?? null;
});

export function show(state: State): void {
  switch (state.topic) {
    case "workspace":
      workspace.value = state.value;
      break;
    case "theme":
      theme.value = state.value;
      break;
    case "projects":
      projects.value = state.value;
      goToOpened();
      break;
    case "statuses":
      statuses.value = state.value as Record<string, PaneStatus>;
      break;
    case "launcher":
      launcher.value = state.value;
      break;
    case "notifications":
      notifications.value = state.value;
      break;
    case "closing":
      closing.value = state.value;
      break;
    case "repos":
      repos.value = state.value;
      break;
    case "alarm":
      alarm.value = state.value;
      break;
    case "update":
      update.value = state.value;
      break;
  }
}

export type Tabs = Extract<Layout, { kind: "tabs" }>;

/** Every group of tabs, in the order they are read. */
export function groups(layout: Layout | null): Tabs[] {
  if (!layout) return [];
  return layout.kind === "tabs" ? [layout] : layout.parts.flatMap(groups);
}

/** The pane in front of a group: this browser's choice, or else the desktop's. */
export function front(tabs: Tabs, chosen: Record<string, string>): string | null {
  const mine = chosen[tabs.id];
  if (mine && tabs.panes.includes(mine)) return mine;
  return tabs.panes[tabs.active] ?? tabs.panes[0] ?? null;
}

export const frontOf = (tabs: Tabs): string | null => front(tabs, chosenTab.value);

/** What has the middle of the page. */
export type View =
  | "panes"
  | "dashboard"
  | "changes"
  | "memory"
  | "files"
  | "accomplishments"
  | "reminders"
  | "chat"
  | "workflows"
  | "tasks"
  | "settings";
export const view = signal<View>("panes");
/** To the panes from `to`, or else to it. */
export const toggleView = (to: View): void => void (view.value = view.value === to ? "panes" : to);
/** The group of tabs that has the project's whole space, by its id. */
export const maximized = signal<string | null>(null);

/** The pane that typing goes to. */
export const focused = computed<string | null>(() => {
  const shown = project.value;
  if (!shown) return null;
  const inFront = groups(shown.layout).map(frontOf);
  const mine = chosenPane.value[shown.id];
  return (mine && inFront.includes(mine) ? mine : inFront[0]) ?? null;
});

export function selectProject(id: string): void {
  chosenProject.value = id;
}

export function selectPane(inProject: Project, pane: string): void {
  const group = groups(inProject.layout).find(({ panes }) => panes.includes(pane));
  batch(() => {
    chosenProject.value = inProject.id;
    chosenPane.value = { ...chosenPane.value, [inProject.id]: pane };
    if (group) chosenTab.value = { ...chosenTab.value, [group.id]: pane };
    // Whatever hides it goes.
    if (maximized.value !== group?.id) maximized.value = null;
    view.value = "panes";
  });
}

/** Show the pane after `pane`, or the one before, in the order of the layout. */
export function goBeside(pane: string, by: 1 | -1): void {
  const inProject = projects.value?.find(({ panes }) => panes.some(({ id }) => id === pane));
  if (!inProject) return;
  const all = groups(inProject.layout).flatMap(({ panes }) => panes);
  const next = all[all.indexOf(pane) + by];
  if (next) selectPane(inProject, next);
}

/** A pane that this browser opened, until muxel lists it. */
let opened: string | null = null;

export function goTo(pane: string): void {
  opened = pane;
  openedHere.add(pane);
  goToOpened();
}

/** Panes that this browser opened and hasn't shown yet: they start in its size. */
export const openedHere = new Set<string>();

function goToOpened(): void {
  const there = projects.value?.find(({ panes }) => panes.some(({ id }) => id === opened));
  if (!opened || !there) return;
  selectPane(there, opened);
  opened = null;
}

export function findPane(inProject: Project, id: string | null): Pane | null {
  return inProject.panes.find((pane) => pane.id === id) ?? null;
}

/** Forget the workspace, but not how it looked. */
export function clear(): void {
  batch(() => {
    workspace.value = null;
    projects.value = null;
    view.value = "panes";
    statuses.value = {};
    launcher.value = null;
    notifications.value = [];
    closing.value = [];
    repos.value = noRepos;
    alarm.value = noAlarm;
    update.value = null;
  });
}
