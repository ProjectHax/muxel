// What git can do to a project or a worktree, as menus and dialogs.

import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { askFor } from "./dialogs";
import { t } from "./i18n";
import { look, useLook } from "./look";
import { closeDialog, Dialog, DialogButton, dialog, type Item, submenu } from "./menu";
import type { Change, GitAct, Project, Repo, Worktree, WorktreeAct } from "./proto";
import { report, run, touched } from "./session";
import { focused, repos } from "./store";
import { isConflict, markOf } from "./tree";

const git = (project: string, act: GitAct): void => run({ name: "git", project, act });
const forWorktree = (worktree: string, act: WorktreeAct): void => run({ name: "forWorktree", worktree, act });

export const openDiff = (at: Repo): void => run({ name: "openDiff", at, beside: focused.value });

function branchItems(project: string, act: (branch: string) => void): Item[] {
  const known = repos.value.branches[project];
  return (known?.all ?? []).map((branch) => ({
    label: branch,
    icon: "git-branch.svg",
    mark: branch === known?.current ? "✓" : undefined,
    act: () => act(branch),
  }));
}

/** Nothing for a project that isn't in a repository. */
export function gitGroups({ id, name, remote }: Project): Item[][] {
  if (!repos.value.branches[id]) return [];
  return [
    [
      ...(remote
        ? []
        : [{ label: t("Git diff"), icon: "diff.svg", act: () => openDiff({ kind: "project", id }) }]),
      submenu({ label: t("Switch branch"), icon: "git-branch.svg" }, () => [
        branchItems(id, (branch) => git(id, { kind: "switchBranch", branch })),
      ]),
      {
        label: t("New branch…"),
        icon: "plus.svg",
        act: () =>
          askFor({
            title: t("New branch in {name}", { name }),
            value: "",
            hint: t("Branch name"),
            go: t("Create"),
            done: (branch) => branch.trim() && git(id, { kind: "newBranch", name: branch }),
          }),
      },
    ],
    [
      { label: t("Commit…"), icon: "check.svg", act: () => (dialog.value = <Commit project={id} />) },
      { label: t("Pull"), icon: "arrow-down.svg", act: () => git(id, { kind: "pull" }) },
      { label: t("Push"), icon: "arrow-up.svg", act: () => git(id, { kind: "push" }) },
      { label: t("Fetch"), icon: "refresh.svg", act: () => git(id, { kind: "fetch" }) },
    ],
    [
      { label: t("Stash changes"), icon: "inbox.svg", act: () => git(id, { kind: "stash" }) },
      { label: t("Pop stash"), act: () => git(id, { kind: "popStash" }) },
      { label: t("Drop stash"), danger: true, act: () => git(id, { kind: "dropStash" }) },
    ],
    [
      {
        label: t("Git command…"),
        icon: "square-terminal.svg",
        act: () => (dialog.value = <GitCommand project={id} name={name} />),
      },
    ],
  ];
}

export function worktreeGitGroups({ id, name }: Worktree, inProject: Project, used: boolean): Item[][] {
  const at: Repo = { kind: "worktree", id };
  const here = !inProject.remote;
  const pull = (isNew: boolean, label: string): Item => ({
    label,
    icon: "globe.svg",
    act: () => (dialog.value = <PullRequest worktree={id} isNew={isNew} name={name} />),
  });
  return [
    here
      ? [
          { label: t("View changes"), icon: "diff.svg", act: () => openDiff(at) },
          { label: t("Push branch"), icon: "arrow-up.svg", act: () => forWorktree(id, { kind: "push" }) },
          pull(true, t("Create PR…")),
          ...(repos.value.pullRequests ? [pull(false, t("Open PR"))] : []),
        ]
      : [],
    [
      submenu({ label: t("Merge into…"), icon: "git-branch.svg" }, () => [
        branchItems(inProject.id, (branch) => forWorktree(id, { kind: "mergeInto", branch })),
      ]),
    ],
    [
      ...(here
        ? [
            {
              label: t("Discard changes…"),
              icon: "rotate-ccw.svg",
              danger: true,
              act: () => forWorktree(id, { kind: "discardChanges" }),
            },
            {
              label: t("Discard worktree…"),
              icon: "delete.svg",
              danger: true,
              act: () => forWorktree(id, { kind: "discard" }),
            },
          ]
        : []),
      {
        label: t("Delete worktree"),
        icon: "delete.svg",
        danger: true,
        disabled: used,
        act: () => forWorktree(id, { kind: "delete" }),
      },
    ],
  ];
}

const markColor = {
  conflict: "text-danger",
  new: "text-success",
  added: "text-success",
  modified: "text-warning",
  deleted: "text-danger",
  other: "text-primary",
};

/** The letter of a change, in its colour. */
export function MarkOf({ status }: { status: string }) {
  const { letter, kind } = markOf(status);
  return (
    <span class={`w-3 flex-none text-center text-xs font-bold ${markColor[kind]}`} title={status}>
      {letter}
    </span>
  );
}

const field = "w-full rounded border border-border bg-background px-2 py-1.5 pointer-coarse:text-base";

/** Choose what to commit, and say what it is. */
function Commit({ project }: { project: string }) {
  const { told, why } = useLook({ about: "changes", at: { kind: "project", id: project } });
  const [message, setMessage] = useState("");
  /** Those that were unticked, as the list may still change. */
  const [left, setLeft] = useState<string[]>([]);
  const box = useRef<HTMLTextAreaElement>(null);
  useEffect(() => box.current?.focus(), []);
  const files = told?.files ?? [];
  const chosen = files.filter(({ path }) => !left.includes(path));
  const ready = message.trim() !== "" && chosen.length > 0;
  const send = (): void => {
    if (!ready) return;
    closeDialog();
    git(project, { kind: "commit", message, paths: chosen.map(({ path }) => path) });
  };
  return (
    <Dialog title={t("Commit")} cancel={closeDialog}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          send();
        }}
      >
        <textarea
          ref={box}
          rows={3}
          class={field}
          placeholder={t("Commit message")}
          value={message}
          onInput={({ currentTarget }) => setMessage(currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || !(event.ctrlKey || event.metaKey)) return;
            event.preventDefault();
            send();
          }}
        />
        <div class="mt-2 max-h-[40vh] overflow-y-auto">
          {!told && <p class="text-muted-foreground">{why ?? t("Loading…")}</p>}
          {told && !files.length && <p class="text-muted-foreground">{t("Nothing to commit")}</p>}
          {files.length > 1 && (
            <Tick
              on={chosen.length === files.length}
              set={(on) => setLeft(on ? [] : files.map(({ path }) => path))}
            >
              <span class="text-muted-foreground">
                {t("{chosen} of {all} files", { chosen: String(chosen.length), all: String(files.length) })}
              </span>
            </Tick>
          )}
          {files.map(({ path, status }) => (
            <Tick
              key={path}
              on={!left.includes(path)}
              set={(on) => setLeft((left) => (on ? left.filter((one) => one !== path) : [...left, path]))}
            >
              <MarkOf status={status} />
              <span class="truncate" title={path}>
                {path}
              </span>
              {isConflict(status) && <span class="text-xs text-danger">{t("in conflict")}</span>}
            </Tick>
          ))}
        </div>
        <div class="mt-3 flex justify-end gap-2">
          <DialogButton onClick={closeDialog}>{t("Cancel")}</DialogButton>
          <DialogButton kind="primary" submit disabled={!ready}>
            {t("Commit")}
          </DialogButton>
        </div>
      </form>
    </Dialog>
  );
}

function Tick(props: { on: boolean; set(on: boolean): void; children: ComponentChildren }) {
  return (
    <label class="flex items-center gap-2 py-0.5 pointer-coarse:py-2">
      <input
        type="checkbox"
        class="size-4 flex-none accent-primary"
        checked={props.on}
        onChange={({ currentTarget }) => props.set(currentTarget.checked)}
      />
      {props.children}
    </label>
  );
}

/** Lines typed after `git`, and what it said. */
function GitCommand({ project, name }: { project: string; name: string }) {
  const [line, setLine] = useState("");
  const [said, setSaid] = useState<{ line: string; output: string; failed: boolean } | null>(null);
  const [running, setRunning] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => input.current?.focus(), []);
  const send = async (): Promise<void> => {
    if (running || !line.trim()) return;
    setRunning(true);
    try {
      const { code, output } = await look({ about: "gitCommand", project, line });
      setSaid({ line, output, failed: code !== 0 });
      if (code === 0) setLine("");
    } catch (error) {
      setSaid({ line, output: error instanceof Error ? error.message : String(error), failed: true });
    }
    setRunning(false);
    touched.value++;
  };
  return (
    <Dialog title={t("Git command in {name}", { name })} cancel={closeDialog}>
      <form
        class="flex items-center gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
        <span class="font-mono text-muted-foreground">git</span>
        <input
          ref={input}
          class={`${field} font-mono`}
          autocapitalize="none"
          autocomplete="off"
          spellcheck={false}
          placeholder="log --oneline -10"
          value={line}
          onInput={({ currentTarget }) => setLine(currentTarget.value)}
        />
        <DialogButton kind="primary" submit disabled={running || !line.trim()}>
          {running ? t("Running…") : t("Run")}
        </DialogButton>
      </form>
      {said && (
        <pre
          class={`mt-3 max-h-[50vh] overflow-auto rounded border bg-background p-2 font-mono text-xs whitespace-pre-wrap ${said.failed ? "border-danger" : "border-border"}`}
        >
          <span class="text-muted-foreground">git {said.line}</span>
          {"\n"}
          {said.output || t("(no output)")}
        </pre>
      )}
      <div class="mt-3 flex justify-end">
        <DialogButton onClick={closeDialog}>{t("Close")}</DialogButton>
      </div>
    </Dialog>
  );
}

/** GitHub's own page. A press opens it: browsers stop pages that do so by themselves. */
function PullRequest({ worktree, isNew, name }: { worktree: string; isNew: boolean; name: string }) {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    look({ about: "pullRequest", worktree, new: isNew })
      .then(({ url }) => setUrl(url))
      .catch((error) => {
        closeDialog();
        report(error);
      });
  }, []);
  return (
    <Dialog title={isNew ? t("Pull request for {name}", { name }) : t("Pull request of {name}", { name })} cancel={closeDialog}>
      {url ? (
        <p class="break-all text-muted-foreground">{url}</p>
      ) : (
        <p class="text-muted-foreground">{isNew ? t("Pushing the branch…") : t("Loading…")}</p>
      )}
      <div class="mt-4 flex justify-end gap-2">
        <DialogButton onClick={closeDialog}>{t("Close")}</DialogButton>
        {url && /^https?:/.test(url) && (
          <a
            href={url}
            target="_blank"
            rel="noreferrer"
            class="rounded bg-primary px-3 py-1.5 text-primary-foreground hover:opacity-90 pointer-coarse:py-2.5"
            onClick={closeDialog}
          >
            {t("Open on the web")}
          </a>
        )}
      </div>
    </Dialog>
  );
}

/** How a change's file is named in a list: with the name it had, if that was another. */
export const shownPath = ({ path, was }: Change): string => (was ? `${was} → ${path}` : path);
