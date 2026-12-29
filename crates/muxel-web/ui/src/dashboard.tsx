// Every agent in every project at once.

import { openMenu } from "./menu";
import { paneGroups } from "./actions";
import { colorOf, Icon } from "./parts";
import { projects, selectPane, statuses } from "./store";

export function Dashboard({ chosen }: { chosen(): void }) {
  return (
    <div class="grid h-full auto-rows-min grid-cols-[repeat(auto-fill,minmax(18rem,1fr))] gap-3 overflow-y-auto p-3">
      {projects.value?.map((inProject) => (
        <section key={inProject.id} class="rounded-md border border-border bg-sidebar p-3">
          <h2 class="mb-1 truncate font-medium" style={inProject.color ? { color: inProject.color } : undefined}>
            {inProject.name}
          </h2>
          {inProject.panes.map((pane) => {
            const status = statuses.value[pane.id];
            return (
              <button
                key={pane.id}
                type="button"
                class="flex w-full items-center gap-2 rounded px-1 py-1 text-left text-xs hover:bg-sidebar-accent pointer-coarse:py-2.5"
                onContextMenu={(event) => openMenu(event, paneGroups(pane, inProject), pane.title)}
                onClick={() => {
                  selectPane(inProject, pane.id);
                  chosen();
                }}
              >
                <Icon name={pane.icon} class={`text-sm ${colorOf(status)}`} />
                <span class="min-w-0 flex-1 truncate">{pane.title}</span>
                <span class="flex-none text-muted-foreground">{status?.label}</span>
              </button>
            );
          })}
        </section>
      ))}
    </div>
  );
}
