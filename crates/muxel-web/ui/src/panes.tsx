import { signal } from "@preact/signals";
import { type ComponentChildren, Fragment } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { closePanes, launchGroups, paneGroups, presetItems, toggleAuto, worktreeGroups } from "./actions";
import { DiffPane } from "./diff-view";
import { dragDivider, dragPane, drop, smallest } from "./drag";
import { t } from "./i18n";
import { later } from "./later";
import { openMenu } from "./menu";
import { unsaved } from "./open";
import { BrowserPane } from "./preview";
import { colorOf, Icon, IconButton, Notice } from "./parts";
import type { Layout, Pane, Project } from "./proto";
import { QuestionCard } from "./question";
import { keyboardUp, narrow, pageSeen } from "./screen";
import { connection, run } from "./session";
import {
  findPane,
  focused,
  frontOf,
  groups,
  maximized,
  openedHere,
  selectPane,
  statuses,
  type Tabs,
} from "./store";
import { PaneTerminal } from "./terminal";

/** Showing a project starts what isn't running yet, as on the desktop. */
export function useStarted(inProject: Project | null): void {
  const link = connection.value?.link.value;
  const id = inProject?.id;
  const idle = inProject?.panes.some(({ kind, run }) => kind === "terminal" && run === null);
  useEffect(() => {
    if (id && idle && link === "open") run({ name: "openProject", project: id });
    // Once for each project: a pane that was stopped later stays stopped.
  }, [id, link]);
}

/** The pane in front here has been looked at, so it's no news that it finished. */
export function useSeen(): void {
  const pane = focused.value;
  const status = pane ? statuses.value[pane] : undefined;
  const online = connection.value?.link.value === "open";
  const news = online && status?.status === "done" && !status.seen;
  useEffect(() => {
    if (!pane || !news) return;
    const seen = (): void => {
      if (document.visibilityState === "visible") run({ name: "seen", pane });
    };
    seen();
    document.addEventListener("visibilitychange", seen);
    return () => document.removeEventListener("visibilitychange", seen);
  }, [pane, news]);
}

export function Panes({ inProject }: { inProject: Project }) {
  if (inProject.unreachable !== null) {
    return (
      <Notice title={t("Couldn't connect to “{name}”", { name: inProject.remote ?? "" })}>
        <p class="max-w-xl text-muted-foreground">{inProject.unreachable}</p>
        <button
          type="button"
          class="mt-2 rounded bg-primary px-3 py-1.5 text-primary-foreground hover:opacity-90"
          onClick={() => run({ name: "reconnect", project: inProject.id })}
        >
          {t("Reconnect")}
        </button>
      </Notice>
    );
  }
  if (!inProject.layout) {
    return (
      <Notice title={t("No panes are open in this project")}>
        <button
          type="button"
          class="mt-2 rounded bg-primary px-3 py-1.5 text-primary-foreground hover:opacity-90"
          onClick={(event) => openMenu(event, launchGroups(inProject, null))}
        >
          {t("New agent")}
        </button>
      </Notice>
    );
  }
  const alone = groups(inProject.layout).find(({ id }) => id === maximized.value);
  return <Whole layout={alone ?? inProject.layout} inProject={inProject} />;
}

/** The layout, which is scrolled where the window is too small for it. */
function Whole({ layout, inProject }: { layout: Layout; inProject: Project }) {
  const box = useRef<HTMLDivElement>(null);
  const pane = focused.value;
  useEffect(() => {
    const group = pane && box.current?.querySelector(`[data-pane="${pane}"]`);
    if (group) group.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [pane, layout]);
  return (
    <div ref={box} class="size-full overflow-auto">
      <div
        class="size-full"
        style={{ minWidth: `${smallest(layout, "width")}px`, minHeight: `${smallest(layout, "height")}px` }}
      >
        <Node node={layout} inProject={inProject} />
      </div>
    </div>
  );
}

function Node({ node, inProject }: { node: Layout; inProject: Project }) {
  if (node.kind === "tabs") return <Group tabs={node} inProject={inProject} />;
  return <Split node={node} inProject={inProject} />;
}

type SplitNode = Extract<Layout, { kind: "split" }>;

function Split({ node, inProject }: { node: SplitNode; inProject: Project }) {
  const box = useRef<HTMLDivElement>(null);
  /** While a divider is dragged, and until muxel has the new sizes. */
  const [own, setOwn] = useState<number[] | null>(null);
  useEffect(() => setOwn(null), [node.sizes.join()]);
  const { parts, stacked } = node;
  const sizes = own ?? parts.map((_, index) => node.sizes[index] ?? 1);
  const resize = (to: number[]): void => run({ name: "resize", project: inProject.id, split: node.key, sizes: to });
  const grab = (event: PointerEvent, index: number): void => {
    const pixels = [...(box.current?.querySelectorAll<HTMLElement>(":scope > [data-part]") ?? [])].map(
      (part) => (stacked ? part.offsetHeight : part.offsetWidth),
    );
    const least = parts.map((part) => smallest(part, stacked ? "height" : "width"));
    dragDivider(event, pixels, least, index, stacked, setOwn, resize);
  };
  return (
    <div ref={box} class={`flex size-full ${stacked ? "flex-col" : ""}`}>
      {parts.map((part, index) => (
        <Fragment key={part.kind === "tabs" ? part.id : part.key}>
          {index > 0 && (
            <div
              role="separator"
              aria-orientation={stacked ? "horizontal" : "vertical"}
              class={`flex-none touch-none rounded hover:bg-primary/60 ${stacked ? "h-1 cursor-row-resize" : "w-1 cursor-col-resize"}`}
              onPointerDown={(event) => grab(event, index - 1)}
              onDblClick={() => resize(parts.map(() => 1))}
            />
          )}
          <div
            data-part
            style={{
              flex: `${sizes[index]} 1 0`,
              minWidth: stacked ? "0" : `${smallest(part, "width")}px`,
              minHeight: stacked ? `${smallest(part, "height")}px` : "0",
            }}
          >
            <Node node={part} inProject={inProject} />
          </div>
        </Fragment>
      ))}
    </div>
  );
}

function Group({ tabs, inProject }: { tabs: Tabs; inProject: Project }) {
  const shown = findPane(inProject, frontOf(tabs));
  const active = shown !== null && focused.value === shown.id;
  const worktree = shown?.worktree;
  const spot = drop.value?.group === tabs.id ? drop.value.spot : null;
  const anchor = shown?.id ?? tabs.panes[0] ?? "";
  return (
    <section
      data-group={tabs.id}
      data-pane={anchor}
      class={`relative flex size-full flex-col overflow-hidden rounded-md border ${active ? "border-primary" : "border-border"}`}
      style={worktree && !active ? { borderColor: worktree.color } : undefined}
      onPointerDownCapture={() => shown && !active && selectPane(inProject, shown.id)}
    >
      <div class={`flex h-7 flex-none items-stretch text-xs pointer-coarse:h-9 ${active ? "bg-title-bar" : "bg-secondary"}`}>
        <div class="flex min-w-0 overflow-x-auto [scrollbar-width:none]" role="tablist">
          {tabs.panes.map((id, index) => {
            const pane = findPane(inProject, id);
            const before = spot?.kind === "tab" && spot.before === index;
            return pane && <Tab key={id} pane={pane} inFront={pane === shown} inProject={inProject} before={before} />;
          })}
          {spot?.kind === "tab" && spot.before >= tabs.panes.length && <span class="w-0.5 flex-none bg-primary" />}
        </div>
        {/* What is left of the bar moves the whole group. */}
        <span
          class="min-w-4 flex-1 cursor-grab"
          onPointerDown={(event) => dragPane(event, { pane: anchor, whole: true })}
        />
        {worktree && (
          <button
            type="button"
            class="flex max-w-40 min-w-0 items-center px-2"
            style={{ color: worktree.color }}
            onClick={(event) => openMenu(event, worktreeGroups(worktree, inProject), worktree.name)}
          >
            <span class="truncate">{worktree.name}</span>
          </button>
        )}
        {shown?.run && <Auto pane={shown} inProject={inProject} />}
        <IconButton
          icon="plus.svg"
          label={t("New tab")}
          onClick={(event) => openMenu(event, [presetItems(inProject, anchor, "tab")])}
        />
        {inProject.layout?.kind === "split" && (
          <IconButton
            icon={maximized.value === tabs.id ? "minimize.svg" : "maximize.svg"}
            label={maximized.value === tabs.id ? t("Show all panes") : t("Maximize")}
            onClick={() => (maximized.value = maximized.value === tabs.id ? null : tabs.id)}
          />
        )}
        {shown && (
          <IconButton
            icon="ellipsis-vertical.svg"
            label={t("Pane menu")}
            onClick={(event) => openMenu(event, paneGroups(shown, inProject), shown.title)}
          />
        )}
      </div>
      <div class="min-h-0 flex-1">
        {shown && <PaneBody key={shown.id} pane={shown} active={active} inProject={inProject} />}
      </div>
      {spot && spot.kind !== "tab" && (
        <div class={`pointer-events-none absolute z-10 rounded bg-primary/30 ${covers[spot.kind]}`} />
      )}
    </section>
  );
}

/** Whether the agent is kept going when it stops with work left. */
function Auto({ pane, inProject }: { pane: Pane; inProject: Project }) {
  const auto = statuses.value[pane.id]?.auto;
  if (!auto) return null;
  const what = auto.on
    ? t("Auto-continue is on: types “{message}” when the agent stops with tasks left", { message: auto.message })
    : t("Auto-continue: type “{message}” whenever the agent stops with tasks left", { message: auto.message });
  return (
    <button
      type="button"
      title={what}
      aria-label={t("Auto-continue")}
      aria-pressed={auto.on}
      class={`flex-none px-1.5 ${auto.on ? "bg-primary/20 text-foreground" : "text-muted-foreground hover:text-foreground"}`}
      onClick={() => toggleAuto(pane.id, !auto.on)}
      onContextMenu={(event) => openMenu(event, paneGroups(pane, inProject), pane.title)}
    >
      {t("Auto")}
      {auto.on && auto.own && "*"}
    </button>
  );
}

/** The part of a pane that something dropped there would take. */
const covers = {
  middle: "inset-0 top-7 pointer-coarse:top-9",
  left: "inset-y-0 left-0 w-1/2 top-7 pointer-coarse:top-9",
  right: "inset-y-0 right-0 w-1/2 top-7 pointer-coarse:top-9",
  above: "inset-x-0 top-7 h-1/2 pointer-coarse:top-9",
  below: "inset-x-0 bottom-0 h-1/2",
};

function Tab(props: { pane: Pane; inFront: boolean; inProject: Project; before: boolean }) {
  const { pane, inFront, inProject, before } = props;
  const tab = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (inFront) tab.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [inFront]);
  return (
    <>
      {before && <span class="w-0.5 flex-none bg-primary" />}
      <div
        ref={tab}
        data-tab={pane.id}
        class={`group flex max-w-48 min-w-0 flex-none items-center ${inFront ? "bg-tab-active" : "text-muted-foreground hover:bg-muted"}`}
        onPointerDown={(event) => dragPane(event, { pane: pane.id, whole: false })}
        onContextMenu={(event) => openMenu(event, paneGroups(pane, inProject), pane.title)}
        // The middle button closes, as on the desktop.
        onAuxClick={(event) => event.button === 1 && closePanes([pane.id])}
      >
        <button
          type="button"
          role="tab"
          aria-selected={inFront}
          title={pane.title}
          class="flex h-full min-w-0 items-center gap-1.5 pl-2"
          onClick={() => selectPane(inProject, pane.id)}
        >
          <Icon name={pane.pinned ? "pin.svg" : pane.icon} class={colorOf(statuses.value[pane.id])} />
          {pane.worktree && (
            <span class="size-1.5 flex-none rounded-full" style={{ background: pane.worktree.color }} />
          )}
          <span class="truncate">{pane.title}</span>
          {unsaved.value.has(pane.id) && <span title={t("Not saved")}>•</span>}
        </button>
        <button
          type="button"
          aria-label={t("Close {name}", { name: pane.title })}
          class="mx-0.5 grid size-5 flex-none place-items-center rounded opacity-0 group-hover:opacity-100 hover:bg-border focus-visible:opacity-100"
          onPointerDown={(event) => event.stopPropagation()}
          onClick={() => closePanes([pane.id])}
        >
          <Icon name="close.svg" />
        </button>
      </div>
    </>
  );
}

/** Most of the page's size is the editor. */
const EditorPane = later(async () => (await import("./editor")).default);

/** What is in a pane, without its tabs. */
export function PaneBody({ pane, active, inProject }: { pane: Pane; active: boolean; inProject: Project }) {
  if (pane.kind === "editor") return <EditorPane pane={pane} active={active} inProject={inProject} />;
  if (pane.kind === "diff") return <DiffPane pane={pane.id} />;
  if (pane.kind === "browser") return <BrowserPane pane={pane.id} url={pane.url ?? ""} />;
  if (pane.run === null) return <Notice title={t("Nothing is running in this pane")} />;
  // A program that was started again is another terminal.
  return <TerminalView key={pane.run} pane={pane.id} active={active} />;
}

/** The terminal that typing goes to, for the phone's key bar. */
export const typingIn = signal<PaneTerminal | null>(null);

function TerminalView({ pane, active }: { pane: string; active: boolean }) {
  const holder = useRef<HTMLDivElement>(null);
  const [terminal, setTerminal] = useState<PaneTerminal | null>(null);
  const link = connection.value;
  useEffect(() => {
    if (!link || !holder.current) return;
    const made = new PaneTerminal(pane, link, holder.current);
    if (openedHere.delete(pane)) made.takeSize();
    setTerminal(made);
    return () => {
      if (typingIn.value === made) typingIn.value = null;
      made.dispose();
    };
  }, [link, pane]);
  useEffect(() => {
    if (!terminal || !active) return;
    typingIn.value = terminal;
    // On a touch screen this would bring up the keyboard.
    if (!matchMedia("(pointer: coarse)").matches) terminal.focus();
  }, [terminal, active]);
  const me = link?.browser.value;
  const seen = pageSeen.value;
  useEffect(() => {
    // A phone shows one pane, so whoever opens it there wants to read it there. In the width of
    // the desktop it would be cut off.
    if (terminal && active && me && seen && narrow.value) terminal.takeSize();
  }, [terminal, active, me, seen, narrow.value]);
  const foreign = terminal?.foreign.value;
  return (
    <div class="relative size-full bg-terminal">
      {/* No padding of its own: the terminal is measured to fill it. */}
      <div ref={holder} class={`absolute inset-1 isolate overflow-auto ${foreign ? "touch-pan-x" : "touch-none"}`} />
      {terminal?.over.value && (
        <div class="absolute inset-0 grid place-items-center bg-terminal/80 text-muted-foreground">
          {t("This terminal has ended")}
        </div>
      )}
      {terminal?.searching.value && <SearchBar terminal={terminal} />}
      {terminal && !terminal.over.value && (
        <div class={`pointer-events-none absolute inset-x-2 bottom-2 flex flex-col gap-2 ${keyboardUp.value ? "max-h-[calc(100%-1rem)]" : "max-h-[75%]"}`}>
          <div class="flex flex-none flex-wrap justify-end gap-2">
            {terminal.back.value && (
              <Floating onClick={() => terminal.toEnd()}>
                <Icon name="arrow-down.svg" />
                {t("Scroll to bottom")}
              </Floating>
            )}
            {foreign && (
              <Floating
                title={t("The terminal has the size of another screen")}
                onClick={() => terminal.takeSize()}
              >
                {foreign.cols}×{foreign.rows} · {t("Use my size")}
              </Floating>
            )}
          </div>
          <QuestionCard pane={pane} terminal={terminal} />
        </div>
      )}
    </div>
  );
}

/** A button over a terminal, which doesn't take the keyboard from it. */
function Floating(props: { title?: string; onClick(): void; children: ComponentChildren }) {
  return (
    <button
      type="button"
      class="pointer-events-auto flex items-center gap-1.5 rounded border border-border bg-secondary/95 px-2 py-1 text-xs shadow hover:bg-muted pointer-coarse:px-3 pointer-coarse:py-2.5"
      title={props.title}
      onPointerDown={(event) => event.preventDefault()}
      onClick={props.onClick}
    >
      {props.children}
    </button>
  );
}

function SearchBar({ terminal }: { terminal: PaneTerminal }) {
  const [text, setText] = useState("");
  const found = terminal.found.value;
  return (
    <div class="absolute top-2 right-2 z-10 flex items-center gap-1 rounded border border-border bg-secondary p-1 shadow-lg">
      <input
        ref={(field) => {
          if (field && !text) field.focus();
        }}
        class="w-44 bg-transparent px-1.5 outline-none pointer-coarse:text-base"
        placeholder={t("Search in the terminal")}
        value={text}
        onInput={({ currentTarget }) => {
          setText(currentTarget.value);
          terminal.find(currentTarget.value, true, true);
        }}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === "Escape") terminal.endSearch();
          // The newest is at the bottom, so on from there is up.
          else if (event.key === "Enter") terminal.find(text, !event.shiftKey, false);
        }}
      />
      <span class="min-w-10 text-right text-xs text-muted-foreground">
        {text && (found?.of ? `${found.at}/${found.of}` : t("none"))}
      </span>
      <IconButton icon="arrow-up.svg" label={t("Previous match")} onClick={() => terminal.find(text, true, false)} />
      <IconButton icon="arrow-down.svg" label={t("Next match")} onClick={() => terminal.find(text, false, false)} />
      <IconButton icon="close.svg" label={t("Close")} onClick={() => terminal.endSearch()} />
    </div>
  );
}
