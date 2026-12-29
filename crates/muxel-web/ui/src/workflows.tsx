// Every workflow as a card, with what comes of it, and the editor of one of them.

import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import { discard, drafts, edit, itemsOf, useContent } from "./drafts";
import { openDiff } from "./git";
import { Switch } from "./forms";
import { t } from "./i18n";
import { webLink } from "./local";
import { look, useLook } from "./look";
import { closeDialog, Dialog, dialog } from "./menu";
import { Icon, IconButton, Notice, SmallButton } from "./parts";
import type { Repo, Starter, StepState, TeamCard, Tone, WorkflowCard, WorkflowFrom, WorkflowRun, Workflows } from "./proto";
import { report, run } from "./session";
import { Head, HeadButton, SaveBar, Share } from "./settings";
import { goTo, project, view } from "./store";
import { readTeamWorkflow } from "./team-workflow";
import { type Allowed, WorkflowForm } from "./workflow-editor";

/** The workflow whose editor is in place of the cards. */
const editing = signal<string | null>(null);
/** The cards whose runs are listed. */
const listing = signal<ReadonlySet<string>>(new Set());

/** Open the editor of a new one. It is saved when the user says so. */
export function newWorkflow(from: WorkflowFrom): void {
  look({ about: "newWorkflow", from })
    .then(({ workflow }) => {
      edit({ kind: "workflow", item: workflow });
      editing.value = workflow.id;
      view.value = "workflows";
    })
    .catch(report);
}

/** The same on the project in front, or nothing where there is none. */
export function blankWorkflow(): void {
  const on = project.value;
  if (on) newWorkflow({ kind: "nothing", project: on.id });
  else report(t("Open a project first — a workflow runs in a specific project."));
}

export function WorkflowsView() {
  const why = useContent();
  const { told, why: whyNot } = useLook({ about: "workflows" }, 2000);
  const failed = why ?? whyNot;
  if (!told) return <Notice title={failed ?? t("Loading…")} />;
  const allowed: Allowed = { agents: told.agents, tasks: told.tasks };
  return (
    <section
      class="flex h-full flex-col overflow-hidden rounded-md border border-border bg-background"
      aria-label={t("Workflows")}
    >
      {editing.value ? <Editor id={editing.value} allowed={allowed} /> : <Cards told={told} allowed={allowed} />}
    </section>
  );
}

function Editor({ id, allowed }: { id: string; allowed: Allowed }) {
  const item = itemsOf("workflow").find((one) => one.id === id);
  const back = (): void => void (editing.value = null);
  // It was deleted, here or somewhere else.
  useEffect(() => {
    if (!item) back();
  }, [!item]);
  if (!item) return null;
  const draft = drafts.value[id];
  const isNew = draft !== undefined && !draft.was;
  return (
    <div class="flex h-full flex-col">
      <Head title={item.name || t("Unnamed")}>
        <HeadButton onClick={back}>{t("Back to workflows")}</HeadButton>
        {!isNew && (
          <>
            <HeadButton
              onClick={() => newWorkflow({ kind: "copy", of: id })}
              disabled={draft !== undefined}
            >
              {t("Duplicate")}
            </HeadButton>
            <Share kind="workflow" id={id} />
          </>
        )}
        <HeadButton
          danger
          onClick={() => {
            if (!isNew) return run({ name: "deleteItem", item: { kind: "workflow", id } });
            discard(id);
            back();
          }}
        >
          {t("Delete")}
        </HeadButton>
      </Head>
      <div class="min-h-0 flex-1 overflow-y-auto p-3 md:p-4">
        <div class="mx-auto max-w-3xl space-y-4">
          <WorkflowForm key={id} item={item} allowed={allowed} />
        </div>
      </div>
      {draft && <SaveBar id={id} />}
    </div>
  );
}

function Cards({ told, allowed }: { told: Workflows; allowed: Allowed }) {
  const { cards, offers, paused } = told;
  const unsaved = itemsOf("workflow").filter(({ id }) => drafts.value[id] && !drafts.value[id]?.was);
  const here = cards.filter((card) => card.here);
  const elsewhere = cards.filter((card) => !card.here);
  const grid = "grid grid-cols-[repeat(auto-fill,minmax(min(22rem,100%),1fr))] items-start gap-3";
  return (
    <>
      <header class="flex min-h-10 flex-none flex-wrap items-center gap-2 border-b border-border px-3 py-1.5">
        <h1 class="font-semibold">{t("Workflows")}</h1>
        <span class="min-w-0 flex-1 truncate text-xs text-muted-foreground">
          {here.length > 0 &&
            t("{on} on · {running} running", {
              on: String(here.filter(({ on }) => on).length),
              running: String(here.filter(({ running }) => running).length),
            })}
        </span>
        <div class="flex flex-wrap gap-2 max-md:order-last max-md:w-full">
          {cards.length > 0 && (
            <HeadButton
              onClick={() => run({ name: "pauseWorkflows", paused: !paused })}
            >
              {paused ? t("Resume workflows") : t("Pause all")}
            </HeadButton>
          )}
          {cards.length > 0 && (
            <HeadButton
              disabled={!project.value}
              onClick={() =>
                (dialog.value = (
                  <Dialog title={t("Start from a template")} cancel={closeDialog}>
                    <Starters
                      templates={told.templates}
                      start={(from) => {
                        closeDialog();
                        newWorkflow(from);
                      }}
                    />
                  </Dialog>
                ))
              }
            >
              {t("Templates")}
            </HeadButton>
          )}
          <HeadButton onClick={blankWorkflow}>{t("New workflow")}</HeadButton>
        </div>
        <IconButton icon="close.svg" label={t("Close")} onClick={() => (view.value = "panes")} />
      </header>
      <div class="min-h-0 flex-1 space-y-4 overflow-y-auto p-3">
        {paused && <p class="text-warning">{t("All workflows are paused.")}</p>}
        {unsaved.length > 0 && (
          <Titled title={t("Not saved")}>
            {unsaved.map(({ id, name }) => (
              <HeadButton key={id} onClick={() => (editing.value = id)}>
                {name || t("Unnamed")}
              </HeadButton>
            ))}
          </Titled>
        )}
        {!cards.length && !offers.length && !unsaved.length && (
          <div class="mx-auto max-w-xl space-y-3 py-6">
            <p class="text-center text-muted-foreground">
              {t(
                "A workflow runs an agent on a project on a schedule, then has a second agent check its work.",
              )}
            </p>
            <Starters templates={told.templates} start={newWorkflow} />
          </div>
        )}
        {here.length > 0 && (
          <div class={grid}>
            {here.map((card) => (
              <Card key={card.id} card={card} allowed={allowed} />
            ))}
          </div>
        )}
        {offers.length > 0 && (
          <Titled title={t("Shared by {team}", { team: offers[0]?.team ?? "" })}>
            {offers.map(({ of, name }) => (
              <div key={of.item} class="flex w-full items-center gap-3 rounded-md border border-border bg-secondary px-3 py-2">
                <span class="min-w-0 flex-1 truncate">{name}</span>
                <HeadButton onClick={() => readTeamWorkflow(of, allowed)}>{t("Switch on…")}</HeadButton>
              </div>
            ))}
          </Titled>
        )}
        {elsewhere.length > 0 && (
          <section class="space-y-2">
            <h2 class="text-xs font-semibold text-muted-foreground">{t("In other workspaces")}</h2>
            <div class={grid}>
              {elsewhere.map((card) => (
                <Card key={card.id} card={card} allowed={allowed} />
              ))}
            </div>
          </section>
        )}
      </div>
    </>
  );
}

const Titled = ({ title, children }: { title: string; children: ComponentChildren }) => (
  <section class="space-y-2">
    <h2 class="text-xs font-semibold text-muted-foreground">{title}</h2>
    <div class="flex flex-wrap gap-2">{children}</div>
  </section>
);

function Starters({ templates, start }: { templates: Starter[]; start(from: WorkflowFrom): void }) {
  const on = project.value;
  return (
    <ul class="space-y-1.5">
      {templates.map(({ template, name, text }) => (
        <li key={template}>
          <button
            type="button"
            disabled={!on}
            title={on ? undefined : t("Open a project first — a workflow runs in a specific project.")}
            class="w-full rounded-md border border-border bg-secondary px-3 py-2 text-left enabled:hover:bg-muted disabled:opacity-60"
            onClick={() => on && start({ kind: "template", project: on.id, template })}
          >
            <span class="block font-medium">{name}</span>
            <span class="block text-xs text-muted-foreground">{text}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

const outline: Record<StepState, string> = {
  running: "border-primary",
  waiting: "border-warning",
  failed: "border-danger",
  changesWanted: "border-warning",
  passed: "border-success",
  idle: "border-border",
};

const toneOf: Record<Tone, string> = {
  success: "bg-success/20 text-success",
  warning: "bg-warning/20 text-warning",
  danger: "bg-danger/20 text-danger",
  neutral: "bg-muted text-foreground",
};

const Outcome = ({ tone, children }: { tone: Tone; children: string }) => (
  <span class={`rounded px-1.5 py-0.5 ${toneOf[tone]}`}>{children}</span>
);

/** What a run changed and the pull request it made. */
function Links({ changes, pullRequest }: { changes: Repo | null; pullRequest: string | null }) {
  return (
    <>
      {changes && <SmallButton onClick={() => openDiff(changes)}>{t("View changes")}</SmallButton>}
      {pullRequest && (
        <a
          href={webLink(pullRequest)}
          target="_blank"
          rel="noreferrer"
          class="rounded bg-muted px-2 py-1 text-xs hover:opacity-90 pointer-coarse:px-3 pointer-coarse:py-2.5"
        >
          {t("Open PR")}
        </a>
      )}
    </>
  );
}

function Card({ card, allowed }: { card: WorkflowCard; allowed: Allowed }) {
  const { id, team, here, last } = card;
  const [stopping, setStopping] = useState(false);
  const { pane } = card;
  const open = listing.value.has(id);
  const list = (): void => {
    const now = new Set(listing.value);
    if (!now.delete(id)) now.add(id);
    listing.value = now;
  };
  const turn = (on: boolean): void => {
    if (!team) return run({ name: "switchWorkflow", id, on });
    if (!on) return run({ name: "switchOffTeamWorkflow", of: team.of });
    if (team.unchanged) return run({ name: "switchOnTeamWorkflow", of: team.of, picks: null });
    if (team.shared) return readTeamWorkflow(team.of, allowed);
    report(team.said ?? t("The team no longer shares it."));
  };
  return (
    <article
      class={`space-y-2 rounded-lg border-2 bg-secondary p-3 ${outline[card.state]} ${here ? "" : "opacity-60"}`}
      aria-label={card.name}
    >
      <header class="flex items-center gap-2">
        <h2 class="min-w-0 flex-1 truncate font-semibold">{card.name}</h2>
        {(here || team) && <Switch label={t("On its schedule")} on={card.on} set={turn} />}
      </header>
      <div class="space-y-1 text-xs text-muted-foreground">
        <p class="flex items-center gap-2">
          {team && <span class="max-w-[50%] flex-none truncate rounded border border-border px-1.5">{team.team}</span>}
          <span class="min-w-0 truncate">{card.place}</span>
        </p>
        <p class={card.stuck ? "text-warning" : ""}>{card.schedule}</p>
        {team?.said && <p class={team.off ? "" : "text-warning"}>{team.said}</p>}
      </div>
      <ol class="flex flex-wrap items-center gap-1 text-xs">
        {card.steps.map((step, index) => (
          <li key={index} class="flex min-w-0 max-w-full items-center gap-1">
            {index > 0 && <span class="text-muted-foreground">→</span>}
            <span
              class={`flex min-w-0 items-center gap-1 rounded border px-1.5 py-0.5 ${step.missing ? "border-danger" : outline[step.state]} ${step.state === "running" ? "animate-pulse" : ""}`}
            >
              {step.command && <Icon name="square-terminal.svg" class="text-muted-foreground" />}
              <span class="truncate">{step.label}</span>
            </span>
          </li>
        ))}
      </ol>
      {card.now && (
        <p class="flex items-center gap-2 text-xs" role="status">
          {card.state === "waiting" && <strong class="text-warning">{t("Waiting on you")}</strong>}
          <span class={here ? "text-muted-foreground" : "text-warning"}>{card.now}</span>
        </p>
      )}
      {(!card.now || !here) && (
        <div class="space-y-1 text-xs text-muted-foreground">
          {last ? (
            <>
              <p class="flex flex-wrap items-center gap-2">
                <Outcome tone={last.tone}>{last.outcome}</Outcome>
                {last.facts.map((fact) => (
                  <span key={fact}>{fact}</span>
                ))}
              </p>
              {last.failed && <p class="text-danger">{last.failed}</p>}
              {last.said && <p class="break-words">{last.said}</p>}
            </>
          ) : (
            <p>{t("Never run")}</p>
          )}
          {card.skipped && <p>{card.skipped}</p>}
        </div>
      )}
      <div class="flex flex-wrap items-center gap-1">
        {card.canRun && (
          <SmallButton primary onClick={() => run({ name: "runWorkflow", id })}>
            {t("Run now")}
          </SmallButton>
        )}
        {here &&
          card.running &&
          (stopping ? (
            <>
              <span class="text-xs text-muted-foreground">{t("Stop this run?")}</span>
              <SmallButton
                primary
                onClick={() => {
                  setStopping(false);
                  run({ name: "stopWorkflow", id });
                }}
              >
                {t("Stop it")}
              </SmallButton>
              <SmallButton onClick={() => setStopping(false)}>{t("Keep running")}</SmallButton>
            </>
          ) : (
            <SmallButton onClick={() => setStopping(true)}>{t("Stop")}</SmallButton>
          ))}
        {pane && <SmallButton onClick={() => goTo(pane)}>{t("Open pane")}</SmallButton>}
        <Links changes={card.changes} pullRequest={card.pullRequest} />
        {card.canDismiss && (
          <SmallButton onClick={() => run({ name: "dismissWorkflow", id })}>{t("Dismiss")}</SmallButton>
        )}
        {here && !team && <SmallButton onClick={() => (editing.value = id)}>{t("Edit")}</SmallButton>}
        {team && <TeamActions team={team} allowed={allowed} />}
      </div>
      {!here && <p class="text-xs text-muted-foreground">{t("Runs in the window that has this project open.")}</p>}
      {card.runs > 0 && (
        <div class="border-t border-border pt-1.5">
          <button
            type="button"
            aria-expanded={open}
            class="flex w-full items-center gap-1 text-xs text-muted-foreground hover:text-foreground pointer-coarse:py-2"
            onClick={list}
          >
            <Icon name={open ? "chevron-down.svg" : "chevron-right.svg"} />
            {card.runs === 1 ? t("1 run") : t("{n} runs", { n: String(card.runs) })}
          </button>
          {open && <Runs of={id} />}
        </div>
      )}
    </article>
  );
}

function TeamActions({ team, allowed }: { team: TeamCard; allowed: Allowed }) {
  return (
    <>
      {team.shared && <SmallButton onClick={() => readTeamWorkflow(team.of, allowed)}>{t("Review…")}</SmallButton>}
      <SmallButton onClick={() => run({ name: "removeTeamWorkflow", of: team.of })}>{t("Remove…")}</SmallButton>
    </>
  );
}

function Runs({ of }: { of: string }) {
  const { told, why } = useLook({ about: "workflowRuns", workflow: of }, 5000);
  if (!told) return <p class="py-1 text-xs text-muted-foreground">{why ?? t("Loading…")}</p>;
  return (
    <ul class="mt-1 space-y-1">
      {told.runs.map((one) => (
        <li key={one.id}>
          <Run one={one} />
        </li>
      ))}
    </ul>
  );
}

function Run({ one }: { one: WorkflowRun }) {
  return (
    <details class="text-xs text-muted-foreground">
      <summary class="cursor-pointer py-0.5 pointer-coarse:py-2">
        <span class="inline-flex flex-wrap items-center gap-2 align-middle">
          <Outcome tone={one.tone}>{one.outcome}</Outcome>
          {one.facts.map((fact) => (
            <span key={fact}>{fact}</span>
          ))}
        </span>
      </summary>
      <div class="space-y-1 py-1 pl-4">
        {one.steps.map((step, index) => (
          <div key={index} class="space-y-1">
            <p>{step.text}</p>
            {step.output === "" && <p>{t("No output")}</p>}
            {step.output && (
              <pre class="max-h-40 overflow-y-auto rounded border border-border bg-background p-1.5 whitespace-pre-wrap text-foreground [overflow-wrap:anywhere]">
                {step.output}
              </pre>
            )}
          </div>
        ))}
        {one.note && <p class="whitespace-pre-wrap text-foreground">{one.note}</p>}
        <div class="flex flex-wrap gap-1">
          <Links changes={one.changes} pullRequest={one.pullRequest} />
        </div>
      </div>
    </details>
  );
}
