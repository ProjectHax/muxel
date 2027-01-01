//! Guards for a startup turn. PTY silence is not an application's input-ready signal.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

const IDLE: u8 = 0;
const PENDING: u8 = 1;
const INTERRUPTED: u8 = 2;

/// A launch can be interrupted before its view arms startup automation.
#[derive(Default)]
pub(crate) struct InputState(AtomicU8);

impl InputState {
    pub(crate) fn begin(self: &Arc<Self>) -> PendingInput {
        let _ = self
            .0
            .compare_exchange(IDLE, PENDING, Ordering::AcqRel, Ordering::Acquire);
        PendingInput {
            state: self.clone(),
        }
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.load(Ordering::Acquire) == PENDING
    }

    pub(crate) fn interrupt(&self) {
        self.0.store(INTERRUPTED, Ordering::Release);
    }
}

/// Why startup automation gave up on its task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskNotStarted {
    /// The agent asks this.
    Asked(StartupQuestion),
    /// Someone used the keyboard before startup finished.
    KeyboardInput { pasted: bool },
    /// In tmux the agent's pane doesn't have the keyboard. When the task is `typed`, only its
    /// Enter is missing. The agent is `gone` when it ended or its pane went to another session.
    NoKeyboard { typed: bool, gone: bool },
}

/// What the agent asked when startup automation gave up on its task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupQuestion {
    /// Whether to trust the folder.
    FolderTrust,
    /// Something muxel can't name.
    Other,
}

/// Owned by the automation while it can still write.
pub(crate) struct PendingInput {
    state: Arc<InputState>,
}

impl PendingInput {
    pub(crate) fn interrupted(&self) -> bool {
        self.state.0.load(Ordering::Acquire) == INTERRUPTED
    }
}

impl Drop for PendingInput {
    fn drop(&mut self) {
        let _ = self
            .state
            .0
            .compare_exchange(PENDING, IDLE, Ordering::AcqRel, Ordering::Acquire);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgumentStep {
    Wait,
    Started,
    Unconfirmed,
}

/// Decides when a task passed as a launch argument has become a turn. muxel
/// types nothing for it, so all it can do is watch.
pub(crate) struct ArgumentReceipt {
    /// When the turn was first seen (unix ms).
    pub(crate) began_at: Option<i64>,
    patience: Duration,
    waiting_since: Duration,
}

impl ArgumentReceipt {
    pub(crate) fn new(patience: Duration) -> Self {
        Self {
            began_at: None,
            patience,
            waiting_since: Duration::ZERO,
        }
    }

    /// One look at the agent. `held` says it is still starting, or waits at a
    /// card that only a person answers. `turn` is set once it has begun a turn,
    /// and says whether that is the task's.
    pub(crate) fn observe(
        &mut self,
        elapsed: Duration,
        held: bool,
        turn: Option<bool>,
    ) -> ArgumentStep {
        if held {
            self.waiting_since = elapsed;
        }
        let late = elapsed.saturating_sub(self.waiting_since) >= self.patience;
        match turn {
            Some(true) => ArgumentStep::Started,
            // Codex drops the task when its trust card is declined, and someone
            // can then start a conversation of their own from there.
            Some(false) => ArgumentStep::Unconfirmed,
            None if late => ArgumentStep::Unconfirmed,
            None => ArgumentStep::Wait,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Interrupted,
    NotReady,
    NotAccepted,
    UnsupportedProvider,
    WriteFailed,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AcceptanceAction {
    Observe,
    RetryEnter,
    Accepted,
    Failed,
}

/// How long after its Enter a task has to show provider evidence of acceptance.
pub(crate) const ACCEPTANCE_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct Acceptance {
    considered_retry: bool,
}

impl Acceptance {
    pub(crate) fn can_retry(&self) -> bool {
        !self.considered_retry
    }

    /// A positive provider receipt wins. Missing evidence never becomes success,
    /// and the one retry requires a provider-specific retained-editor proof.
    pub(crate) fn observe(
        &mut self,
        elapsed: Duration,
        accepted: bool,
        retryable: bool,
    ) -> AcceptanceAction {
        if accepted {
            return AcceptanceAction::Accepted;
        }
        if elapsed >= ACCEPTANCE_WINDOW {
            return AcceptanceAction::Failed;
        }
        if elapsed >= Duration::from_secs(5) && !self.considered_retry {
            self.considered_retry = true;
            if retryable {
                return AcceptanceAction::RetryEnter;
            }
        }
        AcceptanceAction::Observe
    }
}

pub(crate) struct Guard {
    expected_revision: u64,
    deadline: Option<Duration>,
    ready_since: Option<Duration>,
    stopped: Option<Stop>,
    control_turn: Option<muxel_core::control::StartupTurnOwner>,
    launch: Option<uuid::Uuid>,
    pending_input: Option<PendingInput>,
}

impl Guard {
    pub(crate) fn new(revision: u64, deadline: Option<Duration>) -> Self {
        Self {
            expected_revision: revision,
            deadline,
            ready_since: None,
            stopped: None,
            control_turn: None,
            launch: None,
            pending_input: None,
        }
    }

    pub(crate) fn with_pending_input(mut self, pending: PendingInput) -> Self {
        self.pending_input = Some(pending);
        self
    }

    pub(crate) fn input_finished(&mut self) {
        self.pending_input = None;
    }

    pub(crate) fn with_control_turn(
        mut self,
        owner: Option<muxel_core::control::StartupTurnOwner>,
    ) -> Self {
        self.control_turn = owner;
        self
    }

    pub(crate) fn submitted(&self, at: i64) {
        if let (Some(owner), Some(launch)) = (&self.control_turn, self.launch) {
            owner.submitted(at, launch);
        }
    }

    pub(crate) fn with_launch(mut self, launch: uuid::Uuid) -> Self {
        self.launch = Some(launch);
        self.record_guard();
        self
    }

    fn record_guard(&self) {
        if let (Some(owner), Some(launch)) = (&self.control_turn, self.launch) {
            owner.record_guard(launch, self.expected_revision);
        }
    }

    pub(crate) fn record_paste(&self, may_have_pasted: bool) {
        if let Some(owner) = &self.control_turn {
            owner.record_paste(may_have_pasted);
        }
    }

    pub(crate) fn write_error(&self, error: String) {
        if let Some(owner) = &self.control_turn {
            owner.write_error(error);
        }
    }

    pub(crate) fn blocked(&mut self, blocker: muxel_core::control::StartupBlocker) {
        if let Some(owner) = &self.control_turn {
            owner.blocked(blocker);
        }
        self.fail(Stop::NotReady);
    }

    pub(crate) fn enter_admitted(&mut self, at: i64) {
        // Readiness has its own deadline; acceptance gets a separate bounded
        // observation window after the actual Enter, even after a slow boot.
        self.deadline = None;
        if let Some(owner) = &self.control_turn {
            owner.enter_admitted(at);
        }
    }

    pub(crate) fn fail(&mut self, reason: Stop) {
        self.stopped = Some(reason);
        if let Some(owner) = &self.control_turn {
            use muxel_core::control::StartupFailure;
            let failure = match reason {
                Stop::NotReady => StartupFailure::NotReady,
                Stop::NotAccepted => StartupFailure::NotAccepted,
                Stop::WriteFailed => StartupFailure::WriteFailed,
                Stop::UnsupportedProvider => StartupFailure::UnsupportedProvider,
                Stop::Interrupted => return,
            };
            owner.fail(failure);
        }
    }

    pub(crate) fn check(&mut self, elapsed: Duration, revision: u64) -> Result<(), Stop> {
        if let Some(reason) = self.stopped {
            return Err(reason);
        }
        let reason = if self
            .pending_input
            .as_ref()
            .is_some_and(|pending| pending.interrupted())
            || self
                .control_turn
                .as_ref()
                .is_some_and(|owner| !owner.is_pending())
            || revision != self.expected_revision
        {
            Some(Stop::Interrupted)
        } else if self.deadline.is_some_and(|deadline| elapsed >= deadline) {
            Some(Stop::NotReady)
        } else {
            None
        };
        if let Some(reason) = reason {
            self.fail(reason);
            return Err(reason);
        }
        Ok(())
    }

    pub(crate) fn ready(
        &mut self,
        elapsed: Duration,
        revision: u64,
        ready: bool,
    ) -> Result<bool, Stop> {
        self.check(elapsed, revision)?;
        if !ready {
            self.ready_since = None;
            return Ok(false);
        }
        let since = *self.ready_since.get_or_insert(elapsed);
        Ok(elapsed.saturating_sub(since) >= Duration::from_millis(100))
    }

    pub(crate) fn reset_ready(&mut self) {
        self.ready_since = None;
    }

    /// Update only for our own admitted write, never adopt an observed revision.
    pub(crate) fn write(
        &mut self,
        elapsed: Duration,
        revision: u64,
        write: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), Stop> {
        self.check(elapsed, revision)?;
        if write().is_err() {
            self.fail(Stop::WriteFailed);
            return Err(Stop::WriteFailed);
        }
        self.expected_revision = self.expected_revision.wrapping_add(1);
        self.record_guard();
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(owner) = &self.control_turn {
            owner.cancel();
        }
    }
}

/// Polls a [`TitleSource`](crate::TitleSource) on its own thread while one
/// controller task waits for readiness and acceptance, so a blocking read
/// (a tmux client) never runs on the UI thread. Each change of the read title
/// bumps a generation, the way an OSC title event bumps the session's. It
/// stops when dropped, or after `lifetime` if its owner never drops it.
pub(crate) struct TitleProbe {
    shared: std::sync::Arc<ProbeShared>,
    /// Never joined in production: a blocked read must not stall its owner.
    #[cfg_attr(not(test), allow(dead_code))]
    worker: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct ProbeShared {
    state: parking_lot::Mutex<ProbeState>,
    wake: parking_lot::Condvar,
}

#[derive(Default)]
struct ProbeState {
    generation: u64,
    title: Option<String>,
    stopped: bool,
}

impl TitleProbe {
    pub(crate) fn spawn(
        source: crate::TitleSource,
        interval: Duration,
        lifetime: Duration,
    ) -> Self {
        let shared = std::sync::Arc::new(ProbeShared::default());
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("muxel-title-probe".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                while started.elapsed() < lifetime && !worker.state.lock().stopped {
                    let title = source.read();
                    let mut state = worker.state.lock();
                    if state.stopped {
                        break;
                    }
                    if state.title != title {
                        state.title = title;
                        state.generation += 1;
                    }
                    let _ = worker.wake.wait_for(&mut state, interval);
                }
            });
        if spawned.is_err() {
            log::warn!("could not start the startup title probe");
        }
        Self {
            shared,
            worker: spawned.ok(),
        }
    }

    /// Tests: stop (or, with `stop` false, let the lifetime end) and wait for
    /// the worker, so nothing can read after this returns.
    #[cfg(test)]
    fn join(mut self, stop: bool) {
        if stop {
            self.shared.state.lock().stopped = true;
            self.shared.wake.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }

    /// The latest title read and its change generation.
    pub(crate) fn snapshot(&self) -> (u64, Option<String>) {
        let state = self.shared.state.lock();
        (state.generation, state.title.clone())
    }
}

impl Drop for TitleProbe {
    fn drop(&mut self) {
        self.shared.state.lock().stopped = true;
        self.shared.wake.notify_all();
    }
}

pub(crate) struct Screen {
    pub text: String,
    pub cursor_column: usize,
    pub cursor_row: i32,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
}

/// An empty-looking, unclipped one-row origin, captured before ctl paste.
/// Character snapshots cannot distinguish spaces at Home or a typed copy of
/// the placeholder from actual empty input; this does not claim zero text.
pub(crate) struct CodexCtlOrigin {
    columns: usize,
    rows: usize,
    top: usize,
    footer: usize,
    prefix: usize,
    footer_row: String,
}

struct CodexCtlDraft {
    columns: usize,
    rows: usize,
    top: usize,
    footer: usize,
    prefix: usize,
    end_row: usize,
}

/// The task count follows the effort in Antigravity 1.6.4.
fn antigravity_model_footer(row: &str) -> Option<u32> {
    let (row, tasks) = if let Some(summary) = row.strip_suffix(" task(s) · /tasks") {
        let (model, count) = summary.rsplit_once(" · ")?;
        (model, count.parse::<u32>().ok()?)
    } else {
        (row, 0)
    };
    // The CLI separates the model from the left edge by a column gap.
    let content = row.trim_start_matches(' ');
    let (label, effort) = content.rsplit_once(" · ")?;
    (row.len() - content.len() >= 8
        && !label.trim().is_empty()
        && matches!(effort, "low" | "medium" | "high" | "xhigh" | "max"))
    .then_some(tasks)
}

pub(crate) struct AntigravityFooter {
    pub working: bool,
    pub ready: bool,
    /// A narrow pane can hide the whole model column, including its count.
    pub tasks: Option<u32>,
    pub panel: bool,
}

const ANTIGRAVITY_STATUS_LINE_ROWS: usize = 3;

/// The screen above Antigravity's own footer, its hint and its task count. A
/// narrow pane shows the hint alone. A custom status line draws under that
/// footer, and would otherwise pass for the last row of a card or composer. A
/// composer between the two is no status line.
fn antigravity_screen(screen: &str) -> Option<(&str, &str, Option<u32>)> {
    let screen = screen.trim_end();
    let mut own = screen;
    for _ in 0..=ANTIGRAVITY_STATUS_LINE_ROWS {
        let (above, row) = own.rsplit_once('\n').unwrap_or(("", own));
        let row = row.trim_end();
        let (hint, model) = ["esc to cancel", "? for shortcuts"]
            .into_iter()
            .find_map(|hint| row.trim_start().strip_prefix(hint).map(|rest| (hint, rest)))
            .unwrap_or(("", row));
        if !hint.is_empty() && model.is_empty() {
            return Some((above, hint, None));
        }
        if let Some(tasks) = antigravity_model_footer(model) {
            return Some((above, hint, Some(tasks)));
        }
        if antigravity_rule(row) || row == ">" {
            break;
        }
        own = above;
    }
    None
}

/// `text` in lower case and without its spaces and line breaks, so that where a
/// pane wrapped it makes no difference.
fn unwrapped(text: &str) -> String {
    text.split_whitespace().collect::<String>().to_lowercase()
}

fn antigravity_rule(row: &str) -> bool {
    let row = row.trim();
    !row.is_empty() && row.chars().all(|c| c == '─')
}

fn antigravity_option(row: &str) -> Option<(u8, bool, &str)> {
    // An unindented continuation can itself begin with a number.
    let body = row.strip_prefix("> ").or_else(|| row.strip_prefix("  "))?;
    let (number, label) = body.split_once(". ")?;
    let number = number.parse().ok()?;
    (!label.is_empty()).then_some((number, row.starts_with('>'), label))
}

fn antigravity_numbered_card(screen: &str) -> Option<()> {
    let (above, "esc to cancel", _) = antigravity_screen(screen)? else {
        return None;
    };
    let mut rows = above.lines().rev().map(str::trim_end);
    let edit = (Some("Accept this file edit?"), "No, reject this change");
    let (heading, mut last_label) = match rows.next()?.trim() {
        "↑/↓ Navigate · enter Select · esc Skip" => (None, "Write-in..."),
        "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command" => {
            (Some("Run this command?"), "No, cancel")
        }
        "↑/↓ Navigate · f full diff" => edit,
        "f full diff" if rows.next()?.trim() == "↑/↓ Navigate" => edit,
        _ => return None,
    };
    let mut rows = rows.skip_while(|row| row.is_empty());
    let tail = rows.next()?;
    // Permit a wrapped suffix of the card's own final choice.
    let (last, mut selected, label) = antigravity_option(tail).or_else(|| {
        last_label = last_label.strip_suffix(tail)?.strip_suffix(' ')?;
        antigravity_option(rows.next()?)
    })?;
    (last >= 2 && label == last_label).then_some(())?;
    for expected in (1..last).rev() {
        let (number, marked, _) = rows
            .by_ref()
            .take_while(|row| !row.is_empty())
            .find_map(antigravity_option)?;
        (number == expected && !(selected && marked)).then_some(())?;
        selected |= marked;
    }
    selected.then_some(())?;
    let mut rows = rows.skip_while(|row| row.is_empty());
    if let Some(heading) = heading {
        return (rows.next()? == heading).then_some(());
    }
    let count = rows
        .take(8)
        .take_while(|row| !row.is_empty())
        .find_map(|row| row.strip_prefix("Question "))?;
    let (current, total) = count.split_once(':')?.0.split_once('/')?;
    let current = current.parse::<u32>().ok()?;
    (current > 0 && current <= total.parse().ok()?).then_some(())
}

impl Screen {
    pub(crate) fn antigravity_waiting_for_answer(&self) -> bool {
        self.antigravity_trust_card() || antigravity_numbered_card(&self.text).is_some()
    }

    /// Numbered cards also show the cancel hint. The trust question has
    /// its own controls. A paste can leave only the model under the box.
    pub(crate) fn antigravity_busy(&self) -> bool {
        self.text
            .trim_end()
            .lines()
            .rev()
            .take(ANTIGRAVITY_STATUS_LINE_ROWS + 1)
            .map(str::trim)
            .take_while(|row| *row != ">" && !antigravity_rule(row))
            .any(|row| row == "esc to cancel" || row.starts_with("esc to cancel "))
            || self.antigravity_trust_card()
    }

    /// A card or menu puts its controls above the footer in place of the rule.
    pub(crate) fn antigravity_footer(&self) -> Option<AntigravityFooter> {
        let (above, hint, tasks) = antigravity_screen(&self.text)?;
        let mut rows = above.lines().rev();
        antigravity_rule(rows.next()?).then_some(())?;
        // One task panel may sit between the box and the hint. Look for its
        // first row above any wrapped lines, up to the next rule only.
        let mut input = rows.next()?;
        let panel = !input.starts_with('>') && hint == "? for shortcuts";
        if panel {
            for row in rows.by_ref().take_while(|row| !antigravity_rule(row)) {
                input = row;
            }
            input.trim_start().starts_with("● [").then_some(())?;
            input = rows.next()?;
        }
        let ready = hint == "? for shortcuts"
            && input.trim_end() == ">"
            && self.cursor_visible
            && self.cursor_column == 2
            && rows.next().is_some_and(antigravity_rule)
            && self.cursor_row == rows.count() as i32 + 1;
        Some(AntigravityFooter {
            working: hint == "esc to cancel",
            ready,
            tasks,
            panel,
        })
    }

    /// A folder-trust question drawn as the last thing on screen: `closing`
    /// opens its key hints, in either case, and both `answers` sit right above.
    /// Its heading isn't read: providers reword it, and a narrow pane cuts it
    /// short. One quoted in a transcript has the composer under it. Rows are
    /// joined without their spaces, so it reads the same however a pane wraps it.
    pub(crate) fn trust_card(&self, answers: [&str; 2], closing: &str) -> bool {
        // Claude marks the selected answer `>` in a terminal it takes for a basic one.
        const MARKERS: [char; 3] = ['❯', '›', '>'];
        // The most a question adds to the words looked for: the rest of an answer,
        // like "Back to Agent Command Center", or of its wrapped hints.
        const REST: usize = 40;
        // Its first hint is enough: what Esc does is worded in several ways.
        let enter = unwrapped(closing.split(" · ").next().unwrap_or(closing));
        let answers = answers.map(unwrapped);
        let offers = |choices: &str| {
            [(0, 1), (1, 0)].into_iter().any(|(first, second)| {
                choices
                    .strip_prefix(&answers[first])
                    .is_some_and(|rest| rest.contains(&answers[second]))
            })
        };
        let last_on = |screen: &str| {
            let mut rows = screen
                .lines()
                .rev()
                .map(str::trim)
                .filter(|row| !row.is_empty());
            let mut hints = String::new();
            while !hints.starts_with(&enter) {
                match rows.next() {
                    // A composer shows its marker even when it is empty.
                    Some(row) if !row.starts_with(MARKERS) && hints.len() <= enter.len() + REST => {
                        hints.insert_str(0, &unwrapped(row));
                    }
                    _ => return false,
                }
            }
            let mut choices = String::new();
            let most = answers[0].len() + answers[1].len() + REST;
            while !offers(&choices) {
                match rows.next() {
                    Some(row) if choices.len() <= most => {
                        choices.insert_str(0, &unwrapped(row.trim_start_matches(MARKERS)));
                    }
                    _ => return false,
                }
            }
            true
        };
        // tmux keeps the bottom row for its status bar, under all the program drew.
        // A marker alone there is an empty composer.
        let screen = self.text.strip_suffix('\n').unwrap_or(&self.text);
        let above_bar = screen
            .rsplit_once('\n')
            .filter(|(_, bar)| !matches!(bar.trim(), "❯" | "›" | ">"));
        last_on(&self.text) || above_bar.is_some_and(|(above, _)| last_on(above))
    }

    /// Codex's question about its folder, known by the heading at the top. Codex
    /// draws it from there down and leaves out what doesn't fit, the answers and
    /// the hints first. Enter still trusts the folder then.
    pub(crate) fn codex_folder_card(&self) -> bool {
        let mut rows = self
            .text
            .lines()
            .map(str::trim)
            .filter(|row| !row.is_empty());
        // A pane under 15 columns cuts the heading short.
        rows.next()
            .is_some_and(|row| row.len() >= 8 && "Folder access".starts_with(row))
            // One that is only quoted has the composer under it.
            && rows.all(|row| {
                !row.starts_with(CODEX_MARKERS)
                    || row.starts_with("› 1.")
                    || row.starts_with("› 2.")
            })
    }

    /// Antigravity's folder-trust question, found by its controls. Its footer is
    /// no guide: a custom status line can replace it, and a narrow pane moves it.
    pub(crate) fn antigravity_trust_card(&self) -> bool {
        // The model, a custom status line and tmux's bar can draw below them.
        // Antigravity's shortest other card has five rows, so none fits there.
        const ROWS_BELOW: usize = 4;
        let mut rows = self
            .text
            .lines()
            .rev()
            .map(str::trim)
            .filter(|row| !row.is_empty());
        let controls = rows
            .by_ref()
            .take(ROWS_BELOW + 1)
            // A composer below them means the question was answered. Its hint
            // doesn't show that, as a status line can start the same way.
            .take_while(|row| *row != ">" && !antigravity_rule(row))
            .find(|row| matches!(*row, "↑/↓ Navigate · enter Confirm" | "enter Confirm"));
        // A narrow pane splits the controls, and wraps the question by words.
        let waiting = controls
            .is_some_and(|row| row != "enter Confirm" || rows.next() == Some("↑/↓ Navigate"))
            && matches!(
                (rows.next(), rows.next()),
                (Some("No, exit"), Some("> Yes, I trust this folder"))
                    | (Some("> No, exit"), Some("Yes, I trust this folder"))
            );
        let mut question: Vec<_> = rows.take(6).collect();
        question.reverse();
        waiting
            && question
                .join(" ")
                .contains("Do you trust the contents of this project?")
    }

    pub(crate) fn startup_blocker(&self) -> Option<muxel_core::control::StartupBlocker> {
        use muxel_core::control::{StartupBlocker, StartupBlockerKind};
        if self.claude_status_context().is_some()
            || self.codex_composer_context(true).is_some()
            || self.codex_composer_context(false).is_some()
        {
            return None;
        }
        let text = unwrapped(&self.text);
        let shows = |any: &[&str]| any.iter().any(|words| text.contains(&unwrapped(words)));
        let (kind, marker) = if self.codex_folder_card()
            || shows(&[
                "trust this folder",
                "trust this repository",
                "trust the files in this folder",
                "folder access",
            ]) && shows(&["no,", "exit", "quit", "trust and continue"])
        {
            (StartupBlockerKind::FolderTrust, "trust")
        } else if shows(&["update available"]) && shows(&["update now"]) && shows(&["skip"]) {
            (StartupBlockerKind::CodexUpdate, "update available")
        } else if shows(&["sign in with chatgpt"]) && shows(&["api key", "device code"]) {
            (StartupBlockerKind::Login, "sign in")
        } else if shows(&["select login method"]) && shows(&["console", "claude account"]) {
            (StartupBlockerKind::Login, "select login")
        } else {
            return None;
        };
        let rows: Vec<_> = self.text.lines().collect();
        let start = rows
            .iter()
            .position(|row| row.to_ascii_lowercase().contains(marker))
            .unwrap_or(0)
            .saturating_sub(1);
        let excerpt = rows[start..]
            .iter()
            .map(|row| row.trim_end())
            .skip_while(|row| row.is_empty())
            .take(8)
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(600)
            .collect();
        Some(StartupBlocker { kind, excerpt })
    }

    // Master can render a model row followed by a shortcuts footer. The
    // generic composer scan uses the last footer; ctl's geometry proof pins
    // the earlier model row when both are present.
    fn codex_ctl_footer(rows: &[&str], end: usize) -> Option<usize> {
        let last = rows.get(end)?.trim_start();
        if last.starts_with("? for shortcuts") && end > 0 && codex_footer(rows[end - 1]) {
            Some(end - 1)
        } else {
            Some(end)
        }
    }

    /// Codex's unframed editor. A passive model/cwd status line can replace the
    /// shortcut hint even with empty input; a draft hides that hint as well.
    /// A trust/choice menu also uses `›`, but has no composer status footer.
    pub(crate) fn codex_composer_context(&self, empty: bool) -> Option<String> {
        let rows: Vec<_> = self.text.lines().collect();
        let region = self.codex_composer_rows(&rows, empty)?;
        Some(
            rows[..region.start]
                .iter()
                .chain(rows[region.end..].iter())
                .copied()
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Status leaves out Codex's editor, draft or placeholder. With the cursor in it,
    /// that's the input box a `ctl send` reads. While the cursor is hidden, it goes from
    /// the last prompt at column zero down to the footer below it. Draft rows are
    /// drawn two columns in, a pasted `›` with them, so a row at column zero in
    /// between means the two frame something else, unless it's the line that Codex
    /// draws under its editor since 0.179. Then, or without the footer, or with the
    /// cursor shown outside the editor, nothing is left out.
    pub(crate) fn codex_status_context(&self) -> Option<String> {
        use crate::send_check::{codex_input_rows, rule};
        if !self.bracketed_paste {
            return None;
        }
        if let Some(editor) = codex_input_rows(self) {
            return Some(self.context_without_rows(editor));
        }
        let rows: Vec<_> = self.text.lines().collect();
        let bottom = rows.iter().rposition(|row| codex_footer(row))?;
        let top = rows[..bottom].iter().rposition(|row| {
            row.strip_prefix(CODEX_MARKERS)
                .is_some_and(|after| after.is_empty() || after.starts_with(char::is_whitespace))
        })?;
        let edge = bottom - 1;
        let lined = edge > top && rows[edge].starts_with('─') && rule(rows[edge]);
        let bottom = if lined { edge } else { bottom };
        if !rows[top + 1..bottom]
            .iter()
            .all(|row| row.is_empty() || row.starts_with(char::is_whitespace))
        {
            return None;
        }
        let cursor = usize::try_from(self.cursor_row).ok();
        if self.cursor_visible && !cursor.is_some_and(|row| (top..bottom).contains(&row)) {
            return None;
        }
        Some(self.context_without_rows(top..bottom))
    }

    /// Ctl receipts must exclude the geometry-proven live composer regardless
    /// of its height. The general read-aloud scan has a bounded footer reach;
    /// a long retained draft must never become its own submitted-user receipt.
    pub(crate) fn codex_ctl_transcript_prompt(&self) -> Option<String> {
        let rows: Vec<_> = self.text.lines().collect();
        let region = self
            .codex_composer_rows(&rows, true)
            .or_else(|| self.codex_composer_rows(&rows, false))?;
        let transcript = &rows[..region.start];
        let start = transcript
            .iter()
            .rposition(|row| row.trim_start().strip_prefix("› ").is_some())?;
        let first = transcript[start].trim_start().strip_prefix("› ")?.trim();
        let mut parts = vec![first];
        for row in &transcript[start + 1..] {
            if row.trim().is_empty() || !row.starts_with(' ') {
                break;
            }
            parts.push(row.trim());
        }
        let prompt = parts.join(" ");
        (!prompt.is_empty()).then_some(prompt)
    }

    /// Retry only a completely visible single-row ASCII task with its cursor at
    /// the exact end. Reflow, tabs, newlines and Unicode cell widths cannot be
    /// reconstructed losslessly from this snapshot, so ambiguity refuses retry.
    pub(crate) fn codex_exact_retry_draft(&self, input: &str) -> bool {
        if input.is_empty()
            || !input.is_ascii()
            || input.trim() != input
            || input.chars().any(char::is_control)
        {
            return false;
        }
        let rows: Vec<_> = self.text.lines().collect();
        let Some(region) = self.codex_composer_rows(&rows, false) else {
            return false;
        };
        let top = region.start;
        if usize::try_from(self.cursor_row).ok() != Some(top)
            || region.end <= top + 1
            // A blank line can also be part of a longer draft. Every row up to
            // the independently recognized model/cwd footer must be blank.
            || rows[top + 1..region.end]
                .iter()
                .any(|row| !row.trim().is_empty())
        {
            return false;
        }
        let prefix = rows[top]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count()
            + 2;
        let end = prefix + input.len();
        self.cursor_column == end
            && rows[top]
                .chars()
                .skip(prefix)
                .take(input.len())
                .collect::<String>()
                == input
            && rows[top].chars().skip(end).all(char::is_whitespace)
    }

    pub(crate) fn codex_ctl_origin(&self) -> Option<CodexCtlOrigin> {
        if self.text.contains(['↑', '↓']) {
            return None;
        }
        let rows: Vec<_> = self.text.lines().collect();
        let region = self.codex_composer_rows(&rows, true)?;
        let footer = Self::codex_ctl_footer(&rows, region.end)?;
        let columns = rows.first()?.chars().count();
        if rows.iter().any(|row| row.chars().count() != columns)
            || region.start == 0
            || footer != region.start + 2
            || !rows[region.start - 1].bytes().all(|byte| byte == b' ')
            || !rows[region.start + 1].bytes().all(|byte| byte == b' ')
        {
            return None;
        }
        let prompt = rows[region.start];
        let indent = prompt.bytes().take_while(|byte| *byte == b' ').count();
        let content = prompt[indent..].strip_prefix(CODEX_MARKERS)?;
        let content = content.strip_prefix(' ')?.trim_end_matches(' ');
        if !matches!(content, "" | "Ask Codex to do anything") {
            return None;
        }
        Some(CodexCtlOrigin {
            columns,
            rows: rows.len(),
            top: region.start,
            footer,
            prefix: indent + 2,
            footer_row: rows[footer].to_owned(),
        })
    }

    /// A retained end cursor is not enough: the first CR might still be queued.
    /// From a compact LF-free origin, require the complete LF-free task followed
    /// by one new blank editor line, bottom anchored at the original cursor row.
    pub(crate) fn codex_ctl_retry_draft(&self, input: &str, origin: &CodexCtlOrigin) -> bool {
        self.codex_ctl_draft_frame(input).is_some_and(|frame| {
            usize::try_from(self.cursor_row).ok() == Some(frame.end_row + 1)
                && frame.end_row + 1 == origin.top
                && self.cursor_column == origin.prefix
                && frame.columns == origin.columns
                && frame.rows == origin.rows
                && frame.footer == origin.footer
                && frame.prefix == origin.prefix
                && frame.top < origin.top
                && self.text.lines().nth(frame.footer) == Some(origin.footer_row.as_str())
        })
    }

    /// Match the entire visible ASCII task across soft wraps. Codex can split a
    /// hyphenated word without consuming a space at the row boundary.
    fn codex_ctl_draft_frame(&self, input: &str) -> Option<CodexCtlDraft> {
        if input.is_empty()
            || !input.is_ascii()
            || input.trim() != input
            || input.bytes().any(|byte| byte.is_ascii_control())
            || input.contains("  ")
            // Completion and shell syntax can give Enter a different owner,
            // even when the editor itself still contains the exact task.
            || input.starts_with('!')
            || input.contains('@')
            || input.contains('$')
            || input.split(' ').any(|word| word.starts_with('/'))
        {
            return None;
        }
        if self.text.contains(['↑', '↓']) {
            return None;
        }
        let rows: Vec<_> = self.text.lines().collect();
        let region = self.codex_composer_rows(&rows, false)?;
        let footer = Self::codex_ctl_footer(&rows, region.end)?;
        let columns = rows.first()?.chars().count();
        if rows.iter().any(|row| row.chars().count() != columns) {
            return None;
        }
        // A top-edge editor can be a vertically clipped draft. Refuse it even
        // if its remaining text happens to resemble the requested task.
        if region.start == 0
            || !rows[region.start - 1].bytes().all(|byte| byte == b' ')
            || !rows[footer - 1].bytes().all(|byte| byte == b' ')
        {
            return None;
        }
        let mut context = rows[..region.start].iter().chain(rows[region.end..].iter());
        if context.any(|row| {
            let row = row.to_ascii_lowercase();
            [
                "↑",
                "↓",
                "enter to select",
                "enter to confirm",
                "tab to select",
                "esc to cancel",
                "esc to dismiss",
                "type to filter",
            ]
            .iter()
            .any(|hint| row.contains(hint))
        }) {
            return None;
        }
        let top = rows[region.start];
        let indent = top.bytes().take_while(|byte| *byte == b' ').count();
        let first = top[indent..].strip_prefix(CODEX_MARKERS)?;
        let first = first.strip_prefix(' ')?;
        let prefix = indent + 2;
        let mut pieces = vec![first.trim_end_matches(' ')];
        let mut last = region.start;
        let mut ended = false;
        for (index, row) in rows.iter().enumerate().take(footer).skip(region.start + 1) {
            if row.bytes().all(|byte| byte == b' ') {
                ended = true;
                continue;
            }
            if ended
                || !row
                    .as_bytes()
                    .get(..prefix)
                    .is_some_and(|s| s.iter().all(|b| *b == b' '))
            {
                return None;
            }
            let piece = row[prefix..].trim_end_matches(' ');
            pieces.push(piece);
            last = index;
        }
        if pieces.iter().any(|piece| {
            piece.is_empty()
                || !piece.is_ascii()
                || piece.starts_with(' ')
                || piece.bytes().any(|byte| byte.is_ascii_control())
        }) {
            return None;
        }
        let mut remaining = input;
        for (index, piece) in pieces.iter().enumerate() {
            remaining = remaining.strip_prefix(*piece)?;
            if let Some(next) = pieces.get(index + 1) {
                if let Some(rest) = remaining.strip_prefix(' ') {
                    remaining = rest;
                } else {
                    // An ordinary row break consumes a space. A no-space
                    // break needs proof that the next word could not fit, or
                    // that the current row filled the editor width.
                    let used = prefix + piece.len();
                    let next_word = next.split(' ').next()?;
                    let limit = columns.saturating_sub(2);
                    if !(used >= limit || (piece.ends_with('-') && used + next_word.len() > limit))
                    {
                        return None;
                    }
                }
            }
        }
        if !remaining.is_empty() {
            return None;
        }
        let end_column = prefix + pieces.last()?.len();
        if end_column >= columns.saturating_sub(2) {
            return None;
        }
        Some(CodexCtlDraft {
            columns,
            rows: rows.len(),
            top: region.start,
            footer,
            prefix,
            end_row: last,
        })
    }

    fn codex_composer_rows(&self, rows: &[&str], empty: bool) -> Option<std::ops::Range<usize>> {
        if !self.cursor_visible || !self.bracketed_paste {
            return None;
        }
        let cursor = usize::try_from(self.cursor_row).ok()?;
        let bottom = rows.iter().rposition(|row| codex_footer(row))?;
        // Use the final prompt in the whole snapshot: a later menu cannot
        // borrow an earlier editor's footer or cursor position.
        let top = rows.iter().rposition(|row| {
            row.trim_start()
                .strip_prefix(CODEX_MARKERS)
                .is_some_and(|after| after.is_empty() || after.starts_with(char::is_whitespace))
        })?;
        if top >= bottom || cursor < top || cursor >= bottom {
            return None;
        }
        let prefix = rows[top]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count();
        if (cursor == top && self.cursor_column == prefix + 2) != empty {
            return None;
        }
        Some(top..bottom)
    }

    pub(crate) fn codex_draft_matches(&self, input: &str) -> bool {
        if input.len() > self.text.len() {
            return false;
        }
        let rows: Vec<_> = self.text.lines().collect();
        let Some(region) = self.codex_composer_rows(&rows, false) else {
            return false;
        };
        let top = region.start;
        let cursor = usize::try_from(self.cursor_row).unwrap_or(top);
        if cursor < top || cursor >= rows.len() {
            return false;
        }
        let text = std::iter::once(
            rows[top]
                .trim_start()
                .trim_start_matches(CODEX_MARKERS)
                .trim(),
        )
        .chain(rows[top + 1..=cursor].iter().map(|row| row.trim()))
        .collect::<Vec<_>>()
        .join(" ");
        normalized(&text) == normalized(input)
    }

    pub(crate) fn claude_draft_matches(&self, input: &str) -> bool {
        if input.len() > self.text.len() {
            return false;
        }
        let Some(region) = self.composer_rows(false) else {
            return false;
        };
        let rows: Vec<_> = self.text.lines().collect();
        let text = std::iter::once(
            rows[region.start]
                .trim_start()
                .trim_start_matches('❯')
                .trim(),
        )
        .chain(
            rows[region.start + 1..region.end]
                .iter()
                .map(|row| row.trim()),
        )
        .collect::<Vec<_>>()
        .join(" ");
        normalized(&text) == normalized(input)
    }

    /// A strict pending proof cannot recover hard line breaks or Unicode cell
    /// widths from rendered rows. Only a complete single ASCII row qualifies.
    pub(crate) fn claude_exact_draft(&self, input: &str) -> bool {
        if input.is_empty()
            || !input.is_ascii()
            || input.trim() != input
            || input.chars().any(char::is_control)
        {
            return false;
        }
        let Some(region) = self.composer_rows(false) else {
            return false;
        };
        let rows: Vec<_> = self.text.lines().collect();
        let top = region.start;
        if usize::try_from(self.cursor_row).ok() != Some(top)
            || rows[top + 1..region.end]
                .iter()
                .any(|row| !row.trim().is_empty())
        {
            return false;
        }
        let prefix = rows[top]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count()
            + 2;
        let end = prefix + input.len();
        self.cursor_column == end
            && rows[top]
                .chars()
                .skip(prefix)
                .take(input.len())
                .collect::<String>()
                == input
            && rows[top].chars().skip(end).all(char::is_whitespace)
    }

    /// The cursor must belong to the live input region between two rules. A menu
    /// choice or a quoted prompt elsewhere in the viewport is not a composer.
    /// `empty` uses cursor position, allowing Claude's placeholder text to remain.
    #[cfg(test)]
    pub(crate) fn claude_composer(&self, empty: bool) -> bool {
        self.composer_rows(empty).is_some()
    }

    /// Permission chrome belongs outside the live composer. A task quoting a
    /// permission question must not be mistaken for that question after paste.
    pub(crate) fn claude_composer_context(&self, empty: bool) -> Option<String> {
        let composer = self.composer_rows(empty)?;
        Some(self.context_without_rows(composer))
    }

    /// Status leaves out Claude's input box whether it holds a draft or the
    /// placeholder, and wherever a repaint left the cursor.
    pub(crate) fn claude_status_context(&self) -> Option<String> {
        let composer = self.composer_rows_inner(None)?;
        Some(self.context_without_rows(composer))
    }

    /// Claude owns the next turn while its footer or latest message offers Esc to cancel it.
    pub(crate) fn claude_continues_automatically(&self) -> bool {
        if !self.text.contains("automatically at ") {
            return false;
        }
        let notice = |line: &str, prefix: &str, suffix: &str| {
            line.strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .is_some_and(|at| !at.is_empty() && !at.contains(char::is_whitespace))
        };
        let rows: Vec<_> = self.text.lines().map(str::trim).collect();
        let (above, below) = match self.composer_rows_inner(None) {
            Some(input) => (&rows[..input.start - 1], &rows[input.end + 1..]),
            None => (&rows[..], &[][..]),
        };
        if below
            .iter()
            .any(|row| notice(row, "Continuing automatically at ", " · Esc to cancel"))
        {
            return true;
        }
        // The limit detail and elapsed time can follow the message. A new turn supersedes it.
        let latest = above.iter().rfind(|row| row.starts_with(['●', '❯']));
        matches!(
            latest.and_then(|row| row.split_once(" · ")),
            Some(("● Usage limit reached" | "● Usage limit reached again", rest))
                if notice(rest, "continuing automatically at ", " · esc to cancel")
        )
    }

    fn context_without_rows(&self, composer: std::ops::Range<usize>) -> String {
        self.text
            .lines()
            .enumerate()
            .filter(|(index, _)| !composer.contains(index))
            .map(|(_, row)| row)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn composer_rows(&self, empty: bool) -> Option<std::ops::Range<usize>> {
        self.composer_rows_inner(Some(empty))
    }

    fn composer_rows_inner(&self, empty: Option<bool>) -> Option<std::ops::Range<usize>> {
        self.composer_rows_marked(empty, &['❯'])
    }

    /// The rows of Claude's input box while the cursor is in it: at its start
    /// (`at_start`), where a placeholder leaves it, or anywhere else. In shell mode too,
    /// where the prompt mark is a [`SHELL_MARK`].
    pub(crate) fn claude_input_rows(&self, at_start: bool) -> Option<std::ops::Range<usize>> {
        self.composer_rows_marked(Some(at_start), &['❯', SHELL_MARK])
    }

    /// A send can race the next status scan. Read the live footer even if
    /// tmux has the cursor elsewhere. Quoted hints above the box don't count.
    pub(crate) fn claude_interrupt_hint(&self) -> bool {
        self.text.contains("esc to interrupt")
            && self
                .composer_rows_marked(None, &['❯', SHELL_MARK])
                .is_some_and(|rows| self.claude_footer_busy(rows.end) == Some(true))
    }

    /// An optional status line and then the mode line, immediately under
    /// the lower rule. Wrapped `·`-delimited continuations of the mode line
    /// still belong to it; unrelated rows after the mode line do not.
    pub(crate) fn claude_footer_busy(&self, bottom: usize) -> Option<bool> {
        let mut lines = self
            .text
            .lines()
            .skip(bottom + 1)
            .map(str::trim)
            .take_while(|line| !line.is_empty());
        for _ in 0..2 {
            let mut prev = lines.next()?;
            if prev.contains("esc to interrupt") {
                return Some(true);
            }
            if claude_mode_line(prev) {
                for next in lines.take(2) {
                    if !(next.starts_with('·') || prev.ends_with('·')) {
                        break;
                    }
                    if next.contains("esc to interrupt") {
                        return Some(true);
                    }
                    prev = next;
                }
                return Some(false);
            }
        }
        None
    }

    /// `empty` is the startup-input test, which needs the visible cursor inside
    /// the box. `None` finds the box for status alone and never grants input.
    fn composer_rows_marked(
        &self,
        empty: Option<bool>,
        marks: &[char],
    ) -> Option<std::ops::Range<usize>> {
        if !self.bracketed_paste || (empty.is_some() && !self.cursor_visible) {
            return None;
        }
        let rows: Vec<_> = self.text.lines().collect();
        // A tmux split can have the cursor. The box is there then too, but takes no input.
        let cursor = usize::try_from(self.cursor_row)
            .ok()
            .filter(|&row| row < rows.len());
        let rule = |row: &str| {
            let row = row.trim();
            row.chars().count() >= 8 && row.chars().all(|ch| ch == '─' || ch == '━')
        };
        let (top, bottom) = if empty.is_some() {
            let cursor = cursor?;
            let bottom = rows[cursor + 1..]
                .iter()
                .position(|row| rule(row))
                .map(|offset| cursor + 1 + offset)?;
            let top = claude_box_top(&rows, bottom).filter(|&top| top < cursor)?;
            (top, bottom)
        } else {
            // A repaint can leave the cursor anywhere, so take the final box.
            let bottom = rows.iter().rposition(|row| rule(row))?;
            let top = claude_box_top(&rows, bottom)?;
            (top, bottom)
        };
        // The final framed region belongs to the composer, not an earlier turn.
        if rows[bottom + 1..].iter().any(|row| rule(row)) {
            return None;
        }
        let prompt = rows[top + 1];
        let prefix = prompt.chars().take_while(|ch| ch.is_whitespace()).count();
        let after = prompt.trim_start().strip_prefix(marks)?;
        if !after.starts_with(char::is_whitespace) {
            return None;
        }
        // Rows under the prompt row are the draft's own, drawn two columns in.
        // Anything at the edge's column means the two rules frame something
        // else, such as a transcript above a permission form that has no box.
        let indent = rows[bottom]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count();
        if !rows[top + 2..bottom]
            .iter()
            .all(|row| row.chars().take(indent + 2).all(char::is_whitespace))
        {
            return None;
        }
        let cursor_at_start = cursor == Some(top + 1) && self.cursor_column == prefix + 2;
        empty
            .is_none_or(|empty| cursor_at_start == empty)
            .then_some(top + 1..bottom)
    }
}

pub(crate) fn claude_mode_line(line: &str) -> bool {
    let mode = line.trim().split(" · ").next().unwrap_or_default();
    mode.starts_with('⏵') || mode.starts_with('⏸') || mode.ends_with("for shortcuts")
}

/// The top edge of Claude's input box whose bottom edge is `rows[bottom]`: the
/// nearest row above it that starts with a rule at the edge's column. Claude
/// can draw its usage notice into the right end of the top rule and then erase
/// it with EL, so the top rule may be cut short, or carry text that ends at
/// the edge's last column. Nearest keeps the match inside the box. Draft rows
/// start two columns in, so a rule typed into a draft is never taken for it.
fn claude_box_top(rows: &[&str], bottom: usize) -> Option<usize> {
    let rule = |ch: char| ch == '─' || ch == '━';
    let edge = rows[bottom].trim_end();
    let indent = edge.chars().take_while(|ch| ch.is_whitespace()).count();
    let top = rows[..bottom].iter().rposition(|row| {
        row.chars().take_while(|ch| ch.is_whitespace()).count() == indent
            && row.chars().nth(indent).is_some_and(rule)
    })?;
    let row = rows[top].trim_end();
    let run = row.chars().skip(indent).take_while(|&ch| rule(ch)).count();
    let (end, width) = (indent + run, edge.chars().count());
    let whole = row.chars().count();
    (run >= 8 && end <= width && (whole == end || whole == width)).then_some(top)
}

/// Codex's reasoning efforts, which its status line prints after the model;
/// `default` shows while a fresh session hasn't settled on one.
const CODEX_EFFORTS: &[&str] = &[
    "default", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// The marker of Codex's prompt. It's the second one at its highest effort.
pub(crate) const CODEX_MARKERS: [char; 2] = ['›', '»'];

/// What Claude and Codex draw in place of their prompt mark in shell mode, where Enter runs
/// the input as a command. A `!` as the first character typed or pasted starts it.
pub(crate) const SHELL_MARK: char = '!';

/// The hint Codex 0.167 adds to the end of its status line while the box is
/// empty.
const CODEX_AGENTS_HINT: &str = "← for agents";

/// A row Codex draws below its live editor: its own shortcut hint or context
/// meter (`? for shortcuts … 98% context left`), or a passive status line that
/// opens with a model id (`gpt-5.4 high fast · scratch`, `o4-mini · …`, a custom
/// provider's `llama3.1:8b · …`) or with a model's display name and its
/// reasoning effort (`Daybreak Blue low · …`, `GPT-6.1-Sol high · …`). A
/// display name with no digit and no effort after it is not recognised without
/// one of the other two footers.
/// Menus separate key hints with ` · ` as well (`enter continue · esc quit`),
/// so a status line must open with a model-like token and no later segment may
/// read as a key hint, except Codex's own trailing `← for agents`. A segment
/// that merely is such a word (a project folder named `continue`) is not one.
pub(crate) fn codex_footer(row: &str) -> bool {
    let row = row.trim();
    if row.starts_with("? for shortcuts") || row.contains("% context left") {
        return true;
    }
    let segments: Vec<&str> = row.split(" · ").collect();
    let Some((head, rest)) = segments.split_first() else {
        return false;
    };
    let words: Vec<&str> = head.split_whitespace().collect();
    let Some(&id) = words.first() else {
        return false;
    };
    let token = |word: &str| {
        word.starts_with(|c: char| c.is_ascii_alphanumeric())
            && word
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
    };
    let openai = ["gpt-", "codex-"].iter().any(|prefix| {
        id.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    });
    let model_like =
        id.len() >= 2 && token(id) && (openai || id.bytes().any(|b| b.is_ascii_digit()));
    // `Daybreak Blue low`, `GPT-6.1-Sol high fast`: a name of up to four
    // words, then an effort, then perhaps `fast`.
    let words = words.strip_suffix(&["fast"]).unwrap_or(&words[..]);
    let named = words.split_last().is_some_and(|(effort, name)| {
        CODEX_EFFORTS.contains(effort)
            && (1..=4).contains(&name.len())
            && name.iter().copied().all(token)
    });
    let hinted = match rest.split_last() {
        Some((last, before)) if last.trim() == CODEX_AGENTS_HINT => before,
        _ => rest,
    };
    (model_like || named) && !rest.is_empty() && !hinted.iter().copied().any(key_hint)
}

/// `enter to confirm`, `esc quit`, `press enter …`, `ctrl+t transcript`,
/// `↑/↓ select`: a key (or `press`) followed by what it does.
fn key_hint(segment: &str) -> bool {
    const KEYS: &[&str] = &[
        "enter", "esc", "escape", "tab", "space", "ctrl", "shift", "alt", "press", "⏎", "↵", "↑",
        "↓", "←", "→", "↑/↓",
    ];
    let mut words = segment.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    let first = first.to_ascii_lowercase();
    let key = KEYS.contains(&first.as_str())
        || ["ctrl+", "shift+", "alt+", "ctrl-", "^"]
            .iter()
            .any(|prefix| first.starts_with(prefix) && first.len() > prefix.len());
    key && words.next().is_some()
}

pub(crate) fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::{CODEX_MARKERS, Guard, Screen, Stop};
    use std::{cell::Cell, io, time::Duration};
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    fn screen(text: &str, row: i32, column: usize) -> Screen {
        Screen {
            text: text.into(),
            cursor_column: column,
            cursor_row: row,
            cursor_visible: true,
            bracketed_paste: true,
        }
    }

    #[test]
    fn startup_control_turn_tracks_guarded_paste_submit_and_every_stop_tail() {
        use muxel_core::control::{StartupTurn, StartupTurnState};
        let turn = StartupTurn::default();
        let launch = uuid::Uuid::new_v4();
        let mut guard = Guard::new(0, None)
            .with_control_turn(turn.claim())
            .with_launch(launch);
        guard.write(ms(1), 0, || Ok(())).unwrap();
        assert_eq!(turn.state(), StartupTurnState::Pending);
        guard.write(ms(2), 1, || Ok(())).unwrap();
        guard.enter_admitted(123);
        assert_eq!(turn.state(), StartupTurnState::AwaitingAcceptance(123));
        assert_eq!(turn.taken_by(), None);
        guard.submitted(123);
        drop(guard);
        assert_eq!(turn.state(), StartupTurnState::Submitted(123));
        assert_eq!(turn.taken_by(), Some(launch));

        for stop in [
            None,
            Some(Stop::Interrupted),
            Some(Stop::NotReady),
            Some(Stop::NotAccepted),
            Some(Stop::UnsupportedProvider),
            Some(Stop::WriteFailed),
        ] {
            let turn = StartupTurn::default();
            let owner = turn.claim().unwrap();
            let extra_command_clone = owner.clone();
            let mut guard = Guard::new(0, Some(ms(10))).with_control_turn(Some(owner));
            match stop {
                None => {} // no-input, submit=false, or future dropped before execution
                Some(Stop::Interrupted) => {
                    assert_eq!(guard.check(ms(1), 1), Err(Stop::Interrupted))
                }
                Some(Stop::NotReady) => assert_eq!(guard.check(ms(10), 0), Err(Stop::NotReady)),
                Some(reason @ (Stop::NotAccepted | Stop::UnsupportedProvider)) => {
                    guard.fail(reason)
                }
                Some(Stop::WriteFailed) => assert_eq!(
                    guard.write(ms(1), 0, || Err(io::Error::other("closed"))),
                    Err(Stop::WriteFailed)
                ),
            }
            drop(guard);
            let expected = match stop {
                Some(Stop::NotReady) => {
                    StartupTurnState::Failed(muxel_core::control::StartupFailure::NotReady)
                }
                Some(Stop::WriteFailed) => {
                    StartupTurnState::Failed(muxel_core::control::StartupFailure::WriteFailed)
                }
                Some(Stop::NotAccepted) => {
                    StartupTurnState::Failed(muxel_core::control::StartupFailure::NotAccepted)
                }
                Some(Stop::UnsupportedProvider) => StartupTurnState::Failed(
                    muxel_core::control::StartupFailure::UnsupportedProvider,
                ),
                _ => StartupTurnState::Cancelled,
            };
            assert_eq!(turn.state(), expected);
            assert!(!extra_command_clone.is_pending());
        }
        let turn = StartupTurn::default();
        let mut guard = Guard::new(0, None).with_control_turn(turn.claim());
        turn.cancel();
        assert_eq!(
            guard.write(ms(1), 0, || panic!("cancelled automation must not write")),
            Err(Stop::Interrupted)
        );
    }
    #[test]
    fn quiet_boot_does_not_authorize_input_and_deadline_never_falls_through() {
        let mut guard = Guard::new(0, Some(ms(30_000)));
        assert!(!guard.ready(ms(2500), 0, false).unwrap());
        assert!(!guard.ready(ms(7000), 0, true).unwrap());
        assert!(guard.ready(ms(7100), 0, true).unwrap());
        let mut late = Guard::new(0, Some(ms(30_000)));
        assert_eq!(late.ready(ms(30_000), 0, true), Err(Stop::NotReady));
        let writes = Cell::new(0);
        assert_eq!(
            late.write(ms(30_001), 0, || {
                writes.set(1);
                Ok(())
            }),
            Err(Stop::NotReady)
        );
        assert_eq!(writes.get(), 0);
    }

    #[test]
    fn enter_without_a_provider_receipt_can_only_retry_once_then_fail() {
        use super::{Acceptance, AcceptanceAction::*};
        let mut acceptance = Acceptance::default();
        assert_eq!(acceptance.observe(ms(4999), false, true), Observe);
        assert_eq!(acceptance.observe(ms(5000), false, true), RetryEnter);
        assert_eq!(acceptance.observe(ms(5100), false, true), Observe);
        assert_eq!(acceptance.observe(ms(9999), false, true), Observe);
        assert_eq!(acceptance.observe(ms(60_000), false, true), Failed);
        let mut unsupported_retry = Acceptance::default();
        assert_eq!(unsupported_retry.observe(ms(5000), false, false), Observe);
        assert_eq!(unsupported_retry.observe(ms(6000), false, true), Observe);
        assert_eq!(unsupported_retry.observe(ms(60_000), false, false), Failed);
        let mut accepted = Acceptance::default();
        assert_eq!(accepted.observe(ms(5000), true, true), Accepted);
    }

    #[test]
    fn a_declined_trust_card_never_lets_another_session_confirm_the_task() {
        use super::{ArgumentReceipt, ArgumentStep::*};
        // Nobody has to hurry to the card, and the wait starts over after it.
        let held = || {
            let mut receipt = ArgumentReceipt::new(ms(1_000));
            assert_eq!(receipt.observe(ms(0), true, None), Wait);
            assert_eq!(receipt.observe(ms(60_000), true, None), Wait);
            assert_eq!(receipt.observe(ms(60_100), false, None), Wait);
            receipt
        };
        assert_eq!(held().observe(ms(60_900), false, Some(true)), Started);
        assert_eq!(held().observe(ms(60_900), false, Some(false)), Unconfirmed);
        assert_eq!(held().observe(ms(61_000), false, None), Unconfirmed);
    }

    #[test]
    fn known_startup_blockers_are_named_without_treating_quoted_drafts_as_menus() {
        use muxel_core::control::StartupBlockerKind;
        for (text, kind) in [
            (
                "Trust this folder?\n› Yes, continue\n  No, quit\nEnter to confirm",
                StartupBlockerKind::FolderTrust,
            ),
            (
                "Accessing workspace\n❯ No, exit\n  Yes, I trust this folder",
                StartupBlockerKind::FolderTrust,
            ),
            (
                "Trust this repository?\n❯ No, exit\n  Yes, I trust this repository",
                StartupBlockerKind::FolderTrust,
            ),
            (
                "Folder access\nTrust this folder?\n› 1. Trust and continue\n  2. Back to Agent Command Center\nenter continue · esc back",
                StartupBlockerKind::FolderTrust,
            ),
            (
                "Folder access\nTrust this folder?\n› 1. Trust and continue\n  2. Back to Agent Command\n     Center\nenter continue · esc back",
                StartupBlockerKind::FolderTrust,
            ),
            (
                "Update available!\n1. Update now\n2. Skip until next version",
                StartupBlockerKind::CodexUpdate,
            ),
            (
                "Sign in with ChatGPT\nSign in with a device code\nUse an API key",
                StartupBlockerKind::Login,
            ),
        ] {
            let blocker = screen(text, 1, 2).startup_blocker().unwrap();
            assert_eq!(blocker.kind, kind);
            assert!(blocker.excerpt.chars().count() <= 600);
        }
        let quoted = screen(
            "Claude Code\n────────────────\n❯ Explain: Trust this folder? No, exit\n────────────────\n? for shortcuts",
            2,
            42,
        );
        assert!(quoted.startup_blocker().is_none());
    }

    #[test]
    fn codex_requires_a_live_editor_and_never_treats_folder_trust_as_input() {
        let trust = screen(
            "Folder access\nTrust this folder?\n› 1. Trust and continue\n  2. Quit\nenter continue · esc quit",
            2,
            2,
        );
        assert!(trust.codex_composer_context(true).is_none());
        let mut ready = screen(
            "OpenAI Codex\n› Ask Codex to do anything\n\n  GPT-6-Sol · scratch\n  ⚠ 1 · f2",
            1,
            2,
        );
        assert!(ready.codex_composer_context(true).is_some());
        ready.text =
            "OpenAI Codex\n› Answer exactly\n  B8_OK\n\n  gpt-5.4 high fast · scratch · Context 0% used\n  ⚠ 1 · f2"
                .into();
        ready.cursor_row = 2;
        ready.cursor_column = 7;
        assert!(ready.codex_composer_context(false).is_some());
        assert!(ready.codex_draft_matches("Answer exactly B8_OK"));
        assert!(!ready.codex_draft_matches("A different task"));
        ready.cursor_visible = false;
        assert!(!ready.codex_draft_matches("Answer exactly B8_OK"));
        let residual_menu = screen(
            "OpenAI Codex\n› task\n\n  GPT-6-Sol · scratch\n  ? for shortcuts\n› 1. menu",
            1,
            6,
        );
        assert!(!residual_menu.codex_draft_matches("task"));
    }

    fn ctl_screen_with_width(draft: &[&str], consumed: bool, width: usize) -> Screen {
        let mut rows = vec![String::new(); 51];
        rows[0] = "OpenAI Codex".into();
        let top = 49 - 1 - draft.len() - usize::from(consumed);
        for (index, piece) in draft.iter().enumerate() {
            rows[top + index] = format!("{}{piece}", if index == 0 { "› " } else { "  " });
        }
        rows[49] = "  GPT-6.1-Sol · scratch".into();
        rows[50] = "  ? for shortcuts".into();
        let text = rows
            .iter()
            .map(|row| format!("{row}{}", " ".repeat(width - row.chars().count())))
            .collect::<Vec<_>>()
            .join("\n");
        screen(
            &text,
            (top + draft.len() - usize::from(!consumed)) as i32,
            if consumed {
                2
            } else {
                2 + draft.last().unwrap().chars().count()
            },
        )
    }

    fn ctl_screen(draft: &[&str], consumed: bool) -> Screen {
        ctl_screen_with_width(draft, consumed, 41)
    }

    fn ctl_origin(text: &str) -> Screen {
        let mut sample = ctl_screen(&[text], false);
        sample.cursor_column = 2;
        sample
    }

    fn ctl_set_row(sample: &mut Screen, index: usize, text: &str) {
        let mut rows = sample.text.lines().map(str::to_owned).collect::<Vec<_>>();
        rows[index] = format!("{text}{}", " ".repeat(41 - text.chars().count()));
        sample.text = rows.join("\n");
    }

    #[test]
    fn ctl_codex_origin_requires_compact_empty_looking_editor() {
        for text in ["", "Ask Codex to do anything", "   "] {
            assert!(ctl_origin(text).codex_ctl_origin().is_some(), "{text:?}");
        }
        // Character-only snapshots cannot distinguish typed placeholder text
        // or spaces at Home. Exact post-paste matching still rejects leftovers.
        for text in [
            "old task",
            "Ask Codex to do something",
            " Ask Codex to do anything",
        ] {
            assert!(ctl_origin(text).codex_ctl_origin().is_none(), "{text:?}");
        }
        for count in [2, 18] {
            let mut multiline = ctl_screen(&vec![""; count], false);
            multiline.cursor_row = (48 - count) as i32;
            multiline.cursor_column = 2;
            assert!(multiline.codex_composer_context(true).is_some());
            assert!(
                multiline.codex_ctl_origin().is_none(),
                "blank multiline at Home"
            );
        }
        for (row, text) in [
            (0, "↑ more above"),
            (48, "↓ more below"),
            (46, "not padding"),
            (48, "not padding"),
        ] {
            let mut sample = ctl_origin("");
            ctl_set_row(&mut sample, row, text);
            assert!(sample.codex_ctl_origin().is_none(), "{row}: {text}");
        }
        let mut sample = ctl_origin("");
        sample.cursor_column = 3;
        assert!(sample.codex_ctl_origin().is_none());
        sample.cursor_column = 2;
        sample.cursor_visible = false;
        assert!(sample.codex_ctl_origin().is_none());
        sample.cursor_visible = true;
        sample.bracketed_paste = false;
        assert!(sample.codex_ctl_origin().is_none());
    }

    #[test]
    fn ctl_codex_retry_requires_one_consumed_newline_from_origin() {
        let origin = ctl_origin("").codex_ctl_origin().unwrap();
        let task = "Reply with exactly copper lantern.";
        let pending = ctl_screen(&[task], false);
        assert!(
            !pending.codex_ctl_retry_draft(task, &origin),
            "first CR may still be queued"
        );
        let mut consumed = ctl_screen(&[task], true);
        assert!(consumed.codex_ctl_retry_draft(task, &origin));
        assert!(
            !consumed.codex_exact_retry_draft(task),
            "startup stays single-row strict"
        );
        ctl_set_row(&mut consumed, 50, "  draft shortcut hint");
        assert!(
            consumed.codex_ctl_retry_draft(task, &origin),
            "draft hint legitimately changes"
        );
        consumed.cursor_row += 1;
        assert!(
            !consumed.codex_ctl_retry_draft(task, &origin),
            "two added blank rows"
        );
        consumed.cursor_row -= 1;
        consumed.cursor_column = 3;
        assert!(!consumed.codex_ctl_retry_draft(task, &origin));
    }

    #[test]
    fn ctl_codex_retry_matches_complete_eighteen_row_task_from_origin() {
        let origin = ctl_origin("Ask Codex to do anything")
            .codex_ctl_origin()
            .unwrap();
        let words: Vec<_> = (0..18)
            .map(|i| format!("segment{i:02}abcdefghijklmnopqrstuv"))
            .collect();
        let pieces = words.iter().map(String::as_str).collect::<Vec<_>>();
        let task = words.join(" ");
        let retained = ctl_screen(&pieces, true);
        assert_eq!(retained.cursor_row, 47);
        assert!(retained.codex_ctl_retry_draft(&task, &origin));
        assert!(!ctl_screen(&pieces, false).codex_ctl_retry_draft(&task, &origin));
        assert!(!retained.codex_exact_retry_draft(&task));
    }

    #[test]
    fn ctl_codex_retry_matches_hyphen_wrap_in_long_prompt() {
        // Codex 0.164 wrapped the real ctl send at `force-` with no space.
        // The first Enter became a blank editor row, leaving this draft idle.
        let pieces = [
            "Kobol: B2 is briefed. Read the new 'Task B2 ... detailed 2026-10-28' section in D:/dev/muxel-desk/handoffs/2026-10-26-b8-status.md.",
            "Step 0 first: rebase feat/osc-7501-master and fix/status-user-text onto upstream master 442ac310 (origin = ProjectHax), re-gate, force-",
            "push-with-lease fork drafts #54/#56, then build combo/status-20261028 if B1 and 7501+A conflict. Then Step 1, B2 on rebased 7501+A.",
            "Cargo lock as always. Report after Step 0, then after B2.",
        ];
        let task = concat!(
            "Kobol: B2 is briefed. Read the new 'Task B2 ... detailed 2026-10-28' section in D:/dev/muxel-desk/handoffs/2026-10-26-b8-status.md. ",
            "Step 0 first: rebase feat/osc-7501-master and fix/status-user-text onto upstream master 442ac310 (origin = ProjectHax), re-gate, force-push-with-lease fork drafts #54/#56, then build combo/status-20261028 if B1 and 7501+A conflict. Then Step 1, B2 on rebased 7501+A. ",
            "Cargo lock as always. Report after Step 0, then after B2.",
        );
        assert_eq!(task.len(), 456);
        let origin = ctl_screen_with_width(&[""], false, 140)
            .codex_ctl_origin()
            .unwrap();
        let retained = ctl_screen_with_width(&pieces, true, 140);
        assert!(!ctl_screen_with_width(&pieces, false, 140).codex_ctl_retry_draft(task, &origin));
        assert!(retained.codex_ctl_retry_draft(task, &origin));
        assert!(
            !retained.codex_ctl_retry_draft(&task.replace("force-push", "force-ship"), &origin)
        );
        let narrow_origin = ctl_origin("").codex_ctl_origin().unwrap();
        assert!(
            !ctl_screen(&["Run force-", "push-with-lease now."], true)
                .codex_ctl_retry_draft("Run force-push-with-lease now.", &narrow_origin)
        );
    }

    #[test]
    fn ctl_codex_retry_refuses_content_completion_clips_and_hidden_continuation() {
        let origin = ctl_origin("").codex_ctl_origin().unwrap();
        for task in [
            "",
            " task",
            "task ",
            "two  words",
            "two\twords",
            "two\nwords",
            "café",
            "/review",
            "run /review",
            "read @file",
            "use $skill",
            "read (@file)",
            "use ($skill)",
            "mail a@b",
            "!echo task",
        ] {
            let sample = ctl_screen(&[task], true);
            assert!(!sample.codex_ctl_retry_draft(task, &origin), "{task:?}");
        }
        let task = "Reply with exactly copper lantern.";
        for pieces in [
            vec!["exactly copper lantern."],
            vec!["Reply with exactly", "copper lantern. changed"],
            vec![
                "Reply with exactly",
                "copper lantern.",
                "",
                "hidden continuation",
            ],
            vec!["Reply with exactly", "copper lantern. ↓"],
            vec!["↑ Reply with exactly", "copper lantern."],
        ] {
            assert!(
                !ctl_screen(&pieces, true).codex_ctl_retry_draft(task, &origin),
                "{pieces:?}"
            );
        }
        for (row, text) in [
            (0, "Enter to select"),
            (0, "↑/↓ to navigate"),
            (0, "Type to filter"),
            (45, "unexpected top padding"),
            (48, "hidden continuation"),
        ] {
            let mut sample = ctl_screen(&[task], true);
            ctl_set_row(&mut sample, row, text);
            assert!(
                !sample.codex_ctl_retry_draft(task, &origin),
                "{row}: {text}"
            );
        }
        let mut sample = ctl_screen(&["Reply with exactly", "copper lantern."], true);
        ctl_set_row(&mut sample, 46, "copper lantern.");
        assert!(
            !sample.codex_ctl_retry_draft(task, &origin),
            "lost continuation prefix"
        );
        let mut sample = ctl_screen(&[task], true);
        sample.cursor_visible = false;
        assert!(!sample.codex_ctl_retry_draft(task, &origin));
        sample.cursor_visible = true;
        sample.bracketed_paste = false;
        assert!(!sample.codex_ctl_retry_draft(task, &origin));
        let margin = "x".repeat(38);
        assert!(
            !ctl_screen(&[&margin], true).codex_ctl_retry_draft(&margin, &origin),
            "natural soft-wrap blank ambiguity"
        );
        // Sufficiently tall drafts touch the viewport edge and cannot prove a full prefix.
        let pieces = vec!["x"; 47];
        assert!(!ctl_screen(&pieces, true).codex_ctl_retry_draft(&pieces.join(" "), &origin));
    }

    #[test]
    fn ctl_codex_retry_refuses_changed_grid_and_model_footer() {
        let origin = ctl_origin("").codex_ctl_origin().unwrap();
        let mut sample = ctl_screen(&["task"], true);
        ctl_set_row(&mut sample, 49, "  GPT-6.1-Sol · other project");
        assert!(!sample.codex_ctl_retry_draft("task", &origin));
        let mut sample = ctl_screen(&["task"], true);
        sample.text = sample
            .text
            .lines()
            .map(|row| format!("{row} "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !sample.codex_ctl_retry_draft("task", &origin),
            "changed column count"
        );
        let mut sample = ctl_screen(&["task"], true);
        sample.text.push_str(&format!("\n{}", " ".repeat(41)));
        assert!(
            !sample.codex_ctl_retry_draft("task", &origin),
            "changed row count"
        );
        let mut sample = ctl_screen(&["task"], true);
        ctl_set_row(&mut sample, 49, "");
        ctl_set_row(&mut sample, 50, "  GPT-6.1-Sol · scratch");
        assert!(
            !sample.codex_ctl_retry_draft("task", &origin),
            "moved footer"
        );
        let mut sample = ctl_origin("");
        sample.text.push(' ');
        assert!(sample.codex_ctl_origin().is_none(), "nonuniform grid");
    }

    /// Every empty Codex box in recorded Codex sessions, cut from their
    /// screens: 0.164.0 on a display-name model, and 0.167.2 on the default
    /// model and on that display name, whose status line ends with
    /// `← for agents` while the box is empty. The paths stand in for the
    /// recorded ones at the same length, so 0.164.0's status line still cuts
    /// its path where Codex did.
    #[test]
    fn every_recorded_empty_codex_box_is_found_and_reads_empty() {
        let welcome = "
  >_ OpenAI Codex (v0.167.2)
     C:\\work\\demo-app

  To get started, describe a task or try one of these commands:

  /init - create an AGENTS.md file with instructions for Codex
  /status - show current session configuration
  /permissions - choose what Codex is allowed to do
  /model - choose what model and reasoning effort to use
  /review - review any changes and find issues


";
        let recorded = [
            (
                "
  >_ OpenAI Codex (v0.164.0)
     C:\\work\\example-workspace\\nested\\demo-project-000000000000000002\\project

  Tip: Use the desktop app. Install it from https://chatgpt.com/codex?app-landing-page=true and run codex app.


› Ask Codex to do anything

  Daybreak Blue low · C:\\work\\example-workspace\\nested\\demo-project-000000000000000002\\proj…  ⚠ 2 warnings · f2 to view
"
                .to_string(),
                7,
            ),
            (
                format!(
                    "{welcome}› Ask Codex to do anything\n\n  GPT-6.1-Sol low · Context 100% left · C:\\work\\demo-app · ← for agents\n"
                ),
                13,
            ),
            (
                format!(
                    "{welcome}› Ask Codex to do anything\n\n  Daybreak Blue low · Context 100% left · C:\\work\\demo-app · ← for agents\n"
                ),
                13,
            ),
        ];
        for (text, row) in recorded {
            let empty = screen(&text, row, 2);
            assert!(empty.codex_composer_context(true).is_some(), "{text}");
            assert!(empty.codex_composer_context(false).is_none(), "{text}");
        }
        // The same tour with a draft: the hint is gone.
        let draft = screen(
            &format!(
                "{welcome}› fix the login bug\n\n  Daybreak Blue low · Context 100% left · C:\\work\\demo-app\n"
            ),
            13,
            19,
        );
        assert!(draft.codex_draft_matches("fix the login bug"));
    }

    #[test]
    fn codex_editor_accepts_non_gpt_models_and_the_shortcut_footer_but_no_menu() {
        for footer in [
            "  Daybreak Blue low · scratch",
            "  Daybreak Blue xhigh fast · scratch",
            "  Daybreak Blue ultra · scratch",
            "  Daybreak Blue default · Context 100% left · C:\\work\\app",
            "  GPT-6.1-Sol high · Context 100% left · C:\\src\\scratch · scratch · main",
            "  GPT-6.1-Sol low · Context 100% left · C:\\work\\app · ← for agents",
            "  o4-mini medium · scratch · Context 0% used",
            "  o3 · scratch",
            "  llama3.1:8b · ~/src/webapp",
            "  codex-mini-latest · scratch",
            "  ? for shortcuts                                   98% context left",
            "  ? for shortcuts",
            "                                                    98% context left",
        ] {
            let empty = screen(
                &format!("OpenAI Codex\n› Ask Codex to do anything\n\n{footer}"),
                1,
                2,
            );
            assert!(empty.codex_composer_context(true).is_some(), "{footer}");
            assert!(empty.codex_composer_context(false).is_none(), "{footer}");
            for marker in CODEX_MARKERS {
                let text = format!("OpenAI Codex\n{marker} run the tests\n\n{footer}");
                let draft = screen(&text, 1, 15);
                assert!(draft.codex_draft_matches("run the tests"), "{text}");
                assert!(draft.codex_exact_retry_draft("run the tests"), "{text}");
            }
        }
        // A project folder named like a key word is still a status line.
        for footer in [
            "  gpt-5 · continue",
            "  gpt-5.4 high · select · Context 0% used",
            "  o3 · tab",
            "  gpt-5 · cancel · enter",
        ] {
            let empty = screen(
                &format!("OpenAI Codex\n› Ask Codex to do anything\n\n{footer}"),
                1,
                2,
            );
            assert!(empty.codex_composer_context(true).is_some(), "{footer}");
        }
        // Key-hint rows are not editor footers, whatever precedes them; nor is
        // a row that only shares the separator or a model-less word.
        for footer in [
            "enter continue · esc quit",
            "  ↑/↓ select · enter confirm",
            "  gpt-5.4 · press enter to continue",
            "  gpt-5.4 · enter to confirm · esc to cancel",
            "  o3 · Esc quit",
            "  gpt-5 · ctrl+c exit",
            "  gpt-5.4",
            "  ⚠ 1 · f2",
            "  scratch · Context 0% used",
            "  sonnet · scratch",
            "  Daybreak Blue · scratch",
            "  Thinking high · esc to interrupt",
            "  gpt-5.4 · ← back",
            "  ← for agents",
            "  Press enter to confirm or esc to cancel",
        ] {
            let menu = screen(
                &format!("Pick one\n› 1. First\n  2. Second\n{footer}"),
                1,
                2,
            );
            assert!(menu.codex_composer_context(true).is_none(), "{footer}");
            assert!(menu.codex_composer_context(false).is_none(), "{footer}");
        }
    }

    #[test]
    fn title_probe_counts_changes_only_and_stops_when_dropped() {
        use super::TitleProbe;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let probe = TitleProbe::spawn(
            crate::TitleSource::new(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                Some(
                    if n < 3 {
                        "scratch | Starting"
                    } else {
                        "scratch | Ready"
                    }
                    .into(),
                )
            }),
            ms(5),
            Duration::from_secs(30),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while probe.snapshot().1.as_deref() != Some("scratch | Ready") {
            assert!(std::time::Instant::now() < deadline, "probe never updated");
            std::thread::sleep(ms(5));
        }
        // Repeated identical reads are not new title events.
        while reads.load(Ordering::SeqCst) < 8 {
            assert!(
                std::time::Instant::now() < deadline,
                "probe stopped polling"
            );
            std::thread::sleep(ms(5));
        }
        assert_eq!(probe.snapshot().0, 2);
        probe.join(true);
        let stopped = reads.load(Ordering::SeqCst);
        std::thread::sleep(ms(50));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            stopped,
            "stopped probe kept reading"
        );

        // Its own lifetime bounds a probe whose owner never drops it.
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let forgotten = TitleProbe::spawn(
            crate::TitleSource::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                None
            }),
            ms(5),
            ms(40),
        );
        forgotten.join(false);
        let ended = reads.load(Ordering::SeqCst);
        assert!(ended > 0);
        std::thread::sleep(ms(50));
        assert_eq!(reads.load(Ordering::SeqCst), ended);
    }

    #[test]
    fn external_input_before_paste_or_after_our_paste_stops_automation() {
        let mut before = Guard::new(0, None);
        assert_eq!(before.check(ms(10), 1), Err(Stop::Interrupted));
        let mut after = Guard::new(0, None);
        after.write(ms(10), 0, || Ok(())).unwrap();
        assert!(after.check(ms(20), 1).is_ok());
        assert_eq!(
            after.write(ms(30), 2, || panic!("must not submit edited input")),
            Err(Stop::Interrupted)
        );
    }
    #[test]
    fn failed_paste_or_submit_stops_without_another_write() {
        for admitted_paste in [false, true] {
            let mut guard = Guard::new(0, None);
            if admitted_paste {
                guard.write(ms(1), 0, || Ok(())).unwrap();
            }
            let revision = u64::from(admitted_paste);
            assert_eq!(
                guard.write(ms(2), revision, || Err(io::Error::other("writer closed"))),
                Err(Stop::WriteFailed)
            );
            assert_eq!(
                guard.write(ms(3), revision, || panic!("no retry after failure")),
                Err(Stop::WriteFailed)
            );
        }
    }
    #[test]
    fn real_composer_allows_placeholder_and_wrapped_or_multiline_draft() {
        let empty = screen(
            "Claude Code\n────────────────\n❯ Try a task\n────────────────\nmode",
            2,
            2,
        );
        assert!(empty.claude_composer(true));
        assert!(!empty.claude_composer(false));
        let draft = screen(
            "Claude Code\n────────────────\n❯ /b12-ready\n  wrapped continuation\n  second line\n────────────────\nmode",
            4,
            7,
        );
        assert!(!draft.claude_composer(true));
        assert!(draft.claude_composer(false));
    }
    #[test]
    fn status_box_edges_ignore_a_rule_typed_into_the_draft() {
        let mut draft = screen(
            "Claude Code\n────────────\n❯ Check this:\n  ────────────\n  Esc to cancel\n────────────\nmode",
            4,
            15,
        );
        draft.cursor_visible = false;
        assert_eq!(
            draft.claude_status_context().as_deref(),
            Some("Claude Code\n────────────\n────────────\nmode")
        );
        // Neither status nor a hidden cursor grants startup input.
        assert!(!draft.claude_composer(false));
    }
    #[test]
    fn box_under_a_usage_notice_or_its_cut_rule_is_still_found() {
        // Claude 2.1.323 at 297 columns, from a recording: the usage notice
        // drawn into the right end of the box's top rule, then the rule as EL
        // left it when the notice went.
        let bottom = "─".repeat(297);
        let notice = format!(
            "{}You've used 89% of your weekly limit · resets Nov 17, 1pm (America/Chicago)──",
            "─".repeat(220)
        );
        assert_eq!(notice.chars().count(), 297);
        for top in [notice, "─".repeat(220)] {
            let footer = "  [>_>] · ▱▱▱▱▱▱▱▱▱▱ 450k · haiku med";
            let text = format!(
                "Claude Code v2.1.323\n\n{top}\n❯ reply with the word violet\n{bottom}\n\n{footer}"
            );
            let mut box_ = screen(&text, 3, 28);
            assert!(box_.claude_composer(false), "{top}");
            assert!(box_.claude_draft_matches("reply with the word violet"));
            box_.cursor_row = 6;
            box_.cursor_column = 0;
            box_.cursor_visible = false;
            assert_eq!(
                box_.claude_status_context(),
                Some(format!(
                    "Claude Code v2.1.323\n\n{top}\n{bottom}\n\n{footer}"
                ))
            );
        }
    }
    #[test]
    fn trust_choice_quoted_transcript_and_wrong_terminal_modes_are_not_ready() {
        for (text, row, column) in [
            (
                "────────────────\nAccessing workspace\n❯ No, exit\n  Yes, I trust this folder\nEnter to confirm · Esc to cancel",
                2,
                2,
            ),
            (
                "❯ /b12-ready\n● quoted answer\n────────────────\n❯ Try a task\n────────────────\nmode",
                0,
                2,
            ),
            (
                "────────────────\nDo you trust this?\n❯ Yes\n────────────────\nEsc to cancel",
                2,
                2,
            ),
        ] {
            assert!(!screen(text, row, column).claude_composer(true));
        }
        let mut sample = screen("────────────────\n❯ Try a task\n────────────────", 1, 2);
        sample.bracketed_paste = false;
        assert!(!sample.claude_composer(true));
        sample.bracketed_paste = true;
        sample.cursor_visible = false;
        assert!(!sample.claude_composer(true));
    }
}
