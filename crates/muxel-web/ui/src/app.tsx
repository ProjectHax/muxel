import { signal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { ask, keep } from "./ask";
import { t } from "./i18n";
import { KeyBar } from "./keybar";
import { PaneBody, Panes, useStarted } from "./panes";
import { IconButton, Notice } from "./parts";
import type { SessionState, WorkspaceEntry } from "./proto";
import { connect, connection, disconnect, problem } from "./session";
import { Sidebar } from "./sidebar";
import { SignIn } from "./sign-in";
import { findPane, focused, groups, project, projects, selectPane, workspace } from "./store";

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
  return (
    <main class="grid h-full place-items-center p-6">
      <div class="w-full max-w-sm space-y-3">
        <h1 class="text-center text-lg font-semibold">{t("Choose a workspace")}</h1>
        {workspaces.map(({ id, name, open }) => (
          <button
            key={id}
            type="button"
            disabled={!open}
            class="flex w-full items-center justify-between rounded border border-border bg-secondary px-3 py-2.5 text-left enabled:hover:bg-muted disabled:opacity-60"
            onClick={() => openWorkspace(id)}
          >
            <span class="truncate">{name}</span>
            {!open && <span class="text-xs text-muted-foreground">{t("not open in muxel")}</span>}
          </button>
        ))}
      </div>
    </main>
  );
}

const drawer = signal(false);
const narrow = signal(false);
const isNarrow = matchMedia("(max-width: 767px), (pointer: coarse) and (max-height: 500px)");
narrow.value = isNarrow.matches;
isNarrow.addEventListener("change", ({ matches }) => (narrow.value = matches));

function Shell() {
  const link = connection.value?.link.value;
  useStarted(project.value);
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
      {narrow.value && (
        <IconButton
          icon="menu.svg"
          label={t("Projects")}
          class="size-9"
          onClick={() => (drawer.value = !drawer.value)}
        />
      )}
      <span class="truncate font-medium">{shown?.name ?? workspace.value?.name ?? "muxel"}</span>
      <span class="min-w-0 flex-1 truncate text-xs text-muted-foreground">
        {narrow.value ? pane?.title : workspace.value && `${workspace.value.name} · ${workspace.value.host}`}
      </span>
      <IconButton icon="layout-dashboard.svg" label={t("Workspaces")} onClick={() => void chooseAnother()} />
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
      <div class="w-64 flex-none border-r border-border">
        <Sidebar chosen={() => {}} />
      </div>
      <main class="min-w-0 flex-1 p-1">
        {shown ? <Panes key={shown.id} inProject={shown} /> : <Empty />}
      </main>
    </>
  );
}

/** One pane at a time, with the sidebar in a drawer. */
function Phone() {
  const shown = project.value;
  const pane = shown && findPane(shown, focused.value);
  const all = shown ? groups(shown.layout).flatMap(({ panes }) => panes) : [];
  const step = (by: number): void => {
    const next = all[(all.indexOf(pane?.id ?? "") + by + all.length) % all.length];
    if (shown && next) selectPane(shown, next);
  };
  return (
    <>
      <main class="flex min-w-0 flex-1 flex-col">
        <div class="min-h-0 flex-1">
          {pane ? <PaneBody key={pane.id} pane={pane} active /> : <Empty />}
        </div>
        {pane?.kind === "terminal" && pane.run !== null && <KeyBar pane={pane.id} />}
        {all.length > 1 && (
          <div class="flex flex-none justify-between border-t border-border bg-title-bar px-1">
            <IconButton
              icon="chevron-left.svg"
              label={t("Previous pane")}
              class="size-10"
              onClick={() => step(-1)}
            />
            <IconButton
              icon="chevron-right.svg"
              label={t("Next pane")}
              class="size-10"
              onClick={() => step(1)}
            />
          </div>
        )}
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

function Empty() {
  if (projects.value === null) return null;
  return <Notice title={t("No projects yet")}>{t("Add one in muxel on the desktop.")}</Notice>;
}
