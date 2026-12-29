// What changed in the project and in its worktrees, as the desktop's Changes panel.

import { signal } from "@preact/signals";
import { useState } from "preact/hooks";
import { worktreeGroups } from "./actions";
import { showDiff } from "./diff-view";
import { gitGroups, MarkOf, shownPath } from "./git";
import { t } from "./i18n";
import { useLook } from "./look";
import { type Item, openMenu } from "./menu";
import { openFile } from "./open";
import { Icon, IconButton } from "./parts";
import type { Change, Changes, DiffOf, Project, Repo, WorktreeFiles } from "./proto";
import { changesOpen } from "./screen";
import { run } from "./session";
import { repos } from "./store";
import { canStage, canUnstage, folderOf, markOf, nameOf, pathOf } from "./tree";

/** How often to look again. On a host it takes a call over SSH. */
const HERE = 3000;
const ON_HOST = 10_000;

const tab = signal<"files" | "worktrees">("files");

export function ChangesPanel({ inProject }: { inProject: Project }) {
  const known = repos.value.branches[inProject.id];
  const every = inProject.remote ? ON_HOST : HERE;
  return (
    <aside class="flex h-full flex-col bg-sidebar text-sidebar-foreground" aria-label={t("Changes")}>
      <header class="flex h-8 flex-none items-center gap-1 border-b border-border px-1 text-xs pointer-coarse:h-11">
        {(["files", "worktrees"] as const).map((one) => (
          <button
            key={one}
            type="button"
            aria-pressed={tab.value === one}
            class={`rounded px-2 py-1 pointer-coarse:py-2 ${tab.value === one ? "bg-sidebar-accent text-sidebar-accent-foreground" : "text-muted-foreground"}`}
            onClick={() => (tab.value = one)}
          >
            {one === "files" ? t("Files") : t("Worktrees")}
          </button>
        ))}
        <span class="flex-1" />
        {known && (
          <button
            type="button"
            class="flex min-w-0 items-center gap-1 rounded px-1.5 py-1 hover:bg-sidebar-accent"
            title={t("Git")}
            onClick={(event) => openMenu(event, gitGroups(inProject), inProject.name)}
          >
            <Icon name="git-branch.svg" />
            <span class="truncate">{known.current ?? t("no branch")}</span>
          </button>
        )}
        <IconButton icon="close.svg" label={t("Close")} onClick={() => (changesOpen.value = false)} />
      </header>
      {!known ? (
        <p class="p-3 text-xs text-muted-foreground">{t("Not a git repository.")}</p>
      ) : tab.value === "files" ? (
        <Files key={inProject.id} inProject={inProject} every={every} />
      ) : (
        <Worktrees key={inProject.id} inProject={inProject} every={every} />
      )}
    </aside>
  );
}

function Files({ inProject, every }: { inProject: Project; every: number }) {
  const at: Repo = { kind: "project", id: inProject.id };
  const { told, why } = useLook({ about: "changes", at }, every);
  const [message, setMessage] = useState("");
  const commit = (): void => {
    if (!message.trim() || !told?.files.length) return;
    run({ name: "git", project: inProject.id, act: { kind: "commit", message, paths: null } });
    setMessage("");
  };
  return (
    <>
      <div class="min-h-0 flex-1 overflow-y-auto py-1">
        {why && <p class="px-3 py-1 text-xs text-danger">{why}</p>}
        {!told && !why && <p class="px-3 py-1 text-xs text-muted-foreground">{t("Loading…")}</p>}
        {told?.files.length === 0 && (
          <p class="px-3 py-1 text-xs text-muted-foreground">{t("Clean — no changes.")}</p>
        )}
        {told?.files.map((change) => (
          <Row
            key={change.path}
            change={change}
            of={{ kind: "file", at, path: change.path }}
            at={at}
            file={pathOf(change.path, told.listedIn)}
            listedIn={told.listedIn}
          />
        ))}
      </div>
      <form
        class="flex-none border-t border-border p-2"
        onSubmit={(event) => {
          event.preventDefault();
          commit();
        }}
      >
        <textarea
          rows={2}
          class="w-full rounded border border-border bg-background px-2 py-1 pointer-coarse:text-base"
          placeholder={t("Commit message")}
          value={message}
          onInput={({ currentTarget }) => setMessage(currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || !(event.ctrlKey || event.metaKey)) return;
            event.preventDefault();
            commit();
          }}
        />
        <button
          type="submit"
          disabled={!message.trim() || !told?.files.length}
          class="mt-1 w-full rounded bg-primary px-3 py-1 text-primary-foreground enabled:hover:opacity-90 disabled:opacity-50 pointer-coarse:py-2.5"
        >
          {t("Commit all")}
        </button>
      </form>
    </>
  );
}

function Worktrees({ inProject, every }: { inProject: Project; every: number }) {
  const { told, why } = useLook({ about: "worktrees", project: inProject.id }, every);
  return (
    <div class="min-h-0 flex-1 overflow-y-auto py-1">
      {why && <p class="px-3 py-1 text-xs text-danger">{why}</p>}
      {!told && !why && <p class="px-3 py-1 text-xs text-muted-foreground">{t("Loading…")}</p>}
      {told?.worktrees.length === 0 && (
        <p class="px-3 py-1 text-xs text-muted-foreground">{t("No worktrees")}</p>
      )}
      {told?.worktrees.map((one) => (
        <OneWorktree key={one.worktree.id} one={one} inProject={inProject} />
      ))}
    </div>
  );
}

function OneWorktree({ one, inProject }: { one: WorktreeFiles; inProject: Project }) {
  const [open, setOpen] = useState(false);
  const { worktree, branch, base, committed, uncommitted, error } = one;
  const at: Repo = { kind: "worktree", id: worktree.id };
  const count = committed.length + uncommitted.length;
  const menu = (event: MouseEvent): void => openMenu(event, worktreeGroups(worktree, inProject), worktree.name);
  const note = "py-1 pl-7 text-xs text-muted-foreground";
  return (
    <section>
      <div class="group mx-1 flex items-center rounded hover:bg-sidebar-accent/50" onContextMenu={menu}>
        <button
          type="button"
          aria-expanded={open}
          class="flex min-w-0 flex-1 items-center gap-1.5 px-1 py-1 text-left text-xs pointer-coarse:py-2.5"
          onClick={() => setOpen(!open)}
        >
          <Icon name={open ? "chevron-down.svg" : "chevron-right.svg"} />
          <span class="truncate" style={{ color: worktree.color }}>
            {worktree.name}
          </span>
          <span class="min-w-0 flex-1 truncate text-muted-foreground">{branch}</span>
          {count > 0 && <span class="text-muted-foreground">{count}</span>}
        </button>
        <IconButton icon="ellipsis-vertical.svg" label={t("Worktree menu")} onClick={menu} />
      </div>
      {open && (
        <>
          {error && <p class={note}>{error}</p>}
          {!error && !count && <p class={note}>{t("Clean — no changes.")}</p>}
          {base && committed.length > 0 && <p class={note}>{t("Committed since {base}", { base })}</p>}
          {base &&
            committed.map((change) => {
              const { path, was } = change;
              const of: DiffOf = { kind: "commits", worktree: worktree.id, base, path, was };
              return <Row key={path} change={change} of={of} at={at} file={path} listedIn={null} committed />;
            })}
          {committed.length > 0 && uncommitted.length > 0 && <p class={note}>{t("Not committed")}</p>}
          {uncommitted.map((change) => (
            <Row
              key={change.path}
              change={change}
              of={{ kind: "file", at, path: change.path }}
              at={at}
              file={change.path}
              listedIn={null}
            />
          ))}
        </>
      )}
    </section>
  );
}

function Row(props: {
  change: Change;
  of: DiffOf;
  at: Repo;
  /** Where to open it. */
  file: string | null;
  /** Where a project's list is from. Without that nothing can be thrown away. */
  listedIn: Changes["listedIn"];
  /** It is in a commit: there is nothing to stage or to throw away. */
  committed?: boolean;
}) {
  const { change, of, at, listedIn, committed } = props;
  const { path, status } = change;
  // Git lists a folder where everything is new as one entry.
  const isFolder = path.endsWith("/");
  const bare = isFolder ? path.slice(0, -1) : path;
  const name = nameOf(bare) + (isFolder ? "/" : "");
  const file = isFolder || markOf(status).kind === "deleted" ? null : props.file;
  const view = (): void => showDiff({ of, title: shownPath(change), at, file });
  const groups = (): Item[][] => [
    [{ label: t("View diff"), icon: "diff.svg", act: view }],
    committed
      ? []
      : [
          {
            label: t("Stage"),
            icon: "plus.svg",
            disabled: !canStage(status),
            act: () => run({ name: "stage", at, path }),
          },
          {
            label: t("Unstage"),
            icon: "minus.svg",
            disabled: !canUnstage(status),
            act: () => run({ name: "unstage", at, path }),
          },
          ...(listedIn || at.kind === "worktree"
            ? [
                {
                  label: t("Discard changes…"),
                  icon: "rotate-ccw.svg",
                  danger: true,
                  act: () => run({ name: "discardFile", at, path, listedIn }),
                },
              ]
            : []),
        ],
    [
      {
        label: t("Open file"),
        icon: "file.svg",
        disabled: file === null,
        act: () => file !== null && openFile(at, file),
      },
    ],
  ];
  const menu = (event: MouseEvent): void => openMenu(event, groups(), name);
  const staged = !committed && canUnstage(status);
  return (
    <div class="group mx-1 flex items-center rounded hover:bg-sidebar-accent/50" onContextMenu={menu}>
      <button
        type="button"
        class="flex min-w-0 flex-1 items-center gap-2 py-1 pl-2 text-left text-xs pointer-coarse:py-2.5"
        title={shownPath(change)}
        onClick={view}
      >
        <MarkOf status={status} />
        <span class="max-w-[70%] flex-none truncate">{name}</span>
        <span class="min-w-0 flex-1 truncate text-muted-foreground">{folderOf(bare)}</span>
        {staged && <span class="flex-none text-muted-foreground">{t("staged")}</span>}
      </button>
      <IconButton
        icon="ellipsis-vertical.svg"
        label={t("File menu")}
        class="opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:size-9 pointer-coarse:opacity-100"
        onClick={menu}
      />
    </div>
  );
}
