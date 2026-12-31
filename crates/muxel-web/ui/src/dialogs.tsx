// The page's dialogs: what muxel asks, new names, and what to tell a task.

import { signal } from "@preact/signals";
import { Fragment } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { TextField } from "./forms";
import { t } from "./i18n";
import { cancelLabel, Dialog, DialogButton, dialog } from "./menu";
import type { Choice, Named, Question, Shared } from "./proto";
import { question, run } from "./session";
import { keysOpen, shortcutList } from "./shortcuts";

export function Dialogs() {
  return (
    <>
      {dialog.value}
      <Front />
    </>
  );
}

function Front() {
  const asked = question.value;
  if (asked) return <Asked key={asked.id} asked={asked} />;
  if (sure.value) return <AreYouSure what={sure.value} />;
  if (keysOpen.value) return <Keys />;
  const line = wanted.value;
  return line && <Line key={line.title} line={line} />;
}

function Keys() {
  const close = (): void => {
    keysOpen.value = false;
  };
  return (
    <Dialog title={t("Keyboard shortcuts")} cancel={close}>
      <p class="mb-2 text-xs text-muted-foreground">
        {t("They are the desktop's. Your browser may keep some for itself.")}
      </p>
      <dl class="grid max-h-[60vh] grid-cols-[1fr_auto] gap-x-4 gap-y-1 overflow-y-auto pr-2">
        {shortcutList().map(({ label, keys }) => (
          <Fragment key={label}>
            <dt class="truncate">{label}</dt>
            <dd class="font-mono text-xs text-muted-foreground">{keys}</dd>
          </Fragment>
        ))}
      </dl>
      <div class="mt-4 flex justify-end">
        <DialogButton onClick={close}>{t("Close")}</DialogButton>
      </div>
    </Dialog>
  );
}

function Asked({ asked }: { asked: Question }) {
  const [stopAsking, setStopAsking] = useState(false);
  const [password, setPassword] = useState("");
  const answer = (choice: Choice): void => {
    question.value = null;
    run({ name: "answer", id: asked.id, choice, stopAsking, typed: asked.password ? password : null });
  };
  return (
    <Dialog title={asked.title} cancel={() => answer("cancel")}>
      {asked.message && <p class="whitespace-pre-line text-muted-foreground">{asked.message}</p>}
      {asked.unsaved.length > 0 && (
        <div class="mt-2">
          <p>{t("Unsaved changes will be lost:")}</p>
          <ul class="mt-1 list-disc pl-5 text-muted-foreground">
            {asked.unsaved.map((name) => (
              <li key={name}>{name}</li>
            ))}
          </ul>
        </div>
      )}
      {asked.details.map(([label, value]) => (
        <p key={label} class="mt-2 text-xs">
          <span class="text-muted-foreground">{label}</span>
          <br />
          <code class="block max-h-60 overflow-y-auto break-words whitespace-pre-wrap">{value}</code>
        </p>
      ))}
      {asked.password && (
        <form
          class="mt-3"
          onSubmit={(event) => {
            event.preventDefault();
            if (password) answer("confirm");
          }}
        >
          <TextField secret label={t("Password")} hint={t("Password")} value={password} set={setPassword} />
        </form>
      )}
      {asked.offersStopAsking && (
        <label class="mt-3 flex items-center gap-2">
          <input
            type="checkbox"
            class="size-4 accent-primary"
            checked={stopAsking}
            onChange={({ currentTarget }) => setStopAsking(currentTarget.checked)}
          />
          {t("Don't ask again")}
        </label>
      )}
      <div class="mt-4 flex flex-wrap justify-end gap-2">
        <DialogButton onClick={() => answer("cancel")}>{cancelLabel()}</DialogButton>
        {asked.alternative && (
          <DialogButton onClick={() => answer("alternative")}>{asked.alternative}</DialogButton>
        )}
        <DialogButton
          kind={asked.destroys ? "danger" : "primary"}
          disabled={asked.password && !password}
          onClick={() => answer("confirm")}
        >
          {asked.confirm}
        </DialogButton>
      </div>
    </Dialog>
  );
}

/** Something to type in before going on. */
interface Wanted {
  title: string;
  value: string;
  hint?: string;
  several?: boolean;
  required?: boolean;
  go: string;
  /** Whom it is for: those chosen of them. */
  among?: { id: string; title: string }[];
  done(text: string, chosen: string[]): void;
}

const wanted = signal<Wanted | null>(null);

/** Have a line of text typed in, and go on with that. */
export const askFor = (what: Wanted): void => void (wanted.value = what);

function Line({ line }: { line: Wanted }) {
  const [text, setText] = useState(line.value);
  const field = useRef<HTMLInputElement & HTMLTextAreaElement>(null);
  useEffect(() => {
    field.current?.focus();
    field.current?.select();
  }, []);
  const close = (): void => {
    wanted.value = null;
  };
  const among = line.among ?? [];
  const [left, setLeft] = useState<string[]>([]);
  const chosen = among.map(({ id }) => id).filter((id) => !left.includes(id));
  const missing = Boolean(line.required && !text.trim());
  const send = (): void => {
    if (missing) {
      field.current?.focus();
      return;
    }
    if (line.among && !chosen.length) return;
    close();
    line.done(text, chosen);
  };
  const looks = "w-full rounded border border-border bg-background px-2 py-1.5 pointer-coarse:text-base";
  return (
    <Dialog title={line.title} cancel={close}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          send();
        }}
      >
        {line.several ? (
          <textarea
            ref={field}
            rows={5}
            class={looks}
            placeholder={line.hint}
            value={text}
            onInput={({ currentTarget }) => setText(currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || !(event.ctrlKey || event.metaKey)) return;
              event.preventDefault();
              send();
            }}
          />
        ) : (
          <input
            ref={field}
            class={looks}
            placeholder={line.hint}
            value={text}
            onInput={({ currentTarget }) => setText(currentTarget.value)}
          />
        )}
        {among.length > 0 && (
          <fieldset class="mt-3 max-h-48 overflow-y-auto">
            <legend class="mb-1 text-xs text-muted-foreground">{t("Send to")}</legend>
            {among.map(({ id, title }) => (
              <label key={id} class="flex items-center gap-2 py-0.5 pointer-coarse:py-2">
                <input
                  type="checkbox"
                  class="size-4 accent-primary"
                  checked={!left.includes(id)}
                  onChange={({ currentTarget: { checked } }) =>
                    setLeft((left) => (checked ? left.filter((one) => one !== id) : [...left, id]))
                  }
                />
                <span class="truncate">{title}</span>
              </label>
            ))}
          </fieldset>
        )}
        <div class="mt-3 flex justify-end gap-2">
          <DialogButton onClick={close}>{cancelLabel()}</DialogButton>
          <DialogButton kind="primary" submit disabled={missing}>
            {line.go}
          </DialogButton>
        </div>
      </form>
    </Dialog>
  );
}

/** Something the page itself asks before it goes on. */
interface Sure {
  title: string;
  text: string;
  go: string;
  done(): void;
}

const sure = signal<Sure | null>(null);
export const confirm = (what: Sure): void => void (sure.value = what);

function AreYouSure({ what }: { what: Sure }) {
  const close = (): void => void (sure.value = null);
  return (
    <Dialog title={what.title} cancel={close}>
      <p class="text-muted-foreground">{what.text}</p>
      <div class="mt-4 flex justify-end gap-2">
        <DialogButton onClick={close}>{cancelLabel()}</DialogButton>
        <DialogButton
          kind="danger"
          onClick={() => {
            close();
            what.done();
          }}
        >
          {what.go}
        </DialogButton>
      </div>
    </Dialog>
  );
}

export function rename(what: Named, value: string): void {
  wanted.value = {
    title: t("Rename"),
    value,
    hint: what.kind === "pane" ? t("Empty for the program's own title") : undefined,
    go: t("Rename"),
    done: (name) => run({ name: "rename", what, to: name }),
  };
}

export function runTask(
  runner: { id: string; name: string; requireInput?: boolean },
  project: string,
  beside: string | null,
  worktree: string | null = null,
): void {
  askDetails(
    runner.name,
    (details) => run({ name: "runRunner", runner: runner.id, project, beside, details, worktree }),
    Boolean(runner.requireInput),
  );
}

/** One from a shared library. Before its first run muxel shows what it does. */
export function runSharedTask(
  shared: Shared,
  project: string,
  beside: string | null,
  required = false,
): void {
  askDetails(
    shared.item,
    (details) => run({ name: "runSharedRunner", shared, project, beside, details }),
    required,
  );
}

function askDetails(title: string, go: (details: string) => void, required: boolean): void {
  wanted.value = {
    title,
    value: "",
    hint: required ? t("Details (required)") : t("Anything to add for this run (optional)"),
    several: true,
    required,
    go: t("Run"),
    done: (details) => go(details.trim()),
  };
}

export function broadcast(among: { id: string; title: string }[]): void {
  wanted.value = {
    title: t("Send to agents in this project"),
    value: "",
    several: true,
    go: t("Send"),
    among,
    done: (text, panes) => text && run({ name: "broadcast", panes, text }),
  };
}
