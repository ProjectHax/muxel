// What can be done with a pane, a project or a worktree, as menus.

import { broadcast, rename, runSharedTask, runTask } from "./dialogs";
import { t } from "./i18n";
import type { Item } from "./menu";
import type { Pane, Place, Project, Shared, Worktree } from "./proto";
import { run } from "./session";
import { groups, launcher, statuses } from "./store";

export const newPane = (
  project: string,
  beside: string | null,
  place: Place,
  preset: string | null,
  worktree: string | null = null,
): void => run({ name: "newPane", project, beside, place, preset, worktree });

export function restartOrClose(name: "restart" | "close", pane: string | null): void {
  if (pane) run(name === "close" ? { name, panes: [pane] } : { name, pane });
}

export function sendToAll(inProject: Project): void {
  broadcast(inProject.panes.filter(({ id }) => statuses.value[id]));
}

/** What shared libraries have of one kind, with where it is from. */
export function sharedItems(
  kind: "runners" | "snippets" | "loops",
  icon: string,
  act: (shared: Shared) => void,
): Item[] {
  return (launcher.value?.libraries ?? []).flatMap((library) =>
    library[kind].map(({ name, unavailable }) => ({
      label: name,
      icon,
      mark: unavailable ?? library.name,
      disabled: unavailable !== null,
      act: () => act({ library: library.id, item: name }),
    })),
  );
}

/** Every agent preset, opening at `place`. */
export function presetItems(inProject: Project, beside: string | null, place: Place): Item[] {
  return (launcher.value?.presets ?? []).map(({ id, name, icon }) => ({
    label: name,
    icon,
    mark: id === launcher.value?.preset ? t("default") : undefined,
    act: () => newPane(inProject.id, beside, place, id),
  }));
}

export function launchGroups(inProject: Project, beside: string | null): Item[][] {
  const known = launcher.value;
  if (!known) return [];
  return [
    presetItems(inProject, beside, known.place),
    known.runners.map((runner) => ({
      label: runner.name,
      icon: "play.svg",
      act: () => runTask(runner, inProject.id, beside),
    })),
    sharedItems("runners", "play.svg", (shared) => runSharedTask(shared, inProject.id, beside)),
    [
      {
        label: t("New agents get a git worktree"),
        icon: "git-branch.svg",
        mark: known.useWorktree ? "✓" : "",
        act: () => run({ name: "useWorktree", on: !known.useWorktree }),
      },
    ],
  ];
}

export function paneGroups(pane: Pane, inProject: Project): Item[][] {
  const runs = pane.kind === "terminal";
  const group = groups(inProject.layout).find(({ panes }) => panes.includes(pane.id));
  const others = group?.panes.filter((id) => id !== pane.id) ?? [];
  const snippets = pane.run ? (launcher.value?.snippets ?? []) : [];
  const close = (panes: string[]): void => run({ name: "close", panes });
  return [
    [
      {
        label: t("Split right"),
        icon: "panel-right.svg",
        act: () => newPane(inProject.id, pane.id, "right", null),
      },
      {
        label: t("Split down"),
        icon: "panel-bottom.svg",
        act: () => newPane(inProject.id, pane.id, "below", null),
      },
      { label: t("New tab"), icon: "plus.svg", act: () => newPane(inProject.id, pane.id, "tab", null) },
      ...(runs
        ? [{ label: t("Duplicate"), icon: "copy.svg", act: () => run({ name: "duplicate", pane: pane.id }) }]
        : []),
    ],
    snippets.map(({ id, name }) => ({
      label: name,
      icon: "message-square.svg",
      act: () => run({ name: "sendSnippet", snippet: id, pane: pane.id }),
    })),
    pane.run
      ? sharedItems("snippets", "message-square.svg", (shared) =>
          run({ name: "sendSharedSnippet", shared, pane: pane.id }),
        )
      : [],
    [
      {
        label: t("Rename"),
        icon: "pencil.svg",
        act: () => rename({ kind: "pane", id: pane.id }, pane.title),
      },
      {
        label: pane.pinned ? t("Unpin") : t("Pin"),
        icon: "pin.svg",
        act: () => run({ name: "togglePin", pane: pane.id }),
      },
      ...(runs
        ? [
            {
              label: t("Clear scrollback"),
              icon: "delete.svg",
              disabled: !pane.run,
              act: () => run({ name: "clearScrollback", pane: pane.id }),
            },
            { label: t("Restart"), icon: "refresh.svg", act: () => run({ name: "restart", pane: pane.id }) },
          ]
        : []),
    ],
    [
      ...(others.length
        ? [{ label: t("Close other tabs"), icon: "close.svg", act: () => close(others) }]
        : []),
      { label: t("Close"), icon: "close.svg", danger: true, act: () => close([pane.id]) },
    ],
  ];
}

export function projectGroups(inProject: Project, beside: string | null): Item[][] {
  return [
    ...launchGroups(inProject, beside),
    [
      {
        label: t("Send to every agent…"),
        icon: "message-square.svg",
        disabled: !inProject.panes.some(({ id }) => statuses.value[id]),
        act: () => sendToAll(inProject),
      },
      {
        label: t("Rename"),
        icon: "pencil.svg",
        act: () => rename({ kind: "project", id: inProject.id }, inProject.name),
      },
    ],
  ];
}

export function worktreeGroups({ id, name }: Worktree, inProject: Project): Item[][] {
  const known = launcher.value;
  const beside = inProject.panes.find(({ worktree }) => worktree?.id === id)?.id ?? null;
  return [
    (known?.presets ?? []).map((preset) => ({
      label: t("New {name} here", { name: preset.name }),
      icon: preset.icon,
      act: () => newPane(inProject.id, beside, "right", preset.id, id),
    })),
    (known?.runners ?? []).map((runner) => ({
      label: runner.name,
      icon: "play.svg",
      act: () => runTask(runner, inProject.id, beside, id),
    })),
    [{ label: t("Rename"), icon: "pencil.svg", act: () => rename({ kind: "worktree", id }, name) }],
  ];
}
