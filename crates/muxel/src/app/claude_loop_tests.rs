//! A loop whose agent needs Claude's launch preflight starts its terminal
//! through a deferred launch, so for a moment its pane has no terminal. The
//! run must outlast that gap, own exactly the terminal that launch installs,
//! and close its pane after the turn like any other loop, even when the whole
//! turn falls between two loop heartbeats.

use super::codex_capture_tests::with_app;
use super::remote_reconnect_tests::{Probes, TmuxClients, answer, run_to_its_end, run_until};
use super::restart_retry_tests::restart;
use super::{MAX_LOOP_RUNTIME, MuxelApp, SessionLeft, claude_test_home, unix_now};
use gpui::{Task, TestAppContext, WindowHandle};
use muxel_core::tmux::SessionTarget;
use muxel_core::{AgentPreset, InjectionMode, Instance, Loop, PostRunAction, Project};
use muxel_terminal::{AgentStatus, TerminalSession, TerminalStatusReason, TerminalView};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Kills the stand-in child however the test ends.
struct Kill(Arc<TerminalSession>);

impl Drop for Kill {
    fn drop(&mut self) {
        self.0.kill();
    }
}

/// A project with an Exit-policy loop on `preset`; returns the project and
/// the loop's index. Loop heartbeats and status ticks run only when a test
/// calls them.
fn exit_loop(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    preset: AgentPreset,
) -> (Uuid, usize) {
    window
        .update(cx, |app, _, _| {
            app._loop_timer = Task::ready(());
            app._status_timer = Task::ready(());
            app.notifications_enabled = false;
            // Not in the test root: cmd prints a complaint about its `\\?\` path, and a
            // client that a test has replaced may still be in there when the root goes.
            let cwd = std::env::temp_dir();
            let pid = app.workspace.add_project(Project::new("Loops", cwd));
            app.workspace.active_project = Some(pid);
            app.current_workspace = Some(Uuid::new_v4());
            let mut lp = Loop::new("Nightly", pid);
            lp.preset_id = Some(preset.id);
            lp.post_run = PostRunAction::Exit;
            app.presets.push(preset);
            app.loops.push(lp);
            (pid, app.loops.len() - 1)
        })
        .unwrap()
}

/// An Exit loop on the stock Claude preset: a Claude program with a resume
/// flag, so its launch goes through the preflight, and a session flag, so
/// muxel knows the conversation the loop's turn goes to. Claude's home stays
/// a test directory while the returned guard lives.
fn claude_loop(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Uuid, usize, impl Drop + use<>) {
    let home = muxel_store::data_dir().unwrap().join("home");
    std::fs::create_dir_all(home.join(".claude/projects")).unwrap();
    let guard = claude_test_home(Some(home));
    let (pid, idx) = exit_loop(cx, window, AgentPreset::claude());
    (pid, idx, guard)
}

/// Fire loop `idx` and return its new pane, whose launch the preflight has
/// deferred. `program` and `args` stand in for Claude.
fn fire(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    idx: usize,
    program: &str,
    args: &[&str],
) -> Uuid {
    window
        .update(cx, |app, window, cx| {
            app.fire_loop(idx, unix_now(), window, cx);
            let pane = app
                .workspace
                .instances
                .iter()
                .find(|i| i.project_id == pid)
                .expect("the loop opened a pane")
                .id;
            assert!(
                !app.terminals.contains_key(&pane) && app.terminal_launching.contains_key(&pane),
                "Claude's preflight should defer this launch"
            );
            let row = app.workspace.instance_mut(pane).unwrap();
            row.program = Some(program.into());
            row.args = args.iter().map(|a| a.to_string()).collect();
            row.injection = InjectionMode::None;
            row.system_prompt = None;
            pane
        })
        .unwrap()
}

/// Fire an Exit loop on a shell, which needs no preflight. Returns its project, its index and
/// its pane.
fn fire_cmd_loop(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> (Uuid, usize, Uuid) {
    let cmd = AgentPreset {
        name: "Cmd".into(),
        program: Some("cmd.exe".into()),
        args: ["/d", "/q", "/c", "more"].map(String::from).to_vec(),
        ..AgentPreset::shell()
    };
    let (pid, idx) = exit_loop(cx, window, cmd);
    let pane = window
        .update(cx, |app, window, cx| {
            app.fire_loop(idx, unix_now(), window, cx);
            let rows = &mut app.workspace.instances;
            let row = rows.iter_mut().find(|i| i.project_id == pid);
            let row = row.expect("the loop opened a pane");
            // Its next client draws nothing by itself: `more` echoes what muxel types.
            row.injection = InjectionMode::None;
            row.system_prompt = None;
            row.id
        })
        .unwrap();
    (pid, idx, pane)
}

/// Run the app until `done` returns something.
fn wait_for<T>(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    what: &str,
    mut done: impl FnMut(&mut MuxelApp, &mut gpui::Context<MuxelApp>) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        if let Some(found) = window.update(cx, |app, _, cx| done(app, cx)).unwrap() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait for the deferred launch to install pane `pane`'s terminal.
fn installed(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
) -> Arc<TerminalSession> {
    wait_for(cx, window, "the deferred launch to install", |app, cx| {
        app.terminal_view(pane)
            .map(|view| view.read(cx).session().clone())
    })
}

/// The stand-in's turn: submitted, Working (Claude's marker on screen),
/// then finished (the marker scrolled away).
fn run_turn(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    session: &TerminalSession,
    between_working_and_idle: impl FnOnce(&mut TestAppContext),
) {
    session.mark_turn_submitted();
    work(cx, window, pane, session, between_working_and_idle);
}

/// Claude's working marker on the stand-in's screen, then scrolled away.
fn work(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    session: &TerminalSession,
    between_working_and_idle: impl FnOnce(&mut TestAppContext),
) {
    session.write_input(b"esc to interrupt\r");
    wait_for(cx, window, "the pane to work", |app, cx| {
        (app.terminals[&pane].read(cx).status() == AgentStatus::Working).then_some(())
    });
    between_working_and_idle(cx);
    session.write_input(&b"\r".repeat(80));
    wait_for(cx, window, "the turn to finish", |app, cx| {
        matches!(
            app.terminals[&pane].read(cx).status(),
            AgentStatus::Idle | AgentStatus::Done
        )
        .then_some(())
    });
}

/// A stand-in for Claude that prints nothing and doesn't echo what it's typed, so that its
/// screen is what the test draws.
fn fire_silent(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    idx: usize,
) -> (Uuid, Arc<TerminalSession>) {
    let silent = "title agent& ping -n 120 127.0.0.1 >nul";
    let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", silent]);
    let session = installed(cx, window, pane);
    // Windows' console clears the screen as it passes on the title.
    wait_for(cx, window, "the stand-in to start", |_, _| {
        session.title().filter(|title| title.contains("agent"))
    });
    // cmd starts ping right after that. Killed at that moment, ping can outlive the pane's
    // console.
    std::thread::sleep(Duration::from_millis(100));
    (pane, session)
}

/// Put `screen` on the stand-in's screen, with the cursor at its end.
fn draw(session: &TerminalSession, screen: &str) {
    let screen = screen.replace('\n', "\r\n");
    let screen = format!("\x1b[?2004h\x1b[?25h\x1b[2J\x1b[H{screen}");
    session.process_probe_output(screen.as_bytes());
}

/// Claude's input box with `typed` in it, or with only its own suggestion.
fn draw_box(session: &TerminalSession, typed: &str) {
    let rule = "─".repeat(40);
    let hint = match typed {
        "" => "\x1b[2mTry \"fix lint errors\"\x1b[22m",
        _ => "",
    };
    let column = 3 + typed.len();
    draw(
        session,
        &format!("{rule}\n❯ {typed}{hint}\n{rule}\n  ? for shortcuts\x1b[2;{column}H"),
    );
}

/// The loop's turn on such a screen. It ends with an empty input box.
fn draw_turn(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    session: &TerminalSession,
) {
    session.mark_turn_submitted();
    session.write_input(b"\r");
    wait_for(cx, window, "the pane to work", |app, cx| {
        draw(session, "esc to interrupt");
        // Has the pane read its status.
        session.clear_bell();
        (app.terminals[&pane].read(cx).status() == AgentStatus::Working).then_some(())
    });
    heartbeat(cx, window);
    wait_for(cx, window, "the turn to finish", |app, cx| {
        draw_box(session, "");
        session.clear_bell();
        matches!(
            app.terminals[&pane].read(cx).status(),
            AgentStatus::Idle | AgentStatus::Done
        )
        .then_some(())
    });
}

fn heartbeat(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    window
        .update(cx, |app, _, cx| app.process_running_loops(cx))
        .unwrap();
}

/// The app's once-a-second status tick.
fn status_tick(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    window
        .update(cx, |app, window, cx| app.tick(window, cx))
        .unwrap();
}

fn status(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) -> AgentStatus {
    window
        .update(cx, |app, _, cx| app.terminals[&pane].read(cx).status())
        .unwrap()
}

fn panes(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pid: Uuid) -> usize {
    window
        .update(cx, |app, _, _| {
            app.workspace
                .instances
                .iter()
                .filter(|i| i.project_id == pid)
                .count()
        })
        .unwrap()
}

/// Make loop `idx` due again and run the loop tick: its heartbeat, then the
/// fire.
fn next_due_tick(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, idx: usize) {
    window
        .update(cx, |app, window, cx| {
            app.loops[idx].last_run = Some(1);
            app.tick_loops(window, cx);
        })
        .unwrap();
}

fn tracked(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) -> bool {
    window
        .update(cx, |app, _, _| app.running_loops.contains_key(&pane))
        .unwrap()
}

#[test]
fn a_claude_loop_keeps_its_run_through_its_deferred_launch_and_closes_after_its_turn() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        // `more` echoes what it's typed and stays up. cmd ignores the session
        // flag muxel puts ahead of these arguments.
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);

        heartbeat(cx, window);
        assert!(
            tracked(cx, window, pane),
            "the run was dropped while its terminal was still launching"
        );
        window
            .update(cx, |app, window, cx| {
                app.run_loop_now(app.loops[idx].id, window, cx);
                let panes = app
                    .workspace
                    .instances
                    .iter()
                    .filter(|i| i.project_id == pid)
                    .count();
                assert_eq!(panes, 1, "a second fire started while the first runs");
            })
            .unwrap();

        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        heartbeat(cx, window);
        assert!(
            tracked(cx, window, pane),
            "the run doesn't own the terminal its deferred launch installed"
        );

        run_turn(cx, window, pane, &session, |cx| {
            heartbeat(cx, window);
            assert!(tracked(cx, window, pane), "the run ended mid-turn");
        });
        heartbeat(cx, window);
        window
            .update(cx, |app, _, _| {
                assert!(
                    app.workspace.instance(pane).is_none(),
                    "an Exit loop left its pane open after its turn"
                );
                assert!(!app.running_loops.contains_key(&pane));
            })
            .unwrap();
    });
}

/// A crash reads like a finished turn as well, so the loop closes the pane. The feed is all that
/// tells of it then.
#[test]
fn a_crash_stays_in_the_feed_after_an_exit_loop_has_closed_its_pane() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        session.mark_turn_submitted();
        session.write_input(b"esc to interrupt\r");
        wait_for(cx, window, "the pane to work", |app, cx| {
            (app.terminals[&pane].read(cx).status() == AgentStatus::Working).then_some(())
        });
        heartbeat(cx, window);
        kill(cx, window, pane, &session);
        status_tick(cx, window);
        heartbeat(cx, window);
        assert_eq!(panes(cx, window, pid), 0, "the loop left the pane open");
        window
            .read_with(cx, |app, _| {
                let mut feed = app.notifications.iter();
                let crash = feed.any(|entry| entry.title.ends_with("process exited unexpectedly"));
                assert!(crash, "nothing tells of the crash");
            })
            .unwrap();
    });
}

/// A client that somebody detached reads like a finished turn.
#[test]
fn an_exit_loop_leaves_a_detached_agent_running() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        run_turn(cx, window, pane, &session, |cx| heartbeat(cx, window));
        kill(cx, window, pane, &session);
        window
            .update(cx, |app, _, _| {
                app.session_left.insert(pane, SessionLeft::Running);
            })
            .unwrap();
        heartbeat(cx, window);
        assert_eq!(
            panes(cx, window, pid),
            1,
            "closing the pane ends its session"
        );
        assert!(tracked(cx, window, pane), "it would run a second time");

        // Not on a machine that has only just started.
        if let Some(past_the_cap) = Instant::now().checked_sub(MAX_LOOP_RUNTIME) {
            window
                .update(cx, |app, _, _| {
                    app.running_loops.get_mut(&pane).unwrap().started = past_the_cap;
                })
                .unwrap();
            heartbeat(cx, window);
            assert!(!tracked(cx, window, pane), "the loop can't run again");
            assert_eq!(panes(cx, window, pid), 1);
        }
    });
}

/// So does one whose connection was lost.
#[test]
fn an_exit_loop_leaves_an_agent_running_whose_connection_was_lost() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        run_turn(cx, window, pane, &session, |cx| heartbeat(cx, window));
        kill(cx, window, pane, &session);
        window
            .update(cx, |app, _, _| app.reconnecting.insert(pane, 1))
            .unwrap();
        heartbeat(cx, window);
        assert_eq!(
            panes(cx, window, pid),
            1,
            "closing the pane ends its session"
        );
        assert!(tracked(cx, window, pane), "it would run a second time");
    });
}

/// Its pane would take that along. The loop waits with its next run, but not for ever.
#[test]
fn an_exit_loop_leaves_its_pane_open_while_something_is_typed_in_it() {
    for (popped_out, sent) in [(false, true), (true, true), (false, false)] {
        with_app(|cx, window| {
            let (pid, idx, _home) = claude_loop(cx, window);
            let (pane, session) = fire_silent(cx, window, pid, idx);
            let _kill = Kill(session.clone());
            draw_turn(cx, window, pane, &session);
            if popped_out {
                window
                    .update(cx, |app, window, cx| app.pop_out_instance(pane, window, cx))
                    .unwrap();
                cx.run_until_parked();
            }
            let typed = "half a message";
            session.write_user_input(typed.as_bytes());
            draw_box(&session, typed);
            heartbeat(cx, window);
            assert!(tracked(cx, window, pane), "popped out: {popped_out}");
            next_due_tick(cx, window, idx);
            assert_eq!(panes(cx, window, pid), 1, "popped out: {popped_out}");

            if sent {
                session.mark_turn_submitted();
                session.write_user_input(b"\r");
            } else {
                session.write_user_input(&b"\x7f".repeat(typed.len()));
            }
            draw_box(&session, "");
            wait_for(cx, window, "the pane to close", |app, cx| {
                app.process_running_loops(cx);
                app.workspace.instance(pane).is_none().then_some(())
            });
        });
    }
}

/// An agent draws a key a moment after it's pressed. Until then its input box looks empty.
#[test]
fn an_exit_loop_leaves_its_pane_open_before_the_first_key_is_drawn() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let (pane, session) = fire_silent(cx, window, pid, idx);
        let _kill = Kill(session.clone());
        draw_turn(cx, window, pane, &session);
        // Codex's box with only its own suggestion.
        let rule = "─".repeat(40);
        let hint = "\x1b[2mAsk Codex to do anything\x1b[22m";
        draw(
            &session,
            &format!("{rule}\n› {hint}\n{rule}\n  ? for shortcuts\x1b[2;3H"),
        );
        session.write_user_input(b"h");
        heartbeat(cx, window);
        assert!(tracked(cx, window, pane), "the first key is gone");
    });
}

#[test]
fn a_loop_runs_again_after_the_cap_and_leaves_the_pane_somebody_types_in() {
    // Not on a machine that has only just started.
    let Some(past_the_cap) = Instant::now().checked_sub(MAX_LOOP_RUNTIME) else {
        return;
    };
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let (pane, session) = fire_silent(cx, window, pid, idx);
        let _kill = Kill(session.clone());
        draw_turn(cx, window, pane, &session);
        session.write_user_input(b"half a message");
        draw_box(&session, "half a message");
        window
            .update(cx, |app, window, cx| {
                app.running_loops.get_mut(&pane).unwrap().started = past_the_cap;
                app.loops[idx].last_run = Some(1);
                app.tick_loops(window, cx);
                let mut rows = app.workspace.instances.iter();
                let next = rows.find(|i| i.project_id == pid && i.id != pane);
                let next = next.map(|i| i.id);
                // Stop its launch before it starts a real agent.
                if let Some(next) = next {
                    app.close_instance_inner(next, "test", cx);
                }
                assert!(next.is_some(), "the loop didn't run again");
                assert!(!app.running_loops.contains_key(&pane));
                assert!(app.workspace.instance(pane).is_some(), "your text is gone");
            })
            .unwrap();
    });
}

/// Its pane stays anyway.
#[test]
fn a_loop_that_leaves_its_panes_open_waits_for_nothing_typed_there() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        window
            .update(cx, |app, _, _| {
                app.loops[idx].post_run = PostRunAction::Leave;
            })
            .unwrap();
        let (pane, session) = fire_silent(cx, window, pid, idx);
        let _kill = Kill(session.clone());
        draw_turn(cx, window, pane, &session);
        session.write_user_input(b"half a message");
        draw_box(&session, "half a message");
        heartbeat(cx, window);
        assert!(!tracked(cx, window, pane), "the loop can't run again");
        assert_eq!(panes(cx, window, pid), 1);
    });
}

/// Grok and Gemini take a digit for an answer, without Enter. muxel can't read their input
/// box, where the same key would be the start of a message.
#[test]
fn an_exit_loop_closes_its_pane_after_a_question_answered_with_one_key() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        // It draws no box.
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        run_turn(cx, window, pane, &session, |cx| {
            heartbeat(cx, window);
            session.write_user_input(b"1");
        });
        heartbeat(cx, window);
        assert_eq!(panes(cx, window, pid), 0, "the loop waits until the cap");
        assert!(!tracked(cx, window, pane));
    });
}

/// An agent can come to draw its box in a way that muxel takes for a draft. Loops that run
/// while you're away have to go on then.
#[test]
fn an_exit_loop_closes_a_pane_nobody_has_touched_whatever_its_box_shows() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let (pane, session) = fire_silent(cx, window, pid, idx);
        let _kill = Kill(session.clone());
        draw_turn(cx, window, pane, &session);
        draw_box(&session, "fix lint errors");
        heartbeat(cx, window);
        assert_eq!(panes(cx, window, pid), 0, "the loop waits until the cap");
        assert!(!tracked(cx, window, pane));
    });
}

/// End `client`, the one in `pane`.
fn kill(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    client: &TerminalSession,
) {
    client.kill();
    wait_for(cx, window, "the client to end", |app, cx| {
        let view = app.terminal_view(pane).unwrap();
        view.read(cx).exited().then_some(())
    });
}

/// The agent quit by itself, so no turn can come any more. Only tmux can say so.
#[test]
fn an_exit_loop_closes_its_pane_once_its_session_has_ended() {
    let _probes = Probes::install();
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        run_turn(cx, window, pane, &session, |cx| heartbeat(cx, window));
        kill(cx, window, pane, &session);
        window
            .update(cx, |app, _, cx| {
                // Other machines have this layout, too.
                app.use_tmux = true;
                let row = app.workspace.instance_mut(pane).unwrap();
                row.use_tmux = true;
                row.tmux_session = Some("work".into());
                app.workspace.project_mut(pid).unwrap().layout_updated_at = Some(1);
                let shared = app.sync_capture(pid, 0).unwrap().edit_key();
                app.layout_edit_keys.insert(pid, shared);
                app.remote_synced.insert(pid);
                app.ask_after_session(pane, SessionTarget::new("work", None), cx);
            })
            .unwrap();
        heartbeat(cx, window);
        assert_eq!(panes(cx, window, pid), 1, "nobody has answered yet");
        answer(cx, Ok(false));
        assert_eq!(panes(cx, window, pid), 0, "its pane stays open");
        assert!(!tracked(cx, window, pane), "the loop still waits for it");
        window
            .update(cx, |app, _, _| {
                // Not an edit made now: one that somebody made elsewhere has to win.
                let revision = app.workspace.project(pid).unwrap().layout_updated_at;
                assert_eq!(revision, Some(2));
                let closed = app.sync_capture(pid, 0).unwrap().edit_key();
                assert_eq!(app.layout_edit_keys.get(&pid), Some(&closed));
            })
            .unwrap();
    });
}

/// Start a new client in `pane`, as when its connection was lost.
fn reconnect(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) -> Kill {
    window
        .update(cx, |app, window, cx| {
            app.reconnecting.insert(pane, 1);
            app.spawn_terminal(pane, window, cx);
        })
        .unwrap();
    still_connecting(cx, window, pane);
    Kill(installed(cx, window, pane))
}

fn still_connecting(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) {
    status_tick(cx, window);
    heartbeat(cx, window);
    assert!(tracked(cx, window, pane), "it's still connecting");
}

/// The new client of `pane` gets through. The run of loop `idx` goes on, so the loop doesn't
/// start another agent.
fn gets_through(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, idx: usize, pane: Uuid) {
    // Before that, it has drawn nothing in any case.
    let (pid, client) = wait_for(cx, window, "the new client to start", |app, cx| {
        let client = app.terminal_view(pane)?.read(cx).session();
        let started = client.has_output() && !client.output_unparsed();
        started.then(|| (app.loops[idx].project_id, client.clone()))
    });
    window
        .update(cx, |app, _, _| {
            let launch = app.terminal_launches.get_mut(&pane).unwrap();
            launch.0 = Instant::now() - Duration::from_secs(5);
        })
        .unwrap();
    status_tick(cx, window);
    let waits = reconnecting(cx, window, pane);
    let drawn = window
        .update(cx, |app, _, cx| {
            app.terminal_view(pane).unwrap().read(cx).visible_text()
        })
        .unwrap();
    assert!(
        waits,
        "ssh may still be waiting for its host. On the screen: {drawn:?}"
    );
    client.write_input(b"there\r");
    wait_for(cx, window, "the new client to draw", |app, cx| {
        let view = app.terminal_view(pane)?.read(cx);
        view.has_visible_content().then_some(())
    });
    status_tick(cx, window);
    next_due_tick(cx, window, idx);
    assert_eq!(panes(cx, window, pid), 1, "a second agent started");
    assert!(tracked(cx, window, pane));
    assert!(!reconnecting(cx, window, pane), "it's connected");
}

fn reconnecting(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) -> bool {
    window
        .update(cx, |app, _, _| app.reconnecting.contains_key(&pane))
        .unwrap()
}

/// End the client in `pane` as ssh does when it can't connect.
fn lose_connection(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pane: Uuid) {
    end_client(cx, window, pane, 255, true);
}

/// Leave a client in `pane` that has ended with `code`, one of tmux's or not.
fn end_client(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    code: i32,
    in_tmux: bool,
) {
    installed(cx, window, pane).kill();
    window
        .update(cx, |app, _, _| app.terminals.remove(&pane))
        .unwrap();
    run_to_its_end(cx, window, pane, code, in_tmux);
}

/// The pane's next client can be of the other kind, as when somebody has switched tmux on or
/// off since. That says nothing about the agent the loop started.
#[test]
fn a_run_is_in_tmux_if_its_own_client_was() {
    for in_tmux in [false, true] {
        let _tmux = in_tmux.then(TmuxClients::install);
        with_app(|cx, window| {
            let (pid, _, pane) = fire_cmd_loop(cx, window);
            end_client(cx, window, pane, 255, !in_tmux);
            status_tick(cx, window);
            heartbeat(cx, window);
            let goes_on = tracked(cx, window, pane);
            assert_eq!(goes_on, in_tmux, "its own client in tmux: {in_tmux}");
            assert_eq!(panes(cx, window, pid), 1);
        });
    }
}

#[test]
fn a_run_goes_on_once_its_connection_is_back() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, pane) = fire_cmd_loop(cx, window);
        // Nothing has recorded that yet.
        lose_connection(cx, window, pane);
        next_due_tick(cx, window, idx);
        assert!(tracked(cx, window, pane), "the run ended with its client");
        assert_eq!(panes(cx, window, pid), 1);
        let _kill = reconnect(cx, window, pane);
        gets_through(cx, window, idx, pane);
    });
}

/// Restart takes the old client away and leaves the new one to the project's connect.
#[test]
fn a_run_goes_on_while_its_project_connects() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, pane) = fire_cmd_loop(cx, window);
        lose_connection(cx, window, pane);
        window
            .update(cx, |app, window, cx| {
                app.reconnecting.insert(pane, 1);
                app.remote_connecting.insert(pid);
                app.workspace.instance_mut(pane).unwrap().tmux_session = Some("work".into());
                app.restart_agent(pane, window, cx);
            })
            .unwrap();
        still_connecting(cx, window, pane);
        window
            .update(cx, |app, _, _| {
                let started = !app.terminals.is_empty() || !app.terminal_launching.is_empty();
                assert!(!started, "it didn't wait for its project");
                app.remote_connecting.remove(&pid);
                app.workspace.instance_mut(pane).unwrap().tmux_session = None;
            })
            .unwrap();
        let _kill = reconnect(cx, window, pane);
        gets_through(cx, window, idx, pane);
    });
}

/// ssh came up again and asks for a passphrase, which looks like a connection.
#[test]
fn a_run_goes_on_when_somebody_restarts_a_client_that_only_asks() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, pane) = fire_cmd_loop(cx, window);
        lose_connection(cx, window, pane);
        window
            .update(cx, |app, _, _| app.terminals.remove(&pane))
            .unwrap();
        let asks = TerminalView::has_visible_content;
        run_until(cx, window, pane, "/k echo passphrase", true, asks);
        window
            .update(cx, |app, window, cx| {
                app.reconnecting.insert(pane, 1);
                let launch = app.terminal_launches.get_mut(&pane).unwrap();
                launch.0 = Instant::now() - Duration::from_secs(5);
                app.tick(window, cx);
                assert!(!app.reconnecting.contains_key(&pane), "the fixture is off");
                // Nothing starts there before its project has connected.
                app.remote_connecting.insert(pid);
                app.workspace.instance_mut(pane).unwrap().tmux_session = Some("work".into());
            })
            .unwrap();
        let ended = restart(cx, window, pane);
        assert!(!ended, "Restart ended a session it isn't in");
        next_due_tick(cx, window, idx);
        assert_eq!(panes(cx, window, pid), 1, "a second agent started");
        assert!(tracked(cx, window, pane));
    });
}

/// Popped out before its new client has been there for long.
#[test]
fn a_run_goes_on_when_its_pane_pops_out_while_it_reconnects() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (_, idx, pane) = fire_cmd_loop(cx, window);
        lose_connection(cx, window, pane);
        let client = reconnect(cx, window, pane);
        window
            .update(cx, |app, window, cx| {
                app.host_outages
                    .dropped(Uuid::new_v4(), pane, Instant::now());
                app.pop_out_instance(pane, window, cx)
            })
            .unwrap();
        still_connecting(cx, window, pane);
        let counted = window
            .update(cx, |app, _, _| {
                app.host_outages.reconnected(pane, Instant::now()).is_some()
            })
            .unwrap();
        assert!(counted, "the feed says its host is back");
        gets_through(cx, window, idx, pane);

        // That one ends in its own window, and the next one starts there.
        window
            .update(cx, |app, _, _| app.reconnecting.insert(pane, 1))
            .unwrap();
        kill(cx, window, pane, &client.0);
        status_tick(cx, window);
        assert!(reconnecting(cx, window, pane), "nobody tries again");
        let _again = reconnect(cx, window, pane);
        gets_through(cx, window, idx, pane);
    });
}

/// The pane has no terminal until then.
#[test]
fn a_run_goes_on_while_its_new_client_waits_for_claudes_launch_check() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let _kill = Kill(installed(cx, window, pane));
        let _new = reconnect(cx, window, pane);
        gets_through(cx, window, idx, pane);
    });
}

/// Restart gives the pane a new client. What happens in it from then on is the person's.
#[test]
fn a_run_goes_on_once_somebody_has_attached_to_its_agent_again() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, pane) = fire_cmd_loop(cx, window);
        let first = installed(cx, window, pane);
        let _kill = Kill(first.clone());
        window
            .update(cx, |app, window, cx| {
                app.session_left.insert(pane, SessionLeft::Running);
                app.restart_agent(pane, window, cx);
            })
            .unwrap();
        let again = installed(cx, window, pane);
        let _kill_again = Kill(again.clone());
        assert_ne!(again.id, first.id);
        heartbeat(cx, window);
        assert!(tracked(cx, window, pane), "it's still attaching");

        again.write_input(b"there\r");
        wait_for(cx, window, "the new client to draw", |app, cx| {
            let view = app.terminals[&pane].read(cx);
            view.has_visible_content().then_some(())
        });
        window
            .update(cx, |app, _, _| {
                let launch = app.terminal_launches.get_mut(&pane).unwrap();
                launch.0 = Instant::now() - Duration::from_secs(5);
            })
            .unwrap();
        status_tick(cx, window);
        next_due_tick(cx, window, idx);
        assert_eq!(panes(cx, window, pid), 1, "a second agent started");
        assert!(tracked(cx, window, pane));

        // A turn in there isn't the loop's.
        again.mark_turn_submitted();
        again.write_input(b"mine\r");
        for status in [AgentStatus::Working, AgentStatus::Idle] {
            wait_for(cx, window, "the turn", |app, cx| {
                (app.terminals[&pane].read(cx).status() == status).then_some(())
            });
            heartbeat(cx, window);
        }
        assert_eq!(panes(cx, window, pid), 1, "the loop closed the pane");
        assert!(tracked(cx, window, pane), "the agent may still be at it");
    });
}

/// So does the spoken wake command.
#[test]
fn a_run_goes_on_when_its_detached_agent_is_woken() {
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, pane) = fire_cmd_loop(cx, window);
        end_client(cx, window, pane, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.session_left.insert(pane, SessionLeft::Running);
                assert!(app.ensure_instance_running(pane, window, cx));
            })
            .unwrap();
        let _kill = Kill(installed(cx, window, pane));
        next_due_tick(cx, window, idx);
        assert_eq!(panes(cx, window, pid), 1, "a second agent started");
        assert!(tracked(cx, window, pane));
    });
}

#[test]
fn a_turn_between_two_heartbeats_closes_its_exit_pane_and_frees_the_next_fire() {
    // In tmux too, as long as the loop's own client is there.
    let _tmux = TmuxClients::install();
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        heartbeat(cx, window);
        assert!(tracked(cx, window, pane));

        // The whole turn runs before the next heartbeat, which never sees it
        // Working. The app's status tick, which runs every second, does.
        run_turn(cx, window, pane, &session, |cx| status_tick(cx, window));

        // The next loop tick: its heartbeat, then whatever loop is due.
        window
            .update(cx, |app, window, cx| {
                app.loops[idx].last_run = Some(1);
                app.tick_loops(window, cx);
                assert!(
                    app.workspace.instance(pane).is_none(),
                    "an Exit loop whose turn fell between two heartbeats left its pane open"
                );
                let next = app
                    .workspace
                    .instances
                    .iter()
                    .find(|i| i.project_id == pid)
                    .map(|i| i.id)
                    .expect("the next scheduled fire was refused as still running");
                assert!(app.running_loops.contains_key(&next));
                // Stop the next fire's launch before it starts a real agent.
                app.close_instance_inner(next, "test", cx);
            })
            .unwrap();
    });
}

#[test]
fn a_startup_done_seen_after_the_submission_does_not_finish_the_run() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        heartbeat(cx, window);

        // Startup works and settles to Done before the loop's prompt goes in,
        // and no status tick runs until after the submission.
        work(cx, window, pane, &session, |_| {});
        wait_for(cx, window, "a startup Done", |app, cx| {
            (app.terminals[&pane].read(cx).status() == AgentStatus::Done).then_some(())
        });
        session.mark_turn_submitted();
        status_tick(cx, window);
        assert_eq!(status(cx, window, pane), AgentStatus::Done);
        heartbeat(cx, window);
        assert!(
            tracked(cx, window, pane),
            "a Done from before the loop's turn finished its run"
        );
    });
}

#[test]
fn a_turn_submitted_while_startup_still_works_waits_for_a_spell_of_its_own() {
    with_app(|cx, window| {
        let (pid, idx, _home) = claude_loop(cx, window);
        let pane = fire(cx, window, pid, idx, "cmd.exe", &["/d", "/q", "/c", "more"]);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        heartbeat(cx, window);

        // Startup is still Working when the loop's prompt goes in, a status
        // tick sees it, and it settles without running the task.
        session.write_input(b"esc to interrupt\r");
        wait_for(cx, window, "startup to work", |app, cx| {
            (app.terminals[&pane].read(cx).status() == AgentStatus::Working).then_some(())
        });
        session.mark_turn_submitted();
        status_tick(cx, window);
        session.write_input(&b"\r".repeat(80));
        wait_for(cx, window, "startup to settle", |app, cx| {
            matches!(
                app.terminals[&pane].read(cx).status(),
                AgentStatus::Idle | AgentStatus::Done
            )
            .then_some(())
        });
        heartbeat(cx, window);
        assert!(
            tracked(cx, window, pane),
            "startup's Working, still running when the prompt went in, finished the run"
        );

        // The turn itself works after that, and then finishes the run.
        work(cx, window, pane, &session, |cx| status_tick(cx, window));
        heartbeat(cx, window);
        window
            .update(cx, |app, _, _| {
                assert!(
                    app.workspace.instance(pane).is_none(),
                    "an Exit loop left its pane open after its turn"
                );
                assert!(!app.running_loops.contains_key(&pane));
            })
            .unwrap();
    });
}

/// A shell command that prints and then runs silently reads as Working from
/// its output, then Idle two seconds later while it still runs.
#[test]
fn a_command_gone_quiet_after_its_output_keeps_its_run() {
    a_command_goes_quiet_after(|_, _| {});
}

/// Nor does the end of another pane's session finish it, just when it has printed something.
#[test]
fn a_command_keeps_its_run_when_another_panes_session_ends() {
    let _probes = Probes::install();
    a_command_goes_quiet_after(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let other = Instance::shell(app.workspace.active_project.unwrap());
                let iid = other.id;
                app.workspace.add_instance(other);
                app.ask_after_session(iid, SessionTarget::new("work", None), cx);
            })
            .unwrap();
        answer(cx, Ok(false));
    });
}

/// The command of a loop's run prints something, then `meanwhile` happens, then it's quiet.
fn a_command_goes_quiet_after(meanwhile: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    with_app(|cx, window| {
        let (_, _, pane) = fire_cmd_loop(cx, window);
        let session = installed(cx, window, pane);
        let _kill = Kill(session.clone());
        heartbeat(cx, window);
        assert!(tracked(cx, window, pane));
        let idle = |cx: &mut TestAppContext, what: &str| {
            wait_for(cx, window, what, |app, cx| {
                (app.terminals[&pane].read(cx).status() == AgentStatus::Idle).then_some(())
            })
        };
        idle(cx, "the shell to start quiet");

        session.mark_turn_submitted();
        session.write_input(b"started\r");
        let reason = wait_for(cx, window, "the output to read as Working", |app, cx| {
            let view = app.terminals[&pane].read(cx);
            (view.status() == AgentStatus::Working).then(|| view.runtime_snapshot().reason)
        });
        assert_eq!(reason, TerminalStatusReason::RecentOutput);
        status_tick(cx, window);
        meanwhile(cx, window);
        idle(cx, "the output to go quiet");
        heartbeat(cx, window);
        assert!(
            tracked(cx, window, pane),
            "a command still running after its output went quiet finished the run"
        );
    });
}

#[test]
fn a_failed_launchs_fallback_shell_holds_the_loop_until_the_cap() {
    with_app(|cx, window| {
        // No preflight: the launch runs at once, fails, and a fallback shell
        // shows the error in the pane.
        let missing = AgentPreset {
            name: "Missing".into(),
            program: Some("muxel-no-such-program.exe".into()),
            ..AgentPreset::shell()
        };
        let (pid, idx) = exit_loop(cx, window, missing);
        let pane = window
            .update(cx, |app, window, cx| {
                app.fire_loop(idx, unix_now(), window, cx);
                let pane = app
                    .workspace
                    .instances
                    .iter()
                    .find(|i| i.project_id == pid)
                    .expect("the loop opened a pane")
                    .id;
                let view = app.terminals.get(&pane).expect("the fallback shell");
                assert!(view.read(cx).launch_error().is_some());
                pane
            })
            .unwrap();
        let _kill = window
            .update(cx, |app, _, cx| {
                Kill(app.terminals[&pane].read(cx).session().clone())
            })
            .unwrap();
        heartbeat(cx, window);
        assert!(
            tracked(cx, window, pane),
            "a failed launch's fallback shell doesn't hold the loop"
        );
        // A missing program can't open a pane at every fire.
        next_due_tick(cx, window, idx);
        assert_eq!(
            panes(cx, window, pid),
            1,
            "the next fire opened another pane"
        );
    });
}

/// A superseded launch ends the run. A failed one installs a fallback shell,
/// which the run adopts and holds until the cap, as an immediate launch's.
#[test]
fn a_claude_loop_run_adopts_only_what_its_own_launch_installs() {
    for case in ["superseded", "failed"] {
        with_app(|cx, window| {
            let (pid, idx, _home) = claude_loop(cx, window);
            let program = match case {
                "failed" => "muxel-no-such-program.exe",
                _ => "cmd.exe",
            };
            let pane = fire(cx, window, pid, idx, program, &["/d", "/q", "/c", "more"]);
            if case == "superseded" {
                // Relaunching the pane replaces the loop's launch with a new one.
                window
                    .update(cx, |app, window, cx| app.spawn_terminal(pane, window, cx))
                    .unwrap();
            }
            wait_for(cx, window, "the launch to finish", |app, _| {
                (app.terminals.contains_key(&pane) || app.failed_launches.contains_key(&pane))
                    .then_some(())
            });
            let _kill = window
                .update(cx, |app, _, cx| {
                    app.terminals
                        .get(&pane)
                        .map(|view| Kill(view.read(cx).session().clone()))
                })
                .unwrap();
            heartbeat(cx, window);
            assert_eq!(
                tracked(cx, window, pane),
                case == "failed",
                "{case}: the run outlived its launch, took another one's terminal, \
                 or dropped its fallback shell"
            );
        });
    }
}
