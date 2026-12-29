// Choosing a folder of the computer muxel runs on, and working in one.

import { useState } from "preact/hooks";
import { Check, Group, Row, Segments, Select, TextField } from "./forms";
import { t } from "./i18n";
import { type AnswerTo, look, useLook } from "./look";
import { cancelLabel, closeDialog, Dialog, DialogButton, dialog } from "./menu";
import { Icon } from "./parts";
import { connection, report } from "./session";
import { HeadButton } from "./settings";
import { goTo } from "./store";

/** Have a folder chosen, from `start` on or else from the user's own. */
export function chooseFolder(title: string, start: string | null, done: (path: string) => void): void {
  dialog.value = (
    <Dialog title={title} cancel={closeDialog}>
      <FolderList start={start} go={t("Choose")} done={done} />
    </Dialog>
  );
}

const join = (folder: string, name: string): string => {
  const line = folder.includes("\\") ? "\\" : "/";
  return folder.endsWith(line) ? folder + name : folder + line + name;
};

function FolderList(props: { start: string | null; go: string; done(path: string): void }) {
  const [path, setPath] = useState(props.start);
  const [typed, setTyped] = useState<string | null>(null);
  const [hidden, setHidden] = useState(false);
  const [name, setName] = useState<string | null>(null);
  const { told, why } = useLook({ about: "folders", path });
  // The last list stays until the next one is there.
  const [shown, setShown] = useState<AnswerTo<{ about: "folders"; path: null }> | null>(told);
  if (told && told !== shown) setShown(told);
  const enter = (to: string): void => {
    setTyped(null);
    setPath(to);
  };
  const make = async (): Promise<void> => {
    if (!shown || !name?.trim()) return setName(null);
    try {
      enter((await look({ about: "makeFolder", path: join(shown.path, name.trim()) })).path);
      setName(null);
    } catch (error) {
      report(error);
    }
  };
  const names = shown?.names.filter((name) => hidden || !name.startsWith(".")) ?? [];
  const row = "flex w-full items-center gap-2 rounded px-2 py-1 text-left hover:bg-muted pointer-coarse:py-2.5";
  return (
    <div class="space-y-2">
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (typed !== null) enter(typed.trim());
        }}
      >
        <TextField label={t("Folder")} value={typed ?? shown?.path ?? path ?? ""} set={setTyped} />
      </form>
      {why && (
        <p class="text-xs text-danger" role="alert">
          {why}
        </p>
      )}
      <div class="h-64 overflow-y-auto rounded border border-border bg-background p-1">
        {shown?.parent && (
          <button type="button" class={row} onClick={() => enter(shown.parent ?? "")}>
            <Icon name="arrow-up.svg" class="text-base" />
            {t("Up")}
          </button>
        )}
        {names.map((name) => (
          <button key={name} type="button" class={row} onClick={() => shown && enter(join(shown.path, name))}>
            <Icon name="folder.svg" class="text-base" />
            <span class="truncate">{name}</span>
          </button>
        ))}
        {shown && !shown.parent && shown.drives.length > 1 && (
          <div class="mt-1 border-t border-border pt-1">
            {shown.drives.map((drive) => (
              <button key={drive} type="button" class={row} onClick={() => enter(drive)}>
                <Icon name="folder.svg" class="text-base" />
                {drive}
              </button>
            ))}
          </div>
        )}
      </div>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <Check on={hidden} set={setHidden}>
          {t("Hidden folders")}
        </Check>
        {name === null ? (
          <HeadButton onClick={() => setName("")}>{t("New folder…")}</HeadButton>
        ) : (
          <form
            class="flex items-center gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              void make();
            }}
          >
            <TextField label={t("Name")} hint={t("Name")} value={name} set={setName} />
            <HeadButton onClick={() => void make()}>{t("Create")}</HeadButton>
          </form>
        )}
      </div>
      <div class="flex justify-end gap-2 pt-1">
        <DialogButton onClick={closeDialog}>{cancelLabel()}</DialogButton>
        <DialogButton
          kind="primary"
          disabled={!shown || !!why}
          onClick={() => {
            if (!shown) return;
            closeDialog();
            props.done(shown.path);
          }}
        >
          {props.go}
        </DialogButton>
      </div>
    </div>
  );
}

export function newProject(): void {
  dialog.value = <NewProject />;
}

async function open(host: string | null, folder: string, label: string): Promise<void> {
  const pane = await connection.value?.run({ name: "newProject", host, folder, label });
  if (pane) goTo(pane);
}

function NewProject() {
  const [where, setWhere] = useState<"here" | "host">("here");
  const { told } = useLook({ about: "content" });
  return (
    <Dialog title={t("New project")} cancel={closeDialog}>
      <div class="space-y-3">
        <Segments<"here" | "host">
          value={where}
          options={[
            ["here", t("On this muxel's computer")],
            ["host", t("On an SSH host")],
          ]}
          set={setWhere}
        />
        {where === "here" ? (
          <FolderList start={null} go={t("Open")} done={(path) => void open(null, path, "").catch(report)} />
        ) : (
          <OnHost hosts={(told?.hosts ?? []).map(({ id, name }) => [id, name])} />
        )}
      </div>
    </Dialog>
  );
}

/** The folder is typed, or picked from those that muxel has worked in there. */
function OnHost({ hosts }: { hosts: [string, string][] }) {
  const [chosen, setHost] = useState<string | null>(null);
  const [folder, setFolder] = useState("");
  const [label, setLabel] = useState("");
  const [said, setSaid] = useState<{ ok: boolean | null; text: string } | null>(null);
  const [found, setFound] = useState<string[] | null>(null);
  const host = chosen ?? hosts[0]?.[0] ?? null;
  const attempt = async (what: () => Promise<string>, meanwhile: string): Promise<void> => {
    setSaid({ ok: null, text: meanwhile });
    try {
      setSaid({ ok: true, text: await what() });
    } catch (error) {
      setSaid({ ok: false, text: error instanceof Error ? error.message : String(error) });
    }
  };
  if (!host) return <p class="text-muted-foreground">{t("Add a host under Settings → Hosts first.")}</p>;
  const verify = async (): Promise<string> => {
    await look({ about: "verifyFolder", host, folder });
    return `✓ ${t("Found {dir}", { dir: folder })}`;
  };
  const scan = async (): Promise<string> => {
    const { folders } = await look({ about: "findProjects", host });
    setFound(folders);
    return folders.length ? "" : t("No muxel projects found on this host.");
  };
  const color = said?.ok === null ? "text-muted-foreground" : said?.ok ? "text-success" : "text-danger";
  const busy = said?.ok === null;
  return (
    <>
      <Group>
        <Row label={t("Host")} stacked>
          <Select
            value={host}
            options={hosts}
            set={(id) => {
              setHost(id);
              setFound(null);
              setSaid(null);
            }}
          />
        </Row>
        <Row label={t("Remote directory")} stacked>
          <TextField value={folder} set={setFolder} hint={t("/path/to/project on the remote host")} />
          {found && found.length > 0 && (
            <div class="mt-2 max-h-40 overflow-y-auto">
              {found.map((one) => (
                <button
                  key={one}
                  type="button"
                  class="block w-full truncate rounded px-2 py-1 text-left hover:bg-muted pointer-coarse:py-2.5"
                  onClick={() => setFolder(one)}
                >
                  {one}
                </button>
              ))}
            </div>
          )}
        </Row>
        <Row label={t("Name")} stacked>
          <TextField value={label} set={setLabel} hint={t("Project name")} />
        </Row>
      </Group>
      {said?.text && (
        <p class={`text-xs whitespace-pre-wrap ${color}`} role="status">
          {said.text}
        </p>
      )}
      <div class="flex flex-wrap justify-end gap-2">
        <DialogButton disabled={busy} onClick={() => void attempt(scan, t("Scanning…"))}>
          {t("Scan for projects")}
        </DialogButton>
        <DialogButton disabled={busy || !folder.trim()} onClick={() => void attempt(verify, t("Verifying…"))}>
          {t("Verify")}
        </DialogButton>
        <DialogButton
          kind="primary"
          disabled={!folder.trim()}
          onClick={() => {
            void open(host, folder, label).then(closeDialog, (error: Error) =>
              setSaid({ ok: false, text: error.message }),
            );
          }}
        >
          {t("Create")}
        </DialogButton>
      </div>
    </>
  );
}
