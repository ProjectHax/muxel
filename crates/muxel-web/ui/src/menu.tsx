// A menu, next to what it belongs to, or along the bottom of a phone's screen.

import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { t } from "./i18n";
import { Icon } from "./parts";
import { narrow } from "./screen";

export interface Item {
  label: string;
  icon?: string | null;
  /** A small mark behind it: a tick, or what it is set to. */
  mark?: string;
  danger?: boolean;
  disabled?: boolean;
  act(): void;
}

/** Items with a line between the groups. Empty groups are left out. */
type Groups = Item[][];

const open = signal<{ at: { x: number; y: number }; groups: Groups; title?: string } | null>(null);

export function openMenu(at: MouseEvent | { x: number; y: number }, groups: Groups, title?: string): void {
  if (at instanceof Event) {
    at.preventDefault();
    at.stopPropagation();
  }
  last = placeOf(at);
  open.value = { at: last, groups: groups.filter(({ length }) => length), title };
}

/** Pressed with the keyboard, a button has no pointer's place: the menu goes below it. */
function placeOf(at: MouseEvent | { x: number; y: number }): { x: number; y: number } {
  if (at instanceof MouseEvent && at.type === "click" && !at.detail && at.currentTarget instanceof Element) {
    const { left, bottom } = at.currentTarget.getBoundingClientRect();
    return { x: left, y: bottom };
  }
  return { x: at.x, y: at.y };
}

export function closeMenu(): void {
  open.value = null;
}

let last = { x: 0, y: 0 };

/** An item that opens another menu where this one is. */
export function submenu(item: Omit<Item, "act">, groups: () => Groups): Item {
  return { ...item, mark: "›", act: () => openMenu(last, groups(), item.label) };
}

/** A dialog of a view's own. What muxel asks comes on top of it. */
export const dialog = signal<ComponentChildren>(null);
export const closeDialog = (): void => void (dialog.value = null);

export function Menu() {
  const shown = open.value;
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const menu = list.current;
    if (!shown || !menu || narrow.value) return;
    const { width, height } = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(4, Math.min(shown.at.x, innerWidth - width - 4))}px`;
    menu.style.top = `${Math.max(4, Math.min(shown.at.y, innerHeight - height - 4))}px`;
    menu.style.visibility = "visible";
  }, [shown]);
  useEffect(() => {
    if (!shown) return;
    const before = document.activeElement;
    list.current?.querySelector<HTMLButtonElement>("button:enabled")?.focus();
    return () => before instanceof HTMLElement && before.isConnected && before.focus();
  }, [shown]);
  if (!shown) return null;
  const keys = (event: KeyboardEvent): void => {
    const buttons = [...(list.current?.querySelectorAll<HTMLButtonElement>("button:enabled") ?? [])];
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const to = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: buttons.length - 1 }[event.key];
    if (event.key === "Escape" || event.key === "Tab") closeMenu();
    else if (to !== undefined) buttons[(to + buttons.length) % buttons.length]?.focus();
    else return;
    event.preventDefault();
    event.stopPropagation();
  };
  return (
    <div
      class={`over-page z-40 ${narrow.value ? "flex items-end bg-background/60" : ""}`}
      onPointerDown={(event) => event.target === event.currentTarget && closeMenu()}
      onContextMenu={(event) => event.preventDefault()}
    >
      <div
        ref={list}
        role="menu"
        aria-label={shown.title}
        class={
          narrow.value
            ? "max-h-[75%] w-full overflow-y-auto rounded-t-xl border-t border-border bg-secondary px-2 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))]"
            : "invisible absolute max-h-[calc(100%-8px)] min-w-52 overflow-y-auto rounded-md border border-border bg-secondary p-1 shadow-xl"
        }
        onKeyDown={keys}
      >
        {shown.title && <h2 class="truncate px-2 py-1 text-xs text-muted-foreground">{shown.title}</h2>}
        {shown.groups.map((group, index) => (
          <div key={index} class={index ? "mt-1 border-t border-border pt-1" : ""}>
            {group.map((item) => (
              <Row key={item.label} item={item} />
            ))}
          </div>
        ))}
      </div>
    </div>
  );
}

function Row({ item }: { item: Item }) {
  return (
    <button
      type="button"
      role="menuitem"
      disabled={item.disabled}
      class={`flex w-full items-center gap-2 rounded px-2 py-1 text-left enabled:hover:bg-muted disabled:opacity-50 pointer-coarse:py-2.5 ${item.danger ? "text-danger" : ""}`}
      onClick={() => {
        closeMenu();
        item.act();
      }}
    >
      {item.icon ? <Icon name={item.icon} class="text-base" /> : <span class="w-4 flex-none" />}
      <span class="min-w-0 flex-1 truncate">{item.label}</span>
      {item.mark && <span class="text-xs text-muted-foreground">{item.mark}</span>}
    </button>
  );
}

/** A dialog in the middle of the page. Escape and a press beside it call `cancel`. */
export function Dialog(props: {
  title: string;
  cancel(): void;
  /** For something to read, which gets most of the page. */
  large?: boolean;
  children: ComponentChildren;
}) {
  const size = props.large
    ? "h-[calc(var(--free,100%)-2rem)] max-h-none w-[min(80rem,calc(100%-2rem))] max-w-none open:flex flex-col max-md:h-[var(--free,100%)] max-md:w-full max-md:rounded-none"
    : "max-h-[calc(var(--free,100%)-2rem)] w-[min(28rem,calc(100%-2rem))]";
  const box = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = box.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);
  return (
    <dialog
      ref={box}
      aria-label={props.title}
      class={`top-[var(--free-top,0px)] bottom-[var(--free-below,0px)] m-auto rounded-lg border border-border bg-secondary p-4 text-foreground shadow-2xl backdrop:bg-background/70 ${size}`}
      onCancel={(event) => {
        event.preventDefault();
        props.cancel();
      }}
      onPointerDown={(event) => event.target === event.currentTarget && beside(event) && props.cancel()}
    >
      <h2 class="mb-2 flex-none truncate text-base font-semibold">{props.title}</h2>
      {props.children}
    </dialog>
  );
}

/** Whether a press on the dialog itself was on what is around it. */
function beside(event: PointerEvent): boolean {
  const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
  const { clientX: x, clientY: y } = event;
  return x < box.left || x > box.right || y < box.top || y > box.bottom;
}

export function DialogButton(props: {
  kind?: "primary" | "danger";
  submit?: boolean;
  disabled?: boolean;
  onClick?(): void;
  children: ComponentChildren;
}) {
  const color = {
    primary: "bg-primary text-primary-foreground",
    danger: "bg-danger text-primary-foreground",
    plain: "bg-muted",
  }[props.kind ?? "plain"];
  return (
    <button
      type={props.submit ? "submit" : "button"}
      disabled={props.disabled}
      class={`flex-none rounded px-3 py-1.5 enabled:hover:opacity-90 disabled:opacity-50 pointer-coarse:py-2.5 ${color}`}
      onClick={props.onClick}
    >
      {props.children}
    </button>
  );
}

export const cancelLabel = (): string => t("Cancel");
