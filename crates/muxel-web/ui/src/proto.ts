// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from src/proto.rs.

export type FromPage = { "kind": "watch", feed: number, pane: string, } | { "kind": "unwatch", feed: number, } | { "kind": "drew", feed: number, bytes: number, } | { "kind": "do", id: number, command: Command, };

export type Command = { "name": "type", pane: string, text: string, } | { "name": "press", pane: string, key: Key, } | { "name": "paste", pane: string, text: string, } | { "name": "mouse", pane: string, report: string, } | { "name": "takeSize", pane: string, cols: number, rows: number, } | { "name": "openProject", project: string, };

export type Key = { 
/**
 * As GPUI names it: `enter`, `up`, `f5`, `c`.
 */
key: string, ctrl: boolean, alt: boolean, shift: boolean, 
/**
 * Command on a Mac, the Windows key elsewhere.
 */
platform: boolean, };

export type ToPage = { "kind": "hello", browser: string, } | { "kind": "state" } & State | { "kind": "done", id: number, error: string | null, } | { "kind": "ended", feed: number, };

export type State = { "topic": "workspace", "value": Workspace } | { "topic": "theme", "value": Theme } | { "topic": "projects", "value": Array<Project> } | { "topic": "statuses", "value": { [key in string]: PaneStatus } };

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
color: string | null, layout: Layout | null, panes: Array<Pane>, };

export type Layout = { "kind": "tabs", id: string, panes: Array<string>, active: number, } | { "kind": "split", stacked: boolean, sizes: Array<number>, parts: Array<Layout>, };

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
