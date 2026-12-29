// What is being edited of the things that muxel's Settings lists, until it is saved.

import { signal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { look, useLook } from "./look";
import type { Content, SavedItem, SavedKind } from "./proto";
import { connection } from "./session";

export type ItemOf<K extends SavedKind> = Extract<SavedItem, { kind: K }>["item"];

export interface Draft {
  /** The item as it was when the editing began. Nothing for a new one. */
  was: SavedItem | null;
  now: SavedItem;
  /** The extra arguments of an agent as they were typed. */
  args: string | null;
  /** A new password. There is nothing to show of the one that is saved. */
  password: string;
}

/** The latest that muxel said, or nothing until it has. */
export const content = signal<Content | null>(null);
/** By the item's id. */
export const drafts = signal<Record<string, Draft>>({});

const lists = {
  preset: "presets",
  runner: "runners",
  snippet: "snippets",
  loop: "loops",
  workflow: "workflows",
  host: "hosts",
  identity: "identities",
} as const satisfies Record<SavedKind, keyof Content>;

/** Every item of a kind with what was typed into it, the new ones last. */
export function itemsOf<K extends SavedKind>(kind: K): ItemOf<K>[] {
  const saved = (content.value?.[lists[kind]] ?? []) as ItemOf<K>[];
  const typed = drafts.value;
  const added = Object.values(typed).filter(({ was, now }) => !was && now.kind === kind);
  return [
    ...saved.map((item) => (typed[item.id]?.now.item as ItemOf<K> | undefined) ?? item),
    ...added.map(({ now }) => now.item as ItemOf<K>).filter(({ id }) => !saved.some((item) => item.id === id)),
  ];
}

function savedItem(kind: SavedKind, id: string): SavedItem | null {
  const item = content.value?.[lists[kind]].find((one) => one.id === id);
  return item ? ({ kind, item } as SavedItem) : null;
}

function keep(id: string, draft: Draft | null): void {
  const { [id]: _, ...others } = drafts.value;
  drafts.value = draft ? { ...others, [id]: draft } : others;
}

/** Change an item here. Back at what is saved, there is nothing to save any more. */
export function edit(now: SavedItem, more: Partial<Pick<Draft, "args" | "password">> = {}): void {
  const { id } = now.item;
  const before = drafts.value[id];
  const was = before ? before.was : savedItem(now.kind, id);
  const draft: Draft = { was, now, args: before?.args ?? null, password: before?.password ?? "", ...more };
  if (draft.args === content.value?.args[id]) draft.args = null;
  const changed = !was || draft.args !== null || draft.password || !same(was, now);
  keep(id, changed ? draft : null);
}

export const discard = (id: string): void => keep(id, null);

function same(one: unknown, two: unknown): boolean {
  return JSON.stringify(one) === JSON.stringify(two);
}

/** Keep `content` as muxel has it for as long as something shows it. Returns why it can't be read. */
export function useContent(): string | null {
  const { told, why } = useLook({ about: "content" }, 3000);
  useEffect(() => {
    if (told) content.value = told;
  }, [told]);
  return why;
}

export async function readContent(): Promise<void> {
  content.value = await look({ about: "content" });
}

/** Rejects with a reason to show. What was typed stays then. */
export async function save(id: string): Promise<void> {
  const draft = drafts.value[id];
  const live = connection.value;
  if (!draft || !live) return;
  const { was, now, args, password } = draft;
  await live.run({ name: "saveItem", edited: { was, item: now, args, password: password || null } });
  // First what is saved now, so that the old text doesn't flash up.
  await readContent().catch(() => {});
  if (drafts.value[id] === draft) return discard(id);
  // More was typed since, on top of what is saved now.
  const typed = drafts.value[id];
  if (typed) keep(id, { ...typed, was: savedItem(now.kind, id) });
}

/** `crypto.randomUUID` isn't there on a page without HTTPS. */
export function newId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x40;
  bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  return hex.replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, "$1-$2-$3-$4-$5");
}
