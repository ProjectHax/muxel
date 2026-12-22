use super::{ChatSetup, Ended, FAILURE_CHARS, conclude, tidy};
use muxel_core::chat::stream::{ChatEvent, Reply};
use muxel_core::chat::{DEFAULT_SYSTEM_PROMPT, Harness, Outcome};
use muxel_core::{AgentPreset, EnvVar};

fn reply(events: Vec<ChatEvent>) -> Reply {
    let mut reply = Reply::new(false);
    for event in events {
        reply.apply(event).unwrap();
    }
    reply
}

fn exited(ok: bool, stderr: &str) -> Ended {
    Ended::Exited {
        ok,
        stderr: stderr.into(),
    }
}

fn outcome(reply: &Reply, ended: &Ended) -> (Outcome, String) {
    let (outcome, error) = conclude(Harness::Grok, reply, ended, false, None);
    (outcome, error.unwrap_or_default())
}

#[test]
fn a_reply_is_complete_when_its_cli_says_so() {
    let whole = reply(vec![ChatEvent::Text("hi".into()), ChatEvent::Done]);
    let complete = (Outcome::Complete, String::new());
    assert_eq!(outcome(&whole, &exited(true, "a warning")), complete);
    // Whatever it then does on its way out.
    assert_eq!(outcome(&whole, &exited(false, "")), complete);
}

#[test]
fn a_reply_that_breaks_off_failed() {
    let part = reply(vec![ChatEvent::Text("hi".into())]);
    assert_eq!(
        outcome(&part, &exited(false, "\u{1b}[31mboom\u{1b}[0m\n")).1,
        "boom"
    );
    let (failed, why) = outcome(&part, &exited(false, ""));
    assert_eq!(failed, Outcome::Failed);
    assert!(why.contains("Grok"), "{why}");
}

#[test]
fn the_clis_own_words_come_before_its_error_output() {
    let failed = reply(vec![ChatEvent::Error("bad model".into())]);
    assert_eq!(
        outcome(&failed, &exited(false, "hooks loaded")),
        (Outcome::Failed, "bad model".into())
    );
    let mute = reply(vec![ChatEvent::Error(String::new())]);
    assert_eq!(outcome(&mute, &exited(false, "why")).1, "why");
}

#[test]
fn an_empty_reply_is_not_passed_off_as_one() {
    let empty = reply(vec![ChatEvent::Done]);
    assert_eq!(outcome(&empty, &exited(true, "")).0, Outcome::Failed);
}

#[test]
fn a_stopped_reply_is_not_a_failure_but_a_forbidden_tool_is() {
    let part = reply(vec![ChatEvent::Text("hi".into())]);
    let end = |tool| conclude(Harness::Codex, &part, &Ended::Killed, true, tool);
    assert_eq!(end(None), (Outcome::Stopped, None));
    let (failed, why) = end(Some("apply_patch".into()));
    assert_eq!(failed, Outcome::Failed);
    assert!(why.unwrap().contains("apply_patch"));
}

#[test]
fn long_failures_keep_their_end() {
    let long = tidy(&format!("{}the end", "é".repeat(5000)));
    assert!(long.ends_with("the end") && long.starts_with('…'));
    assert_eq!(long.chars().count(), FAILURE_CHARS + 1);
}

#[test]
fn the_first_preset_of_a_cli_says_how_to_run_it() {
    let preset = |program: &str, value: &str| AgentPreset {
        program: Some(program.into()),
        args: vec!["--dangerous".into()],
        env: vec![EnvVar {
            key: "K".into(),
            value: value.into(),
        }],
        ..AgentPreset::shell()
    };
    let setup = ChatSetup::new(
        "  ",
        &[
            preset("bash", "0"),
            preset("/opt/claude", "1"),
            preset("claude", "2"),
        ],
    );
    assert_eq!(setup.system_prompt, DEFAULT_SYSTEM_PROMPT);
    assert_eq!(
        setup.program(Harness::Claude),
        ("/opt/claude".into(), vec![("K".into(), "1".into())])
    );
    assert_eq!(setup.program(Harness::Pi), ("pi".into(), Vec::new()));
    assert_eq!(ChatSetup::new(" Mine ", &[]).system_prompt, "Mine");
}

/// Whole turns, with a script for a CLI.
#[cfg(unix)]
mod turns {
    use super::super::{ChatHub, ChatSetup, Draft, FRAME, POLL, SharedSetup};
    use gpui::{AppContext as _, Entity, TestAppContext};
    use muxel_core::chat::{ChatFile, ChatPicks, Harness, Outcome, Role, attach};
    use muxel_core::{AgentPreset, Uuid};
    use muxel_store::chats::ChatStore;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Answers as Claude or Grok does, by its name. What it does depends on the
    /// last word of the message, and not of the ones sent along with it.
    const CLI: &str = r#"#!/bin/sh
dir=$(dirname "$0")
name=$(basename "$0")
input=$(cat)
printf '%s\n' "$name $*" >> "$dir/args"
printf '%s\n' "$input" >> "$dir/input"
case "$*" in *"--resume lost"*)
    echo '{"type":"result","is_error":true,"errors":["No conversation found with session ID: lost"]}'
    exit 1;;
esac
if [ "$name" = grok ]; then
    echo '{"type":"text","data":"grok says hi"}'
    echo '{"type":"end","sessionId":"g1"}'
    exit 0
fi
echo '{"type":"system","subtype":"init","session_id":"s1"}'
text() { printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}}}\n' "$1"; }
case "$input" in
*TOOL'"'*)
    text "let me see"
    echo '{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Bash"}}}'
    sleep 30;;
*SLOW'"'*) text "one"; sleep 30;;
*CRASH'"'*) text "half"; echo "out of memory" >&2; exit 9;;
esac
text "hello "
text "there"
echo '{"type":"result","is_error":false,"result":"hello there"}'
"#;

    struct Test {
        // Let go of before the app it is in.
        hub: Entity<ChatHub>,
        cx: TestAppContext,
        dir: PathBuf,
        store: ChatStore,
    }

    impl Test {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("muxel-hub-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            for name in ["claude", "grok"] {
                let path = dir.join(name);
                std::fs::write(&path, CLI).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let store = ChatStore::at(dir.join("chats"));
            let mut cx = TestAppContext::single();
            let hub = Self::window(&mut cx, &dir, &store);
            Self {
                cx,
                dir,
                store,
                hub,
            }
        }

        /// Another window's hub on the same chats.
        fn window(
            cx: &mut TestAppContext,
            dir: &std::path::Path,
            store: &ChatStore,
        ) -> Entity<ChatHub> {
            let presets = ["claude", "grok"].map(|name| AgentPreset {
                program: Some(dir.join(name).to_string_lossy().into_owned()),
                ..AgentPreset::shell()
            });
            let setup: SharedSetup = Arc::new(Mutex::new(ChatSetup::new("Be brief.", &presets)));
            let store = store.clone();
            let hub = cx.new(|cx| ChatHub::new(store, setup, cx));
            cx.run_until_parked();
            hub
        }

        fn send(&mut self, id: Option<Uuid>, harness: Harness, text: &str) -> Uuid {
            self.send_with(id, harness, text, &[])
        }

        fn send_with(
            &mut self,
            id: Option<Uuid>,
            harness: Harness,
            text: &str,
            drafts: &[Draft],
        ) -> Uuid {
            self.hub
                .update(&mut self.cx, |hub, cx| {
                    hub.send(id, ChatPicks::new(harness), text.into(), drafts, cx)
                })
                .unwrap()
        }

        /// Let time pass until `done`.
        fn until(&mut self, done: impl Fn(&ChatHub) -> bool) {
            let started = Instant::now();
            loop {
                self.cx.run_until_parked();
                if self.hub.read_with(&self.cx, |hub, _| done(hub)) {
                    return;
                }
                assert!(started.elapsed() < Duration::from_secs(20), "it never came");
                std::thread::sleep(Duration::from_millis(5));
                self.cx.executor().advance_clock(FRAME);
            }
        }

        fn answered(&mut self, id: Uuid) -> ChatFile {
            self.until(|hub| !hub.is_running(id));
            let shown = self.hub.read_with(&self.cx, |hub, _| hub.chat(id).cloned());
            let saved = self.store.load(id);
            assert_eq!(shown, saved, "what is shown is what is saved");
            saved.unwrap()
        }

        fn written(&self, file: &str) -> String {
            std::fs::read_to_string(self.dir.join(file)).unwrap_or_default()
        }
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_chat_is_answered_and_then_goes_on_in_the_same_session() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "Say hello");
        let chat = test.answered(id);
        assert_eq!(chat.title, "Say hello");
        assert_eq!(chat.messages.len(), 2);
        let reply = &chat.messages[1];
        assert_eq!(
            (reply.role, reply.outcome),
            (Role::Assistant, Outcome::Complete)
        );
        assert_eq!(reply.text, "hello there");

        test.send(Some(id), Harness::Claude, "Again");
        assert_eq!(test.answered(id).messages.len(), 4);
        let args = test.written("args");
        let turns: Vec<&str> = args.lines().collect();
        assert!(turns[0].contains("--session-id") && !turns[0].contains("--resume"));
        assert!(turns[1].contains("--resume s1"), "{args}");
        assert!(!test.written("input").contains("<conversation>"));
    }

    #[test]
    fn another_cli_is_told_what_was_said() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "My number is 41");
        test.answered(id);
        test.send(Some(id), Harness::Grok, "Which number?");
        let chat = test.answered(id);
        assert_eq!(chat.messages[3].text, "grok says hi");
        let input = test.written("input");
        assert!(input.contains("<user>\nMy number is 41"), "{input}");
        assert!(input.contains("<assistant>\nhello there"), "{input}");
        assert_eq!(chat.session.unwrap().id, "g1");
    }

    #[test]
    fn a_session_the_cli_has_lost_is_replaced_once() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "My number is 41");
        let mut chat = test.answered(id);
        chat.session.as_mut().unwrap().id = "lost".into();
        test.store.save(&chat).unwrap();
        test.send(Some(id), Harness::Claude, "Which number?");
        let chat = test.answered(id);
        assert_eq!(chat.messages[3].outcome, Outcome::Complete);
        assert_eq!(chat.session.unwrap().id, "s1");
        let args = test.written("args");
        assert_eq!(args.lines().count(), 3, "{args}");
        assert!(test.written("input").contains("My number is 41\\n</user>"));
    }

    #[test]
    fn a_tool_ends_the_reply() {
        let mut test = Test::new();
        let asked = Instant::now();
        let id = test.send(None, Harness::Claude, "TOOL");
        let chat = test.answered(id);
        let reply = &chat.messages[1];
        assert_eq!(reply.outcome, Outcome::Failed);
        assert!(reply.error.as_ref().unwrap().contains("Bash"));
        assert_eq!(chat.session, None);
        assert!(
            asked.elapsed() < Duration::from_secs(15),
            "it was not killed"
        );
    }

    #[test]
    fn stopping_keeps_what_has_come() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "SLOW");
        test.until(|hub| hub.chat(id).unwrap().messages[1].text == "one");
        test.hub.update(&mut test.cx, |hub, _| hub.stop(id));
        let chat = test.answered(id);
        assert_eq!(chat.messages[1].outcome, Outcome::Stopped);
        assert_eq!(chat.messages[1].text, "one");
        // The next message starts a session, with what was said.
        test.send(Some(id), Harness::Claude, "Go on");
        test.answered(id);
        assert!(!test.written("args").contains("--resume"));
        assert!(test.written("input").contains("<conversation>"));
    }

    #[test]
    fn a_crash_says_why_and_can_be_retried() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "CRASH");
        let chat = test.answered(id);
        assert_eq!(chat.messages[1].text, "half");
        assert_eq!(chat.messages[1].error.as_deref(), Some("out of memory"));

        test.hub
            .update(&mut test.cx, |hub, cx| {
                hub.retry(id, ChatPicks::new(Harness::Grok), cx)
            })
            .unwrap();
        let chat = test.answered(id);
        assert_eq!(chat.messages.len(), 2);
        assert_eq!(chat.messages[1].text, "grok says hi");
        assert_eq!(chat.messages[1].outcome, Outcome::Complete);
    }

    #[test]
    fn a_missing_cli_is_named() {
        let mut test = Test::new();
        std::fs::remove_file(test.dir.join("claude")).unwrap();
        let id = test.send(None, Harness::Claude, "hi");
        let chat = test.answered(id);
        assert!(chat.messages[1].error.as_ref().unwrap().contains("Claude"));
    }

    #[test]
    fn only_one_window_answers_and_the_other_sees_it() {
        let mut test = Test::new();
        let other = Test::window(&mut test.cx, &test.dir, &test.store);
        let id = test.send(None, Harness::Claude, "SLOW");
        test.until(|hub| hub.chat(id).unwrap().messages[1].text == "one");
        let refused = other.update(&mut test.cx, |hub, cx| {
            hub.send(
                Some(id),
                ChatPicks::new(Harness::Claude),
                "me too".into(),
                &[],
                cx,
            )
        });
        assert!(refused.is_err());
        test.hub.update(&mut test.cx, |hub, _| hub.stop(id));
        test.answered(id);
        test.cx.executor().advance_clock(POLL * 2);
        test.cx.run_until_parked();
        other.read_with(&test.cx, |hub, _| assert_eq!(hub.chats()[0].id, id));
        other
            .update(&mut test.cx, |hub, cx| {
                hub.send(
                    Some(id),
                    ChatPicks::new(Harness::Claude),
                    "now me".into(),
                    &[],
                    cx,
                )
            })
            .unwrap();
    }

    #[test]
    fn a_chat_deleted_while_it_is_answered_stays_deleted() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "SLOW");
        test.until(|hub| hub.chat(id).unwrap().messages[1].text == "one");
        test.hub.update(&mut test.cx, |hub, cx| hub.delete(id, cx));
        test.until(|hub| !hub.is_running(id));
        assert_eq!(test.store.load(id), None);
        assert!(test.store.list().is_empty());
        test.hub
            .read_with(&test.cx, |hub, _| assert!(hub.chats().is_empty()));
    }

    #[test]
    fn a_name_given_during_a_reply_survives_it() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "SLOW");
        test.hub
            .update(&mut test.cx, |hub, cx| hub.rename(id, " My  chat ", cx))
            .unwrap();
        test.hub.update(&mut test.cx, |hub, _| hub.stop(id));
        assert_eq!(test.answered(id).title, "My chat");
    }

    #[test]
    fn files_go_with_the_message_and_later_with_the_conversation() {
        let mut test = Test::new();
        let draft = |name: &str, bytes: &[u8]| Draft {
            name: name.into(),
            accepted: attach::accept(bytes).unwrap(),
            bytes: bytes.into(),
        };
        let id = test.send_with(
            None,
            Harness::Claude,
            "Read this",
            &[
                draft("notes.md", b"tide tables"),
                draft("cat.png", b"\x89PNG\r\n\x1a\n"),
            ],
        );
        let chat = test.answered(id);
        assert_eq!(chat.messages[0].attachments.len(), 2);
        assert_eq!(chat.messages[0].text, "Read this");
        let input = test.written("input");
        assert!(
            input.contains("tide tables") && input.contains("iVBORw0KGgo"),
            "{input}"
        );
        test.send(Some(id), Harness::Grok, "And?");
        test.answered(id);
        let input = test.written("input");
        assert!(input.contains("[image: cat.png]"), "{input}");
        assert_eq!(input.matches("tide tables").count(), 2);
    }

    #[test]
    fn the_cli_runs_in_an_empty_folder_with_the_persons_prompt() {
        let mut test = Test::new();
        let id = test.send(None, Harness::Claude, "hi");
        test.answered(id);
        let args = test.written("args");
        let file = args
            .split("--system-prompt-file ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "Be brief.");
        let dir = test.store.run_dir().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    }
}
