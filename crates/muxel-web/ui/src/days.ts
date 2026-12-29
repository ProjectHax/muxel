// Days and times as the logs show them.

import { t } from "./i18n";

const DAY = 86_400;

/** This day here, as the logs keep it: as if it were one in UTC. */
export function today(now: Date = new Date()): number {
  const local = now.getTime() / 1000 - now.getTimezoneOffset() * 60;
  return Math.floor(local / DAY) * DAY;
}

/** A day in a log, as `2026-12-01`. */
export const dateOf = (day: number): string => new Date(day * 1000).toISOString().slice(0, 10);

export function headingOf(day: number, now: number = today()): string {
  if (day === now) return t("Today");
  if (day === now - DAY) return t("Yesterday");
  return dateOf(day);
}

/** Entries by day, the newest first. In a log the newest is last. */
export function byDay<T>(entries: T[], dayOf: (entry: T) => number): [number, T[]][] {
  const days = new Map<number, T[]>();
  for (const entry of entries.toReversed()) {
    const day = Math.floor(dayOf(entry) / DAY) * DAY;
    const there = days.get(day);
    if (there) there.push(entry);
    else days.set(day, [entry]);
  }
  return [...days].sort(([a], [b]) => b - a);
}

/** The time of something due, with its day unless that is today. */
export function clock(due: number, now: Date = new Date()): string {
  const at = new Date(due * 1000);
  const time = at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const days = Math.abs(due - now.getTime() / 1000) / DAY;
  if (at.toDateString() === now.toDateString()) return time;
  if (days < 6) return `${at.toLocaleDateString([], { weekday: "short" })} ${time}`;
  return `${at.toLocaleDateString()} ${time}`;
}

/** How far off something due is. */
export function farOff(due: number, now: number = Date.now() / 1000): string {
  const away = due - now;
  if (away <= 0) return away > -60 ? t("due now") : t("overdue");
  const minutes = Math.ceil(away / 60);
  if (minutes < 60) return t("in {n} min", { n: String(minutes) });
  if (minutes < 48 * 60) return t("in {n} h", { n: String(Math.round(minutes / 60)) });
  return t("in {n} d", { n: String(Math.round(minutes / 1440)) });
}

/** How long ago something was used, as a heading for all from then. */
export function ageOf(at: number, now: Date = new Date()): string {
  const then = today(new Date(at * 1000));
  const days = (today(now) - then) / DAY;
  if (days <= 0) return t("Today");
  if (days === 1) return t("Yesterday");
  if (days <= 7) return t("Previous 7 days");
  if (days <= 30) return t("Previous 30 days");
  return t("Older");
}

/** How long ago something was, given in seconds since 1970. */
export function agoOf(at: number, now: number = Date.now() / 1000): string {
  const minutes = (now - at) / 60;
  const n = (value: number): { n: string } => ({ n: String(Math.floor(value)) });
  if (minutes < 1.5) return t("just now");
  if (minutes < 60) return t("{n}m ago", n(minutes));
  if (minutes < 24 * 60) return t("{n}h ago", n(minutes / 60));
  return t("{n}d ago", n(minutes / 1440));
}
