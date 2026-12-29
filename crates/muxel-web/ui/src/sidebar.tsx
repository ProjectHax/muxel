import { signal } from "@preact/signals";
import { Fragment } from "preact";
import { paneGroups, projectGroups, worktreeGroups } from "./actions";
import { gitGroups } from "./git";
import { Notifications } from "./feed";
import { t } from "./i18n";
import { type Item, openMenu } from "./menu";
import { newProject } from "./new-project";
import { colorOf, Icon, IconButton } from "./parts";
import type { Pane, Project, Worktree } from "./proto";
import { focused, project, projects, repos, selectPane, selectProject, statuses } from "./store";

const collapsed = signal<ReadonlySet<string>>(new Set());

function toggle(id: string): void {
  const next = new Set(collapsed.value);
  if (!next.delete(id)) next.add(id);
  collapsed.value = next;
}

/** `chosen` is called after a pane was, to close the drawer on a phone. */
export function Sidebar({ chosen, views = [] }: { chosen(): void; views?: (Item & { open?: boolean })[] }) {
  return (
    // On a phone that lies on its side there is only room for all of it by scrolling.
    <nav
      class="flex h-full flex-col bg-sidebar text-sidebar-foreground short:overflow-y-auto short:overscroll-contain"
      aria-label={t("Projects")}
    >
      <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain pb-4 short:flex-none short:overflow-visible">
        <Notifications chosen={chosen} />
        <div class="flex items-center justify-between pt-2 pr-1.5 pl-3">
          <h2 class="text-xs font-semibold text-muted-foreground">{t("PROJECTS")}</h2>
          <IconButton
            icon="folder-plus.svg"
            label={t("New project")}
            class="pointer-coarse:size-9"
            onClick={() => {
              chosen();
              newProject();
            }}
          />
        </div>
        {projects.value?.map((entry) => (
          <ProjectRows key={entry.id} entry={entry} chosen={chosen} />
        ))}
      </div>
      {views.length > 0 && (
        // In reach however many projects there are, and the last one over the whole width.
        <div class="grid flex-none grid-cols-[minmax(0,max-content)_minmax(0,1fr)] border-t border-border pt-1 pb-[max(0.25rem,env(safe-area-inset-bottom))]">
          {views.map(({ label, icon, mark, open, disabled, act }, index) => (
            <button
              key={label}
              type="button"
              aria-current={open ? "page" : undefined}
              disabled={disabled}
              class={`flex min-w-0 items-center gap-2 px-2.5 py-2.5 text-left active:bg-sidebar-accent disabled:opacity-40 ${open ? "bg-sidebar-accent text-sidebar-accent-foreground" : "hover:bg-sidebar-accent/50"} ${index === views.length - 1 ? "col-span-2 mt-1 border-t border-border" : ""}`}
              onClick={() => {
                chosen();
                act();
              }}
            >
              {icon && <Icon name={icon} class="text-base" />}
              <span class="min-w-0 truncate">{label}</span>
              {mark && <span class="text-xs text-muted-foreground">{mark}</span>}
            </button>
          ))}
        </div>
      )}
    </nav>
  );
}

function ProjectRows({ entry, chosen }: { entry: Project; chosen(): void }) {
  const open = !collapsed.value.has(entry.id);
  const active = project.value?.id === entry.id;
  const color = entry.color ? { color: entry.color } : undefined;
  const menu = () => projectGroups(entry, active ? focused.value : null);
  const branch = repos.value.branches[entry.id]?.current;
  return (
    <section>
      <div
        onContextMenu={(event) => openMenu(event, menu(), entry.name)}
        class={`group mx-1 flex items-center gap-1 rounded px-1 ${active ? "bg-sidebar-accent text-sidebar-accent-foreground" : "hover:bg-sidebar-accent/50"}`}
      >
        <button
          type="button"
          class="grid size-6 flex-none place-items-center pointer-coarse:size-9"
          aria-expanded={open}
          aria-label={open ? t("Collapse") : t("Expand")}
          onClick={() => toggle(entry.id)}
        >
          <Icon name={open ? "chevron-down.svg" : "chevron-right.svg"} />
        </button>
        <button
          type="button"
          class="flex min-w-0 flex-1 items-center gap-1.5 py-1 text-left pointer-coarse:py-2"
          title={entry.path}
          onClick={() => selectProject(entry.id)}
        >
          <Icon name={entry.remote ? "globe.svg" : "folder.svg"} class="text-base" />
          <span class="truncate" style={color}>
            {entry.name}
          </span>
          {entry.remote && <span class="truncate text-xs text-muted-foreground">{entry.remote}</span>}
        </button>
        {branch && (
          <button
            type="button"
            class="flex max-w-[40%] flex-none items-center gap-1 rounded px-1 text-xs text-muted-foreground hover:text-foreground pointer-coarse:py-2"
            title={t("Git · {branch}", { branch })}
            onClick={(event) => openMenu(event, gitGroups(entry), entry.name)}
          >
            <Icon name="git-branch.svg" />
            <span class="truncate">{branch}</span>
          </button>
        )}
        <IconButton
          icon="plus.svg"
          label={t("New agent")}
          class="opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:size-9 pointer-coarse:opacity-100"
          onClick={(event) => openMenu(event, menu(), entry.name)}
        />
      </div>
      {open &&
        entry.panes.map((pane, index) => {
          const { worktree } = pane;
          // They come sorted by it.
          const first = worktree && worktree.id !== entry.panes[index - 1]?.worktree?.id;
          return (
            <Fragment key={pane.id}>
              {first && <WorktreeRow worktree={worktree} inProject={entry} />}
              <PaneRow pane={pane} inProject={entry} chosen={chosen} />
            </Fragment>
          );
        })}
      {open &&
        entry.kept.map((worktree) => (
          <WorktreeRow key={worktree.id} worktree={worktree} inProject={entry} kept />
        ))}
    </section>
  );
}

function WorktreeRow(props: { worktree: Worktree; inProject: Project; kept?: boolean }) {
  const { worktree, inProject, kept } = props;
  const changed = repos.value.changed[worktree.id];
  return (
    <button
      type="button"
      class="mx-1 flex w-[calc(100%-0.5rem)] items-center gap-2 rounded py-1 pr-1 pl-3 text-left text-xs hover:bg-sidebar-accent/50 pointer-coarse:py-2.5"
      title={kept ? t("A worktree that was kept. Press to start something in it.") : t("Worktree")}
      onClick={(event) => openMenu(event, worktreeGroups(worktree, inProject), worktree.name)}
    >
      <span class="mx-1 size-1.5 flex-none rounded-full" style={{ background: worktree.color }} />
      <span class="min-w-0 flex-1 truncate" style={{ color: worktree.color }}>
        {worktree.name}
      </span>
      {changed ? (
        <span class="flex-none text-warning" title={t("Changed files")}>
          {changed}
        </span>
      ) : null}
      {kept && (
        <span class="flex-none rounded border border-border px-1.5 text-muted-foreground">{t("kept")}</span>
      )}
    </button>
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
      onContextMenu={(event) => openMenu(event, paneGroups(pane, inProject), pane.title)}
      onClick={() => {
        selectPane(inProject, pane.id);
        chosen();
      }}
    >
      <Icon name={pane.icon} class={`text-sm ${colorOf(status)}`} />
      <span class="min-w-0 flex-1 truncate">{pane.title}</span>
      {status && (
        <span class="flex-none rounded border border-border px-1.5 text-xs">{status.label}</span>
      )}
    </button>
  );
}
