// The form of a workflow: its steps, when it runs, and what a run may do.

import { useState } from "preact/hooks";
import { content, type ItemOf, newId } from "./drafts";
import { AutoMode, type Change, changer, TimeField } from "./editors";
import { Group, NumberField, Row, Segments, Select, Stepper, Switch, TextArea, TextField } from "./forms";
import { t } from "./i18n";
import { Icon } from "./parts";
import type { ChainWhen, CommandSlot, CommandStep, Isolation, ReviewStep, StepAgent, Trigger } from "./proto";
import { HeadButton } from "./settings";
import { projects } from "./store";
import {
  chainable,
  EVERY_DAY,
  isEveryDay,
  isOn,
  keyOf,
  MOST_COMMANDS,
  MOST_REVIEWS,
  movedCommand,
  movedReview,
  type Step,
  stepsOf,
  toggleDay,
  WEEKDAYS,
  withCommand,
  withoutCommand,
  withoutReview,
  withSlot,
  withTime,
} from "./workflow-steps";

type Workflow = ItemOf<"workflow">;
type Set = Change<"workflow">;

/** What the steps of a workflow can run on, and whether it can file tasks. */
export interface Allowed {
  agents: string[];
  tasks: boolean;
}

export function WorkflowForm({ item, allowed }: { item: Workflow; allowed: Allowed }) {
  const set = changer("workflow", item);
  return (
    <>
      <Group title={t("General")}>
        <Row label={t("Name")}>
          <TextField value={item.name} set={(name) => set({ name })} />
        </Row>
        <Row
          label={t("Enabled on this computer")}
          desc={t("Runs on its schedule only while muxel is open, in the window that has the project.")}
        >
          <Switch on={item.enabled} set={(enabled) => set({ enabled })} />
        </Row>
        <Row label={t("Project")}>
          <Select
            value={item.project_id}
            options={(projects.value ?? []).map(({ id, name }) => [id, name])}
            missing={item.project_name || t("In another workspace")}
            set={(project) => project && set({ project_id: project })}
          />
        </Row>
      </Group>
      <Steps item={item} set={set} allowed={allowed} />
      <Review item={item} set={set} />
      <Schedule item={item} set={set} />
      <EachRun item={item} set={set} tasks={allowed.tasks} />
    </>
  );
}

const reviewName = (review: ReviewStep, index: number): string =>
  review.name.trim() || t("Review {n}", { n: String(index + 1) });

const firstLine = (text: string): string => text.trim().split("\n", 1)[0] ?? "";

const commandName = ({ name, command }: CommandStep): string => name.trim() || firstLine(command) || t("New command");

function Steps({ item, set, allowed }: { item: Workflow; set: Set; allowed: Allowed }) {
  const [chosen, choose] = useState("author");
  const steps = stepsOf(item);
  const shown = steps.find((step) => keyOf(step) === chosen) ?? { kind: "author" };
  const { reviews, commands = [] } = item;
  const addReview = (): void => {
    const id = newId();
    const { agents } = allowed;
    // Another agent sees more than the one that did the work.
    const preset = agents.find((one) => one !== item.author.preset_id) ?? agents[0] ?? null;
    const agent: StepAgent = { preset_id: preset, auto_mode_presses: 0 };
    set({ reviews: [...reviews, { id, name: "", agent, prompt: "" }] });
    choose(id);
  };
  const addCommand = (): void => {
    const id = newId();
    set({ commands: withCommand(item, shown, id) });
    choose(id);
  };
  return (
    <section class="space-y-1.5">
      <h3 class="px-1 text-xs font-semibold text-muted-foreground">{t("Steps")}</h3>
      <div class="space-y-3 rounded-md border border-border bg-secondary p-2">
        <ol class="space-y-1">
          {steps.map((step) => (
            <li key={keyOf(step)}>
              <StepButton
                step={step}
                item={item}
                allowed={allowed}
                chosen={step === shown || (step.kind === "author" && shown.kind === "author")}
                choose={() => choose(keyOf(step))}
              />
            </li>
          ))}
        </ol>
        <div class="flex flex-wrap gap-2">
          <HeadButton disabled={reviews.length >= MOST_REVIEWS} onClick={addReview}>
            {t("Add review step")}
          </HeadButton>
          <HeadButton disabled={commands.length >= MOST_COMMANDS} onClick={addCommand}>
            {t("Add command")}
          </HeadButton>
        </div>
      </div>
      <StepForm key={keyOf(shown)} step={shown} item={item} set={set} allowed={allowed} />
    </section>
  );
}

const presetOf = (agent: StepAgent) => content.value?.presets.find(({ id }) => id === agent.preset_id);

/** What an agent is called that a step can't run on. */
function unusable(agent: StepAgent): string {
  const preset = presetOf(agent);
  if (preset) return t("{name} (cannot run a workflow)", { name: preset.name });
  if (!agent.preset_id) return t("No agent chosen");
  return agent.preset_name
    ? t("{name} (not on this computer)", { name: agent.preset_name })
    : t("Agent not on this computer");
}

function StepButton(props: { step: Step; item: Workflow; allowed: Allowed; chosen: boolean; choose(): void }) {
  const { step, item, allowed, chosen } = props;
  let name: string;
  let detail: string;
  let wrong = false;
  if (step.kind === "command") {
    name = commandName(step.command);
    detail = t("Command");
  } else {
    const agent = step.kind === "author" ? item.author : step.review.agent;
    name = step.kind === "author" ? t("Author") : reviewName(step.review, step.index);
    wrong = !agent.preset_id || !allowed.agents.includes(agent.preset_id);
    const preset = presetOf(agent)?.name ?? "";
    detail = wrong ? unusable(agent) : agent.model ? `${preset} · ${agent.model}` : preset;
  }
  const icon = { author: "bot.svg", review: "eye.svg", command: "square-terminal.svg" }[step.kind];
  return (
    <button
      type="button"
      aria-current={chosen}
      class={`flex w-full items-center gap-2 rounded border px-2 py-1.5 text-left pointer-coarse:py-2.5 ${chosen ? "border-primary bg-background" : "border-border hover:bg-muted"}`}
      onClick={props.choose}
    >
      <Icon name={icon} class="text-base text-muted-foreground" />
      <span class="min-w-0 flex-1 truncate">{name}</span>
      <span class={`max-w-[50%] flex-none truncate text-xs ${wrong ? "text-danger" : "text-muted-foreground"}`}>
        {detail}
      </span>
    </button>
  );
}

function StepForm({ step, item, set, allowed }: { step: Step; item: Workflow; set: Set; allowed: Allowed }) {
  switch (step.kind) {
    case "author":
      return (
        <Group>
          <AgentRow agent={item.author} allowed={allowed} set={(author) => set({ author })} />
          <Row label={t("Prompt")} stacked>
            <TextArea
              rows={8}
              hint={t("What the agent should do each run")}
              value={item.prompt}
              set={(prompt) => set({ prompt })}
            />
          </Row>
          <AgentMore agent={item.author} set={(author) => set({ author })} />
        </Group>
      );
    case "review": {
      const { review, index } = step;
      const { reviews } = item;
      const change = (more: Partial<ReviewStep>): void =>
        set({ reviews: reviews.map((one) => (one.id === review.id ? { ...one, ...more } : one)) });
      return (
        <Group>
          <Row label={t("Name")}>
            <TextField value={review.name} hint={t("Name (optional)")} set={(name) => change({ name })} />
          </Row>
          <AgentRow agent={review.agent} allowed={allowed} set={(agent) => change({ agent })} />
          <Row
            label={t("Prompt")}
            desc={t("What the reviewer should check. muxel adds how the verdict is reported.")}
            stacked
          >
            <TextArea
              rows={8}
              hint={t("What the reviewer should check")}
              value={review.prompt}
              set={(prompt) => change({ prompt })}
            />
          </Row>
          <AgentMore agent={review.agent} set={(agent) => change({ agent })} />
          <Order
            up={index > 0 && (() => set({ reviews: movedReview(reviews, review.id, -1) }))}
            down={index < reviews.length - 1 && (() => set({ reviews: movedReview(reviews, review.id, 1) }))}
            remove={() => set(withoutReview(item, review.id))}
          />
        </Group>
      );
    }
    case "command":
      return <CommandForm command={step.command} item={item} set={set} />;
  }
}

function CommandForm({ command, item, set }: { command: CommandStep; item: Workflow; set: Set }) {
  const { reviews, commands = [] } = item;
  const change = (more: Partial<CommandStep>): void =>
    set({ commands: commands.map((one) => (one.id === command.id ? { ...one, ...more } : one)) });
  const slots: [string, string][] = [
    ["author", t("Before the author")],
    ...reviews.map((review, index): [string, string] => [
      review.id,
      t("Before {step}", { step: reviewName(review, index) }),
    ]),
    ["end", t("At the end of the run")],
  ];
  const slot = (id: string): CommandSlot =>
    id === "author" || id === "end" ? { kind: id } : { kind: "review", id };
  const moved = (by: 1 | -1) => {
    const now = movedCommand(commands, command.id, by);
    return now !== commands && (() => set({ commands: now }));
  };
  return (
    <Group>
      <Row label={t("Name")}>
        <TextField value={command.name} hint={t("First line of the command")} set={(name) => change({ name })} />
      </Row>
      <Row
        label={t("Command")}
        desc={t(
          "Runs without a terminal in the run's folder, in your login shell on macOS and Linux and in cmd.exe on Windows. What it prints goes to the next step.",
        )}
        stacked
      >
        <TextArea
          rows={4}
          code
          hint={t("What to run, for example: cargo test")}
          value={command.command}
          set={(command) => change({ command })}
        />
      </Row>
      <Row label={t("Runs")}>
        <Select
          value={command.before.kind === "review" ? command.before.id : command.before.kind}
          options={slots}
          missing={t("Before a review that is gone")}
          set={(id) => id && set({ commands: withSlot(commands, command.id, slot(id)) })}
        />
      </Row>
      <Row label={t("Time limit (minutes)")}>
        <NumberField
          value={command.timeout_minutes || null}
          most={120}
          set={(minutes) => change({ timeout_minutes: minutes ?? 0 })}
        />
      </Row>
      <Row
        label={t("Stop the run if it fails")}
        desc={t("Off: the run goes on and the next step is told how the command ended.")}
      >
        <Switch on={command.stop_on_failure} set={(on) => change({ stop_on_failure: on })} />
      </Row>
      <Order
        up={moved(-1)}
        down={moved(1)}
        remove={() => set({ commands: withoutCommand(commands, command.id) })}
      />
    </Group>
  );
}

/** Buttons below a step that isn't the author's. */
function Order(props: { up: false | (() => void); down: false | (() => void); remove(): void }) {
  const { up, down, remove } = props;
  return (
    <div class="flex flex-wrap gap-2 px-3 py-2.5">
      <HeadButton disabled={!up} onClick={() => up && up()}>
        {t("Move up")}
      </HeadButton>
      <HeadButton disabled={!down} onClick={() => down && down()}>
        {t("Move down")}
      </HeadButton>
      <span class="flex-1" />
      <HeadButton danger onClick={remove}>
        {t("Remove")}
      </HeadButton>
    </div>
  );
}

function AgentRow({ agent, allowed, set }: { agent: StepAgent; allowed: Allowed; set(agent: StepAgent): void }) {
  const usable = (content.value?.presets ?? []).filter(({ id }) => allowed.agents.includes(id));
  return (
    <Row label={t("Agent")} desc={t("A workflow step can use a Claude, Codex, Grok or Antigravity agent.")}>
      <Select
        value={agent.preset_id}
        options={usable.map(({ id, name }) => [id, name])}
        missing={unusable(agent)}
        set={(preset) => preset && set({ ...agent, preset_id: preset, preset_name: undefined })}
      />
    </Row>
  );
}

/** What an agent is started with, where that isn't what its preset says. */
function AgentMore({ agent, set }: { agent: StepAgent; set(agent: StepAgent): void }) {
  const preset = presetOf(agent);
  return (
    <>
      <Row label={t("Model")}>
        <TextField
          value={agent.model ?? ""}
          hint={preset?.model || t("Model (optional)")}
          set={(model) => set({ ...agent, model: model || undefined })}
        />
      </Row>
      <Row label={t("Effort")}>
        <TextField
          value={agent.effort ?? ""}
          hint={preset?.effort || t("Effort (optional)")}
          set={(effort) => set({ ...agent, effort: effort || undefined })}
        />
      </Row>
      <AutoMode presses={agent.auto_mode_presses} set={(presses) => set({ ...agent, auto_mode_presses: presses })} />
    </>
  );
}

function Review({ item, set }: { item: Workflow; set: Set }) {
  return (
    <Group title={t("Review")}>
      <Row
        label={t("Fix rounds")}
        desc={t("How many times a run may send the author back to fix what a review found.")}
      >
        <Stepper value={item.max_fix_rounds} most={5} set={(rounds) => set({ max_fix_rounds: rounds })} />
      </Row>
      <Row label={t("Step time limit (minutes)")}>
        <NumberField
          value={item.step_timeout_minutes || null}
          most={720}
          set={(minutes) => set({ step_timeout_minutes: minutes ?? 0 })}
        />
      </Row>
    </Group>
  );
}

const weekdays = (): string[] => [t("Mon"), t("Tue"), t("Wed"), t("Thu"), t("Fri"), t("Sat"), t("Sun")];

const toggle = (on: boolean): string =>
  `rounded border px-2 py-1 pointer-coarse:py-2 ${on ? "border-primary bg-primary/15" : "border-border text-muted-foreground hover:text-foreground"}`;

function Schedule({ item, set }: { item: Workflow; set: Set }) {
  const { schedule } = item;
  const { trigger, days } = schedule;
  const start: Record<Trigger["kind"], Trigger> = {
    manual: { kind: "manual" },
    every_minutes: { kind: "every_minutes", minutes: 30 },
    every_hours: { kind: "every_hours", hours: 1 },
    at: { kind: "at", times: [{ hour: 9, minute: 0 }] },
  };
  const kinds: [Trigger["kind"], string][] = [
    ["manual", t("Manual")],
    ["every_minutes", t("Every N minutes")],
    ["every_hours", t("Every N hours")],
    ["at", t("At times")],
  ];
  const setTrigger = (trigger: Trigger): void => set({ schedule: { ...schedule, trigger } });
  const setDays = (days: number): void => set({ schedule: { ...schedule, days } });
  const all = content.value?.workflows ?? [];
  const { after } = item;
  return (
    <Group title={t("Schedule")}>
      <Row label={t("Repeat")} stacked>
        <Segments value={trigger.kind} options={kinds} set={(kind) => setTrigger(start[kind])} />
      </Row>
      {trigger.kind === "every_minutes" && (
        <Row label={t("Every")} warn={trigger.minutes < 5 ? t("At least 5 minutes.") : null}>
          <NumberField
            value={trigger.minutes || null}
            most={100_000}
            set={(minutes) => setTrigger({ kind: "every_minutes", minutes: minutes ?? 0 })}
          />
          <span class="text-muted-foreground">{t("minutes")}</span>
        </Row>
      )}
      {trigger.kind === "every_hours" && (
        <Row label={t("Every")}>
          <NumberField
            value={trigger.hours || null}
            most={10_000}
            set={(hours) => setTrigger({ kind: "every_hours", hours: hours ?? 0 })}
          />
          <span class="text-muted-foreground">{t("hours")}</span>
        </Row>
      )}
      {trigger.kind === "at" && <Times trigger={trigger} set={setTrigger} />}
      {trigger.kind !== "manual" && (
        <Row label={t("Days")} stacked>
          <div class="flex flex-wrap gap-1.5">
            {weekdays().map((name, day) => (
              <button
                key={name}
                type="button"
                aria-pressed={isOn(days, day)}
                class={toggle(isOn(days, day))}
                onClick={() => setDays(toggleDay(days, day))}
              >
                {name}
              </button>
            ))}
            <span class="w-2" />
            <button type="button" class={toggle(isEveryDay(days))} onClick={() => setDays(EVERY_DAY)}>
              {t("Every day")}
            </button>
            <button type="button" class={toggle(days === WEEKDAYS)} onClick={() => setDays(WEEKDAYS)}>
              {t("Weekdays")}
            </button>
          </div>
        </Row>
      )}
      <Row
        label={t("Only when the project changed")}
        desc={t("Skip a run when the project's latest commit has not changed since the last run.")}
      >
        <Switch on={item.only_when_changed} set={(on) => set({ only_when_changed: on })} />
      </Row>
      <Row label={t("Runs per day")} desc={t("0 means no limit.")}>
        <NumberField
          value={item.max_runs_per_day}
          most={1000}
          set={(runs) => set({ max_runs_per_day: runs ?? 0 })}
        />
      </Row>
      <Row label={t("Also run after")}>
        <Select
          value={after?.workflow_id ?? null}
          options={chainable(item, all).map(({ id, name }) => [id, name])}
          none={t("None")}
          missing={t("(deleted workflow)")}
          set={(id) => set({ after: id ? { workflow_id: id, when: after?.when ?? "finished" } : undefined })}
        />
      </Row>
      {after && (
        <Row label={t("Run when it")}>
          <Segments<ChainWhen>
            value={after.when}
            options={[
              ["finished", t("finishes")],
              ["passed", t("passes review")],
            ]}
            set={(when) => set({ after: { ...after, when } })}
          />
        </Row>
      )}
    </Group>
  );
}

function Times({ trigger, set }: { trigger: Extract<Trigger, { kind: "at" }>; set(trigger: Trigger): void }) {
  const [next, setNext] = useState({ hour: 12, minute: 0 });
  const { times } = trigger;
  const two = (value: number): string => String(value).padStart(2, "0");
  return (
    <Row label={t("Times")} desc={t("In the time zone of the computer muxel runs on.")} stacked>
      <div class="flex flex-wrap items-center gap-1.5">
        {times.map((time, at) => {
          const name = `${two(time.hour)}:${two(time.minute)}`;
          return (
            <button
              key={name}
              type="button"
              class="flex items-center gap-1 rounded border border-border bg-background px-2 py-1 hover:bg-muted pointer-coarse:py-2"
              title={t("Remove {time}", { time: name })}
              aria-label={t("Remove {time}", { time: name })}
              onClick={() => set({ kind: "at", times: times.filter((_, other) => other !== at) })}
            >
              {name}
              <Icon name="close.svg" class="text-xs text-muted-foreground" />
            </button>
          );
        })}
        {!times.length && <span class="text-xs text-muted-foreground">{t("No times yet.")}</span>}
        <span class="w-2" />
        <TimeField hour={next.hour} minute={next.minute} set={(hour, minute) => setNext({ hour, minute })} />
        <HeadButton onClick={() => set({ kind: "at", times: withTime(times, next) })}>{t("Add")}</HeadButton>
      </div>
    </Row>
  );
}

function EachRun({ item, set, tasks }: { item: Workflow; set: Set; tasks: boolean }) {
  const draftPr = item.on_pass === "draft_pr";
  const mayDraft = item.isolation === "worktree" && item.reviews.length > 0;
  const where: [Isolation, string][] = [
    ["worktree", t("New worktree")],
    ["in_place", t("Project folder")],
  ];
  return (
    <Group title={t("Each run")}>
      <Row label={t("Run in")}>
        <Segments value={item.isolation} options={where} set={(isolation) => set({ isolation })} />
      </Row>
      <Row
        label={t("Open a draft pull request")}
        desc={t("When every review passes. Otherwise the changes stay where they are.")}
        warn={mayDraft ? null : t("A draft pull request needs a new worktree and at least one review step.")}
      >
        <Switch
          on={draftPr}
          disabled={!mayDraft && !draftPr}
          set={(on) => set({ on_pass: on ? "draft_pr" : "nothing" })}
        />
      </Row>
      <Row
        label={t("File a task when a review still wants changes")}
        warn={tasks ? null : t("Tasks need muxel Cloud, with sync on your plan.")}
      >
        <Switch
          on={item.task_on_changes}
          disabled={!tasks && !item.task_on_changes}
          set={(on) => set({ task_on_changes: on })}
        />
      </Row>
      <Row label={t("Keep the run's panes open")}>
        <Switch on={item.keep_panes} set={(on) => set({ keep_panes: on })} />
      </Row>
    </Group>
  );
}
