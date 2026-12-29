// The command palette: everything that can be started or gone to, by name.

import { signal } from "@preact/signals";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { launchGroups, paneGroups, sharedItems, viewItems } from "./actions";
import { gitGroups } from "./git";
import { t } from "./i18n";
import { useLook } from "./look";
import { matches } from "./matches";
import type { Item } from "./menu";
import { newProject } from "./new-project";
import { openFile } from "./open";
import { Icon } from "./parts";
import { run } from "./session";
import { settingsItems } from "./settings";
import { findPane, focused, launcher, project, projects, selectPane, statuses, update, view } from "./store";
import { folderOf, nameOf } from "./tree";
import { showUpdate } from "./updates";
import { blankWorkflow } from "./workflows";

export const paletteOpen = signal(false);

/** What can be typed for, the likeliest first. */
function everything(): Item[] {
  const here = project.value;
  const pane = here && findPane(here, focused.value);
  const known = launcher.value;
  const panes = (projects.value ?? []).flatMap((inProject) =>
    inProject.panes.map((one) => ({
      label: one.title,
      icon: one.icon,
      mark: [inProject.name, statuses.value[one.id]?.label].filter(Boolean).join(" · "),
      act: () => selectPane(inProject, one.id),
    })),
  );
  return [
    ...panes,
    ...(here ? launchGroups(here, pane?.id ?? null).flat() : []),
    ...(here && pane ? paneGroups(pane, here).flat() : []),
    ...(here ? [...viewItems(here), ...gitGroups(here).flat()] : []),
    ...(known?.loops ?? []).map(({ id, name, running }) => ({
      label: name,
      icon: "refresh.svg",
      mark: running ? t("running") : t("loop"),
      disabled: running,
      act: () => run({ name: "runLoop", id }),
    })),
    ...sharedItems("loops", "refresh.svg", (shared) => run({ name: "runSharedLoop", shared })),
    ...(known?.workflows ?? []).map(({ id, name, running }) => ({
      label: running ? t("Stop {name}", { name }) : name,
      icon: running ? "circle-stop.svg" : "workflow.svg",
      mark: running ? t("running") : t("workflow"),
      act: () => run({ name: running ? "stopWorkflow" : "runWorkflow", id }),
    })),
    ...(known?.workflows.length
      ? [
          {
            label: known.workflowsPaused ? t("Resume workflows") : t("Pause all workflows"),
            icon: known.workflowsPaused ? "play.svg" : "pause.svg",
            act: () => run({ name: "pauseWorkflows", paused: !known.workflowsPaused }),
          },
        ]
      : []),
    { label: t("New project…"), icon: "folder-plus.svg", act: newProject },
    { label: t("All agents"), icon: "layout-dashboard.svg", act: () => (view.value = "dashboard") },
    { label: t("Accomplishments"), icon: "circle-check.svg", act: () => (view.value = "accomplishments") },
    { label: t("Reminders"), icon: "bell.svg", act: () => (view.value = "reminders") },
    { label: t("Chat"), icon: "message-square.svg", act: () => (view.value = "chat") },
    { label: t("Workflows"), icon: "workflow.svg", act: () => (view.value = "workflows") },
    { label: t("New workflow"), icon: "workflow.svg", act: blankWorkflow },
    ...(known && known.tasks !== null
      ? [{ label: t("Tasks"), icon: "list-checks.svg", act: () => (view.value = "tasks") }]
      : []),
    ...settingsItems(),
    ...(update.value ? [{ label: t("muxel updates"), icon: "arrow-up.svg", act: showUpdate }] : []),
  ];
}

const MOST_FILES = 50;

/** Files whose name has what was typed come before those whose folder does. */
function filesLike(project: string, files: string[], typed: string): Item[] {
  const item = (path: string): Item => ({
    label: nameOf(path),
    icon: "file.svg",
    mark: folderOf(path),
    act: () => openFile({ kind: "project", id: project }, path),
  });
  const like = files.filter((path) => matches({ label: path }, typed));
  const byName = like.filter((path) => matches({ label: nameOf(path) }, typed));
  return [...new Set([...byName, ...like])].slice(0, MOST_FILES).map(item);
}

export function Palette() {
  return paletteOpen.value ? <Open /> : null;
}

function Open() {
  const [typed, setTyped] = useState("");
  const [at, setAt] = useState(0);
  const list = useRef<HTMLUListElement>(null);
  const field = useRef<HTMLInputElement>(null);
  // As it was when the palette opened: rows must not move under the pointer.
  const items = useMemo(everything, []);
  const here = project.value;
  const { told } = useLook(here ? { about: "files", project: here.id } : null);
  const files = useMemo(() => (here && typed.trim() ? filesLike(here.id, told?.files ?? [], typed) : []), [told, typed]);
  const found = [...items.filter((item) => matches(item, typed)), ...files];
  useEffect(() => {
    const before = document.activeElement;
    field.current?.focus();
    return () => before instanceof HTMLElement && before.isConnected && before.focus();
  }, []);
  useEffect(() => {
    list.current?.children[at]?.scrollIntoView({ block: "nearest" });
  }, [at]);
  const close = (): void => {
    paletteOpen.value = false;
  };
  const choose = (item: Item | undefined): void => {
    if (!item || item.disabled) return;
    close();
    item.act();
  };
  return (
    <div
      class="fixed inset-0 z-30 flex justify-center bg-background/60 p-4 pt-[max(1rem,10vh)]"
      onPointerDown={(event) => event.target === event.currentTarget && close()}
    >
      <div
        role="dialog"
        aria-label={t("Search")}
        class="flex h-fit max-h-full w-full max-w-xl flex-col overflow-hidden rounded-lg border border-border bg-secondary shadow-2xl"
      >
        <input
          ref={field}
          class="border-b border-border bg-transparent px-3 py-2.5 outline-none pointer-coarse:text-base"
          placeholder={t("Search panes, files and commands")}
          value={typed}
          onInput={({ currentTarget }) => {
            setTyped(currentTarget.value);
            setAt(0);
          }}
          onKeyDown={(event) => {
            if (event.key === "Escape") close();
            else if (event.key === "Enter") choose(found[at]);
            else if (event.key === "ArrowDown") setAt(Math.min(at + 1, found.length - 1));
            else if (event.key === "ArrowUp") setAt(Math.max(at - 1, 0));
            else return;
            event.preventDefault();
          }}
        />
        <ul ref={list} class="overflow-y-auto p-1" role="listbox">
          {found.map((item, index) => (
            <li
              key={index}
              role="option"
              aria-selected={index === at}
              class={`flex cursor-pointer items-center gap-2 rounded px-2 py-1.5 pointer-coarse:py-2.5 ${index === at ? "bg-muted" : ""} ${item.disabled ? "opacity-50" : ""}`}
              onPointerMove={() => index !== at && setAt(index)}
              onClick={() => choose(item)}
            >
              {item.icon ? <Icon name={item.icon} class="text-base" /> : <span class="w-4" />}
              <span class="min-w-0 flex-1 truncate">{item.label}</span>
              {item.mark && <span class="truncate text-xs text-muted-foreground">{item.mark}</span>}
            </li>
          ))}
          {found.length === 0 && <li class="p-3 text-muted-foreground">{t("Nothing found")}</li>}
        </ul>
      </div>
    </div>
  );
}
