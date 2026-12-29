//! What a browser rings, reads aloud and says of its own accord, and muxel's updates.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Something for the browser's own notifications.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Note {
    pub title: String,
    pub text: String,
    /// The pane it is about, to go to.
    pub pane: Option<Uuid>,
}

/// One of muxel's alert sounds: `GET /w/…/sound/{sound}`, a WAV as loud as the user
/// has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Sound {
    Done,
    Blocked,
    Reminder,
    Task,
}

/// An agent's last reply as it is spoken, without its code, in pieces of a few sentences.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SpokenReply {
    pub pieces: Vec<String>,
    /// muxel has a voice for it: each piece goes to `POST /w/…/speech` for a WAV.
    /// Without one, and where that fails, the browser's own voice reads it.
    pub by_muxel: bool,
    /// How fast the browser's own voice reads. 1 is its usual pace.
    pub rate: f32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Update {
    /// The version that runs.
    pub version: String,
    pub step: UpdateStep,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "is", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum UpdateStep {
    /// This muxel was built from source. It doesn't look for updates.
    Off,
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        /// Markdown, and perhaps none.
        notes: String,
        /// What to run instead, where muxel can't replace itself.
        by_hand: Option<String>,
    },
    Downloading,
    /// It is there and takes a restart. `error` is why the last one didn't happen.
    Ready {
        error: Option<String>,
    },
    Restarting {
        /// What it waits for.
        text: String,
    },
    Failed {
        why: String,
    },
}

/// The links in one row of a terminal, from left to right.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Links {
    pub links: Vec<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Link {
    /// Its first column.
    pub start: usize,
    /// The column after its last.
    pub end: usize,
    pub to: LinkTo,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum LinkTo {
    Page {
        url: String,
    },
    /// A file of the computer that the pane's project is on.
    File {
        path: String,
        line: Option<u32>,
    },
}
