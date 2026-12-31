// What can be done with a pane, a project or a worktree, as menus.

import { askFor, broadcast, confirm, rename, runSharedTask, runTask } from "./dialogs";
import { gitGroups, openDiff, worktreeGitGroups } from "./git";
import { t } from "./i18n";
import { importInto } from "./import-agents";
import { type Item, submenu } from "./menu";
import { switchOn } from "./libraries";
import { openFile, unsaved } from "./open";
import { openPage } from "./preview";
import type { Pane, Place, Project, Repo, Shared, Worktree } from "./proto";
import { changesOpen, filesOpen, narrow } from "./screen";
import { run } from "./session";
import { readState, restartReading, stopReading, toggleReading } from "./reading";
import { openSettings } from "./settings";
import { groups, launcher, repos, selectProject, statuses, view } from "./store";
import { pickFiles } from "./upload";

export const newPane = (
  project: string,
  beside: string | null,
  place: Place,
  preset: string | null,
  worktree: string | null = null,
): void => {
  const known = launcher.value;
  // Pages open here, each its own way, and not in a pane.
  const url = known?.presets.find(({ id }) => id === (preset ?? known.preset))?.url ?? null;
  if (url !== null) openPage(url);
  else run({ name: "newPane", project, beside, place, preset, worktree });
};

/** Close them, unless that would lose something typed here. */
export function closePanes(panes: string[]): void {
  const close = (): void => run({ name: "close", panes });
  if (!panes.some((pane) => unsaved.value.has(pane))) return close();
  confirm({
    title: t("Close without saving?"),
    text: t("What you typed in this browser and didn't save stays out of the file."),
    go: t("Close"),
    done: close,
  });
}

export function sendToAll(inProject: Project): void {
  broadcast(inProject.panes.filter(({ id }) => statuses.value[id]));
}

/** What shared libraries have of one kind, with where it is from. */
export function sharedItems(
  kind: "runners" | "snippets" | "loops",
  icon: string,
  act: (shared: Shared, item: { requireInput: boolean }) => void,
): Item[] {
  return (launcher.value?.libraries ?? []).flatMap((library) =>
    library[kind].map(({ name, on, unavailable, requireInput }) => {
      const shared = { library: library.id, item: name };
      return {
        label: on ? name : t("Turn on {name}…", { name }),
        icon,
        mark: (on && unavailable) || library.name,
        disabled: on && unavailable !== null,
        act: () => (on ? act(shared, { requireInput }) : switchOn(shared)),
      };
    }),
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
    sharedItems("runners", "play.svg", (shared, { requireInput }) =>
      runSharedTask(shared, inProject.id, beside, requireInput),
    ),
    [
      {
        label: t("New agents get a git worktree"),
        icon: "git-branch.svg",
        mark: known.useWorktree ? "✓" : "",
        act: () => run({ name: "useWorktree", on: !known.useWorktree }),
      },
      ...(known.useTmux === null
        ? []
        : [
            {
              label: t("New agents run in tmux"),
              icon: "square-terminal.svg",
              mark: known.useTmux ? "✓" : "",
              act: () => run({ name: "useTmux", on: !known.useTmux }),
            },
          ]),
    ],
  ];
}

/** What can be done with an agent's last reply, or with the reading of it. */
function readItems(pane: string): Item[] {
  const state = readState(pane);
  const label = { idle: t("Read the last reply aloud"), playing: t("Pause reading"), paused: t("Go on reading") }[state];
  return [
    { label, icon: state === "playing" ? "pause.svg" : "volume-2.svg", act: () => toggleReading(pane) },
    ...(state === "idle"
      ? []
      : [
          { label: t("Read from the start"), icon: "refresh.svg", act: () => restartReading(pane) },
          { label: t("Stop reading"), icon: "circle-stop.svg", act: () => stopReading(pane) },
        ]),
  ];
}

export const toggleAuto = (pane: string, on: boolean): void => run({ name: "autoContinue", pane, on });

/** Keep an agent going that stops with work left, and what is typed to it for that. */
function autoItems(pane: string): Item[] {
  const auto = statuses.value[pane]?.auto;
  if (!auto) return [];
  return [
    {
      label: t("Auto-continue"),
      icon: "play.svg",
      mark: auto.on ? "✓" : "",
      act: () => toggleAuto(pane, !auto.on),
    },
    {
      label: t("Auto-continue message…"),
      icon: "message-square.svg",
      act: () =>
        askFor({
          title: t("Auto-continue message"),
          value: auto.message,
          hint: t("Empty for the one from Settings"),
          go: t("Save"),
          done: (text) => run({ name: "autoMessage", pane, text }),
        }),
    },
  ];
}

export function paneGroups(pane: Pane, inProject: Project): Item[][] {
  const runs = pane.kind === "terminal";
  const group = groups(inProject.layout).find(({ panes }) => panes.includes(pane.id));
  const others = group?.panes.filter((id) => id !== pane.id) ?? [];
  const snippets = pane.run ? (launcher.value?.snippets ?? []) : [];
  const at: Repo = pane.worktree
    ? { kind: "worktree", id: pane.worktree.id }
    : { kind: "project", id: inProject.id };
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
    [
      ...(runs && !inProject.remote && repos.value.branches[inProject.id]
        ? [{ label: t("Git diff"), icon: "diff.svg", act: () => openDiff(at) }]
        : []),
      ...(pane.run
        ? [{ label: t("Attach files…"), icon: "paperclip.svg", act: () => pickFiles({ pane: pane.id }) }]
        : []),
    ],
    pane.run ? readItems(pane.id) : [],
    pane.run ? autoItems(pane.id) : [],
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
        ? [{ label: t("Close other tabs"), icon: "close.svg", act: () => closePanes(others) }]
        : []),
      { label: t("Close"), icon: "close.svg", danger: true, act: () => closePanes([pane.id]) },
    ],
  ];
}

/** Show a panel beside the panes, or in their place where there is no room beside them. */
export function show(what: "files" | "changes"): void {
  if (narrow.value) view.value = what;
  else {
    view.value = "panes";
    (what === "files" ? filesOpen : changesOpen).value = true;
  }
}

/** What there is to see of a project besides its panes, and a file by its path. */
export function viewItems(inProject: Project): Item[] {
  return [
    { label: t("Files"), icon: "files.svg", act: () => show("files") },
    { label: t("Changes"), icon: "diff.svg", act: () => show("changes") },
    { label: t("Memory"), icon: "star.svg", act: () => (view.value = "memory") },
    { label: t("Web page…"), icon: "globe.svg", act: () => openPage("") },
    {
      label: t("Open file…"),
      icon: "file.svg",
      act: () =>
        askFor({
          title: t("Open file"),
          value: "",
          hint: "src/main.rs",
          go: t("Open"),
          done: (path) => path.trim() && openFile({ kind: "project", id: inProject.id }, path.trim()),
        }),
    },
  ];
}

export function projectGroups(inProject: Project, beside: string | null): Item[][] {
  const git = gitGroups(inProject);
  return [
    ...launchGroups(inProject, beside),
    [
      ...viewItems(inProject).map((item) => ({
        ...item,
        act: () => {
          selectProject(inProject.id);
          item.act();
        },
      })),
      ...(git.length ? [submenu({ label: t("Git"), icon: "git-branch.svg" }, () => gitGroups(inProject))] : []),
    ],
    [
      {
        label: t("Send to every agent…"),
        icon: "message-square.svg",
        disabled: !inProject.panes.some(({ id }) => statuses.value[id]),
        act: () => sendToAll(inProject),
      },
      { label: t("Import…"), icon: "plus.svg", act: () => importInto(inProject) },
      ...(inProject.startup
        ? [
            {
              label: t("Launch startup agents"),
              icon: "play.svg",
              act: () => run({ name: "launchStartup", project: inProject.id }),
            },
          ]
        : []),
      ...(inProject.panes.some(({ kind }) => kind === "terminal")
        ? [
            {
              label: t("Save panes as startup"),
              icon: "star.svg",
              act: () => run({ name: "saveStartup", project: inProject.id }),
            },
          ]
        : []),
      ...(inProject.remote === null
        ? []
        : [
            {
              label: t("Reconnect"),
              icon: "refresh.svg",
              act: () => run({ name: "reconnect", project: inProject.id }),
            },
          ]),
      {
        label: t("Rename"),
        icon: "pencil.svg",
        act: () => rename({ kind: "project", id: inProject.id }, inProject.name),
      },
      {
        label: t("Project options"),
        icon: "settings.svg",
        act: () => openSettings("project", inProject.id),
      },
    ],
  ];
}

export function worktreeGroups(worktree: Worktree, inProject: Project): Item[][] {
  const { id, name } = worktree;
  const known = launcher.value;
  const beside = inProject.panes.find(({ worktree }) => worktree?.id === id)?.id ?? null;
  return [
    (known?.presets ?? []).filter(({ url }) => url === null).map((preset) => ({
      label: t("New {name} here", { name: preset.name }),
      icon: preset.icon,
      act: () => newPane(inProject.id, beside, "right", preset.id, id),
    })),
    (known?.runners ?? []).map((runner) => ({
      label: runner.name,
      icon: "play.svg",
      act: () => runTask(runner, inProject.id, beside, id),
    })),
    ...worktreeGitGroups(worktree, inProject, beside !== null),
    [{ label: t("Rename"), icon: "pencil.svg", act: () => rename({ kind: "worktree", id }, name) }],
  ];
}
