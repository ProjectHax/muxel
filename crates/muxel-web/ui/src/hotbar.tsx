// The bar along the bottom, and the views that its buttons put in place of the panes.

import { t } from "./i18n";
import type { Item } from "./menu";
import { Icon } from "./parts";
import { alarm, launcher, project, toggleView, type View, view } from "./store";

interface Entry {
  view: View;
  label: string;
  title: string;
  icon: string;
  /** It shows the project that is chosen, so there must be one. */
  ofProject?: boolean;
  /** How many things in it wait for the user. */
  alerts?: number;
  /** How many there are to do. */
  count?: number;
}

export const views = (): Entry[] => [
  {
    view: "dashboard",
    label: t("Dashboard"),
    title: t("Every agent's status, full view"),
    icon: "layout-dashboard.svg",
  },
  {
    view: "changes",
    label: t("Changes"),
    title: t("Git changes in the active project, full view"),
    icon: "diff.svg",
    ofProject: true,
  },
  {
    view: "memory",
    label: t("Memory"),
    title: t("Shared memory for the active project, full view"),
    icon: "star.svg",
    ofProject: true,
  },
  {
    view: "files",
    label: t("Files"),
    title: t("Files in the active project, full view"),
    icon: "files.svg",
    ofProject: true,
  },
  {
    view: "accomplishments",
    label: t("Accomplishments"),
    title: t("Accomplishments across all projects, full view"),
    icon: "circle-check.svg",
  },
  {
    view: "reminders",
    label: t("Reminders"),
    title: t("Reminders across all projects, full view"),
    icon: "bell.svg",
    alerts: alarm.value.ringing.length,
  },
  {
    view: "chat",
    label: t("Chat"),
    title: t("Chat with a model, full view"),
    icon: "message-square.svg",
  },
  {
    view: "workflows",
    label: t("Workflows"),
    title: t("Workflows across all projects, full view"),
    icon: "workflow.svg",
    alerts: launcher.value?.workflowsWaiting,
  },
  ...tasks(),
];

/** There are only tasks with muxel Cloud. */
function tasks(): Entry[] {
  const count = launcher.value?.tasks ?? null;
  if (count === null) return [];
  return [
    { view: "tasks", label: t("Tasks"), title: t("Your tasks and your team's, full view"), icon: "list-checks.svg", count },
  ];
}

/** One in a phone's menu. */
export interface ViewRow extends Item {
  /** It is the one that is shown. */
  open?: boolean;
  /** How many things in it wait for the user. */
  alerts?: number;
}

/** The same as rows, for a phone's menu. */
export const viewRows = (): ViewRow[] =>
  views().map((entry) => ({
    label: entry.label,
    icon: entry.icon,
    mark: String(entry.alerts || entry.count || ""),
    open: view.value === entry.view,
    alerts: entry.alerts,
    disabled: entry.ofProject && !project.value,
    act: () => toggleView(entry.view),
  }));

export function Hotbar() {
  const shown = views().find((entry) => entry.view === view.value);
  const name = project.value?.name;
  return (
    <nav
      class="flex h-9 flex-none items-center gap-1 border-t border-border bg-sidebar px-2 pointer-coarse:h-12"
      aria-label={t("Views")}
    >
      {views().map((entry) => {
        const showing = view.value === entry.view;
        const off = !!entry.ofProject && !project.value;
        const color = showing
          ? "bg-primary text-primary-foreground"
          : entry.alerts
            ? "bg-warning text-primary-foreground"
            : "enabled:hover:bg-muted disabled:opacity-50";
        return (
          <span
            key={entry.view}
            class={`flex h-full flex-none items-center border-t-2 ${showing ? "border-primary" : "border-transparent"}`}
          >
            <button
              type="button"
              aria-pressed={showing}
              aria-label={entry.label}
              disabled={off}
              title={off ? t("Select a project first") : showing ? t("Back to panes") : entry.title}
              class={`flex items-center gap-1.5 rounded px-2 py-1 text-xs pointer-coarse:px-3 pointer-coarse:py-2.5 ${color}`}
              onClick={() => toggleView(entry.view)}
            >
              <Icon name={entry.icon} class="text-sm" />
              <span class="max-lg:hidden">{entry.label}</span>
              {!!(entry.alerts || entry.count) && <span>{entry.alerts || entry.count}</span>}
            </button>
          </span>
        );
      })}
      <span class="min-w-0 flex-1 truncate text-right text-xs text-muted-foreground max-xl:hidden">
        {shown &&
          (shown.ofProject && name
            ? t("Showing {view} for {project} — click it again to return to your panes", {
                view: shown.label,
                project: name,
              })
            : t("Showing {view} — click it again to return to your panes", { view: shown.label }))}
      </span>
    </nav>
  );
}
