// The desktop's colours, as the CSS variables that style.css builds on.

import type { ITheme } from "@xterm/xterm";
import type { Theme } from "./proto";

const SAVED = "muxel-theme";

export function apply(theme: Theme): void {
  const root = document.documentElement;
  for (const [name, value] of Object.entries(theme.colors)) {
    if (value) root.style.setProperty(`--mx-${name}`, value);
  }
  root.style.setProperty("--mx-terminal", theme.terminal.background);
  root.style.setProperty("--mx-selection", theme.terminal.selection);
  root.style.setProperty("--mx-mono", `"${theme.monoFont.replaceAll('"', "")}"`);
  theme.terminal.ansi.forEach((color, index) => root.style.setProperty(`--mx-ansi-${index}`, color));
  root.style.colorScheme = theme.dark ? "dark" : "light";
  let bar = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]');
  if (!bar) {
    bar = document.createElement("meta");
    bar.name = "theme-color";
    document.head.append(bar);
  }
  bar.content = theme.colors["title-bar"] ?? theme.terminal.background;
}

/** So that the page doesn't start in the wrong colours next time. */
export function remember(theme: Theme): void {
  try {
    localStorage.setItem(SAVED, JSON.stringify(theme));
  } catch {
    // Private windows may have nowhere to keep it.
  }
}

export function applyRemembered(): void {
  try {
    const saved = localStorage.getItem(SAVED);
    if (saved) apply(JSON.parse(saved) as Theme);
  } catch {
    // Kept by another version. The next connection replaces it.
  }
}

const ANSI = [
  "black",
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  "white",
  "brightBlack",
  "brightRed",
  "brightGreen",
  "brightYellow",
  "brightBlue",
  "brightMagenta",
  "brightCyan",
  "brightWhite",
] as const satisfies readonly (keyof ITheme)[];

export function terminalTheme({ terminal }: Theme): ITheme {
  const colors: ITheme = {
    background: terminal.background,
    foreground: terminal.foreground,
    cursor: terminal.cursor,
    cursorAccent: terminal.background,
    selectionBackground: terminal.selection,
  };
  ANSI.forEach((name, index) => {
    const color = terminal.ansi[index];
    if (color) colors[name] = color;
  });
  return colors;
}
