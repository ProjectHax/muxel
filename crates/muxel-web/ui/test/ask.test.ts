import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ask, keep, live } from "../src/ask";

const fetched = vi.fn(async (_path: string, _init?: RequestInit) => new Response());

function storage(): Storage {
  const all = new Map<string, string>();
  return {
    getItem: (name: string) => all.get(name) ?? null,
    setItem: (name: string, value: string) => void all.set(name, value),
    removeItem: (name: string) => void all.delete(name),
  } as Storage;
}

beforeEach(() => {
  vi.stubGlobal("fetch", fetched);
  vi.stubGlobal("location", { protocol: "https:", host: "desk:8722" });
  vi.stubGlobal("localStorage", storage());
});

afterEach(() => {
  keep(null);
  fetched.mockClear();
  vi.unstubAllGlobals();
});

function shown(): string | null {
  return new Headers(fetched.mock.lastCall?.[1]?.headers).get("X-Muxel-Key");
}

test("the key goes with every request once there is one", async () => {
  await ask("/api/session");
  expect(shown()).toBeNull();
  expect(live("w")).toBe("wss://desk:8722/w/w/live");
  keep({ key: "k1" });
  await ask("/api/sign-out", { method: "POST" });
  expect(shown()).toBe("k1");
  expect(live("w")).toBe("wss://desk:8722/w/w/live?key=k1");
  // Another tab signed in again.
  localStorage.setItem("muxel-key", "k2");
  await ask("/api/session");
  expect(shown()).toBe("k2");
  keep(null);
  await ask("/api/session");
  expect(shown()).toBeNull();
});

test("a browser without storage stays signed in until the page closes", async () => {
  const refuse = () => {
    throw new Error("denied");
  };
  vi.stubGlobal("localStorage", { getItem: refuse, setItem: refuse, removeItem: refuse });
  keep({ key: "k" });
  await ask("/api/session");
  expect(shown()).toBe("k");
});
