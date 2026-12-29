// The options of each project.

import { useState } from "preact/hooks";
import { rename } from "./dialogs";
import { content } from "./drafts";
import { Group, Row, Select, Switch, TextField } from "./forms";
import { t } from "./i18n";
import { look } from "./look";
import type { ProjectOption, ProjectOptions } from "./proto";
import { connection, run } from "./session";
import { Head, HeadButton, ListAndDetail } from "./settings";
import { projects } from "./store";
import { chooseFolder } from "./new-project";

export function ProjectList(props: { at: string | null; choose(id: string | null): void; back(): void }) {
  const all = projects.value ?? [];
  const open = content.value?.projects.find(({ id }) => id === props.at);
  return (
    <ListAndDetail
      title={t("Projects")}
      text={t("Each project of this workspace.")}
      entries={all.map(({ id, name, color, remote }) => ({
        id,
        label: name,
        icon: remote ? "globe.svg" : "folder.svg",
        color,
        sub: remote,
      }))}
      at={open ? props.at : null}
      choose={props.choose}
      back={props.back}
    >
      {open && <Options key={open.id} open={open} done={() => props.choose(null)} />}
    </ListAndDetail>
  );
}

function Options({ open, done }: { open: ProjectOptions; done(): void }) {
  const { id } = open;
  const all = projects.value ?? [];
  const at = all.findIndex((project) => project.id === id);
  const shown = all[at];
  const set = (option: ProjectOption): void => run({ name: "setProject", project: id, option });
  if (!shown) return null;
  return (
    <div class="flex h-full flex-col">
      <Head title={shown.name} back={done}>
        <HeadButton disabled={at === 0} onClick={() => run({ name: "moveProject", project: id, up: true })}>
          {t("Move up")}
        </HeadButton>
        <HeadButton
          disabled={at === all.length - 1}
          onClick={() => run({ name: "moveProject", project: id, up: false })}
        >
          {t("Move down")}
        </HeadButton>
        <HeadButton danger onClick={() => run({ name: "deleteProject", project: id })}>
          {t("Delete project…")}
        </HeadButton>
      </Head>
      <div class="min-h-0 flex-1 overflow-y-auto p-3 md:p-4">
        <Group>
          <Row label={t("Name")}>
            <span class="min-w-0 truncate">{shown.name}</span>
            <HeadButton onClick={() => rename({ kind: "project", id }, shown.name)}>{t("Rename")}</HeadButton>
          </Row>
          <Row label={t("Text color")} desc={t("Color of this project's name in the sidebar.")}>
            <Color key={open.color} color={open.color} set={(to) => set({ kind: "color", to })} />
          </Row>
          <Folder open={open} set={(to) => connection.value?.run({ name: "setProject", project: id, option: { kind: "folder", to } })} />
          <Row label={t("Default preset")} desc={t("The agent this project launches when you don't pick one.")}>
            <Select
              value={open.defaultPreset}
              options={(content.value?.presets ?? []).map(({ id, name }) => [id, name])}
              set={(to) => to && set({ kind: "defaultPreset", to })}
            />
          </Row>
          <Row
            label={t("Shared agent memory")}
            desc={t("Agents read and append lessons in .muxel/MEMORY.md across runs.")}
          >
            <Switch on={open.memory} set={(to) => set({ kind: "memory", to })} />
          </Row>
          <Row
            label={t("Accomplishment log")}
            desc={t(
              "Agents append each finished feature or fix to .muxel/ACCOMPLISHMENTS.md. They never read it.",
            )}
          >
            <Switch on={open.accomplishments} set={(to) => set({ kind: "accomplishments", to })} />
          </Row>
          <Row
            label={t("Reminders")}
            desc={t(
              "When you ask an agent to remind you of something, it appends it to .muxel/REMINDERS.md and muxel alerts you when it's due.",
            )}
          >
            <Switch on={open.reminders} set={(to) => set({ kind: "reminders", to })} />
          </Row>
        </Group>
      </div>
    </div>
  );
}

/** Sends a colour once it is picked, not each one that is passed on the way. */
function Color({ color, set }: { color: string | null; set(color: string | null): void }) {
  return (
    <>
      <span class="text-xs text-muted-foreground">{color ?? t("Default")}</span>
      <input
        type="color"
        aria-label={t("Text color")}
        class="h-7 w-10 rounded border border-border bg-background"
        value={color ?? "#8c8c8c"}
        onChange={({ currentTarget }) => set(currentTarget.value)}
      />
      {color && <HeadButton onClick={() => set(null)}>{t("Reset")}</HeadButton>}
    </>
  );
}

function Folder({ open, set }: { open: ProjectOptions; set(folder: string): Promise<unknown> | undefined }) {
  const { host } = open;
  const [folder, setFolder] = useState(open.folder);
  const [said, setSaid] = useState<{ ok: boolean; text: string } | null>(null);
  const attempt = async (what: () => Promise<unknown> | undefined, good: string): Promise<void> => {
    setSaid({ ok: true, text: t("Verifying…") });
    try {
      await what();
      setSaid({ ok: true, text: good });
    } catch (error) {
      setSaid({ ok: false, text: error instanceof Error ? error.message : String(error) });
    }
  };
  if (!host) {
    return (
      <Row label={t("Folder")} desc={open.folder} warn={said && !said.ok ? said.text : null}>
        <HeadButton
          onClick={() =>
            chooseFolder(t("Folder of this project"), open.folder, (path) => void attempt(() => set(path), ""))
          }
        >
          {t("Change…")}
        </HeadButton>
      </Row>
    );
  }
  return (
    <Row
      label={t("Remote directory")}
      desc={said?.ok ? said.text : null}
      warn={said && !said.ok ? said.text : null}
      stacked
    >
      <div class="flex items-center gap-2">
        <TextField value={folder} set={setFolder} hint={t("/path/to/project on the remote host")} />
        <HeadButton
          onClick={() =>
            void attempt(() => look({ about: "verifyFolder", host, folder }), `✓ ${t("Found {dir}", { dir: folder })}`)
          }
        >
          {t("Verify")}
        </HeadButton>
        <HeadButton
          disabled={!folder.trim() || folder === open.folder}
          onClick={() => void attempt(() => set(folder), t("Saved"))}
        >
          {t("Save")}
        </HeadButton>
      </div>
    </Row>
  );
}
