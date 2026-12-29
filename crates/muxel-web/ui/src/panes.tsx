import { signal } from "@preact/signals";
import { useEffect, useRef, useState } from "preact/hooks";
import { t } from "./i18n";
import { colorOf, Icon, Notice } from "./parts";
import type { Layout, Pane, Project } from "./proto";
import { connection, run } from "./session";
import { findPane, focused, frontOf, selectPane, statuses, type Tabs } from "./store";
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

export function Panes({ inProject }: { inProject: Project }) {
  if (!inProject.layout) return <Notice title={t("No panes are open in this project")} />;
  return <Node node={inProject.layout} inProject={inProject} />;
}

function Node({ node, inProject }: { node: Layout; inProject: Project }) {
  if (node.kind === "tabs") return <Group tabs={node} inProject={inProject} />;
  return (
    <div class={`flex size-full gap-1 ${node.stacked ? "flex-col" : ""}`}>
      {node.parts.map((part, index) => (
        <div
          key={part.kind === "tabs" ? part.id : index}
          class="min-h-0 min-w-0"
          style={{ flex: `${node.sizes[index] ?? 1} 1 0` }}
        >
          <Node node={part} inProject={inProject} />
        </div>
      ))}
    </div>
  );
}

function Group({ tabs, inProject }: { tabs: Tabs; inProject: Project }) {
  const shown = findPane(inProject, frontOf(tabs));
  const active = shown !== null && focused.value === shown.id;
  const worktree = shown?.worktree;
  return (
    <section
      class={`flex size-full flex-col overflow-hidden rounded-md border ${active ? "border-primary" : "border-border"}`}
      style={worktree && !active ? { borderColor: worktree.color } : undefined}
      onPointerDownCapture={() => shown && !active && selectPane(inProject, shown.id)}
    >
      <div
        class={`flex h-7 flex-none items-stretch overflow-x-auto text-xs [scrollbar-width:none] ${active ? "bg-title-bar" : "bg-secondary"}`}
        role="tablist"
      >
        {tabs.panes.map((id) => {
          const pane = findPane(inProject, id);
          return pane && <Tab key={id} pane={pane} inFront={pane === shown} inProject={inProject} />;
        })}
        {worktree && (
          <span class="ml-auto flex items-center px-2" style={{ color: worktree.color }}>
            {worktree.name}
          </span>
        )}
      </div>
      <div class="min-h-0 flex-1">
        {shown && <PaneBody key={shown.id} pane={shown} active={active} />}
      </div>
    </section>
  );
}

function Tab({ pane, inFront, inProject }: { pane: Pane; inFront: boolean; inProject: Project }) {
  return (
    <button
      type="button"
      role="tab"
      aria-selected={inFront}
      title={pane.title}
      class={`flex max-w-48 min-w-0 flex-none items-center gap-1.5 px-2 ${inFront ? "bg-tab-active" : "text-muted-foreground hover:bg-muted"}`}
      onClick={() => selectPane(inProject, pane.id)}
    >
      <Icon name={pane.icon} class={colorOf(statuses.value[pane.id])} />
      {pane.worktree && (
        <span class="size-1.5 flex-none rounded-full" style={{ background: pane.worktree.color }} />
      )}
      <span class="truncate">{pane.title}</span>
    </button>
  );
}

/** What is in a pane, without its tabs. */
export function PaneBody({ pane, active }: { pane: Pane; active: boolean }) {
  if (pane.kind !== "terminal") {
    return <Notice title={t("The web panel can't show this kind of pane yet")} />;
  }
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
    if (matchMedia("(pointer: fine)").matches) terminal.focus();
  }, [terminal, active]);
  const foreign = terminal?.foreign.value;
  return (
    <div class="relative size-full bg-terminal">
      {/* No padding of its own: the terminal is measured to fill it. */}
      <div ref={holder} class="absolute inset-1 overflow-auto" />
      {terminal?.over.value && (
        <div class="absolute inset-0 grid place-items-center bg-terminal/80 text-muted-foreground">
          {t("This terminal has ended")}
        </div>
      )}
      {foreign && !terminal?.over.value && (
        <button
          type="button"
          class="absolute right-2 bottom-2 rounded border border-border bg-secondary/90 px-2 py-1 text-xs text-muted-foreground hover:text-foreground"
          title={t("The terminal has the size of another screen")}
          onClick={() => terminal.takeSize()}
        >
          {foreign.cols}×{foreign.rows} · {t("Use my size")}
        </button>
      )}
    </div>
  );
}
