// Shared libraries: where they come from, and what is in them.

import { useState } from "preact/hooks";
import { askFor, confirm } from "./dialogs";
import { content } from "./drafts";
import { scheduleText } from "./editors";
import { Group, Row, Select, TextField } from "./forms";
import { t } from "./i18n";
import { look, useLook } from "./look";
import { cancelLabel, closeDialog, Dialog, DialogButton, dialog } from "./menu";
import type { Command, LibraryDetails, LibraryItem, SavedKind, Shared } from "./proto";
import { connection, report, run } from "./session";
import { Head, HeadButton, ListAndDetail } from "./settings";
import { launcher, project, projects } from "./store";

const NEW = "new";

export function Libraries(props: { at: string | null; choose(id: string | null): void; back(): void }) {
  const { at, choose } = props;
  const all = content.value?.libraries ?? [];
  const open = all.find(({ id }) => id === at);
  return (
    <ListAndDetail
      title={t("Libraries")}
      text={t("Runners, snippets and loops from shared git repositories.")}
      entries={all.map(({ id, name, busy, errors }) => ({
        id,
        label: name,
        icon: "book-open.svg",
        sub: busy ?? errors[0],
      }))}
      at={open || at === NEW ? at : null}
      choose={choose}
      back={props.back}
      add={{ label: t("Add library"), act: () => choose(NEW) }}
    >
      {open ? <Library key={open.id} open={open} done={() => choose(null)} /> : <Add done={() => choose(null)} />}
    </ListAndDetail>
  );
}

function Add({ done }: { done(): void }) {
  const [url, setUrl] = useState("");
  const [branch, setBranch] = useState("");
  const [label, setLabel] = useState("");
  const [why, setWhy] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const add = async (): Promise<void> => {
    setBusy(true);
    try {
      await connection.value?.run({ name: "addLibrary", url, branch, label });
      done();
    } catch (error) {
      setWhy(error instanceof Error ? error.message : String(error));
      setBusy(false);
    }
  };
  return (
    <div class="flex h-full flex-col">
      <Head title={t("Add a library")} back={done} />
      <form
        class="min-h-0 flex-1 space-y-4 overflow-y-auto p-3 md:p-4"
        onSubmit={(event) => {
          event.preventDefault();
          void add();
        }}
      >
        <Group>
          <Row label={t("Repository URL")} desc={t("Uses the git login of the computer muxel runs on.")}>
            <TextField value={url} set={setUrl} hint="https://github.com/acme/team-lib.git" />
          </Row>
          <Row label={t("Branch")}>
            <TextField value={branch} set={setBranch} hint={t("Branch (blank = default)")} />
          </Row>
          <Row label={t("Display name")}>
            <TextField value={label} set={setLabel} hint={t("Display name (blank = from the URL)")} />
          </Row>
        </Group>
        {why && (
          <p class="text-danger" role="alert">
            {why}
          </p>
        )}
        <div class="flex justify-end">
          <DialogButton kind="primary" submit disabled={busy || !url.trim()}>
            {t("Add library")}
          </DialogButton>
        </div>
      </form>
    </div>
  );
}

function Fact({ label, children }: { label: string; children: string }) {
  return (
    <Row label={label}>
      <span class="min-w-0 break-all text-muted-foreground select-text">{children}</span>
    </Row>
  );
}

function Library({ open, done }: { open: LibraryDetails; done(): void }) {
  const { id } = open;
  const busy = open.busy !== null;
  const act = (act: (Command & { name: "library" })["act"]): void => run({ name: "library", library: id, act });
  const inside = launcher.value?.libraries.find((library) => library.id === id);
  const kinds: [SavedKind, string, LibraryItem[]][] = [
    ["runner", t("Runners"), inside?.runners ?? []],
    ["snippet", t("Snippets"), inside?.snippets ?? []],
    ["loop", t("Loops"), inside?.loops ?? []],
  ];
  return (
    <div class="flex h-full flex-col">
      <Head title={open.name} back={done}>
        <HeadButton
          onClick={() =>
            askFor({
              title: t("Display name"),
              value: open.name,
              hint: t("Display name (blank = from the URL)"),
              go: t("Rename"),
              done: (to) => act({ kind: "rename", to }),
            })
          }
        >
          {t("Rename")}
        </HeadButton>
        <HeadButton disabled={busy} onClick={() => act({ kind: "pull" })}>
          {t("Pull now")}
        </HeadButton>
        <HeadButton disabled={busy} onClick={() => act({ kind: "resync" })}>
          {t("Re-sync")}
        </HeadButton>
        <HeadButton
          danger
          disabled={busy}
          onClick={() =>
            confirm({
              title: t("Remove library?"),
              text: t("Its runners, snippets and loops leave muxel, and the copy on this computer is deleted."),
              go: t("Remove"),
              done: () => act({ kind: "remove" }),
            })
          }
        >
          {t("Remove")}
        </HeadButton>
      </Head>
      <div class="min-h-0 flex-1 space-y-4 overflow-y-auto p-3 md:p-4">
        {open.busy && <p role="status">{open.busy}</p>}
        {open.errors.map((error) => (
          <p key={error} class="whitespace-pre-wrap text-danger">
            {error}
          </p>
        ))}
        {open.notes.map((note) => (
          <p key={note} class="text-xs whitespace-pre-wrap text-warning">
            {note}
          </p>
        ))}
        <Group>
          <Fact label={t("Repository URL")}>{open.url}</Fact>
          <Fact label={t("Branch")}>{open.branch || t("The repository's default")}</Fact>
          <Fact label={t("Last successful pull")}>{open.lastPull}</Fact>
        </Group>
        {kinds.map(
          ([kind, title, items]) =>
            items.length > 0 && (
              <Group key={kind} title={title}>
                {items.map((item) => (
                  <SharedRow key={item.name} kind={kind} item={item} shared={{ library: id, item: item.name }} />
                ))}
              </Group>
            ),
        )}
      </div>
    </div>
  );
}

function SharedRow({ kind, item, shared }: { kind: SavedKind; item: LibraryItem; shared: Shared }) {
  const copy = (): void => run({ name: "copyShared", kind, shared, project: project.value?.id ?? null });
  return (
    <Row label={item.name} desc={item.on ? item.unavailable : null}>
      {kind === "loop" &&
        (item.on ? (
          <HeadButton onClick={() => run({ name: "switchOffLoop", shared })}>{t("Turn off")}</HeadButton>
        ) : (
          <HeadButton onClick={() => switchOn(shared)}>{t("Turn on…")}</HeadButton>
        ))}
      <HeadButton onClick={copy}>{t("Make a local copy")}</HeadButton>
    </Row>
  );
}

/** Show what a shared loop does before it runs here by itself. */
export function switchOn(shared: Shared): void {
  dialog.value = <SwitchOn shared={shared} />;
}

function SwitchOn({ shared }: { shared: Shared }) {
  const { told, why } = useLook({ about: "sharedLoop", shared });
  const [inProject, setProject] = useState<string | null>(null);
  const [agent, setAgent] = useState<string | null>(null);
  const [read, setRead] = useState(told);
  // What is being read stays, whatever the library does meanwhile.
  if (told && !read) setRead(told);
  const go = async (): Promise<void> => {
    if (!read || !inProject) return;
    try {
      await connection.value?.run({
        name: "switchOnLoop",
        shared,
        version: read.version,
        project: inProject,
        agent: read.agent ? null : agent,
      });
      closeDialog();
    } catch (error) {
      report(error);
      // It may have changed: show it as it is now.
      const now = await look({ about: "sharedLoop", shared }).catch(() => null);
      if (now) setRead(now);
    }
  };
  const facts: [string, string][] = read
    ? [
        ...(read.agent ? [[t("Agent:"), read.agent] as [string, string]] : []),
        [t("Schedule:"), scheduleText(read.schedule)],
        [t("Auto-mode presses:"), String(read.autoModePresses)],
        [t("After each run:"), read.exits ? t("Exit the agent and close its pane") : t("Leave the agent running")],
      ]
    : [];
  return (
    <Dialog title={t("Turn on loop “{name}”", { name: shared.item })} cancel={closeDialog}>
      {why && !read && <p class="text-danger">{why}</p>}
      {read && (
        <div class="space-y-3">
          <p class="text-muted-foreground">
            {t("This shared loop will run on its schedule in the project you pick. Check what it does:")}
          </p>
          <pre class="max-h-60 overflow-y-auto rounded border border-border bg-background p-2 text-xs whitespace-pre-wrap">
            {read.prompt}
          </pre>
          <dl class="grid grid-cols-[auto_1fr] gap-x-2 gap-y-1">
            {facts.map(([label, value]) => (
              <>
                <dt class="text-muted-foreground">{label}</dt>
                <dd>{value}</dd>
              </>
            ))}
          </dl>
          {!read.agent && (
            <Select
              label={t("Agent")}
              value={agent}
              options={(content.value?.presets ?? []).map(({ id, name }) => [id, name])}
              set={setAgent}
            />
          )}
          <Select
            label={t("Project")}
            value={inProject}
            options={(projects.value ?? []).map(({ id, name }) => [id, name])}
            set={setProject}
          />
        </div>
      )}
      <div class="mt-4 flex justify-end gap-2">
        <DialogButton onClick={closeDialog}>{cancelLabel()}</DialogButton>
        <DialogButton
          kind="primary"
          disabled={!read || !inProject || (!read.agent && !agent)}
          onClick={() => void go()}
        >
          {t("Turn on")}
        </DialogButton>
      </div>
    </Dialog>
  );
}
