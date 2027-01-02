// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from src/proto.rs.

export type Auto = { on: boolean, 
/**
 * What is typed to it.
 */
message: string, 
/**
 * The message is this pane's own.
 */
own: boolean, };

export type Asked = { text: string, choices: Array<Offered>, };

export type Offered = { label: string, 
/**
 * What the agent says about it.
 */
more: string, 
/**
 * Where several can be taken: whether this one is.
 */
ticked: boolean | null, 
/**
 * The agent then waits for something to be typed.
 */
wantsWords: boolean, };

export type FromPage = { "kind": "watch", feed: number, pane: string, } | { "kind": "unwatch", feed: number, } | { "kind": "drew", feed: number, bytes: number, } | { "kind": "do", id: number, command: Command, };

export type Command = { "name": "type", pane: string, text: string, } | { "name": "press", pane: string, key: Key, } | { "name": "paste", pane: string, text: string, } | { "name": "mouse", pane: string, report: string, } | { "name": "choose", pane: string, 
/**
 * The [`Asked::text`] that it was shown with.
 */
question: string, choice: number, label: string, } | { "name": "takeSize", pane: string, cols: number, rows: number, } | { "name": "openProject", project: string, } | { "name": "newPane", project: string, beside: string | null, place: Place, preset: string | null, worktree: string | null, } | { "name": "duplicate", pane: string, } | { "name": "close", panes: Array<string>, } | { "name": "undoClose", close: string, } | { "name": "finishClose", close: string, } | { "name": "restart", pane: string, } | { "name": "clearScrollback", pane: string, } | { "name": "togglePin", pane: string, } | { "name": "seen", pane: string, } | { "name": "lookAt", pane: string | null, } | { "name": "checkForUpdates" } | { "name": "downloadUpdate" } | { "name": "restartMuxel" } | { "name": "rename", what: Named, to: string, } | { "name": "moveTab", pane: string, beside: string, to: Spot, } | { "name": "moveGroup", pane: string, beside: string, to: Spot, } | { "name": "resize", project: string, split: string, sizes: Array<number>, } | { "name": "runRunner", runner: string, project: string, beside: string | null, details: string, worktree: string | null, } | { "name": "runSharedRunner", shared: Shared, project: string, beside: string | null, details: string, } | { "name": "sendSharedSnippet", shared: Shared, pane: string, } | { "name": "runSharedLoop", shared: Shared, } | { "name": "sendSnippet", snippet: string, pane: string, } | { "name": "runLoop", id: string, } | { "name": "runWorkflow", id: string, } | { "name": "stopWorkflow", id: string, } | { "name": "pauseWorkflows", paused: boolean, } | { "name": "switchWorkflow", id: string, on: boolean, } | { "name": "dismissWorkflow", id: string, } | { "name": "switchOnTeamWorkflow", of: TeamItem, 
/**
 * Nothing for one that is as it was when it was switched off.
 */
picks: TeamPicks | null, } | { "name": "switchOffTeamWorkflow", of: TeamItem, } | { "name": "removeTeamWorkflow", of: TeamItem, } | { "name": "addTask", 
/**
 * What it is about.
 */
project: string | null, title: string, toTeam: boolean, } | { "name": "task", task: string, act: TaskAct, } | { "name": "startTask", task: string, project: string | null, beside: string | null, } | { "name": "broadcast", panes: Array<string>, text: string, } | { "name": "useWorktree", on: boolean, } | { "name": "useTmux", on: boolean, } | { "name": "autoContinue", pane: string, on: boolean, } | { "name": "autoMessage", pane: string, text: string, } | { "name": "saveStartup", project: string, } | { "name": "launchStartup", project: string, } | { "name": "reconnect", project: string, } | { "name": "dismissNotification", id: string, } | { "name": "clearNotifications" } | { "name": "openFile", at: Repo, path: string, beside: string | null, } | { "name": "openDiff", at: Repo, beside: string | null, } | { "name": "openShell", project: string, folder: string, beside: string | null, } | { "name": "newItem", project: string, folder: string, path: string, isFolder: boolean, } | { "name": "renameFile", project: string, path: string, to: string, } | { "name": "addToGit", project: string, path: string, } | { "name": "stage", at: Repo, path: string, } | { "name": "unstage", at: Repo, path: string, } | { "name": "discardFile", at: Repo, path: string, 
/**
 * Where the list with it was read. A project's file isn't touched without.
 */
listedIn: RepoPlace | null, } | { "name": "git", project: string, act: GitAct, } | { "name": "forWorktree", worktree: string, act: WorktreeAct, } | { "name": "saveItem", edited: Edited, } | { "name": "deleteItem", item: ItemId, } | { "name": "shareItem", item: ItemId, share: boolean, } | { "name": "defaultPreset", preset: string, } | { "name": "setProject", project: string, option: ProjectOption, } | { "name": "import", project: string, outsider: string, } | { "name": "stopChat", chat: string, } | { "name": "retryChat", chat: string, picks: ChatPicks, } | { "name": "renameChat", chat: string, to: string, } | { "name": "deleteChat", chat: string, } | { "name": "dropChatFile", file: string, } | { "name": "listChatModels", harness: Harness, } | { "name": "addAccomplishment", project: string, text: string, } | { "name": "deleteAccomplishment", project: string, entry: Accomplishment, } | { "name": "addReminder", project: string, 
/**
 * Such as `15m`, `14:30` or `tomorrow 9am`.
 */
when: string, message: string, 
/**
 * How far the browser's clock is from UTC now, in seconds.
 */
offset: number, } | { "name": "reminder", project: string, id: string, act: ReminderAct, } | { "name": "dismissReminders" } | { "name": "silenceReminders" } | { "name": "newProject", host: string | null, folder: string, 
/**
 * An empty one is the folder's.
 */
label: string, } | { "name": "moveProject", project: string, up: boolean, } | { "name": "deleteProject", project: string, } | { "name": "addLibrary", url: string, 
/**
 * An empty one is the repository's own choice.
 */
branch: string, 
/**
 * An empty one comes from the address.
 */
label: string, } | { "name": "library", library: string, act: LibraryAct, } | { "name": "copyShared", kind: SavedKind, shared: Shared, project: string | null, } | { "name": "switchOnLoop", shared: Shared, version: string, project: string, 
/**
 * For one that names no agent.
 */
agent: string | null, } | { "name": "switchOffLoop", shared: Shared, } | { "name": "answer", id: string, choice: Choice, 
/**
 * Close without asking from now on.
 */
stopAsking: boolean, 
/**
 * The password, if it [asks for one](Question::password).
 */
typed: string | null, };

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
pane: string | null, } | { "kind": "question", question: Question | null, } | { "kind": "ended", feed: number, } | { "kind": "notify", note: Note, } | { "kind": "chime", sound: Sound, } | { "kind": "replied", pane: string, };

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
destroys: boolean, alternative: string | null, offersStopAsking: boolean, 
/**
 * It takes a password to confirm it.
 */
password: boolean, };

export type State = { "topic": "workspace", "value": Workspace } | { "topic": "theme", "value": Theme } | { "topic": "projects", "value": Array<Project> } | { "topic": "statuses", "value": { [key in string]: PaneStatus } } | { "topic": "launcher", "value": Launcher } | { "topic": "notifications", "value": Array<Notification> } | { "topic": "closing", "value": Array<Closing> } | { "topic": "repos", "value": Repos } | { "topic": "alarm", "value": Alarm } | { "topic": "update", "value": Update };

export type Workspace = { id: string, name: string, 
/**
 * The computer muxel runs on.
 */
host: string, version: string, };

export type Theme = { dark: boolean, 
/**
 * By name: `background`, `sidebar`, `border` and so on.
 */
colors: { [key in string]: string }, terminal: TerminalColors, monoFont: string, };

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
kept: Array<Worktree>, 
/**
 * How many agents are on its list of those to start together.
 */
startup: number, 
/**
 * Why its SSH host can't be reached, if that is why it has nothing to show.
 */
unreachable: string | null, };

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
run: string | null, 
/**
 * The page in it.
 */
url: string | null, };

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
sizedBy: string | null, auto: Auto, asked: Asked | null, };

export type Status = "working" | "idle" | "blocked" | "done";

export type Launcher = { presets: Array<Launchable>, 
/**
 * The one selected in the desktop's toolbar.
 */
preset: string | null, 
/**
 * Where new agents open.
 */
place: Place, useWorktree: boolean, 
/**
 * Nothing where there is no tmux.
 */
useTmux: boolean | null, runners: Array<Launchable>, snippets: Array<Launchable>, loops: Array<Scheduled>, workflows: Array<Scheduled>, workflowsPaused: boolean, 
/**
 * How many workflows need somebody.
 */
workflowsWaiting: number, 
/**
 * How many tasks the user has to do, if there are tasks at all.
 */
tasks: number | null, libraries: Array<Library>, 
/**
 * The desktop's shortcuts by action, as GPUI writes them: `ctrl-shift-p`.
 */
shortcuts: { [key in string]: string }, };

export type Launchable = { id: string, name: string, icon: string | null, 
/**
 * It is a web page and not a program.
 */
url: string | null, 
/**
 * A runner that requires non-empty details before launching.
 */
requireInput: boolean, };

export type Library = { id: string, name: string, runners: Array<LibraryItem>, snippets: Array<LibraryItem>, loops: Array<LibraryItem>, };

export type LibraryItem = { name: string, 
/**
 * A loop can be switched off.
 */
on: boolean, 
/**
 * Why it can't be used now.
 */
unavailable: string | null, 
/**
 * A runner that requires non-empty details before launching.
 */
requireInput: boolean, };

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

export type Ask = { "about": "changes", at: Repo, } | { "about": "worktrees", project: string, } | { "about": "diff", of: DiffOf, } | { "about": "files", project: string, } | { "about": "find", project: string, text: string, } | { "about": "open", pane: string, } | { "about": "reply", pane: string, } | { "about": "links", pane: string, line: number, text: string, } | { "about": "save", pane: string, text: string, 
/**
 * The [`Opened::version`] that `text` was made from. Anything else that is
 * there by now stays.
 */
version: string | null, 
/**
 * A name for the file, for a pane that has none: a path in the project.
 */
name: string | null, } | { "about": "html", markdown: string, } | { "about": "content" } | { "about": "password", of: ItemId, } | { "about": "testHost", host: string, password: string | null, } | { "about": "memory", project: string, } | { "about": "editMemory", project: string, edit: MemoryEdit, } | { "about": "accomplishments" } | { "about": "reminders" } | { "about": "tasks" } | { "about": "workflows" } | { "about": "workflowRuns", workflow: string, } | { "about": "newWorkflow", from: WorkflowFrom, } | { "about": "teamWorkflow", of: TeamItem, } | { "about": "chats", 
/**
 * The CLI that is chosen: its models are wanted.
 */
using: Harness | null, } | { "about": "chat", chat: string, 
/**
 * How many of its messages are known already.
 */
from: number, } | { "about": "findChats", text: string, } | { "about": "sendChat", 
/**
 * A new one if there is none.
 */
chat: string | null, picks: ChatPicks, text: string, 
/**
 * Uploaded before.
 */
files: Array<string>, } | { "about": "verifyFolder", host: string, folder: string, } | { "about": "findProjects", host: string, } | { "about": "importable", project: string, } | { "about": "folders", path: string | null, } | { "about": "makeFolder", path: string, } | { "about": "sharedLoop", shared: Shared, } | { "about": "skills", of: SkillsOf, } | { "about": "findSkills", source: string, } | { "about": "skillUpdates", of: SkillsOf, } | { "about": "changeSkills", of: SkillsOf, act: SkillsAct, } | { "about": "gitCommand", project: string, line: string, } | { "about": "pullRequest", worktree: string, new: boolean, };

export type DiffOf = { "kind": "file", at: Repo, path: string, } | { "kind": "commits", worktree: string, base: string, path: string, was: string | null, } | { "kind": "pane", pane: string, };

export type Told = { "about": "changes" } & Changes | { "about": "worktrees" } & Worktrees | { "about": "diff" } & Diff | { "about": "files" } & Files | { "about": "find" } & Found | { "about": "open" } & Opened | { "about": "reply" } & SpokenReply | { "about": "links" } & Links | { "about": "save" } & Saved | { "about": "html" } & Html | { "about": "content" } & Content | { "about": "password" } & Password | { "about": "testHost" } | { "about": "verifyFolder" } | { "about": "memory" } & Memory | { "about": "editMemory" } & Memory | { "about": "accomplishments" } & Accomplishments | { "about": "reminders" } & Reminders | { "about": "tasks" } & Tasks | { "about": "workflows" } & Workflows | { "about": "workflowRuns" } & WorkflowRuns | { "about": "newWorkflow" } & NewWorkflow | { "about": "teamWorkflow" } & TeamWorkflow | { "about": "chats" } & Chats | { "about": "chat" } & ChatNow | { "about": "findChats" } & FoundChats | { "about": "sendChat" } & SentChat | { "about": "findProjects" } & FoundProjects | { "about": "importable" } & Importable | { "about": "folders" } & Folders | { "about": "makeFolder" } & Folders | { "about": "sharedLoop" } & SharedLoop | { "about": "skills" } & Skills | { "about": "findSkills" } & FoundSkills | { "about": "skillUpdates" } & SkillUpdates | { "about": "changeSkills" } & SkillsChanged | { "about": "gitCommand" } & GitOutput | { "about": "pullRequest" } & PullRequest;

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

export type Content = { presets: Array<AgentPreset>, 
/**
 * By preset, its extra arguments as one line, to edit.
 */
args: { [key in string]: string }, 
/**
 * Those whose program isn't on this computer.
 */
missing: Array<string>, 
/**
 * The one new projects start with.
 */
defaultPreset: string | null, runners: Array<Runner>, snippets: Array<Snippet>, loops: Array<Loop>, workflows: Array<Workflow>, hosts: Array<RemoteHost>, identities: Array<Identity>, projects: Array<ProjectOptions>, libraries: Array<LibraryDetails>, 
/**
 * The team that items can be shared with.
 */
team: Team | null, };

export type ProjectOptions = { id: string, 
/**
 * In its host's spelling, for one on another computer.
 */
folder: string, host: string | null, color: string | null, defaultPreset: string | null, memory: boolean, accomplishments: boolean, reminders: boolean, };

export type ProjectOption = { "kind": "folder", "to": string } | { "kind": "color", "to": string | null } | { "kind": "defaultPreset", "to": string } | { "kind": "memory", "to": boolean } | { "kind": "accomplishments", "to": boolean } | { "kind": "reminders", "to": boolean };

export type LibraryDetails = { id: string, name: string, url: string, branch: string, lastPull: string, 
/**
 * How many of what is in it.
 */
counts: string | null, 
/**
 * What goes on with it now. Until it is over, nothing else can.
 */
busy: string | null, errors: Array<string>, notes: Array<string>, };

export type LibraryAct = { "kind": "rename", to: string, } | { "kind": "pull" } | { "kind": "resync" } | { "kind": "remove" };

export type Team = { name: string, 
/**
 * What may be shared with it now.
 */
may: Array<string>, 
/**
 * What it has a copy of.
 */
has: Array<string>, };

export type Edited = { 
/**
 * The item before, as the page got it. Nothing for a new one.
 */
was: SavedItem | null, item: SavedItem, 
/**
 * The extra arguments of a preset as one line, to use instead of its list.
 */
args: string | null, 
/**
 * A new password for a host or an identity. No page is ever told one.
 */
password: string | null, };

export type ItemId = { kind: SavedKind, id: string, };

export type Password = { saved: boolean, };

export type SharedLoop = { shared: Shared, prompt: string, 
/**
 * The agent it names, or nothing if that is to be picked.
 */
agent: string | null, schedule: LoopSchedule, autoModePresses: number, 
/**
 * Closes its pane after each run.
 */
exits: boolean, 
/**
 * Tells this content from any other.
 */
version: string, };

export type Folders = { 
/**
 * The folder these are in.
 */
path: string, parent: string | null, names: Array<string>, 
/**
 * Its drives, on Windows.
 */
drives: Array<string>, };

export type FoundProjects = { folders: Array<string>, };

export type Importable = { found: Array<Outsider>, };

export type Outsider = { 
/**
 * What to import it by, until this browser looks again.
 */
id: string, 
/**
 * Its preset, or else what runs.
 */
name: string, found: FoundAs, 
/**
 * What it works on, if that can be told.
 */
summary: string | null, folder: string, 
/**
 * Whether that is the project's folder or one in it.
 */
inProject: boolean, };

export type FoundAs = { "kind": "tmux", session: string, } | { "kind": "running", pid: number, conversation: boolean, } | { "kind": "conversation", modified: number, };

export type Chats = { 
/**
 * The latest first.
 */
chats: Array<ChatEntry>, 
/**
 * Whether they have been read yet.
 */
listed: boolean, clis: Array<ChatCli>, 
/**
 * What a new chat starts with.
 */
start: ChatPicks, 
/**
 * Why a chat couldn't be saved.
 */
unsaved: string | null, };

export type ChatEntry = { id: string, title: string, 
/**
 * In seconds since 1970.
 */
updated: number, harness: Harness, running: boolean, };

export type ChatCli = { harness: Harness, label: string, icon: string, installed: boolean, 
/**
 * Whether it can search the web.
 */
web: boolean, 
/**
 * Whether it takes images, if the model does.
 */
images: boolean, 
/**
 * The thinking levels of a model that isn't in `models`.
 */
efforts: Array<string>, models: Array<ChatModel>, loading: boolean, 
/**
 * Why its models couldn't be listed.
 */
error: string | null, };

export type ChatNow = { title: string, picks: ChatPicks, 
/**
 * The last message is being written by this muxel window.
 */
running: boolean, 
/**
 * What goes wrong with it, while its CLI goes on trying.
 */
trouble: string | null, 
/**
 * The command that signs in, if the last reply failed for want of that.
 */
signIn: string | null, 
/**
 * How many messages come before these.
 */
from: number, messages: Array<ChatMessage>, };

export type ChatPicks = { harness: Harness, 
/**
 * The model, as its CLI names it. `None` is the CLI's own default.
 */
model: string | null, 
/**
 * The thinking level, as its CLI names it. `None` is the model's default.
 */
effort: string | null, 
/**
 * The CLI's own web tools are on.
 */
web: boolean, };

export type ChatMessage = { id: string, role: Role, text: string, 
/**
 * What the model wrote while thinking, when its CLI shows it.
 */
thinking: string, 
/**
 * The web searches and pages a reply used.
 */
lookups: Array<string>, attachments: Array<Attachment>, 
/**
 * For a reply: what answered.
 */
picks: ChatPicks | null, outcome: Outcome, error: string | null, 
/**
 * Unix seconds.
 */
at: number, };

export type ChatModel = { 
/**
 * What the CLI is given.
 */
id: string, 
/**
 * What the person sees.
 */
name: string, 
/**
 * The thinking levels it takes, from the least.
 */
efforts: Array<string>, 
/**
 * It takes images.
 */
images: boolean, 
/**
 * The CLI uses it when it isn't told which.
 */
is_default: boolean, };

export type Attachment = { 
/**
 * What the person called it.
 */
name: string, 
/**
 * Its file in the chat's attachment folder.
 */
file: string, kind: AttachmentKind, 
/**
 * For an image, its type (`image/png`).
 */
mime: string, };

export type AttachmentKind = "image" | "text";

export type Harness = "claude" | "codex" | "opencode" | "grok" | "pi";

export type Outcome = "complete" | "running" | "stopped" | "failed";

export type Role = "user" | "assistant";

export type FoundChats = { chats: Array<string>, };

export type SentChat = { chat: string, };

export type Memory = { 
/**
 * Whether the project has it. If not there is nothing in it here.
 */
on: boolean, 
/**
 * Pinned ones first and then the newest.
 */
entries: Array<MemoryEntry>, };

export type MemoryEdit = { "kind": "add", title: string, note: string, tags: Array<string>, } | { "kind": "togglePin", id: string, } | { "kind": "delete", id: string, };

export type MemoryEntry = { id: string, 
/**
 * Short human title (the `##` heading).
 */
title: string, 
/**
 * Markdown body. Its first non-empty line doubles as the list summary.
 */
content: string, 
/**
 * Keywords for grep: synonyms, filenames, error strings, tools.
 */
tags: Array<string>, 
/**
 * Pinned entries are exempt from purge and the count cap, and sort first.
 */
pinned: boolean, 
/**
 * Unix seconds when first created (rendered as `YYYY-MM-DD`).
 */
created: number, 
/**
 * Unix seconds of last access/update — drives LRU ordering and purge.
 */
accessed: number, };

export type Accomplishments = { 
/**
 * How many days it goes back.
 */
days: number, projects: Array<AccomplishmentLog>, };

export type AccomplishmentLog = { project: string, 
/**
 * Oldest first.
 */
entries: Array<Accomplishment>, error: string | null, loading: boolean, };

export type Accomplishment = { 
/**
 * Local day it was accomplished, as seconds at that day's start (`0` = the line
 * carried no date yet; [`maintain`] stamps it).
 */
date: number, kind: AccomplishmentKind, 
/**
 * One-sentence description of the outcome.
 */
summary: string, 
/**
 * Which agent did it (`claude`, `codex`, …), when the line says.
 */
agent: string | null, 
/**
 * Short kebab-case name for the result (`#tmux-restart-race` in the file). A
 * later line with the same key corrects this entry. [`maintain`] gives every
 * entry one, so any of them can be corrected.
 */
key: string | null, 
/**
 * Local day of the latest correction, when it came on a later day than `date`.
 */
updated: number | null, };

export type AccomplishmentKind = "Feature" | "Fix" | "Refactor" | "Perf" | "Docs" | "Test" | "Chore" | "Other";

export type Reminders = { projects: Array<ReminderList>, };

export type ReminderList = { project: string, entries: Array<Reminder>, error: string | null, loading: boolean, };

export type Reminder = { id: string, 
/**
 * In seconds since 1970, or nothing if its line has no time that can be read.
 */
due: number | null, message: string, agent: string | null, };

export type ReminderAct = { "kind": "dismiss" } | { "kind": "snooze", minutes: number, };

export type Alarm = { 
/**
 * Whether they are heard on the computer muxel runs on.
 */
sounding: boolean, ringing: Array<Ringing>, };

export type Ringing = { project: string, id: string, due: number, message: string, agent: string | null, };

export type Tasks = { 
/**
 * Whose tasks are here too.
 */
team: string | null, 
/**
 * New ones can be the team's.
 */
mayAddToTeam: boolean, 
/**
 * A payment is overdue, so changes don't go anywhere.
 */
readOnly: boolean, 
/**
 * Some of the team's can't be read yet.
 */
waitingForKeys: boolean, 
/**
 * The user's own and those the user has from the team.
 */
mine: Array<Task>, inProgress: Array<Task>, notStarted: Array<Task>, 
/**
 * Newest first.
 */
done: Array<Task>, 
/**
 * Who a task of the team can be given to, for a user who may do that.
 */
assignable: Array<Person>, 
/**
 * What the team works on, for a user who may see it.
 */
activity: Array<Activity> | null, };

export type Task = { id: string, title: string, body: string, status: TaskStatus, percent: number | null, 
/**
 * It is the team's.
 */
shared: boolean, assignee: Person | null, 
/**
 * The last few, newest first.
 */
notes: Array<TaskNote>, mayChange: boolean, mayTake: boolean, mayDelete: boolean, };

export type TaskStatus = "todo" | "in_progress" | "blocked" | "done" | "cancelled";

export type TaskNote = { 
/**
 * In milliseconds since 1970.
 */
at: number, 
/**
 * A person or an agent.
 */
by: string, text: string, };

export type Person = { id: string, name: string, };

export type TaskAct = { "kind": "take" } | { "kind": "assign", to: string | null, } | { "kind": "status", status: TaskStatus, } | { "kind": "note", text: string, } | { "kind": "delete" };

export type Activity = { who: string, 
/**
 * In milliseconds since 1970.
 */
at: number, 
/**
 * It is too long ago to say much about now.
 */
stale: boolean, projects: Array<ActiveProject>, };

export type ActiveProject = { name: string, agents: Array<ActiveAgent>, };

export type ActiveAgent = { program: string, 
/**
 * `working`, `blocked`, `idle`, `done` or `exited`.
 */
status: string, branch: string | null, 
/**
 * The title of the task it is on.
 */
task: string | null, };

export type Workflows = { paused: boolean, 
/**
 * In the order to show them: first what needs somebody.
 */
cards: Array<WorkflowCard>, templates: Array<Starter>, 
/**
 * What a team shares and nobody switched on here yet.
 */
offers: Array<TeamOffer>, 
/**
 * The presets that a step can run on.
 */
agents: Array<string>, 
/**
 * Whether a workflow can file tasks.
 */
tasks: boolean, };

export type WorkflowCard = { id: string, name: string, 
/**
 * The project, and where in it the agents work.
 */
place: string, 
/**
 * Its project is open in this window, which then runs it.
 */
here: boolean, on: boolean, 
/**
 * When it runs, and what comes of that next.
 */
schedule: string, 
/**
 * It is switched on and can't run.
 */
stuck: boolean, state: StepState, steps: Array<WorkflowStep>, running: boolean, 
/**
 * Can be started by hand now.
 */
canRun: boolean, 
/**
 * What goes on with it now.
 */
now: string | null, last: LastRun | null, 
/**
 * Why it didn't run when it was due since.
 */
skipped: string | null, 
/**
 * The last result can be put away.
 */
canDismiss: boolean, 
/**
 * Where an agent of its run is.
 */
pane: string | null, 
/**
 * What its last run changed.
 */
changes: Repo | null, pullRequest: string | null, 
/**
 * How many runs there are to read about.
 */
runs: number, team: TeamCard | null, };

export type StepState = "running" | "waiting" | "failed" | "changesWanted" | "passed" | "idle";

export type WorkflowStep = { label: string, 
/**
 * A command, and not an agent.
 */
command: boolean, 
/**
 * Its agent isn't on this computer.
 */
missing: boolean, state: StepState, };

export type Tone = "success" | "warning" | "danger" | "neutral";

export type LastRun = { outcome: string, tone: Tone, 
/**
 * When it was, and how many files it changed.
 */
facts: Array<string>, 
/**
 * The command that ended it.
 */
failed: string | null, 
/**
 * What the agent said of it, or what there is to do.
 */
said: string | null, };

export type WorkflowRuns = { runs: Array<WorkflowRun>, };

export type WorkflowRun = { id: string, outcome: string, tone: Tone, 
/**
 * When it was, how long it took and what started it.
 */
facts: Array<string>, steps: Array<RunStep>, note: string | null, changes: Repo | null, pullRequest: string | null, };

export type RunStep = { text: string, 
/**
 * What a command printed.
 */
output: string | null, };

export type Starter = { template: WorkflowTemplate, name: string, text: string, };

export type WorkflowFrom = { "kind": "nothing", project: string, } | { "kind": "template", project: string, template: WorkflowTemplate, } | { "kind": "copy", of: string, };

export type NewWorkflow = { workflow: Workflow, };

export type TeamItem = { library: string, item: string, };

export type TeamOffer = { of: TeamItem, name: string, team: string, };

export type TeamCard = { of: TeamItem, team: string, 
/**
 * Why it isn't on.
 */
said: string | null, 
/**
 * That is only because somebody here switched it off.
 */
off: boolean, 
/**
 * It can go on again as it was, with nothing new to read.
 */
unchanged: boolean, 
/**
 * The team still shares it, so there is something to read.
 */
shared: boolean, };

export type TeamWorkflow = { name: string, team: string, content: WorkflowContent, 
/**
 * Tells this content from any other.
 */
version: string, schedule: string, 
/**
 * What is different from what was switched on before.
 */
changes: string | null, 
/**
 * What was picked for it before.
 */
project: string | null, agents: Array<WorkflowPin>, draftPr: boolean, fileTask: boolean, };

export type TeamPicks = { 
/**
 * The [`TeamWorkflow::version`] that was read.
 */
version: string, project: string, 
/**
 * For the steps whose agent isn't on this computer.
 */
agents: Array<WorkflowPin>, draftPr: boolean, fileTask: boolean, };

export type SkillsOf = { host: string | null, project: string | null, };

export type Skills = { 
/**
 * The agents that are there.
 */
agents: Array<SkillAgent>, skills: Array<Skill>, 
/**
 * What to know before changing any.
 */
warning: string | null, recommended: Array<RecommendedSkill>, };

export type SkillAgent = { 
/**
 * Its program, which names it.
 */
id: string, label: string, icon: string, };

export type Skill = { 
/**
 * Its folder's name, which names it.
 */
id: string, name: string, description: string, license: string | null, 
/**
 * Where it came from, unless it was installed by hand.
 */
source: string | null, sourcePage: string | null, updated: string | null, 
/**
 * Who manages it, if muxel may not change it.
 */
managed: string | null, 
/**
 * The agents that see it.
 */
agents: Array<string>, places: Array<string>, };

export type RecommendedSkill = { id: string, category: string, title: string, description: string, page: string, installed: boolean, };

export type FoundSkills = { 
/**
 * Names what was found in [`SkillsAct::Install`].
 */
id: string, source: string, skills: Array<FoundSkill>, };

export type FoundSkill = { 
/**
 * The name of the folder it gets.
 */
id: string, description: string, 
/**
 * What to know before installing it.
 */
notes: Array<string>, };

export type SkillsAct = { "kind": "install", found: string, picks: Array<number>, agents: Array<string>, } | { "kind": "installRecommended", id: string, agents: Array<string>, } | { "kind": "setAgents", id: string, agents: Array<string>, } | { "kind": "update", id: string, } | { "kind": "remove", id: string, };

export type SkillsChanged = { failed: Array<string>, notes: Array<string>, now: Skills, };

export type SkillUpdates = { available: Array<string>, 
/**
 * With what to say about each.
 */
trouble: Array<[string, string]>, };

export type SavedItem = { "kind": "preset", "item": AgentPreset } | { "kind": "runner", "item": Runner } | { "kind": "snippet", "item": Snippet } | { "kind": "loop", "item": Loop } | { "kind": "workflow", "item": Workflow } | { "kind": "host", "item": RemoteHost } | { "kind": "identity", "item": Identity };

export type SavedKind = "preset" | "runner" | "snippet" | "loop" | "workflow" | "host" | "identity";

export type AgentPreset = { id: string, name: string, 
/**
 * Program to run; `None` = the user's default shell.
 */
program: string | null, 
/**
 * Model name, passed via `model_flag` when both are set.
 */
model: string | null, 
/**
 * Flag used to pass the model (e.g. `--model`).
 */
model_flag: string | null, 
/**
 * Reasoning-effort value, passed via `effort_flag` when both are set.
 */
effort: string | null, 
/**
 * Flag used to pass the effort (tool-specific; often unset).
 */
effort_flag: string | null, 
/**
 * Extra arguments appended after model/effort.
 */
args: Array<string>, system_prompt: string | null, injection: InjectionMode, 
/**
 * Environment variables to set for the process.
 */
env: Array<EnvVar>, 
/**
 * Override on-screen markers that mean the agent is actively working (its
 * spinner). Empty → use the built-in defaults for the program, else the
 * output-activity heuristic.
 */
working_markers: Array<string>, 
/**
 * Override on-screen markers that mean the agent is blocked on the user (a
 * permission/approval prompt). Empty → built-in defaults, else none.
 */
blocked_markers: Array<string>, 
/**
 * Fixed delay (ms) after the agent first produces output before runner
 * automation types into it — for agents that keep loading after their first
 * draw (e.g. opencode). 0 = auto: wait until output goes quiet instead.
 */
startup_delay_ms: number, 
/**
 * Forward macOS Cmd+A and Cmd+C to agents that bind Shift+F1 and Ctrl+Insert.
 */
forward_macos_agent_edit_keys: boolean, 
/**
 * CLI flag that starts a conversation with a chosen session ID (e.g. Claude's
 * `--session-id <uuid>`). When set with [`Self::resume_flag`], muxel mints a
 * stable id per pane and passes it on first launch. When `None` but
 * `resume_flag` is set (e.g. Codex), the agent mints its own id and muxel
 * captures it from disk before the next resume. `None` + no `resume_flag`
 * = no resume support.
 */
session_id_flag: string | null, 
/**
 * CLI flag or subcommand that resumes a conversation by session ID (e.g.
 * Claude's `--resume`, Codex's `resume`). Required for resume support.
 */
resume_flag: string | null, 
/**
 * Whether this preset opens a terminal agent or a browser pane.
 */
kind: PresetKind, 
/**
 * Homepage for a `Browser`-kind preset (ignored for terminals).
 */
url: string, };

export type PresetKind = "Terminal" | "Browser";

export type InjectionMode = { "mode": "none" } | { "mode": "cli_flag", flag: string, } | { "mode": "type_in" } | { "mode": "session_hook" };

export type EnvVar = { key: string, value: string, };

export type Runner = { id: string, name: string, 
/**
 * Agent preset to launch; `None` = the current/default preset.
 */
preset_id: string | null, 
/**
 * Shift+Tab presses to send after the agent starts (to reach auto mode).
 */
auto_mode_presses: number, 
/**
 * Base task prompt. `{{input}}` is replaced with the user's run-time text.
 */
prompt: string, 
/**
 * Where the new agent opens relative to the focused pane.
 */
placement: RunnerPlacement, 
/**
 * When true, the run dialog requires non-empty input before launching.
 */
require_input: boolean, };

export type RunnerPlacement = "tab" | "left_pane" | "right_pane";

export type Snippet = { id: string, name: string, 
/**
 * The text typed into the pane.
 */
text: string, 
/**
 * Press Enter after typing (run it) vs. leave it unsubmitted in the input.
 */
submit: boolean, };

export type Loop = { id: string, name: string, 
/**
 * Agent preset to launch. A loop names its own: it runs unattended, so
 * "whatever the toolbar has selected when it fires" could be a shell that runs
 * the prompt as commands. `None` is only a loop saved before that, which
 * [`saved_agent`] reports as [`SavedAgent::Current`] and never fires.
 */
preset_id: string | null, 
/**
 * Project to spawn the agent into.
 */
project_id: string, 
/**
 * Shift+Tab presses to send after the agent starts (to reach auto mode).
 */
auto_mode_presses: number, 
/**
 * The prompt to type each run.
 */
prompt: string, schedule: LoopSchedule, post_run: PostRunAction, enabled: boolean, 
/**
 * Unix seconds of the last fire (persisted so schedules survive restarts).
 */
last_run: number | null, };

export type LoopSchedule = { "kind": "every_minutes", minutes: number, } | { "kind": "every_hours", hours: number, } | { "kind": "daily_at", hour: number, minute: number, };

export type PostRunAction = "leave" | "exit";

export type RemoteHost = { id: string, 
/**
 * Display label.
 */
name: string, 
/**
 * Host name / IP, or a `~/.ssh/config` alias (ssh resolves it).
 */
hostname: string, 
/**
 * SSH port (`None` = ssh default).
 */
port: number | null, 
/**
 * Login user (empty = ssh/config default).
 */
user: string, auth: SshAuth, 
/**
 * Identity file for [`SshAuth::Key`].
 */
identity_file: string | null, 
/**
 * When set, this host's credential fields (`user`, `auth`, `identity_file`)
 * come from the shared [`Identity`] with this id instead of the inline fields.
 */
identity_id: string | null, 
/**
 * ProxyJump host (`-J`), if any.
 */
jump_host: string | null, 
/**
 * Forward the ssh-agent (`-A`).
 */
forward_agent: boolean, 
/**
 * `StrictHostKeyChecking` value ("" = `accept-new`).
 */
strict_host_key: string, 
/**
 * `ServerAliveInterval` seconds, if set.
 */
keepalive_secs: number | null, 
/**
 * Enable SSH compression (`-o Compression=yes`) — worth it on slow / high-
 * latency links, a waste of CPU on a fast LAN.
 */
compression: boolean, 
/**
 * Extra raw `-o KEY=VALUE` ssh options.
 */
extra_options: Array<string>, 
/**
 * Default new remote panes here to a persistent tmux session. Ignored for
 * [`RemoteOs::Windows`] hosts, which have no tmux — see [`Self::use_tmux`].
 */
default_use_tmux: boolean, 
/**
 * Which OS is on the far side. Decides the entire remote command vocabulary.
 */
os: RemoteOs, 
/**
 * Shell an interactive pane runs on a Windows host. Unused when `os` is Unix
 * (that side asks the host for `$SHELL`), and never used for muxel's own
 * commands, which always go through `powershell.exe`.
 */
windows_shell: WindowsShell, };

export type RemoteOs = "Unix" | "Windows";

export type WindowsShell = "PowerShell" | "Pwsh" | "Cmd";

export type SshAuth = "Agent" | "Key" | "Password";

export type Identity = { id: string, 
/**
 * Display label.
 */
name: string, 
/**
 * Login user (empty = ssh/config default).
 */
user: string, auth: SshAuth, 
/**
 * Identity file for [`SshAuth::Key`].
 */
identity_file: string | null, };

export type Workflow = { 
/**
 * Identity that chain links and run records point at.
 */
id: string, 
/**
 * What the workflow is called.
 */
name: string, 
/**
 * The project to work on. Nil until one is chosen.
 */
project_id: string, 
/**
 * The project's portable key (its git remote, or its name) when
 * `project_id` doesn't resolve on this computer, kept so sync never drops it.
 */
project_key?: string | null, 
/**
 * The project's name when it was chosen, for display when it can't be found.
 */
project_name: string, 
/**
 * What to ask the author.
 */
prompt: string, 
/**
 * The agent that makes the changes.
 */
author: StepAgent, 
/**
 * The review steps, run in order.
 */
reviews: Array<ReviewStep>, 
/**
 * The command steps. Each says what it runs before; see [`Workflow::pipeline`]
 * for the order they run in.
 */
commands?: Array<CommandStep>, 
/**
 * How many times one run may send the author back to fix what a review found.
 */
max_fix_rounds: number, 
/**
 * Where each run works.
 */
isolation: Isolation, 
/**
 * When the workflow fires on its own.
 */
schedule: WorkflowSchedule, 
/**
 * Only run when the project has changed since the last run.
 */
only_when_changed: boolean, 
/**
 * The most runs in a day. 0 = no limit.
 */
max_runs_per_day: number, 
/**
 * Minutes a step may take before the run stops waiting for it.
 */
step_timeout_minutes: number, 
/**
 * What to do when every review passes.
 */
on_pass: OnPass, 
/**
 * File a task when a run ends with changes still requested.
 */
task_on_changes: boolean, 
/**
 * Start this workflow when another one's run ends.
 */
after?: ChainTrigger | null, 
/**
 * Leave the run's panes open once it ends.
 */
keep_panes: boolean, 
/**
 * Whether the schedule is on. Per computer: never synced.
 */
enabled: boolean, };

export type StepAgent = { 
/**
 * The agent preset to launch. `None` is a step with no agent chosen yet.
 */
preset_id: string | null, 
/**
 * The preset's name when `preset_id` doesn't resolve on this computer, kept so
 * sync never drops it.
 */
preset_name?: string | null, 
/**
 * Model to launch with instead of the preset's own.
 */
model?: string | null, 
/**
 * Reasoning effort to launch with instead of the preset's own.
 */
effort?: string | null, 
/**
 * Shift+Tab presses to send after the agent starts (to reach auto mode).
 */
auto_mode_presses: number, };

export type ReviewStep = { 
/**
 * Identity that survives edits and reordering.
 */
id: string, 
/**
 * What the step is called.
 */
name: string, 
/**
 * The agent that reviews.
 */
agent: StepAgent, 
/**
 * What to ask the reviewer.
 */
prompt: string, };

export type CommandStep = { 
/**
 * Identity that survives edits and reordering, and that a sync or a team
 * copy compares by.
 */
id: string, 
/**
 * What the step is called. May be empty: see [`CommandStep::display_name`].
 */
name: string, 
/**
 * What to run.
 */
command: string, 
/**
 * What it runs before.
 */
before: CommandSlot, 
/**
 * Minutes it may run before it is stopped.
 */
timeout_minutes: number, 
/**
 * End the run, as failed, when the command fails. Otherwise the run carries
 * on, and the next item is told how the command ended.
 */
stop_on_failure: boolean, };

export type CommandSlot = { "kind": "author" } | { "kind": "review", id: string, } | { "kind": "end" };

export type WorkflowSchedule = { 
/**
 * What starts a run.
 */
trigger: Trigger, 
/**
 * The weekdays a run may start on.
 */
days: DayMask, };

export type Trigger = { "kind": "manual" } | { "kind": "every_minutes", minutes: number, } | { "kind": "every_hours", hours: number, } | { "kind": "at", times: Array<TimeOfDay>, };

export type TimeOfDay = { 
/**
 * Hour, 0 to 23.
 */
hour: number, 
/**
 * Minute, 0 to 59.
 */
minute: number, };

export type DayMask = number;

export type ChainTrigger = { 
/**
 * The workflow to follow.
 */
workflow_id: string, 
/**
 * Which outcome of that workflow starts this one.
 */
when: ChainWhen, };

export type ChainWhen = "finished" | "passed";

export type Isolation = "worktree" | "in_place";

export type OnPass = "nothing" | "draft_pr";

export type WorkflowTemplate = "nightly_test_fixer" | "dependency_update" | "docs_drift_check" | "security_sweep";

export type WorkflowContent = { prompt: string, author: WorkflowStepContent, reviews: Array<WorkflowReviewContent>, 
/**
 * The command steps, as sanitized when read: the text shown to the member
 * and run on their computer are this same text. Left out of the saved copy
 * when there are none.
 */
commands?: Array<CommandStep>, max_fix_rounds: number, schedule: WorkflowSchedule, only_when_changed: boolean, max_runs_per_day: number, 
/**
 * Defaults to the wire format's default, not 0, which a run would read as
 * "give up at once".
 */
step_timeout_minutes: number, keep_panes: boolean, };

export type WorkflowStepContent = { 
/**
 * Sanitized literal preset name. Never empty in content read from a team
 * item; the local preset it resolves to is chosen on this computer.
 */
preset: string, 
/**
 * Model to launch with instead of the preset's own; passed
 * [`launch_value_ok`].
 */
model?: string | null, 
/**
 * Reasoning effort to launch with instead of the preset's own; passed
 * [`launch_value_ok`].
 */
effort?: string | null, auto_mode_presses: number, };

export type WorkflowReviewContent = { 
/**
 * Identity of the step: what a [`WorkflowPin`] points at, and what survives
 * a rename or a reorder.
 */
id: string, name: string, agent: WorkflowStepContent, prompt: string, };

export type WorkflowPin = { 
/**
 * The review step it is for; `None` is the author step.
 */
review?: string | null, preset_id: string, };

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

export type WantedPage = { 
/**
 * Of a server on the computer muxel runs on.
 */
url: string, };

export type RelayedPage = { port: number, 
/**
 * The path, and whatever comes after it.
 */
rest: string, 
/**
 * Something listens there now.
 */
answers: boolean, };

export type Note = { title: string, text: string, 
/**
 * The pane it is about, to go to.
 */
pane: string | null, };

export type Sound = "done" | "blocked" | "reminder" | "task";

export type SpokenReply = { pieces: Array<string>, 
/**
 * muxel has a voice for it: each piece goes to `POST /w/…/speech` for a WAV.
 * Without one, and where that fails, the browser's own voice reads it.
 */
byMuxel: boolean, 
/**
 * How fast the browser's own voice reads. 1 is its usual pace.
 */
rate: number, };

export type Links = { links: Array<Link>, };

export type Link = { 
/**
 * Its first column.
 */
start: number, 
/**
 * The column after its last.
 */
end: number, to: LinkTo, };

export type LinkTo = { "kind": "page", url: string, } | { "kind": "file", path: string, line: number | null, };

export type Update = { 
/**
 * The version that runs.
 */
version: string, step: UpdateStep, };

export type UpdateStep = { "is": "off" } | { "is": "idle" } | { "is": "checking" } | { "is": "upToDate" } | { "is": "available", version: string, 
/**
 * Markdown, and perhaps none.
 */
notes: string, 
/**
 * What to run instead, where muxel can't replace itself.
 */
byHand: string | null, } | { "is": "downloading" } | { "is": "ready", error: string | null, } | { "is": "restarting", 
/**
 * What it waits for.
 */
text: string, } | { "is": "failed", why: string, };

export type WorkspaceEntry = { id: string, name: string, 
/**
 * A muxel window has it open, so a browser can too.
 */
open: boolean, 
/**
 * The one used last.
 */
current: boolean, };

export type WorkspaceName = { name: string, };
