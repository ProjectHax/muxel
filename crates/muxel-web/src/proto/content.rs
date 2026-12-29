//! What is edited in the desktop's Settings, other than muxel's own preferences.

use super::Shared;
use muxel_core::workflow::Workflow;
use muxel_core::{
    AgentPreset, Identity, Loop, LoopSchedule, RemoteHost, Runner, SavedItem, SavedKind, Snippet,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Everything of it but skills, which takes a look at the disk.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Content {
    pub presets: Vec<AgentPreset>,
    /// By preset, its extra arguments as one line, to edit.
    pub args: BTreeMap<Uuid, String>,
    /// Those whose program isn't on this computer.
    pub missing: Vec<Uuid>,
    /// The one new projects start with.
    pub default_preset: Option<Uuid>,
    pub runners: Vec<Runner>,
    pub snippets: Vec<Snippet>,
    pub loops: Vec<Loop>,
    pub workflows: Vec<Workflow>,
    pub hosts: Vec<RemoteHost>,
    pub identities: Vec<Identity>,
    pub projects: Vec<ProjectOptions>,
    pub libraries: Vec<LibraryDetails>,
    /// The team that items can be shared with.
    pub team: Option<Team>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectOptions {
    pub id: Uuid,
    /// In its host's spelling, for one on another computer.
    pub folder: String,
    pub host: Option<Uuid>,
    pub color: Option<String>,
    pub default_preset: Option<Uuid>,
    pub memory: bool,
    pub accomplishments: bool,
    pub reminders: bool,
}

/// One option of a project, and what it becomes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "to", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum ProjectOption {
    Folder(String),
    Color(Option<String>),
    DefaultPreset(Uuid),
    Memory(bool),
    Accomplishments(bool),
    Reminders(bool),
}

/// A shared library as Settings has it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LibraryDetails {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    pub branch: String,
    pub last_pull: String,
    /// How many of what is in it.
    pub counts: Option<String>,
    /// What goes on with it now. Until it is over, nothing else can.
    pub busy: Option<String>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

/// What to do with a shared library.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum LibraryAct {
    Rename {
        to: String,
    },
    Pull,
    /// Make the copy here the same as the repository again.
    Resync,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Team {
    pub name: String,
    /// What may be shared with it now.
    pub may: Vec<Uuid>,
    /// What it has a copy of.
    pub has: Vec<Uuid>,
}

/// What a page has edited.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Edited {
    /// The item before, as the page got it. Nothing for a new one.
    pub was: Option<SavedItem>,
    pub item: SavedItem,
    /// The extra arguments of a preset as one line, to use instead of its list.
    pub args: Option<String>,
    /// A new password for a host or an identity. No page is ever told one.
    pub password: Option<String>,
}

/// Which item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ItemId {
    pub kind: SavedKind,
    pub id: Uuid,
}

/// Whether there is a password in the keychain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Password {
    pub saved: bool,
}

/// What a shared loop does, to read before it is switched on.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SharedLoop {
    pub shared: Shared,
    pub prompt: String,
    /// The agent it names, or nothing if that is to be picked.
    pub agent: Option<String>,
    pub schedule: LoopSchedule,
    pub auto_mode_presses: u8,
    /// Closes its pane after each run.
    pub exits: bool,
    /// Tells this content from any other.
    pub version: String,
}

/// Folders of the computer muxel runs on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Folders {
    /// The folder these are in.
    pub path: String,
    pub parent: Option<String>,
    pub names: Vec<String>,
    /// Its drives, on Windows.
    pub drives: Vec<String>,
}

/// Folders on an SSH host.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FoundProjects {
    pub folders: Vec<String>,
}
