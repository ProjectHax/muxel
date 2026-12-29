// Questions to muxel over plain requests: about what is too large for the live
// connection, or is only wanted now and then.

import { useEffect, useRef, useState } from "preact/hooks";
import { ask } from "./ask";
import { t } from "./i18n";
import type { Ask, Refusal, Sound, Told } from "./proto";
import { connection, touched } from "./session";

export type AnswerTo<Q extends Ask> = Extract<Told, { about: Q["about"] }>;

/** A file, by the pane that has it or by where it is. */
export type FileAt = { pane: string } | { chat: string; path: string } | { project: string; path: string } | { worktree: string; path: string };

function url(what: string, query: Record<string, string> = {}): string {
  const live = connection.value;
  if (!live) throw new Error(t("Not connected to muxel"));
  const browser = live.browser.value;
  const all = new URLSearchParams(browser ? { ...query, browser } : query);
  return `/w/${live.workspace}/${what}?${all}`;
}

/** Rejects with a reason to show unless it went well. */
export async function answerOf(asked: Promise<Response>): Promise<Response> {
  const answer = await asked.catch(() => {
    throw new Error(t("muxel can't be reached"));
  });
  if (answer.ok || answer.status === 304) return answer;
  if (answer.status === 413) throw new Error(t("That is too large to send"));
  // Only muxel's own refusals say why.
  const refusal = answer.status === 422 ? ((await answer.json()) as Refusal) : null;
  throw new Error(refusal?.why ?? t("muxel can't be reached"));
}

async function send(question: Ask, tag: string | null): Promise<Response> {
  const headers = new Headers({ "Content-Type": "application/json" });
  if (tag) headers.set("If-None-Match", tag);
  return answerOf(ask(url("ask"), { method: "POST", headers, body: JSON.stringify(question) }));
}

/** Rejects with a reason to show. */
export async function look<Q extends Ask>(question: Q): Promise<AnswerTo<Q>> {
  return (await (await send(question, null)).json()) as AnswerTo<Q>;
}

/** The same, or `null` for the answer that `tag` was with. */
export async function lookAgain<Q extends Ask>(
  question: Q,
  tag: string | null,
): Promise<{ told: AnswerTo<Q>; tag: string | null } | null> {
  const answer = await send(question, tag);
  if (answer.status === 304) return null;
  return { told: (await answer.json()) as AnswerTo<Q>, tag: answer.headers.get("ETag") };
}

export async function fetchFile(at: FileAt): Promise<Blob> {
  return (await answerOf(ask(url("file", { ...at })))).blob();
}

export async function upload(
  to: { pane: string } | { project: string; folder: string } | { chat: string },
  name: string,
  data: Blob,
): Promise<void> {
  await answerOf(ask(url("upload", { ...to, name }), { method: "POST", body: data }));
}

/** What one of muxel's alerts sounds like. */
export const fetchSound = async (sound: Sound): Promise<Blob> => (await answerOf(ask(url(`sound/${sound}`)))).blob();

/** `text` in muxel's voice. */
export const fetchSpeech = async (text: string): Promise<Blob> =>
  (await answerOf(ask(url("speech"), { method: "POST", body: text }))).blob();

/** What was said, in words. For a pane muxel types them itself, and there are none here. */
export const dictate = async (said: Blob, pane: string | null): Promise<string> =>
  (await answerOf(ask(url("dictate", pane === null ? {} : { pane }), { method: "POST", body: said }))).text();

export interface Seen<Q extends Ask> {
  told: AnswerTo<Q> | null;
  /** Why the last try to read it failed. */
  why: string | null;
}

/**
 * The answer to a question for as long as it is on the page. It is asked again after
 * something was done to files here and, with `every`, after so many milliseconds.
 */
export function useLook<Q extends Ask>(question: Q | null, every: number | null = null): Seen<Q> {
  const wanted = question && JSON.stringify(question);
  const [seen, setSeen] = useState<(Seen<Q> & { wanted: string }) | null>(null);
  const last = useRef<{ wanted: string; tag: string | null } | null>(null);
  const online = connection.value?.link.value === "open";
  useEffect(() => {
    if (!wanted || !online) return;
    let over = false;
    let asking = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = async (): Promise<void> => {
      clearTimeout(timer);
      if (asking || document.visibilityState !== "visible") return;
      asking = true;
      try {
        const tag = last.current?.wanted === wanted ? last.current.tag : null;
        const answer = await send(JSON.parse(wanted) as Q, tag);
        const told = answer.status === 304 ? null : ((await answer.json()) as AnswerTo<Q>);
        if (over) return;
        if (told) {
          last.current = { wanted, tag: answer.headers.get("ETag") };
          setSeen({ wanted, told, why: null });
        } else {
          setSeen((before) => (before?.why ? { ...before, why: null } : before));
        }
      } catch (error) {
        const why = error instanceof Error ? error.message : String(error);
        if (over) return;
        setSeen((before) => ({ wanted, told: before?.wanted === wanted ? before.told : null, why }));
      } finally {
        asking = false;
        if (every && !over) timer = setTimeout(() => void read(), every);
      }
    };
    void read();
    const back = (): void => void read();
    document.addEventListener("visibilitychange", back);
    return () => {
      over = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, [wanted, online, touched.value, every]);
  return seen && seen.wanted === wanted ? seen : { told: null, why: null };
}

/** The address of a file's bytes in this page, until it is no longer shown. */
export function useFile(at: FileAt | null, type: string, version: string | null = null) {
  const [file, setFile] = useState<{ address: string | null; why: string | null }>({ address: null, why: null });
  const wanted = at && JSON.stringify(at);
  useEffect(() => {
    if (!wanted) return;
    let over = false;
    let address: string | null = null;
    fetchFile(JSON.parse(wanted) as FileAt)
      .then((bytes) => {
        if (over) return;
        // The type is ours to say: the page would run a file that calls itself one.
        address = URL.createObjectURL(new Blob([bytes], { type }));
        setFile({ address, why: null });
      })
      .catch((error: Error) => over || setFile({ address: null, why: error.message }));
    return () => {
      over = true;
      if (address) URL.revokeObjectURL(address);
    };
  }, [wanted, type, version]);
  return file;
}
