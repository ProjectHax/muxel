//! What a browser and muxel say to each other over the live connection.
//!
//! Text frames are the JSON of [`FromPage`] and [`ToPage`]. Binary frames, only
//! ever to the browser, are terminal output: see [`Frame`]. The page has the same
//! types in `ui/src/proto.ts`, which a test here writes and compares.

mod chat;
mod content;
mod import;
mod logs;
mod skills;
mod tasks;
mod voice;
mod workflows;

pub use chat::*;
pub use content::*;
pub use import::*;
pub use logs::*;
pub use skills::*;
pub use tasks::*;
pub use voice::*;
pub use workflows::*;

use muxel_core::SavedKind;
use muxel_core::accomplishments::Accomplishment;
use muxel_core::chat::{ChatPicks, Harness};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Said by the page.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum FromPage {
    /// Send what the terminal in `pane` prints as `feed`, a number of the page's
    /// own choosing, starting with what is on its screen.
    Watch {
        feed: u32,
        pane: Uuid,
    },
    Unwatch {
        feed: u32,
    },
    /// The page has drawn this many more bytes of `feed`. Without it muxel stops
    /// sending, so that a slow device isn't buried.
    Drew {
        feed: u32,
        bytes: u32,
    },
    /// Do something, and say how it went as [`ToPage::Done`] with this `id`.
    Do {
        id: u32,
        command: Command,
    },
}

/// Something to do in the app. Everything names what it is about: a browser's
/// own selection isn't the desktop's.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "name",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Command {
    /// Type characters into a terminal.
    Type {
        pane: Uuid,
        text: String,
    },
    /// Press one key that isn't just a character.
    Press {
        pane: Uuid,
        key: Key,
    },
    Paste {
        pane: Uuid,
        text: String,
    },
    /// Pass on a mouse report, for a program that asked for them.
    Mouse {
        pane: Uuid,
        report: String,
    },
    /// Take one of the choices of an agent's question, if it still asks that.
    Choose {
        pane: Uuid,
        /// The [`Asked::text`] that it was shown with.
        question: String,
        choice: usize,
        label: String,
    },
    /// Make the terminal this large, until someone uses it elsewhere.
    TakeSize {
        pane: Uuid,
        cols: u16,
        rows: u16,
    },
    /// Start the panes of a project that aren't running, as showing it on the
    /// desktop does.
    OpenProject {
        project: Uuid,
    },
    /// Open a pane, and answer with its id. Without a `preset` it is another of
    /// what runs in `beside`. In `worktree`, if there is one, or else as the
    /// desktop decides.
    NewPane {
        project: Uuid,
        beside: Option<Uuid>,
        place: Place,
        preset: Option<Uuid>,
        worktree: Option<Uuid>,
    },
    /// Another pane like this one, in its worktree.
    Duplicate {
        pane: Uuid,
    },
    /// Close panes as the desktop does: with its questions, and time to undo.
    Close {
        panes: Vec<Uuid>,
    },
    /// Bring back what is closing.
    UndoClose {
        close: Uuid,
    },
    /// Close it now, without waiting any longer.
    FinishClose {
        close: Uuid,
    },
    Restart {
        pane: Uuid,
    },
    ClearScrollback {
        pane: Uuid,
    },
    TogglePin {
        pane: Uuid,
    },
    /// Someone looked at it: it isn't news any more that it finished.
    Seen {
        pane: Uuid,
    },
    /// This is what somebody looks at in this browser from now on, or nothing. It isn't
    /// alerted about that.
    LookAt {
        pane: Option<Uuid>,
    },
    CheckForUpdates,
    DownloadUpdate,
    /// Into the update that was downloaded.
    RestartMuxel,
    /// An empty name gives a pane its own title back.
    Rename {
        what: Named,
        to: String,
    },
    /// Put one tab somewhere else in its project.
    MoveTab {
        pane: Uuid,
        beside: Uuid,
        to: Spot,
    },
    /// Move the whole group of tabs that `pane` is in, or swap the two groups.
    MoveGroup {
        pane: Uuid,
        beside: Uuid,
        to: Spot,
    },
    /// Give the split around these panes, one from each part, new proportions.
    Resize {
        project: Uuid,
        split: String,
        sizes: Vec<f32>,
    },
    RunRunner {
        runner: Uuid,
        project: Uuid,
        beside: Option<Uuid>,
        details: String,
        worktree: Option<Uuid>,
    },
    RunSharedRunner {
        shared: Shared,
        project: Uuid,
        beside: Option<Uuid>,
        details: String,
    },
    SendSharedSnippet {
        shared: Shared,
        pane: Uuid,
    },
    RunSharedLoop {
        shared: Shared,
    },
    SendSnippet {
        snippet: Uuid,
        pane: Uuid,
    },
    RunLoop {
        id: Uuid,
    },
    RunWorkflow {
        id: Uuid,
    },
    StopWorkflow {
        id: Uuid,
    },
    PauseWorkflows {
        paused: bool,
    },
    SwitchWorkflow {
        id: Uuid,
        on: bool,
    },
    /// Its last result was seen.
    DismissWorkflow {
        id: Uuid,
    },
    SwitchOnTeamWorkflow {
        of: TeamItem,
        /// Nothing for one that is as it was when it was switched off.
        picks: Option<TeamPicks>,
    },
    SwitchOffTeamWorkflow {
        of: TeamItem,
    },
    /// Take it off the list, with its runs.
    RemoveTeamWorkflow {
        of: TeamItem,
    },
    AddTask {
        /// What it is about.
        project: Option<Uuid>,
        title: String,
        to_team: bool,
    },
    Task {
        task: Uuid,
        act: TaskAct,
    },
    /// Open the toolbar's agent on it, and answer with its pane. That is in the task's
    /// own project if it is open here, and else in `project`.
    StartTask {
        task: Uuid,
        project: Option<Uuid>,
        beside: Option<Uuid>,
    },
    /// Type a line into several terminals and press Enter in each.
    Broadcast {
        panes: Vec<Uuid>,
        text: String,
    },
    /// Whether new agents get a git worktree, as the desktop's toolbar has it.
    UseWorktree {
        on: bool,
    },
    /// The same for tmux.
    UseTmux {
        on: bool,
    },
    /// Whether an agent is kept going when it stops with work left.
    AutoContinue {
        pane: Uuid,
        on: bool,
    },
    /// What is typed to it for that. Without any it is the one from the desktop's Settings.
    AutoMessage {
        pane: Uuid,
        text: String,
    },
    /// Keep a list of the agents that a project has open, to start them all again.
    SaveStartup {
        project: Uuid,
    },
    LaunchStartup {
        project: Uuid,
    },
    /// Try to reach a project's SSH host again.
    Reconnect {
        project: Uuid,
    },
    DismissNotification {
        id: Uuid,
    },
    ClearNotifications,
    /// Open a file in an editor pane, and answer with that. `path` is from the
    /// folder of `at`, or an absolute one.
    OpenFile {
        at: Repo,
        path: String,
        beside: Option<Uuid>,
    },
    /// Open the diff of a folder in a pane, and answer with that.
    OpenDiff {
        at: Repo,
        beside: Option<Uuid>,
    },
    /// A shell in `folder`, which is one below the project's.
    OpenShell {
        project: Uuid,
        folder: String,
        beside: Option<Uuid>,
    },
    /// Make an empty file, or a folder, and open a file. `path` is from `folder`, which
    /// is itself one below the project's.
    NewItem {
        project: Uuid,
        folder: String,
        path: String,
        is_folder: bool,
    },
    RenameFile {
        project: Uuid,
        path: String,
        to: String,
    },
    /// Have git track a file, or what is in a folder.
    AddToGit {
        project: Uuid,
        path: String,
    },
    /// These three take a path as [`Changes`] has it.
    Stage {
        at: Repo,
        path: String,
    },
    Unstage {
        at: Repo,
        path: String,
    },
    DiscardFile {
        at: Repo,
        path: String,
        /// Where the list with it was read. A project's file isn't touched without.
        listed_in: Option<RepoPlace>,
    },
    /// What git does to a project as a whole.
    Git {
        project: Uuid,
        act: GitAct,
    },
    ForWorktree {
        worktree: Uuid,
        act: WorktreeAct,
    },
    /// Save something that Settings lists.
    SaveItem {
        edited: Box<Edited>,
    },
    DeleteItem {
        item: ItemId,
    },
    /// Give the team a copy as it is saved now, or take it back.
    ShareItem {
        item: ItemId,
        share: bool,
    },
    /// What new projects start with.
    DefaultPreset {
        preset: Uuid,
    },
    SetProject {
        project: Uuid,
        option: ProjectOption,
    },
    /// Take in an [`Outsider`], and answer with the pane that has it.
    Import {
        project: Uuid,
        outsider: Uuid,
    },
    StopChat {
        chat: Uuid,
    },
    /// Have its last reply written again.
    RetryChat {
        chat: Uuid,
        picks: ChatPicks,
    },
    RenameChat {
        chat: Uuid,
        to: String,
    },
    DeleteChat {
        chat: Uuid,
    },
    /// Don't send a file that was uploaded for a chat.
    DropChatFile {
        file: Uuid,
    },
    /// Ask a CLI for its models again.
    ListChatModels {
        harness: Harness,
    },
    /// Log something finished, typed as `fix: what it was` or without a kind.
    AddAccomplishment {
        project: Uuid,
        text: String,
    },
    DeleteAccomplishment {
        project: Uuid,
        entry: Accomplishment,
    },
    AddReminder {
        project: Uuid,
        /// Such as `15m`, `14:30` or `tomorrow 9am`.
        when: String,
        message: String,
        /// How far the browser's clock is from UTC now, in seconds.
        offset: i32,
    },
    /// Do something about a reminder, whether or not it is due yet.
    Reminder {
        project: Uuid,
        id: String,
        act: ReminderAct,
    },
    DismissReminders,
    /// Stop the sound on the computer muxel runs on.
    SilenceReminders,
    /// Work in a folder of this computer, or of an SSH host.
    NewProject {
        host: Option<Uuid>,
        folder: String,
        /// An empty one is the folder's.
        label: String,
    },
    /// Up or down in the list.
    MoveProject {
        project: Uuid,
        up: bool,
    },
    /// Take a project out of muxel. Its folder stays.
    DeleteProject {
        project: Uuid,
    },
    AddLibrary {
        url: String,
        /// An empty one is the repository's own choice.
        branch: String,
        /// An empty one comes from the address.
        label: String,
    },
    Library {
        library: Uuid,
        act: LibraryAct,
    },
    /// Copy something from a shared library to edit it, a loop to run in `project`.
    CopyShared {
        kind: SavedKind,
        shared: Shared,
        project: Option<Uuid>,
    },
    /// Switch on a shared loop that somebody has read: see [`SharedLoop`].
    SwitchOnLoop {
        shared: Shared,
        version: String,
        project: Uuid,
        /// For one that names no agent.
        agent: Option<Uuid>,
    },
    SwitchOffLoop {
        shared: Shared,
    },
    /// Answer the [`ToPage::Question`] with this `id`.
    Answer {
        id: Uuid,
        choice: Choice,
        /// Close without asking from now on.
        stop_asking: bool,
        /// The password, if it [asks for one](Question::password).
        typed: Option<String>,
    },
}

/// A folder that git works in: a project's own, or one of its worktrees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Repo {
    Project(Uuid),
    Worktree(Uuid),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum GitAct {
    /// Without `paths`, everything that changed.
    Commit {
        message: String,
        paths: Option<Vec<String>>,
    },
    Push,
    Pull,
    Fetch,
    Stash,
    PopStash,
    DropStash,
    SwitchBranch {
        branch: String,
    },
    NewBranch {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum WorktreeAct {
    Push,
    MergeInto {
        branch: String,
    },
    /// Take it back to its base. Its panes stay.
    DiscardChanges,
    /// Delete it with its branch, and close its panes.
    Discard,
    /// Delete it with its branch, if no pane is in it.
    Delete,
}

/// Where a folder is in its repository. Something that can't be undone is only done
/// while that is still so.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RepoPlace {
    /// The repository's root.
    pub top: String,
    /// The folder's path from there, ending in `/` unless it is empty.
    pub prefix: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Place {
    Tab,
    Right,
    Below,
}

/// Something in a shared library, which has a name there and no id.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Shared {
    pub library: Uuid,
    pub item: String,
}

/// Where something dragged goes, next to a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Spot {
    /// Among its tabs, before the one with this number.
    Tab {
        before: usize,
    },
    /// With it: as its last tab, or, for a whole group, in its place.
    Middle,
    Left,
    Right,
    Above,
    Below,
}

/// What a new name is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Named {
    Pane(Uuid),
    Project(Uuid),
    Worktree(Uuid),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Choice {
    Confirm,
    /// The button between the two, such as "Don't Save".
    Alternative,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Key {
    /// As GPUI names it: `enter`, `up`, `f5`, `c`.
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    /// Command on a Mac, the Windows key elsewhere.
    #[serde(default)]
    pub platform: bool,
}

/// Said to the page.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum ToPage {
    /// Said first. The page is this `browser` until the connection ends.
    Hello {
        browser: Uuid,
    },
    State(State),
    /// How a [`FromPage::Do`] went.
    Done {
        id: u32,
        error: Option<String>,
        /// The pane that came of it, to go to.
        pane: Option<Uuid>,
    },
    /// Something this browser asked for needs an answer first. `None` takes the
    /// question back.
    Question {
        question: Option<Question>,
    },
    /// The terminal behind `feed` is gone, or never was.
    Ended {
        feed: u32,
    },
    /// Something to notify the user of, if they want that here.
    Notify {
        note: Note,
    },
    /// The same for sounds.
    Chime {
        sound: Sound,
    },
    /// The agent in `pane` has finished, and what it said can be read aloud.
    Replied {
        pane: Uuid,
    },
}

/// What the desktop would ask in a dialog.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Question {
    pub id: Uuid,
    pub title: String,
    pub message: String,
    /// Labels with values, such as the fingerprints of two keys.
    pub details: Vec<(String, String)>,
    /// What would be lost with unsaved text in it.
    pub unsaved: Vec<String>,
    pub confirm: String,
    /// Confirming it loses something.
    pub destroys: bool,
    pub alternative: Option<String>,
    pub offers_stop_asking: bool,
    /// It takes a password to confirm it.
    pub password: bool,
}

/// One part of what the app shows. Each is sent whole when it changes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "topic", content = "value", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum State {
    Workspace(Workspace),
    Theme(Theme),
    Projects(Vec<Project>),
    /// By pane. Apart from the projects because it changes all the time.
    Statuses(BTreeMap<Uuid, PaneStatus>),
    /// What can be started.
    Launcher(Launcher),
    /// Newest first.
    Notifications(Vec<Notification>),
    /// Panes on their way out that can still come back, newest first.
    Closing(Vec<Closing>),
    Repos(Repos),
    Alarm(Alarm),
    Update(Update),
}

impl State {
    pub(crate) fn topic(&self) -> &'static str {
        match self {
            Self::Workspace(_) => "workspace",
            Self::Theme(_) => "theme",
            Self::Projects(_) => "projects",
            Self::Statuses(_) => "statuses",
            Self::Launcher(_) => "launcher",
            Self::Notifications(_) => "notifications",
            Self::Closing(_) => "closing",
            Self::Repos(_) => "repos",
            Self::Alarm(_) => "alarm",
            Self::Update(_) => "update",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Workspace {
    pub id: Uuid,
    pub name: String,
    /// The computer muxel runs on.
    pub host: String,
    pub version: String,
}

/// What muxel knows of git without being asked.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Repos {
    /// By project, those that are in a repository.
    pub branches: BTreeMap<Uuid, Branches>,
    /// By worktree, how many files changed there.
    pub changed: BTreeMap<Uuid, usize>,
    /// GitHub's command line tool is there, so pull requests can be made.
    pub pull_requests: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Branches {
    /// The one checked out, if any is.
    pub current: Option<String>,
    pub all: Vec<String>,
}

/// Everything that can be started, in the desktop's order.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Launcher {
    pub presets: Vec<Launchable>,
    /// The one selected in the desktop's toolbar.
    pub preset: Option<Uuid>,
    /// Where new agents open.
    pub place: Place,
    pub use_worktree: bool,
    /// Nothing where there is no tmux.
    pub use_tmux: Option<bool>,
    pub runners: Vec<Launchable>,
    pub snippets: Vec<Launchable>,
    pub loops: Vec<Scheduled>,
    pub workflows: Vec<Scheduled>,
    pub workflows_paused: bool,
    /// How many workflows need somebody.
    pub workflows_waiting: usize,
    /// How many tasks the user has to do, if there are tasks at all.
    pub tasks: Option<usize>,
    pub libraries: Vec<Library>,
    /// The desktop's shortcuts by action, as GPUI writes them: `ctrl-shift-p`.
    pub shortcuts: BTreeMap<String, String>,
}

/// A shared library, with what is in it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Library {
    pub id: Uuid,
    pub name: String,
    pub runners: Vec<LibraryItem>,
    pub snippets: Vec<LibraryItem>,
    pub loops: Vec<LibraryItem>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LibraryItem {
    pub name: String,
    /// A loop can be switched off.
    pub on: bool,
    /// Why it can't be used now.
    pub unavailable: Option<String>,
    /// A runner that requires non-empty details before launching.
    #[serde(default)]
    pub require_input: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Launchable {
    pub id: Uuid,
    pub name: String,
    pub icon: Option<String>,
    /// It is a web page and not a program.
    pub url: Option<String>,
    /// A runner that requires non-empty details before launching.
    #[serde(default)]
    pub require_input: bool,
}

/// A loop or a workflow.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Scheduled {
    pub id: Uuid,
    pub name: String,
    pub project: Uuid,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Notification {
    pub id: Uuid,
    /// The pane it is about.
    pub pane: Option<Uuid>,
    pub kind: NotificationKind,
    pub title: String,
    pub text: String,
    /// The browser that this came of something done in.
    pub browser: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum NotificationKind {
    Blocked,
    Done,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Closing {
    pub id: Uuid,
    pub text: String,
    /// Seconds left to undo it, while they run.
    pub seconds: Option<u32>,
    /// It waits for someone to say whether to close or keep.
    pub needs_decision: bool,
}

/// The app's resolved colours and fonts, as CSS values.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Theme {
    pub dark: bool,
    /// By name: `background`, `sidebar`, `border` and so on.
    pub colors: BTreeMap<String, String>,
    pub terminal: TerminalColors,
    pub mono_font: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TerminalColors {
    pub background: String,
    pub foreground: String,
    pub cursor: String,
    pub selection: String,
    /// The sixteen ANSI colours in order.
    pub ansi: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub path: String,
    /// The SSH host's label, for a project on another computer.
    pub remote: Option<String>,
    /// The colour of its name, when the user picked one.
    pub color: Option<String>,
    pub layout: Option<Layout>,
    pub panes: Vec<Pane>,
    /// Those that no pane is in, kept for later.
    pub kept: Vec<Worktree>,
    /// How many agents are on its list of those to start together.
    pub startup: usize,
    /// Why its SSH host can't be reached, if that is why it has nothing to show.
    pub unreachable: Option<String>,
}

/// How a project's panes are arranged.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Layout {
    /// Panes behind each other. `active` is the desktop's choice, a browser's
    /// starting point.
    Tabs {
        id: Uuid,
        panes: Vec<Uuid>,
        active: usize,
    },
    /// Beside each other, or below each other when `stacked`.
    Split {
        /// Names it in [`Command::Resize`].
        key: String,
        stacked: bool,
        sizes: Vec<f32>,
        parts: Vec<Layout>,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Pane {
    pub id: Uuid,
    pub title: String,
    /// What to fetch as `icons/…`.
    pub icon: String,
    pub kind: PaneKind,
    pub worktree: Option<Worktree>,
    pub pinned: bool,
    /// Its terminal. Another one each time the program is started again, and none
    /// when none runs.
    pub run: Option<Uuid>,
    /// The page in it.
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Worktree {
    pub id: Uuid,
    pub name: String,
    pub color: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum PaneKind {
    Terminal,
    Editor,
    Diff,
    Browser,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PaneStatus {
    /// Which colour it is shown in.
    pub status: Status,
    /// Done, and somebody has looked since: shown faintly.
    pub seen: bool,
    /// The words for it, as the desktop has them.
    pub label: String,
    pub cols: u16,
    pub rows: u16,
    /// The browser whose size it has, if it isn't the desktop's.
    pub sized_by: Option<Uuid>,
    pub auto: Auto,
    pub asked: Option<Asked>,
}

/// What an agent asks and waits for, if it has choices.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Asked {
    pub text: String,
    pub choices: Vec<Offered>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Offered {
    pub label: String,
    /// What the agent says about it.
    pub more: String,
    /// Where several can be taken: whether this one is.
    pub ticked: Option<bool>,
    /// The agent then waits for something to be typed.
    pub wants_words: bool,
}

/// How an agent is kept going when it stops with work left.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Auto {
    pub on: bool,
    /// What is typed to it.
    pub message: String,
    /// The message is this pane's own.
    pub own: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Status {
    Working,
    Idle,
    Blocked,
    Done,
}

/// What a page wants to know, or to have done with more to say about it than how it
/// went: the body of `POST /w/…/ask`. It is answered with the [`Told`] of the same
/// name, or with a [`Refusal`].
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "about",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Ask {
    /// The files git lists as changed.
    Changes {
        at: Repo,
    },
    /// Those of each worktree of a project.
    Worktrees {
        project: Uuid,
    },
    Diff {
        of: DiffOf,
    },
    /// Every file of a project that git doesn't ignore.
    Files {
        project: Uuid,
    },
    /// Lines with `text` in a project's files.
    Find {
        project: Uuid,
        text: String,
    },
    /// The file in an editor pane.
    Open {
        pane: Uuid,
    },
    /// What an agent said last, to read it aloud.
    Reply {
        pane: Uuid,
    },
    /// Files, pages and issues that a row of a terminal names. Rows are counted from the
    /// top of the screen, so those above it are negative. `text` is what the page has
    /// there: if muxel has something else by now, there are none.
    Links {
        pane: Uuid,
        line: i32,
        text: String,
    },
    /// Write the file of an editor pane.
    Save {
        pane: Uuid,
        text: String,
        /// The [`Opened::version`] that `text` was made from. Anything else that is
        /// there by now stays.
        version: Option<String>,
        /// A name for the file, for a pane that has none: a path in the project.
        name: Option<String>,
    },
    /// Markdown as the HTML that copying it as rich text gives.
    Html {
        markdown: String,
    },
    /// What can be edited of the things that Settings lists.
    Content,
    Password {
        of: ItemId,
    },
    /// Sign in to an SSH host, with the password it has unless there is another.
    TestHost {
        host: Uuid,
        password: Option<String>,
    },
    Memory {
        project: Uuid,
    },
    EditMemory {
        project: Uuid,
        edit: MemoryEdit,
    },
    Accomplishments,
    Reminders,
    Tasks,
    Workflows,
    WorkflowRuns {
        workflow: Uuid,
    },
    /// One to edit, which isn't saved until the page does that.
    NewWorkflow {
        from: WorkflowFrom,
    },
    TeamWorkflow {
        of: TeamItem,
    },
    Chats {
        /// The CLI that is chosen: its models are wanted.
        using: Option<Harness>,
    },
    Chat {
        chat: Uuid,
        /// How many of its messages are known already.
        from: usize,
    },
    FindChats {
        text: String,
    },
    SendChat {
        /// A new one if there is none.
        chat: Option<Uuid>,
        picks: Box<ChatPicks>,
        text: String,
        /// Uploaded before.
        files: Vec<Uuid>,
    },
    /// Whether `folder` is there on a host.
    VerifyFolder {
        host: Uuid,
        folder: String,
    },
    /// Folders that muxel has worked in on a host.
    FindProjects {
        host: Uuid,
    },
    /// Agents outside muxel that a project can take in.
    Importable {
        project: Uuid,
    },
    /// What is in a folder of the computer muxel runs on, or in the user's own.
    Folders {
        path: Option<String>,
    },
    MakeFolder {
        path: String,
    },
    SharedLoop {
        shared: Shared,
    },
    Skills {
        of: SkillsOf,
    },
    /// Fetch a repository, to see which skills are in it.
    FindSkills {
        source: String,
    },
    SkillUpdates {
        of: SkillsOf,
    },
    ChangeSkills {
        of: SkillsOf,
        act: SkillsAct,
    },
    /// Run git with what the user typed after `git`.
    GitCommand {
        project: Uuid,
        line: String,
    },
    /// The address of a worktree's pull request, or of the page that makes one,
    /// for which its branch is pushed.
    PullRequest {
        worktree: Uuid,
        new: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum DiffOf {
    /// A changed file, as [`Changes`] lists it.
    File { at: Repo, path: String },
    /// What a worktree's commits did to a file since it left `base`.
    Commits {
        worktree: Uuid,
        base: String,
        path: String,
        was: Option<String>,
    },
    /// What a diff pane shows.
    Pane { pane: Uuid },
}

/// The answer to an [`Ask`].
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "about", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Told {
    Changes(Changes),
    Worktrees(Worktrees),
    Diff(Diff),
    Files(Files),
    Find(Found),
    Open(Opened),
    Reply(SpokenReply),
    Links(Links),
    Save(Saved),
    Html(Html),
    Content(Box<Content>),
    Password(Password),
    TestHost,
    VerifyFolder,
    Memory(Memory),
    EditMemory(Memory),
    Accomplishments(Accomplishments),
    Reminders(Reminders),
    Tasks(Tasks),
    Workflows(Workflows),
    WorkflowRuns(WorkflowRuns),
    NewWorkflow(Box<NewWorkflow>),
    TeamWorkflow(Box<TeamWorkflow>),
    Chats(Chats),
    Chat(ChatNow),
    FindChats(FoundChats),
    SendChat(SentChat),
    FindProjects(FoundProjects),
    Importable(Importable),
    Folders(Folders),
    MakeFolder(Folders),
    SharedLoop(SharedLoop),
    Skills(Skills),
    FindSkills(FoundSkills),
    SkillUpdates(SkillUpdates),
    ChangeSkills(SkillsChanged),
    GitCommand(GitOutput),
    PullRequest(PullRequest),
}

/// Why something wasn't done, to show to the user.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Refusal {
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Changes {
    /// Where the folder is, unless git couldn't say.
    pub listed_in: Option<RepoPlace>,
    pub files: Vec<Change>,
}

/// A file as `git status` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Change {
    /// Two characters: what is staged, and what isn't.
    pub status: String,
    /// From the repository's root.
    pub path: String,
    /// Its path before it was renamed.
    pub was: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Worktrees {
    pub worktrees: Vec<WorktreeFiles>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorktreeFiles {
    pub worktree: Worktree,
    pub branch: String,
    /// The branch its commits are compared with.
    pub base: Option<String>,
    /// A pane is in it, so it can't be deleted.
    pub used: bool,
    pub committed: Vec<Change>,
    pub uncommitted: Vec<Change>,
    /// What git said when it couldn't list them.
    pub error: Option<String>,
}

/// As git prints it, or a line that says why there is nothing.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Diff {
    pub text: String,
}

/// Paths in the project's folder, with `/` between their parts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Files {
    pub files: Vec<String>,
    /// Those with nothing in them.
    pub folders: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Found {
    pub hits: Vec<Hit>,
    /// There are more than these.
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Hit {
    pub path: String,
    /// From 1.
    pub line: usize,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Opened {
    /// Where the file is, unless it hasn't been given a name yet.
    pub path: Option<String>,
    /// What it holds. Nothing if it isn't there, or isn't text.
    pub text: Option<String>,
    /// Tells this text from any other. Nothing if there is no file.
    pub version: Option<String>,
    /// Why there is no text to show.
    pub why: Option<String>,
    /// What was typed on the desktop and not saved.
    pub unsaved: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Saved {
    /// The version of what the file holds now.
    pub version: String,
    /// If someone else changed the file, nothing was written, and this is in it.
    pub theirs: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Html {
    pub html: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct GitOutput {
    /// How it exited, unless something ended it.
    pub code: Option<i32>,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PullRequest {
    pub url: String,
}

/// What `GET /api/session` says before anyone has signed in.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SessionState {
    /// Whether the password is still to be asked for.
    pub sign_in: bool,
    /// Whether there is a session to sign out of.
    pub signed_in: bool,
}

/// What `POST /api/sign-in` answers the right password with, besides its cookie.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SignedIn {
    /// To be shown with every request. Unlike the cookie, only this page has it.
    pub key: String,
}

/// One of `GET /api/workspaces`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkspaceEntry {
    pub id: Uuid,
    pub name: String,
    /// A muxel window has it open, so a browser can too.
    pub open: bool,
    /// The one used last.
    pub current: bool,
}

/// What `POST /api/relay` is asked with.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WantedPage {
    /// Of a server on the computer muxel runs on.
    pub url: String,
}

/// Where the browser finds that page: the same host as the panel's, at `port`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RelayedPage {
    pub port: u16,
    /// The path, and whatever comes after it.
    pub rest: String,
    /// Something listens there now.
    pub answers: bool,
}

/// What `POST /api/workspaces` makes one of. It answers with its [`WorkspaceEntry`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkspaceName {
    pub name: String,
}

/// A binary frame: one byte for what it is, four for the feed, then the rest.
/// Numbers are big-endian.
pub(crate) enum Frame<'a> {
    /// Start again with an empty terminal of this size. What is on its screen
    /// follows as output.
    Reset {
        cols: u16,
        rows: u16,
    },
    Output(&'a [u8]),
}

impl Frame<'_> {
    pub(crate) fn encode(&self, feed: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(9);
        match self {
            Self::Reset { cols, rows } => {
                out.push(0);
                out.extend(feed.to_be_bytes());
                out.extend(cols.to_be_bytes());
                out.extend(rows.to_be_bytes());
            }
            Self::Output(bytes) => {
                out.push(1);
                out.extend(feed.to_be_bytes());
                out.extend(*bytes);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxel_core::accomplishments::AccomplishmentKind;
    use muxel_core::chat::models::ChatModel;
    use muxel_core::chat::{Attachment, AttachmentKind, ChatMessage, Outcome, Role};
    use muxel_core::cloud::tasks::TaskStatus;
    use muxel_core::library::{
        WorkflowContent, WorkflowPin, WorkflowReviewContent, WorkflowStepContent,
    };
    use muxel_core::memory::MemoryEntry;
    use muxel_core::winshell::WindowsShell;
    use muxel_core::workflow::templates::WorkflowTemplate;
    use muxel_core::workflow::{
        ChainTrigger, ChainWhen, CommandSlot, CommandStep, DayMask, Isolation, OnPass, ReviewStep,
        StepAgent, TimeOfDay, Trigger, Workflow, WorkflowSchedule,
    };
    use muxel_core::{
        AgentPreset, EnvVar, Identity, InjectionMode, Loop, LoopSchedule, PostRunAction,
        PresetKind, RemoteHost, RemoteOs, Runner, RunnerPlacement, SavedItem, Snippet, SshAuth,
    };
    use ts_rs::{Config, TS};

    /// The page's types. `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` writes them.
    #[test]
    fn the_page_has_the_same_types() {
        let config = Config::new().with_large_int("number");
        let mut text = String::from(
            "// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from src/proto.rs.\n",
        );
        macro_rules! declare {
            ($($name:ident),* $(,)?) => {
                $(text += &format!("\nexport {}\n", $name::decl(&config));)*
            };
        }
        declare!(
            Auto,
            Asked,
            Offered,
            FromPage,
            Command,
            Key,
            Repo,
            GitAct,
            WorktreeAct,
            RepoPlace,
            Place,
            Shared,
            Spot,
            Named,
            Choice,
            ToPage,
            Question,
            State,
            Workspace,
            Theme,
            TerminalColors,
            Project,
            Layout,
            Pane,
            Worktree,
            PaneKind,
            PaneStatus,
            Status,
            Launcher,
            Launchable,
            Library,
            LibraryItem,
            Scheduled,
            Notification,
            NotificationKind,
            Closing,
            Repos,
            Branches,
            Ask,
            DiffOf,
            Told,
            Refusal,
            Changes,
            Change,
            Worktrees,
            WorktreeFiles,
            Diff,
            Files,
            Found,
            Hit,
            Opened,
            Saved,
            Html,
            GitOutput,
            PullRequest,
            Content,
            ProjectOptions,
            ProjectOption,
            LibraryDetails,
            LibraryAct,
            Team,
            Edited,
            ItemId,
            Password,
            SharedLoop,
            Folders,
            FoundProjects,
            Importable,
            Outsider,
            FoundAs,
            Chats,
            ChatEntry,
            ChatCli,
            ChatNow,
            ChatPicks,
            ChatMessage,
            ChatModel,
            Attachment,
            AttachmentKind,
            Harness,
            Outcome,
            Role,
            FoundChats,
            SentChat,
            Memory,
            MemoryEdit,
            MemoryEntry,
            Accomplishments,
            AccomplishmentLog,
            Accomplishment,
            AccomplishmentKind,
            Reminders,
            ReminderList,
            Reminder,
            ReminderAct,
            Alarm,
            Ringing,
            Tasks,
            Task,
            TaskStatus,
            TaskNote,
            Person,
            TaskAct,
            Activity,
            ActiveProject,
            ActiveAgent,
            Workflows,
            WorkflowCard,
            StepState,
            WorkflowStep,
            Tone,
            LastRun,
            WorkflowRuns,
            WorkflowRun,
            RunStep,
            Starter,
            WorkflowFrom,
            NewWorkflow,
            TeamItem,
            TeamOffer,
            TeamCard,
            TeamWorkflow,
            TeamPicks,
            SkillsOf,
            Skills,
            SkillAgent,
            Skill,
            RecommendedSkill,
            FoundSkills,
            FoundSkill,
            SkillsAct,
            SkillsChanged,
            SkillUpdates,
            SavedItem,
            SavedKind,
            AgentPreset,
            PresetKind,
            InjectionMode,
            EnvVar,
            Runner,
            RunnerPlacement,
            Snippet,
            Loop,
            LoopSchedule,
            PostRunAction,
            RemoteHost,
            RemoteOs,
            WindowsShell,
            SshAuth,
            Identity,
            Workflow,
            StepAgent,
            ReviewStep,
            CommandStep,
            CommandSlot,
            WorkflowSchedule,
            Trigger,
            TimeOfDay,
            DayMask,
            ChainTrigger,
            ChainWhen,
            Isolation,
            OnPass,
            WorkflowTemplate,
            WorkflowContent,
            WorkflowStepContent,
            WorkflowReviewContent,
            WorkflowPin,
            SessionState,
            SignedIn,
            WantedPage,
            RelayedPage,
            Note,
            Sound,
            SpokenReply,
            Links,
            Link,
            LinkTo,
            Update,
            UpdateStep,
            WorkspaceEntry,
            WorkspaceName,
        );
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/src/proto.ts");
        if std::env::var_os("MUXEL_WRITE_TYPES").is_some() {
            std::fs::write(path, &text).unwrap();
        }
        let saved = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        assert_eq!(saved, text, "run with MUXEL_WRITE_TYPES=1");
    }

    #[test]
    fn what_goes_over_the_wire() {
        let pane = uuid::Uuid::nil();
        let press = FromPage::Do {
            id: 7,
            command: Command::Press {
                pane,
                key: Key {
                    key: "c".into(),
                    ctrl: true,
                    alt: false,
                    shift: false,
                    platform: false,
                },
            },
        };
        let sent = r#"{"kind":"do","id":7,"command":{"name":"press",
            "pane":"00000000-0000-0000-0000-000000000000","key":{"key":"c","ctrl":true}}}"#;
        assert_eq!(serde_json::from_str::<FromPage>(sent).unwrap(), press);
        let state = ToPage::State(State::Projects(Vec::new()));
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            r#"{"kind":"state","topic":"projects","value":[]}"#
        );
        assert_eq!(
            Frame::Reset { cols: 80, rows: 24 }.encode(258),
            [0, 0, 0, 1, 2, 0, 80, 0, 24]
        );
        assert_eq!(Frame::Output(b"hi").encode(1), [1, 0, 0, 0, 1, b'h', b'i']);
    }
}
