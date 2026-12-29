/**
 * Text the user reads. Always a literal, so that scripts/translate.py finds it. `{name}` in
 * it stands for the value with that name.
 */
export function t(text: string, values: Record<string, string> = {}): string {
  return text.replace(/\{(\w+)\}/g, (whole, name: string) => values[name] ?? whole);
}
