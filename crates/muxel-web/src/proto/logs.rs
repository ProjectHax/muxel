//! What agents write down for a project: shared memory, finished work, reminders.

use muxel_core::accomplishments::Accomplishment;
use muxel_core::memory::MemoryEntry;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A project's shared memory.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Memory {
    /// Whether the project has it. If not there is nothing in it here.
    pub on: bool,
    /// Pinned ones first and then the newest.
    pub entries: Vec<MemoryEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum MemoryEdit {
    Add {
        title: String,
        note: String,
        tags: Vec<String>,
    },
    TogglePin {
        id: Uuid,
    },
    Delete {
        id: Uuid,
    },
}

/// The log of finished work of each project that keeps one.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Accomplishments {
    /// How many days it goes back.
    pub days: u32,
    pub projects: Vec<AccomplishmentLog>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AccomplishmentLog {
    pub project: Uuid,
    /// Oldest first.
    pub entries: Vec<Accomplishment>,
    pub error: Option<String>,
    pub loading: bool,
}

/// The reminders of each project that has them on.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Reminders {
    pub projects: Vec<ReminderList>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ReminderList {
    pub project: Uuid,
    pub entries: Vec<Reminder>,
    pub error: Option<String>,
    pub loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Reminder {
    pub id: String,
    /// In seconds since 1970, or nothing if its line has no time that can be read.
    pub due: Option<i64>,
    pub message: String,
    pub agent: Option<String>,
}

/// The reminders that are due.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Alarm {
    /// Whether they are heard on the computer muxel runs on.
    pub sounding: bool,
    pub ringing: Vec<Ringing>,
}

/// A reminder that is due and that nobody has answered.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Ringing {
    pub project: Uuid,
    pub id: String,
    pub due: i64,
    pub message: String,
    pub agent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum ReminderAct {
    /// Done with it: its line goes.
    Dismiss,
    Snooze {
        minutes: u32,
    },
}
