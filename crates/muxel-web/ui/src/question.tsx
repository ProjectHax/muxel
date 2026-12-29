import { useEffect, useState } from "preact/hooks";
import { t } from "./i18n";
import { Icon, IconButton } from "./parts";
import type { Offered } from "./proto";
import { byFinger, narrow } from "./screen";
import { connection, report } from "./session";
import { statuses } from "./store";
import type { PaneTerminal } from "./terminal";

/** A question that has just come up may be under a finger that was on its way elsewhere. */
const SETTLES = 400;
/** An agent that hasn't drawn anything else by now can be answered again. */
const ANSWERS = 1500;

/** What an agent asks, with buttons for its choices where there is no keyboard. */
export function QuestionCard({ pane, terminal }: { pane: string; terminal: PaneTerminal }) {
  const asked = statuses.value[pane]?.asked ?? null;
  const [away, setAway] = useState(false);
  const [settled, setSettled] = useState(false);
  /** What it looked like when it was answered. */
  const [answered, setAnswered] = useState("");
  const text = asked?.text;
  useEffect(() => {
    setAway(false);
    setSettled(false);
    const soon = setTimeout(() => setSettled(true), SETTLES);
    return () => clearTimeout(soon);
  }, [text]);
  useEffect(() => {
    if (!answered) return;
    const later = setTimeout(() => setAnswered(""), ANSWERS);
    return () => clearTimeout(later);
  }, [answered]);
  if (!asked || !(narrow.value || byFinger.value)) return null;
  if (away) {
    return (
      <button
        type="button"
        class="pointer-events-auto flex-none self-end rounded bg-primary px-3 py-2.5 text-xs text-primary-foreground shadow"
        onClick={() => setAway(false)}
      >
        {t("Show the choices")}
      </button>
    );
  }
  const looks = JSON.stringify(asked);
  const several = asked.choices.some(({ ticked }) => ticked !== null);
  const choose = (choice: number, { label, wantsWords }: Offered): void => {
    setAnswered(looks);
    // Only a tap may bring up a phone's keyboard.
    if (wantsWords) {
      setAway(true);
      terminal.focus();
    }
    connection.value
      ?.run({ name: "choose", pane, question: asked.text, choice, label })
      .catch((why) => {
        setAnswered("");
        report(why);
      });
  };
  return (
    <section
      class="pointer-events-auto flex min-h-0 flex-col rounded-lg border border-warning bg-secondary shadow-lg"
      aria-label={t("Question")}
    >
      <header class="flex flex-none items-center gap-2 pl-3 text-xs text-warning">
        <span class="min-w-0 flex-1 truncate">{t("Waiting for your answer")}</span>
        <IconButton
          icon="chevron-down.svg"
          label={t("Hide")}
          class="pointer-coarse:size-10"
          onClick={() => setAway(true)}
        />
      </header>
      <div class="min-h-0 space-y-1.5 overflow-y-auto overscroll-contain px-2 pb-2">
        <p class="max-h-40 overflow-y-auto px-1 pb-1 text-sm break-words whitespace-pre-wrap">
          {asked.text}
        </p>
        {asked.choices.map((offered, at) => (
          <button
            key={at}
            type="button"
            role={offered.ticked === null ? undefined : "checkbox"}
            aria-checked={offered.ticked ?? undefined}
            class={`flex w-full items-start gap-2.5 rounded border px-3 py-2.5 text-left disabled:opacity-60 ${several && offered.ticked === null ? "border-primary bg-primary text-center text-primary-foreground" : "border-border bg-background active:bg-muted"}`}
            disabled={!settled || answered === looks}
            onClick={() => choose(at, offered)}
          >
            {offered.ticked !== null && (
              <span
                class={`mt-0.5 grid size-4 flex-none place-items-center rounded-sm border border-foreground/60 text-xs ${offered.ticked ? "bg-primary text-primary-foreground" : ""}`}
              >
                {offered.ticked && <Icon name="check.svg" />}
              </span>
            )}
            <span class="min-w-0 flex-1 text-sm break-words">
              {offered.label}
              {offered.more && (
                <span class="block text-xs text-muted-foreground">{offered.more}</span>
              )}
            </span>
          </button>
        ))}
      </div>
    </section>
  );
}
