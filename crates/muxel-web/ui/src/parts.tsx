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
  // Fingers need more than a mouse, unless a place has sizes of its own.
  const own = props.class ?? "";
  const size = /(^| )size-/.test(own) ? "" : own.includes("pointer-coarse:size-") ? "size-7" : "size-7 pointer-coarse:size-9";
  return (
    <button
      type="button"
      title={props.label}
      aria-label={props.label}
      class={`grid ${size} flex-none place-items-center rounded hover:bg-muted ${own}`}
      onClick={props.onClick}
    >
      <Icon name={props.icon} class={own.includes("text-") ? "" : "text-base"} />
    </button>
  );
}

/** For what can be done about one thing in a list. */
export function SmallButton(props: {
  primary?: boolean;
  danger?: boolean;
  title?: string;
  onClick(): void;
  children: ComponentChildren;
}) {
  const color = props.danger
    ? "bg-danger text-primary-foreground"
    : props.primary
      ? "bg-primary text-primary-foreground"
      : "bg-muted";
  return (
    <button
      type="button"
      title={props.title}
      class={`rounded px-2 py-1 text-xs hover:opacity-90 pointer-coarse:px-3 pointer-coarse:py-2.5 ${color}`}
      onClick={props.onClick}
    >
      {props.children}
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
