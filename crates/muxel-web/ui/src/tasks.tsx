// The tasks of muxel Cloud: the user's own, and those of the team that the workspace
// works for, with what that team is doing.

import { signal } from "@preact/signals";
import { useState } from "preact/hooks";
import { clock } from "./days";
import { Segments, TextField } from "./forms";
import { t } from "./i18n";
import { useLook } from "./look";
import { DialogButton } from "./menu";
import { IconButton, Notice, SmallButton } from "./parts";
import type { Activity, Task, TaskAct, TaskStatus, Tasks } from "./proto";
import { run } from "./session";
import { focused, project, view } from "./store";

/** The task that is open. */
const opened = signal<string | null>(null);

export function TasksView() {
  const { told, why } = useLook({ about: "tasks" }, 3000);
  const [adding, setAdding] = useState(false);
  const [team, setTeam] = useState(false);
  if (!told) return <Notice title={why ?? t("Loading…")} />;
  const { activity } = told;
  return (
    <section
      class="flex h-full flex-col overflow-hidden rounded-md border border-border bg-background"
      aria-label={t("Tasks")}
    >
      <header class="flex min-h-10 flex-none items-center gap-2 border-b border-border px-3">
        <h1 class="min-w-0 flex-1 truncate font-semibold">
          {told.team ? t("Tasks · {team}", { team: told.team }) : t("Tasks")}
        </h1>
        {activity && (
          <Segments
            value={team ? "team" : "tasks"}
            options={[
              ["tasks", t("Tasks")],
              ["team", t("Team")],
            ]}
            set={(shown) => setTeam(shown === "team")}
          />
        )}
        <IconButton icon="plus.svg" label={t("New task")} onClick={() => setAdding(true)} />
        <IconButton icon="close.svg" label={t("Close")} onClick={() => (view.value = "panes")} />
      </header>
      <div class="min-h-0 flex-1 overflow-y-auto p-3">
        <div class="mx-auto max-w-3xl space-y-4">
          {told.readOnly && (
            <p class="rounded border border-warning p-2 text-xs text-warning">
              {t("Payment overdue: tasks sync read-only until it's paid.")}
            </p>
          )}
          {adding && <NewTask team={told.mayAddToTeam ? told.team : null} close={() => setAdding(false)} />}
          {team && activity ? <TeamActivity all={activity} /> : <List told={told} />}
        </div>
      </div>
    </section>
  );
}

function NewTask({ team, close }: { team: string | null; close(): void }) {
  const [title, setTitle] = useState("");
  const [whose, setWhose] = useState<"team" | "me">("team");
  const add = (): void => {
    if (!title.trim()) return;
    const toTeam = team !== null && whose === "team";
    run({ name: "addTask", project: project.value?.id ?? null, title, toTeam }, close);
  };
  return (
    <form
      class="space-y-2 rounded border border-border p-3"
      onSubmit={(event) => {
        event.preventDefault();
        add();
      }}
    >
      <TextField value={title} set={setTitle} hint={t("What needs doing?")} label={t("New task")} focus />
      <div class="flex flex-wrap items-center gap-2">
        {team && (
          <Segments
            value={whose}
            options={[
              ["team", team],
              ["me", t("Just me")],
            ]}
            set={(whose) => setWhose(whose)}
          />
        )}
        <span class="flex-1" />
        <DialogButton onClick={close}>{t("Cancel")}</DialogButton>
        <DialogButton kind="primary" submit disabled={!title.trim()}>
          {t("Add task")}
        </DialogButton>
      </div>
    </form>
  );
}

function List({ told }: { told: Tasks }) {
  const sections: [string, Task[]][] = [
    [t("Mine"), told.mine],
    [t("In progress"), told.inProgress],
    [t("Not started"), told.notStarted],
    [t("Done"), told.done],
  ];
  const some = sections.filter(([, tasks]) => tasks.length > 0);
  return (
    <>
      {some.map(([title, tasks]) => (
        <section key={title} class="space-y-1">
          <h2 class="text-xs font-semibold text-muted-foreground">
            {title} · {tasks.length}
          </h2>
          <ul class="space-y-1">
            {tasks.map((task) => (
              <li key={task.id}>
                <Row task={task} told={told} />
              </li>
            ))}
          </ul>
        </section>
      ))}
      {!some.length && (
        <p class="text-muted-foreground">
          {t("No tasks yet. Add one with +, and start an agent on it when you're ready.")}
        </p>
      )}
      {told.waitingForKeys && (
        <p class="text-xs text-muted-foreground">
          {t(
            "Some team tasks aren't shown yet: waiting for a team admin's muxel to share the team's keys.",
          )}
        </p>
      )}
    </>
  );
}

const isOpen = (status: TaskStatus): boolean => status !== "done" && status !== "cancelled";

const dots: Record<TaskStatus, string> = {
  todo: "bg-muted-foreground",
  in_progress: "bg-primary",
  blocked: "bg-warning",
  done: "bg-success",
  cancelled: "bg-muted-foreground",
};

function statusName(status: TaskStatus): string {
  switch (status) {
    case "todo":
      return t("Not started");
    case "in_progress":
      return t("In progress");
    case "blocked":
      return t("Blocked");
    case "done":
      return t("Done");
    case "cancelled":
      return t("Cancelled");
  }
}

function Row({ task, told }: { task: Task; told: Tasks }) {
  const { id, status, percent, notes } = task;
  const shown = opened.value === id;
  const facts = [statusName(status)];
  if (percent !== null) facts.push(`${percent}%`);
  if (task.shared) facts.push(task.assignee?.name ?? t("unassigned"));
  const last = notes[0];
  return (
    <article class={`rounded border ${shown ? "border-border bg-secondary" : "border-transparent hover:bg-muted"}`}>
      <button
        type="button"
        aria-expanded={shown}
        class="flex w-full items-start gap-2 p-2 text-left"
        onClick={() => (opened.value = shown ? null : id)}
      >
        <span class={`mt-1.5 size-2 flex-none rounded-full ${dots[status]}`} />
        <span class="min-w-0 flex-1 space-y-0.5">
          <span class={`block break-words ${isOpen(status) ? "" : "text-muted-foreground"}`}>{task.title}</span>
          <span class="block text-xs text-muted-foreground">{facts.join(" · ")}</span>
          {!shown && last && <span class="block truncate text-xs text-muted-foreground">{last.text}</span>}
        </span>
      </button>
      {shown && <Details task={task} told={told} />}
    </article>
  );
}

function Details({ task, told }: { task: Task; told: Tasks }) {
  const { id, status, mayChange } = task;
  const [note, setNote] = useState("");
  const [asking, setAsking] = useState<"assign" | "delete" | null>(null);
  const act = (what: TaskAct, then?: () => void): void => run({ name: "task", task: id, act: what }, then);
  const to = (next: TaskStatus) => () => act({ kind: "status", status: next });
  const ask = (what: "assign" | "delete") => () => setAsking(asking === what ? null : what);
  const start = (): void =>
    run({ name: "startTask", task: id, project: project.value?.id ?? null, beside: focused.value });
  const mayAssign = task.shared && told.assignable.length > 0;
  return (
    <div class="space-y-2 px-2 pb-2 pl-6">
      {task.body && <p class="text-xs break-words whitespace-pre-wrap">{task.body}</p>}
      {task.notes.length > 0 && (
        <ul class="space-y-0.5 text-xs text-muted-foreground">
          {task.notes.map(({ at, by, text }) => (
            <li key={`${at} ${by}`} class="break-words">
              {clock(at / 1000)} · {by}: {text}
            </li>
          ))}
        </ul>
      )}
      {mayChange && (
        <form
          class="flex items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            if (note.trim()) act({ kind: "note", text: note }, () => setNote(""));
          }}
        >
          <TextField value={note} set={setNote} hint={t("Add a note…")} label={t("Add a note…")} />
          <DialogButton submit disabled={!note.trim()}>
            {t("Note")}
          </DialogButton>
        </form>
      )}
      <div class="flex flex-wrap gap-1">
        {task.mayTake && (
          <SmallButton primary onClick={() => act({ kind: "take" })}>
            {t("Take")}
          </SmallButton>
        )}
        {mayChange && isOpen(status) && (
          <>
            <SmallButton onClick={start}>{t("Start with agent")}</SmallButton>
            {status === "blocked" ? (
              <SmallButton onClick={to("in_progress")}>{t("Unblock")}</SmallButton>
            ) : (
              <SmallButton onClick={to("blocked")}>{t("Blocked")}</SmallButton>
            )}
            <SmallButton onClick={to("done")}>{t("Done")}</SmallButton>
            <SmallButton title={t("Close without finishing it (Cancelled)")} onClick={to("cancelled")}>
              {t("Close")}
            </SmallButton>
          </>
        )}
        {mayChange && !isOpen(status) && <SmallButton onClick={to("todo")}>{t("Reopen")}</SmallButton>}
        {mayAssign && <SmallButton onClick={ask("assign")}>{t("Assign…")}</SmallButton>}
        {task.mayDelete && <SmallButton onClick={ask("delete")}>{t("Delete")}</SmallButton>}
      </div>
      {asking === "assign" && mayAssign && (
        <div class="space-y-1">
          <p class="text-xs text-muted-foreground">{t("Assign to")}</p>
          <div class="flex flex-wrap gap-1">
            {[{ id: null, name: t("Unassigned") }, ...told.assignable].map((who) => (
              <SmallButton
                key={who.id}
                primary={(task.assignee?.id ?? null) === who.id}
                onClick={() => act({ kind: "assign", to: who.id }, () => setAsking(null))}
              >
                {who.name}
              </SmallButton>
            ))}
          </div>
        </div>
      )}
      {asking === "delete" && (
        <div class="space-y-2 rounded border border-danger p-2 text-xs" role="alert">
          <p>
            {task.shared
              ? t("Delete this task for everyone on the team? This can't be undone.")
              : t("Delete this task from all your computers? This can't be undone.")}
          </p>
          <div class="flex flex-wrap gap-1">
            <SmallButton danger onClick={() => act({ kind: "delete" })}>
              {t("Delete for good")}
            </SmallButton>
            <SmallButton onClick={() => setAsking(null)}>{t("Keep it")}</SmallButton>
          </div>
        </div>
      )}
    </div>
  );
}

const agentDots: Record<string, string> = {
  working: "bg-primary",
  blocked: "bg-warning",
  done: "bg-success",
};

/** The known states of an agent on another computer. Any other is shown as it is. */
function agentStatus(status: string): string {
  switch (status) {
    case "working":
      return t("Working");
    case "blocked":
      return t("Blocked");
    case "done":
      return t("Done");
    case "idle":
      return t("Idle");
    default:
      return status;
  }
}

function TeamActivity({ all }: { all: Activity[] }) {
  if (!all.length) {
    return (
      <p class="text-muted-foreground">
        {t(
          "Nobody on this team is sharing what they're working on right now. Each person turns it on in Settings → muxel Cloud.",
        )}
      </p>
    );
  }
  return (
    <ul class="space-y-2">
      {all.map(({ who, at, stale, projects }) => (
        <li key={who} class={`space-y-1 rounded border border-border p-2 ${stale ? "opacity-55" : ""}`}>
          <div class="flex items-center gap-2">
            <h2 class="min-w-0 flex-1 truncate font-semibold">{who}</h2>
            <span class="text-xs text-muted-foreground">{clock(at / 1000)}</span>
          </div>
          {!projects.length && <p class="text-xs text-muted-foreground">{t("No agents running")}</p>}
          {projects.map(({ name, agents }) => (
            <section key={name} class="space-y-1">
              <h3 class="text-xs text-muted-foreground">{name}</h3>
              {agents.map((agent, index) => (
                <div key={index} class="flex items-baseline gap-2">
                  <span
                    class={`size-2 flex-none rounded-full ${agentDots[agent.status] ?? "bg-muted-foreground"}`}
                  />
                  <span class="min-w-0">
                    {agent.program}{" "}
                    <span class="text-xs text-muted-foreground">
                      {[agentStatus(agent.status), agent.branch].filter(Boolean).join(" · ")}
                    </span>
                    {agent.task && <span class="block text-xs">{t("On: {task}", { task: agent.task })}</span>}
                  </span>
                </div>
              ))}
            </section>
          ))}
        </li>
      ))}
    </ul>
  );
}
