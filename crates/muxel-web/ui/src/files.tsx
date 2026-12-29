// The project's files: a tree with git's marks, and searching their names or what
// is in them.

import { signal } from "@preact/signals";
import { useEffect, useMemo, useState } from "preact/hooks";
import { askFor } from "./dialogs";
import { MarkOf } from "./git";
import { t } from "./i18n";
import { fetchFile, useLook } from "./look";
import { type Item, openMenu } from "./menu";
import { openFile } from "./open";
import { Icon, IconButton } from "./parts";
import type { Hit, Project, Repo } from "./proto";
import { report, run, touched } from "./session";
import { focused, repos } from "./store";
import { canStage, folderOf, nameOf, type Row, rowsOf, statusesOf, treeOf } from "./tree";
import { hasFiles, pickFiles, sendFiles } from "./upload";

/** How often to look for files that came or went. A host is only asked when told to. */
const HERE = 10_000;
const MARKS = 5000;
const MOST_FOUND = 300;
/** Typing goes on for a moment before muxel reads every file. */
const PAUSE = 300;

/** The folders that are open, by project. */
const openFolders = signal<Record<string, ReadonlySet<string>>>({});

function toggle(project: string, folder: string, open?: boolean): void {
  const next = new Set(openFolders.value[project]);
  if (open ?? !next.has(folder)) next.add(folder);
  else next.delete(folder);
  openFolders.value = { ...openFolders.value, [project]: next };
}

function newItem(project: string, folder: string, isFolder: boolean): void {
  askFor({
    title: isFolder ? t("New folder in {folder}", { folder: folder || "/" }) : t("New file in {folder}", { folder: folder || "/" }),
    value: "",
    hint: isFolder ? "docs" : "docs/notes.md",
    go: t("Create"),
    done: (path) => {
      if (!path.trim()) return;
      if (folder) toggle(project, folder, true);
      run({ name: "newItem", project, folder, path, isFolder });
    },
  });
}

/** `chosen` is called after a file was opened. */
export function FilesPanel(props: { inProject: Project; chosen(): void; close(): void }) {
  const { inProject, chosen, close } = props;
  const { id, name, path, remote } = inProject;
  const at: Repo = { kind: "project", id };
  const [typed, setTyped] = useState("");
  /** Look at what is in the files, not at their names. */
  const [inside, setInside] = useState(false);
  const { told, why } = useLook({ about: "files", project: id }, remote ? null : HERE);
  const inRepository = repos.value.branches[id] !== undefined;
  const changes = useLook(inRepository ? { about: "changes", at } : null, remote ? null : MARKS);
  const marks = useMemo(
    () => (changes.told ? statusesOf(changes.told) : new Map<string, string>()),
    [changes.told],
  );
  const tree = useMemo(() => treeOf(told?.files ?? [], told?.folders ?? []), [told]);
  const open = openFolders.value[id];
  const rows = useMemo(() => rowsOf(tree, open ?? new Set()), [tree, open]);
  const wanted = typed.trim().toLowerCase();
  const found = useMemo(
    () => (wanted ? (told?.files ?? []).filter((file) => file.toLowerCase().includes(wanted)) : []),
    [told, wanted],
  );
  const choose = (file: string, line: number | null = null): void => {
    openFile(at, file, line);
    chosen();
  };
  const menuOf = (row: Row): Item[][] => {
    const folder = row.open === null ? folderOf(row.path) : row.path;
    const status = marks.get(row.path);
    const isFolder = row.open !== null;
    return [
      newItems(id, folder),
      [
        { label: t("Copy path"), icon: "copy.svg", act: () => copy(`${path.replace(/[/\\]$/, "")}/${row.path}`) },
        { label: t("Copy relative path"), icon: "copy.svg", act: () => copy(row.path) },
        ...(isFolder ? [] : [{ label: t("Download"), icon: "arrow-down.svg", act: () => void download(id, row.path) }]),
      ],
      [
        ...(status && canStage(status)
          ? [
              {
                label: isFolder ? t("Add folder to git") : t("Add to git"),
                icon: "plus.svg",
                act: () => run({ name: "addToGit", project: id, path: row.path }),
              },
            ]
          : []),
        {
          label: t("Open in terminal"),
          icon: "square-terminal.svg",
          act: () => {
            run({ name: "openShell", project: id, folder, beside: focused.value });
            chosen();
          },
        },
        ...(remote
          ? []
          : [
              {
                label: t("Rename…"),
                icon: "pencil.svg",
                act: () =>
                  askFor({
                    title: t("Rename {name}", { name: row.name }),
                    value: row.name,
                    go: t("Rename"),
                    done: (to) => run({ name: "renameFile", project: id, path: row.path, to }),
                  }),
              },
            ]),
      ],
    ];
  };
  return (
    <aside
      class="flex h-full flex-col bg-sidebar text-sidebar-foreground"
      aria-label={t("Files")}
      onDragOver={(event) => hasFiles(event) && event.preventDefault()}
      onDrop={(event) => {
        if (!hasFiles(event)) return;
        event.preventDefault();
        const on = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-folder]") : null;
        void sendFiles({ project: id, folder: on?.dataset.folder ?? "" }, event.dataTransfer?.files ?? []);
      }}
      onContextMenu={(event) => openMenu(event, [newItems(id, "")], name)}
    >
      <header class="flex h-8 flex-none items-center border-b border-border pl-3 text-xs pointer-coarse:h-11">
        <h2 class="min-w-0 flex-1 truncate font-semibold text-muted-foreground">
          {t("FILES · {name}", { name })}
        </h2>
        <IconButton icon="refresh.svg" label={t("Refresh")} onClick={() => touched.value++} />
        <IconButton icon="plus.svg" label={t("Add files")} onClick={(event) => openMenu(event, [newItems(id, "")], name)} />
        <IconButton icon="close.svg" label={t("Close")} onClick={close} />
      </header>
      <div class="flex flex-none items-center gap-1 border-b border-border p-1">
        <input
          class="min-w-0 flex-1 rounded border border-border bg-background px-2 py-1 text-xs pointer-coarse:text-base"
          type="search"
          placeholder={inside ? t("Find in the project's files") : t("Search file names")}
          value={typed}
          onInput={({ currentTarget }) => setTyped(currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") setTyped("");
            else if (event.key === "Enter" && !inside && found[0]) choose(found[0]);
          }}
        />
        {!remote && (
          <button
            type="button"
            aria-pressed={inside}
            title={t("Search what is in the files")}
            class={`flex-none rounded px-2 py-1 text-xs pointer-coarse:py-2 ${inside ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground"}`}
            onClick={() => setInside(!inside)}
          >
            {t("Text")}
          </button>
        )}
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto py-1">
        {why && <p class="px-3 py-1 text-xs text-danger">{why}</p>}
        {!told && !why && <p class="px-3 py-1 text-xs text-muted-foreground">{t("Loading…")}</p>}
        {inside && wanted ? (
          <InFiles project={id} text={wanted} choose={choose} />
        ) : wanted ? (
          <>
            {found.slice(0, MOST_FOUND).map((file) => (
              <FoundFile key={file} file={file} status={marks.get(file)} choose={() => choose(file)} />
            ))}
            {!found.length && told && <p class="px-3 py-1 text-xs text-muted-foreground">{t("Nothing found")}</p>}
          </>
        ) : (
          rows.map((row) => (
            <TreeRow
              key={row.path}
              row={row}
              status={marks.get(row.path)}
              choose={() => (row.open === null ? choose(row.path) : toggle(id, row.path))}
              menu={(event) => openMenu(event, menuOf(row), row.name)}
            />
          ))
        )}
      </div>
    </aside>
  );
}

function newItems(project: string, folder: string): Item[] {
  return [
    { label: t("New file…"), icon: "file-plus.svg", act: () => newItem(project, folder, false) },
    { label: t("New folder…"), icon: "folder-plus.svg", act: () => newItem(project, folder, true) },
    { label: t("Upload files…"), icon: "arrow-up.svg", act: () => pickFiles({ project, folder }) },
  ];
}

function copy(text: string): void {
  if (!navigator.clipboard) return report(t("Your browser only lets muxel use the clipboard over HTTPS"));
  navigator.clipboard.writeText(text).catch(report);
}

async function download(project: string, path: string): Promise<void> {
  try {
    const address = URL.createObjectURL(await fetchFile({ project, path }));
    const link = document.createElement("a");
    link.href = address;
    link.download = nameOf(path);
    link.click();
    // The browser has begun to read it by then.
    setTimeout(() => URL.revokeObjectURL(address), 60_000);
  } catch (error) {
    report(error);
  }
}

const rowLooks =
  "flex min-w-0 flex-1 items-center gap-1.5 py-0.5 pr-1 text-left text-xs pointer-coarse:py-2 pointer-coarse:text-sm";

function TreeRow(props: { row: Row; status: string | undefined; choose(): void; menu(event: MouseEvent): void }) {
  const { row, status, choose, menu } = props;
  const isFolder = row.open !== null;
  return (
    <div
      data-folder={isFolder ? row.path : folderOf(row.path)}
      class="group mx-1 flex items-center rounded hover:bg-sidebar-accent/50"
      onContextMenu={menu}
    >
      <button
        type="button"
        aria-expanded={row.open ?? undefined}
        class={rowLooks}
        style={{ paddingLeft: `${row.depth * 12 + 6}px` }}
        title={row.path}
        onClick={choose}
      >
        <Icon name={isFolder ? (row.open ? "chevron-down.svg" : "chevron-right.svg") : "file.svg"} class="text-muted-foreground" />
        <span class="min-w-0 flex-1 truncate">{row.name}</span>
        {status && <MarkOf status={status} />}
      </button>
      <IconButton
        icon="ellipsis-vertical.svg"
        label={t("File menu")}
        class="size-5 opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:size-9 pointer-coarse:opacity-100"
        onClick={menu}
      />
    </div>
  );
}

function FoundFile({ file, status, choose }: { file: string; status: string | undefined; choose(): void }) {
  return (
    <button type="button" class={`${rowLooks} mx-1 w-[calc(100%-0.5rem)] rounded pl-2 hover:bg-sidebar-accent/50`} title={file} onClick={choose}>
      <Icon name="file.svg" class="text-muted-foreground" />
      <span class="max-w-[70%] flex-none truncate">{nameOf(file)}</span>
      <span class="min-w-0 flex-1 truncate text-muted-foreground">{folderOf(file)}</span>
      {status && <MarkOf status={status} />}
    </button>
  );
}

function InFiles(props: { project: string; text: string; choose(file: string, line: number): void }) {
  const { project, text, choose } = props;
  const [settled, setSettled] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setSettled(text), PAUSE);
    return () => clearTimeout(timer);
  }, [text]);
  const long = settled.length > 1;
  const { told, why } = useLook(long ? { about: "find", project, text: settled } : null);
  const quiet = "px-3 py-1 text-xs text-muted-foreground";
  if (!long || settled !== text) return <p class={quiet}>{text.length > 1 ? t("Searching…") : t("Type two letters or more")}</p>;
  if (!told) return <p class={quiet}>{why ?? t("Searching…")}</p>;
  if (!told.hits.length) return <p class={quiet}>{t("Nothing found")}</p>;
  const byFile = new Map<string, Hit[]>();
  for (const hit of told.hits) byFile.set(hit.path, [...(byFile.get(hit.path) ?? []), hit]);
  return (
    <>
      {[...byFile].map(([file, hits]) => (
        <section key={file} class="mb-1">
          <h3 class="truncate px-3 py-0.5 text-xs text-muted-foreground" title={file}>
            {file}
          </h3>
          {hits.map((hit) => (
            <button
              key={hit.line}
              type="button"
              class={`${rowLooks} mx-1 w-[calc(100%-0.5rem)] rounded pl-3 font-mono hover:bg-sidebar-accent/50`}
              onClick={() => choose(file, hit.line)}
            >
              <span class="w-8 flex-none text-right text-muted-foreground">{hit.line}</span>
              <span class="truncate">{hit.text}</span>
            </button>
          ))}
        </section>
      ))}
      {told.more && <p class={quiet}>{t("There is more. Type more to narrow it down.")}</p>}
    </>
  );
}
