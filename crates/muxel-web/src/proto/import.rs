//! Agents outside muxel that a project can take in.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Importable {
    pub found: Vec<Outsider>,
}

/// An agent that runs, or ran, outside muxel.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Outsider {
    /// What to import it by, until this browser looks again.
    pub id: Uuid,
    /// Its preset, or else what runs.
    pub name: String,
    pub found: FoundAs,
    /// What it works on, if that can be told.
    pub summary: Option<String>,
    pub folder: String,
    /// Whether that is the project's folder or one in it.
    pub in_project: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum FoundAs {
    /// A tmux session, which goes on as it is.
    Tmux { session: String },
    /// A program that muxel can't take over. If its conversation is known, another
    /// one can go on with that.
    Running { pid: u32, conversation: bool },
    /// A conversation that nothing runs on, last written this many seconds after 1970.
    Conversation { modified: i64 },
}
