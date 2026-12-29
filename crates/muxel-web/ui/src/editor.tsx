// An editor pane: text, formatted Markdown, or a picture.

import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useMemo, useRef } from "preact/hooks";
import { type Code, codeOf, forgetAllBut } from "./code";
import { askFor } from "./dialogs";
import { t } from "./i18n";
import { look, upload, useFile, useLook } from "./look";
import { Markdown, pictureType } from "./markdown";
import { editing, jump, openFile } from "./open";
import { IconButton, Notice } from "./parts";
import type { Opened, Pane, Project } from "./proto";
import { report, touched } from "./session";
import { projects } from "./store";

/** How often to look whether an agent wrote the file. A host is only asked when told to. */
const HERE = 1500;

/** Panes that show the text of a document or a drawing, not what it looks like. */
const raw = signal<Record<string, boolean>>({});

interface Props {
  pane: Pane;
  active: boolean;
  inProject: Project;
}

export default function EditorPane({ pane, active, inProject }: Props) {
  const { told, why } = useLook({ about: "open", pane: pane.id }, inProject.remote ? null : HERE);
  const all = projects.value;
  useEffect(() => {
    if (all) forgetAllBut(new Set(all.flatMap(({ panes }) => panes.map(({ id }) => id))));
  }, [all]);
  if (!told) return <Notice title={why ?? t("Loading…")} />;
  const type = told.path && pictureType(told.path);
  if (type && type !== "image/svg+xml") {
    return <Picture pane={pane} type={type} version={told.version} />;
  }
  if (told.why) return <Notice title={pane.title}>{told.why}</Notice>;
  return <TextPane pane={pane} active={active} inProject={inProject} opened={told} />;
}

function Picture({ pane, type, version }: { pane: Pane; type: string; version: string | null }) {
  const { address, why } = useFile({ pane: pane.id }, type, version);
  if (!address) return <Notice title={why ?? t("Loading…")} />;
  return (
    <div class="grid size-full place-items-center overflow-auto bg-background p-2">
      <img src={address} alt={pane.title} class="max-h-full max-w-full object-contain" />
    </div>
  );
}

function TextPane({ pane, active, inProject, opened }: Props & { opened: Opened }) {
  const { path, text, version } = opened;
  const code = useMemo(() => codeOf(pane.id, path, { text: text ?? "", version }), [pane.id]);
  const gone = path !== null && text === null;
  useEffect(() => {
    code.goesBy(path);
    if (text === null) code.isGone();
    else if (path !== null) code.heard({ text, version });
  }, [code, path, text, version]);

  const isSvg = path !== null && pictureType(path) === "image/svg+xml";
  const isDocument = path !== null && /\.(md|markdown)$/i.test(path);
  // A new one is there to be written.
  const showsRaw = !(isSvg || isDocument) || (raw.value[pane.id] ?? !text);
  const setRaw = (to: boolean): void => {
    raw.value = { ...raw.value, [pane.id]: to };
  };
  useEffect(() => {
    // Whether it started empty is asked once.
    if (raw.value[pane.id] === undefined && !text) setRaw(true);
  }, []);
  useEffect(() => {
    if (jump.value?.pane !== pane.id) return;
    const { line } = jump.value;
    jump.value = null;
    // Links to a line in a document show it as it reads.
    if (!isDocument) code.goTo(line);
  }, [jump.value, code]);

  const save = (): void => {
    if (path !== null) {
      code.save(null).catch(report).finally(() => touched.value++);
      return;
    }
    askFor({
      title: t("Save as"),
      value: "",
      hint: "docs/notes.md",
      go: t("Save"),
      done: (name) => name.trim() && code.save(name.trim()).catch(report).finally(() => touched.value++),
    });
  };
  const saveAs = (): void => {
    if (path === null) return save();
    askFor({
      title: t("Save a copy as"),
      value: "",
      hint: "docs/notes.md",
      go: t("Save"),
      done: (name) => name.trim() && void saveCopy(inProject.id, name.trim(), code.text()),
    });
  };
  useEffect(() => {
    if (!active) return;
    const mine = { save, saveAs, search: () => code.search() };
    editing.value = mine;
    if (showsRaw && !matchMedia("(pointer: coarse)").matches) code.focus();
    return () => {
      if (editing.value === mine) editing.value = null;
    };
  }, [active, path, showsRaw, code]);

  const shownPath = path === null ? null : within(inProject.path, path);
  const dirty = code.dirty.value;
  const theirs = code.theirs.value;
  const reads = showsRaw && !code.writing.value && !dirty && !gone;
  return (
    <div class="flex size-full flex-col bg-background">
      <div class="flex h-7 flex-none items-center gap-1 border-b border-border px-1 pl-2 text-xs pointer-coarse:h-11">
        <span class="min-w-0 flex-1 truncate text-muted-foreground" title={path ?? undefined}>
          {shownPath ?? t("Not saved yet")}
        </span>
        {isDocument && !showsRaw && (
          <IconButton icon="copy.svg" label={t("Copy as rich text")} onClick={() => copyRich(code.text())} />
        )}
        {(isDocument || isSvg) && <Small act={() => setRaw(!showsRaw)}>{showsRaw ? t("Rendered") : t("Raw")}</Small>}
        {inProject.remote && (
          <IconButton icon="refresh.svg" label={t("Reload")} onClick={() => touched.value++} />
        )}
        {reads ? (
          <Small act={() => code.write()}>{t("Edit")}</Small>
        ) : (
          <button
            type="button"
            disabled={!dirty && path !== null && !gone}
            class="rounded px-2 py-0.5 enabled:bg-primary enabled:text-primary-foreground disabled:text-muted-foreground pointer-coarse:px-3 pointer-coarse:py-2"
            onClick={save}
          >
            {t("Save")}
          </button>
        )}
      </div>
      {theirs && (
        <Bar text={t("This file changed since you began to edit it.")}>
          <Small act={() => code.takeTheirs()}>{t("Reload")}</Small>
          <Small act={() => code.keepMine()}>{t("Keep mine")}</Small>
        </Bar>
      )}
      {gone && <Bar text={t("This file is gone. Saving writes it again.")} />}
      {opened.unsaved !== null && opened.unsaved !== code.text() && !theirs && (
        <Bar text={t("The desktop has unsaved changes to this file.")}>
          <Small act={() => code.replace(opened.unsaved ?? "")}>{t("Use them here")}</Small>
        </Bar>
      )}
      <div class="min-h-0 flex-1">
        {showsRaw ? (
          <Editing key={pane.id} code={code} />
        ) : isSvg ? (
          <Drawing code={code} name={pane.title} />
        ) : (
          <Rendered code={code} project={inProject.id} path={path} />
        )}
      </div>
    </div>
  );
}

/** `path` from the project's folder, if it is in there. */
function within(folder: string, path: string): string {
  const inside = path.startsWith(folder) && /^[/\\]/.test(path.slice(folder.length));
  return inside ? path.slice(folder.length + 1) : path;
}

function Editing({ code }: { code: Code }) {
  const holder = useRef<HTMLDivElement>(null);
  useEffect(() => (holder.current ? code.show(holder.current) : undefined), [code]);
  return <div ref={holder} class="size-full" />;
}

function Rendered({ code, project, path }: { code: Code; project: string; path: string | null }) {
  const text = useMemo(() => code.text(), [code, code.edits.value]);
  return (
    <div class="size-full overflow-auto px-5 py-4 select-text">
      <Markdown text={text} from={{ project, path }} />
    </div>
  );
}

/** As a picture, a drawing can neither run anything nor fetch anything. */
function Drawing({ code, name }: { code: Code; name: string }) {
  const edits = code.edits.value;
  const address = useMemo(
    () => URL.createObjectURL(new Blob([code.text()], { type: "image/svg+xml" })),
    [code, edits],
  );
  useEffect(() => () => URL.revokeObjectURL(address), [address]);
  return (
    <div class="grid size-full place-items-center overflow-auto p-2">
      <img src={address} alt={name} class="max-h-full max-w-full object-contain" />
    </div>
  );
}

function Bar({ text, children }: { text: string; children?: ComponentChildren }) {
  return (
    <div class="flex flex-none flex-wrap items-center gap-2 bg-warning px-2 py-1 text-xs text-primary-foreground" role="status">
      <span class="min-w-0 flex-1">{text}</span>
      {children}
    </div>
  );
}

function Small({ act, children }: { act(): void; children: ComponentChildren }) {
  return (
    <button
      type="button"
      class="flex-none rounded bg-muted px-2 py-0.5 text-xs text-foreground hover:opacity-90 pointer-coarse:px-3 pointer-coarse:py-2"
      onClick={act}
    >
      {children}
    </button>
  );
}

async function saveCopy(project: string, name: string, text: string): Promise<void> {
  try {
    await upload({ project, folder: "" }, name, new Blob([text]));
    touched.value++;
    openFile({ kind: "project", id: project }, name);
  } catch (error) {
    report(error);
  }
}

/** For a mail or a word processor. The Markdown itself is there for everything else. */
function copyRich(markdown: string): void {
  if (!navigator.clipboard) return report(t("Your browser only lets muxel use the clipboard over HTTPS"));
  // Asked for right away and filled later, or Safari no longer counts the press.
  const html = look({ about: "html", markdown }).then(({ html }) => new Blob([html], { type: "text/html" }));
  const text = new Blob([markdown], { type: "text/plain" });
  navigator.clipboard.write([new ClipboardItem({ "text/html": html, "text/plain": text })]).catch(report);
}
