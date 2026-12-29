// What is written down for the projects, by agents and by the user: shared memory,
// finished work and reminders.

import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import { byDay, clock, dateOf, farOff, headingOf } from "./days";
import { confirm } from "./dialogs";
import { Select, TextField } from "./forms";
import { t } from "./i18n";
import { look, useLook } from "./look";
import { DialogButton } from "./menu";
import { openFile } from "./open";
import { Icon, IconButton, Notice } from "./parts";
import type {
  Accomplishment,
  AccomplishmentKind,
  MemoryEdit,
  MemoryEntry,
  Project,
  ProjectOption,
  Reminder,
  Ringing,
} from "./proto";
import { report, run, touched } from "./session";
import { alarm, project, projects, view } from "./store";

const HERE = 5000;
/** On a host it takes a call over SSH. */
const ON_HOST = 60_000;

function Page(props: {
  title: string;
  sub?: string;
  /** The file to open, in this project. */
  file?: { project: string; path: string } | null;
  children: ComponentChildren;
}) {
  const { title, sub, file } = props;
  return (
    <section class="flex h-full flex-col overflow-hidden rounded-md border border-border bg-background" aria-label={title}>
      <header class="flex min-h-10 flex-none items-center gap-2 border-b border-border px-3">
        <h1 class="min-w-0 truncate font-semibold">{title}</h1>
        {sub && <span class="min-w-0 flex-none truncate text-xs text-muted-foreground">{sub}</span>}
        <span class="flex-1" />
        {file && (
          <IconButton
            icon="file.svg"
            label={t("Open the file")}
            onClick={() => openFile({ kind: "project", id: file.project }, file.path)}
          />
        )}
        <IconButton icon="refresh.svg" label={t("Refresh")} onClick={() => touched.value++} />
        <IconButton icon="close.svg" label={t("Close")} onClick={() => (view.value = "panes")} />
      </header>
      {props.children}
    </section>
  );
}

const Body = ({ children }: { children: ComponentChildren }) => (
  <div class="min-h-0 flex-1 overflow-y-auto p-3">
    <div class="mx-auto max-w-3xl space-y-3">{children}</div>
  </div>
);

const Dim = ({ children }: { children: ComponentChildren }) => (
  <p class="py-2 text-xs text-muted-foreground">{children}</p>
);

const Wrong = ({ children }: { children: ComponentChildren }) => (
  <p class="py-2 text-xs whitespace-pre-wrap text-danger" role="alert">
    {children}
  </p>
);

function Search({ typed, set, hint }: { typed: string; set(typed: string): void; hint: string }) {
  return (
    <div class="flex-none border-b border-border px-3 py-2">
      <div class="mx-auto max-w-3xl">
        <TextField value={typed} set={set} hint={hint} label={hint} />
      </div>
    </div>
  );
}

function AddBar({ children, add }: { children: ComponentChildren; add(): void }) {
  return (
    <form
      class="flex-none border-t border-border p-3"
      onSubmit={(event) => {
        event.preventDefault();
        add();
      }}
    >
      <div class="mx-auto flex max-w-3xl flex-wrap items-center gap-2">{children}</div>
    </form>
  );
}

/** What a project's options would turn on, where it is off. */
function Off({ inProject, option, text }: { inProject: Project; option: ProjectOption["kind"]; text: string }) {
  return (
    <div class="flex flex-wrap items-center gap-2 py-2 text-xs text-muted-foreground">
      <span class="min-w-0">{text}</span>
      <DialogButton
        onClick={() =>
          run({ name: "setProject", project: inProject.id, option: { kind: option, to: true } as ProjectOption })
        }
      >
        {t("Turn on")}
      </DialogButton>
    </div>
  );
}

export function MemoryView() {
  const shown = project.value;
  if (!shown) return <Notice title={t("Select a project first")} />;
  return <MemoryOf key={shown.id} inProject={shown} />;
}

function MemoryOf({ inProject }: { inProject: Project }) {
  const { id, name, remote } = inProject;
  const { told, why } = useLook({ about: "memory", project: id }, remote ? ON_HOST : HERE);
  const [typed, setTyped] = useState("");
  const [title, setTitle] = useState("");
  const [note, setNote] = useState("");
  const [tags, setTags] = useState("");
  /** Resolves to whether it was done. */
  const change = (edit: MemoryEdit): Promise<boolean> =>
    look({ about: "editMemory", project: id, edit })
      .then(() => true)
      .catch((error: unknown) => {
        report(error);
        return false;
      })
      .finally(() => touched.value++);
  const add = async (): Promise<void> => {
    if (!title.trim()) return;
    const listed = tags.split(",").map((tag) => tag.trim());
    if (!(await change({ kind: "add", title, note, tags: listed.filter(Boolean) }))) return;
    setTitle("");
    setNote("");
    setTags("");
  };
  const wanted = typed.trim().toLowerCase();
  const all = told?.entries ?? [];
  const found = all.filter((entry) =>
    [entry.title, entry.content, ...entry.tags].some((text) => text.toLowerCase().includes(wanted)),
  );
  return (
    <Page title={t("Memory")} sub={name} file={told?.on ? { project: id, path: ".muxel/MEMORY.md" } : null}>
      {told?.on && <Search typed={typed} set={setTyped} hint={t("Search memory…")} />}
      <Body>
        {why && <Wrong>{t("Couldn't load project memory: {error}", { error: why })}</Wrong>}
        {!told && !why && <Dim>{t("Loading…")}</Dim>}
        {told && !told.on && (
          <Off inProject={inProject} option="memory" text={t("Shared memory is off for this project.")} />
        )}
        {told?.on && !all.length && (
          <Dim>{t("No memories yet — add one below. Agents also add entries as they work here.")}</Dim>
        )}
        {all.length > 0 && !found.length && <Dim>{t("No entries match your search.")}</Dim>}
        {found.map((entry) => (
          <Memory key={entry.id} entry={entry} change={(edit) => void change(edit)} />
        ))}
      </Body>
      {told?.on && (
        <AddBar add={() => void add()}>
          <div class="w-full sm:w-64">
            <TextField value={title} set={setTitle} hint={t("Title")} label={t("Title")} />
          </div>
          <div class="min-w-0 flex-1 basis-60">
            <TextField value={note} set={setNote} hint={t("Note")} label={t("Note")} />
          </div>
          <div class="w-full sm:w-48">
            <TextField value={tags} set={setTags} hint={t("Tags, separated by commas")} label={t("Tags")} />
          </div>
          <DialogButton kind="primary" submit>
            {t("Add memory")}
          </DialogButton>
        </AddBar>
      )}
    </Page>
  );
}

function Memory({ entry, change }: { entry: MemoryEntry; change(edit: MemoryEdit): void }) {
  const [open, setOpen] = useState(false);
  const { id, title, content, tags, pinned, accessed } = entry;
  const summary = content.split("\n").find((line) => line.trim()) ?? "";
  const more = content.trim() !== summary.trim() || summary.length > 160;
  return (
    <article class="rounded-md border border-border bg-secondary p-2.5">
      <div class="flex items-start gap-1">
        <h2 class="min-w-0 flex-1 font-medium break-words">{title}</h2>
        <span class="flex-none pt-0.5 text-xs text-muted-foreground">{dateOf(accessed)}</span>
        <IconButton
          icon="pin.svg"
          label={pinned ? t("Unpin") : t("Pin (keep, exempt from purge)")}
          class={pinned ? "text-primary" : "text-muted-foreground"}
          onClick={() => change({ kind: "togglePin", id })}
        />
        <IconButton
          icon="delete.svg"
          label={t("Delete")}
          class="text-muted-foreground"
          onClick={() =>
            confirm({
              title: t("Delete this memory?"),
              text: title,
              go: t("Delete"),
              done: () => change({ kind: "delete", id }),
            })
          }
        />
      </div>
      {summary && (
        <p
          class={`text-xs break-words text-muted-foreground ${open ? "whitespace-pre-wrap" : "line-clamp-2"}`}
        >
          {open ? content.trim() : summary}
        </p>
      )}
      {more && (
        <button
          type="button"
          class="text-xs text-primary hover:underline pointer-coarse:py-2"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? t("Less") : t("More")}
        </button>
      )}
      {tags.length > 0 && (
        <p class="mt-1 text-xs break-words text-muted-foreground">{t("tags: {tags}", { tags: tags.join(", ") })}</p>
      )}
    </article>
  );
}

const kinds: Record<AccomplishmentKind, { label: () => string; color: string }> = {
  Feature: { label: () => t("Feature"), color: "bg-green-600/25" },
  Fix: { label: () => t("Fix"), color: "bg-blue-600/25" },
  Refactor: { label: () => t("Refactor"), color: "bg-violet-600/25" },
  Perf: { label: () => t("Performance"), color: "bg-orange-600/25" },
  Docs: { label: () => t("Docs"), color: "bg-cyan-600/25" },
  Test: { label: () => t("Test"), color: "bg-amber-600/25" },
  Chore: { label: () => t("Chore"), color: "bg-neutral-500/25" },
  Other: { label: () => t("Other"), color: "bg-neutral-500/25" },
};

const chip = "flex-none rounded px-1.5 py-0.5 text-xs whitespace-nowrap";
const ALL = "all";

/** Which project a log shows, until the page is closed. */
const logOf = signal(ALL);

function Whose({ among }: { among: Project[] }) {
  return (
    <div class="w-44">
      <Select
        label={t("Project")}
        value={among.some(({ id }) => id === logOf.value) ? logOf.value : ALL}
        options={[[ALL, t("All projects")], ...among.map(({ id, name }): [string, string] => [id, name])]}
        set={(id) => (logOf.value = id ?? ALL)}
      />
    </div>
  );
}

/** The projects that `ids` are of, and those of them that were chosen. */
function chosenOf(ids: string[]): { among: Project[]; shown: Project[]; target: Project | null } {
  const among = (projects.value ?? []).filter(({ id }) => ids.includes(id));
  const one = among.find(({ id }) => id === logOf.value);
  const active = among.find(({ id }) => id === project.value?.id);
  return { among, shown: one ? [one] : among, target: one ?? active ?? among[0] ?? null };
}

export function AccomplishmentsView() {
  const { told, why } = useLook({ about: "accomplishments" }, HERE);
  const [typed, setTyped] = useState("");
  const [kind, setKind] = useState<AccomplishmentKind | null>(null);
  const [text, setText] = useState("");
  const logs = told?.projects ?? [];
  const { among, shown, target } = chosenOf(logs.map((log) => log.project));
  const here = project.value;
  const wanted = typed.trim().toLowerCase();
  const all = shown.flatMap((inProject) => {
    const log = logs.find((one) => one.project === inProject.id);
    return (log?.entries ?? []).map((entry) => ({ inProject, entry }));
  });
  const found = all.filter(
    ({ entry }) =>
      (!kind || entry.kind === kind) &&
      [entry.summary, entry.kind, entry.agent, entry.key].some((part) => part?.toLowerCase().includes(wanted)),
  );
  const count = (of: AccomplishmentKind): number => all.filter(({ entry }) => entry.kind === of).length;
  const add = (): void => {
    if (!target || !text.trim()) return;
    run({ name: "addAccomplishment", project: target.id, text });
    setText("");
  };
  return (
    <Page
      title={t("Accomplishments")}
      sub={told ? t("last {days} days", { days: String(told.days) }) : undefined}
      file={target && logOf.value === target.id ? { project: target.id, path: ".muxel/ACCOMPLISHMENTS.md" } : null}
    >
      <Search typed={typed} set={setTyped} hint={t("Search accomplishments…")} />
      <Body>
        <div class="flex flex-wrap items-center gap-1.5">
          <Whose among={among} />
          {(Object.keys(kinds) as AccomplishmentKind[]).map((one) => {
            const many = count(one);
            return many > 0 || kind === one ? (
              <button
                key={one}
                type="button"
                aria-pressed={kind === one}
                class={`${chip} ${kinds[one].color} pointer-coarse:py-2 ${kind === one ? "outline outline-primary" : kind ? "opacity-60" : ""}`}
                onClick={() => setKind(kind === one ? null : one)}
              >
                {kinds[one].label()} {many}
              </button>
            ) : null;
          })}
        </div>
        {why && <Wrong>{why}</Wrong>}
        {logs.map(
          ({ project: id, error }) =>
            error && (
              <Wrong key={id}>
                {t("Couldn't load {name}'s log: {error}", { name: among.find((one) => one.id === id)?.name ?? "", error })}
              </Wrong>
            ),
        )}
        {here && told && !among.some(({ id }) => id === here.id) && (
          <Off
            inProject={here}
            option="accomplishments"
            text={t("{name} keeps no log of finished work.", { name: here.name })}
          />
        )}
        {!all.length && (
          <Dim>
            {!told || logs.some(({ loading }) => loading)
              ? t("Loading…")
              : t("Nothing logged yet. Agents add a line each time they finish something.")}
          </Dim>
        )}
        {all.length > 0 && !found.length && <Dim>{t("No entries match your filters.")}</Dim>}
        {byDay(found, ({ entry }) => entry.date).map(([day, entries]) => (
          <section key={day}>
            <h2 class="mb-1 text-xs font-semibold text-muted-foreground">{headingOf(day)}</h2>
            <ul class="divide-y divide-border rounded-md border border-border bg-secondary">
              {entries.map(({ inProject, entry }) => (
                <Done
                  key={`${inProject.id} ${entry.key ?? entry.summary}`}
                  entry={entry}
                  inProject={inProject}
                  named={shown.length > 1}
                />
              ))}
            </ul>
          </section>
        ))}
      </Body>
      {target && (
        <AddBar add={add}>
          <div class="min-w-0 flex-1 basis-60">
            <TextField
              value={text}
              set={setText}
              hint={t("fix: what was finished in {name}", { name: target.name })}
              label={t("What was finished")}
            />
          </div>
          <DialogButton kind="primary" submit>
            {t("Add")}
          </DialogButton>
        </AddBar>
      )}
    </Page>
  );
}

function Done({ entry, inProject, named }: { entry: Accomplishment; inProject: Project; named: boolean }) {
  const { kind, summary, agent, updated } = entry;
  const more = [named && inProject.name, agent, updated && t("updated {date}", { date: dateOf(updated) })];
  return (
    <li class="group flex items-start gap-2 px-2.5 py-2">
      <span class={`${chip} ${kinds[kind].color}`}>{kinds[kind].label()}</span>
      <div class="min-w-0 flex-1">
        <p class="break-words">{summary}</p>
        <p class="text-xs text-muted-foreground">{more.filter(Boolean).join(" · ")}</p>
      </div>
      <IconButton
        icon="delete.svg"
        label={t("Delete")}
        class="text-muted-foreground opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100"
        onClick={() =>
          confirm({
            title: t("Delete this entry?"),
            text: summary,
            go: t("Delete"),
            done: () => run({ name: "deleteAccomplishment", project: inProject.id, entry }),
          })
        }
      />
    </li>
  );
}

export function RemindersView() {
  const { told, why } = useLook({ about: "reminders" }, HERE);
  const [when, setWhen] = useState("");
  const [message, setMessage] = useState("");
  const lists = told?.projects ?? [];
  const { among, shown, target } = chosenOf(lists.map((list) => list.project));
  const here = project.value;
  const add = (): void => {
    if (!target) return;
    const offset = -new Date().getTimezoneOffset() * 60;
    run({ name: "addReminder", project: target.id, when, message, offset }, () => {
      setWhen("");
      setMessage("");
    });
  };
  return (
    <Page
      title={t("Reminders")}
      file={target && logOf.value === target.id ? { project: target.id, path: ".muxel/REMINDERS.md" } : null}
    >
      <Body>
        <Whose among={among} />
        {why && <Wrong>{why}</Wrong>}
        {!told && !why && <Dim>{t("Loading…")}</Dim>}
        {here && told && !among.some(({ id }) => id === here.id) && (
          <Off inProject={here} option="reminders" text={t("{name} has reminders turned off.", { name: here.name })} />
        )}
        {shown.map((inProject) => {
          const list = lists.find((one) => one.project === inProject.id);
          if (!list) return null;
          const soonest = list.entries.toSorted((a, b) => (a.due ?? 0) - (b.due ?? 0));
          return (
            <section key={inProject.id}>
              <h2
                class="mb-1 text-xs font-semibold text-muted-foreground"
                style={inProject.color ? { color: inProject.color } : undefined}
              >
                {inProject.name}
              </h2>
              {list.error && <Wrong>{t("Couldn't load reminders: {error}", { error: list.error })}</Wrong>}
              {!soonest.length && !list.error && <Dim>{list.loading ? t("Loading…") : t("No reminders.")}</Dim>}
              {soonest.length > 0 && (
                <ul class="divide-y divide-border rounded-md border border-border bg-secondary">
                  {soonest.map((reminder) => (
                    <Waiting key={reminder.id} reminder={reminder} inProject={inProject} />
                  ))}
                </ul>
              )}
            </section>
          );
        })}
      </Body>
      {target && (
        <AddBar add={add}>
          <div class="w-full sm:w-48">
            <TextField value={when} set={setWhen} hint={t("15m, 14:30, tomorrow 9am")} label={t("When")} />
          </div>
          <div class="min-w-0 flex-1 basis-60">
            <TextField
              value={message}
              set={setMessage}
              hint={t("Remind me in {name} to…", { name: target.name })}
              label={t("What to be reminded of")}
            />
          </div>
          <DialogButton kind="primary" submit>
            {t("Add reminder")}
          </DialogButton>
        </AddBar>
      )}
    </Page>
  );
}

function Waiting({ reminder, inProject }: { reminder: Reminder; inProject: Project }) {
  const { id, due, message, agent } = reminder;
  const rings = alarm.value.ringing.some((one) => one.project === inProject.id && one.id === id);
  const when = due === null ? t("Can't read this time; fix it in the file") : `${clock(due)} · ${farOff(due)}`;
  return (
    <li class={`flex flex-wrap items-center gap-2 px-2.5 py-2 ${rings ? "bg-warning/15" : ""}`}>
      <div class="min-w-0 flex-1 basis-48">
        <p class="break-words">{message}</p>
        <p class="text-xs text-muted-foreground">{[when, agent].filter(Boolean).join(" · ")}</p>
      </div>
      {rings && <Answers project={inProject.id} id={id} />}
      {!rings && (
        <IconButton
          icon="delete.svg"
          label={t("Delete")}
          class="text-muted-foreground"
          onClick={() =>
            confirm({
              title: t("Delete this reminder?"),
              text: message,
              go: t("Delete"),
              done: () => run({ name: "reminder", project: inProject.id, id, act: { kind: "dismiss" } }),
            })
          }
        />
      )}
    </li>
  );
}

const SNOOZE = [5, 15, 60];

/** Snooze it or be done with it. */
function Answers({ project, id }: { project: string; id: string }) {
  const looks = "rounded border border-border px-2 py-1 text-xs hover:bg-muted pointer-coarse:py-2.5";
  return (
    <div class="flex flex-wrap items-center gap-1">
      {SNOOZE.map((minutes) => (
        <button
          key={minutes}
          type="button"
          class={looks}
          title={t("Snooze")}
          onClick={() => run({ name: "reminder", project, id, act: { kind: "snooze", minutes } })}
        >
          {minutes < 60 ? t("{n} min", { n: String(minutes) }) : t("{n} h", { n: String(minutes / 60) })}
        </button>
      ))}
      <button
        type="button"
        class="rounded bg-primary px-2 py-1 text-xs text-primary-foreground hover:opacity-90 pointer-coarse:py-2.5"
        onClick={() => run({ name: "reminder", project, id, act: { kind: "dismiss" } })}
      >
        {t("Dismiss")}
      </button>
    </div>
  );
}

const nameOf = ({ project, id, due }: Ringing): string => `${project} ${due} ${id}`;
/** Due reminders that this browser was told to leave for later. */
const later = signal<ReadonlySet<string>>(new Set());

export const showRinging = (): void => void (later.value = new Set());

/** The reminders that are due. They don't take the keyboard: somebody may be typing. */
export function RingingCard() {
  const { ringing, sounding } = alarm.value;
  const shown = ringing.filter((one) => !later.value.has(nameOf(one)));
  const [, look] = useState(0);
  useEffect(() => {
    if (!shown.length) return;
    // "due now" turns into "overdue".
    const timer = setInterval(() => look((count) => count + 1), 30_000);
    return () => clearInterval(timer);
  }, [shown.length > 0]);
  if (!shown.length) return null;
  const looks = "rounded px-2 py-1 text-xs hover:bg-muted pointer-coarse:py-2.5";
  return (
    <section
      class="w-96 max-w-full rounded-md border border-warning bg-secondary shadow-xl"
      aria-label={t("Reminders due")}
      role="alert"
    >
      <h2 class="flex items-center gap-2 px-3 pt-2.5 font-semibold">
        <Icon name="bell.svg" class="text-base text-warning" />
        {t("Reminder")}
      </h2>
      <ul class="max-h-[40vh] divide-y divide-border overflow-y-auto px-3">
        {shown.map((one) => (
          <li key={nameOf(one)} class="space-y-1.5 py-2">
            <p class="break-words">{one.message}</p>
            <p class="text-xs text-muted-foreground">
              {[projects.value?.find(({ id }) => id === one.project)?.name, clock(one.due), farOff(one.due), one.agent]
                .filter(Boolean)
                .join(" · ")}
            </p>
            <Answers project={one.project} id={one.id} />
          </li>
        ))}
      </ul>
      <footer class="flex flex-wrap justify-end gap-1 border-t border-border p-1.5">
        {sounding && (
          <button type="button" class={looks} onClick={() => run({ name: "silenceReminders" })}>
            {t("Silence")}
          </button>
        )}
        <button
          type="button"
          class={looks}
          title={t("Hide this; the reminders stay due")}
          onClick={() => (later.value = new Set([...later.value, ...ringing.map(nameOf)]))}
        >
          {t("Later")}
        </button>
        {ringing.length > 1 && (
          <button type="button" class={looks} onClick={() => run({ name: "dismissReminders" })}>
            {t("Dismiss all")}
          </button>
        )}
      </footer>
    </section>
  );
}
