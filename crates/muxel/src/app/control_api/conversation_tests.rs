//! Which conversation `status` names for an agent, and what a send pinned to one
//! does when the agent leaves it.

use super::super::popout_lifecycle_tests::with_app_drawing;
use super::super::{MuxelApp, claude_test_home};
use super::pending_input_tests::{add_terminal, agent_that_writes, poll_app};
use super::request_tests::{ask, ask_during};
use super::{Answer, ControlTurn, Hold, Pin, SUBMIT_DELAY_MS, SendInFlight};
use crate::control::Incoming;
use crate::session_binding;
use gpui::{AppContext as _, TestAppContext, WindowHandle};
use muxel_core::control::{Command, ErrorCode, Response};
use muxel_core::session_discovery::SessionProvider;
use muxel_core::tmux::Socket;
use muxel_core::{AgentPreset, Instance, RemoteLayout};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::windows::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

const A: &str = "01a1543c-9700-7000-8000-00000000000a";
const B: &str = "01a1543c-9700-7000-8000-00000000000b";
const C: &str = "01a1543c-9700-7000-8000-00000000000c";

thread_local! {
    /// What else happens during the next reads of a Claude's hook files, one
    /// change a read. The test's thread runs the app's background work too.
    static DURING_READS: RefCell<VecDeque<Box<dyn FnOnce()>>> =
        const { RefCell::new(VecDeque::new()) };
}

/// The files have been read, and muxel hasn't gone by them yet.
pub(super) fn during_read() {
    if let Some(change) = DURING_READS.with_borrow_mut(VecDeque::pop_front) {
        change();
    }
}

/// A pane over a program that echoes its input, which muxel takes for `program`
/// with `A` stored as its conversation.
#[derive(Clone)]
struct Agent {
    pane: Uuid,
    session: Arc<TerminalSession>,
    data: PathBuf,
}

fn echo(program: &str) -> CommandSpec {
    let more = ["/D", "/Q", "/C", "more"].map(String::from).to_vec();
    CommandSpec::program("cmd.exe", more).with_status_program(Some(program.into()))
}

/// ConPTY writes one title of its own as it starts. Later, it could replace one a
/// test writes.
fn let_its_first_title_by(cx: &mut TestAppContext, session: &TerminalSession) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while session.title().is_none() {
        assert!(Instant::now() < deadline, "the terminal wrote no title");
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(250));
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Agent {
    fn new(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, program: &str) -> Self {
        Self::over(cx, window, program, |spec| spec)
    }

    fn over(
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        program: &str,
        spec: impl FnOnce(CommandSpec) -> CommandSpec,
    ) -> Self {
        let (pane, session) = add_terminal(cx, window, spec(echo(program)));
        let_its_first_title_by(cx, &session);
        window
            .update(cx, |app, _, _| {
                // Discovery runs when a test wakes it, not when a file changes.
                app.provider_watches.insert(SessionProvider::Claude, None);
                app.session_discoveries
                    .set_watched(SessionProvider::Claude, true);
                app.terminal_launches.insert(pane, (Instant::now(), false));
                let instance = app.workspace.instance_mut(pane).unwrap();
                instance.program = Some(program.into());
                instance.session_id = Some(A.into());
                instance.session_started = true;
            })
            .unwrap();
        let data = muxel_store::data_dir().unwrap();
        std::fs::create_dir_all(data.join("home/.claude/projects/fixture")).unwrap();
        Self {
            pane,
            session,
            data,
        }
    }

    /// The agent in the same pane once its program was started again.
    fn restarted(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        program: &str,
    ) -> Self {
        let session = window
            .update(cx, |app, window, cx| {
                let launch = TerminalLaunch::spawn(echo(program), (80, 24)).unwrap();
                let view =
                    cx.new(|cx| TerminalView::new(launch, self.pane, Instant::now(), window, cx));
                let session = view.read(cx).session().clone();
                app.terminals.insert(self.pane, view);
                session
            })
            .unwrap();
        let_its_first_title_by(cx, &session);
        Self {
            session,
            ..self.clone()
        }
    }

    /// Codex's title for `thread`.
    fn title(&self, thread: &str) {
        self.session
            .process_probe_output(format!("\x1b]0;{thread} | Ready\x07").as_bytes());
    }

    /// Claude's `SessionStart` hook.
    fn hook(&self, source: &str, session_id: &str) {
        self.hook_in("home/.claude", source, session_id);
    }

    /// The same from a Claude that keeps its transcripts in `store`.
    fn hook_in(&self, store: &str, source: &str, session_id: &str) {
        let project = self.data.join(store).join("projects/fixture");
        let transcript = project.join(format!("{session_id}.jsonl"));
        if source == "resume" {
            // There already, unlike a new conversation's. muxel takes no record
            // of a `/resume` without it.
            std::fs::write(&transcript, "{}\n").unwrap();
        }
        let event = json!({
            "hook_event_name": "SessionStart",
            "source": source,
            "session_id": session_id,
            "cwd": project,
            "transcript_path": transcript,
        });
        session_binding::write_claude_binding_from_reader(
            &self.data,
            self.pane,
            event.to_string().as_bytes(),
        )
        .unwrap();
    }

    /// muxel learns which conversation the agent is in now: from Claude's hook
    /// record, or as it finds the thread Codex's title names.
    fn learn(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, session_id: &str) {
        window
            .update(cx, |app, _, cx| {
                if app.control_hook(self.pane, cx).is_some() {
                    app.session_discoveries
                        .wake(SessionProvider::Claude, self.pane);
                    app.sync_provider_session_ids(cx);
                } else {
                    app.workspace.instance_mut(self.pane).unwrap().session_id =
                        Some(session_id.into());
                }
            })
            .unwrap();
        cx.run_until_parked();
        // The stored id alone wouldn't show it: a record can name the same one.
        assert_eq!(
            session_binding::claude_hook_identity(&self.data, self.pane),
            Ok(None),
            "muxel left the hook's record where it was"
        );
        let stored = window
            .read_with(cx, |app, _| {
                app.workspace
                    .instance(self.pane)
                    .unwrap()
                    .session_id
                    .clone()
            })
            .unwrap();
        assert_eq!(stored.as_deref(), Some(session_id));
    }

    /// The agent says it's in `session_id`, in its own way.
    fn enter(&self, program: &str, session_id: &str) {
        match program {
            "codex" => self.title(session_id),
            _ => self.hook("clear", session_id),
        }
    }

    /// Every command whose reply describes the pane.
    fn described_by(&self) -> [Value; 4] {
        [
            json!({"cmd":"status","agent":self.pane}),
            json!({"cmd":"status"}),
            json!({"cmd":"panes"}),
            json!({"cmd":"show","agent":self.pane}),
        ]
    }

    /// The hook wrote its waiting record `age` ago.
    fn backdate_hook(&self, age: Duration) {
        let path = session_binding::claude_binding_path(&self.data, self.pane);
        let mut event: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let stamp = &mut event[session_binding::HOOK_STAMP_FIELD]["recorded_at_us"];
        *stamp = json!(stamp.as_u64().unwrap() - age.as_micros() as u64);
        std::fs::write(&path, event.to_string()).unwrap();
    }

    /// The pane in the reply to `command`.
    fn described(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        command: Value,
    ) -> Value {
        fn entry<'a>(value: &'a Value, pane: &Value) -> Option<&'a Value> {
            match value {
                Value::Object(fields) if fields.get("uuid") == Some(pane) => Some(value),
                Value::Object(fields) => fields.values().find_map(|value| entry(value, pane)),
                Value::Array(items) => items.iter().find_map(|value| entry(value, pane)),
                _ => None,
            }
        }
        let reply = ask(cx, window, 1, command);
        let pane = json!(self.pane);
        entry(&reply, &pane)
            .unwrap_or_else(|| panic!("no such pane: {reply}"))
            .clone()
    }

    /// The pane's `session_id` in the reply to `command`.
    fn session_id(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        command: Value,
    ) -> Value {
        self.described(cx, window, command)["session_id"].clone()
    }

    /// The pane's `session_id`, which every reply that describes it agrees on.
    /// `show` can leave it out beside what the agent said.
    fn reported(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Value {
        let [first, rest @ .., shown] = self
            .described_by()
            .map(|command| self.session_id(cx, window, command));
        for other in rest {
            assert_eq!(other, first);
        }
        assert!(shown == first || shown.is_null(), "{shown}, not {first}");
        first
    }

    /// The prompt and reply `show` gives, where each came from, and the
    /// `session_id` beside them.
    fn shown(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> [Value; 3] {
        let shown = ask(cx, window, 1, json!({"cmd":"show","agent":self.pane}));
        let shown = &shown["result"];
        let id = &shown["agent"]["session_id"];
        [&shown["last_prompt"], &shown["last_reply"], id].map(Value::clone)
    }

    /// A turn as the agent leaves it on its screen.
    fn draw_turn(&self, program: &str, prompt: &str, reply: &str) {
        let [user, agent] = match program {
            "codex" => ["›", "•"],
            _ => ["❯", "●"],
        };
        self.session.process_probe_output(
            format!("\x1b[2J\x1b[H{user} {prompt}\r\n\r\n{agent} {reply}\r\n").as_bytes(),
        );
    }

    /// `change` happens in the middle of the next read of Claude's hook files,
    /// or of the one after those already planned.
    fn during_next_read(
        &self,
        cx: &TestAppContext,
        window: WindowHandle<MuxelApp>,
        change: impl FnOnce(&Agent, &mut TestAppContext, WindowHandle<MuxelApp>) + 'static,
    ) {
        let (agent, mut cx) = (self.clone(), cx.clone());
        DURING_READS.with_borrow_mut(|changes| {
            changes.push_back(Box::new(move || change(&agent, &mut cx, window)));
        });
    }

    fn send(&self, session_id: &str) -> Value {
        json!({
            "cmd":"send","agent":self.pane,"text":"for this conversation","force":true,
            "session_id":session_id,
        })
    }

    /// [`Self::send`] as the app is handed it, without the socket in between.
    fn incoming(&self, session_id: &str, reply: Sender<Response>) -> Incoming {
        Incoming {
            dispatch_claimed: Default::default(),
            command: serde_json::from_value(self.send(session_id)).unwrap(),
            caller_instance_id: None,
            task_launch_hash: None,
            reply,
            written: None,
        }
    }

    /// A send pinned to `session_id` types nothing and gives `reason`, which is
    /// about the conversation or else about an agent muxel never confirms.
    fn refuses(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        session_id: &str,
        reason: &str,
    ) {
        let before = self.session.input_rev();
        let reply = ask(cx, window, 5, self.send(session_id));
        assert_eq!(self.session.input_rev(), before, "it typed: {reply}");
        let code = match reason {
            "conversation_changed" | "conversation_unconfirmed" => "session_mismatch",
            _ => "parameter_unsupported",
        };
        assert_eq!(reply["code"], code, "{reply}");
        assert_eq!(reply["reason"], reason, "{reply}");
        assert!(reply.get("pasted").is_none(), "{reply}");
    }

    fn accepts(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, session_id: &str) {
        let before = self.session.input_rev();
        let reply = ask(cx, window, 5, self.send(session_id));
        assert_eq!(reply["result"]["pasted"], true, "{reply}");
        assert_eq!(
            self.session.input_rev(),
            before + 2,
            "a paste and its Enter"
        );
    }
}

fn with_agent(program: &str, test: impl Fn(&mut TestAppContext, WindowHandle<MuxelApp>, Agent)) {
    with_app_drawing(false, |cx, window| {
        let _home = claude_test_home(Some(muxel_store::data_dir().unwrap().join("home")));
        let agent = Agent::new(cx, window, program);
        let session = agent.session.clone();
        test(cx, window, agent);
        session.kill();
        DURING_READS.with_borrow(|changes| assert!(changes.is_empty(), "a read is missing"));
    });
}

/// Put the agent in `A`, with muxel sure of it.
fn start(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, agent: &Agent, program: &str) {
    match program {
        "codex" => agent.title(A),
        _ => agent.hook("startup", A),
    }
    assert_eq!(agent.reported(cx, window), A);
}

#[test]
fn an_agent_is_in_the_conversation_it_names_not_the_one_muxel_stored() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            // Stored, but this launch has shown nothing yet. For Claude, that's
            // also how it stays when its hooks are turned off.
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            agent.refuses(cx, window, A, "conversation_unconfirmed");

            start(cx, window, &agent, program);
            agent.accepts(cx, window, A);
            agent.refuses(cx, window, B, "conversation_changed");

            // It says it's in B before muxel has learned what B is. That it has
            // left A can be read off Codex's title, but not yet off a record.
            agent.enter(program, B);
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            let left = match program {
                "codex" => "conversation_changed",
                _ => "conversation_unconfirmed",
            };
            agent.refuses(cx, window, A, left);
            agent.refuses(cx, window, B, "conversation_unconfirmed");

            agent.learn(cx, window, B);
            assert_eq!(agent.reported(cx, window), B, "{program}");
            agent.refuses(cx, window, A, "conversation_changed");
            agent.accepts(cx, window, B);
        });
    }
}

/// As it doesn't while Codex starts.
#[test]
fn a_codex_whose_title_names_no_thread_is_unconfirmed() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        agent.session.process_probe_output(b"\x1b]0;Codex\x07");
        assert_eq!(agent.reported(cx, window), Value::Null);
        agent.refuses(cx, window, A, "conversation_unconfirmed");
    });
}

/// `launch_id` holds through a change of conversation, which is why there's a
/// second guard. With both, either one stops the send.
#[test]
fn each_guard_refuses_whatever_the_other_says() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            let launch = agent.session.id;
            let guarded = |launch: Uuid, session_id: &str| {
                let mut send = agent.send(session_id);
                send["launch_id"] = json!(launch);
                send
            };
            let before = agent.session.input_rev();
            let replaced = ask(cx, window, 5, guarded(Uuid::new_v4(), A));
            assert_eq!(replaced["code"], "launch_mismatch", "{replaced}");
            assert!(replaced.get("reason").is_none(), "{replaced}");
            assert_eq!(agent.session.input_rev(), before);
            let sent = ask(cx, window, 5, guarded(launch, A));
            assert_eq!(sent["result"]["pasted"], true, "{sent}");

            agent.enter(program, B);
            agent.learn(cx, window, B);
            let before = agent.session.input_rev();
            let left = ask(cx, window, 5, guarded(launch, A));
            assert_eq!(left["reason"], "conversation_changed", "{left}");
            assert_eq!(agent.session.input_rev(), before);
            let mut unpinned = guarded(launch, A);
            unpinned["session_id"] = Value::Null;
            let sent = ask(cx, window, 2, unpinned);
            assert_eq!(sent["result"]["pasted"], true, "{sent}");
        });
    }
}

/// The checks as the request comes in passed. The agent changes conversation
/// before the text is typed.
#[test]
fn a_change_between_the_request_and_the_paste_types_nothing() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        let before = agent.session.input_rev();
        for learned in [false, true] {
            agent.title(A);
            agent.learn(cx, window, A);
            let typing = window
                .update(cx, |app, _, cx| {
                    let pin = Pin {
                        session_id: A.into(),
                        read: None,
                    };
                    let hold = Hold {
                        in_flight: SendInFlight::begin(agent.pane, true).unwrap(),
                        pin: Some(pin),
                    };
                    app.control_send(agent.pane, "text".into(), true, None, Some(hold), cx)
                })
                .unwrap()
                .expect("the send was refused in its own conversation");
            agent.title(B);
            if learned {
                agent.learn(cx, window, B);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            window
                .update(cx, |app, _, cx| {
                    let pressed = app.control_press(typing, None, None, cx);
                    cx.spawn(async move |_, _| tx.send(pressed.await).unwrap())
                        .detach();
                })
                .unwrap();
            cx.run_until_parked();
            let error = rx.try_recv().expect("it was typed").unwrap_err();
            assert_eq!(error.code, Some(ErrorCode::SessionMismatch));
            assert_eq!(error.reason.as_deref(), Some("conversation_changed"));
            assert_eq!(error.pasted, None);
            assert_eq!(agent.session.input_rev(), before);
        }
    });
    with_agent("claude", |cx, window, agent| {
        start(cx, window, &agent, "claude");
        // The files bear A out, and then muxel takes a record of B.
        agent.during_next_read(cx, window, |agent, cx, window| {
            agent.hook("clear", B);
            agent.learn(cx, window, B);
        });
        agent.refuses(cx, window, A, "conversation_changed");
    });
}

/// `/clear` twice in a row. Reading the first record, muxel can't confirm B yet.
/// By the time it goes by what it read it has taken that record, and the next
/// one is waiting.
#[test]
fn a_read_from_before_the_pane_moved_on_confirms_nothing() {
    with_agent("claude", |cx, window, agent| {
        start(cx, window, &agent, "claude");
        agent.hook("clear", B);
        agent.during_next_read(cx, window, |agent, cx, window| {
            agent.learn(cx, window, B);
            agent.hook("clear", C);
        });
        agent.refuses(cx, window, B, "conversation_unconfirmed");

        // With no other record waiting, reading again settles it.
        agent.during_next_read(cx, window, |agent, cx, window| {
            agent.learn(cx, window, C);
        });
        agent.accepts(cx, window, C);
    });
}

#[test]
fn a_pane_that_moves_on_during_every_read_is_unconfirmed() {
    with_agent("claude", |cx, window, agent| {
        start(cx, window, &agent, "claude");
        agent.hook("clear", B);
        for (taken, waiting) in [(B, Some(A)), (A, Some(B)), (B, None)] {
            agent.during_next_read(cx, window, move |agent, cx, window| {
                agent.learn(cx, window, taken);
                if let Some(waiting) = waiting {
                    agent.hook("clear", waiting);
                }
            });
        }
        agent.refuses(cx, window, B, "conversation_unconfirmed");
        // It's in B, and has stopped moving.
        agent.accepts(cx, window, B);
    });
}

/// The reply is put together off the UI thread, and Claude can leave meanwhile.
#[test]
fn a_reply_names_no_conversation_the_agent_left_while_it_was_put_together() {
    with_agent("claude", |cx, window, agent| {
        start(cx, window, &agent, "claude");
        for (command, next) in agent.described_by().into_iter().zip([B, A, B, A]) {
            agent.during_next_read(cx, window, move |agent, cx, window| {
                agent.hook("clear", next);
                agent.learn(cx, window, next);
            });
            let said = agent.session_id(cx, window, command.clone());
            assert_eq!(said, Value::Null, "{command}");
            assert_eq!(agent.reported(cx, window), next);
        }
    });
}

/// The same for a Codex, whose title says where it is without a file to read. The
/// screen and the question in `show` are from the conversation it was in then.
#[test]
fn show_names_no_conversation_beside_the_screen_of_the_one_before() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        let show = |cx: &mut TestAppContext| {
            let command = Command::Show {
                agent: agent.pane.to_string(),
                full: false,
            };
            let answer = window
                .update(cx, |app, _, cx| {
                    app.control_command(command, None, None, cx)
                })
                .unwrap();
            let Answer::Sessions(prepare) = answer else {
                panic!("show took no screen");
            };
            prepare()
        };
        let answered = |cx: &mut TestAppContext, sessions| {
            window
                .update(cx, |app, _, cx| app.answer_sessions(sessions, cx))
                .unwrap()["agent"]["session_id"]
                .clone()
        };
        let of_a = show(cx);
        agent.title(B);
        agent.learn(cx, window, B);
        assert_eq!(answered(cx, of_a), Value::Null);

        let of_b = show(cx);
        assert_eq!(answered(cx, of_b), B);
    });
}

/// What the agent said before a `/clear` stays on its screen. A script that answers
/// it there would have it typed into the conversation that began since.
#[test]
fn show_names_no_conversation_beside_text_from_an_earlier_one() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            agent.draw_turn(program, "fix the login bug", "It is fixed.");
            let said = |text: &str, source: &str| json!({"text": text, "source": source});
            let of_a = [
                said("fix the login bug", "screen"),
                said("It is fixed.", "screen"),
            ];
            let [prompt, reply, id] = agent.shown(cx, window);
            assert_eq!([prompt, reply], of_a, "{program}");
            assert_eq!(id, A, "{program}");

            agent.enter(program, B);
            agent.learn(cx, window, B);
            assert_eq!(agent.reported(cx, window), B, "{program}");
            let [prompt, reply, id] = agent.shown(cx, window);
            assert_eq!([prompt, reply], of_a, "{program}");
            assert_eq!(id, Value::Null, "{program}");

            // Claude's transcript of B has only what was said in B.
            if program == "claude" {
                let turn = [
                    json!({"type":"user","message":{"role":"user","content":"add a test"}}),
                    json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The test is there."}]}}),
                ];
                std::fs::write(
                    agent
                        .data
                        .join(format!("home/.claude/projects/fixture/{B}.jsonl")),
                    turn.map(|line| line.to_string()).join("\n"),
                )
                .unwrap();
                agent.draw_turn(program, "add a test", "The test is there.");
                let [prompt, reply, id] = agent.shown(cx, window);
                assert_eq!(prompt, said("add a test", "transcript"));
                assert_eq!(reply, said("The test is there.", "transcript"));
                assert_eq!(id, B);
            }
        });
    }
}

/// muxel still has the last prompt it sent to a pane once the pane was restarted.
/// An Enter pressed there begins a turn, and leaves that prompt the last one.
#[test]
fn show_names_no_conversation_beside_a_prompt_from_an_earlier_launch() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        agent.accepts(cx, window, A);
        let [prompt, _, id] = agent.shown(cx, window);
        assert_eq!(
            prompt,
            json!({"text":"for this conversation","source":"muxel"})
        );
        assert_eq!(id, A);

        let agent = agent.restarted(cx, window, "codex");
        agent.enter("codex", B);
        agent.learn(cx, window, B);
        let enter = json!({"cmd":"keys","agent":agent.pane,"keys":["enter"],"force":true});
        let pressed = ask(cx, window, 1, enter);
        assert_eq!(pressed["ok"], true, "{pressed}");
        assert_eq!(agent.reported(cx, window), B);
        let [still, _, id] = agent.shown(cx, window);
        assert_eq!(still, prompt);
        assert_eq!(id, Value::Null);
        agent.session.kill();
    });
}

/// A long turn takes the task from `ctl new --prompt` off the screen. It's still
/// this conversation's prompt, once the agent was seen to take it.
#[test]
fn show_names_the_conversation_beside_the_task_its_agent_was_opened_with() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        let turn = ControlTurn::startup("fix the login bug".into());
        let task = turn.startup.as_ref().unwrap().claim().unwrap();
        window
            .update(cx, |app, _, _| app.control_turns.insert(agent.pane, turn))
            .unwrap();
        let of_task = json!({"text":"fix the login bug","source":"muxel"});
        let [prompt, _, id] = agent.shown(cx, window);
        assert_eq!([prompt, id], [of_task.clone(), Value::Null]);

        task.argument_accepted(1, agent.session.id);
        let [prompt, _, id] = agent.shown(cx, window);
        assert_eq!([prompt, id], [of_task, json!(A)]);
    });
}

/// It's the same agent in a window of its own, and a send still reaches it.
#[test]
fn a_popped_out_agent_is_still_in_its_conversation() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            let status = json!({"cmd":"status","agent":agent.pane});
            let docked = agent.described(cx, window, status.clone())["launch_id"].clone();
            window
                .update(cx, |app, window, cx| {
                    app.pop_out_instance(agent.pane, window, cx)
                })
                .unwrap();
            cx.run_until_parked();
            assert!(
                window
                    .read_with(cx, |app, _| app.popouts.contains_key(&agent.pane))
                    .unwrap()
            );
            assert_eq!(agent.reported(cx, window), A, "{program}");
            assert_eq!(
                agent.described(cx, window, status)["launch_id"],
                docked,
                "{program}"
            );
            agent.accepts(cx, window, A);
        });
    }
}

/// muxel may have been unable to delete it. This launch's hook could be turned
/// off, and then a `/clear` would go unseen.
#[test]
fn a_record_from_an_earlier_launch_does_not_prove_that_this_ones_hook_runs() {
    with_agent("claude", |cx, window, agent| {
        agent.hook("resume", A);
        agent.backdate_hook(Duration::from_secs(3600));
        agent.learn(cx, window, A);
        assert_eq!(agent.reported(cx, window), Value::Null);
        agent.refuses(cx, window, A, "conversation_unconfirmed");

        // One of its own does.
        agent.hook("resume", A);
        agent.learn(cx, window, A);
        assert_eq!(agent.reported(cx, window), A);
    });
}

/// Another muxel sharing the project's layout can store another conversation
/// for the pane, whose agent runs on in its own.
#[test]
fn a_conversation_taken_from_a_peer_is_not_confirmed() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            agent.enter(program, B);
            agent.learn(cx, window, B);
            assert_eq!(agent.reported(cx, window), B, "{program}");
            window
                .update(cx, |app, window, cx| {
                    let pid = app.workspace.instance(agent.pane).unwrap().project_id;
                    let project = app.workspace.project(pid).unwrap();
                    let newer = project.layout_updated_at.unwrap_or(0) + 1;
                    let mut peer = RemoteLayout::capture(project, &app.workspace, newer);
                    let pane = peer.instances.iter_mut().find(|i| i.id == agent.pane);
                    pane.unwrap().session_id = Some(A.into());
                    app.adopt_peer_layout(pid, peer, window, cx);
                    let stored = app.workspace.instance(agent.pane).unwrap();
                    assert_eq!(stored.session_id.as_deref(), Some(A));
                })
                .unwrap();
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            let reason = match program {
                "codex" => "conversation_changed",
                _ => "conversation_unconfirmed",
            };
            agent.refuses(cx, window, A, reason);
        });
    }
}

/// The hook's files can take a while to read. Meanwhile muxel can be told to quit,
/// or the reply can become one that nothing would deliver.
#[test]
fn a_send_that_can_no_longer_be_answered_types_nothing_once_the_hook_has_been_read() {
    with_agent("claude", |cx, window, agent| {
        start(cx, window, &agent, "claude");
        for quitting in [false, true] {
            let before = agent.session.input_rev();
            let (reply, answer) = std::sync::mpsc::channel();
            let (finished, written) = async_channel::bounded(1);
            agent.during_next_read(cx, window, move |_, cx, window| {
                if !quitting {
                    // The reply timed out, and the script was told so.
                    drop(finished);
                    return;
                }
                window
                    .update(cx, |app, _, _| {
                        app.pending_inputs.depart();
                        // The restart is called off. What it interrupted stays so.
                        app.pending_inputs.resume();
                    })
                    .unwrap();
                drop(finished);
            });
            let incoming = Incoming {
                written: Some(written),
                ..agent.incoming(A, reply)
            };
            window
                .update(cx, |app, _, cx| app.answer_control(incoming, cx))
                .unwrap();
            cx.run_until_parked();
            cx.executor()
                .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
            assert_eq!(agent.session.input_rev(), before, "quitting: {quitting}");
            let answered = answer.try_recv().ok().map(|reply| json!(reply));
            if quitting {
                let answered = answered.expect("no answer");
                assert_eq!(answered["code"], "departing", "{answered}");
            } else {
                assert_eq!(answered, None);
            }
        }
        agent.accepts(cx, window, A);
    });
}

/// A Claude pane, kept in tmux or not, and the command that launches it.
fn claude_launch(
    app: &mut MuxelApp,
    project: Uuid,
    tmux: bool,
    before: impl FnOnce(Uuid),
) -> (Uuid, String) {
    let mut claude = Instance::from_preset(project, &AgentPreset::claude());
    let pane = claude.id;
    if tmux {
        claude.tmux_session = Some("fixture".into());
        // muxel starts no server for a named socket.
        claude.tmux_socket = Some(Socket::Named(format!("fixture-{pane}")));
    }
    app.workspace.add_instance(claude);
    before(pane);
    let (spec, _) = app.command_for(pane, None).unwrap();
    (pane, spec.args.join(" "))
}

/// A Claude kept in tmux can't be confirmed, and an old tmux doesn't give it the
/// pane's id, so there a hook run at startup would only fail.
#[test]
fn only_a_claude_muxel_runs_directly_notes_its_start() {
    with_agent("claude", |cx, window, agent| {
        let settings = session_binding::claude_binding_dir(&agent.data).join("settings");
        window
            .update(cx, |app, _, _| {
                let project = app.workspace.instance(agent.pane).unwrap().project_id;
                for tmux in [false, true] {
                    let (_, command) = claude_launch(app, project, tmux, |_| {});
                    let given = std::fs::read_dir(&settings)
                        .unwrap()
                        .map(|entry| entry.unwrap())
                        .find(|entry| command.contains(entry.file_name().to_str().unwrap()))
                        .unwrap_or_else(|| panic!("no hook settings in {command}"));
                    let given: Value =
                        serde_json::from_slice(&std::fs::read(given.path()).unwrap()).unwrap();
                    let matcher = given["hooks"]["SessionStart"][0]["matcher"].as_str();
                    let sources: Vec<&str> = matcher.unwrap().split('|').collect();
                    assert_eq!(sources.contains(&"startup"), !tmux, "{sources:?}");
                    assert!(sources.contains(&"clear"), "{sources:?}");
                }
            })
            .unwrap();
    });
}

/// The note is told from the next launch's own by the time it was written, which
/// a clock set back in between would turn around.
#[test]
fn a_launch_removes_the_startup_note_of_the_one_before() {
    with_agent("claude", |cx, window, agent| {
        window
            .update(cx, |app, _, _| {
                let project = app.workspace.instance(agent.pane).unwrap().project_id;
                let noted = |pane| {
                    let clock_set_back = SystemTime::UNIX_EPOCH;
                    session_binding::claude_hook_confirms(
                        &agent.data,
                        pane,
                        A,
                        clock_set_back,
                        None,
                    )
                    .unwrap()
                };
                let (pane, _) = claude_launch(app, project, false, |pane| {
                    let before = Agent {
                        pane,
                        ..agent.clone()
                    };
                    before.hook("startup", A);
                    assert!(noted(pane));
                });
                assert!(!noted(pane));
            })
            .unwrap();
    });
}

/// Write `session_id`'s transcript in `project`: a message, and where Claude `moved`
/// the conversation to B, if it did.
fn write_transcript(project: &Path, session_id: &str, moved: Option<SystemTime>) -> PathBuf {
    let path = project.join(format!("{session_id}.jsonl"));
    let mut lines = json!({"type":"user","sessionId":session_id}).to_string();
    if let Some(at) = moved {
        let at = chrono::DateTime::<chrono::Utc>::from(at).to_rfc3339();
        let line = json!({
            "type":"continued-in","timestamp":at,
            "sessionId":session_id,"continuedInSessionId":B,
        });
        lines += &format!("\n{line}");
    }
    std::fs::create_dir_all(project).unwrap();
    std::fs::write(&path, lines + "\n").unwrap();
    path
}

/// Claude moves a conversation to a background session without a word to its hook.
/// Only the old transcript says so, and the pane follows a little later.
#[test]
fn a_claude_that_took_its_conversation_to_the_background_gets_no_pinned_send() {
    with_agent("claude", |cx, window, agent| {
        let project = agent.data.join("home/.claude/projects/fixture");
        let write = move |session_id: &str, moved: Option<SystemTime>| {
            write_transcript(&project, session_id, moved)
        };
        let saved = write(A, None);
        write(B, None);
        window
            .update(cx, |app, _, _| {
                app.workspace.instance_mut(agent.pane).unwrap().session_path = Some(saved);
            })
            .unwrap();
        start(cx, window, &agent, "claude");
        agent.accepts(cx, window, A);

        // As the text goes in: Enter would send it off in B.
        let before = agent.session.input_rev();
        let move_it = write.clone();
        agent.during_next_read(cx, window, move |_, _, _| {
            move_it(A, Some(SystemTime::now()));
        });
        let withheld = ask(cx, window, 5, agent.send(A));
        assert_eq!(agent.session.input_rev(), before + 1, "Enter: {withheld}");
        assert_eq!(withheld["code"], "session_mismatch", "{withheld}");
        assert_eq!(withheld["pasted"], true, "{withheld}");

        // muxel still has A for the pane, then B.
        for learned in [false, true] {
            if learned {
                agent.learn(cx, window, B);
            }
            assert_eq!(agent.reported(cx, window), Value::Null, "{learned}");
            for session_id in [A, B] {
                agent.refuses(cx, window, session_id, "conversation_unconfirmed");
            }
        }

        // Someone went back to A, whose transcript still ends as it did.
        let moved = SystemTime::now();
        std::thread::sleep(Duration::from_millis(5));
        agent.hook("resume", A);
        write(A, Some(moved));
        agent.learn(cx, window, A);
        assert_eq!(agent.reported(cx, window), A);
        agent.accepts(cx, window, A);
    });
}

/// The same when the transcript isn't where muxel has it saved. A `/cd` takes it to
/// another project's folder, and with `CLAUDE_CONFIG_DIR` it's in another store. A
/// copy restored to the old place says nothing about the other one. No transcript at
/// all is a conversation that hasn't had a message, which can't move.
#[test]
fn a_pinned_send_reads_every_transcript_of_its_conversation() {
    for (store, restored) in [
        ("home/.claude", false),
        ("configured", false),
        ("home/.claude", true),
        ("configured", true),
    ] {
        with_agent("claude", |cx, window, agent| {
            agent.hook_in(store, "startup", A);
            agent.accepts(cx, window, A);

            let projects = agent.data.join(store).join("projects");
            let saved = write_transcript(&projects.join("fixture"), A, None);
            window
                .update(cx, |app, _, _| {
                    let instance = app.workspace.instance_mut(agent.pane).unwrap();
                    instance.session_path = Some(saved.clone());
                })
                .unwrap();
            agent.accepts(cx, window, A);
            std::fs::remove_file(&saved).unwrap();
            let moved = projects.join("moved");
            write_transcript(&moved, A, None);
            if restored {
                write_transcript(&projects.join("fixture"), A, None);
            }
            agent.accepts(cx, window, A);

            let before = agent.session.input_rev();
            agent.during_next_read(cx, window, move |_, _, _| {
                write_transcript(&moved, A, Some(SystemTime::now()));
            });
            let withheld = ask(cx, window, 5, agent.send(A));
            let typed = agent.session.input_rev() - before;
            assert_eq!(typed, 1, "Enter, {store}, restored: {restored}: {withheld}");
            assert_eq!(withheld["pasted"], true, "{withheld}");
            agent.refuses(cx, window, A, "conversation_unconfirmed");
        });
    }
}

/// The text may be in the agent's box, so the reply can't read as a plain refusal.
#[test]
fn a_change_between_the_paste_and_enter_withholds_enter() {
    // Leaving for B, and leaving and coming back: the paste may be in B's box.
    for (program, visits) in [
        ("codex", &[B][..]),
        ("codex", &[B, A]),
        ("claude", &[B]),
        ("claude", &[B, A]),
    ] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            let before = agent.session.input_rev();
            let left = Cell::new(false);
            let reply = ask_during(cx, window, 5, agent.send(A), |_| {
                if agent.session.input_rev() == before + 1 && !left.replace(true) {
                    for visit in visits {
                        agent.enter(program, visit);
                    }
                }
            });
            assert!(left.get(), "nothing was pasted: {reply}");
            assert_eq!(agent.session.input_rev(), before + 1, "Enter: {reply}");
            assert_eq!(reply["code"], "session_mismatch", "{program}: {reply}");
            assert_eq!(reply["reason"], "conversation_changed", "{reply}");
            assert_eq!(reply["pasted"], true, "{reply}");
            assert!(reply["error"].as_str().unwrap().contains("`screen`"));
        });
    }
}

/// A pane without focus parses its output up to 250 ms late, so the new title can
/// be waiting there when Enter is due.
#[test]
fn a_change_the_pane_has_not_read_yet_withholds_enter() {
    with_app_drawing(false, |cx, window| {
        let (spec, folder) =
            agent_that_writes("codex", "ready\r\n", &format!("\x1b]0;{B} | Ready\x07"));
        let agent = Agent::over(cx, window, "codex", |_| spec);
        start(cx, window, &agent, "codex");
        let pasted = agent.session.input_rev() + 1;
        let mut changed = false;
        let reply = ask_during(cx, window, 5, agent.send(A), |cx| {
            if agent.session.input_rev() != pasted || changed {
                return;
            }
            changed = true;
            cx.executor()
                .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS - 50));
            std::fs::write(folder.join("ask"), "").unwrap();
            poll_app(cx, |_| agent.session.output_unparsed());
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(agent.session.title_in_conversation(A), Some(true));
            cx.executor().advance_clock(Duration::from_millis(50));
        });
        assert!(changed, "nothing was pasted: {reply}");
        assert_eq!(agent.session.input_rev(), pasted, "Enter: {reply}");
        assert_eq!(reply["reason"], "conversation_changed", "{reply}");
        assert_eq!(reply["pasted"], true, "{reply}");
        agent.session.kill();
    });
}

/// The same title can be waiting there as the send comes in. Pasted, the text would
/// stay in the new conversation's box, and the next send would submit it.
#[test]
fn a_change_the_pane_has_not_read_yet_stops_the_paste() {
    with_app_drawing(false, |cx, window| {
        let (spec, folder) =
            agent_that_writes("codex", "ready\r\n", &format!("\x1b]0;{B} | Ready\x07"));
        let agent = Agent::over(cx, window, "codex", |_| spec);
        start(cx, window, &agent, "codex");
        std::fs::write(folder.join("ask"), "").unwrap();
        poll_app(cx, |_| agent.session.output_unparsed());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(agent.session.title_in_conversation(A), Some(true));

        // Handed over as it is: waiting for a socket would give the pane the time.
        let before = agent.session.input_rev();
        let (reply, answer) = std::sync::mpsc::channel();
        window
            .update(cx, |app, _, cx| {
                app.answer_control(agent.incoming(A, reply), cx)
            })
            .unwrap();
        let mut answered = None;
        poll_app(cx, |cx| {
            cx.executor().advance_clock(Duration::from_millis(25));
            answered = answer.try_recv().ok().map(|reply| json!(reply));
            answered.is_some()
        });
        let answered = answered.unwrap();
        assert_eq!(agent.session.input_rev(), before, "it typed: {answered}");
        assert_eq!(answered["reason"], "conversation_changed", "{answered}");
        assert!(answered.get("pasted").is_none(), "{answered}");
        agent.session.kill();
    });
}

/// Trying again would never help, so the reply doesn't read as "not yet".
#[test]
fn an_agent_whose_change_of_conversation_would_go_unseen_refuses_every_pinned_send() {
    // An agent that never says it has changed conversation, and a shell.
    for program in ["gemini", "cmd.exe"] {
        with_agent(program, |cx, window, agent| {
            agent.title(A);
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            agent.refuses(cx, window, A, "unsupported_agent");
        });
    }
    // Confirmed in A, but for one thing about how the pane was launched.
    for (program, launched, reason) in [
        ("codex", "on another host", "remote_project"),
        ("codex", "as a literal command", "unsupported_agent"),
        ("claude", "with its own settings", "own_settings"),
    ] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            window
                .update(cx, |app, _, _| {
                    let instance = app.workspace.instance_mut(agent.pane).unwrap();
                    let project = instance.project_id;
                    match launched {
                        "as a literal command" => instance.literal_argv = true,
                        "with its own settings" => {
                            instance.args = vec!["--settings".into(), "mine.json".into()];
                        }
                        _ => {
                            app.workspace.project_mut(project).unwrap().remote =
                                Some(muxel_core::RemoteRef {
                                    host_id: Uuid::new_v4(),
                                    remote_root: "/srv/fixture".into(),
                                });
                        }
                    }
                })
                .unwrap();
            assert_eq!(agent.reported(cx, window), Value::Null, "{launched}");
            agent.refuses(cx, window, A, reason);
        });
    }
}

#[test]
fn an_agent_kept_in_tmux_refuses_a_pinned_send() {
    with_app_drawing(false, |cx, window| {
        let route = TmuxInputRoute::new("muxel_fixture", true, |args, _| {
            let stdout = match args[0].as_str() {
                "list-panes" => "muxel_fixture:%7:1::3.4\n",
                "display-message" => "%7\n",
                _ => "",
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            })
        });
        let agent = Agent::over(cx, window, "codex", |spec| spec.with_tmux_input(route));
        agent.title(A);
        assert_eq!(agent.reported(cx, window), Value::Null);
        let before = agent.session.input_rev();
        let reply = ask(cx, window, 5, agent.send(A));
        assert_eq!(reply["code"], "parameter_unsupported", "{reply}");
        assert_eq!(reply["reason"], "tmux_delivery", "{reply}");
        assert_eq!(agent.session.input_rev(), before);
        agent.session.kill();
    });
}
