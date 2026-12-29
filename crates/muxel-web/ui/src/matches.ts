/** Every word has to be there, in any order. */
export function matches(item: { label: string; mark?: string }, typed: string): boolean {
  const text = `${item.label} ${item.mark ?? ""}`.toLowerCase();
  return typed
    .toLowerCase()
    .split(/\s+/)
    .every((word) => text.includes(word));
}
