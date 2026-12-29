//! Tasks of muxel Cloud: the user's own, and those of the team that the workspace
//! works for.

use muxel_core::cloud::tasks::TaskStatus;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Tasks {
    /// Whose tasks are here too.
    pub team: Option<String>,
    /// New ones can be the team's.
    pub may_add_to_team: bool,
    /// A payment is overdue, so changes don't go anywhere.
    pub read_only: bool,
    /// Some of the team's can't be read yet.
    pub waiting_for_keys: bool,
    /// The user's own and those the user has from the team.
    pub mine: Vec<Task>,
    pub in_progress: Vec<Task>,
    pub not_started: Vec<Task>,
    /// Newest first.
    pub done: Vec<Task>,
    /// Who a task of the team can be given to, for a user who may do that.
    pub assignable: Vec<Person>,
    /// What the team works on, for a user who may see it.
    pub activity: Option<Vec<Activity>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Task {
    pub id: Uuid,
    pub title: String,
    pub body: String,
    pub status: TaskStatus,
    pub percent: Option<u8>,
    /// It is the team's.
    pub shared: bool,
    pub assignee: Option<Person>,
    /// The last few, newest first.
    pub notes: Vec<TaskNote>,
    pub may_change: bool,
    pub may_take: bool,
    pub may_delete: bool,
}

/// A member of the team.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Person {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TaskNote {
    /// In milliseconds since 1970.
    pub at: u64,
    /// A person or an agent.
    pub by: String,
    pub text: String,
}

/// What one computer of a member shares.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Activity {
    pub who: String,
    /// In milliseconds since 1970.
    pub at: u64,
    /// It is too long ago to say much about now.
    pub stale: bool,
    pub projects: Vec<ActiveProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveProject {
    pub name: String,
    pub agents: Vec<ActiveAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveAgent {
    pub program: String,
    /// `working`, `blocked`, `idle`, `done` or `exited`.
    pub status: String,
    pub branch: Option<String>,
    /// The title of the task it is on.
    pub task: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum TaskAct {
    /// Make it the user's own to do.
    Take,
    Assign {
        to: Option<Uuid>,
    },
    Status {
        status: TaskStatus,
    },
    Note {
        text: String,
    },
    /// For good, wherever it has synced to.
    Delete,
}
