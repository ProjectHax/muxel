import type { ComponentChildren } from "preact";
import { t } from "./i18n";
import { typingIn } from "./panes";
import { Icon } from "./parts";
import type { Key } from "./proto";
import { held, press, report, run } from "./session";
import { pickFiles } from "./upload";
import { toggleDictation } from "./dictation";
import { MicIcon, micLabel } from "./voice-buttons";

/** The keys that a phone's keyboard hasn't got. */
export function KeyBar({ pane }: { pane: string }) {
  const { ctrl, alt } = held.value;
  const key = (label: ComponentChildren, name: string, pressed: Partial<Key> & { key: string }) => (
    <BarKey label={name} onPress={() => press(pane, pressed)}>
      {label}
    </BarKey>
  );
  return (
    <div
      class="flex flex-none gap-1 overflow-x-auto border-t border-border bg-title-bar p-1 [scrollbar-width:none]"
      role="toolbar"
      aria-label={t("Terminal keys")}
    >
      {key("esc", t("Escape"), { key: "escape" })}
      {key("tab", t("Tab"), { key: "tab" })}
      {key("⇧tab", t("Shift+Tab"), { key: "tab", shift: true })}
      <BarKey label={t("Control")} on={ctrl} onPress={() => (held.value = { ctrl: !ctrl, alt })}>
        ctrl
      </BarKey>
      <BarKey label={t("Alt")} on={alt} onPress={() => (held.value = { ctrl, alt: !alt })}>
        alt
      </BarKey>
      {key("←", t("Left"), { key: "left" })}
      {key("↓", t("Down"), { key: "down" })}
      {key("↑", t("Up"), { key: "up" })}
      {key("→", t("Right"), { key: "right" })}
      {key("⏎", t("Enter"), { key: "enter" })}
      {key("^C", t("Interrupt"), { key: "c", ctrl: true })}
      <BarKey label={t("Paste")} onPress={() => paste(pane)}>
        {t("paste")}
      </BarKey>
      <BarKey label={micLabel()} onPress={() => toggleDictation({ pane })}>
        <MicIcon />
      </BarKey>
      <BarKey label={t("Attach files")} onPress={() => pickFiles({ pane })}>
        <Icon name="paperclip.svg" />
      </BarKey>
      {key("pgup", t("Page Up"), { key: "pageup" })}
      {key("pgdn", t("Page Down"), { key: "pagedown" })}
    </div>
  );
}

function BarKey(props: {
  label: string;
  on?: boolean;
  onPress(): void;
  children: ComponentChildren;
}) {
  return (
    <button
      type="button"
      aria-label={props.label}
      aria-pressed={props.on}
      class={`h-10 min-w-11 flex-none rounded px-2.5 text-sm ${props.on ? "bg-primary text-primary-foreground" : "bg-muted active:bg-border"}`}
      // Taking the focus would put the keyboard away.
      onPointerDown={(event) => event.preventDefault()}
      onClick={() => {
        typingIn.value?.takeSize();
        props.onPress();
      }}
    >
      {props.children}
    </button>
  );
}

function paste(pane: string): void {
  // Browsers only allow this over HTTPS or on this computer.
  if (!navigator.clipboard) {
    report(t("Your browser only lets muxel read the clipboard over HTTPS"));
    return;
  }
  navigator.clipboard
    .readText()
    .then((text) => text && run({ name: "paste", pane, text }))
    .catch(report);
}
