import { afterEach, expect, test } from "vitest";
import { speak, t } from "../src/i18n";

afterEach(() => speak({}));

test("what the page says is in muxel's language, or else in English", () => {
  speak({ "Close {name}": "{name} schließen" });
  expect(t("Close {name}", { name: "x" })).toBe("x schließen");
  expect(t("Split right")).toBe("Split right");
});

test("scripts/translate.py can find everything the page says", () => {
  const sources = import.meta.glob<string>("../src/**/*.{ts,tsx}", { query: "?raw", import: "default", eager: true });
  const wrong = Object.entries(sources).flatMap(([file, text]) =>
    [...text.matchAll(/(?<![\w.])t\(\s*([^\s])/g)]
      .filter(([, first]) => first !== '"')
      .map(({ index }) => `${file}: ${text.slice(index, index + 60)}`)
      // Where it is made.
      .filter((found) => !found.startsWith("../src/i18n.ts")),
  );
  expect(Object.keys(sources).length).toBeGreaterThan(50);
  expect(wrong).toEqual([]);
});
