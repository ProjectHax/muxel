//! Chats with a model through its CLI.

use muxel_core::chat::models::ChatModel;
use muxel_core::chat::{ChatMessage, ChatPicks, Harness};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Every chat, and what can answer one.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Chats {
    /// The latest first.
    pub chats: Vec<ChatEntry>,
    /// Whether they have been read yet.
    pub listed: bool,
    pub clis: Vec<ChatCli>,
    /// What a new chat starts with.
    pub start: ChatPicks,
    /// Why a chat couldn't be saved.
    pub unsaved: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ChatEntry {
    pub id: Uuid,
    pub title: String,
    /// In seconds since 1970.
    pub updated: i64,
    pub harness: Harness,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ChatCli {
    pub harness: Harness,
    pub label: String,
    pub icon: String,
    pub installed: bool,
    /// Whether it can search the web.
    pub web: bool,
    /// Whether it takes images, if the model does.
    pub images: bool,
    /// The thinking levels of a model that isn't in `models`.
    pub efforts: Vec<String>,
    pub models: Vec<ChatModel>,
    pub loading: bool,
    /// Why its models couldn't be listed.
    pub error: Option<String>,
}

/// A chat as it is now, from one of its messages on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ChatNow {
    pub title: String,
    pub picks: ChatPicks,
    /// The last message is being written by this muxel window.
    pub running: bool,
    /// What goes wrong with it, while its CLI goes on trying.
    pub trouble: Option<String>,
    /// The command that signs in, if the last reply failed for want of that.
    pub sign_in: Option<String>,
    /// How many messages come before these.
    pub from: usize,
    pub messages: Vec<ChatMessage>,
}

/// The chats that have a text in them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FoundChats {
    pub chats: Vec<Uuid>,
}

/// The chat a message went to.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SentChat {
    pub chat: Uuid,
}
