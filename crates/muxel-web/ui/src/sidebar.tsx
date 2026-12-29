import { signal } from "@preact/signals";
import { t } from "./i18n";
import { colorOf, Icon } from "./parts";
import type { Pane, Project } from "./proto";
import { focused, project, projects, selectPane, selectProject, statuses } from "./store";

const collapsed = signal<ReadonlySet<string>>(new Set());

function toggle(id: string): void {
  const next = new Set(collapsed.value);
  if (!next.delete(id)) next.add(id);
  collapsed.value = next;
}

/** `chosen` is called after a pane was, to close the drawer on a phone. */
export function Sidebar({ chosen }: { chosen(): void }) {
  return (
    <nav class="h-full overflow-y-auto bg-sidebar pb-4 text-sidebar-foreground" aria-label={t("Projects")}>
      <h2 class="px-3 pt-3 pb-1 text-xs font-semibold text-muted-foreground">{t("PROJECTS")}</h2>
      {projects.value?.map((entry) => (
        <ProjectRows key={entry.id} entry={entry} chosen={chosen} />
      ))}
    </nav>
  );
}

function ProjectRows({ entry, chosen }: { entry: Project; chosen(): void }) {
  const open = !collapsed.value.has(entry.id);
  const active = project.value?.id === entry.id;
  const color = entry.color ? { color: entry.color } : undefined;
  return (
    <section>
      <div
        class={`mx-1 flex items-center gap-1 rounded px-1 ${active ? "bg-sidebar-accent text-sidebar-accent-foreground" : "hover:bg-sidebar-accent/50"}`}
      >
        <button
          type="button"
          class="grid size-6 flex-none place-items-center"
          aria-expanded={open}
          aria-label={open ? t("Collapse") : t("Expand")}
          onClick={() => toggle(entry.id)}
        >
          <Icon name={open ? "chevron-down.svg" : "chevron-right.svg"} />
        </button>
        <button
          type="button"
          class="flex min-w-0 flex-1 items-center gap-1.5 py-1 text-left"
          title={entry.path}
          onClick={() => selectProject(entry.id)}
        >
          <Icon name={entry.remote ? "globe.svg" : "folder.svg"} class="text-base" />
          <span class="truncate" style={color}>
            {entry.name}
          </span>
          {entry.remote && <span class="truncate text-xs text-muted-foreground">{entry.remote}</span>}
        </button>
      </div>
      {open &&
        entry.panes.map((pane) => (
          <PaneRow key={pane.id} pane={pane} inProject={entry} chosen={chosen} />
        ))}
    </section>
  );
}

function PaneRow(props: { pane: Pane; inProject: Project; chosen(): void }) {
  const { pane, inProject, chosen } = props;
  const status = statuses.value[pane.id];
  const active = project.value?.id === inProject.id && focused.value === pane.id;
  return (
    <button
      type="button"
      class={`mx-1 flex w-[calc(100%-0.5rem)] items-center gap-2 rounded py-1 pr-1 pl-5 text-left text-xs pointer-coarse:py-2.5 pointer-coarse:text-sm ${active ? "bg-sidebar-accent text-sidebar-accent-foreground" : "hover:bg-sidebar-accent/50"}`}
      aria-current={active}
      onClick={() => {
        selectPane(inProject, pane.id);
        chosen();
      }}
    >
      <Icon name={pane.icon} class={`text-sm ${colorOf(status)}`} />
      {pane.worktree && (
        <span
          class="size-1.5 flex-none rounded-full"
          style={{ background: pane.worktree.color }}
          title={pane.worktree.name}
        />
      )}
      <span class="min-w-0 flex-1 truncate">{pane.title}</span>
      {status && (
        <span class="flex-none rounded border border-border px-1.5 text-xs">{status.label}</span>
      )}
    </button>
  );
}
