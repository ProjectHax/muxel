import { signal } from "@preact/signals";
import { useEffect, useRef, useState } from "preact/hooks";
import { launchGroups, paneGroups } from "./actions";
import { ask, keep } from "./ask";
import { Dashboard } from "./dashboard";
import { Dialogs } from "./dialogs";
import { ClosingNow } from "./feed";
import { t } from "./i18n";
import { KeyBar } from "./keybar";
import { Menu, openMenu } from "./menu";
import { Palette, paletteOpen } from "./palette";
import { PaneBody, Panes, useSeen, useStarted } from "./panes";
import { colorOf, Icon, IconButton, Notice } from "./parts";
import type { Project, SessionState, WorkspaceEntry } from "./proto";
import { drawer, narrow } from "./screen";
import { connect, connection, disconnect, problem, report } from "./session";
import { listenForShortcuts } from "./shortcuts";
import { Sidebar } from "./sidebar";
import { SignIn } from "./sign-in";
import {
  dashboard,
  findPane,
  focused,
  groups,
  project,
  projects,
  selectPane,
  statuses,
  workspace,
} from "./store";

/** What the page is doing before there is a workspace to show. */
type Entry =
  | { at: "asking" }
  | { at: "signIn" }
  | { at: "choosing"; workspaces: WorkspaceEntry[] }
  | { at: "in" }
  | { at: "unreachable" };

const entry = signal<Entry>({ at: "asking" });
const signedIn = signal(false);

async function enter(): Promise<void> {
  try {
    const session = (await (await ask("/api/session")).json()) as SessionState;
    signedIn.value = session.signedIn;
    if (session.signIn) {
      disconnect();
      entry.value = { at: "signIn" };
      return;
    }
    const workspaces = (await (await ask("/api/workspaces")).json()) as WorkspaceEntry[];
    const open = workspaces.filter((one) => one.open);
    const wanted = location.hash.slice(1);
    const go = open.find(({ id }) => id === wanted) ?? (open.length === 1 ? open[0] : undefined);
    if (go) openWorkspace(go.id);
    else entry.value = { at: "choosing", workspaces };
  } catch {
    entry.value = { at: "unreachable" };
    setTimeout(() => void enter(), 3000);
  }
}

function openWorkspace(id: string): void {
  history.replaceState(null, "", `#${id}`);
  connect(id);
  entry.value = { at: "in" };
}

async function chooseAnother(): Promise<void> {
  history.replaceState(null, "", location.pathname);
  disconnect();
  const answer = await ask("/api/workspaces");
  const workspaces = answer.ok ? ((await answer.json()) as WorkspaceEntry[]) : [];
  entry.value = { at: "choosing", workspaces };
}

async function signOut(): Promise<void> {
  await ask("/api/sign-out", { method: "POST" });
  keep(null);
  await enter();
}

export function App() {
  useEffect(() => void enter(), []);
  const link = connection.value?.link.value;
  useEffect(() => {
    if (link === "signedOut") void enter();
  }, [link]);
  const current = entry.value;
  switch (current.at) {
    case "asking":
      return null;
    case "unreachable":
      return <Notice title={t("muxel can't be reached")}>{t("Trying again…")}</Notice>;
    case "signIn":
      return <SignIn done={() => void enter()} />;
    case "choosing":
      return <Choose workspaces={current.workspaces} />;
    case "in":
      return <Shell />;
  }
}

function Choose({ workspaces }: { workspaces: WorkspaceEntry[] }) {
  const [opening, setOpening] = useState<string | null>(null);
  const choose = async ({ id, open }: WorkspaceEntry): Promise<void> => {
    if (open) return openWorkspace(id);
    setOpening(id);
    try {
      if (await openThere(id)) return openWorkspace(id);
      report(t("muxel couldn't open that workspace"));
    } catch (error) {
      report(error);
    }
    setOpening(null);
  };
  return (
    <main class="grid h-full place-items-center overflow-y-auto p-6">
      <div class="w-full max-w-sm space-y-3">
        <h1 class="text-center text-lg font-semibold">{t("Choose a workspace")}</h1>
        {workspaces.map((one) => (
          <button
            key={one.id}
            type="button"
            disabled={opening !== null}
            class="flex w-full items-center justify-between gap-2 rounded border border-border bg-secondary px-3 py-2.5 text-left enabled:hover:bg-muted disabled:opacity-60"
            onClick={() => void choose(one)}
          >
            <span class="truncate">{one.name}</span>
            {!one.open && (
              <span class="flex-none text-xs text-muted-foreground">
                {opening === one.id ? t("Opening…") : t("Opens a muxel window")}
              </span>
            )}
          </button>
        ))}
        {problem.value && <p role="alert">{problem.value}</p>}
      </div>
    </main>
  );
}

/** Have muxel open a workspace in a new window, and wait for that. */
async function openThere(id: string): Promise<boolean> {
  const asked = await ask(`/api/workspaces/${id}/open`, { method: "POST" });
  if (!asked.ok) return false;
  for (let tries = 0; tries < 40; tries++) {
    await new Promise((done) => setTimeout(done, 500));
    const answer = await ask("/api/workspaces");
    const now = answer.ok ? ((await answer.json()) as WorkspaceEntry[]) : [];
    if (now.some((one) => one.id === id && one.open)) return true;
  }
  return false;
}

function Shell() {
  const link = connection.value?.link.value;
  useStarted(project.value);
  useSeen();
  useEffect(listenForShortcuts, []);
  return (
    <div class="flex h-dvh flex-col pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]">
      <TitleBar />
      {link !== "open" && (
        <p class="flex-none bg-warning px-3 py-1 text-center text-xs text-primary-foreground" role="status">
          {link === "notOpen"
            ? t("This workspace isn't open in muxel any more")
            : t("Connecting to muxel…")}
        </p>
      )}
      <div class="flex min-h-0 flex-1">{narrow.value ? <Phone /> : <Desk />}</div>
      <ClosingNow />
      <Palette />
      <Menu />
      <Dialogs />
      {problem.value && (
        <p
          class="fixed inset-x-4 bottom-16 z-20 mx-auto w-fit max-w-full rounded border border-danger bg-secondary px-3 py-2"
          role="alert"
        >
          {problem.value}
        </p>
      )}
    </div>
  );
}

function TitleBar() {
  const shown = project.value;
  const pane = shown && findPane(shown, focused.value);
  return (
    <header class="flex h-10 flex-none items-center gap-2 border-b border-border bg-title-bar px-2">
      <IconButton
        icon="menu.svg"
        label={t("Projects")}
        class={narrow.value ? "size-9" : ""}
        onClick={() => (drawer.value = !drawer.value)}
      />
      <span class="truncate font-medium">{shown?.name ?? workspace.value?.name ?? "muxel"}</span>
      <span class="min-w-0 flex-1 truncate text-xs text-muted-foreground">
        {narrow.value ? pane?.title : workspace.value && `${workspace.value.name} · ${workspace.value.host}`}
      </span>
      {shown && (
        <IconButton
          icon="plus.svg"
          label={t("New agent")}
          onClick={(event) => openMenu(event, launchGroups(shown, focused.value), shown.name)}
        />
      )}
      {narrow.value && shown && pane && (
        <IconButton
          icon="ellipsis-vertical.svg"
          label={t("Pane menu")}
          onClick={(event) => openMenu(event, paneGroups(pane, shown), pane.title)}
        />
      )}
      <IconButton icon="search.svg" label={t("Search")} onClick={() => (paletteOpen.value = true)} />
      <IconButton
        icon="layout-dashboard.svg"
        label={t("All agents")}
        class={dashboard.value ? "bg-muted" : ""}
        onClick={() => (dashboard.value = !dashboard.value)}
      />
      <IconButton icon="folder-open.svg" label={t("Workspaces")} onClick={() => void chooseAnother()} />
      {signedIn.value && (
        <button
          type="button"
          class="rounded px-2 py-1 text-xs text-muted-foreground hover:bg-muted"
          onClick={() => void signOut()}
        >
          {t("Sign out")}
        </button>
      )}
    </header>
  );
}

function Desk() {
  const shown = project.value;
  return (
    <>
      {!drawer.value && (
        <div class="w-64 flex-none border-r border-border">
          <Sidebar chosen={() => {}} />
        </div>
      )}
      <main class="min-w-0 flex-1 p-1">
        {dashboard.value ? (
          <Dashboard chosen={() => (dashboard.value = false)} />
        ) : shown ? (
          <Panes key={shown.id} inProject={shown} />
        ) : (
          <Empty />
        )}
      </main>
    </>
  );
}

/** One pane at a time, with the sidebar in a drawer. */
function Phone() {
  const shown = project.value;
  const pane = shown && findPane(shown, focused.value);
  return (
    <>
      <main class="flex min-w-0 flex-1 flex-col">
        <div class="min-h-0 flex-1">
          {dashboard.value ? (
            <Dashboard chosen={() => (dashboard.value = false)} />
          ) : pane ? (
            <PaneBody key={pane.id} pane={pane} active />
          ) : shown ? (
            <Panes inProject={shown} />
          ) : (
            <Empty />
          )}
        </div>
        {pane?.kind === "terminal" && pane.run !== null && <KeyBar pane={pane.id} />}
        {shown && !dashboard.value && <PaneStrip inProject={shown} />}
      </main>
      {drawer.value && (
        <div class="fixed inset-0 z-10 flex pt-10">
          <div class="w-72 max-w-[85%] border-r border-border shadow-xl">
            <Sidebar chosen={() => (drawer.value = false)} />
          </div>
          <button
            type="button"
            class="flex-1 bg-background/60"
            aria-label={t("Close")}
            onClick={() => (drawer.value = false)}
          />
        </div>
      )}
    </>
  );
}

/** Every pane of the project by name, in the order of the layout. */
function PaneStrip({ inProject }: { inProject: Project }) {
  const strip = useRef<HTMLDivElement>(null);
  const all = groups(inProject.layout).flatMap(({ panes }) => panes);
  useEffect(() => {
    const chosen = strip.current?.querySelector("[aria-selected=true]");
    chosen?.scrollIntoView({ block: "nearest", inline: "center" });
  }, [focused.value]);
  if (all.length < 2) return null;
  return (
    <div
      ref={strip}
      role="tablist"
      class="flex flex-none overflow-x-auto border-t border-border bg-title-bar [scrollbar-width:none]"
    >
      {all.map((id) => {
        const pane = findPane(inProject, id);
        const chosen = id === focused.value;
        return (
          pane && (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={chosen}
              class={`flex h-10 max-w-40 flex-none items-center gap-1.5 border-t-2 px-3 text-xs ${chosen ? "border-primary bg-tab-active" : "border-transparent text-muted-foreground"}`}
              onClick={() => selectPane(inProject, id)}
            >
              <Icon name={pane.icon} class={colorOf(statuses.value[id])} />
              <span class="truncate" style={pane.worktree ? { color: pane.worktree.color } : undefined}>
                {pane.title}
              </span>
            </button>
          )
        );
      })}
    </div>
  );
}

function Empty() {
  if (projects.value === null) return null;
  return <Notice title={t("No projects yet")}>{t("Add one in muxel on the desktop.")}</Notice>;
}
