// Small pieces that the views share.

import type { ComponentChildren, CSSProperties } from "preact";
import type { PaneStatus, Status } from "./proto";
import { connection } from "./session";

/** One of the app's icons, in the colour of the text around it. */
export function Icon({ name, class: className = "" }: { name: string; class?: string }) {
  const workspace = connection.value?.workspace;
  if (!workspace) return null;
  const url = `url("/w/${workspace}/icons/${name}")`;
  return (
    <span class={`icon ${className}`} style={{ "--icon": url } as CSSProperties} aria-hidden="true" />
  );
}

export function IconButton(props: { icon: string; label: string; class?: string; onClick(event: MouseEvent): void }) {
  return (
    <button
      type="button"
      title={props.label}
      aria-label={props.label}
      class={`grid size-7 flex-none place-items-center rounded hover:bg-muted ${props.class ?? ""}`}
      onClick={props.onClick}
    >
      <Icon name={props.icon} class="text-base" />
    </button>
  );
}

const statusColor: Record<Status, string> = {
  working: "text-primary",
  idle: "text-muted-foreground",
  blocked: "text-warning",
  done: "text-success",
};

/** The colour of a pane's icon; grey for one that runs nothing. */
export function colorOf(status: PaneStatus | undefined): string {
  if (!status) return "text-muted-foreground";
  return `${statusColor[status.status]} ${status.seen ? "opacity-45" : ""}`;
}

export function Notice({ title, children }: { title: string; children?: ComponentChildren }) {
  return (
    <div class="grid h-full place-items-center p-6 text-center">
      <div class="max-w-sm space-y-2">
        <h1 class="text-base font-semibold">{title}</h1>
        {children && <div class="text-muted-foreground">{children}</div>}
      </div>
    </div>
  );
}
