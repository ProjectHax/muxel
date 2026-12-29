//! Chats in a browser, with a script for a CLI.

use super::files_tests::{There, with_browser};
use muxel_core::AgentPreset;
use muxel_core::chat::{ChatPicks, Harness, Outcome, Role};
use muxel_web::{Ask, ChatNow, Chats, Command, Contents, FileOf, Told, UploadTo, reply};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CLI: &str = r#"#!/bin/sh
input=$(cat)
echo '{"type":"system","subtype":"init","session_id":"s1"}'
text() { printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}}}\n' "$1"; }
case "$input" in *SLOW'"'*) text "one"; sleep 30;; esac
text "hello there"
echo '{"type":"result","is_error":false,"result":"hello there"}'
"#;

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];

impl There<'_> {
    /// Have a script answer for Claude.
    fn script(&mut self) {
        let program = self.fx.b.path().join("claude");
        crate::test_support::write_program(&program, CLI);
        self.main.update(self.cx, |app, _, _| {
            app.presets = vec![AgentPreset {
                program: Some(program.to_string_lossy().into_owned()),
                ..AgentPreset::shell()
            }];
        });
    }

    fn chats(&mut self) -> Chats {
        match self.ask(Ask::Chats { using: None }) {
            Told::Chats(chats) => chats,
            other => panic!("{other:?}"),
        }
    }

    fn chat(&mut self, chat: Uuid, from: usize) -> ChatNow {
        match self.ask(Ask::Chat { chat, from }) {
            Told::Chat(now) => now,
            other => panic!("{other:?}"),
        }
    }

    fn say(&mut self, chat: Option<Uuid>, text: &str, files: Vec<Uuid>) -> Result<Uuid, String> {
        let ask = Ask::SendChat {
            chat,
            picks: Box::new(ChatPicks::new(Harness::Claude)),
            text: text.into(),
            files,
        };
        self.try_ask(ask).map(|told| match told {
            Told::SendChat(sent) => sent.chat,
            other => panic!("{other:?}"),
        })
    }

    fn until(&mut self, chat: Uuid, done: impl Fn(&ChatNow) -> bool) -> ChatNow {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let now = self.chat(chat, 0);
            if done(&now) {
                return now;
            }
            assert!(Instant::now() < deadline, "it never came: {now:?}");
            std::thread::sleep(Duration::from_millis(5));
            let executor = self.cx.executor();
            executor.advance_clock(Duration::from_millis(50));
        }
    }

    fn attach(&mut self, name: &str, bytes: &[u8]) -> Result<Uuid, String> {
        let file = Uuid::new_v4();
        self.upload(UploadTo::Chat(file), name, bytes)
            .map(|()| file)
    }
}

#[test]
fn a_browser_chats_and_the_desktop_has_the_same_chat() {
    with_browser(|mut there| {
        there.script();
        assert!(there.say(None, "  ", Vec::new()).is_err());
        let id = there.say(None, " Say hello ", Vec::new()).unwrap();
        let now = there.until(id, |now| !now.running);
        assert_eq!(now.title, "Say hello");
        let last = &now.messages[1];
        assert_eq!(
            (last.role, last.outcome),
            (Role::Assistant, Outcome::Complete)
        );
        assert_eq!(last.text, "hello there");
        // Only what is new, and all of it for a page that knows more than there is.
        let rest = there.chat(id, 1);
        assert_eq!((rest.from, rest.messages.len()), (1, 1));
        assert_eq!(there.chat(id, 7).messages.len(), 2);

        there.say(Some(id), "Again", Vec::new()).unwrap();
        let now = there.until(id, |now| !now.running);
        assert_eq!(now.messages.len(), 4);
        let picks = now.picks;
        there.act(Command::RetryChat { chat: id, picks });
        assert_eq!(there.until(id, |now| !now.running).messages.len(), 4);

        let to = "Greeting".into();
        there.act(Command::RenameChat { chat: id, to });
        let all = there.chats();
        let listed: Vec<_> = all
            .chats
            .iter()
            .map(|chat| (chat.id, &*chat.title))
            .collect();
        assert_eq!(listed, [(id, "Greeting")]);
        let find =
            |there: &mut There, text: &str| match there.ask(Ask::FindChats { text: text.into() }) {
                Told::FindChats(found) => found.chats,
                other => panic!("{other:?}"),
            };
        assert_eq!(find(&mut there, "again"), [id]);
        assert!(find(&mut there, "never said").is_empty());

        there.act(Command::DeleteChat { chat: id });
        assert!(there.chats().chats.is_empty());
        assert!(there.try_ask(Ask::Chat { chat: id, from: 0 }).is_err());
    });
}

#[test]
fn a_browser_stops_a_reply() {
    with_browser(|mut there| {
        there.script();
        let id = there.say(None, "Be SLOW", Vec::new()).unwrap();
        let now = there.until(id, |now| {
            let last = now.messages.last().unwrap();
            now.running && last.text == "one"
        });
        assert_eq!(now.messages[1].outcome, Outcome::Running);
        assert!(there.chats().chats[0].running);
        let why = there.say(Some(id), "more", Vec::new());
        assert!(why.is_err(), "one at a time");
        there.act(Command::StopChat { chat: id });
        let now = there.until(id, |now| !now.running);
        assert_eq!(now.messages[1].outcome, Outcome::Stopped);
    });
}

#[test]
fn files_go_with_the_message_of_the_browser_that_uploaded_them() {
    with_browser(|mut there| {
        there.script();
        assert!(there.attach("song.mp3", &[0xff, 0xfb, 0, 0]).is_err());
        let picture = there.attach("shot.png", PNG).unwrap();
        let unwanted = there.attach("notes.txt", b"notes").unwrap();
        there.act(Command::DropChatFile { file: unwanted });
        let why = there.say(None, "Look", vec![picture, unwanted]);
        assert!(why.is_err(), "one of them isn't there");

        let id = there.say(None, "", vec![picture]).unwrap();
        let now = there.until(id, |now| !now.running);
        let sent = now.messages[0].attachments[0].clone();
        assert_eq!((&*sent.name, &*sent.mime), ("shot.png", "image/png"));
        let mut read = |file: String| {
            let (answer, mut told) = reply();
            let file = FileOf::Chat { chat: id, file };
            there.main.update(there.cx, |app, _, cx| {
                app.read_for_browser(file, answer, cx)
            });
            told.try_recv().expect("it was answered")
        };
        match read(sent.file) {
            Ok(Contents::Here(path)) => assert_eq!(std::fs::read(path).unwrap(), PNG),
            _ => panic!("the picture"),
        }
        assert!(read(format!("../{id}.json")).is_err());
        assert!(there.say(None, "", vec![picture]).is_err(), "it is sent");
    });
}
