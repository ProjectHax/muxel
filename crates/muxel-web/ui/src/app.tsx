import { type Signal, signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { launchGroups, paneGroups } from "./actions";
import { heard, listenForNotes, ringForReminders, sayWhatIsSeen } from "./alerts";
import { ask, keep } from "./ask";
import { ChangesPanel } from "./changes";
import { ChatView } from "./chat";
import { Composer } from "./composer";
import { Choose, readWorkspaces } from "./choose";
import { Dashboard } from "./dashboard";
import { confirm, Dialogs } from "./dialogs";
import { drafts } from "./drafts";
import { Corner } from "./feed";
import { FilesPanel } from "./files";
import { Hotbar, type ViewRow, viewRows } from "./hotbar";
import { t } from "./i18n";
import { KeyBar } from "./keybar";
import { AccomplishmentsView, MemoryView, RemindersView, showRinging } from "./logs";
import { DialogButton, Menu, openMenu } from "./menu";
import { newProject } from "./new-project";
import { unsaved } from "./open";
import { Palette, paletteOpen } from "./palette";
import { PaneBody, Panes, useSeen, useStarted } from "./panes";
import { colorOf, Icon, IconButton, Notice } from "./parts";
import { openPage, PreviewPanel, previewing } from "./preview";
import type { Pane, Project, SessionState, WorkspaceEntry } from "./proto";
import { changesOpen, drawer, filesOpen, keepAboveKeyboard, keyboardUp, narrow } from "./screen";
import { Settings } from "./settings";
import { Side } from "./side";
import { connect, connection, disconnect, listenForNews, problem, report } from "./session";
import { listenForShortcuts } from "./shortcuts";
import { Sidebar } from "./sidebar";
import { SignIn } from "./sign-in";
import { allowSound } from "./sound";
import {
  alarm,
  findPane,
  focused,
  goBeside,
  groups,
  project,
  projects,
  selectPane,
  statuses,
  toggleView,
  type View,
  view,
  workspace,
} from "./store";
import { TasksView } from "./tasks";
import { followSwipe } from "./touch";
import { UpdateButton } from "./updates";
import { MicButton } from "./voice-buttons";
import { WorkflowsView } from "./workflows";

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
    const workspaces = await readWorkspaces();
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
  entry.value = { at: "choosing", workspaces: await readWorkspaces().catch(() => []) };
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
      return <Choose workspaces={current.workspaces} open={openWorkspace} />;
    case "in":
      return <Shell />;
  }
}

/** Whether something was typed here that isn't saved. */
function somethingTyped(): boolean {
  const open = projects.value?.flatMap(({ panes }) => panes) ?? [];
  return Object.keys(drafts.value).length > 0 || open.some(({ id }) => unsaved.value.has(id));
}

const switchWorkspace = (): void => leave(t("Switch workspace"), chooseAnother);
const leaveMuxel = (): void => leave(t("Sign out"), signOut);

/** Leave the workspace, once the user agrees if that loses something. */
function leave(go: string, done: () => Promise<void>): void {
  if (!somethingTyped()) return void done();
  confirm({
    title: go,
    text: t("What you typed here and didn't save is lost."),
    go,
    done: () => void done(),
  });
}

/** The muxel that this page was loaded for, until another version takes its place. */
let loadedFor: string | null = null;

/** After an update of muxel, the page is another one too. */
function useCurrent(): void {
  const version = workspace.value?.version;
  useEffect(() => {
    if (!version) return;
    loadedFor ??= version;
    if (version === loadedFor) return;
    if (somethingTyped()) return report(t("muxel was updated. Save what you typed, then reload the page."));
    location.reload();
  }, [version]);
}

function Shell() {
  const link = connection.value?.link.value;
  useCurrent();
  useEffect(() => {
    listenForNews(heard);
    const stop = [allowSound(), sayWhatIsSeen(), ringForReminders(), listenForNotes()];
    return () => stop.forEach((one) => one());
  }, []);
  useStarted(project.value);
  useSeen();
  useEffect(listenForShortcuts, []);
  useEffect(keepAboveKeyboard, []);
  useEffect(() => {
    // Browsers ask in words of their own.
    const ask = (event: BeforeUnloadEvent): void => {
      if (somethingTyped()) event.preventDefault();
    };
    addEventListener("beforeunload", ask);
    return () => removeEventListener("beforeunload", ask);
  }, []);
  return (
    <div class="relative top-[var(--free-top,0px)] flex h-[var(--free,100dvh)] flex-col pt-[env(safe-area-inset-top)] pb-[var(--free-edge,env(safe-area-inset-bottom))]">
      {/* While somebody types, a phone needs the room for what they answer. */}
      {!(narrow.value && keyboardUp.value && view.value === "panes") && <TitleBar />}
      {link !== "open" && (
        <p class="flex-none bg-warning px-3 py-1 text-center text-xs text-primary-foreground" role="status">
          {link === "notOpen"
            ? t("This workspace isn't open in muxel any more")
            : t("Connecting to muxel…")}
        </p>
      )}
      <div class="flex min-h-0 flex-1">{narrow.value ? <Phone /> : <Desk />}</div>
      {!narrow.value && <Hotbar />}
      <Corner />
      <Palette />
      <Menu />
      <Dialogs />
      {problem.value && (
        <p
          class="pointer-events-none fixed inset-x-4 bottom-[calc(4rem+var(--free-below,0px))] z-20 mx-auto w-fit max-w-full rounded border border-danger bg-secondary px-3 py-2"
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
  const touched = narrow.value ? "size-11 text-xl" : "";
  return (
    <header class={`flex flex-none items-center border-b border-border bg-title-bar ${narrow.value ? "h-12 gap-1 px-1 text-base" : "h-10 gap-2 px-2"}`}>
      <IconButton
        icon="menu.svg"
        label={t("Projects")}
        class={touched}
        onClick={() => (drawer.value = !drawer.value)}
      />
      <span class="truncate font-medium">{shown?.name ?? workspace.value?.name ?? "muxel"}</span>
      <span class="min-w-0 flex-1 truncate text-xs text-muted-foreground">
        {narrow.value ? (openView()?.label ?? pane?.title) : workspace.value && `${workspace.value.name} · ${workspace.value.host}`}
      </span>
      {shown && (
        <IconButton
          icon="plus.svg"
          label={t("New agent")}
          class={touched}
          onClick={(event) => openMenu(event, launchGroups(shown, focused.value), shown.name)}
        />
      )}
      {narrow.value && view.value === "panes" && shown && pane && (
        <IconButton
          icon="ellipsis-vertical.svg"
          label={t("Pane menu")}
          class={touched}
          onClick={(event) => openMenu(event, paneGroups(pane, shown), pane.title)}
        />
      )}
      {alarm.value.ringing.length > 0 && (
        <button
          type="button"
          class="flex flex-none items-center gap-1 rounded bg-warning px-1.5 py-1 text-xs text-primary-foreground"
          title={t("Reminders due")}
          aria-label={t("Reminders due")}
          onClick={showRinging}
        >
          <Icon name="bell.svg" class="text-sm" />
          {alarm.value.ringing.length}
        </button>
      )}
      <UpdateButton />
      {!narrow.value && shown && <MicButton to={pane?.kind === "terminal" ? { pane: pane.id } : null} />}
      <IconButton icon="search.svg" label={t("Search")} class={touched} onClick={() => (paletteOpen.value = true)} />
      {!narrow.value && (
        <>
          {shown && (
            <>
              <Toggle icon="files.svg" label={t("Files")} what={filesOpen} />
              <Toggle icon="diff.svg" label={t("Changes")} what={changesOpen} />
            </>
          )}
          <IconButton
            icon="globe.svg"
            label={t("Web page")}
            class={previewing.value !== null ? "bg-muted" : ""}
            onClick={() => (previewing.value === null ? openPage("") : (previewing.value = null))}
          />
          <ViewButton icon="settings.svg" label={t("Settings")} to="settings" />
          <IconButton icon="folder-open.svg" label={t("Workspaces")} onClick={switchWorkspace} />
          {signedIn.value && (
            <button
              type="button"
              class="rounded px-2 py-1 text-xs text-muted-foreground hover:bg-muted"
              onClick={leaveMuxel}
            >
              {t("Sign out")}
            </button>
          )}
        </>
      )}
    </header>
  );
}

function Toggle({ icon, label, what }: { icon: string; label: string; what: Signal<boolean> }) {
  return (
    <IconButton icon={icon} label={label} class={what.value ? "bg-muted" : ""} onClick={() => (what.value = !what.value)} />
  );
}

function ViewButton({ icon, label, to }: { icon: string; label: string; to: View }) {
  return (
    <IconButton icon={icon} label={label} class={view.value === to ? "bg-muted" : ""} onClick={() => toggleView(to)} />
  );
}

/** What a phone's title bar has no room for. */
function drawerItems(): { rows: ViewRow[]; settings: ViewRow } {
  const rows: ViewRow[] = [
    ...viewRows(),
    {
      label: t("Web page…"),
      icon: "globe.svg",
      act: () => {
        view.value = "panes";
        openPage("");
      },
    },
    { label: t("Workspaces"), icon: "folder-open.svg", act: switchWorkspace },
    ...(signedIn.value ? [{ label: t("Sign out"), icon: "circle-user.svg", act: leaveMuxel }] : []),
  ];
  const open = view.value === "settings";
  return { rows, settings: { label: t("Settings"), icon: "settings.svg", open, act: () => toggleView("settings") } };
}

/** The one that is in the place of the panes. */
function openView(): ViewRow | undefined {
  const { rows, settings } = drawerItems();
  return [...rows, settings].find(({ open }) => open);
}

function Desk() {
  const shown = project.value;
  return (
    <>
      {!drawer.value && (
        <Side name="projects" at="left" usual={256}>
          <Sidebar chosen={() => {}} />
        </Side>
      )}
      {shown && filesOpen.value && view.value !== "files" && (
        <Side name="files" at="left" usual={256}>
          <FilesPanel key={shown.id} inProject={shown} chosen={() => {}} close={() => (filesOpen.value = false)} />
        </Side>
      )}
      <main class="min-w-0 flex-1 p-1">
        <Middle>{shown ? <Panes key={shown.id} inProject={shown} /> : <Empty />}</Middle>
      </main>
      {shown && changesOpen.value && view.value !== "changes" && (
        <Side name="changes" at="right" usual={300}>
          <ChangesPanel inProject={shown} close={() => (changesOpen.value = false)} />
        </Side>
      )}
      {previewing.value !== null && (
        <Side name="preview" at="right" usual={480}>
          <PreviewPanel />
        </Side>
      )}
    </>
  );
}

/** The panes, or the view that is in their place. */
function Middle({ children }: { children: ComponentChildren }) {
  const shown = project.value;
  const leave = (): void => void (view.value = "panes");
  switch (view.value) {
    case "panes":
      return <>{children}</>;
    case "dashboard":
      return <Dashboard chosen={leave} />;
    case "changes":
      return shown && <ChangesPanel inProject={shown} close={leave} />;
    case "files":
      return shown && <FilesPanel key={shown.id} inProject={shown} chosen={leave} close={leave} />;
    case "memory":
      return <MemoryView />;
    case "accomplishments":
      return <AccomplishmentsView />;
    case "reminders":
      return <RemindersView />;
    case "chat":
      return <ChatView />;
    case "workflows":
      return <WorkflowsView />;
    case "tasks":
      return <TasksView />;
    case "settings":
      return <Settings />;
  }
}

/** One pane at a time, with the sidebar in a drawer. The tabs are there in every view, as the way
    back to the panes. */
function Phone() {
  const shown = project.value;
  const pane = shown && findPane(shown, focused.value);
  return (
    <>
      <main class="flex min-w-0 flex-1 flex-col">
        {previewing.value !== null && (
          <div class="min-h-0 flex-1">
            <PreviewPanel />
          </div>
        )}
        <div class={previewing.value !== null ? "hidden" : "min-h-0 flex-1"}>
          <Middle>
            {pane ? (
              <Swiped key={pane.id} pane={pane}>
                <PaneBody pane={pane} active inProject={shown} />
              </Swiped>
            ) : shown ? (
              <Panes inProject={shown} />
            ) : (
              <Empty />
            )}
          </Middle>
        </div>
        {previewing.value === null &&
          view.value === "panes" &&
          pane?.kind === "terminal" &&
          pane.run !== null && (
            <>
              <KeyBar pane={pane.id} />
              <Composer key={pane.id} pane={pane} />
            </>
          )}
        {shown && !keyboardUp.value && <PaneStrip inProject={shown} />}
      </main>
      {drawer.value && (
        // The title bar above it stays in use: its button closes the menu again.
        <div class="over-page pointer-events-none z-10 flex pt-[calc(3rem+env(safe-area-inset-top))]">
          <div class="pointer-events-auto w-80 max-w-[90%] border-r border-border shadow-xl">
            <Sidebar chosen={() => (drawer.value = false)} views={drawerItems()} />
          </div>
          <button
            type="button"
            class="pointer-events-auto flex-1 bg-background/60"
            aria-label={t("Close")}
            onClick={() => (drawer.value = false)}
          />
        </div>
      )}
    </>
  );
}

/** A pane that a swipe leaves for the one beside it. Terminals follow the fingers on their own. */
function Swiped({ pane: { id, kind }, children }: { pane: Pane; children: ComponentChildren }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (kind !== "terminal" && box.current) return followSwipe(box.current, (by) => goBeside(id, by));
  }, [id, kind]);
  return (
    <div ref={box} class={`size-full ${kind === "terminal" ? "" : "swiped"}`}>
      {children}
    </div>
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
  const inView = view.value !== "panes";
  if (all.length < (inView ? 1 : 2)) return null;
  return (
    <div
      ref={strip}
      role="tablist"
      class="flex flex-none overflow-x-auto border-t border-border bg-title-bar [scrollbar-width:none]"
    >
      {all.map((id) => {
        const pane = findPane(inProject, id);
        const chosen = id === focused.value && !inView;
        return (
          pane && (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={chosen}
              class={`flex h-11 max-w-44 flex-none items-center gap-1.5 border-t-2 px-3.5 text-[13px] ${chosen ? "border-primary bg-tab-active" : "border-transparent text-muted-foreground"}`}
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
  return (
    <Notice title={t("No projects yet")}>
      <DialogButton kind="primary" onClick={newProject}>
        {t("New project…")}
      </DialogButton>
    </Notice>
  );
}
