// The list of workspaces: open one, make one, or delete one that isn't open. There are
// no icons here: they come from the window of a workspace.

import { useState } from "preact/hooks";
import { ask } from "./ask";
import { confirm, Dialogs } from "./dialogs";
import { TextField } from "./forms";
import { t } from "./i18n";
import { answerOf } from "./look";
import { DialogButton } from "./menu";
import { SmallButton } from "./parts";
import type { WorkspaceEntry } from "./proto";
import { problem, report } from "./session";

export async function readWorkspaces(): Promise<WorkspaceEntry[]> {
  return (await (await answerOf(ask("/api/workspaces"))).json()) as WorkspaceEntry[];
}

export function Choose({ workspaces, open }: { workspaces: WorkspaceEntry[]; open(id: string): void }) {
  const [all, setAll] = useState(workspaces);
  const [name, setName] = useState("");
  const [opening, setOpening] = useState<string | null>(null);
  const choose = async ({ id, open: isOpen }: WorkspaceEntry): Promise<void> => {
    if (isOpen) return open(id);
    setOpening(id);
    try {
      if (await openThere(id)) return open(id);
      report(t("muxel couldn't open that workspace"));
    } catch (error) {
      report(error);
    }
    setOpening(null);
  };
  const make = async (): Promise<void> => {
    if (!name.trim() || opening) return;
    try {
      const made = (await (await answerOf(
        ask("/api/workspaces", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ name }),
        }),
      )).json()) as WorkspaceEntry;
      setName("");
      setAll((before) => [...before, made]);
      await choose(made);
    } catch (error) {
      report(error);
    }
  };
  const remove = async ({ id }: WorkspaceEntry): Promise<void> => {
    try {
      await answerOf(ask(`/api/workspaces/${id}`, { method: "DELETE" }));
      setAll((before) => before.filter((one) => one.id !== id));
    } catch (error) {
      report(error);
    }
  };
  return (
    <main class="grid h-full place-items-center overflow-y-auto p-6">
      <div class="w-full max-w-sm space-y-3">
        <h1 class="text-center text-lg font-semibold">{t("Choose a workspace")}</h1>
        {all.map((one) => (
          <div key={one.id} class="flex items-center gap-1">
            <button
              type="button"
              disabled={opening !== null}
              class="flex min-w-0 flex-1 items-center justify-between gap-2 rounded border border-border bg-secondary px-3 py-2.5 text-left enabled:hover:bg-muted disabled:opacity-60"
              onClick={() => void choose(one)}
            >
              <span class="truncate">{one.name}</span>
              {!one.open && (
                <span class="flex-none text-xs text-muted-foreground">
                  {opening === one.id ? t("Opening…") : t("Opens a muxel window")}
                </span>
              )}
            </button>
            {!one.open && !opening && all.length > 1 && (
              <SmallButton
                title={t("Delete workspace")}
                onClick={() =>
                  confirm({
                    title: t("Delete workspace?"),
                    text: t("Workspace “{label}” and its layout will be deleted.", { label: one.name }),
                    go: t("Delete"),
                    done: () => void remove(one),
                  })
                }
              >
                {t("Delete")}
              </SmallButton>
            )}
          </div>
        ))}
        <form
          class="flex items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            void make();
          }}
        >
          <TextField value={name} set={setName} hint={t("New workspace name")} label={t("New workspace name")} />
          <DialogButton submit disabled={!name.trim() || opening !== null}>
            {t("Create")}
          </DialogButton>
        </form>
        {problem.value && <p role="alert">{problem.value}</p>}
      </div>
      <Dialogs />
    </main>
  );
}

/** Have muxel open a workspace in a new window, and wait for that. */
async function openThere(id: string): Promise<boolean> {
  const asked = await ask(`/api/workspaces/${id}/open`, { method: "POST" });
  if (!asked.ok) return false;
  for (let tries = 0; tries < 40; tries++) {
    await new Promise((done) => setTimeout(done, 500));
    const now = await readWorkspaces().catch(() => []);
    if (now.some((one) => one.id === id && one.open)) return true;
  }
  return false;
}
