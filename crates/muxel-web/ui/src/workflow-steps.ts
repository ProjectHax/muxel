// What editing a workflow does to its steps, days and links.

import type { CommandSlot, CommandStep, ReviewStep, TimeOfDay, Workflow } from "./proto";

export const MOST_REVIEWS = 5;
export const MOST_COMMANDS = 10;

export type Step =
  | { kind: "author" }
  | { kind: "review"; review: ReviewStep; index: number }
  | { kind: "command"; command: CommandStep };

export function keyOf(step: Step): string {
  if (step.kind === "author") return "author";
  return step.kind === "review" ? step.review.id : step.command.id;
}

const slotKey = (slot: CommandSlot): string => (slot.kind === "review" ? slot.id : slot.kind);

/**
 * Every step in the order a run does them. A command before a review that is gone
 * doesn't run, and comes last.
 */
export function stepsOf({ reviews, commands = [] }: Workflow): Step[] {
  const before = (slot: string): Step[] =>
    commands.filter((one) => slotKey(one.before) === slot).map((command) => ({ kind: "command", command }));
  const known = new Set(["author", "end", ...reviews.map(({ id }) => id)]);
  return [
    ...before("author"),
    { kind: "author" },
    ...reviews.flatMap((review, index): Step[] => [...before(review.id), { kind: "review", review, index }]),
    ...before("end"),
    ...commands.filter((one) => !known.has(slotKey(one.before))).map((command): Step => ({ kind: "command", command })),
  ];
}

type Steps = Pick<Workflow, "reviews" | "commands">;

/** The saved form has no list where there are none. */
const listed = (commands: CommandStep[]): CommandStep[] | undefined => (commands.length ? commands : undefined);

/** What ran before the review runs before the next one, or else at the end. */
export function withoutReview({ reviews, commands = [] }: Steps, id: string): Steps {
  const at = reviews.findIndex((review) => review.id === id);
  const next = reviews[at + 1];
  const slot: CommandSlot = next ? { kind: "review", id: next.id } : { kind: "end" };
  const moved = commands.filter((one) => slotKey(one.before) === id).map((one) => ({ ...one, before: slot }));
  const kept = commands.filter((one) => slotKey(one.before) !== id);
  // Ahead of those that are there, as it was.
  const first = kept.findIndex((one) => slotKey(one.before) === slotKey(slot));
  kept.splice(first < 0 ? kept.length : first, 0, ...moved);
  return { reviews: reviews.filter((review) => review.id !== id), commands: listed(kept) };
}

function swapped<T>(list: T[], one: number, two: number): T[] {
  const [a, b] = [list[one], list[two]];
  if (a === undefined || b === undefined) return list;
  return list.map((item, at) => (at === one ? b : at === two ? a : item));
}

export function movedReview(reviews: ReviewStep[], id: string, by: 1 | -1): ReviewStep[] {
  const at = reviews.findIndex((review) => review.id === id);
  return swapped(reviews, at, at + by);
}

/** Past the next one that runs at the same place. */
export function movedCommand(commands: CommandStep[], id: string, by: 1 | -1): CommandStep[] {
  const at = commands.findIndex((command) => command.id === id);
  const one = commands[at];
  if (!one) return commands;
  let to = at + by;
  for (let other = commands[to]; other && slotKey(other.before) !== slotKey(one.before); other = commands[to]) to += by;
  return swapped(commands, at, to);
}

/** A new command where `beside` is: before that step, or after it if it is a command. */
export function withCommand(workflow: Workflow, beside: Step, id: string): CommandStep[] {
  const commands = [...(workflow.commands ?? [])];
  let before: CommandSlot = { kind: "author" };
  let at = commands.length;
  if (beside.kind === "review") before = { kind: "review", id: beside.review.id };
  if (beside.kind === "command") {
    const slot = beside.command.before;
    const gone = slot.kind === "review" && !workflow.reviews.some(({ id }) => id === slot.id);
    before = gone ? { kind: "end" } : slot;
    at = commands.indexOf(beside.command) + 1;
  }
  commands.splice(at, 0, { id, name: "", command: "", before, timeout_minutes: 10, stop_on_failure: false });
  return commands;
}

/** Last among those at `slot`. */
export function withSlot(commands: CommandStep[], id: string, slot: CommandSlot): CommandStep[] {
  const one = commands.find((command) => command.id === id);
  return one ? [...commands.filter((command) => command !== one), { ...one, before: slot }] : commands;
}

export const withoutCommand = (commands: CommandStep[], id: string): CommandStep[] | undefined =>
  listed(commands.filter((command) => command.id !== id));

const WEEK = 0b111_1111;
export const WEEKDAYS = 0b001_1111;
/** No day at all is saved for every day. */
export const EVERY_DAY = 0;

export const isEveryDay = (days: number): boolean => (days & WEEK) === 0 || (days & WEEK) === WEEK;
/** Whether it runs on `day`; 0 is Monday. */
export const isOn = (days: number, day: number): boolean => isEveryDay(days) || ((days >> day) & 1) === 1;

/** The last day stays on. */
export function toggleDay(days: number, day: number): number {
  const now = (isEveryDay(days) ? WEEK : days & WEEK) ^ (1 << day);
  if (now === 0) return days;
  return now === WEEK ? EVERY_DAY : now;
}

export function withTime(times: TimeOfDay[], time: TimeOfDay): TimeOfDay[] {
  const minutes = ({ hour, minute }: TimeOfDay): number => hour * 60 + minute;
  const others = times.filter((one) => minutes(one) !== minutes(time));
  return [...others, time].sort((one, two) => minutes(one) - minutes(two));
}

/** The workflows that `workflow` can run after: not one that runs because of it. */
export function chainable(workflow: Workflow, all: Workflow[]): Workflow[] {
  const leadsBack = (from: Workflow): boolean => {
    const seen = new Set<string>();
    let at: Workflow | undefined = from;
    while (at && !seen.has(at.id)) {
      if (at.id === workflow.id) return true;
      seen.add(at.id);
      const next: string | undefined = at.after?.workflow_id;
      at = next === workflow.id ? workflow : all.find((one) => one.id === next);
    }
    return false;
  };
  return all.filter((one) => !leadsBack(one));
}
