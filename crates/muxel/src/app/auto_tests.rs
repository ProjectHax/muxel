//! Where Auto types and presses Enter: into an input box that muxel has read as empty, and on
//! exactly its own message. The agent's screen is drawn into the pane as Claude and Codex draw
//! it; the program there only keeps it open.
use super::control_api::SUBMIT_DELAY_MS;
use super::default_markers;
use super::diff_refresh_tests::{Main, with_app};
use crate::test_support::{short_temp_path, show_output};
use gpui::{AppContext as _, Entity, TestAppContext};
use muxel_core::autopilot::{STABLE_TICKS_REQUIRED, WAITING_TICKS};
use muxel_terminal::{AgentStatus, CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Claude's own question. Its label has the box of a task that's left.
const QUESTION: &[&str] = &[
    "❯ Ask me which one comes first.",
    "────────────────────────────────────────",
    " ☐ Order",
    "",
    "Which one comes first?",
    "",
    "❯ 1. Alpha",
    "     Do Alpha.",
    "  2. Beta",
    "     Do Beta.",
    "  3. Type something.",
    "────────────────────────────────────────",
    "  4. Chat about this",
    "",
    "Enter to select · ↑/↓ to navigate · Esc to cancel",
];

/// Four wrapped descriptions put the highlight 19 nonempty rows from the bottom.
const LONG_QUESTION: &[&str] = &[
    " ☐ Order",
    "Which comes first?",
    "",
    "❯ 1. Parser",
    "     Read the input",
    "     and report any",
    "     syntax errors.",
    "  2. Editor",
    "     Show errors",
    "     beside each",
    "     affected line.",
    "  3. Tests",
    "     Cover errors",
    "     in the first",
    "     and last lines.",
    "  4. Docs",
    "     Explain how",
    "     to fix each",
    "     kind of error.",
    "Enter to select ·",
    "↑/↓ to navigate ·",
    "Esc to cancel",
];

/// It asks for permission, and what it said before is still on the screen.
const PERMISSION: &[&str] = &[
    "● Phase 1 is done. Want me to continue?",
    "",
    "❯ yes",
    "",
    "● Write(note.txt)",
    "",
    "────────────────────────────────────────",
    " Create file",
    " note.txt",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    "  1 hi",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    " Do you want to create note.txt?",
    " ❯ 1. Yes",
    "   2. Yes, and switch to accept edits",
    "   3. No",
    "",
    " Esc to cancel · Tab to amend",
];

/// Codex asks about its folder, in a pane that's too short for the answers.
const TRUST: &[&str] = &[
    "  Folder access",
    "  D:/demo",
    "",
    "  Trust this folder? Codex can read, edit, and run files here, subject to",
    "  your permission settings.",
];

/// Claude's plan, which offers no Esc.
const PLAN: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Ready to code?",
    "",
    " Here is Claude's plan:",
    " ╭────────────────────────────────╮",
    " │ 1. Fix the parser's error path │",
    " ╰────────────────────────────────╯",
    "",
    " Claude has written up a plan and is ready to execute. Would you like to",
    " proceed?",
    "",
    " ❯ 1. Yes, and auto-accept edits",
    "   2. Yes, and manually approve edits",
    "   3. No, keep planning",
];

/// The same, with the cursor on the second choice.
const PLAN_SECOND: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Claude has written up a plan and is ready to execute. Would you like to",
    " proceed?",
    "",
    "   1. Yes, and auto-accept edits",
    " ❯ 2. Yes, and manually approve edits",
    "   3. No, keep planning",
];

/// And on the third.
const PLAN_THIRD: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Claude has written up a plan and is ready to execute. Would you like to",
    " proceed?",
    "",
    "   1. Yes, and auto-accept edits",
    "   2. Yes, and manually approve edits",
    " ❯ 3. No, keep planning",
];

/// A permission question in a pane with 30 columns.
const NARROW: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "──────────────────────────────",
    " Create file",
    " settings_view.rs",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    "  1 //! The settings page.",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    " Do you want to create",
    " settings_view.rs?",
    " ❯ 1. Yes",
    "   2. Yes, and switch to",
    "      accept edits",
    "      (auto-approve file edits",
    "      and common file commands)",
    "      for this session",
    "      (shift+tab)",
    "   3. No",
    "",
    " Esc to cancel · Tab to amend",
];

/// Codex's question while a person writes notes on it. That's a prompt like its own, and a
/// status line of tmux's below can look like the one that muxel knows its own by.
const NOTES: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "  Question 1/1 (1 unanswered)",
    "  Which one?",
    "",
    "  › 1. Alpha  Do Alpha.",
    "    2. Beta   Do Beta.",
    "",
    "  › ▌\x1b[2mAdd notes\x1b[22m",
    "",
    "  tab or esc to clear notes | enter to submit answer",
    " demo-1 · agents",
];

/// A question that muxel doesn't know.
const UNKNOWN: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Which branch is it?",
    "",
    " ❯ main",
    "   A new one",
];

/// Claude's empty box, with a task that's left. `▌` is just before the cell the cursor is on;
/// without it the cursor is hidden.
pub(super) const PROMPT: &[&str] = &[
    "● Phase 1 is done.",
    "",
    "  ☐ Phase 2",
    "",
    "\x1b[90m────────────────────────────────────────\x1b[39m",
    "❯ ▌\x1b[2mTry \"fix lint errors\"\x1b[22m",
    "\x1b[90m────────────────────────────────────────\x1b[39m",
];

/// Codex's empty box, with a task that's left.
const CODEX_PROMPT: &[&str] = &[
    "• Phase 1 is done.",
    "",
    "  ☐ Phase 2",
    "",
    "› ▌\x1b[2mAsk Codex to do anything\x1b[22m",
    "",
    "  gpt-5.4 high · demo",
];

/// The same at its highest effort.
const CODEX_ULTRA_PROMPT: &[&str] = &[
    "• Phase 1 is done.",
    "",
    "  ☐ Phase 2",
    "",
    "» ▌\x1b[2mAsk Codex to do anything\x1b[22m",
    "",
    "  Daybreak Blue ultra · demo",
];

/// The same before 0.179, with a status line that muxel doesn't know. Nothing there proves where
/// its box ends.
const OLDER_CODEX_PROMPT: &[&str] = &[
    "• Phase 1 is done.",
    "",
    "  ☐ Phase 2",
    "",
    "› ▌\x1b[2mAsk Codex to do anything\x1b[22m",
    "",
    "  my own footer",
];

/// A shell beside a job of its own, with a prompt like Claude's.
const SHELL: &[&str] = &["[1] 4242", "3 pending", "❯ ▌"];

/// An agent whose box muxel can't read.
const OTHER_AGENT: &[&str] = &["Phase 1 is done.", "3 pending", "", "> ▌"];

/// `prompt` with `text` in its box, and the cursor behind it.
pub(super) fn holding(prompt: &[&str], text: &str) -> Vec<String> {
    let rows = prompt.iter().map(|row| match row.split_once('▌') {
        Some((mark, _)) => format!("{mark}{text}▌"),
        None => row.to_string(),
    });
    rows.collect()
}

/// What an agent writes to draw `rows`.
pub(super) fn drawn(rows: &[impl AsRef<str>]) -> String {
    let mut cursor = String::from("\x1b[?25l");
    let mut drawn = String::new();
    for (row, text) in rows.iter().enumerate() {
        let text = text.as_ref();
        if let Some((before, _)) = text.split_once('▌') {
            let column = before.chars().count() + 1;
            cursor = format!("\x1b[?25h\x1b[{};{column}H", row + 1);
        }
        drawn += &format!("{}\x1b[K\r\n", text.replace('▌', ""));
    }
    format!("\x1b[?2004h\x1b[H{drawn}\x1b[J{cursor}")
}

struct Pane {
    id: Uuid,
    view: Entity<TerminalView>,
    session: Arc<TerminalSession>,
    dir: PathBuf,
}

/// What a pane runs: it says `ready`, waits for a file `late` in `dir`, writes something and
/// then the file `shown`. As an agent, or as a `shell` that stays once its program has ended.
#[cfg(windows)]
fn program(dir: &Path, shell: bool) -> (String, Vec<String>) {
    let script = "@echo off\r\n:wait\r\nif not exist late (ping -n 2 127.0.0.1 >nul & goto wait)\r\n\
                  echo Do you want it?\r\necho.>shown\r\nping -n 600 127.0.0.1 >nul\r\n";
    std::fs::write(dir.join("wait.cmd"), script).unwrap();
    let stays = if shell { "/K" } else { "/C" };
    let line = r"echo ready& cmd /D /Q /C .\wait.cmd";
    let args = ["/D", "/Q", stays, line].map(String::from);
    ("cmd.exe".into(), args.to_vec())
}

/// The same. The shell is one at a host.
#[cfg(unix)]
fn program(dir: &Path, shell: bool) -> (String, Vec<String>) {
    let script = "#!/bin/sh\nstty -echo; echo ready; while [ ! -e late ]; do sleep 0.2; done\n\
                  echo 'Do you want it?'; : >shown; sleep 600\n";
    let program = dir.join(if shell { "ssh" } else { "agent" });
    crate::test_support::write_program(&program, script);
    (program.to_string_lossy().into_owned(), Vec::new())
}

impl Pane {
    /// Open a pane that muxel started `agent` in, or only a shell.
    fn open(cx: &mut TestAppContext, main: &Main, agent: Option<&str>) -> Self {
        let dir = short_temp_path();
        std::fs::create_dir(&dir).unwrap();
        let (program, args) = program(&dir, agent.is_none());
        let (working, blocked) = default_markers(agent.or(Some(&program)));
        let spec = CommandSpec::program(program, args)
            .with_cwd(dir.to_string_lossy())
            .with_status_program(agent.map(String::from))
            .with_markers(working, blocked);
        let id = Uuid::new_v4();
        let view = main.update(cx, |app, window, cx| {
            // The repeat-limit message fills 80 columns. Leave room to erase to end of line.
            let launch = TerminalLaunch::spawn(spec, (100, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx));
            app.terminals.insert(id, view.clone());
            view
        });
        let session = view.read_with(cx, |view, _| view.session().clone());
        let pane = Self {
            id,
            view,
            session,
            dir,
        };
        pane.until(cx, "it never started", |view| {
            view.visible_text().contains("ready")
        });
        pane
    }

    fn until(&self, cx: &mut TestAppContext, what: &str, done: impl Fn(&TerminalView) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.view.read_with(cx, |view, _| done(view)) {
            let screen = self.view.read_with(cx, |view, _| view.visible_text());
            assert!(Instant::now() < deadline, "{what}: {screen}");
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Draw `rows`, in no time.
    fn show(&self, rows: &[impl AsRef<str>]) {
        self.session.process_probe_output(drawn(rows).as_bytes());
    }

    /// Draw `rows`, and let the agent be still.
    fn draw(&self, cx: &mut TestAppContext, rows: &[impl AsRef<str>]) {
        self.show(rows);
        // The status follows.
        self.session.clear_bell();
        cx.run_until_parked();
        self.until(cx, "it never came to rest", |view| {
            view.status() != AgentStatus::Working
        });
        // The screen isn't read for it again within 50 ms.
        std::thread::sleep(Duration::from_millis(60));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    fn switch_auto_on(&self, cx: &mut TestAppContext, main: &Main) {
        main.update(cx, |app, _, cx| app.toggle_auto_continue(self.id, cx));
    }

    /// Give Auto `ticks` seconds, or until it types or presses Enter. Whether it did.
    fn acts(&self, cx: &mut TestAppContext, main: &Main, ticks: u32) -> bool {
        let before = self.session.input_rev();
        for _ in 0..ticks {
            show_output(cx, &self.session);
            main.update(cx, |app, _, cx| app.tick_auto_continue(cx));
            cx.run_until_parked();
            if self.session.input_rev() != before {
                return true;
            }
        }
        false
    }

    /// Switch Auto on over `prompt`, and let it type.
    fn gets_the_message(&self, cx: &mut TestAppContext, main: &Main, prompt: &[&str]) {
        self.draw(cx, prompt);
        self.switch_auto_on(cx, main);
        assert!(!self.acts(cx, main, 1), "it was too quick");
        assert!(self.acts(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
        assert!(!self.session.has_submitted_turn(), "that was Enter");
    }

    /// Whether Enter follows the message in its time.
    fn enters(&self, cx: &mut TestAppContext) -> bool {
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
        show_output(cx, &self.session);
        self.session.has_submitted_turn()
    }

    /// Whether Enter follows the message for as long as Auto looks for it.
    fn enters_late(&self, cx: &mut TestAppContext) -> bool {
        cx.executor().advance_clock(Duration::from_secs(3));
        show_output(cx, &self.session);
        self.session.has_submitted_turn()
    }

    /// Give Auto three minutes. What it did wrong, if it has to do nothing but tell the person
    /// `told` times.
    fn waits(&self, cx: &mut TestAppContext, main: &Main, told: usize) -> Option<String> {
        if self.acts(cx, main, 3 * WAITING_TICKS) {
            return Some(format!("Enter: {}", self.enters(cx)));
        }
        let times = Self::told(cx, main);
        (times != told).then(|| format!("told {times} times"))
    }

    /// How often Auto told the person what it waits for.
    fn told(cx: &mut TestAppContext, main: &Main) -> usize {
        main.update(cx, |app, _, _| {
            let titles = app.notifications.iter().map(|n| &n.title);
            let waiting = "Auto-continue is waiting for ";
            titles.filter(|title| title.starts_with(waiting)).count()
        })
    }
}

/// A pane that muxel started `agent` in, or only a shell.
fn with_pane(agent: Option<&str>, run: impl FnOnce(&mut TestAppContext, &Main, &Pane)) {
    with_app(|cx, main, _| {
        let pane = Pane::open(cx, main, agent);
        run(cx, main, &pane);
        main.update(cx, |app, _, _| app.auto.clear());
        pane.session.kill();
        pane.until(cx, "it didn't end", TerminalView::exited);
        let _ = std::fs::remove_dir_all(&pane.dir);
    });
}

/// Whoever started the agent.
#[test]
fn auto_types_into_an_empty_box_and_presses_enter() {
    let prompts = [
        ("claude", PROMPT),
        ("codex", CODEX_PROMPT),
        ("codex", CODEX_ULTRA_PROMPT),
    ];
    for (agent, prompt) in prompts {
        for agent in [Some(agent), None] {
            with_pane(agent, |cx, main, pane| {
                pane.gets_the_message(cx, main, prompt);
                pane.show(&holding(prompt, "continue"));
                assert!(pane.enters(cx), "{agent:?} never got its Enter: {prompt:?}");
            });
        }
    }
}

const RESUMING: &str = "● Usage limit reached · continuing automatically at 2:19pm · esc to cancel";
const RESET: &str = "⚠ Usage limit reached · limit resets 2:19pm";
const RESUME_FOOTER: &str = "Continuing automatically at 2:19pm · Esc to cancel";

#[test]
fn auto_leaves_claude_to_continue_on_its_own() {
    with_pane(Some("claude"), |cx, main, pane| {
        let mut history = vec![
            "  ☐ Phase 2",
            "● Read(plan.md)",
            "  ⎿  You've hit your 5-hour limit · resets 9:30pm (America/Phoenix)",
            "     /usage-credits to finish what you're working on.",
            "✻ Worked for 2m 3s",
        ];
        let prompt = &PROMPT[4..];
        pane.draw(
            cx,
            &[&history[..], prompt, &[RESET, RESUME_FOOTER]].concat(),
        );
        pane.switch_auto_on(cx, main);
        assert_eq!(pane.waits(cx, main, 0), None);

        history.push(RESUMING);
        pane.draw(cx, &[&history[..], prompt].concat());
        assert_eq!(pane.waits(cx, main, 0), None);
        assert!(main.update(cx, |app, _, _| app.auto_continue_on(pane.id)));

        // The old notice and a reset time alone don't promise another turn.
        history.push("● Phase 1 is done.");
        let resumed = [&history[..], prompt, &[RESET]].concat();
        pane.draw(cx, &resumed);
        assert!(pane.acts(cx, main, 2 * STABLE_TICKS_REQUIRED));
        pane.show(&holding(&resumed, "continue"));
        assert!(pane.enters(cx));
    });
}

#[test]
fn auto_leaves_claude_to_continue_again_even_without_the_footer() {
    with_pane(Some("claude"), |cx, main, pane| {
        let mut history = vec![
            "  ☐ Phase 2",
            "● Usage limit reached again · continuing automatically at 5:30am · esc to cancel",
            "  ⎿  You've hit your 5-hour limit · resets 5:30am (America/Phoenix)",
            "✻ Churned for 0s",
        ];
        let prompt = &PROMPT[4..];
        let footer = [
            "⚠ Usage limit reached · limit resets 5:30am",
            "Continuing automatically at 5:30am · Esc to cancel",
        ];
        pane.draw(cx, &[&history[..], prompt, &footer].concat());
        pane.switch_auto_on(cx, main);
        assert_eq!(pane.waits(cx, main, 0), None);
        pane.draw(cx, &[&history[..], prompt].concat());
        assert_eq!(pane.waits(cx, main, 0), None);

        history.push("❯ Go on with the plan.");
        pane.draw(cx, &[&history[..], prompt].concat());
        assert!(pane.acts(cx, main, 2 * STABLE_TICKS_REQUIRED));
    });
}

#[test]
fn auto_leaves_claude_to_continue_even_between_typing_and_enter() {
    with_pane(Some("claude"), |cx, main, pane| {
        pane.gets_the_message(cx, main, PROMPT);
        let mut rows = holding(PROMPT, "continue");
        rows.push(RESET.into());
        rows.push(RESUME_FOOTER.into());
        pane.show(&rows);
        assert!(!pane.enters(cx));
        assert!(!pane.enters_late(cx));
    });
}

#[test]
fn auto_ignores_quoted_claude_usage_limit_lines_in_codex() {
    with_pane(Some("codex"), |cx, main, pane| {
        let mut rows = vec![RESUMING];
        rows.extend_from_slice(CODEX_PROMPT);
        pane.draw(cx, &rows);
        pane.switch_auto_on(cx, main);
        assert!(pane.acts(cx, main, 2 * STABLE_TICKS_REQUIRED));
    });
}

/// A custom launcher gives Auto no Claude markers and no earlier input box.
#[test]
fn auto_skips_numbered_choices_under_a_custom_launcher() {
    with_pane(Some("cmd.exe"), |cx, main, pane| {
        pane.draw(cx, PLAN);
        pane.switch_auto_on(cx, main);
        assert!(!pane.acts(cx, main, 10), "typed into the plan");
        pane.draw(cx, LONG_QUESTION);
        assert!(!pane.acts(cx, main, 10), "typed into the question");
    });
}

#[test]
fn auto_withholds_enter_from_a_choice_under_a_custom_launcher() {
    with_pane(Some("cmd.exe"), |cx, main, pane| {
        pane.gets_the_message(cx, main, OTHER_AGENT);
        pane.show(LONG_QUESTION);
        assert!(!pane.enters(cx));
        assert!(!pane.enters_late(cx));
    });
}

/// Enter takes the first choice, and that's for a person to say, whoever started the agent and
/// whenever Auto is switched on. It tells them of it where the pane's status doesn't.
#[test]
fn auto_leaves_an_agents_questions_to_the_person() {
    let mut wrong = Vec::new();
    for (what, card, agent, told) in [
        ("question", QUESTION, "claude", [0, 1]),
        ("permission", PERMISSION, "claude", [0, 1]),
        ("permission in a narrow pane", NARROW, "claude", [0, 1]),
        ("a plan", PLAN, "claude", [0, 1]),
        ("a plan, second choice", PLAN_SECOND, "claude", [1, 1]),
        ("a plan, third choice", PLAN_THIRD, "claude", [1, 1]),
        ("a question unknown to muxel", UNKNOWN, "claude", [1, 1]),
        // No task is left there, so Auto has nothing to wait with.
        ("folder trust", TRUST, "codex", [0, 0]),
        ("notes on a question", NOTES, "codex", [1, 1]),
    ] {
        for (agent, told) in [Some(agent), None].into_iter().zip(told) {
            with_pane(agent, |cx, main, pane| {
                pane.draw(cx, card);
                pane.switch_auto_on(cx, main);
                let did = pane.waits(cx, main, told);
                wrong.extend(did.map(|did| format!("{what}, started as {agent:?}: {did}")));
            });
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The agent has ended, or it was a script that said "3 pending".
#[test]
fn auto_types_nothing_into_a_shell() {
    with_pane(None, |cx, main, pane| {
        pane.draw(cx, SHELL);
        pane.switch_auto_on(cx, main);
        assert_eq!(pane.waits(cx, main, 1), None);
        // Claude is started there.
        pane.draw(cx, PROMPT);
        assert!(pane.acts(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
    });
}

/// The question comes up between the message and its Enter. The message is still in the box
/// after the answer. By then it's for the person to send, like any other text there.
#[test]
fn a_question_gets_no_enter_and_neither_does_the_message_after_the_answer() {
    for (agent, at_once) in [
        (Some("claude"), true),
        (Some("claude"), false),
        (None, true),
        (None, false),
    ] {
        with_pane(agent, |cx, main, pane| {
            pane.gets_the_message(cx, main, PROMPT);
            pane.show(PERMISSION);
            assert!(!pane.enters(cx), "it pressed Enter on the question");
            if !at_once {
                assert!(!pane.enters_late(cx), "it did in the end");
            }
            pane.session.write_input(b"3");
            pane.draw(cx, &holding(PROMPT, "continue"));
            assert_eq!(pane.waits(cx, main, 1), None, "{agent:?}, {at_once}");
        });
    }
}

/// Some agents are slow to show it.
#[test]
fn auto_looks_for_its_message_for_three_seconds() {
    for in_time in [true, false] {
        with_pane(Some("claude"), |cx, main, pane| {
            let on_its_way = |cx: &mut TestAppContext| {
                main.update(cx, |app, _, _| app.pending_inputs.pending().len())
            };
            pane.gets_the_message(cx, main, PROMPT);
            assert!(!pane.enters(cx), "there's nothing to send yet");
            if in_time {
                cx.executor().advance_clock(Duration::from_secs(1));
            } else {
                assert!(!pane.enters_late(cx), "there's still nothing to send");
            }
            cx.run_until_parked();
            // Quit and Restart ask about it as long as its Enter can come.
            assert_eq!(on_its_way(cx), usize::from(in_time));
            pane.show(&holding(PROMPT, "continue"));
            assert_eq!(pane.enters(cx), in_time);
            assert_eq!(on_its_way(cx), 0);
            if !in_time {
                assert_eq!(pane.waits(cx, main, 1), None);
            }
        });
    }
}

/// With their key it's their text, even if it looks the same but for a space. Auto doesn't
/// type its message behind it, either.
#[test]
fn auto_presses_no_enter_after_somebody_elses_key() {
    for (agent, prompt, message, keys, after) in [
        (
            "claude",
            PROMPT,
            r#"review "My Docs""#,
            "\x1b[D\x7f",
            holding(PROMPT, r#"review "MyDocs""#),
        ),
        (
            "claude",
            PROMPT,
            "continue",
            "\x1b[D",
            holding(PROMPT, "continue"),
        ),
        // Here Auto knows only that there's text.
        (
            "grok",
            OTHER_AGENT,
            "continue",
            "\x1b[D",
            holding(OTHER_AGENT, "continue"),
        ),
        // A question came up, and they write the same in its notes.
        (
            "codex",
            CODEX_PROMPT,
            "/goal",
            "\t/goal",
            holding(NOTES, "/goal"),
        ),
    ] {
        with_pane(Some(agent), |cx, main, pane| {
            main.update(cx, |app, _, _| {
                app.settings.auto_continue_message = message.into();
            });
            pane.gets_the_message(cx, main, prompt);
            pane.session.write_input(keys.as_bytes());
            pane.show(&after);
            assert!(!pane.enters(cx), "it sent {message:?}");
            assert_eq!(pane.waits(cx, main, 1), None, "{message:?}");
        });
    }
}

/// The wheel can bring an earlier prompt back, and another tmux client can type.
#[test]
fn auto_presses_enter_on_nothing_but_its_message() {
    for (message, text) in [
        ("continue", "an earlier prompt"),
        ("continue", "continue with phase 3"),
        ("continue", "contin"),
        // "Delete" is what's left of "do not delete".
        ("不要删除", "删除"),
    ] {
        with_pane(Some("claude"), |cx, main, pane| {
            main.update(cx, |app, _, _| {
                app.settings.auto_continue_message = message.into();
            });
            pane.gets_the_message(cx, main, PROMPT);
            pane.show(&holding(PROMPT, text));
            assert!(!pane.enters(cx), "it sent {text:?}");
            assert_eq!(pane.waits(cx, main, 1), None, "{text}");
        });
    }
    // The box wraps a longer one, and a cell leaves out an accent that's a character of its own.
    let wrapped = "weiter mit Phase zwei,\x1b[K\r\n  dann prüfe alles";
    for (message, shown, cursor) in [
        (
            "weiter mit Phase zwei, dann prüfe alles",
            wrapped,
            "\x1b[7;19H",
        ),
        ("re\u{301}sume\u{301}", "re\u{301}sume\u{301}", ""),
    ] {
        with_pane(Some("claude"), |cx, main, pane| {
            main.update(cx, |app, _, _| {
                app.settings.auto_continue_message = message.into();
            });
            pane.gets_the_message(cx, main, PROMPT);
            pane.show(&holding(PROMPT, shown));
            pane.session.process_probe_output(cursor.as_bytes());
            assert!(pane.enters(cx), "it never sent {message:?}");
        });
    }
}

#[test]
fn auto_waits_for_text_that_a_person_has_not_sent() {
    // The last one is an earlier prompt that Up brought back, with the cursor before it.
    let drafts = [("", "half a prompt▌"), ("\x1b[A", "▌an earlier prompt")];
    for (keys, draft) in drafts {
        with_pane(Some("claude"), |cx, main, pane| {
            pane.session.write_input(keys.as_bytes());
            let mut rows: Vec<String> = PROMPT.iter().map(|row| row.to_string()).collect();
            rows[5] = format!("❯ {draft}");
            pane.draw(cx, &rows);
            pane.switch_auto_on(cx, main);
            assert_eq!(pane.waits(cx, main, 1), None, "{draft}");
        });
    }
    // muxel can't read this one's box, so it goes by the keys.
    with_pane(Some("pi"), |cx, main, pane| {
        pane.gets_the_message(cx, main, OTHER_AGENT);
        assert!(pane.enters(cx), "it never pressed Enter");
        pane.session.write_input(b"half a prompt");
        assert_eq!(pane.waits(cx, main, 1), None);
    });
}

/// Any output of a shell's looks like work, such as a clock at the lower edge.
#[test]
fn a_clock_neither_holds_up_what_auto_tells_nor_repeats_it() {
    let question = UNKNOWN.iter().map(|row| row.to_string()).collect();
    for waits_for in [question, holding(PROMPT, "half a prompt")] {
        with_pane(None, |cx, main, pane| {
            pane.draw(cx, PROMPT);
            pane.switch_auto_on(cx, main);
            assert!(!pane.acts(cx, main, 1), "it was too quick");
            for minute in 1..=4 {
                let mut rows: Vec<String> = waits_for.clone();
                rows.push(format!("  12:0{minute}"));
                pane.show(&rows);
                // The status follows.
                pane.session.clear_bell();
                pane.until(cx, "the clock looked like no work", |view| {
                    view.status() == AgentStatus::Working
                });
                assert!(!pane.acts(cx, main, 1), "it typed into {rows:?}");
                pane.draw(cx, &rows);
                let ticks = WAITING_TICKS * 2 / 5;
                assert!(!pane.acts(cx, main, ticks), "it typed into {rows:?}");
            }
            assert_eq!(Pane::told(cx, main), 1, "{waits_for:?}");
        });
    }
}

/// What they write isn't something that the agent has left to do.
#[test]
fn auto_tells_nobody_of_a_draft_in_a_finished_pane() {
    with_pane(Some("claude"), |cx, main, pane| {
        let done = PROMPT.iter().filter(|row| !row.contains('☐')).copied();
        let finished: Vec<&str> = done.collect();
        pane.draw(cx, &holding(&finished, "Should I continue?"));
        pane.switch_auto_on(cx, main);
        assert_eq!(pane.waits(cx, main, 0), None);
    });
}

/// Where muxel can't read the box, it goes by the keys. Not all of them are a draft.
#[test]
fn auto_tells_a_draft_from_an_answer_and_a_shortcut() {
    for (before, answer, goes_on) in [
        ("", "1", true),
        ("", "\r", true),
        ("\t", "", true),
        ("half a prompt", "1", false),
        ("half a prompt", "\r", false),
    ] {
        // Its reports are ones that muxel takes for its status.
        with_pane(Some("grok"), |cx, main, pane| {
            pane.draw(cx, OTHER_AGENT);
            pane.session.write_input(before.as_bytes());
            pane.session
                .process_probe_output(b"\x1b]7501;state=blocked:kind=permission\x07");
            pane.session.clear_bell();
            pane.until(cx, "it never asked", |view| {
                view.status() == AgentStatus::Blocked
            });
            if answer == "\r" {
                pane.session.mark_turn_submitted();
            }
            pane.session.write_input(answer.as_bytes());
            pane.session
                .process_probe_output(b"\x1b]7501;state=idle\x07");
            pane.draw(cx, OTHER_AGENT);
            pane.switch_auto_on(cx, main);
            let typed = pane.acts(cx, main, WAITING_TICKS / 2);
            assert_eq!(typed, goes_on, "{before:?}, then {answer:?}");
        });
    }
}

#[test]
fn auto_leaves_a_pane_alone_whose_program_has_exited() {
    with_pane(Some("claude"), |cx, main, pane| {
        pane.draw(cx, PROMPT);
        pane.switch_auto_on(cx, main);
        pane.session.kill();
        pane.until(cx, "it didn't end", TerminalView::exited);
        assert_eq!(pane.waits(cx, main, 0), None);
    });
}

/// A pane without the focus shows its output up to 250 ms late.
#[test]
fn auto_withholds_enter_from_output_that_the_pane_does_not_show_yet() {
    with_pane(Some("claude"), |cx, main, pane| {
        pane.gets_the_message(cx, main, PROMPT);
        pane.show(&holding(PROMPT, "continue"));
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS - 100));
        cx.run_until_parked();
        std::fs::write(pane.dir.join("late"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !pane.dir.join("shown").exists() {
            assert!(Instant::now() < deadline, "the program wrote nothing");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(pane.session.output_unparsed(), "the pane shows it already");
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(
            !pane.session.has_submitted_turn(),
            "it pressed Enter before the question showed"
        );
    });
}

/// The menu of commands comes up below the message, in place of what muxel knows Codex's box by.
#[test]
fn auto_sends_a_command_from_under_its_menu() {
    with_pane(Some("codex"), |cx, main, pane| {
        main.update(cx, |app, _, _| {
            app.settings.auto_continue_message = "/compact".into();
        });
        pane.gets_the_message(cx, main, CODEX_PROMPT);
        let mut rows = holding(CODEX_PROMPT, "/compact");
        rows[6] = "  /compact  summarize the chat".into();
        pane.show(&rows);
        assert!(pane.enters(cx), "it never pressed Enter");
    });
}

/// Once there's text in it, only the text itself shows that it's Codex's prompt.
#[test]
fn auto_sends_its_message_alone_in_an_older_codex() {
    for (text, sent) in [("continue", true), ("continue with phase 3", false)] {
        with_pane(Some("codex"), |cx, main, pane| {
            pane.gets_the_message(cx, main, OLDER_CODEX_PROMPT);
            pane.show(&holding(OLDER_CODEX_PROMPT, text));
            assert_eq!(pane.enters(cx), sent, "{text:?}");
            assert_eq!(pane.enters_late(cx), sent, "{text:?}, in the end");
        });
    }
}
