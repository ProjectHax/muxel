import { expect, test } from "vitest";
import { agoOf, byDay, dateOf, farOff, headingOf } from "../src/days";

const DAY = 86_400;

test("entries are by day, the newest first", () => {
  const entries = [1, DAY + 5, DAY + 9, 3 * DAY].map((at) => ({ at }));
  const days = byDay(entries, ({ at }) => at);
  expect(days.map(([day]) => day / DAY)).toEqual([3, 1, 0]);
  expect(days[1]?.[1].map(({ at }) => at)).toEqual([DAY + 9, DAY + 5]);
});

test("a day has a name when it is near", () => {
  const now = 20_000 * DAY;
  expect(headingOf(now, now)).toBe("Today");
  expect(headingOf(now - DAY, now)).toBe("Yesterday");
  expect(headingOf(now - 2 * DAY, now)).toBe(dateOf(now - 2 * DAY));
  expect(dateOf(0)).toBe("1970-01-01");
});

test("how far off or how long ago something is", () => {
  expect(farOff(1000, 1030)).toBe("due now");
  expect(farOff(1000, 2000)).toBe("overdue");
  expect(farOff(1061, 1000)).toBe("in 2 min");
  expect(farOff(1000 + 5 * 3600, 1000)).toBe("in 5 h");
  expect(farOff(1000 + 3 * DAY, 1000)).toBe("in 3 d");
  expect(agoOf(1000, 1060)).toBe("just now");
  expect(agoOf(1000, 1000 + 119)).toBe("1m ago");
  expect(agoOf(1000, 1000 + 7200)).toBe("2h ago");
  expect(agoOf(1000, 1000 + 2.5 * DAY)).toBe("2d ago");
});
