// All of a workflow that a team shares, to read before it runs here by itself.

import { useEffect, useState } from "preact/hooks";
import { content } from "./drafts";
import { Check, Select } from "./forms";
import { t } from "./i18n";
import { look } from "./look";
import { cancelLabel, closeDialog, Dialog, DialogButton, dialog } from "./menu";
import type { CommandStep, TeamItem, TeamPicks, TeamWorkflow, WorkflowPin, WorkflowStepContent } from "./proto";
import { connection, touched } from "./session";
import { projects } from "./store";
import type { Allowed } from "./workflow-editor";

export function readTeamWorkflow(of: TeamItem, allowed: Allowed): void {
  dialog.value = <Review of={of} allowed={allowed} />;
}

const reason = (error: unknown): string => (error instanceof Error ? error.message : String(error));
const yesNo = (is: boolean): string => (is ? t("Yes") : t("No"));

function Review({ of, allowed }: { of: TeamItem; allowed: Allowed }) {
  const [read, setRead] = useState<TeamWorkflow | null>(null);
  const [picks, setPicks] = useState<TeamPicks | null>(null);
  const [why, setWhy] = useState<string | null>(null);
  const [going, setGoing] = useState(false);
  /** Show it as it is now, with what was picked already. */
  const show = async (): Promise<boolean> => {
    const now = await look({ about: "teamWorkflow", of });
    const { version, project, agents, draftPr, fileTask } = now;
    const before = read?.version;
    setRead(now);
    setPicks((made) => (made ? { ...made, version } : { version, project: project ?? "", agents, draftPr, fileTask }));
    return before !== undefined && before !== version;
  };
  useEffect(() => void show().catch((error: unknown) => setWhy(reason(error))), []);
  const go = async (): Promise<void> => {
    if (!picks || !read) return;
    setGoing(true);
    try {
      const draftPr = picks.draftPr && read.content.reviews.length > 0;
      await connection.value?.run({ name: "switchOnTeamWorkflow", of, picks: { ...picks, draftPr } });
      touched.value++;
      return closeDialog();
    } catch (error) {
      const other = await show().catch(() => false);
      setWhy(
        other
          ? t("Your team changed this workflow while you were looking. This is the new version.")
          : reason(error),
      );
    }
    setGoing(false);
  };
  return (
    <Dialog
      title={read ? t("Switch on workflow “{name}”", { name: read.name }) : t("Switch on workflow")}
      cancel={closeDialog}
      large
    >
      <div class="min-h-0 flex-1 overflow-y-auto">
        {read && picks && (
          <All read={read} picks={picks} allowed={allowed} set={(more) => setPicks({ ...picks, ...more })} />
        )}
      </div>
      <footer class="mt-3 flex flex-none flex-wrap items-center justify-end gap-2">
        <p class="min-w-0 flex-1 text-xs text-warning" role="alert">
          {why}
        </p>
        <DialogButton onClick={closeDialog}>{cancelLabel()}</DialogButton>
        <DialogButton kind="primary" disabled={!picks?.project || going} onClick={() => void go()}>
          {t("Switch on")}
        </DialogButton>
      </footer>
    </Dialog>
  );
}

const Text = ({ children }: { children: string }) => (
  <pre class="rounded border border-border bg-background p-2 text-xs whitespace-pre-wrap [overflow-wrap:anywhere]">
    {children}
  </pre>
);

function Facts({ facts }: { facts: [string, string][] }) {
  return (
    <dl class="grid grid-cols-[auto_1fr] gap-x-2 gap-y-1">
      {facts.map(([label, value]) => (
        <div key={label} class="contents">
          <dt class="text-muted-foreground">{label}</dt>
          <dd class="min-w-0 break-words">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

function All(props: { read: TeamWorkflow; picks: TeamPicks; allowed: Allowed; set(more: Partial<TeamPicks>): void }) {
  const { read, picks, allowed, set } = props;
  const { content: shown } = read;
  const { reviews, commands = [] } = shown;
  const step = (title: string, of: string | null, agent: WorkflowStepContent, prompt: string) => (
    <section key={of} class="space-y-2 rounded border border-border p-3">
      <h3 class="font-semibold">{title}</h3>
      <Agent of={of} agent={agent} picks={picks} allowed={allowed} set={set} />
      <Text>{prompt}</Text>
    </section>
  );
  const where = ({ before }: CommandStep): string => {
    if (before.kind === "author") return t("Before the author");
    if (before.kind === "end") return t("At the end of the run");
    const at = reviews.findIndex(({ id }) => id === before.id);
    const review = reviews[at];
    if (!review) return t("Before a review that is gone");
    return t("Before {step}", { step: review.name.trim() || t("Review {n}", { n: String(at + 1) }) });
  };
  const here = (projects.value ?? []).filter(({ remote }) => !remote);
  return (
    <div class="mx-auto max-w-3xl space-y-3">
      <p class="text-muted-foreground">
        {t(
          "This workflow comes from {team}. It will run in the project you pick, on the schedule below, and nothing of it is left out. Check all of it:",
          { team: read.team },
        )}
      </p>
      {read.changes && (
        <p class="text-warning">{t("Since you approved it, its {changes} changed.", { changes: read.changes })}</p>
      )}
      {step(t("Author"), null, shown.author, shown.prompt)}
      {reviews.map((review, index) => {
        const title = t("Review {n}", { n: String(index + 1) });
        const name = review.name.trim();
        return step(name ? `${title} · ${name}` : title, review.id, review.agent, review.prompt);
      })}
      {commands.length > 0 && (
        <section class="space-y-2">
          <h3 class="font-semibold">{t("Commands this workflow runs on your computer")}</h3>
          <p class="text-xs text-muted-foreground">
            {t(
              "Each runs without a terminal in the folder of the run, in your login shell on macOS and Linux and in cmd.exe on Windows.",
            )}
          </p>
          {commands.map((command, index) => {
            const title = t("Command {n}", { n: String(index + 1) });
            const name = command.name.trim();
            return (
              <section key={command.id} class="space-y-2 rounded border border-border p-3">
                <h4 class="font-medium">{name ? `${title} · ${name}` : title}</h4>
                <Facts
                  facts={[
                    [t("Runs:"), where(command)],
                    [t("Time limit (minutes):"), String(command.timeout_minutes)],
                    [t("Stops the run if it fails:"), yesNo(command.stop_on_failure)],
                  ]}
                />
                <Text>{command.command}</Text>
              </section>
            );
          })}
        </section>
      )}
      <Facts
        facts={[
          [t("Schedule:"), read.schedule],
          [t("Fix rounds:"), String(shown.max_fix_rounds)],
          [t("Runs per day:"), shown.max_runs_per_day ? String(shown.max_runs_per_day) : t("No limit")],
          [t("Step time limit (minutes):"), String(shown.step_timeout_minutes)],
          [t("Only when the project changed:"), yesNo(shown.only_when_changed)],
          [t("Keep the run's panes open:"), yesNo(shown.keep_panes)],
        ]}
      />
      <p>{t("Runs in a new worktree of the project each time.")}</p>
      <section class="space-y-2 rounded border border-border p-3">
        <h3 class="font-semibold">{t("Project")}</h3>
        {here.length ? (
          <Select
            label={t("Project")}
            value={picks.project || null}
            options={here.map(({ id, name }) => [id, name])}
            set={(project) => project && set({ project })}
          />
        ) : (
          <p class="text-muted-foreground">{t("Open a local project first.")}</p>
        )}
        <Check
          on={picks.draftPr && reviews.length > 0}
          disabled={!reviews.length}
          set={(draftPr) => set({ draftPr })}
        >
          {t("Open a draft pull request when every review passes")}
        </Check>
        {(allowed.tasks || picks.fileTask) && (
          <Check on={picks.fileTask} set={(fileTask) => set({ fileTask })}>
            {t("File a task when a review asks for changes")}
          </Check>
        )}
      </section>
    </div>
  );
}

/** What a step runs on: the agent of that name here, or else one to pick. */
function Agent(props: {
  of: string | null;
  agent: WorkflowStepContent;
  picks: TeamPicks;
  allowed: Allowed;
  set(more: Partial<TeamPicks>): void;
}) {
  const { of, agent, picks, allowed, set } = props;
  const presets = content.value?.presets ?? [];
  const named = presets.some(({ name }) => name === agent.preset);
  const isMine = (pin: WorkflowPin): boolean => (pin.review ?? null) === of;
  const facts: [string, string][] = [[t("Agent:"), agent.preset]];
  if (agent.model) facts.push([t("Model:"), agent.model]);
  if (agent.effort) facts.push([t("Effort:"), agent.effort]);
  if (agent.auto_mode_presses) {
    facts.push([
      t("Auto mode:"),
      t("{n} Shift+Tab presses at startup", { n: String(agent.auto_mode_presses) }),
    ]);
  }
  return (
    <>
      <Facts facts={facts} />
      {!named && (
        <div class="space-y-1">
          <p class="text-muted-foreground">
            {t("No agent on this computer has that name. Pick the one this step runs on:")}
          </p>
          <Select
            label={t("Agent")}
            value={picks.agents.find(isMine)?.preset_id ?? null}
            options={presets.filter(({ id }) => allowed.agents.includes(id)).map(({ id, name }) => [id, name])}
            set={(preset) =>
              preset &&
              set({
                agents: [...picks.agents.filter((pin) => !isMine(pin)), { review: of ?? undefined, preset_id: preset }],
              })
            }
          />
        </div>
      )}
    </>
  );
}
