// What the desktop's Settings lists, to edit here too. muxel's own preferences stay there.

import { batch, signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { DeviceSettings } from "./device-settings";
import { confirm } from "./dialogs";
import { content, discard, drafts, edit, type ItemOf, itemsOf, newId, save, useContent } from "./drafts";
import {
  HostForm,
  IdentityForm,
  LoopForm,
  PresetForm,
  presetName,
  RunnerForm,
  scheduleText,
  SnippetForm,
  TestHost,
} from "./editors";
import { t } from "./i18n";
import { Libraries } from "./libraries";
import type { Item } from "./menu";
import { Icon, Notice, SmallButton } from "./parts";
import { ProjectList } from "./project-settings";
import type { SavedItem, SavedKind } from "./proto";
import { narrow } from "./screen";
import { report, run } from "./session";
import { SkillsPage } from "./skills";
import { launcher, project, projects, update, view } from "./store";
import { showUpdate } from "./updates";

/** Kinds with a form here. A workflow has a view of its own. */
type Listed = Exclude<SavedKind, "workflow">;
export type Section = Listed | "skill" | "library" | "project" | "browser";

const section = signal<Section | null>(null);
/** The item that is open, by section. */
const chosen = signal<Partial<Record<Section, string | null>>>({});

export function openSettings(at: Section | null = null, id: string | null = null): void {
  batch(() => {
    if (at) section.value = at;
    if (at && id) chosen.value = { ...chosen.value, [at]: id };
    view.value = "settings";
  });
}

const choose = (at: Section, id: string | null): void => void (chosen.value = { ...chosen.value, [at]: id });

interface About {
  title: string;
  icon: string;
  /** Says what they are, above the list. */
  text: string;
}

const about = (at: Section): About =>
  ({
    preset: { title: t("Agents"), icon: "bot.svg", text: t("What can be launched in a pane, and how.") },
    skill: { title: t("Skills"), icon: "sparkles.svg", text: t("Instructions that agents load when they need them.") },
    runner: { title: t("Runners"), icon: "play.svg", text: t("Tasks that start an agent with a prompt.") },
    snippet: {
      title: t("Snippets"),
      icon: "square-terminal.svg",
      text: t("Text to type into a pane that is already open."),
    },
    loop: { title: t("Loops"), icon: "refresh.svg", text: t("Prompts that run on a schedule.") },
    library: {
      title: t("Libraries"),
      icon: "book-open.svg",
      text: t("Runners, snippets and loops from shared git repositories."),
    },
    host: { title: t("Hosts"), icon: "network.svg", text: t("SSH hosts, for projects on other computers.") },
    identity: { title: t("Identities"), icon: "circle-user.svg", text: t("Logins that several hosts can share.") },
    project: { title: t("Projects"), icon: "folder.svg", text: t("Each project of this workspace.") },
    browser: { title: t("This browser"), icon: "globe.svg", text: t("Alerts and speech in this browser.") },
  })[at];

const groups = (): [string, Section[]][] => [
  [t("Agents and automation"), ["preset", "skill", "runner", "snippet", "loop", "library"]],
  [t("Remote"), ["host", "identity"]],
  [t("Workspace"), ["project"]],
  [t("On this device"), ["browser"]],
];

/** Each page of it, to find by name. */
export const settingsItems = (): Item[] =>
  groups()
    .flatMap(([, sections]) => sections)
    .map((at) => ({
      label: about(at).title,
      icon: about(at).icon,
      mark: t("Settings"),
      act: () => openSettings(at),
    }));

function count(at: Section): number | null {
  switch (at) {
    case "skill":
    case "browser":
      return null;
    case "library":
      return content.value?.libraries.length ?? null;
    case "project":
      return projects.value?.length ?? null;
    default:
      return content.value && itemsOf(at).length;
  }
}

export function Settings() {
  const why = useContent();
  const at = section.value ?? (narrow.value ? null : "preset");
  if (!content.value) return <Notice title={why ?? t("Loading…")} />;
  const page = at && <Page key={at} at={at} />;
  if (narrow.value) return page || <Sections at={null} />;
  return (
    <div class="flex h-full rounded border border-border">
      <div class="w-48 flex-none border-r border-border">
        <Sections at={at} />
      </div>
      <div class="min-w-0 flex-1">{page}</div>
    </div>
  );
}

function Sections({ at }: { at: Section | null }) {
  return (
    <nav class="h-full overflow-y-auto bg-sidebar p-1.5" aria-label={t("Settings")}>
      {groups().map(([title, sections]) => (
        <section key={title} class="mb-2">
          <h2 class="px-2 pt-1.5 pb-1 text-xs font-semibold text-muted-foreground">{title}</h2>
          {sections.map((one) => {
            const { title, icon } = about(one);
            return (
              <button
                key={one}
                type="button"
                aria-current={one === at}
                class={`flex w-full items-center gap-2 rounded px-2 py-1 text-left pointer-coarse:py-3 ${one === at ? "bg-sidebar-accent text-sidebar-accent-foreground" : "hover:bg-sidebar-accent/50"}`}
                onClick={() => (section.value = one)}
              >
                <Icon name={icon} class="text-base" />
                <span class="flex-1">{title}</span>
                <span class="text-xs text-muted-foreground">{count(one)}</span>
              </button>
            );
          })}
        </section>
      ))}
      <p class="px-2 py-1 text-xs text-muted-foreground">
        {t("muxel's own preferences are in Settings on the desktop.")}
      </p>
      {update.value && (
        <p class="flex items-center gap-2 px-2 py-1 text-xs text-muted-foreground">
          <span class="flex-1">muxel {update.value.version}</span>
          <SmallButton onClick={showUpdate}>{t("Updates")}</SmallButton>
        </p>
      )}
      <a
        class="block px-2 py-1 text-xs text-muted-foreground underline hover:text-foreground pointer-coarse:py-3"
        href="/licenses.txt"
        target="_blank"
        rel="noreferrer"
      >
        {t("Open-source licenses")}
      </a>
    </nav>
  );
}

function Page({ at }: { at: Section }) {
  const back = (): void => void (section.value = null);
  switch (at) {
    case "skill":
      return <Whole at={at} back={back} body={<SkillsPage />} />;
    case "browser":
      return <Whole at={at} back={back} body={<DeviceSettings />} />;
    case "library":
      return <Libraries at={chosen.value.library ?? null} choose={(id) => choose("library", id)} back={back} />;
    case "project":
      return <ProjectList at={chosen.value.project ?? null} choose={(id) => choose("project", id)} back={back} />;
    default:
      return <Items kind={at} back={back} />;
  }
}

function Whole({ at, back, body }: { at: Section; back(): void; body: ComponentChildren }) {
  return (
    <div class="flex h-full flex-col">
      <Head title={about(at).title} back={back} />
      <div class="min-h-0 flex-1 overflow-y-auto p-3 md:p-4">{body}</div>
    </div>
  );
}

/** The bar on top. A phone goes back from it. */
export function Head({ title, back, children }: { title: string; back?(): void; children?: ComponentChildren }) {
  return (
    <header class="flex min-h-11 flex-none flex-wrap items-center gap-2 border-b border-border px-2 py-1.5">
      {narrow.value && back && (
        <button type="button" class="grid size-9 place-items-center" aria-label={t("Back")} onClick={back}>
          <Icon name="chevron-left.svg" class="text-lg" />
        </button>
      )}
      <h1 class="min-w-0 flex-1 truncate font-semibold">{title}</h1>
      {children}
    </header>
  );
}

export function HeadButton(props: { danger?: boolean; disabled?: boolean; onClick(): void; children: ComponentChildren }) {
  return (
    <button
      type="button"
      disabled={props.disabled}
      class={`flex-none rounded border border-border px-2.5 py-1 text-xs enabled:hover:bg-muted disabled:opacity-50 pointer-coarse:py-2.5 ${props.danger ? "text-danger" : ""}`}
      onClick={props.onClick}
    >
      {props.children}
    </button>
  );
}

export interface Entry {
  id: string;
  label: string;
  icon?: string;
  color?: string | null;
  sub?: string | null;
  dim?: boolean;
  /** Something typed into it isn't saved. */
  unsaved?: boolean;
}

/** A list, and what is chosen of it beside it, or in its place on a phone. */
export function ListAndDetail(props: {
  title: string;
  text: string;
  entries: Entry[];
  at: string | null;
  choose(id: string | null): void;
  back(): void;
  add?: { label: string; act(): void };
  children: ComponentChildren;
}) {
  const { title, text, entries, at, add } = props;
  if (narrow.value && at) return <>{props.children}</>;
  const list = (
    <div class="flex h-full flex-col">
      <Head title={title} back={props.back}>
        {add && <HeadButton onClick={add.act}>{add.label}</HeadButton>}
      </Head>
      <p class="flex-none px-3 py-2 text-xs text-muted-foreground">{text}</p>
      <div class="min-h-0 flex-1 overflow-y-auto px-1.5 pb-2">
        {entries.map((entry) => (
          <button
            key={entry.id}
            type="button"
            aria-current={entry.id === at}
            class={`flex w-full items-center gap-2 rounded px-2 py-1.5 text-left pointer-coarse:py-3 ${entry.id === at ? "bg-muted" : "hover:bg-muted/60"} ${entry.dim ? "opacity-60" : ""}`}
            onClick={() => props.choose(entry.id)}
          >
            {entry.icon && <Icon name={entry.icon} class="text-base" />}
            <span class="min-w-0 flex-1">
              <span class="block truncate" style={entry.color ? { color: entry.color } : undefined}>
                {entry.label || t("Unnamed")}
              </span>
              {entry.sub && <span class="block truncate text-xs text-muted-foreground">{entry.sub}</span>}
            </span>
            {entry.unsaved && (
              <span class="size-1.5 flex-none rounded-full bg-primary" title={t("Not saved")} aria-label={t("Not saved")} />
            )}
          </button>
        ))}
      </div>
    </div>
  );
  if (narrow.value) return list;
  return (
    <div class="flex h-full">
      <div class="w-60 flex-none border-r border-border">{list}</div>
      <div class="min-w-0 flex-1">
        {at ? (
          props.children
        ) : (
          <Notice title={entries.length ? t("Choose one to edit") : t("Nothing here yet")} />
        )}
      </div>
    </div>
  );
}

function entryOf(item: SavedItem): Entry {
  const { id, name } = item.item;
  const entry: Entry = { id, label: name, unsaved: id in drafts.value };
  switch (item.kind) {
    case "preset": {
      const known = launcher.value?.presets.find((preset) => preset.id === id);
      entry.icon = known?.icon ?? "bot.svg";
      if (content.value?.missing.includes(id)) entry.sub = t("not installed");
      else if (id === content.value?.defaultPreset) entry.sub = t("for new projects");
      break;
    }
    case "runner":
      entry.icon = "play.svg";
      entry.sub = presetName(item.item.preset_id);
      break;
    case "snippet":
      entry.icon = "square-terminal.svg";
      entry.sub = item.item.text.split("\n", 1)[0];
      break;
    case "loop":
      entry.icon = "refresh.svg";
      entry.sub = item.item.enabled ? scheduleText(item.item.schedule) : t("Off");
      entry.dim = !item.item.enabled;
      break;
    case "host":
      entry.icon = "network.svg";
      entry.sub = item.item.hostname;
      break;
    case "identity":
      entry.icon = "circle-user.svg";
      entry.sub = item.item.user;
      break;
  }
  return entry;
}

const addLabel = (kind: Listed): string =>
  ({
    preset: t("Add preset"),
    runner: t("Add runner"),
    snippet: t("Add snippet"),
    loop: t("Add loop"),
    host: t("Add host"),
    identity: t("Add identity"),
  })[kind];

/** A new one as the desktop starts it. */
function fresh(kind: Listed): SavedItem | null {
  const id = newId();
  switch (kind) {
    case "preset":
      return {
        kind,
        item: {
          id,
          name: t("New preset"),
          program: null,
          model: null,
          model_flag: null,
          effort: null,
          effort_flag: null,
          args: [],
          system_prompt: null,
          injection: { mode: "none" },
          env: [],
          working_markers: [],
          blocked_markers: [],
          startup_delay_ms: 0,
          forward_macos_agent_edit_keys: false,
          session_id_flag: null,
          resume_flag: null,
          kind: "Terminal",
          url: "",
        },
      };
    case "runner":
      return {
        kind,
        item: {
          id,
          name: t("New runner"),
          preset_id: null,
          auto_mode_presses: 3,
          prompt: "{{input}}",
          placement: "right_pane",
          require_input: false,
        },
      };
    case "snippet":
      return { kind, item: { id, name: t("New snippet"), text: "", submit: false } };
    case "loop": {
      const inProject = project.value;
      if (!inProject) return null;
      return {
        kind,
        item: {
          id,
          name: t("New loop"),
          preset_id: launcher.value?.preset ?? content.value?.defaultPreset ?? null,
          project_id: inProject.id,
          auto_mode_presses: 3,
          prompt: "",
          schedule: { kind: "every_minutes", minutes: 30 },
          post_run: "leave",
          enabled: true,
          last_run: null,
        },
      };
    }
    case "host":
      return {
        kind,
        item: {
          id,
          name: t("New host"),
          hostname: "",
          port: null,
          user: "",
          auth: "Agent",
          identity_file: null,
          identity_id: null,
          jump_host: null,
          forward_agent: false,
          strict_host_key: "",
          keepalive_secs: null,
          compression: false,
          extra_options: [],
          default_use_tmux: true,
          os: "Unix",
          windows_shell: "PowerShell",
        },
      };
    case "identity":
      return { kind, item: { id, name: t("New identity"), user: "", auth: "Agent", identity_file: null } };
  }
}

function Items({ kind, back }: { kind: Listed; back(): void }) {
  const items = itemsOf(kind).map((item) => ({ kind, item }) as SavedItem);
  const at = chosen.value[kind] ?? null;
  const open = items.find(({ item }) => item.id === at) ?? null;
  const add = (): void => {
    const item = fresh(kind);
    if (!item) return report(t("Open a project first — a loop runs in a specific project."));
    edit(item);
    choose(kind, item.item.id);
  };
  const { title, text } = about(kind);
  return (
    <ListAndDetail
      title={title}
      text={text}
      entries={items.map(entryOf)}
      at={open && at}
      choose={(id) => choose(kind, id)}
      back={back}
      add={{ label: addLabel(kind), act: add }}
    >
      {open && <Editor key={at} open={open} done={() => choose(kind, null)} />}
    </ListAndDetail>
  );
}

function Editor({ open, done }: { open: SavedItem; done(): void }) {
  const { kind, item } = open;
  const { id } = item;
  const draft = drafts.value[id];
  const isNew = draft !== undefined && !draft.was;
  return (
    <div class="flex h-full flex-col">
      <Head title={item.name || t("Unnamed")} back={done}>
        {!isNew && <Actions open={open} />}
        <HeadButton
          danger
          onClick={() => {
            if (!isNew) return run({ name: "deleteItem", item: { kind, id } });
            discard(id);
            done();
          }}
        >
          {t("Delete")}
        </HeadButton>
      </Head>
      <div class="min-h-0 flex-1 space-y-4 overflow-y-auto p-3 md:p-4">
        <div class="mx-auto max-w-3xl space-y-4">
          <Form open={open} />
        </div>
      </div>
      {draft && <SaveBar id={id} />}
    </div>
  );
}

function Form({ open }: { open: SavedItem }) {
  switch (open.kind) {
    case "preset":
      return <PresetForm item={open.item} />;
    case "runner":
      return <RunnerForm item={open.item} />;
    case "snippet":
      return <SnippetForm item={open.item} />;
    case "loop": {
      const saved = content.value?.loops.find(({ id }) => id === open.item.id) ?? null;
      return <LoopForm item={open.item} saved={saved} />;
    }
    case "host":
      return <HostForm item={open.item} />;
    case "identity":
      return <IdentityForm item={open.item} />;
    case "workflow":
      return null;
  }
}

/** What else can be done with something that is saved. */
function Actions({ open }: { open: SavedItem }) {
  const { kind, item } = open;
  const typed = drafts.value[item.id];
  switch (kind) {
    case "preset":
      return (
        <>
          <HeadButton onClick={() => duplicate(open.item as ItemOf<"preset">)}>{t("Duplicate")}</HeadButton>
          <HeadButton
            disabled={content.value?.defaultPreset === item.id}
            onClick={() => run({ name: "defaultPreset", preset: item.id })}
          >
            {t("Use for new projects")}
          </HeadButton>
        </>
      );
    case "host":
      // The one that is saved is tried.
      return <TestHost host={item.id} password={typed?.password ?? ""} />;
    case "loop":
      return (
        <>
          <HeadButton disabled={typed !== undefined} onClick={() => run({ name: "runLoop", id: item.id })}>
            {t("Run now")}
          </HeadButton>
          <Share kind={kind} id={item.id} />
        </>
      );
    case "runner":
    case "snippet":
    case "workflow":
      return <Share kind={kind} id={item.id} />;
    case "identity":
      return null;
  }
}

function duplicate(item: ItemOf<"preset">): void {
  const id = newId();
  const args = drafts.value[item.id]?.args ?? content.value?.args[item.id] ?? null;
  edit({ kind: "preset", item: { ...item, id, name: t("{name} copy", { name: item.name }) } }, { args });
  choose("preset", id);
}

/** Give the team a copy, for those who may. */
export function Share({ kind, id }: { kind: SavedKind; id: string }) {
  const team = content.value?.team;
  if (!team) return null;
  const has = team.has.includes(id);
  const share = (share: boolean): void => run({ name: "shareItem", item: { kind, id }, share });
  return (
    <>
      {team.may.includes(id) && (
        <HeadButton onClick={() => share(true)}>
          {has ? t("Update team copy") : t("Share with {team}", { team: team.name })}
        </HeadButton>
      )}
      {has && <HeadButton onClick={() => share(false)}>{t("Stop sharing")}</HeadButton>}
    </>
  );
}

export function SaveBar({ id }: { id: string }) {
  const [saving, setSaving] = useState(false);
  const [why, setWhy] = useState<string | null>(null);
  const there = useRef(true);
  useEffect(() => () => void (there.current = false), []);
  const go = async (): Promise<void> => {
    setSaving(true);
    try {
      await save(id);
      if (there.current) setWhy(null);
    } catch (error) {
      if (there.current) setWhy(error instanceof Error ? error.message : String(error));
      else report(error);
    }
    if (there.current) setSaving(false);
  };
  const drop = (): void =>
    confirm({
      title: t("Discard changes?"),
      text: t("What you changed here and didn't save is lost."),
      go: t("Discard"),
      done: () => discard(id),
    });
  return (
    <footer class="flex flex-none flex-wrap items-center justify-end gap-2 border-t border-border bg-secondary px-3 py-2">
      <p class="min-w-0 flex-1 text-xs text-danger" role="alert">
        {why}
      </p>
      <HeadButton disabled={saving} onClick={drop}>
        {t("Discard")}
      </HeadButton>
      <button
        type="button"
        disabled={saving}
        class="rounded bg-primary px-3 py-1 text-xs text-primary-foreground enabled:hover:opacity-90 disabled:opacity-50 pointer-coarse:py-2.5"
        onClick={() => void go()}
      >
        {saving ? t("Saving…") : t("Save")}
      </button>
    </footer>
  );
}
