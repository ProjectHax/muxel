//! Chat: talking to a model through an agent CLI's JSON mode, with its tools off.
//!
//! One process answers one message: the prompt goes in on standard input, JSON
//! lines come out, and the process ends. The next message resumes the CLI's own
//! session. muxel keeps the whole transcript too ([`ChatFile`]), which is what the
//! view shows and what lets a chat move to another CLI, or outlive a session its
//! CLI has forgotten: the earlier messages are sent along ([`replay`]).
//!
//! Everything here is pure:
//!
//! - [`harness`]: the CLIs, what each can do, and the command for one turn
//! - [`stream`]: each CLI's output lines as [`stream::ChatEvent`]s, and the reply
//!   they add up to
//! - [`models`]: each CLI's model list
//! - [`replay`]: the prompt that carries a conversation over
//! - [`attach`]: what can go with a message

pub mod attach;
pub mod harness;
pub mod models;
pub mod replay;
pub mod stream;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use harness::Harness;

/// The layout this build writes. A file with a later one is left alone.
pub const CHAT_FILE_VERSION: u32 = 1;

/// What the model is told when the person hasn't written their own.
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are a helpful assistant in a chat app. Answer the \
    user directly, and format replies in Markdown. You are talking, not working on a project: you \
    can't see or change files or run commands on the user's computer. If a request needs that, \
    say so and help with what you can write in the chat.";

/// The longest title made from a first message, in characters.
const TITLE_CHARS: usize = 60;

/// What a chat sends its messages to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChatPicks {
    #[serde(default)]
    pub harness: Harness,
    /// The model, as its CLI names it. `None` is the CLI's own default.
    #[serde(default)]
    pub model: Option<String>,
    /// The thinking level, as its CLI names it. `None` is the model's default.
    #[serde(default)]
    pub effort: Option<String>,
    /// The CLI's own web tools are on.
    #[serde(default)]
    pub web: bool,
}

impl ChatPicks {
    pub fn new(harness: Harness) -> Self {
        Self {
            harness,
            model: None,
            effort: None,
            web: false,
        }
    }

    /// What a new chat starts with after one that used these: the same, with web
    /// search off.
    pub fn for_new_chat(&self) -> Self {
        Self {
            web: false,
            ..self.clone()
        }
    }
}

/// A CLI's own session, and how much of the chat it has seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSession {
    pub harness: Harness,
    pub id: String,
    /// The chat's messages this session holds, from the first. A session that
    /// holds fewer than the chat has (a turn was stopped or failed, or another
    /// CLI answered since) is not resumed.
    #[serde(default)]
    pub covers: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Role {
    #[default]
    User,
    Assistant,
}

/// How a message ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Outcome {
    #[default]
    Complete,
    /// Being answered. Found in a file nobody is answering, it was cut off.
    Running,
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum AttachmentKind {
    Image,
    Text,
}

/// A file sent with a message, kept in the chat's own folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Attachment {
    /// What the person called it.
    pub name: String,
    /// Its file in the chat's attachment folder.
    pub file: String,
    pub kind: AttachmentKind,
    /// For an image, its type (`image/png`).
    #[serde(default)]
    pub mime: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChatMessage {
    pub id: Uuid,
    #[serde(default)]
    pub role: Role,
    #[serde(default)]
    pub text: String,
    /// What the model wrote while thinking, when its CLI shows it.
    #[serde(default)]
    pub thinking: String,
    /// The web searches and pages a reply used.
    #[serde(default)]
    pub lookups: Vec<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// For a reply: what answered.
    #[serde(default)]
    pub picks: Option<ChatPicks>,
    #[serde(default)]
    pub outcome: Outcome,
    #[serde(default)]
    pub error: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub at: i64,
}

impl ChatMessage {
    pub fn user(text: String, attachments: Vec<Attachment>, at: i64) -> Self {
        Self {
            id: Uuid::new_v4(),
            role: Role::User,
            text,
            thinking: String::new(),
            lookups: Vec::new(),
            attachments,
            picks: None,
            outcome: Outcome::Complete,
            error: None,
            at,
        }
    }

    /// The reply `picks` is about to write.
    pub fn reply(picks: ChatPicks, at: i64) -> Self {
        Self {
            role: Role::Assistant,
            picks: Some(picks),
            outcome: Outcome::Running,
            ..Self::user(String::new(), Vec::new(), at)
        }
    }
}

/// One chat, as it is saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatFile {
    #[serde(default)]
    pub version: u32,
    pub id: Uuid,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    pub picks: ChatPicks,
    #[serde(default)]
    pub session: Option<ChatSession>,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
}

/// What the history lists about a chat. Read from the same file as [`ChatFile`],
/// without keeping its messages.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ChatSummary {
    #[serde(default)]
    pub version: u32,
    pub id: Uuid,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub updated_at: i64,
    pub picks: ChatPicks,
}

/// How to answer the last message of a chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnPlan {
    /// The CLI's session holds everything before the message: resume it.
    Resume(String),
    /// Start a session, sending the earlier messages along when there are any.
    Fresh { replay: bool },
}

impl ChatFile {
    pub fn new(picks: ChatPicks, now: i64) -> Self {
        Self {
            version: CHAT_FILE_VERSION,
            id: Uuid::new_v4(),
            title: String::new(),
            created_at: now,
            updated_at: now,
            picks,
            session: None,
            messages: Vec::new(),
        }
    }

    pub fn summary(&self) -> ChatSummary {
        ChatSummary {
            version: self.version,
            id: self.id,
            title: self.title.clone(),
            updated_at: self.updated_at,
            picks: self.picks.clone(),
        }
    }

    /// Add the person's message and the empty reply to it. The first message
    /// names a chat that has no name yet.
    pub fn begin_turn(&mut self, message: ChatMessage) {
        if self.title.trim().is_empty() {
            self.title = title_from(&message);
        }
        self.updated_at = message.at;
        let at = message.at;
        self.messages.push(message);
        self.messages
            .push(ChatMessage::reply(self.picks.clone(), at));
    }

    /// Drop the last reply and start it over, with the chat's current picks. The
    /// CLI's session already holds the old one, so a new session answers.
    /// `false` when the chat doesn't end in a reply to a message.
    pub fn begin_retry(&mut self, now: i64) -> bool {
        let answered = self
            .messages
            .last()
            .is_some_and(|m| m.role == Role::Assistant)
            && self.messages.len() >= 2;
        if !answered {
            return false;
        }
        self.messages.pop();
        self.session = None;
        self.updated_at = now;
        self.messages
            .push(ChatMessage::reply(self.picks.clone(), now));
        true
    }

    /// How to answer the running reply, which is the last message.
    pub fn plan_turn(&self) -> TurnPlan {
        // The person's message and the reply to it.
        let before = self.messages.len().saturating_sub(2);
        match &self.session {
            Some(session)
                if session.harness == self.picks.harness
                    && session.covers == before
                    && before > 0 =>
            {
                TurnPlan::Resume(session.id.clone())
            }
            _ => TurnPlan::Fresh { replay: before > 0 },
        }
    }

    /// The turn is over: the session `id` holds all of the chat if the reply is
    /// complete, and can't be relied on otherwise.
    pub fn end_turn(&mut self, session_id: Option<String>, now: i64) {
        self.updated_at = now;
        let complete = self
            .messages
            .last()
            .is_some_and(|m| m.outcome == Outcome::Complete);
        self.session = session_id
            .filter(|id| complete && !id.is_empty())
            .map(|id| ChatSession {
                harness: self.picks.harness,
                id,
                covers: self.messages.len(),
            });
    }

    /// A reply is being written.
    pub fn is_running(&self) -> bool {
        self.messages.iter().any(|m| m.outcome == Outcome::Running)
    }

    /// A reply left running by a muxel that is gone was cut off.
    pub fn settle_abandoned(&mut self) {
        for message in &mut self.messages {
            if message.outcome == Outcome::Running {
                message.outcome = Outcome::Stopped;
            }
        }
    }
}

/// A chat's name, from its first message: the first line with anything on it, cut
/// at a word. A message with only attachments is named after the first of them.
fn title_from(message: &ChatMessage) -> String {
    let line = message
        .text
        .lines()
        .map(|line| line.trim().trim_start_matches(['#', '>', '-', '*', ' ']))
        .find(|line| !line.is_empty())
        .or_else(|| message.attachments.first().map(|a| a.name.as_str()))
        .unwrap_or_default();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= TITLE_CHARS {
        return line;
    }
    let cut: String = line.chars().take(TITLE_CHARS).collect();
    let cut = match cut.rfind(' ') {
        // A cut that keeps most of the length: not one long word's first half.
        Some(space) if cut[..space].chars().count() >= TITLE_CHARS / 2 => &cut[..space],
        _ => &cut,
    };
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::{
        ChatFile, ChatMessage, ChatPicks, ChatSession, ChatSummary, Harness, Outcome, TurnPlan,
    };

    fn said(text: &str) -> ChatMessage {
        ChatMessage::user(text.into(), Vec::new(), 10)
    }

    /// A chat with `turns` complete turns, all in Claude's session "s".
    fn chat(turns: usize) -> ChatFile {
        let mut chat = ChatFile::new(ChatPicks::new(Harness::Claude), 1);
        for n in 0..turns {
            chat.begin_turn(said(&format!("question {n}")));
            answer(&mut chat, Outcome::Complete);
            chat.end_turn(Some("s".into()), 20);
        }
        chat
    }

    fn answer(chat: &mut ChatFile, outcome: Outcome) {
        let reply = chat.messages.last_mut().unwrap();
        reply.text = "an answer".into();
        reply.outcome = outcome;
    }

    #[test]
    fn the_first_message_starts_a_session_and_the_next_resumes_it() {
        let mut chat = chat(0);
        chat.begin_turn(said("hello"));
        assert_eq!(chat.plan_turn(), TurnPlan::Fresh { replay: false });
        answer(&mut chat, Outcome::Complete);
        chat.end_turn(Some("s".into()), 20);

        chat.begin_turn(said("more"));
        assert_eq!(chat.plan_turn(), TurnPlan::Resume("s".into()));
    }

    #[test]
    fn another_model_or_thinking_level_keeps_the_session() {
        let mut chat = chat(1);
        chat.picks.model = Some("opus".into());
        chat.picks.effort = Some("high".into());
        chat.picks.web = true;
        chat.begin_turn(said("more"));
        assert_eq!(chat.plan_turn(), TurnPlan::Resume("s".into()));
    }

    #[test]
    fn another_harness_gets_the_conversation_so_far() {
        let mut chat = chat(1);
        chat.picks = ChatPicks::new(Harness::Codex);
        chat.begin_turn(said("more"));
        assert_eq!(chat.plan_turn(), TurnPlan::Fresh { replay: true });
        // And so does the first one when the chat comes back to it: its session
        // hasn't seen what the other answered.
        answer(&mut chat, Outcome::Complete);
        chat.end_turn(Some("c".into()), 30);
        chat.picks = ChatPicks::new(Harness::Claude);
        chat.begin_turn(said("and more"));
        assert_eq!(chat.plan_turn(), TurnPlan::Fresh { replay: true });
    }

    #[test]
    fn a_stopped_or_failed_turn_leaves_no_session_to_resume() {
        for outcome in [Outcome::Stopped, Outcome::Failed] {
            let mut chat = chat(1);
            chat.begin_turn(said("more"));
            answer(&mut chat, outcome);
            chat.end_turn(Some("s".into()), 30);
            chat.begin_turn(said("again"));
            assert_eq!(
                chat.plan_turn(),
                TurnPlan::Fresh { replay: true },
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_session_that_missed_messages_is_not_resumed() {
        let mut chat = chat(2);
        chat.session = Some(ChatSession {
            harness: Harness::Claude,
            id: "s".into(),
            covers: 2,
        });
        chat.begin_turn(said("more"));
        assert_eq!(chat.plan_turn(), TurnPlan::Fresh { replay: true });
    }

    #[test]
    fn a_retry_replaces_the_reply_and_starts_a_session() {
        let mut chat = chat(2);
        let asked = chat.messages[2].clone();
        chat.picks.model = Some("opus".into());
        assert!(chat.begin_retry(40));
        assert_eq!(chat.messages.len(), 4);
        assert_eq!(chat.messages[2], asked);
        let reply = &chat.messages[3];
        assert_eq!((reply.text.as_str(), reply.outcome), ("", Outcome::Running));
        assert_eq!(reply.picks.as_ref().unwrap().model.as_deref(), Some("opus"));
        assert_eq!(chat.plan_turn(), TurnPlan::Fresh { replay: true });
    }

    #[test]
    fn a_retry_of_the_first_reply_has_nothing_to_replay() {
        let mut chat = chat(1);
        assert!(chat.begin_retry(40));
        assert_eq!(chat.plan_turn(), TurnPlan::Fresh { replay: false });
    }

    #[test]
    fn there_is_nothing_to_retry_in_a_new_chat() {
        assert!(!chat(0).begin_retry(1));
    }

    #[test]
    fn a_new_chat_keeps_the_picks_but_not_web_search() {
        let picks = ChatPicks {
            harness: Harness::Grok,
            model: Some("grok-4.7".into()),
            effort: Some("low".into()),
            web: true,
        };
        let next = picks.for_new_chat();
        assert!(!next.web);
        assert_eq!(ChatPicks { web: true, ..next }, picks);
    }

    #[test]
    fn the_first_message_names_the_chat() {
        for (text, title) in [
            (
                "  \n\n# Plan a trip  to\tRome\nin May",
                "Plan a trip to Rome",
            ),
            ("héllo", "héllo"),
            ("", ""),
        ] {
            let mut chat = chat(0);
            chat.begin_turn(said(text));
            assert_eq!(chat.title, title);
        }
        let mut long = chat(0);
        long.begin_turn(said(&"word ".repeat(40)));
        assert!(long.title.ends_with("word…"), "{}", long.title);
        assert!(long.title.chars().count() <= 61);
        let mut unbroken = chat(0);
        unbroken.begin_turn(said(&"é".repeat(200)));
        assert_eq!(unbroken.title.chars().count(), 61);
    }

    #[test]
    fn a_name_the_person_gave_is_kept() {
        let mut chat = chat(0);
        chat.title = "Mine".into();
        chat.begin_turn(said("hello"));
        assert_eq!(chat.title, "Mine");
    }

    #[test]
    fn a_reply_nobody_is_writing_any_more_was_cut_off() {
        let mut chat = chat(1);
        assert!(!chat.is_running());
        chat.begin_turn(said("more"));
        assert!(chat.is_running());
        chat.settle_abandoned();
        assert_eq!(chat.messages[3].outcome, Outcome::Stopped);
    }

    #[test]
    fn a_chat_survives_being_saved() {
        let chat = chat(2);
        let text = serde_json::to_string(&chat).unwrap();
        assert_eq!(serde_json::from_str::<ChatFile>(&text).unwrap(), chat);
        let summary: ChatSummary = serde_json::from_str(&text).unwrap();
        assert_eq!(summary, chat.summary());
    }

    #[test]
    fn a_file_with_only_what_a_chat_must_have_loads() {
        let text = r#"{"id":"11111111-2222-4333-8444-555555555555","picks":{},
            "messages":[{"id":"11111111-2222-4333-8444-555555555556"}],"later":1}"#;
        let chat: ChatFile = serde_json::from_str(text).unwrap();
        assert_eq!(chat.picks, ChatPicks::new(Harness::Claude));
        assert_eq!(chat.messages[0].outcome, Outcome::Complete);
        assert_eq!(chat.session, None);
    }
}
