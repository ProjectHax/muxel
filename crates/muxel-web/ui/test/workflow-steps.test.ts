import { expect, test } from "vitest";
import type { CommandSlot, CommandStep, ReviewStep, Workflow } from "../src/proto";
import {
  chainable,
  EVERY_DAY,
  isOn,
  keyOf,
  movedCommand,
  movedReview,
  stepsOf,
  toggleDay,
  WEEKDAYS,
  withCommand,
  withoutReview,
  withSlot,
  withTime,
} from "../src/workflow-steps";

const agent = { preset_id: null, auto_mode_presses: 0 };
const review = (id: string): ReviewStep => ({ id, name: id, agent, prompt: "look" });
const before = (id: string): CommandSlot =>
  id === "author" || id === "end" ? { kind: id } : { kind: "review", id };
const command = (id: string, slot: string): CommandStep => ({
  id,
  name: id,
  command: "make",
  before: before(slot),
  timeout_minutes: 10,
  stop_on_failure: false,
});
const workflow = (id: string, more: Partial<Workflow> = {}): Workflow => ({
  id,
  name: id,
  project_id: "p",
  project_name: "p",
  prompt: "do it",
  author: agent,
  reviews: [review("r1"), review("r2")],
  max_fix_rounds: 2,
  isolation: "worktree",
  schedule: { trigger: { kind: "manual" }, days: EVERY_DAY },
  only_when_changed: false,
  max_runs_per_day: 0,
  step_timeout_minutes: 60,
  keep_panes: false,
  on_pass: "nothing",
  task_on_changes: false,
  enabled: false,
  ...more,
});
const order = (of: Workflow): string[] => stepsOf(of).map(keyOf);

test("steps are in the order a run does them", () => {
  const commands = [command("z", "end"), command("lost", "gone"), command("b", "r2"), command("a", "author")];
  expect(order(workflow("w", { commands }))).toEqual(["a", "author", "r1", "b", "r2", "z", "lost"]);
});

test("a review that goes leaves its commands to the next step", () => {
  const w = workflow("w", { commands: [command("two", "r2"), command("one", "r1"), command("end", "end")] });
  const once = { ...w, ...withoutReview(w, "r1") };
  expect(order(once)).toEqual(["author", "one", "two", "r2", "end"]);
  expect(order({ ...once, ...withoutReview(once, "r2") })).toEqual(["author", "one", "two", "end"]);
  expect(withoutReview(workflow("w"), "r1").commands).toBeUndefined();
});

test("steps move past those next to them", () => {
  expect(movedReview([review("r1"), review("r2")], "r2", -1).map(({ id }) => id)).toEqual(["r2", "r1"]);
  expect(movedReview([review("r1"), review("r2")], "r2", 1).map(({ id }) => id)).toEqual(["r1", "r2"]);
  const commands = [command("a", "end"), command("x", "author"), command("b", "end")];
  expect(movedCommand(commands, "a", 1).map(({ id }) => id)).toEqual(["b", "x", "a"]);
  expect(movedCommand(commands, "x", 1)).toEqual(commands);
  expect(withSlot(commands, "a", before("author")).map(({ id }) => id)).toEqual(["x", "b", "a"]);
});

test("a new command goes where the shown step is", () => {
  const w = workflow("w", { commands: [command("a", "r1"), command("b", "r1"), command("lost", "gone")] });
  const added = (beside: string): string[] => {
    const step = stepsOf(w).find((one) => keyOf(one) === beside);
    return order({ ...w, commands: withCommand(w, step ?? { kind: "author" }, "new") });
  };
  expect(added("author")).toEqual(["new", "author", "a", "b", "r1", "r2", "lost"]);
  expect(added("a")).toEqual(["author", "a", "new", "b", "r1", "r2", "lost"]);
  expect(added("r2")).toEqual(["author", "a", "b", "r1", "new", "r2", "lost"]);
  expect(added("lost")).toEqual(["author", "a", "b", "r1", "r2", "new", "lost"]);
});

test("days turn on and off, and one stays", () => {
  const noMonday = toggleDay(EVERY_DAY, 0);
  expect(isOn(noMonday, 0)).toBe(false);
  expect(isOn(noMonday, 6)).toBe(true);
  expect(toggleDay(noMonday, 0)).toBe(EVERY_DAY);
  expect(toggleDay(0b100, 2)).toBe(0b100);
  expect(toggleDay(WEEKDAYS, 5)).toBe(0b11_1111);
});

test("times are sorted, and there once", () => {
  const nine = { hour: 9, minute: 0 };
  const times = withTime(withTime([nine], { hour: 8, minute: 30 }), nine);
  expect(times).toEqual([{ hour: 8, minute: 30 }, nine]);
});

test("a workflow can't run after one that runs because of it", () => {
  const after = (id: string): Partial<Workflow> => ({ after: { workflow_id: id, when: "finished" } });
  const [a, b, c, d] = [workflow("a"), workflow("b", after("a")), workflow("c", after("b")), workflow("d", after("gone"))];
  const all = [a, b, c, d] as Workflow[];
  expect(chainable(a as Workflow, all).map(({ id }) => id)).toEqual(["d"]);
  expect(chainable(d as Workflow, all).map(({ id }) => id)).toEqual(["a", "b", "c"]);
});
