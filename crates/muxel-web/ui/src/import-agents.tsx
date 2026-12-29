// Taking agents into a project that were started outside muxel.

import { useEffect, useState } from "preact/hooks";
import { agoOf } from "./days";
import { t } from "./i18n";
import { look } from "./look";
import { closeDialog, Dialog, DialogButton, dialog } from "./menu";
import type { FoundAs, Outsider, Project } from "./proto";
import { run } from "./session";

export function importInto(project: Project): void {
  dialog.value = <Import project={project} />;
}

function Import({ project }: { project: Project }) {
  const [found, setFound] = useState<Outsider[] | null>(null);
  const [why, setWhy] = useState<string | null>(null);
  const scan = (): void => {
    setFound(null);
    setWhy(null);
    look({ about: "importable", project: project.id })
      .then((told) => setFound(told.found))
      .catch((error: unknown) => {
        setFound([]);
        setWhy(error instanceof Error ? error.message : String(error));
      });
  };
  useEffect(scan, []);
  const take = (one: Outsider): void => {
    run({ name: "import", project: project.id, outsider: one.id });
    setFound((all) => all && all.filter(({ id }) => id !== one.id));
  };
  return (
    <Dialog title={t("Import into {project}", { project: project.name })} cancel={closeDialog}>
      <p class="text-xs text-muted-foreground">
        {t(
          "Agents running, or last run, outside muxel. Attaching to a tmux session leaves the agent exactly as it is; anything else starts a second agent on the same conversation.",
        )}
      </p>
      <div class="my-3 max-h-[55vh] space-y-1.5 overflow-y-auto">
        {!found && <p class="py-6 text-center text-muted-foreground">{t("Looking for agents…")}</p>}
        {found?.length === 0 && (
          <p class="py-6 text-center text-muted-foreground" role={why ? "alert" : undefined}>
            {why ?? t("Nothing to import — every agent here is already in muxel.")}
          </p>
        )}
        {found?.map((one) => (
          <Row key={one.id} one={one} take={() => take(one)} />
        ))}
      </div>
      <div class="flex justify-end gap-2">
        <DialogButton disabled={!found} onClick={scan}>
          {t("Rescan")}
        </DialogButton>
        <DialogButton onClick={closeDialog}>{t("Close")}</DialogButton>
      </div>
    </Dialog>
  );
}

/** What it is, what importing it does, and how good that is. */
function about(found: FoundAs): { what: string; note: string; tint: string; can: boolean } {
  switch (found.kind) {
    case "tmux":
      return {
        what: t("tmux session “{name}”", { name: found.session }),
        note: t("Attaches to it — the agent keeps running, untouched."),
        tint: "text-success",
        can: true,
      };
    case "running":
      return {
        what: t("running outside tmux (pid {pid})", { pid: String(found.pid) }),
        note: found.conversation
          ? t(
              "Can't attach to it. Resumes its conversation in a new pane — the one you started keeps running on it too.",
            )
          : t(
              "Nothing muxel can take over: it isn't in tmux, and its conversation couldn't be identified.",
            ),
        tint: found.conversation ? "text-warning" : "text-muted-foreground",
        can: found.conversation,
      };
    case "conversation":
      return {
        what: t("conversation, {when}", { when: agoOf(found.modified) }),
        note: t("Nothing is running on it. Starts the agent and resumes where it left off."),
        tint: "text-success",
        can: true,
      };
  }
}

function Row({ one, take }: { one: Outsider; take(): void }) {
  const { what, note, tint, can } = about(one.found);
  return (
    <article class="flex items-start gap-3 rounded border border-border p-2">
      <div class="min-w-0 flex-1 space-y-0.5 text-xs">
        <p class="flex flex-wrap items-center gap-x-2">
          <span class="text-sm font-semibold">{one.name}</span>
          <span class={tint}>{what}</span>
          {!one.inProject && (
            <span class="rounded border border-border px-1.5 text-muted-foreground">
              {t("outside this project")}
            </span>
          )}
        </p>
        {one.summary && <p class="truncate">{one.summary}</p>}
        <p class="truncate text-muted-foreground">{one.folder}</p>
        <p class="text-muted-foreground">{note}</p>
      </div>
      <DialogButton kind="primary" disabled={!can} onClick={take}>
        {t("Import")}
      </DialogButton>
    </article>
  );
}
