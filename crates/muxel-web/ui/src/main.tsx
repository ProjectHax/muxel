import "@xterm/xterm/css/xterm.css";
import "./style.css";
import { effect } from "@preact/signals";
import { render } from "preact";
import { theme } from "./store";
import { apply, applyRemembered, remember } from "./theme";
import { loadWords } from "./words";

applyRemembered();
effect(() => {
  if (!theme.value) return;
  apply(theme.value);
  remember(theme.value);
});

// Some of the page says things as soon as it is there.
await loadWords();
const { App } = await import("./app");
const root = document.getElementById("app");
if (root) render(<App />, root);
