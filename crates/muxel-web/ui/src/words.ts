// muxel's language, from the muxel that serves the page.

import { speak } from "./i18n";

/** Before anything is shown. Without an answer the page is in English. */
export async function loadWords(): Promise<void> {
  try {
    const answer = await fetch("/words.json");
    if (!answer.ok) return;
    const { lang, words } = (await answer.json()) as { lang: string; words: Record<string, string> };
    speak(words);
    document.documentElement.lang = lang;
  } catch {
    // The page then says that muxel can't be reached, in English.
  }
}
