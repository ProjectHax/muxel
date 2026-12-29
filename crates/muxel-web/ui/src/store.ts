// What muxel said it shows, and what this browser itself has selected.

import { batch, computed, signal } from "@preact/signals";
import type { Layout, Pane, PaneStatus, Project, State, Theme, Workspace } from "./proto";

export const workspace = signal<Workspace | null>(null);
export const theme = signal<Theme | null>(null);
/** `null` until muxel has said. */
export const projects = signal<Project[] | null>(null);
export const statuses = signal<Record<string, PaneStatus>>({});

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
      break;
    case "statuses":
      statuses.value = state.value as Record<string, PaneStatus>;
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
  });
}

export function findPane(inProject: Project, id: string | null): Pane | null {
  return inProject.panes.find((pane) => pane.id === id) ?? null;
}

/** Forget the workspace, but not how it looked. */
export function clear(): void {
  batch(() => {
    workspace.value = null;
    projects.value = null;
    statuses.value = {};
  });
}
