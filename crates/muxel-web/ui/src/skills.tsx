// Agents' skills: those that are there, and others to install.

import { useEffect, useState } from "preact/hooks";
import { confirm } from "./dialogs";
import { content } from "./drafts";
import { Check, Group, Select, TextField } from "./forms";
import { t } from "./i18n";
import { webLink } from "./local";
import { type AnswerTo, look } from "./look";
import { DialogButton } from "./menu";
import { Icon } from "./parts";
import type { FoundSkills, Skill, SkillAgent, Skills, SkillsAct, SkillsOf, SkillUpdates } from "./proto";
import { HeadButton } from "./settings";
import { projects } from "./store";

const HERE = "here";
const MINE = "mine";

export function SkillsPage() {
  const [host, setHost] = useState<string | null>(null);
  const [inProject, setProject] = useState<string | null>(null);
  const hosts: [string, string][] = (content.value?.hosts ?? []).map(({ id, name }) => [id, name]);
  // A project's folder means something on its own computer only.
  const there = (content.value?.projects ?? []).filter((one) => (one.host ?? null) === host);
  const names = new Map((projects.value ?? []).map(({ id, name }) => [id, name]));
  return (
    <div class="mx-auto max-w-3xl space-y-4">
      <div class="flex flex-wrap gap-2">
        <div class="w-52">
          <Select
            label={t("Computer")}
            value={host ?? HERE}
            options={[[HERE, t("This muxel's computer")], ...hosts]}
            set={(id) => {
              setHost(id === HERE ? null : id);
              setProject(null);
            }}
          />
        </div>
        <div class="w-52">
          <Select
            label={t("Whose skills")}
            value={inProject ?? MINE}
            options={[[MINE, t("Yours, in every project")], ...there.map(({ id }): [string, string] => [id, names.get(id) ?? id])]}
            set={(id) => setProject(id === MINE ? null : id)}
          />
        </div>
      </div>
      <Of key={`${host} ${inProject}`} of={{ host, project: inProject }} />
    </div>
  );
}

const reason = (error: unknown): string => (error instanceof Error ? error.message : String(error));

function Of({ of }: { of: SkillsOf }) {
  const [now, setNow] = useState<Skills | null>(null);
  const [why, setWhy] = useState<string[]>([]);
  const [notes, setNotes] = useState<string[]>([]);
  /** What is being done. One change at a time: each looks at the disk first. */
  const [busy, setBusy] = useState<string | null>(null);
  const [updates, setUpdates] = useState<SkillUpdates | null>(null);
  const [agents, setAgents] = useState<string[] | null>(null);
  const attempt = async (name: string, what: () => Promise<void>): Promise<void> => {
    setBusy(name);
    setWhy([]);
    setNotes([]);
    try {
      await what();
    } catch (error) {
      setWhy([reason(error)]);
    }
    setBusy(null);
  };
  const read = async (): Promise<void> => setNow(await look({ about: "skills", of }));
  useEffect(() => void attempt("read", read), []);
  const change = (name: string, act: SkillsAct): Promise<void> =>
    attempt(name, async () => {
      const told: AnswerTo<{ about: "changeSkills"; of: SkillsOf; act: SkillsAct }> = await look({
        about: "changeSkills",
        of,
        act,
      });
      setNow(told.now);
      setWhy(told.failed);
      setNotes(told.notes);
      if (act.kind === "update" && !told.failed.length) {
        setUpdates((all) => all && { ...all, available: all.available.filter((id) => id !== act.id) });
      }
    });
  const said = (
    <div role="status">
      {why.map((line) => (
        <p key={line} class="text-xs whitespace-pre-wrap text-danger">
          {line}
        </p>
      ))}
      {notes.map((line) => (
        <p key={line} class="text-xs whitespace-pre-wrap text-warning">
          {line}
        </p>
      ))}
    </div>
  );
  if (!now) return busy ? <p class="text-muted-foreground">{t("Looking for skills…")}</p> : said;
  const to = agents ?? now.agents.map(({ id }) => id);
  return (
    <>
      <div class="flex flex-wrap items-center justify-end gap-2">
        <HeadButton
          disabled={busy !== null}
          onClick={() =>
            void attempt("updates", async () => setUpdates(await look({ about: "skillUpdates", of })))
          }
        >
          {busy === "updates" ? t("Checking…") : t("Check for updates")}
        </HeadButton>
        <HeadButton disabled={busy !== null} onClick={() => void attempt("read", read)}>
          {busy === "read" ? t("Refreshing…") : t("Refresh")}
        </HeadButton>
      </div>
      {now.warning && <p class="text-xs text-warning">{now.warning}</p>}
      {said}
      {updates && !updates.available.length && !updates.trouble.length && (
        <p class="text-xs text-muted-foreground">{t("Everything is up to date.")}</p>
      )}
      <Group title={t("Installed")}>
        {now.skills.length === 0 && <p class="px-3 py-2.5 text-muted-foreground">{t("No skills yet.")}</p>}
        {now.skills.map((skill) => (
          <Installed
            key={skill.id}
            skill={skill}
            agents={now.agents}
            busy={busy}
            update={updates?.available.includes(skill.id) ?? false}
            trouble={updates?.trouble.find(([id]) => id === skill.id)?.[1] ?? null}
            change={(act) => void change(skill.id, act)}
          />
        ))}
      </Group>
      <Group title={t("Install for")}>
        <div class="px-3 py-2">
          <Agents all={now.agents} on={to} set={setAgents} />
          <p class="mt-1 text-xs text-muted-foreground">
            {now.agents.length
              ? t(
                  "Some agents also read other agents' skills folders, so a skill can reach a few more agents than you pick.",
                )
              : t("No agent that uses skills is installed here.")}
          </p>
        </div>
      </Group>
      <FromRepository
        now={now}
        busy={busy}
        ready={to.length > 0}
        find={(source, done) =>
          void attempt("find", async () => done(await look({ about: "findSkills", source })))
        }
        install={(found, picks) => void change("install", { kind: "install", found, picks, agents: to })}
      />
      <Recommended
        now={now}
        busy={busy}
        ready={to.length > 0}
        install={(id) => void change(`recommended ${id}`, { kind: "installRecommended", id, agents: to })}
      />
    </>
  );
}

function Agents(props: { all: SkillAgent[]; on: string[]; disabled?: boolean; set(on: string[]): void }) {
  const { all, on, set } = props;
  return (
    <div class="flex flex-wrap gap-x-4">
      {all.map(({ id, label, icon }) => (
        <Check
          key={id}
          on={on.includes(id)}
          disabled={props.disabled}
          set={(is) => set(is ? [...on, id] : on.filter((one) => one !== id))}
        >
          <span class="flex items-center gap-1.5">
            <Icon name={icon} class="text-sm" />
            {label}
          </span>
        </Check>
      ))}
    </div>
  );
}

function Installed(props: {
  skill: Skill;
  agents: SkillAgent[];
  busy: string | null;
  update: boolean;
  trouble: string | null;
  change(act: SkillsAct): void;
}) {
  const { skill, agents, busy, change } = props;
  const { id } = skill;
  const from = [
    skill.source,
    skill.updated && t("updated {when}", { when: skill.updated }),
    skill.license && t("License: {license}", { license: skill.license }),
  ];
  const remove = (): void =>
    confirm({
      title: t("Remove “{name}”?", { name: skill.name }),
      text: t("The skill's folder is deleted for every agent that has it here."),
      go: t("Remove"),
      done: () => change({ kind: "remove", id }),
    });
  return (
    <details class="group px-3 py-2">
      <summary class="flex cursor-pointer list-none items-center gap-2 pointer-coarse:py-1.5">
        <Icon name="chevron-right.svg" class="transition-transform group-open:rotate-90" />
        <span class="min-w-0 flex-1">
          <span class="font-medium">{skill.name}</span>
          <span class="block truncate text-xs text-muted-foreground">{skill.description}</span>
        </span>
        {props.update && <span class="flex-none text-xs text-primary">{t("Update available")}</span>}
        {busy === id && <span class="flex-none text-xs text-muted-foreground">{t("Working…")}</span>}
      </summary>
      <div class="mt-2 space-y-2 pl-6">
        <p class="text-muted-foreground">{skill.description}</p>
        {props.trouble && <p class="text-xs text-warning">{props.trouble}</p>}
        <p class="text-xs text-muted-foreground">
          {from.filter(Boolean).join(" · ")}{" "}
          {skill.sourcePage && (
            <a class="text-primary underline" href={webLink(skill.sourcePage)} target="_blank" rel="noreferrer">
              {t("Open its page")}
            </a>
          )}
        </p>
        <ul class="font-mono text-xs break-all text-muted-foreground">
          {skill.places.map((place) => (
            <li key={place}>{place}</li>
          ))}
        </ul>
        {skill.managed ? (
          <p class="text-xs text-warning">{skill.managed}</p>
        ) : (
          <>
            <Agents
              all={agents}
              on={skill.agents}
              disabled={busy !== null}
              // Without any agent it would be nowhere.
              set={(on) => (on.length ? change({ kind: "setAgents", id, agents: on }) : remove())}
            />
            <div class="flex gap-2">
              {props.update && (
                <HeadButton disabled={busy !== null} onClick={() => change({ kind: "update", id })}>
                  {t("Update")}
                </HeadButton>
              )}
              <HeadButton danger disabled={busy !== null} onClick={remove}>
                {t("Remove")}
              </HeadButton>
            </div>
          </>
        )}
      </div>
    </details>
  );
}

function FromRepository(props: {
  now: Skills;
  busy: string | null;
  ready: boolean;
  find(source: string, done: (found: FoundSkills) => void): void;
  install(found: string, picks: number[]): void;
}) {
  const { busy } = props;
  const [source, setSource] = useState("");
  const [found, setFound] = useState<FoundSkills | null>(null);
  const [picks, setPicks] = useState<number[]>([]);
  return (
    <Group title={t("From GitHub or a git repository")}>
      <div class="space-y-2 px-3 py-2.5">
        <form
          class="flex items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            props.find(source, (found) => {
              setFound(found);
              // A single one is what was meant.
              setPicks(found.skills.length === 1 ? [0] : []);
            });
          }}
        >
          <TextField label={t("Repository")} hint="owner/repo" value={source} set={setSource} />
          <DialogButton submit disabled={busy !== null || !source.trim()}>
            {busy === "find" ? t("Fetching…") : t("Find skills")}
          </DialogButton>
        </form>
        <p class="text-xs text-muted-foreground">
          {t(
            "owner/repo, owner/repo@skill, a GitHub URL (also …/tree/branch/folder), or any git URL. Uses your git login.",
          )}
        </p>
        {found && (
          <>
            <h4 class="font-medium">{found.source}</h4>
            {found.skills.map((skill, at) => {
              const there = props.now.skills.some(({ id }) => id === skill.id);
              const notes = there ? [...skill.notes, t("Replaces the installed copy")] : skill.notes;
              return (
                <Check
                  key={skill.id}
                  on={picks.includes(at)}
                  set={(is) => setPicks(is ? [...picks, at].sort((a, b) => a - b) : picks.filter((one) => one !== at))}
                >
                  <span class="font-medium">{skill.id}</span>
                  <span class="block text-xs text-muted-foreground">{skill.description}</span>
                  {notes.length > 0 && <span class="block text-xs text-warning">{notes.join(" · ")}</span>}
                </Check>
              );
            })}
            <div class="flex justify-end">
              <DialogButton
                kind="primary"
                disabled={busy !== null || !picks.length || !props.ready}
                onClick={() => props.install(found.id, picks)}
              >
                {busy === "install" ? t("Installing…") : t("Install {n}", { n: String(picks.length) })}
              </DialogButton>
            </div>
          </>
        )}
      </div>
    </Group>
  );
}

function Recommended(props: { now: Skills; busy: string | null; ready: boolean; install(id: string): void }) {
  const categories = [...new Set(props.now.recommended.map(({ category }) => category))];
  return (
    <>
      {categories.map((category) => (
        <Group key={category} title={`${t("Recommended")} · ${category}`}>
          {props.now.recommended
            .filter((one) => one.category === category)
            .map(({ id, title, description, page, installed }) => (
              <div key={id} class="flex items-center gap-3 px-3 py-2">
                <div class="min-w-0 flex-1">
                  <a class="font-medium hover:underline" href={page} target="_blank" rel="noreferrer">
                    {title}
                  </a>
                  <p class="text-xs text-muted-foreground">{description}</p>
                </div>
                <HeadButton
                  disabled={installed || props.busy !== null || !props.ready}
                  onClick={() => props.install(id)}
                >
                  {installed
                    ? t("Installed")
                    : props.busy === `recommended ${id}`
                      ? t("Installing…")
                      : t("Install")}
                </HeadButton>
              </div>
            ))}
        </Group>
      ))}
    </>
  );
}
