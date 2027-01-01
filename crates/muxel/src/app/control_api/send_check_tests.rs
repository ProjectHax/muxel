//! What an unforced send does, and `status` says it would, when the agent's input box
//! isn't on its screen or text is already in it.

use super::super::MuxelApp;
use super::super::popout_lifecycle_tests::with_app_drawing;
use super::super::workflows_host::WorkflowResult;
use super::SUBMIT_DELAY_MS;
use super::pending_input_tests::{self, add_shell, add_terminal, answered, poll_app};
use super::request_tests::{ask, ask_during};
use crate::workflow_engine::{Delivery, Host as _, Ticket};
use gpui::{TestAppContext, WindowHandle};
use muxel_core::control::{Command, ErrorCode};
use muxel_core::workflow::run::{DeliveryFailure, RunWorktree};
use muxel_terminal::{AgentStatus, CommandSpec, InputBox, TerminalSession};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A pane over a program that shows and reads nothing, which muxel takes for
/// `program`.
struct Agent {
    program: &'static str,
    pane: Uuid,
    session: Arc<TerminalSession>,
}

fn with_agents(test: impl Fn(&mut TestAppContext, WindowHandle<MuxelApp>, Agent)) {
    for program in ["claude", "codex"] {
        with_agent(program, true, &test);
    }
}

/// Without `by_muxel`, somebody started the agent in a shell.
fn with_agent(
    program: &'static str,
    by_muxel: bool,
    test: impl Fn(&mut TestAppContext, WindowHandle<MuxelApp>, Agent),
) {
    with_app_drawing(false, |cx, window| {
        let wait = ["/D", "/Q", "/C", "title agent& ping -n 120 127.0.0.1 >nul"];
        let spec = CommandSpec::program("cmd.exe", wait.map(String::from).to_vec())
            .with_status_program(by_muxel.then(|| program.into()));
        let (pane, session) = add_terminal(cx, window, spec);
        // ConPTY passes on the title above and clears the screen as it does.
        // Let both by, so that they can't replace what the test draws.
        poll_app(cx, |cx| {
            cx.executor().advance_clock(Duration::from_millis(250));
            session.title().is_some()
        });
        // cmd starts ping right after the title. Killed at that moment, ping can outlive
        // the pane's console.
        std::thread::sleep(Duration::from_millis(100));
        window
            .update(cx, |app, _, _| {
                if by_muxel {
                    app.workspace.instance_mut(pane).unwrap().program = Some(program.into());
                }
            })
            .unwrap();
        let agent = Agent {
            program,
            pane,
            session: session.clone(),
        };
        test(cx, window, agent);
        session.kill();
    });
}

impl Agent {
    /// An unforced send to it.
    fn command(&self) -> Command {
        Command::Send {
            agent: self.pane.to_string(),
            text: "a prompt".into(),
            force: false,
            launch_id: None,
            session_id: None,
        }
    }

    /// The agent at rest, with `screen` on it and the cursor at `(row, column)`.
    fn draw(&self, screen: &str, (row, column): (usize, usize)) {
        let title = match self.program {
            "codex" => "demo | Ready",
            _ => "✳ demo",
        };
        let screen = screen.replace('\n', "\r\n");
        self.session.process_probe_output(
            format!(
                "\x1b]0;{title}\x07\x1b[?2004h\x1b[?25h\x1b[2J\x1b[H{screen}\x1b[{row};{column}H"
            )
            .as_bytes(),
        );
    }

    fn claude_busy(&self, input: &str) {
        let rule = "─".repeat(40);
        self.draw(
            &format!("{rule}\n❯ {input}\n{rule}\n  ⏵⏵ auto mode on · esc to interrupt"),
            (2, 3 + input.len()),
        );
    }

    /// The agent's input box with `input` in it.
    fn draw_box(&self, input: &str) {
        let rule = "─".repeat(40);
        // Codex shows its suggestion while the box is empty.
        let hint = match input {
            "" => "\x1b[2mAsk Codex to do anything\x1b[22m",
            _ => "",
        };
        let (row, screen) = match self.program {
            "codex" => (
                1,
                format!("› {input}{hint}\n\n  GPT-6.1-Sol low · Context 100% left"),
            ),
            _ => (2, format!("{rule}\n❯ {input}\n{rule}\n  ? for shortcuts")),
        };
        self.draw(&screen, (row, 3 + input.len()));
    }

    /// A menu instead of the input box, with the cursor hidden.
    fn open_menu(&self) {
        let menu = match self.program {
            "codex" => {
                "  Where should the new conversation run?\n\n› 1. Use current Git worktree\n  2. Create new Git worktree\n\n  enter select · esc back"
            }
            _ => {
                "   Select model\n\n     1.  Default (recommended)\n   ❯ 2.  Opus 5.5\n\n   Enter to set as default · Esc to cancel"
            }
        };
        self.draw(&format!("{menu}\x1b[?25l"), (1, 1));
    }

    /// Have the pane read the agent's status, as it does with output of the agent, but
    /// at most every 50 ms.
    fn read_status(&self, cx: &mut TestAppContext) {
        std::thread::sleep(Duration::from_millis(60));
        self.session.clear_bell();
        cx.run_until_parked();
    }

    /// Send a prompt, running `after_paste` between its paste and its Enter.
    fn send(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        force: bool,
        after_paste: impl FnOnce(&mut TestAppContext),
    ) -> Value {
        let before = self.session.input_rev();
        let send = json!({"cmd":"send","agent":self.pane,"text":"a prompt","force":force});
        let mut after_paste = Some(after_paste);
        ask_during(cx, window, 1, send, |cx| {
            if self.session.input_rev() != before
                && let Some(after_paste) = after_paste.take()
            {
                after_paste(cx);
            }
        })
    }

    /// What `status` says a send would get.
    fn check(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Value {
        let status = ask(cx, window, 1, json!({"cmd":"status","agent":self.pane}));
        status["result"]["send"].clone()
    }

    /// An unforced send types nothing, for `code` and `reason`.
    fn refuses(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        code: &str,
        reason: &str,
    ) {
        let before = self.session.input_rev();
        assert_eq!(
            self.check(cx, window),
            json!({"admitted": false, "code": code, "reason": reason}),
            "{}",
            self.program
        );
        let reply = self.send(cx, window, false, |_| ());
        assert_eq!(self.session.input_rev(), before, "it typed: {reply}");
        assert_eq!(reply["code"], code, "{}: {reply}", self.program);
        assert_eq!(reply["reason"], reason, "{reply}");
        assert!(reply.get("pasted").is_none(), "{reply}");
    }

    /// Send a prompt whose Enter is withheld, because a key goes in after the paste.
    fn leave_a_prompt(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        self.draw_box("");
        let typed_meanwhile = |_: &mut TestAppContext| self.session.write_user_input(b"\x1b");
        let withheld = self.send(cx, window, false, typed_meanwhile);
        assert_eq!(withheld["code"], "input_changed", "{withheld}");
        assert_eq!(withheld["pasted"], true, "{withheld}");
    }

    /// Have a workflow type its fix into the pane, as a run does.
    fn type_fix(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        let ticket = Ticket {
            workflow: Uuid::new_v4(),
            run: Uuid::new_v4(),
        };
        window
            .update(cx, |app, window, cx| {
                app.with_workflow_engine(window, cx, |_, host, _| {
                    host.send_fix(ticket, self.pane, "Fix what the review found.".into());
                })
                .unwrap();
            })
            .unwrap();
    }

    fn accepts(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        assert_eq!(
            self.check(cx, window),
            json!({"admitted": true}),
            "{}",
            self.program
        );
        let reply = self.send(cx, window, false, |_| ());
        assert_eq!(reply["result"]["pasted"], true, "{}: {reply}", self.program);
    }
}

/// What the run is told of the fix.
fn fix_delivery(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Delivery {
    poll_app(cx, |cx| {
        cx.executor().advance_clock(Duration::from_millis(25));
        let told = window.read_with(cx, |app, _| !app.workflow_inbox.is_empty());
        told.unwrap()
    });
    window
        .update(cx, |app, _, _| {
            match std::mem::take(&mut app.workflow_inbox).as_slice() {
                [WorkflowResult::Delivery { delivery, .. }] => delivery.clone(),
                other => panic!("{} results", other.len()),
            }
        })
        .unwrap()
}

/// Its Enter would submit the user's half sentence with the script's prompt.
#[test]
fn a_prompt_is_not_added_to_a_half_typed_message() {
    with_agents(|cx, window, agent| {
        agent.session.write_user_input(b"half a message");
        agent.draw_box("half a message");
        agent.refuses(cx, window, "draft_present", "typed_text");

        let forced = agent.send(cx, window, true, |_| ());
        assert_eq!(forced["result"]["pasted"], true, "{forced}");
    });
}

/// In a shell muxel doesn't know which agent somebody started there.
#[test]
fn a_box_is_read_wherever_its_agent_was_started() {
    for (program, by_muxel) in [
        ("claude", true),
        ("codex", true),
        ("claude", false),
        ("codex", false),
    ] {
        with_agent(program, by_muxel, |cx, window, agent| {
            let read = |cx: &mut TestAppContext| {
                window
                    .update(cx, |app, _, cx| {
                        app.terminal_view(agent.pane).unwrap().read(cx).input_box()
                    })
                    .unwrap()
            };
            agent.draw_box("half a message");
            let text = Some(InputBox::Text("half a message".into()));
            assert_eq!(read(cx), text, "{}", agent.program);
            agent.draw_box("");
            assert_eq!(read(cx), Some(InputBox::Empty), "{}", agent.program);
            agent.open_menu();
            assert_eq!(read(cx), None, "{}", agent.program);
            agent.draw("PS C:\\work> dir", (1, 16));
            assert_eq!(read(cx), None, "{}", agent.program);
            // A shell's own prompt can look like that of a Codex with nothing under it.
            agent.draw("› dir", (1, 6));
            let takes_enter = window
                .update(cx, |app, _, cx| {
                    let view = app.terminal_view(agent.pane).unwrap().read(cx);
                    view.takes_enter("dir")
                })
                .unwrap();
            let codex = by_muxel && agent.program == "codex";
            assert_eq!(takes_enter, codex, "{}", agent.program);
        });
    }
}

/// The next version of an agent can ask something in a way muxel has never seen.
#[test]
fn a_send_does_not_type_where_muxel_sees_no_input_box() {
    with_agents(|cx, window, agent| {
        agent.draw("something of the user's own\n\n> ", (3, 3));
        agent.refuses(cx, window, "blocked", "prompt_hidden");

        let forced = agent.send(cx, window, true, |_| ());
        assert_eq!(forced["result"]["pasted"], true, "{forced}");
    });
}

/// The box may not show the key yet. That passes by itself, so the send waits for it.
#[test]
fn a_send_right_after_a_key_goes_in_once_the_box_shows_it() {
    with_agent("claude", true, |cx, window, agent| {
        agent.draw_box("");
        agent.session.write_user_input(b"\x1b[A");
        let before = agent.session.input_rev();
        assert_eq!(agent.check(cx, window)["reason"], "recent_input");
        let pressed = Instant::now();
        let _reply = pending_input_tests::ask(cx, window, agent.command());
        while agent.session.input_rev() == before {
            assert!(
                pressed.elapsed() < Duration::from_secs(10),
                "nothing went in"
            );
            std::thread::sleep(Duration::from_millis(100));
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
        assert!(pressed.elapsed() >= Duration::from_secs(3), "too early");
    });
}

/// An agent can hide its cursor for a moment while it draws.
#[test]
fn a_send_waits_a_moment_for_the_input_box() {
    with_agents(|cx, window, agent| {
        let step = |cx: &mut TestAppContext, times| {
            for _ in 0..times {
                cx.executor().advance_clock(Duration::from_millis(25));
                cx.run_until_parked();
            }
        };
        let hide_cursor = || agent.session.process_probe_output(b"\x1b[?25l");
        agent.draw_box("");
        hide_cursor();
        let before = agent.session.input_rev();
        let _reply = pending_input_tests::ask(cx, window, agent.command());
        step(cx, 10);
        assert_eq!(agent.session.input_rev(), before, "{}", agent.program);
        agent.draw_box("");
        step(cx, 2);
        assert_ne!(agent.session.input_rev(), before, "{}", agent.program);

        hide_cursor();
        step(cx, SUBMIT_DELAY_MS / 25 + 10);
        assert!(!agent.session.has_submitted_turn(), "{}", agent.program);
        agent.draw_box("a prompt");
        step(cx, 2);
        assert!(agent.session.has_submitted_turn(), "{}", agent.program);
    });
}

fn with_codex_rollout(
    test: impl Fn(&mut TestAppContext, WindowHandle<MuxelApp>, &Agent, &std::path::Path, &str),
) {
    use std::fs;
    with_agent("codex", true, |cx, window, agent| {
        let home = muxel_store::data_dir().unwrap().join("home");
        let _home = super::super::claude_test_home(Some(home.clone()));
        let now = chrono::Utc::now();
        let day = home
            .join(".codex/sessions")
            .join(now.format("%Y/%m/%d").to_string());
        fs::create_dir_all(&day).unwrap();
        let parent = Uuid::new_v4().to_string();
        let child =
            Uuid::from_u128(((now.timestamp_millis() as u128) << 80) | 0x7000_8000_0000_0000_0001);
        let header =
            json!({"type":"session_meta","payload":{"id":child,"parent_thread_id":parent}});
        let started = json!({"timestamp":now.to_rfc3339(),"type":"event_msg","payload":{"type":"task_started","turn_id":"helper"}});
        let rollout = day.join(format!("rollout-{child}.jsonl"));
        let path = day.join(format!("rollout-{parent}.jsonl"));
        fs::write(&path, "{}\n").unwrap();
        agent.draw_box("");
        window
            .update(cx, |app, _, _| {
                let pane = app.workspace.instance_mut(agent.pane).unwrap();
                pane.session_id = Some(parent);
                pane.session_path = Some(path);
            })
            .unwrap();
        test(
            cx,
            window,
            &agent,
            &rollout,
            &format!("{header}\n{started}\n"),
        );
    });
}

// The fixture turns off the status timer. Give the reader another tick in
// case the first poll used its time slice on directory discovery.
pub(super) fn poll_codex(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    for _ in 0..2 {
        window
            .update(cx, |app, _, cx| app.refresh_status(cx))
            .unwrap();
        cx.run_until_parked();
    }
}

#[test]
fn codex_background_child_keeps_the_finished_parent_working() {
    with_codex_rollout(|cx, window, agent, path, started| {
        std::fs::write(path, started).unwrap();
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=working\x07");
        agent.read_status(cx);
        poll_codex(cx, window);
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=done\x07");
        agent.read_status(cx);

        let check = |cx: &mut TestAppContext| {
            let held = window
                .read_with(cx, |app, cx| {
                    app.terminals[&agent.pane].read(cx).runtime_snapshot()
                })
                .unwrap();
            assert_eq!(held.status, AgentStatus::Working);
            assert!(held.attributable);
            assert!(held.background.is_some_and(|work| work.subagents));
        };
        check(cx);
        // An incomplete end, an empty file and a failed read cannot retire known work.
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"helper"}});
        std::fs::write(path, format!("{started}{end}")).unwrap();
        poll_codex(cx, window);
        check(cx);
        std::fs::write(path, "").unwrap();
        poll_codex(cx, window);
        check(cx);
        std::fs::remove_file(path).unwrap();
        poll_codex(cx, window);
        check(cx);
    });
}

#[test]
fn codex_background_short_turn_during_catch_up_rings_once() {
    use super::super::{NotifKind, StatusSample, apply_status_sample};
    with_codex_rollout(|cx, window, agent, path, started| {
        let mut seen = None;
        let mut tick = |cx: &mut TestAppContext| {
            let runtime = window
                .read_with(cx, |app, cx| {
                    app.terminals[&agent.pane].read(cx).runtime_snapshot()
                })
                .unwrap();
            assert_eq!(runtime.status, AgentStatus::Done);
            assert!(runtime.attributable);
            assert_eq!(runtime.background, None);
            let sample = StatusSample::from_runtime(
                runtime,
                agent.session.binding_revision(),
                runtime.status,
                false,
                false,
            );
            apply_status_sample(&mut seen, None, sample, 100).notify
        };
        let short = b"\x1b]7501;state=working\x07\x1b]7501;state=done\x07";
        agent.session.process_probe_output(short);
        agent.read_status(cx);
        assert_eq!(tick(cx), Some(NotifKind::Done));

        // Leave a start record without its newline. The entire next turn
        // runs between samples, so only the completion revision can ring.
        std::fs::write(path, started.trim_end()).unwrap();
        poll_codex(cx, window);
        agent.session.process_probe_output(short);
        agent.read_status(cx);
        assert_eq!(tick(cx), Some(NotifKind::Done));
        assert_eq!(tick(cx), None);

        // Once the log catches up there is still no running child.
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"helper"}});
        std::fs::write(path, format!("{started}{end}\n")).unwrap();
        poll_codex(cx, window);
        assert_eq!(tick(cx), None);
    });
}

/// It shows nothing under its prompt that a menu's choice couldn't have as well.
#[test]
fn a_codex_that_has_just_started_gets_an_enter_only_for_the_prompt() {
    for (then, sent) in [("a prompt", true), ("1. Trust and continue", false)] {
        with_agent("codex", true, |cx, window, agent| {
            let draw = |input: &str| {
                let screen = format!("  >_ OpenAI Codex (v0.167.2)\n\n› {input}");
                agent.draw(&screen, (3, 3 + input.len()));
            };
            draw("");
            let reply = agent.send(cx, window, false, |_| draw(then));
            assert_eq!(reply["result"]["pasted"] == true, sent, "{then}: {reply}");
            assert_eq!(reply["reason"] == "prompt_hidden", !sent, "{then}: {reply}");
        });
    }
}

/// muxel can't tell what is at a shell's prompt, so a send types into it as it
/// always has.
#[test]
fn a_shell_takes_a_send_whatever_is_typed_at_its_prompt() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        session.write_user_input(b"rem half");
        // The shell counts as working while it draws that.
        poll_app(cx, |cx| {
            cx.executor().advance_clock(Duration::from_millis(250));
            window
                .read_with(cx, |app, cx| {
                    let view = app.terminals[&pane].read(cx);
                    view.screen_has("rem half") && view.status() != AgentStatus::Working
                })
                .unwrap()
        });
        let check = |cx: &mut TestAppContext| {
            ask(cx, window, 1, json!({"cmd":"status","agent":pane}))["result"]["send"].take()
        };
        assert_eq!(check(cx), json!({"admitted": true}));
        // The same question from a script that runs in this very pane.
        let own = window
            .read_with(cx, |app, cx| {
                app.control_status(app.workspace.instance(pane).unwrap(), Some(pane), 0, cx)
            })
            .unwrap();
        assert_eq!(own.send.unwrap().code, Some(ErrorCode::SelfTarget));
        let send = json!({"cmd":"send","agent":pane,"text":"rem more"});
        let sent = ask(cx, window, 1, send);
        assert_eq!(sent["result"]["pasted"], true, "{sent}");
        window
            .update(cx, |app, _, _| app.settings.control_allow_shells = false)
            .unwrap();
        assert_eq!(
            check(cx),
            json!({"admitted": false, "code": "command_permission_required"})
        );
        session.kill();
    });
}

#[test]
fn a_send_does_not_pick_from_an_open_menu() {
    with_agents(|cx, window, agent| {
        agent.open_menu();
        agent.refuses(cx, window, "blocked", "prompt_hidden");

        let forced = agent.send(cx, window, true, |_| ());
        assert_eq!(forced["result"]["pasted"], true, "{forced}");
    });
}

/// A workflow types its fix into the author's pane without `ctl`. A menu holds it
/// back, for the run to try again.
#[test]
fn a_workflows_fix_does_not_pick_from_an_open_menu() {
    with_agents(|cx, window, agent| {
        let before = agent.session.input_rev();
        agent.open_menu();
        agent.type_fix(cx, window);
        let asking = Delivery::FixNotTyped { asking: true };
        assert_eq!(fix_delivery(cx, window), asking, "{}", agent.program);
        assert_eq!(agent.session.input_rev(), before, "it typed into the menu");
        // The person picks a row. For a moment the key could be text that the
        // box doesn't show yet.
        agent.session.write_input(b"1");
        agent.draw_box("");
        agent.read_status(cx);
        let deadline = Instant::now() + Duration::from_secs(20);
        let sent = loop {
            agent.type_fix(cx, window);
            let sent = fix_delivery(cx, window);
            if sent != (Delivery::FixNotTyped { asking: false }) {
                break sent;
            }
            assert!(Instant::now() < deadline, "the key still reads as a draft");
            std::thread::sleep(Duration::from_millis(100));
        };
        assert!(matches!(sent, Delivery::FixSent(Ok(_))), "{sent:?}");
    });
}

/// Nor from one that opens after its paste, or a permission request.
#[test]
fn a_workflows_fix_gets_no_enter_once_something_is_over_it() {
    for (program, request) in [("claude", false), ("codex", false), ("claude", true)] {
        with_agent(program, true, |cx, window, agent| {
            let before = agent.session.input_rev();
            agent.draw_box("");
            agent.type_fix(cx, window);
            let pasted = agent.session.input_rev();
            assert!(pasted > before, "the fix was not pasted");
            if request {
                agent.draw(&format!("{PERMISSION_REQUEST}\x1b[?25l"), (1, 1));
            } else {
                agent.open_menu();
            }
            let refused = Delivery::FixSent(Err(DeliveryFailure::Busy));
            assert_eq!(fix_delivery(cx, window), refused, "{}", agent.program);
            assert_eq!(agent.session.input_rev(), pasted, "Enter picked from it");
        });
    }
}

/// In Claude's shell mode the fix's Enter would run a command that the person left there.
/// That is a draft. A box muxel can't read counts as a question.
#[test]
fn a_workflows_fix_is_not_added_to_a_command_or_to_a_box_muxel_cannot_read() {
    with_agents(|cx, window, agent| {
        let rule = "─".repeat(40);
        let (screen, cursor, asking) = match agent.program {
            "claude" => (
                format!("{rule}\n! git status\n{rule}\n  ! for shell mode"),
                (2, 13),
                false,
            ),
            _ => (
                "something of the user's own\n\n> git status".into(),
                (3, 13),
                true,
            ),
        };
        agent.draw(&screen, cursor);
        let before = agent.session.input_rev();
        agent.type_fix(cx, window);
        let refused = Delivery::FixNotTyped { asking };
        assert_eq!(fix_delivery(cx, window), refused, "{}", agent.program);
        assert_eq!(agent.session.input_rev(), before, "it typed");
    });
}

/// Without colour, a draft with the cursor at its start looks like the agent's own
/// suggestion. Whoever sends a prompt can look, but a run types unasked.
#[test]
fn a_workflows_fix_is_not_added_to_what_may_be_a_draft() {
    with_agents(|cx, window, agent| {
        agent.session.write_user_input(b"half a message");
        agent.draw_box("half a message");
        agent.session.process_probe_output(b"\x1b[3G");
        // Until then a send waits for what was typed to show.
        std::thread::sleep(Duration::from_millis(3100));
        assert_eq!(agent.check(cx, window), json!({"admitted": true}));

        let before = agent.session.input_rev();
        agent.type_fix(cx, window);
        let busy = Delivery::FixNotTyped { asking: false };
        assert_eq!(fix_delivery(cx, window), busy, "{}", agent.program);
        assert_eq!(agent.session.input_rev(), before, "it typed");
    });
}

#[test]
fn a_workflows_fix_does_not_submit_a_key_typed_after_paste() {
    with_agent("claude", true, |cx, window, agent| {
        agent.draw_box("");
        let before = agent.session.prompt_input_rev();
        agent.type_fix(cx, window);
        assert!(
            agent.session.prompt_input_rev() > before,
            "the fix was not pasted"
        );
        agent.session.write_user_input(b"x");
        let typed = agent.session.prompt_input_rev();
        agent.draw_box("Fix what the review found.x");
        assert_eq!(
            fix_delivery(cx, window),
            Delivery::FixSent(Err(DeliveryFailure::Busy))
        );
        assert_eq!(
            agent.session.prompt_input_rev(),
            typed,
            "Enter submitted the edit"
        );
    });
}

/// A run closes its panes when it is done with them, or removes its worktree with the
/// panes in it.
#[test]
fn a_workflow_leaves_a_pane_with_something_typed_in_it() {
    with_agents(|cx, window, agent| {
        // The workspace doesn't have it, so only the pane can be in the way.
        let worktree = RunWorktree {
            id: Uuid::new_v4(),
            path: "gone".into(),
            branch: "gone".into(),
        };
        let look = |cx: &mut TestAppContext| {
            window
                .update(cx, |app, window, cx| {
                    let instance = app.workspace.instance_mut(agent.pane).unwrap();
                    instance.worktree_id = Some(worktree.id);
                    app.with_workflow_engine(window, cx, |_, host, _| {
                        let keep = host.keep_pane(agent.pane);
                        (
                            keep,
                            host.discard_worktree(&worktree, [Some(agent.pane), None]),
                        )
                    })
                    .unwrap()
                })
                .unwrap()
        };
        agent.draw_box("");
        assert_eq!(look(cx), (false, true), "{}", agent.program);
        if agent.program == "claude" {
            let rule = "─".repeat(40);
            agent.draw(
                &format!("{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on · 1 shell · ← 4 agents"),
                (2, 3),
            );
            agent.read_status(cx);
            assert_eq!(agent.check(cx, window)["admitted"], true);
            assert_eq!(look(cx), (true, false), "a shell is still running");
            agent.draw_box("");
            agent.read_status(cx);
            assert_eq!(look(cx), (false, true));
        }
        agent.session.write_user_input(b"half a message");
        agent.draw_box("half a message");
        assert_eq!(look(cx), (true, false), "{}", agent.program);
        // Where muxel can't read the box, what was typed counts.
        agent.open_menu();
        assert_eq!(look(cx), (true, false), "{}", agent.program);
    });
}

/// A pane without focus can be a quarter of a second behind what its agent wrote.
#[test]
fn a_menu_the_pane_does_not_show_yet_takes_no_prompt() {
    with_agents(|cx, window, agent| {
        agent.draw_box("");
        // The pane shows none of an update that hasn't ended.
        agent.session.process_probe_output(b"\x1b[?2026h");
        agent.open_menu();
        let before = agent.session.input_rev();
        let reply = pending_input_tests::ask(cx, window, agent.command());
        cx.run_until_parked();
        agent.session.process_probe_output(b"\x1b[?2026l");
        let reply = answered(cx, reply);
        assert_eq!(agent.session.input_rev(), before, "it typed: {reply:?}");
        assert_eq!(reply.reason.as_deref(), Some("prompt_hidden"), "{reply:?}");
    });
}

fn antigravity_task_screen(hint: &str, input: &str) -> String {
    let rule = "─".repeat(80);
    format!(
        "  ok\n{rule}\n> {input}\n{rule}\n  ● [12:34:28] sleep 180 running\n{rule}\n\
         {hint:<34}auto · Gemini Neon · high · 1 task(s) · /tasks"
    )
}

fn wait_for_antigravity_reply(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    agent: &Agent,
) {
    poll_app(cx, |cx| {
        cx.executor().advance_clock(Duration::from_millis(100));
        window
            .read_with(cx, |app, cx| {
                app.terminals[&agent.pane].read(cx).status() == AgentStatus::Done
            })
            .unwrap()
    });
}

#[test]
fn antigravity_plan_mode_accepts_its_first_message() {
    with_agent("agy", true, |cx, window, agent| {
        // Antigravity 1.5.13 reports Idle with mode help inside the box.
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=idle\x07");
        let rule = "─".repeat(80);
        let screen = format!(
            "{rule}\n> Plan mode: research & plan only (shift+tab to cycle)\n{rule}\n\
             {:<53}plan · Gemini 4 Neon · high",
            "? for shortcuts"
        );
        agent.draw(&screen, (2, 3));
        agent.read_status(cx);
        agent.accepts(cx, window);
    });
}

#[test]
fn antigravity_task_finishing_at_a_narrow_prompt_frees_sends_without_reports() {
    with_agent("agy", true, |cx, window, agent| {
        agent.draw(&antigravity_task_screen("? for shortcuts", ""), (3, 3));
        agent.read_status(cx);
        agent.draw(&antigravity_task_screen("esc to cancel", ""), (3, 3));
        agent.read_status(cx);
        agent.session.hold_size(Uuid::new_v4(), 26, 24);
        agent.read_status(cx);
        assert_eq!(agent.session.size().0, 26);
        let rule = "─".repeat(26);
        let prompt = format!("{rule}\n>\n{rule}");
        agent.draw(
            &format!("{prompt}\n  ● [12:34:28] sleep 180 running\n{rule}\n? for shortcuts"),
            (2, 3),
        );
        agent.read_status(cx);
        assert_eq!(agent.check(cx, window)["admitted"], false);
        wait_for_antigravity_reply(cx, window, &agent);
        assert_eq!(agent.check(cx, window)["admitted"], true);
        agent.draw(&format!("{prompt}\n? for shortcuts"), (2, 3));
        agent.read_status(cx);
        assert_eq!(agent.check(cx, window)["admitted"], true);
        // The recorded 26-column draft replaced the hint with this model
        // label. Show the actual echo before the delayed Enter.
        let mut pasted = None;
        let sent = agent.send(cx, window, false, |_| {
            pasted = Some(agent.session.input_rev());
            agent.draw(
                &format!("{rule}\n> a prompt\n{rule}\n      Gemini 4 Neon · high"),
                (2, 11),
            );
        });
        assert_eq!(sent["result"]["pasted"], true, "{sent}");
        assert!(
            agent.session.input_rev() > pasted.expect("paste before Enter"),
            "{sent}"
        );
    });
}

#[test]
fn antigravity_task_keeps_its_pane_and_can_wake_during_a_workflow_fix() {
    with_agent("agy", true, |cx, window, agent| {
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=done\x07");
        agent.draw(&antigravity_task_screen("? for shortcuts", ""), (3, 3));
        agent.read_status(cx);
        let keep = window
            .update(cx, |app, window, cx| {
                app.with_workflow_engine(window, cx, |_, host, _| host.keep_pane(agent.pane))
                    .unwrap()
            })
            .unwrap();
        assert!(keep, "the task still needs the pane");
        let before = agent.session.prompt_input_rev();
        agent.type_fix(cx, window);
        let pasted = agent.session.prompt_input_rev();
        assert!(pasted > before, "the prompt was free");
        agent.draw(&antigravity_task_screen("esc to cancel", ""), (3, 3));
        assert_eq!(
            fix_delivery(cx, window),
            Delivery::FixSent(Err(DeliveryFailure::Busy))
        );
        assert_eq!(
            agent.session.prompt_input_rev(),
            pasted,
            "Enter reached the busy agent"
        );
    });
}

#[test]
fn antigravity_task_waking_during_a_send_gets_no_enter() {
    with_agent("agy", true, |cx, window, agent| {
        let rule = "─".repeat(80);
        let wake = format!(
            "  ok\n⡿ Generating...\n{rule}\n>\n{rule}\nesc to cancel          auto · Gemini Neon · high"
        );
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=working\x07");
        agent.draw(&antigravity_task_screen("? for shortcuts", ""), (3, 3));
        agent.read_status(cx);
        wait_for_antigravity_reply(cx, window, &agent);
        assert_eq!(agent.check(cx, window)["admitted"], true);
        let mut pasted = 0;
        let withheld = agent.send(cx, window, false, |_| {
            pasted = agent.session.input_rev();
            agent.draw(&wake, (4, 3));
        });
        assert_eq!(withheld["pasted"], true, "{withheld}");
        assert_eq!(withheld["code"], "working", "{withheld}");
        assert_eq!(agent.session.input_rev(), pasted, "Enter: {withheld}");
    });
}

#[test]
fn antigravity_task_waking_before_the_status_scan_gets_no_paste() {
    with_agent("agy", true, |cx, window, agent| {
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=done\x07");
        let rule = "─".repeat(40);
        agent.draw(&format!("{rule}\n>\n{rule}\n? for shortcuts"), (2, 3));
        agent.read_status(cx);
        assert_eq!(agent.check(cx, window)["admitted"], true);
        agent.draw(
            &format!("{rule}\n>\n{rule}\nesc to cancel       Gemini 4 Neon · high"),
            (2, 3),
        );
        let before = agent.session.input_rev();
        let refused = agent.send(cx, window, false, |_| ());
        assert_eq!(agent.session.input_rev(), before, "paste: {refused}");
        assert_eq!(refused["code"], "working", "{refused}");
    });
}

#[test]
fn antigravity_trust_question_after_paste_gets_no_enter() {
    with_agent("agy", true, |cx, window, agent| {
        agent.draw(&antigravity_task_screen("? for shortcuts", ""), (3, 3));
        agent.read_status(cx);
        let mut pasted = None;
        let withheld = agent.send(cx, window, false, |_| {
            pasted = Some(agent.session.input_rev());
            agent.draw(
                "Do you trust the contents of this project?\n\n> Yes, I trust this folder\n  No, exit\n\n  ↑/↓ Navigate · enter Confirm",
                (3, 3),
            );
        });
        assert_eq!(withheld["pasted"], true, "{withheld}");
        assert_eq!(
            agent.session.input_rev(),
            pasted.expect("paste before question")
        );
    });
}

#[test]
fn antigravity_task_accepts_enter_when_the_paste_replaces_the_shortcuts_hint() {
    with_agent("agy", true, |cx, window, agent| {
        agent.draw(&antigravity_task_screen("? for shortcuts", ""), (3, 3));
        agent.read_status(cx);
        let mut pasted = 0;
        let sent = agent.send(cx, window, false, |_| {
            pasted = agent.session.input_rev();
            agent.draw(&antigravity_task_screen("", "a prompt"), (3, 11));
        });
        assert_eq!(sent["result"]["pasted"], true, "{sent}");
        assert!(agent.session.input_rev() > pasted, "no Enter: {sent}");
    });
}

#[test]
fn claude_shell_review_live_interrupt_hint_stops_the_paste() {
    with_agent("claude", true, |cx, window, agent| {
        agent.draw_box("");
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=done\x07");
        agent.read_status(cx);
        agent.claude_busy("");
        let before = agent.session.input_rev();
        let refused = agent.send(cx, window, false, |_| ());
        assert_eq!(agent.session.input_rev(), before, "it typed: {refused}");
        assert_eq!(refused["code"], "working", "{refused}");
        assert!(refused.get("pasted").is_none(), "{refused}");
    });
}

#[test]
fn claude_shell_review_live_interrupt_hint_after_paste_stops_enter() {
    with_agent("claude", true, |cx, window, agent| {
        let rule = "─".repeat(40);
        // The same words above the box have no bearing on the send.
        agent.draw(
            &format!("● Try esc to interrupt\n{rule}\n❯ \n{rule}\n  ? for shortcuts"),
            (3, 3),
        );
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=done\x07");
        agent.read_status(cx);
        let mut pasted = 0;
        let withheld = agent.send(cx, window, false, |_| {
            pasted = agent.session.input_rev();
            agent.claude_busy("a prompt");
        });
        assert_eq!(agent.session.input_rev(), pasted, "Enter: {withheld}");
        assert_eq!(withheld["pasted"], true, "{withheld}");
        assert_eq!(withheld["code"], "working", "{withheld}");
    });
}

#[test]
fn claude_shell_settle_auto_withholds_enter_while_the_live_footer_is_busy() {
    with_agent("claude", true, |cx, window, agent| {
        let rule = "─".repeat(40);
        let session = &agent.session;
        session.write_input(b"continue");
        let typed = session.prompt_input_rev();
        window
            .update(cx, |app, _, cx| {
                app.auto.entry(agent.pane).or_default().enable();
                let check = |footer: &str| {
                    agent.draw(
                        &format!("{rule}\n❯ continue\n{rule}\n  [project]\n  {footer}"),
                        (2, 11),
                    );
                    app.press_continue_enter(agent.pane, session, typed, "continue", cx)
                };
                assert!(check("⏵⏵ auto mode on · esc to interrupt"));
                assert_eq!(session.prompt_input_rev(), typed);
                assert!(!check("⏵⏵ auto mode on\n  stale esc to interrupt"));
                assert!(session.prompt_input_rev() > typed);
            })
            .unwrap();
    });
}

#[test]
fn claude_shell_settle_auto_does_not_type_while_the_live_footer_is_busy() {
    with_agent("claude", true, |cx, window, agent| {
        let rule = "─".repeat(40);
        let session = &agent.session;
        agent.draw(
            &format!("3 pending, 1 completed\n{rule}\n❯ \n{rule}\n  [project]\n  ⏵⏵ auto mode on"),
            (3, 3),
        );
        session.process_probe_output(b"\x1b]7501;state=done\x07");
        agent.read_status(cx);
        // Simulate Claude resuming work inside the 50ms status scan throttle:
        // status still reads Done, while the live footer already says esc to interrupt.
        agent.draw(
            &format!(
                "3 pending, 1 completed\n{rule}\n❯ \n{rule}\n  [project]\n  ⏵⏵ auto mode on · esc to interrupt"
            ),
            (3, 3),
        );
        let before = session.input_rev();
        window
            .update(cx, |app, _, cx| {
                app.toggle_auto_continue(agent.pane, cx);
                for _ in 0..10 {
                    app.tick_auto_continue(cx);
                }
            })
            .unwrap();
        assert_eq!(
            session.input_rev(),
            before,
            "Auto typed into working Claude"
        );

        agent.draw(
            &format!("3 pending, 1 completed\n{rule}\n❯ \n{rule}\n  [project]\n  ⏵⏵ auto mode on"),
            (3, 3),
        );
        window
            .update(cx, |app, _, cx| {
                for _ in 0..10 {
                    app.tick_auto_continue(cx);
                }
            })
            .unwrap();
        assert_ne!(session.input_rev(), before, "Auto should type once idle");
    });
}

/// A person can open a menu between a send's paste and its Enter.
#[test]
fn a_menu_that_opens_after_the_paste_gets_no_enter() {
    with_agents(|cx, window, agent| {
        agent.draw_box("");
        let mut pasted = 0;
        let withheld = agent.send(cx, window, false, |_| {
            pasted = agent.session.input_rev();
            agent.open_menu();
        });
        assert_eq!(agent.session.input_rev(), pasted, "Enter: {withheld}");
        assert_eq!(withheld["code"], "blocked", "{withheld}");
        assert_eq!(withheld["reason"], "prompt_hidden", "{withheld}");
        assert_eq!(withheld["pasted"], true, "{withheld}");
        // Told only that it was refused, a script would send it a second time.
        let told = withheld["error"].as_str().unwrap();
        assert!(told.contains("Don't send it again"), "{withheld}");

        agent.draw_box("");
        let forced = agent.send(cx, window, true, |_| agent.open_menu());
        assert_eq!(forced["result"]["pasted"], true, "{forced}");
    });
}

/// Claude asks whether it may run a command.
const PERMISSION_REQUEST: &str = " Bash command\n\n   cargo test --workspace\n   Run the test suite\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for cargo test commands in [project]\n   3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel · Tab to amend · ctrl+e to explain";

/// Its choices name no Enter, but Enter picks Yes. Claude can also ask between a send's
/// paste and its Enter, for work it has in the background, say.
#[test]
fn a_send_does_not_answer_a_permission_request() {
    with_agent("claude", true, |cx, window, agent| {
        let ask = |_: &mut TestAppContext| {
            agent.draw(&format!("{PERMISSION_REQUEST}\x1b[?25l"), (1, 1));
        };
        ask(cx);
        let before = agent.session.input_rev();
        let refused = agent.send(cx, window, false, |_| ());
        assert_eq!(agent.session.input_rev(), before, "it typed: {refused}");
        assert_eq!(refused["code"], "blocked", "{refused}");
        assert!(refused.get("pasted").is_none(), "{refused}");

        agent.draw_box("");
        agent.read_status(cx);
        let mut pasted = 0;
        let withheld = agent.send(cx, window, false, |cx| {
            pasted = agent.session.input_rev();
            ask(cx);
        });
        assert_eq!(agent.session.input_rev(), pasted, "Enter: {withheld}");
        assert_eq!(withheld["code"], "blocked", "{withheld}");
        assert_eq!(withheld["pasted"], true, "{withheld}");

        agent.draw_box("");
        let forced = agent.send(cx, window, true, ask);
        assert_eq!(forced["result"]["pasted"], true, "{forced}");
    });
}

/// Codex says in its title that it waits for an answer, whatever its question looks like.
#[test]
fn a_question_only_the_title_tells_of_gets_no_enter() {
    with_agent("codex", true, |cx, window, agent| {
        agent.draw_box("");
        let mut pasted = 0;
        let withheld = agent.send(cx, window, false, |cx| {
            pasted = agent.session.input_rev();
            let asking = b"\x1b]0;[ ! ] Action Required | demo\x07";
            agent.session.process_probe_output(asking);
            agent.read_status(cx);
        });
        assert_eq!(agent.session.input_rev(), pasted, "Enter: {withheld}");
        assert_eq!(withheld["code"], "blocked", "{withheld}");
        assert_eq!(withheld["pasted"], true, "{withheld}");
    });
}

#[test]
fn a_prompt_that_quotes_a_permission_request_is_sent() {
    with_agents(|cx, window, agent| {
        let quoted = PERMISSION_REQUEST.trim().replace('\n', "\n ");
        agent.draw_box("");
        let sent = agent.send(cx, window, false, |cx| {
            let rule = "─".repeat(40);
            let rows = quoted.lines().count();
            let (row, screen) = match agent.program {
                "codex" => (
                    rows,
                    format!("› {quoted}\n\n  GPT-6.1-Sol low · Context 100% left"),
                ),
                _ => (
                    rows + 1,
                    format!("{rule}\n❯ {quoted}\n{rule}\n  ? for shortcuts"),
                ),
            };
            agent.draw(&screen, (row, 10));
            cx.run_until_parked();
        });
        assert_eq!(sent["result"]["pasted"], true, "{}: {sent}", agent.program);
    });
}

/// Of two scripts that send at the same moment, both would find the box empty. And a
/// pane the first one never let go of would refuse every send after it.
#[test]
fn a_send_waiting_for_its_pane_has_it_to_itself_until_it_ends() {
    with_agents(|cx, window, agent| {
        let status = |cx: &TestAppContext| {
            window
                .read_with(cx, |app, cx| {
                    let instance = app.workspace.instance(agent.pane).unwrap();
                    app.control_status(instance, None, 0, cx).send.unwrap().code
                })
                .unwrap()
        };
        for quitting in [false, true] {
            agent.draw_box("");
            // The pane shows none of an update that hasn't ended.
            agent.session.process_probe_output(b"\x1b[?2026h");
            agent.open_menu();
            let first = pending_input_tests::ask(cx, window, agent.command());
            assert_eq!(status(cx), Some(ErrorCode::ClaimedElsewhere));
            let second = pending_input_tests::ask(cx, window, agent.command());
            let second = second.try_recv().expect("the second waits as well");
            assert_eq!(second.code, Some(ErrorCode::ClaimedElsewhere), "{second:?}");

            if quitting {
                window
                    .update(cx, |app, _, _| {
                        app.pending_inputs.depart();
                        // The restart is called off. What it interrupted stays so.
                        app.pending_inputs.resume();
                    })
                    .unwrap();
            }
            agent.session.process_probe_output(b"\x1b[?2026l");
            let first = answered(cx, first);
            let ended_by = match quitting {
                true => ErrorCode::Departing,
                false => ErrorCode::Blocked,
            };
            assert_eq!(first.code, Some(ended_by), "{first:?}");
            poll_app(cx, |cx| {
                cx.executor().advance_clock(Duration::from_millis(25));
                status(cx) == Some(ErrorCode::Blocked)
            });
        }
    });
}

/// Its prompt is in the input box and its Enter still to come. A script told that
/// an old prompt is there might clear the box.
#[test]
fn a_send_under_way_is_not_taken_for_a_leftover_prompt() {
    with_agents(|cx, window, agent| {
        agent.draw_box("");
        let mut meanwhile = None;
        let sent = agent.send(cx, window, false, |cx| {
            agent.draw_box("a prompt");
            let codes = window.update(cx, |app, _, cx| {
                let instance = app.workspace.instance(agent.pane).unwrap();
                let status = app.control_status(instance, None, 0, cx).send.unwrap();
                let second = app.control_send(agent.pane, "more".into(), false, None, None, cx);
                (status.code, second.err().and_then(|error| error.code))
            });
            meanwhile = Some(codes.unwrap());
        });
        assert_eq!(sent["result"]["pasted"], true, "{sent}");
        let claimed = Some(ErrorCode::ClaimedElsewhere);
        assert_eq!(meanwhile, Some((claimed, claimed)), "{}", agent.program);
    });
}

/// The second prompt would be added to the first, and its Enter submit both.
#[test]
fn a_prompt_whose_enter_was_withheld_is_not_submitted_with_the_next_one() {
    with_agents(|cx, window, agent| {
        agent.leave_a_prompt(cx, window);
        agent.draw_box("a prompt");
        agent.refuses(cx, window, "draft_present", "leftover_paste");

        // The user submits it, and the box is empty again.
        agent.session.mark_turn_submitted();
        agent.session.write_user_input(b"\r");
        agent.draw_box("");
        window
            .update(cx, |app, _, _| app.control_turns.clear())
            .unwrap();
        agent.accepts(cx, window);
    });
}

/// A script told that its own prompt is still there might clear the box.
#[test]
fn text_typed_after_a_leftover_prompt_was_cleared_is_not_called_one() {
    with_agents(|cx, window, agent| {
        agent.leave_a_prompt(cx, window);
        // Sooner, an empty box may be the one from before the paste.
        std::thread::sleep(Duration::from_millis(3100));
        agent.draw_box("");
        assert_eq!(agent.check(cx, window), json!({"admitted": true}));

        agent.session.write_user_input(b"half a message");
        agent.draw_box("half a message");
        agent.refuses(cx, window, "draft_present", "typed_text");
    });
}
