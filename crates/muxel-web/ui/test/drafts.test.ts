import { afterEach, expect, test, vi } from "vitest";
import type { Content, SavedItem, Snippet } from "../src/proto";

const { saved, run } = vi.hoisted(() => ({ saved: { snippets: [] as unknown[] }, run: vi.fn() }));
vi.mock("../src/look", () => ({
  look: async () => structuredClone(saved),
  useLook: () => ({ told: null, why: null }),
}));
vi.mock("../src/session", () => ({ connection: { value: { run } } }));

import { content, discard, drafts, edit, itemsOf, newId, readContent, save } from "../src/drafts";

const snippet = (id: string, text: string): Snippet => ({ id, name: id, text, submit: true });
const item = (one: Snippet): SavedItem => ({ kind: "snippet", item: one }) as SavedItem;
const texts = (): string[] => itemsOf("snippet").map(({ text }) => text);

async function starting(...snippets: Snippet[]): Promise<void> {
  Object.assign(saved, { snippets, args: {} } satisfies Partial<Content>);
  await readContent();
}

afterEach(() => {
  drafts.value = {};
  content.value = null;
  run.mockReset();
});

test("what is typed shows until it is thrown away", async () => {
  await starting(snippet("a", "one"));
  edit(item(snippet("a", "two")));
  expect(texts()).toEqual(["two"]);
  edit(item(snippet("a", "one")));
  expect(drafts.value).toEqual({});
  edit(item(snippet("a", "two")));
  discard("a");
  expect(texts()).toEqual(["one"]);
});

test("a new one is last, and only a draft", async () => {
  await starting(snippet("a", "one"));
  edit(item(snippet("new", "")));
  expect(texts()).toEqual(["one", ""]);
  expect(drafts.value.new?.was).toBeNull();
});

test("saving names what it was made from, and keeps what is typed meanwhile", async () => {
  await starting(snippet("a", "one"));
  edit(item(snippet("a", "two")));
  run.mockImplementation(async () => {
    saved.snippets = [snippet("a", "two")];
    edit(item(snippet("a", "three")));
  });
  await save("a");
  const { edited } = run.mock.calls[0]?.[0] as { edited: { was: SavedItem; item: SavedItem } };
  expect([edited.was, edited.item]).toEqual([item(snippet("a", "one")), item(snippet("a", "two"))]);
  expect(texts()).toEqual(["three"]);
  expect(drafts.value.a?.was).toEqual(item(snippet("a", "two")));
  await save("a");
});

test("what muxel refuses to save stays typed", async () => {
  await starting(snippet("a", "one"));
  edit(item(snippet("a", "two")));
  run.mockRejectedValue(new Error("Somebody else changed it"));
  await expect(save("a")).rejects.toThrow("Somebody else");
  expect(texts()).toEqual(["two"]);
});

test("ids look like those that muxel makes", () => {
  expect(newId()).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
});
