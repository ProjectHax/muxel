import { signal } from "@preact/signals";
import { useLayoutEffect, useRef } from "preact/hooks";
import { t } from "./i18n";
import { typingIn } from "./panes";
import { Icon } from "./parts";
import type { Pane } from "./proto";
import { run } from "./session";

/** What was typed for a pane and isn't sent yet. */
const unsent = signal<Record<string, string>>({});
const keep = (pane: string, text: string): void => void (unsent.value = { ...unsent.value, [pane]: text });

/** A field to write in as in any other app, with what a phone's keyboard can do in one. */
export function Composer({ pane: { id, title, icon } }: { pane: Pane }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const text = unsent.value[id] ?? "";
  useLayoutEffect(() => {
    // Safari can't make it as tall as its text by itself yet.
    const box = field.current;
    if (!box) return;
    box.style.height = "auto";
    box.style.height = `${box.scrollHeight + 2}px`;
  }, [text]);
  // Words for an agent are corrected, and commands are not.
  const prose = icon.startsWith("agent-") || icon.startsWith("bot") ? "on" : "off";
  const send = (): void => {
    if (!text.trim()) return;
    typingIn.value?.toEnd();
    keep(id, "");
    // It comes back if it couldn't be sent, unless something else has been typed.
    run({ name: "broadcast", panes: [id], text }, undefined, () => unsent.value[id] || keep(id, text));
  };
  return (
    <form
      class="flex flex-none items-end gap-1.5 bg-title-bar px-1.5 pb-1.5"
      onSubmit={(event) => {
        event.preventDefault();
        send();
      }}
    >
      <textarea
        ref={field}
        rows={1}
        class="max-h-32 min-h-10 min-w-0 flex-1 resize-none rounded-2xl border border-border bg-background px-3.5 py-1.5 leading-6 outline-none placeholder:text-muted-foreground/70 focus:border-primary"
        aria-label={t("Message to {name}", { name: title })}
        placeholder={t("Message to {name}", { name: title })}
        enterkeyhint="send"
        autocapitalize={prose === "on" ? "sentences" : "none"}
        autocorrect={prose}
        spellcheck={prose === "on"}
        autocomplete="off"
        value={text}
        onInput={({ currentTarget }) => keep(id, currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key !== "Enter" || event.shiftKey || event.isComposing) return;
          event.preventDefault();
          send();
        }}
      />
      <button
        type="submit"
        aria-label={t("Send")}
        disabled={!text.trim()}
        class="grid size-10 flex-none place-items-center rounded-full bg-primary text-lg text-primary-foreground disabled:opacity-40"
        // Taking the focus would put the keyboard away.
        onPointerDown={(event) => event.preventDefault()}
      >
        <Icon name="arrow-up.svg" />
      </button>
    </form>
  );
}
