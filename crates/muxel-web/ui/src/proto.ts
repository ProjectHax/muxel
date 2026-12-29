// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from src/proto.rs.

export type FromPage = { "kind": "watch", feed: number, pane: string, } | { "kind": "unwatch", feed: number, } | { "kind": "drew", feed: number, bytes: number, } | { "kind": "do", id: number, command: Command, };

export type Command = { "name": "type", pane: string, text: string, } | { "name": "press", pane: string, key: Key, } | { "name": "paste", pane: string, text: string, } | { "name": "mouse", pane: string, report: string, } | { "name": "takeSize", pane: string, cols: number, rows: number, } | { "name": "openProject", project: string, } | { "name": "newPane", project: string, beside: string | null, place: Place, preset: string | null, worktree: string | null, } | { "name": "duplicate", pane: string, } | { "name": "close", panes: Array<string>, } | { "name": "undoClose", close: string, } | { "name": "finishClose", close: string, } | { "name": "restart", pane: string, } | { "name": "clearScrollback", pane: string, } | { "name": "togglePin", pane: string, } | { "name": "seen", pane: string, } | { "name": "rename", what: Named, to: string, } | { "name": "moveTab", pane: string, beside: string, to: Spot, } | { "name": "moveGroup", pane: string, beside: string, to: Spot, } | { "name": "resize", project: string, split: string, sizes: Array<number>, } | { "name": "runRunner", runner: string, project: string, beside: string | null, details: string, worktree: string | null, } | { "name": "runSharedRunner", shared: Shared, project: string, beside: string | null, details: string, } | { "name": "sendSharedSnippet", shared: Shared, pane: string, } | { "name": "runSharedLoop", shared: Shared, } | { "name": "sendSnippet", snippet: string, pane: string, } | { "name": "runLoop", id: string, } | { "name": "runWorkflow", id: string, } | { "name": "stopWorkflow", id: string, } | { "name": "pauseWorkflows", paused: boolean, } | { "name": "broadcast", panes: Array<string>, text: string, } | { "name": "useWorktree", on: boolean, } | { "name": "dismissNotification", id: string, } | { "name": "clearNotifications" } | { "name": "answer", id: string, choice: Choice, 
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

export type State = { "topic": "workspace", "value": Workspace } | { "topic": "theme", "value": Theme } | { "topic": "projects", "value": Array<Project> } | { "topic": "statuses", "value": { [key in string]: PaneStatus } } | { "topic": "launcher", "value": Launcher } | { "topic": "notifications", "value": Array<Notification> } | { "topic": "closing", "value": Array<Closing> };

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
pane: string | null, kind: NotificationKind, title: string, text: string, };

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
