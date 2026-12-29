let words: Record<string, string> = {};

/** From now on, say what these have for the English. */
export function speak(theirs: Record<string, string>): void {
  words = theirs;
}

/**
 * Text the user reads. Always a literal, so that scripts/translate.py finds it. `{name}` in
 * it stands for the value with that name.
 */
export function t(text: string, values: Record<string, string> = {}): string {
  return (words[text] ?? text).replace(/\{(\w+)\}/g, (whole, name: string) => values[name] ?? whole);
}
