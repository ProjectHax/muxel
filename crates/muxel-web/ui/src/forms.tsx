// The parts of a form: groups of rows, and what is in a row.

import { type ComponentChildren, createContext } from "preact";
import { useContext, useId, useState } from "preact/hooks";
import { t } from "./i18n";

/** The id that ties a row's label to its control. */
const Labelled = createContext<string | undefined>(undefined);

export function Group({ title, children }: { title?: string; children: ComponentChildren }) {
  return (
    <section class="space-y-1.5">
      {title && <h3 class="px-1 text-xs font-semibold text-muted-foreground">{title}</h3>}
      <div class="divide-y divide-border rounded-md border border-border bg-secondary">{children}</div>
    </section>
  );
}

export function Row(props: {
  label: string;
  desc?: ComponentChildren;
  /** Something wrong with what is in it. */
  warn?: string | null;
  /** The control goes below the label, in the row's whole width. */
  stacked?: boolean;
  children?: ComponentChildren;
}) {
  const id = useId();
  const { label, desc, warn, stacked, children } = props;
  // Beside each other only where the row has the room, however wide the page is.
  return (
    <div class="@container">
      <div
        class={`flex flex-col gap-2 px-3 py-2.5 ${stacked ? "" : "@lg:flex-row @lg:items-center @lg:justify-between @lg:gap-4"}`}
      >
        <div class="min-w-0">
          <label for={id}>{label}</label>
          {desc && <p class="mt-0.5 text-xs text-muted-foreground">{desc}</p>}
          {warn && (
            <p class="mt-0.5 text-xs text-warning" role="alert">
              {warn}
            </p>
          )}
        </div>
        <Labelled.Provider value={id}>
          <div class={stacked ? "" : "flex min-w-0 flex-none items-center gap-2 @lg:w-72 @lg:justify-end"}>{children}</div>
        </Labelled.Provider>
      </div>
    </div>
  );
}

const box =
  "min-w-0 w-full rounded border border-border bg-background px-2 py-1.5 placeholder:text-muted-foreground/70 disabled:opacity-60 pointer-coarse:text-base";

const focusOn = (field: HTMLElement | null): void => field?.focus();

export function TextField(props: {
  value: string;
  set(value: string): void;
  hint?: string;
  secret?: boolean;
  disabled?: boolean;
  label?: string;
  /** Typing goes here once it is shown. */
  focus?: boolean;
}) {
  const all = {
    ref: props.focus ? focusOn : undefined,
    id: useContext(Labelled),
    "aria-label": props.label,
    class: box,
    placeholder: props.hint,
    disabled: props.disabled,
    value: props.value,
    onInput: ({ currentTarget }: { currentTarget: HTMLInputElement }) => props.set(currentTarget.value),
  };
  return props.secret ? (
    <input {...all} type="password" autocomplete="new-password" />
  ) : (
    <input {...all} type="text" autocomplete="off" autocapitalize="off" spellcheck={false} />
  );
}

export function TextArea(props: {
  value: string;
  set(value: string): void;
  hint?: string;
  rows?: number;
  /** For something other than prose. */
  code?: boolean;
}) {
  return (
    <textarea
      id={useContext(Labelled)}
      class={`${box} block resize-y ${props.code ? "font-mono text-xs" : ""}`}
      rows={props.rows ?? 6}
      placeholder={props.hint}
      spellcheck={!props.code}
      value={props.value}
      onInput={({ currentTarget }) => props.set(currentTarget.value)}
    />
  );
}

/**
 * Text for a value that isn't one. While it is typed it may say something that the value
 * can't, such as a line that has only begun. It then stays as typed.
 */
export function useTyped<T>(value: T, show: (value: T) => string, read: (text: string) => T, set: (value: T) => void) {
  const [typed, setTyped] = useState(() => show(value));
  const text = show(read(typed)) === show(value) ? typed : show(value);
  return {
    value: text,
    set(text: string): void {
      setTyped(text);
      set(read(text));
    },
  };
}

export function NumberField(props: {
  value: number | null;
  set(value: number | null): void;
  most: number;
  hint?: string;
  label?: string;
}) {
  const typed = useTyped(
    props.value,
    (value) => (value === null ? "" : String(value)),
    (text) => {
      const digits = text.replace(/\D/g, "");
      return digits ? Math.min(Number(digits), props.most) : null;
    },
    props.set,
  );
  return (
    <input
      id={useContext(Labelled)}
      aria-label={props.label}
      class={`${box} max-w-28`}
      inputMode="numeric"
      autocomplete="off"
      placeholder={props.hint}
      value={typed.value}
      onInput={({ currentTarget }) => typed.set(currentTarget.value)}
    />
  );
}

export function Switch(props: { on: boolean; set(on: boolean): void; disabled?: boolean; label?: string }) {
  return (
    <button
      id={useContext(Labelled)}
      type="button"
      role="switch"
      aria-checked={props.on}
      aria-label={props.label}
      disabled={props.disabled}
      class={`relative h-5 w-9 flex-none rounded-full transition-colors disabled:opacity-50 pointer-coarse:h-7 pointer-coarse:w-12 ${props.on ? "bg-primary" : "bg-muted-foreground/40"}`}
      onClick={() => props.set(!props.on)}
    >
      <span
        class={`absolute inset-y-0.5 aspect-square rounded-full bg-background transition-[left] ${props.on ? "left-[calc(100%-1.125rem)] pointer-coarse:left-[calc(100%-1.625rem)]" : "left-0.5"}`}
      />
    </button>
  );
}

/** A few choices next to each other. */
export function Segments<T extends string>(props: { value: T; options: [T, string][]; set(value: T): void }) {
  return (
    <div class="flex max-w-full flex-wrap gap-0.5 rounded border border-border bg-background p-0.5" role="radiogroup">
      {props.options.map(([value, label]) => (
        <button
          key={value}
          type="button"
          role="radio"
          aria-checked={value === props.value}
          class={`flex-1 rounded px-2.5 py-1 whitespace-nowrap pointer-coarse:py-2 ${value === props.value ? "bg-muted" : "text-muted-foreground hover:text-foreground"}`}
          onClick={() => value !== props.value && props.set(value)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

/** One of a list that may be long. What isn't in the list any more shows as `missing`. */
export function Select(props: {
  value: string | null;
  options: [string, string][];
  set(value: string | null): void;
  /** What choosing nothing is called, where that can be. */
  none?: string;
  missing?: string;
  label?: string;
}) {
  const { value, options, none } = props;
  const known = value === null ? none !== undefined : options.some(([id]) => id === value);
  return (
    <select
      id={useContext(Labelled)}
      aria-label={props.label}
      class={box}
      value={value ?? ""}
      onChange={({ currentTarget }) => props.set(currentTarget.value || null)}
    >
      {!known && (
        <option value={value ?? ""} disabled>
          {value === null ? t("Choose…") : (props.missing ?? t("missing"))}
        </option>
      )}
      {none !== undefined && <option value="">{none}</option>}
      {options.map(([id, label]) => (
        <option key={id} value={id}>
          {label}
        </option>
      ))}
    </select>
  );
}

export function Stepper(props: { value: number; least?: number; most: number; set(value: number): void }) {
  const { value, least = 0, most, set } = props;
  const step = (label: string, sign: string, to: number) => (
    <button
      type="button"
      aria-label={label}
      disabled={to < least || to > most}
      class="size-7 rounded border border-border bg-background enabled:hover:bg-muted disabled:opacity-40 pointer-coarse:size-10"
      onClick={() => set(to)}
    >
      {sign}
    </button>
  );
  return (
    <div class="flex items-center gap-2">
      {step(t("Less"), "−", value - 1)}
      <output id={useContext(Labelled)} class="min-w-6 text-center tabular-nums">
        {value}
      </output>
      {step(t("More"), "+", value + 1)}
    </div>
  );
}

export function Check(props: { on: boolean; set(on: boolean): void; disabled?: boolean; children: ComponentChildren }) {
  return (
    <label class="flex items-start gap-2 py-0.5 pointer-coarse:py-2">
      <input
        type="checkbox"
        class="mt-0.5 size-4 flex-none accent-primary"
        checked={props.on}
        disabled={props.disabled}
        onChange={({ currentTarget }) => props.set(currentTarget.checked)}
      />
      <span class="min-w-0">{props.children}</span>
    </label>
  );
}
