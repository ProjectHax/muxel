// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from src/proto.rs.

export type FromPage = { "kind": "watch", feed: number, pane: string, } | { "kind": "unwatch", feed: number, } | { "kind": "drew", feed: number, bytes: number, } | { "kind": "do", id: number, command: Command, };

export type Command = { "name": "type", pane: string, text: string, } | { "name": "press", pane: string, key: Key, } | { "name": "paste", pane: string, text: string, } | { "name": "mouse", pane: string, report: string, } | { "name": "takeSize", pane: string, cols: number, rows: number, } | { "name": "openProject", project: string, } | { "name": "newPane", project: string, beside: string | null, place: Place, preset: string | null, worktree: string | null, } | { "name": "duplicate", pane: string, } | { "name": "close", panes: Array<string>, } | { "name": "undoClose", close: string, } | { "name": "finishClose", close: string, } | { "name": "restart", pane: string, } | { "name": "clearScrollback", pane: string, } | { "name": "togglePin", pane: string, } | { "name": "seen", pane: string, } | { "name": "rename", what: Named, to: string, } | { "name": "moveTab", pane: string, beside: string, to: Spot, } | { "name": "moveGroup", pane: string, beside: string, to: Spot, } | { "name": "resize", project: string, split: string, sizes: Array<number>, } | { "name": "runRunner", runner: string, project: string, beside: string | null, details: string, worktree: string | null, } | { "name": "runSharedRunner", shared: Shared, project: string, beside: string | null, details: string, } | { "name": "sendSharedSnippet", shared: Shared, pane: string, } | { "name": "runSharedLoop", shared: Shared, } | { "name": "sendSnippet", snippet: string, pane: string, } | { "name": "runLoop", id: string, } | { "name": "runWorkflow", id: string, } | { "name": "stopWorkflow", id: string, } | { "name": "pauseWorkflows", paused: boolean, } | { "name": "broadcast", panes: Array<string>, text: string, } | { "name": "useWorktree", on: boolean, } | { "name": "dismissNotification", id: string, } | { "name": "clearNotifications" } | { "name": "openFile", at: Repo, path: string, beside: string | null, } | { "name": "openDiff", at: Repo, beside: string | null, } | { "name": "openShell", project: string, folder: string, beside: string | null, } | { "name": "newItem", project: string, folder: string, path: string, isFolder: boolean, } | { "name": "renameFile", project: string, path: string, to: string, } | { "name": "addToGit", project: string, path: string, } | { "name": "stage", at: Repo, path: string, } | { "name": "unstage", at: Repo, path: string, } | { "name": "discardFile", at: Repo, path: string, 
/**
 * Where the list with it was read. A project's file isn't touched without.
 */
listedIn: RepoPlace | null, } | { "name": "git", project: string, act: GitAct, } | { "name": "forWorktree", worktree: string, act: WorktreeAct, } | { "name": "answer", id: string, choice: Choice, 
/**
 * Close without asking from now on.
 */
stopAsking: boolean, };

export type Key = { 
/**
 * As GPUI names it: `enter`, `up`, `f5`, `c`.
 */
key: string, ctrl: boolean, alt: boolean, shift: boolean, 
/**
 * Command on a Mac, the Windows key elsewhere.
 */
platform: boolean, };

export type Repo = { "kind": "project", "id": string } | { "kind": "worktree", "id": string };

export type GitAct = { "kind": "commit", message: string, paths: Array<string> | null, } | { "kind": "push" } | { "kind": "pull" } | { "kind": "fetch" } | { "kind": "stash" } | { "kind": "popStash" } | { "kind": "dropStash" } | { "kind": "switchBranch", branch: string, } | { "kind": "newBranch", name: string, };

export type WorktreeAct = { "kind": "push" } | { "kind": "mergeInto", branch: string, } | { "kind": "discardChanges" } | { "kind": "discard" } | { "kind": "delete" };

export type RepoPlace = { 
/**
 * The repository's root.
 */
top: string, 
/**
 * The folder's path from there, ending in `/` unless it is empty.
 */
prefix: string, };

export type Place = "tab" | "right" | "below";

export type Shared = { library: string, item: string, };

export type Spot = { "kind": "tab", before: number, } | { "kind": "middle" } | { "kind": "left" } | { "kind": "right" } | { "kind": "above" } | { "kind": "below" };

export type Named = { "kind": "pane", "id": string } | { "kind": "project", "id": string } | { "kind": "worktree", "id": string };

export type Choice = "confirm" | "alternative" | "cancel";

export type ToPage = { "kind": "hello", browser: string, } | { "kind": "state" } & State | { "kind": "done", id: number, error: string | null, 
/**
 * The pane that came of it, to go to.
 */
pane: string | null, } | { "kind": "question", question: Question | null, } | { "kind": "ended", feed: number, };

export type Question = { id: string, title: string, message: string, 
/**
 * Labels with values, such as the fingerprints of two keys.
 */
details: Array<[string, string]>, 
/**
 * What would be lost with unsaved text in it.
 */
unsaved: Array<string>, confirm: string, 
/**
 * Confirming it loses something.
 */
destroys: boolean, alternative: string | null, offersStopAsking: boolean, };

export type State = { "topic": "workspace", "value": Workspace } | { "topic": "theme", "value": Theme } | { "topic": "projects", "value": Array<Project> } | { "topic": "statuses", "value": { [key in string]: PaneStatus } } | { "topic": "launcher", "value": Launcher } | { "topic": "notifications", "value": Array<Notification> } | { "topic": "closing", "value": Array<Closing> } | { "topic": "repos", "value": Repos };

export type Workspace = { id: string, name: string, 
/**
 * The computer muxel runs on.
 */
host: string, version: string, };

export type Theme = { dark: boolean, 
/**
 * By name: `background`, `sidebar`, `border` and so on.
 */
colors: { [key in string]: string }, terminal: TerminalColors, monoFont: string, monoSize: number, };

export type TerminalColors = { background: string, foreground: string, cursor: string, selection: string, 
/**
 * The sixteen ANSI colours in order.
 */
ansi: Array<string>, };

export type Project = { id: string, name: string, path: string, 
/**
 * The SSH host's label, for a project on another computer.
 */
remote: string | null, 
/**
 * The colour of its name, when the user picked one.
 */
color: string | null, layout: Layout | null, panes: Array<Pane>, 
/**
 * Those that no pane is in, kept for later.
 */
kept: Array<Worktree>, };

export type Layout = { "kind": "tabs", id: string, panes: Array<string>, active: number, } | { "kind": "split", 
/**
 * Names it in [`Command::Resize`].
 */
key: string, stacked: boolean, sizes: Array<number>, parts: Array<Layout>, };

export type Pane = { id: string, title: string, 
/**
 * What to fetch as `icons/…`.
 */
icon: string, kind: PaneKind, worktree: Worktree | null, pinned: boolean, 
/**
 * Its terminal. Another one each time the program is started again, and none
 * when none runs.
 */
run: string | null, };

export type Worktree = { id: string, name: string, color: string, };

export type PaneKind = "terminal" | "editor" | "diff" | "browser";

export type PaneStatus = { 
/**
 * Which colour it is shown in.
 */
status: Status, 
/**
 * Done, and somebody has looked since: shown faintly.
 */
seen: boolean, 
/**
 * The words for it, as the desktop has them.
 */
label: string, cols: number, rows: number, 
/**
 * The browser whose size it has, if it isn't the desktop's.
 */
sizedBy: string | null, };

export type Status = "working" | "idle" | "blocked" | "done";

export type Launcher = { presets: Array<Launchable>, 
/**
 * The one selected in the desktop's toolbar.
 */
preset: string | null, 
/**
 * Where new agents open.
 */
place: Place, useWorktree: boolean, runners: Array<Launchable>, snippets: Array<Launchable>, loops: Array<Scheduled>, workflows: Array<Scheduled>, workflowsPaused: boolean, libraries: Array<Library>, 
/**
 * The desktop's shortcuts by action, as GPUI writes them: `ctrl-shift-p`.
 */
shortcuts: { [key in string]: string }, };

export type Launchable = { id: string, name: string, icon: string | null, };

export type Library = { id: string, name: string, runners: Array<LibraryItem>, snippets: Array<LibraryItem>, loops: Array<LibraryItem>, };

export type LibraryItem = { name: string, 
/**
 * Why it can't be used now.
 */
unavailable: string | null, };

export type Scheduled = { id: string, name: string, project: string, running: boolean, };

export type Notification = { id: string, 
/**
 * The pane it is about.
 */
pane: string | null, kind: NotificationKind, title: string, text: string, 
/**
 * The browser that this came of something done in.
 */
browser: string | null, };

export type NotificationKind = "blocked" | "done" | "success" | "error";

export type Closing = { id: string, text: string, 
/**
 * Seconds left to undo it, while they run.
 */
seconds: number | null, 
/**
 * It waits for someone to say whether to close or keep.
 */
needsDecision: boolean, };

export type Repos = { 
/**
 * By project, those that are in a repository.
 */
branches: { [key in string]: Branches }, 
/**
 * By worktree, how many files changed there.
 */
changed: { [key in string]: number }, 
/**
 * GitHub's command line tool is there, so pull requests can be made.
 */
pullRequests: boolean, };

export type Branches = { 
/**
 * The one checked out, if any is.
 */
current: string | null, all: Array<string>, };

export type Ask = { "about": "changes", at: Repo, } | { "about": "worktrees", project: string, } | { "about": "diff", of: DiffOf, } | { "about": "files", project: string, } | { "about": "find", project: string, text: string, } | { "about": "open", pane: string, } | { "about": "save", pane: string, text: string, 
/**
 * The [`Opened::version`] that `text` was made from. Anything else that is
 * there by now stays.
 */
version: string | null, 
/**
 * A name for the file, for a pane that has none: a path in the project.
 */
name: string | null, } | { "about": "html", markdown: string, } | { "about": "gitCommand", project: string, line: string, } | { "about": "pullRequest", worktree: string, new: boolean, };

export type DiffOf = { "kind": "file", at: Repo, path: string, } | { "kind": "commits", worktree: string, base: string, path: string, was: string | null, } | { "kind": "pane", pane: string, };

export type Told = { "about": "changes" } & Changes | { "about": "worktrees" } & Worktrees | { "about": "diff" } & Diff | { "about": "files" } & Files | { "about": "find" } & Found | { "about": "open" } & Opened | { "about": "save" } & Saved | { "about": "html" } & Html | { "about": "gitCommand" } & GitOutput | { "about": "pullRequest" } & PullRequest;

export type Refusal = { why: string, };

export type Changes = { 
/**
 * Where the folder is, unless git couldn't say.
 */
listedIn: RepoPlace | null, files: Array<Change>, };

export type Change = { 
/**
 * Two characters: what is staged, and what isn't.
 */
status: string, 
/**
 * From the repository's root.
 */
path: string, 
/**
 * Its path before it was renamed.
 */
was: string | null, };

export type Worktrees = { worktrees: Array<WorktreeFiles>, };

export type WorktreeFiles = { worktree: Worktree, branch: string, 
/**
 * The branch its commits are compared with.
 */
base: string | null, 
/**
 * A pane is in it, so it can't be deleted.
 */
used: boolean, committed: Array<Change>, uncommitted: Array<Change>, 
/**
 * What git said when it couldn't list them.
 */
error: string | null, };

export type Diff = { text: string, };

export type Files = { files: Array<string>, 
/**
 * Those with nothing in them.
 */
folders: Array<string>, };

export type Found = { hits: Array<Hit>, 
/**
 * There are more than these.
 */
more: boolean, };

export type Hit = { path: string, 
/**
 * From 1.
 */
line: number, text: string, };

export type Opened = { 
/**
 * Where the file is, unless it hasn't been given a name yet.
 */
path: string | null, 
/**
 * What it holds. Nothing if it isn't there, or isn't text.
 */
text: string | null, 
/**
 * Tells this text from any other. Nothing if there is no file.
 */
version: string | null, 
/**
 * Why there is no text to show.
 */
why: string | null, 
/**
 * What was typed on the desktop and not saved.
 */
unsaved: string | null, };

export type Saved = { 
/**
 * The version of what the file holds now.
 */
version: string, 
/**
 * If someone else changed the file, nothing was written, and this is in it.
 */
theirs: string | null, };

export type Html = { html: string, };

export type GitOutput = { 
/**
 * How it exited, unless something ended it.
 */
code: number | null, output: string, };

export type PullRequest = { url: string, };

export type SessionState = { 
/**
 * Whether the password is still to be asked for.
 */
signIn: boolean, 
/**
 * Whether there is a session to sign out of.
 */
signedIn: boolean, };

export type SignedIn = { 
/**
 * To be shown with every request. Unlike the cookie, only this page has it.
 */
key: string, };

export type WorkspaceEntry = { id: string, name: string, 
/**
 * A muxel window has it open, so a browser can too.
 */
open: boolean, 
/**
 * The one used last.
 */
current: boolean, };
