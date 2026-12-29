import "@xterm/xterm/css/xterm.css";
import "./style.css";
import { effect } from "@preact/signals";
import { render } from "preact";
import { App } from "./app";
import { theme } from "./store";
import { apply, applyRemembered, remember } from "./theme";

applyRemembered();
effect(() => {
  if (!theme.value) return;
  apply(theme.value);
  remember(theme.value);
});

const root = document.getElementById("app");
if (root) render(<App />, root);
