//! [`TerminalView`] — a gpui entity that owns a [`TerminalSession`], drains its
//! output into the grid, renders it via [`TerminalElement`], and forwards
//! keyboard input.

use crate::colors::TerminalPalette;
use crate::element::TerminalElement;
use crate::keymap::{KeyModifiers, key_to_bytes};
use crate::listener::{codex_title_starting, session_thread_field};
use crate::profile;
use crate::program_status::{ProgramState, ProgramStatusKind, ProgramStatusSnapshot, RootStatus};
use crate::session::{
    CommandSpec, ProfiledPtyChunk, ProfiledPtyReceiver, PtyOutput, StartupKey, TerminalSession,
};
use crate::startup::{StartupQuestion, TaskNotStarted};
use alacritty_terminal::term::ClipboardType;
use anyhow::Context as _;
use gpui::*;
use muxel_core::control::BackgroundWork;
use muxel_core::tmux::PanePlace;
use std::borrow::Cow;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

/// Stop draining after this many bytes in a single turn so one noisy terminal
/// can't starve the UI; the rest stays buffered for the next turn.
const MAX_BYTES_PER_TURN: usize = 256 * 1024;

/// Unfocused terminals still parse PTY output (status badges need a warm grid)
/// but only repaint at this rate. Multi-agent streams at 10 Hz still starved the
/// UI thread under load; 4 Hz is enough for status dots and idle panes.
const BACKGROUND_PAINT_INTERVAL: Duration = Duration::from_millis(250);

/// Focused stream output outside the recent-input window: ~30 Hz.
/// Typing-while-Claude-streams used to notify every batch (~full submit thrash).
const FOCUSED_STREAM_INTERVAL: Duration = Duration::from_millis(33);

/// Focused output shortly after user input: keep TUI feedback crisp.
const FOCUSED_INTERACTION_INTERVAL: Duration = Duration::from_millis(8);

/// How long a paint waits when the batch just *hid* the cursor.
///
/// A TUI hides the cursor to redraw and shows it again immediately after, and
/// `coalesce_pending` only merges chunks that have already arrived — so when that
/// pair straddles two PTY reads, the paint between them draws a frame with no
/// cursor. Through tmux, or on a machine busy enough to split the reads, that
/// happens often enough to look like the cursor is blinking at random.
///
/// Waiting briefly lets the matching show arrive and coalesce, so the missing
/// cursor is never drawn at all. Nothing is faked: if the program really meant to
/// hide the cursor, no show arrives and the deferred paint hides it, only this
/// much later. The cost is bounded to batches that end with a *newly* hidden
/// cursor, which are mid-redraw frames whose content the next batch supersedes
/// anyway — a program that keeps its cursor hidden never pays it.
const CURSOR_HIDE_HOLD: Duration = Duration::from_millis(80);

/// Grok redraws its foreground background-work summary. Keep one exact positive
/// observation through a brief missing frame so a repaint cannot forge a
/// Working→Done→Working lifecycle and duplicate completion notifications.
const GROK_SCREEN_WORKING_HOLD: Duration = Duration::from_secs(2);

/// Visible lifecycle parsing is independent from paint cadence, but it still
/// must not allocate a full grid string for every PTY read under stream load.
const STATUS_SCREEN_SCAN_INTERVAL: Duration = Duration::from_millis(50);
const SILENT_SWITCH_SETTLE: Duration = Duration::from_secs(5);
/// Muse can finish a turn without clearing its last spinner title.
const MUSE_DONE_TITLE_SETTLE: Duration = Duration::from_secs(5);

/// Pure paint-priority policy (see `docs/terminal-paint-architecture.md`).
/// Extracted so we can unit-test without a full GPUI window.
pub(crate) fn paint_min_interval(focused: bool, interactive: bool, stop: bool) -> Duration {
    if stop {
        Duration::ZERO
    } else if !focused {
        BACKGROUND_PAINT_INTERVAL
    } else if interactive {
        FOCUSED_INTERACTION_INTERVAL
    } else {
        FOCUSED_STREAM_INTERVAL
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaintSchedule {
    Now,
    At(Instant),
    KeepPending,
}

/// `defer` holds the paint off for at least that long from *now*, which the
/// throttle alone cannot express: its interval is measured from the last paint, so
/// after a quiet gap `now` is already past the deadline and the batch paints
/// immediately however large the interval is. That is exactly the case a
/// cursor-hide has to delay.
fn next_paint_schedule(
    last_notify: Instant,
    pending: Option<Instant>,
    now: Instant,
    min_interval: Duration,
    defer: Duration,
) -> PaintSchedule {
    let deadline = (last_notify + min_interval).max(now + defer);
    if now >= deadline {
        PaintSchedule::Now
    } else if pending.is_some_and(|pending| pending <= deadline) {
        PaintSchedule::KeepPending
    } else {
        PaintSchedule::At(deadline)
    }
}

/// The `(min_interval, defer)` an output batch asks [`next_paint_schedule`] for.
/// A runtime status change drops the throttle so it paints ahead of it, but
/// waits out a cursor-hide hold: this batch's own, or (`held_for`) an earlier
/// batch's still pending while the cursor stays hidden. The facts are already
/// current for readers (`ctl`, the sidebar's next read), and painting now would
/// draw the cursorless mid-redraw frame that [`CURSOR_HIDE_HOLD`] exists to skip.
fn paint_request(
    runtime_changed: bool,
    throttle: Duration,
    batch_hold: Duration,
    held_for: Duration,
) -> (Duration, Duration) {
    if runtime_changed {
        (Duration::ZERO, batch_hold.max(held_for))
    } else {
        (throttle, batch_hold)
    }
}

/// The cursor-hide hold left armed once a paint is scheduled: the deadline of a
/// pending paint that a hold set, or `None` when no such paint is pending. A
/// later batch that replaces the held paint ends the hold, as does any paint.
fn hold_after(schedule: PaintSchedule, defer: Duration, held: Option<Instant>) -> Option<Instant> {
    match schedule {
        PaintSchedule::Now => None,
        PaintSchedule::At(deadline) => (!defer.is_zero()).then_some(deadline),
        PaintSchedule::KeepPending => held,
    }
}

/// How long a status repaint found off the output path (the runtime deadline
/// timer, a runtime event) must wait: until the held paint, which then draws
/// the change, or not at all.
fn status_paint_defer(held: Option<Instant>, now: Instant) -> Duration {
    held.map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
}

/// A small margin between the terminal grid and the pane edge. The grid (and so
/// the reported size) is computed from the inset area, giving a TUI that renders
/// wider than expected some breathing room from the border/scrollbar instead of
/// jamming against it.
const TERM_INSET: Pixels = px(6.0);

/// The grid, `(cols, rows)`, a terminal view gets when it fills a pane of
/// `size`, drawn in `font_family` at `font_size` as [`TerminalView::set_config`]
/// takes them: whole cells inside the [`TERM_INSET`] margin. Lets a launch open
/// its PTY at the size the terminal will paint at, before any view exists.
pub fn pane_grid(
    window: &Window,
    font_family: &SharedString,
    font_size: f32,
    pane: Size<Pixels>,
) -> (u16, u16) {
    let font = crate::element::terminal_font(font_family, window);
    let (cell_width, line_height) = crate::element::cell_size(window, &font, px(font_size));
    let margin = TERM_INSET * 2.0;
    crate::element::grid_in(
        size(pane.width - margin, pane.height - margin),
        cell_width,
        line_height,
    )
}

/// Open a link the user ctrl+clicked in a terminal — an `http(s)://` URL or a
/// `file://` URI for an existing local file. Dispatched by the terminal element
/// and handled by the app, which routes URLs to the built-in browser (when
/// enabled) or the OS.
#[derive(Action, Clone, PartialEq)]
#[action(namespace = terminal, no_json)]
pub struct OpenLink {
    pub url: String,
    /// The terminal's instance id. The click that raises the link hasn't
    /// moved focus to its pane yet, so the focused pane can't stand in for it.
    pub pane: Uuid,
}

/// Open a terminal link without moving focus away from the terminal.
#[derive(Action, Clone, PartialEq)]
#[action(namespace = terminal, no_json)]
pub struct OpenLinkBackground {
    pub url: String,
    /// The terminal's instance id, as in [`OpenLink`].
    pub pane: Uuid,
}

/// Lifecycle state of a terminal/agent, shown as a badge. Inferred from the
/// agent's TUI (per-agent markers), the bell, output activity, and process exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentStatus {
    /// Actively generating / running tools (a working marker, or recent output).
    Working,
    /// Alive but quiet — nothing pending.
    Idle,
    /// Waiting on the user — a permission/approval prompt is on screen.
    Blocked,
    /// Finished a turn (rang the bell) or the process exited.
    Done,
}

/// Strongest fact behind the current lifecycle badge. Program reports supply
/// provider-owned state; fallback sources cover only visible work and activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalStatusReason {
    ProcessExit,
    /// Current root OSC 7501 report. The optional kind belongs to Blocked.
    ProgramStatus(Option<ProgramStatusKind>),
    /// OSC 7501 `error` maps to the existing Done badge and control state.
    ProgramStatusError,
    BlockedMarker,
    WorkingMarker,
    ProviderTitle,
    ProviderScreen,
    /// A finished turn held at Working: see [`BackgroundHold`].
    BackgroundWork,
    Bell,
    /// A provider's own lifecycle hook (Muse's root-session hooks).
    ProviderHook,
    RecentOutput,
    Quiet,
}

/// Scope of the evidence used by the runtime reducer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalStatusCoverage {
    /// A current root OSC 7501 report supplies provider-owned lifecycle state.
    ProgramStatus,
    /// Only PTY activity/bell/exit is available; quiet does not prove no work.
    ActivityOnly,
    /// Configured markers add visible-grid semantics, but not hidden-work proof.
    VisibleMarkers,
    /// A provider-owned title/screen contract is active, still visible-only.
    ProviderVisible,
}

/// Immutable per-launch facts. Reads never scan the grid or advance lifecycle
/// state; output/input/resize/deadline events reconcile the owning view first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalRuntimeSnapshot {
    pub status: AgentStatus,
    pub attributable: bool,
    pub reason: TerminalStatusReason,
    pub coverage: TerminalStatusCoverage,
    pub launch_id: Uuid,
    pub binding_rev: u64,
    pub snapshot_seq: u64,
    pub input_rev: u64,
    pub draft_latched: bool,
    pub completion_ready: bool,
    /// New provider-owned completions in this launch and binding. Consumers
    /// compare this value even when two turns end at the same Done badge.
    pub completion_revision: u64,
    /// What the provider's own screen says is still running beside its turn.
    pub background: Option<BackgroundWork>,
}

impl TerminalRuntimeSnapshot {
    /// A switch invalidates the cached facts before its queued reconciliation.
    pub fn is_attributable_to(&self, binding_rev: u64) -> bool {
        self.attributable && self.binding_rev == binding_rev
    }

    /// A finished turn can leave work running beside the prompt.
    pub fn has_background_work(&self) -> bool {
        self.background.is_some_and(|work| !work.is_empty())
    }
}

struct RuntimeStatusState {
    status: AgentStatus,
    reason: TerminalStatusReason,
    /// See [`status_is_attributable`].
    attributable: bool,
    /// See [`screen_hold_after`].
    screen_held: bool,
    coverage: TerminalStatusCoverage,
    fallback_coverage: TerminalStatusCoverage,
    program_status_revision: u64,
    program_status_active: bool,
    program_explicit_completions: u64,
    program_idle_completions: u64,
    screen_turn_end: ScreenTurnEnd,
    completion_revision: u64,
    codex_idle_done: bool,
    snapshot_seq: u64,
    binding_rev: u64,
    /// Last title edge read from the session; `None` replays the current
    /// binding's edges from its start.
    title_cursor: Option<u64>,
    content_generation: u64,
    last_screen_capture: Option<Instant>,
    working_marker: bool,
    blocked_marker: bool,
    provider_screen: Option<AgentStatus>,
    /// Only its choices tell that `provider_screen` is Blocked.
    choice_card: bool,
    provider_background: Option<BackgroundWork>,
    /// Only a confirmed running Codex child marks its parent's binding.
    codex_child_binding: Option<u64>,
    background_hold: BackgroundHold,
    background: Option<BackgroundWork>,
    prev_raw: Option<AgentStatus>,
    done_latch: bool,
    completion_armed: bool,
    /// Fresh completion edges observed during this PTY launch, including
    /// title round trips coalesced into a single UI drain. Never reset on a
    /// provider binding change, unlike `completion_revision`: the held-close
    /// checkpoint spans that change.
    launch_completion_revision: u64,
    /// The current Working spell began after this launch's first submitted
    /// turn was recorded. A spell already running at that submission (an
    /// agent still starting up) doesn't count until it leaves Working.
    working_after_submission: bool,
    /// Whether there was unsent text before the agent's last question. That's still a
    /// draft after the answer.
    draft_before_question: bool,
    provider_settled: bool,
    completion_ready: bool,
    semantic_title_status: Option<AgentStatus>,
    /// Only Codex's title says that it works. It says Starting, and came through tmux.
    only_starting: bool,
    /// The agent ended beside a tmux split while it was working or asking.
    ended_mid_turn: bool,
    /// Its pane isn't in the tmux session any more.
    gone: bool,
    /// It asks, and the question on the screen may be another program's.
    asks_out_of_sight: bool,
    grok_blocked_at: Option<Instant>,
    grok_screen_working_at: Option<Instant>,
    /// Antigravity's footer has been read on this pane's screen. Its idle
    /// screen repaints every couple of seconds, so from then on the footer,
    /// not recent output, says whether a turn runs.
    antigravity_ui: bool,
    /// Muse titles name the pane's working directory; a hook can report a new one.
    muse_cwd_label: Option<String>,
    /// Latest state reported by Muse's root-session hooks.
    muse_hook_state: Option<muxel_core::muse::MuseState>,
    /// A screen repaint can leave this same spinner in the title cache.
    muse_retired_title: Option<u64>,
    deadline: Option<Instant>,
    /// Independent of the evidence window, which can settle before an old
    /// Working title has had enough quiet time to retire.
    silent_switch_until: Option<Instant>,
    timer_generation: u64,
}

impl RuntimeStatusState {
    fn new(coverage: TerminalStatusCoverage) -> Self {
        Self {
            status: AgentStatus::Idle,
            reason: TerminalStatusReason::Quiet,
            attributable: true,
            screen_held: false,
            coverage,
            fallback_coverage: coverage,
            program_status_revision: 0,
            program_status_active: false,
            program_explicit_completions: 0,
            program_idle_completions: 0,
            screen_turn_end: ScreenTurnEnd::default(),
            completion_revision: 0,
            codex_idle_done: false,
            snapshot_seq: 0,
            binding_rev: 0,
            title_cursor: None,
            content_generation: 0,
            last_screen_capture: None,
            working_marker: false,
            blocked_marker: false,
            provider_screen: None,
            choice_card: false,
            provider_background: None,
            codex_child_binding: None,
            background_hold: BackgroundHold::default(),
            background: None,
            prev_raw: None,
            done_latch: false,
            completion_armed: false,
            launch_completion_revision: 0,
            working_after_submission: false,
            draft_before_question: false,
            provider_settled: false,
            completion_ready: false,
            semantic_title_status: None,
            only_starting: false,
            ended_mid_turn: false,
            gone: false,
            asks_out_of_sight: false,
            grok_blocked_at: None,
            grok_screen_working_at: None,
            antigravity_ui: false,
            muse_cwd_label: None,
            muse_hook_state: None,
            muse_retired_title: None,
            deadline: None,
            silent_switch_until: None,
            timer_generation: 0,
        }
    }

    fn snapshot(&self, session: &TerminalSession) -> TerminalRuntimeSnapshot {
        let (input_rev, draft_latched) = session.input_snapshot();
        let current_binding = self.binding_rev == session.binding_revision();
        TerminalRuntimeSnapshot {
            status: self.status,
            attributable: self.attributable && current_binding,
            reason: self.reason,
            coverage: self.coverage,
            launch_id: session.id,
            binding_rev: self.binding_rev,
            snapshot_seq: self.snapshot_seq,
            input_rev,
            draft_latched,
            completion_ready: self.completion_ready && current_binding,
            completion_revision: if current_binding {
                self.completion_revision
            } else {
                0
            },
            background: self.background.filter(|_| current_binding),
        }
    }

    /// Reconcile parser evidence and visible state; the view schedules the returned deadline.
    fn reconcile(
        &mut self,
        session: &TerminalSession,
        title_provider: TitleProvider,
        working_markers: &[String],
        blocked_markers: &[String],
        exited: bool,
        now: Instant,
    ) -> (bool, Option<Instant>) {
        let snapshot = session.program_status_snapshot();
        // Reading PSP may flush an expired synchronized update and deliver
        // its deferred UUID title through the #91 listener, so it is read on
        // every pane.
        let program_status = if title_provider.reports_program_status() {
            snapshot
        } else {
            ProgramStatusSnapshot::default()
        };
        let binding_rev = session.binding_revision();
        let binding_changed = binding_rev != self.binding_rev;
        let program_root = (!exited).then_some(program_status.root.as_ref()).flatten();
        let previous_report = self.program_status_revision;
        let program_status_cleared = program_status.clear_revision > previous_report;
        let program_status_changed_source =
            program_root.is_some() != self.program_status_active || program_status_cleared;
        self.program_status_revision = program_status.revision;
        self.program_status_active = program_root.is_some();
        if binding_changed {
            // A new provider conversation cannot inherit lifecycle evidence or
            // visible facts from the retired binding. The current generation is
            // recaptured below; the current semantic title is handled separately.
            self.semantic_title_status = None;
            self.muse_retired_title = None;
            self.prev_raw = None;
            self.done_latch = false;
            self.completion_armed = false;
            self.provider_settled = false;
            self.grok_blocked_at = None;
            self.grok_screen_working_at = None;
            self.last_screen_capture = None;
            self.working_marker = false;
            self.blocked_marker = false;
            self.provider_screen = None;
            self.provider_background = None;
            self.codex_child_binding = self.codex_child_binding.filter(|&rev| rev == binding_rev);
            self.background_hold = BackgroundHold::default();
            self.program_explicit_completions = 0;
            self.program_idle_completions = 0;
            self.screen_turn_end = ScreenTurnEnd::default();
            self.completion_revision = 0;
            self.codex_idle_done = false;
            // Read the new binding's title edges from its start: from the
            // title that began it, or after everything recorded before a
            // switch reported out of band (all of it ambiguous).
            self.title_cursor = None;
            self.silent_switch_until = None;
            // The retired conversation's bell was cleared where the binding
            // advanced (listener title bump or `provider_switched`), in order
            // with any bell the new binding has rung since; one read inside a
            // switch window never rang.
        }
        if program_status_changed_source {
            // A fallback title/screen Working edge cannot complete a new PSP
            // Idle report, and a cleared PSP edge cannot complete fallback Idle.
            self.prev_raw = None;
            self.done_latch = false;
            if program_status_cleared {
                self.codex_idle_done = false;
            }
        }

        // Evidence is timed on the wall clock. Read it at the time `now` stands
        // for, so a deadline the caller's clock has reached has passed there too.
        let wall = wall_time_at(now);
        let evidence = session.runtime_evidence_at(self.title_cursor, wall);
        let title_before = self.semantic_title_status;
        self.title_cursor = Some(evidence.cursor);
        // An uncertain level state settles at a deadline of its own, in case
        // no fresh evidence ever comes; just after it, so it has passed.
        let settle_deadline = evidence
            .settles_at
            .map(|at| now + at.duration_since(wall).unwrap_or_default() + Duration::from_millis(1));
        let (title_events, title_overflowed) = (evidence.titles, evidence.overflowed);
        let (title_generation, title_text) = session.title_snapshot();
        // Codex says Starting while it boots, also into a resumed conversation that nobody
        // has asked anything. In tmux the title is all muxel gets of that. It shows as work,
        // but Ready after it finishes no turn, also none that was still open. What had
        // finished before it counts.
        let starting = |title: Option<&str>| {
            title_provider == TitleProvider::Codex
                && session.titles_are_passed_on()
                && title_status(title_provider, title, None) == Some(AgentStatus::Working)
                && title.is_some_and(codex_title_starting)
        };
        let is_starting = starting(title_text.as_deref());
        let muse_cwd_label = self.muse_cwd_label.as_deref();
        let observed_title = if title_provider == TitleProvider::Muse {
            if self.muse_hook_state != Some(muxel_core::muse::MuseState::Done) {
                self.muse_retired_title = None;
            }
            if self.muse_retired_title == Some(title_generation) {
                Some(AgentStatus::Idle)
            } else {
                muse_title_status(title_text.as_deref(), muse_cwd_label)
            }
        } else {
            title_status(title_provider, title_text.as_deref(), session.title_age())
        };
        // Only a submission in the current binding arms its completion: the
        // Enter that picked a conversation in `/resume` ran no turn in it.
        let submitted_turn = evidence.submitted;
        let settling = evidence.settling;
        if binding_changed {
            // A switch reported out of band starts the screen hold; the
            // capture below, and later ones, decide when it ends.
            self.screen_held = evidence.windowed;
            if evidence.windowed {
                self.silent_switch_until = Some(now + SILENT_SWITCH_SETTLE);
            }
        }
        if submitted_turn || evidence.title_fresh {
            // New work and a title actually read after the switch window own
            // their state, even if they subsequently remain quiet.
            self.silent_switch_until = None;
        }
        if title_overflowed {
            // Missing an ordered title edge invalidates this source. Rebuild from
            // the retained final title without manufacturing a completion edge.
            self.semantic_title_status = None;
            self.prev_raw = None;
        }

        // tmux passes on the title of the moment, so a turn can be the first thing muxel sees
        // of a Codex, with no Ready before it. Every Working is one, except while Codex starts.
        let in_a_turn = |title: Option<&str>| {
            title_provider == TitleProvider::Codex
                && session.titles_are_passed_on()
                && title_status(title_provider, title, None) == Some(AgentStatus::Working)
                && !starting(title)
        };
        if title_events.iter().any(|title| in_a_turn(title.as_deref())) {
            // Nor does what muxel saved of the pane still hold.
            (self.completion_armed, self.provider_settled) = (true, true);
        }

        let mut working_to_nonworking = false;
        let mut title_completions = 0_u64;
        if !title_overflowed {
            let (mut previous, mut latched, mut armed) =
                (self.prev_raw, self.done_latch, self.completion_armed);
            for run in title_events.split_inclusive(|title| starting(title.as_deref())) {
                let statuses = title_status_trace(title_provider, muse_cwd_label, run);
                working_to_nonworking = has_working_to_nonworking_edge(&statuses);
                for status in statuses {
                    // Observe the existing latch rules over each ordered edge,
                    // without changing the reducer's level/debounce decisions.
                    let (_, next_latch, next_armed) = latch_done_after_readiness(
                        previous,
                        status,
                        latched,
                        true,
                        armed,
                        submitted_turn,
                    );
                    title_completions += u64::from(next_latch && !latched);
                    (previous, latched, armed) = (Some(status), next_latch, next_armed);
                    self.provider_settled = provider_settled_after_title(
                        self.provider_settled,
                        Some(status),
                        submitted_turn,
                    );
                    self.semantic_title_status = Some(status);
                }
                if run.last().is_some_and(|title| starting(title.as_deref())) {
                    working_to_nonworking = false;
                    previous = None;
                    (self.prev_raw, self.done_latch) = (None, false);
                }
            }
        }
        let fresh_title = observed_title.filter(|_| !settling);
        self.provider_settled =
            provider_settled_after_title(self.provider_settled, fresh_title, submitted_turn);
        if let Some(status) = fresh_title {
            self.semantic_title_status = Some(status);
        }
        if working_to_nonworking {
            // The parser may receive several OSC title frames in one coalesced
            // PTY batch. Retain the semantic Working edge so the final Idle can
            // complete an armed turn instead of disappearing into the batch.
            self.prev_raw = Some(AgentStatus::Working);
            self.done_latch = false;
        }
        if observed_title.is_some() {
            self.ended_mid_turn = false;
        }
        // Codex clears its title when it ends, and tmux passes an empty one on once its
        // pane has ended beside a split. No later title would take a busy state back. The
        // turn didn't finish, so this is no completion.
        if title_provider == TitleProvider::Codex
            && title_text
                .as_deref()
                .is_some_and(|title| title.trim().is_empty())
            && matches!(
                self.semantic_title_status,
                Some(AgentStatus::Working | AgentStatus::Blocked)
            )
        {
            self.semantic_title_status = None;
            self.prev_raw = None;
            self.ended_mid_turn = session.titles_are_passed_on();
        }
        // It has ended in tmux and other panes keep the session. Nothing takes a busy state
        // back, and what's drawn from now on is theirs. That's no completion either.
        let gone = session.agent_place() == PanePlace::Gone;
        if self.gone && !gone {
            // Somebody had moved its pane to another session, and it's back.
            self.ended_mid_turn = false;
        }
        self.gone = gone;
        if gone {
            // A title in this read is newer than the status.
            let last = if self.semantic_title_status == title_before {
                Some(self.status)
            } else {
                self.semantic_title_status
            };
            if matches!(last, Some(AgentStatus::Working | AgentStatus::Blocked)) {
                self.semantic_title_status = None;
                self.prev_raw = None;
                self.ended_mid_turn = true;
            }
            (self.working_marker, self.blocked_marker) = (false, false);
            (self.provider_screen, self.provider_background) = (None, None);
            (self.grok_blocked_at, self.grok_screen_working_at) = (None, None);
        }
        let mut title = sticky_title_status(self.semantic_title_status, observed_title);

        let antigravity = title_provider == TitleProvider::Antigravity;
        if antigravity && program_status.reported {
            self.provider_screen = None;
        }
        // A clear retires the report without handing status back to cards.
        let scan_antigravity = antigravity && (!program_status.reported || program_root.is_some());
        // Codex's own title covers its turns. Its questions are read from the
        // screen too, and none can be up under a title that says Working.
        let needs_provider_screen_scan = scan_antigravity
            || matches!(
                title_provider,
                TitleProvider::Claude | TitleProvider::Grok | TitleProvider::Muse
            )
            || (title_provider == TitleProvider::Codex && title != Some(AgentStatus::Working));
        let content_generation = session.content_generation();
        let has_visible_sources = !working_markers.is_empty()
            || !blocked_markers.is_empty()
            || needs_provider_screen_scan;
        let mut next_deadline = session.program_status_sync_deadline();
        let mut turn_frame = None;
        let away = session.agent_place() == PanePlace::Away;
        if away {
            // tmux shows something else, so what the agent's screen said last still holds,
            // until its title says otherwise.
            if self.semantic_title_status != title_before {
                (self.working_marker, self.blocked_marker) = (false, false);
                (self.provider_screen, self.provider_background) = (None, None);
                self.choice_card = false;
            }
        }
        let plan = if away || gone {
            StatusScreenCapture::None
        } else {
            status_screen_capture_plan(
                self.content_generation,
                content_generation,
                has_visible_sources,
                self.last_screen_capture,
                now,
            )
        };
        match plan {
            StatusScreenCapture::Now => {
                self.content_generation = content_generation;
                self.last_screen_capture = Some(now);
                let captured = session.startup_screen();
                let screen = status_screen_context(title_provider, &captured);
                self.working_marker = working_markers.iter().any(|marker| screen.contains(marker));
                self.blocked_marker = blocked_markers.iter().any(|marker| screen.contains(marker));
                if !antigravity {
                    (self.provider_screen, self.provider_background) =
                        provider_screen_read(title_provider, &screen);
                }
                // Codex and Grok report nothing while they ask this, so an
                // unread question would leave the pane reading Idle. Claude's is
                // read above by its key hints, unless a narrow pane wraps them.
                if matches!(
                    title_provider,
                    TitleProvider::Claude | TitleProvider::Codex | TitleProvider::Grok
                ) && folder_trust_card(title_provider, &captured)
                {
                    self.provider_screen = Some(AgentStatus::Blocked);
                }
                // A card with choices is told by the agent's report or its title, and tmux
                // passes on neither of those by itself. Outside tmux it isn't read, as a menu
                // that somebody opened looks the same. Where a prompt was left out of the
                // screen, such a card is only quoted.
                let question_keys: Option<fn(&str) -> bool> = match title_provider {
                    TitleProvider::Claude => Some(muxel_core::control::claude_question_keys),
                    TitleProvider::Codex => Some(muxel_core::control::codex_question_keys),
                    _ => None,
                };
                self.choice_card = session.delivers_through_tmux()
                    && !self.blocked_marker
                    && self.provider_screen != Some(AgentStatus::Blocked)
                    && matches!(screen, Cow::Borrowed(_))
                    && question_keys.is_some_and(|keys| {
                        let own = session.shows_only_the_agent();
                        muxel_core::control::asks_for_a_choice(&screen, own, keys)
                    });
                if self.choice_card {
                    self.provider_screen = Some(AgentStatus::Blocked);
                }
                if scan_antigravity {
                    // Without reports keep Working through drafts, partial
                    // redraws and the settle window. Only a live prompt ends it.
                    if self.provider_screen == Some(AgentStatus::Blocked) {
                        self.provider_screen = None;
                    }
                    if captured.antigravity_waiting_for_answer() {
                        if !program_status.reported {
                            self.provider_screen = Some(AgentStatus::Blocked);
                        }
                    } else if let Some(footer) = captured.antigravity_footer() {
                        self.antigravity_ui = true;
                        // Keep the count for close and cleanup only. A narrow
                        // footer can hide it while the task is still running.
                        if let Some(shells) = footer.tasks {
                            self.provider_background = (shells > 0).then_some(BackgroundWork {
                                shells,
                                ..Default::default()
                            });
                        } else if footer.ready
                            && !footer.panel
                            && program_root.is_some_and(|root| root.state == ProgramState::Done)
                        {
                            self.provider_background = None;
                        }
                        if footer.working {
                            turn_frame = Some(AgentStatus::Working);
                            if !program_status.reported {
                                self.provider_screen = turn_frame;
                            }
                        } else if footer.ready && session.grid_metrics().1 == 0 {
                            turn_frame = Some(AgentStatus::Done);
                        }
                    }
                } else if title_provider == TitleProvider::Claude
                    && program_root.is_some_and(|root| root.state == ProgramState::Working)
                    && matches!(screen, Cow::Owned(_))
                    && session.launch_work() != muxel_core::pane_work::LaunchWork::Client
                    && !session.delivers_through_tmux()
                    && session.grid_metrics().1 == 0
                {
                    turn_frame = claude_prompt_status(&captured);
                }
            }
            StatusScreenCapture::At(deadline) => next_deadline = Some(deadline),
            StatusScreenCapture::None if !has_visible_sources => {
                // Keep the generation current without allocating a screen snapshot;
                // this prevents a later unrelated event from treating it as new.
                self.content_generation = content_generation;
                self.working_marker = false;
                self.blocked_marker = false;
                self.provider_screen = None;
                self.provider_background = None;
            }
            StatusScreenCapture::None => {}
        }
        let bell = session.has_bell();
        let idle = session.idle_for();
        if title_provider == TitleProvider::Muse
            && !exited
            && !gone
            && program_root.is_none()
            && !settling
            && self.silent_switch_until.is_none()
            && self.muse_hook_state == Some(muxel_core::muse::MuseState::Done)
            && title == Some(AgentStatus::Working)
        {
            let quiet = idle.min(session.title_age().unwrap_or_default());
            let remaining = MUSE_DONE_TITLE_SETTLE.saturating_sub(quiet);
            if remaining.is_zero() {
                title = Some(AgentStatus::Idle);
                self.semantic_title_status = title;
                self.muse_retired_title = Some(title_generation);
                self.provider_settled = true;
            } else {
                let deadline = now + remaining;
                next_deadline = Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
            }
        }
        // Until Muse's own title is read (never, on a remote or tmux pane), it
        // is judged by output activity like an unknown terminal. Its hooks
        // still report blocked and finished turns.
        let activity_fallback = working_markers.is_empty()
            && !gone
            && match title_provider {
                TitleProvider::Other => true,
                TitleProvider::Muse => self.semantic_title_status.is_none(),
                TitleProvider::Antigravity => !program_status.reported && !self.antigravity_ui,
                _ => false,
            };
        let base = classify_facts(
            exited,
            self.working_marker,
            self.blocked_marker,
            bell,
            activity_fallback,
            idle,
        );
        let mut new_explicit = program_status
            .explicit_completions
            .saturating_sub(self.program_explicit_completions);
        let mut new_idle = program_status
            .idle_completions
            .saturating_sub(self.program_idle_completions);
        // Claude and Antigravity can leave the root Working until a shell exits.
        // A new report or Enter invalidates the previous prompt's deadline.
        let mut screen_done = false;
        let mut prompt_gap = false;
        if antigravity || title_provider == TitleProvider::Claude {
            let end = &mut self.screen_turn_end;
            let screen_working = antigravity && self.provider_screen == Some(AgentStatus::Working);
            if program_status_cleared || (program_root.is_none() && !screen_working) {
                *end = ScreenTurnEnd::default();
            }
            // The first native end acknowledges the screen count. Any
            // subsequent Working starts fresh, even in this same read.
            if end.counted && (new_explicit > 0 || new_idle > 0) {
                if new_idle > 0 {
                    new_idle -= 1;
                } else {
                    new_explicit -= 1;
                }
                end.counted = false;
            }
            if turn_frame == Some(AgentStatus::Working) {
                end.counted = false;
            }
            let reported_working = program_root
                .is_some_and(|root| root.state == ProgramState::Working)
                && self.provider_screen.is_none();
            if (screen_working || reported_working)
                && !settling
                && !self.screen_held
                && self.silent_switch_until.is_none()
                && !self.blocked_marker
                && (!antigravity || !(away || gone || exited))
                && fresh_title != Some(AgentStatus::Blocked)
            {
                let restart = program_status.revision != previous_report
                    || end.submission != evidence.submission_seq;
                end.submission = evidence.submission_seq;
                let finished = match plan {
                    StatusScreenCapture::Now => turn_frame == Some(AgentStatus::Done),
                    _ => end.deadline.is_some(),
                };
                if antigravity && restart && end.counted {
                    // The old prompt can outlast a new submission or Working report.
                    // Wait for another frame before timing it again.
                    end.counted = false;
                    end.deadline = None;
                } else if !finished {
                    end.deadline = None;
                } else if restart || end.deadline.is_none() {
                    end.deadline = Some(now + SCREEN_DONE_SETTLE);
                }
                if let Some(deadline) = end.deadline {
                    if now < deadline {
                        next_deadline =
                            Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
                    } else if self.content_generation == content_generation
                        || self.status == AgentStatus::Done
                    {
                        // A throttled scan must run before a new release.
                        screen_done = true;
                        new_explicit += u64::from(!end.counted);
                        end.counted = true;
                        if screen_working {
                            self.provider_screen = None;
                        }
                    }
                }
                prompt_gap = end.counted && !screen_done;
            } else {
                end.deadline = None;
            }
        }
        let turn_over = match program_root {
            Some(root) => {
                screen_done || matches!(root.state, ProgramState::Done | ProgramState::Idle)
            }
            None => {
                !matches!(title, Some(AgentStatus::Working | AgentStatus::Blocked))
                    && self.provider_screen.is_none()
                    && !self.working_marker
                    && !self.blocked_marker
            }
        };
        let mut background = self.provider_background;
        if !gone
            && title_provider == TitleProvider::Codex
            && self.codex_child_binding == Some(binding_rev)
        {
            background.get_or_insert_default().subagents = true;
        }
        // A switch doesn't change this. Until a new turn says otherwise the pane has
        // nothing running in its foreground. Only a title reading Working would end the
        // screen hold, and between turns Claude's title reads Idle, or has no glyph at all
        // once it has reported, so waiting on that would pin it busy for the shell's whole
        // life. The screen hold still keeps it from alerting, and work that ends under it
        // gets no wake grace: this conversation has run no turn.
        let ended_before_a_turn =
            background.is_none() && self.screen_held && program_root.is_none();
        // Ordered parser facts retain a Working turn that ended in one batch.
        // A repeated Done or a Blocked-only menu cannot reopen a released turn.
        let turn_ran = if program_root.is_some() {
            new_explicit > 0 || new_idle > 0
        } else {
            working_to_nonworking
        };
        if turn_ran {
            self.background_hold = BackgroundHold::default();
        }
        let foreground_running = program_root.map_or_else(
            || {
                title == Some(AgentStatus::Working)
                    || self.provider_screen == Some(AgentStatus::Working)
                    || self.working_marker
            },
            |root| root.state == ProgramState::Working,
        );
        let (background_holds, background_deadline) = if exited
            || gone
            || ended_before_a_turn
            || program_root.is_some_and(|root| root.state == ProgramState::Error)
        {
            self.background_hold.release(now);
            (false, None)
        } else if !turn_over {
            if foreground_running {
                self.background_hold.observe(None, true, now);
            }
            (false, None)
        } else {
            self.background_hold.observe(background, false, now)
        };
        if let Some(deadline) = background_deadline {
            next_deadline = Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
        }
        // Returning metadata cannot reopen a released turn. Foreground evidence
        // still reports Working independently of the background hold.
        let background_reads_working =
            background_holds || (background.is_some_and(|work| work.subagents) && !turn_over);
        let provider_screen = self
            .provider_screen
            .or(background_reads_working.then_some(AgentStatus::Working));
        let working_marker = self.working_marker;
        let blocked_marker = self.blocked_marker;
        let mut screen_working = working_marker || provider_screen == Some(AgentStatus::Working);
        let screen_marker = provider_screen
            .or(blocked_marker.then_some(AgentStatus::Blocked))
            .or(working_marker.then_some(AgentStatus::Working));
        // Only a title read after the window can confirm a held marker; one
        // the settle deadline accepted may be the old conversation's too. Listed work
        // can't pin that on a reporting pane, whose title stays without a glyph.
        let held_marker = if program_root.is_some() {
            self.provider_screen
                .or(blocked_marker.then_some(AgentStatus::Blocked))
                .or(working_marker.then_some(AgentStatus::Working))
        } else {
            screen_marker
        };
        self.screen_held = screen_hold_after(
            self.screen_held,
            held_marker,
            fresh_title.filter(|_| evidence.title_fresh),
        );
        // The two-second evidence settle accepts uncertain titles as level
        // state; it does not make an unchanged Working title new work. Give
        // that title five seconds from observing the switch and five seconds
        // of PTY quiet, without releasing the newer policy's screen hold.
        let hook = (title_provider == TitleProvider::Muse && !exited && !gone)
            .then(|| muse_hook_status(self.muse_hook_state, title, screen_working))
            .flatten();
        let stale_busy_title = matches!(title, Some(AgentStatus::Working | AgentStatus::Blocked));
        let silent_switch_settled = !settling
            && hook.is_none()
            && self.silent_switch_until.is_some_and(|until| now >= until)
            && stale_busy_title
            && idle >= SILENT_SWITCH_SETTLE
            && screen_marker.is_none()
            && !exited
            && !bell;
        if !silent_switch_settled
            && stale_busy_title
            && !exited
            && !bell
            && screen_marker.is_none()
            && let Some(until) = self.silent_switch_until
        {
            let deadline = until
                .max(now + SILENT_SWITCH_SETTLE.saturating_sub(idle))
                .max(settle_deadline.unwrap_or(now));
            next_deadline = Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
        }

        if title_provider == TitleProvider::Grok {
            // Debounces retain only attributable source evidence. The current
            // uncertain title/row can still show as level state, without a hold.
            if fresh_title == Some(AgentStatus::Blocked) {
                self.grok_blocked_at = Some(now);
            } else {
                let blocked_age = self
                    .grok_blocked_at
                    .map(|at| now.saturating_duration_since(at));
                title = hold_grok_blocked(title, blocked_age);
                if title == Some(AgentStatus::Blocked)
                    && let Some(at) = self.grok_blocked_at
                {
                    let deadline = at + Duration::from_millis(751);
                    next_deadline = Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
                }
                if matches!(title, Some(AgentStatus::Idle))
                    || blocked_age.is_some_and(|age| age > Duration::from_millis(750))
                {
                    self.grok_blocked_at = None;
                }
            }

            let (working, last_seen, hold_deadline) = grok_screen_working_state(
                screen_working,
                // A held row gets the wake grace once it goes, so this repaint hold
                // only covers a row beside a running turn.
                provider_screen == Some(AgentStatus::Working)
                    && !settling
                    && !self.screen_held
                    && !background_holds,
                self.grok_screen_working_at,
                now,
            );
            screen_working = working;
            self.grok_screen_working_at = last_seen;
            if let Some(deadline) = hold_deadline {
                next_deadline = Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
            }
        }
        if title != Some(AgentStatus::Blocked) && provider_screen == Some(AgentStatus::Blocked) {
            title = provider_screen;
        }
        // A reporter can miss a prompt it is waiting on. Blocked read now from
        // the provider's screen or title, or a configured marker, beats a
        // Working root so the Blocked notification still fires. A title from
        // before an unsettled silent switch, or a held screen, is not read now.
        let visible_blocked = [
            (provider_screen == Some(AgentStatus::Blocked))
                .then_some(TerminalStatusReason::ProviderScreen),
            (fresh_title == Some(AgentStatus::Blocked) && self.silent_switch_until.is_none())
                .then_some(TerminalStatusReason::ProviderTitle),
            blocked_marker.then_some(TerminalStatusReason::BlockedMarker),
        ]
        .into_iter()
        .flatten()
        .find(|reason| status_is_attributable(settling, self.screen_held, *reason));

        let fallback_raw = hook.unwrap_or_else(|| {
            if screen_done {
                AgentStatus::Done
            } else if silent_switch_settled {
                AgentStatus::Idle
            } else {
                combine_title_status(exited, base, title, screen_working)
            }
        });
        self.program_explicit_completions = program_status.explicit_completions;
        self.program_idle_completions = program_status.idle_completions;
        // Codex can receive an automated startup prompt before its first UUID
        // title arrives. A PSP Working edge in that first binding confirms the
        // work; later binding switches still require a new submission.
        let codex_submitted_turn = submitted_turn || session.initial_unbound_submission();
        let codex_idle_completions =
            if title_provider == TitleProvider::Codex && codex_submitted_turn {
                new_idle
            } else {
                0
            };
        let codex_idle_completion = codex_idle_completions > 0
            && program_root.is_some_and(|root| root.state == ProgramState::Idle)
            && program_status.working_to_idle_revision > program_status.clear_revision;
        if codex_idle_completion {
            self.codex_idle_done = true;
        } else if !program_root.is_some_and(|root| root.state == ProgramState::Idle)
            || title_provider != TitleProvider::Codex
        {
            self.codex_idle_done = false;
        }
        // A report held at Working has finished nothing yet. Counting it would
        // stamp the pane as finished and float it. The release is its own event.
        let background_held = background_holds && program_root.is_some();
        let new_completions = if background_held {
            0
        } else {
            new_explicit + codex_idle_completions
        };
        let previous_completion_revision = self.completion_revision;
        self.completion_revision = self.completion_revision.wrapping_add(new_completions);
        let masked_blocked = program_root
            .filter(|root| root.state == ProgramState::Working)
            .and(visible_blocked);
        let raw = program_root.map_or(fallback_raw, |root| {
            if masked_blocked.is_some() {
                AgentStatus::Blocked
            } else if background_held {
                AgentStatus::Working
            } else if screen_done || root.state == ProgramState::Idle && self.codex_idle_done {
                AgentStatus::Done
            } else {
                program_status_state(root)
            }
        });
        let raw_reason = masked_blocked
            .or(background_held.then_some(TerminalStatusReason::BackgroundWork))
            .or(screen_done.then_some(TerminalStatusReason::ProviderScreen))
            .unwrap_or_else(|| {
                program_root.map_or_else(
                    || {
                        if silent_switch_settled && !exited && !bell {
                            TerminalStatusReason::Quiet
                        } else if hook == Some(raw) {
                            TerminalStatusReason::ProviderHook
                        } else {
                            status_reason(
                                raw,
                                exited,
                                bell,
                                title,
                                provider_screen,
                                working_marker,
                                blocked_marker,
                            )
                        }
                    },
                    program_status_reason,
                )
            });
        let raw_attributable = status_is_attributable(settling, self.screen_held, raw_reason);
        let (status, latch, armed) = if program_root.is_some() {
            // Authoritative protocol states bypass the visible-source latch.
            // Only the Codex transition above derives Done from PSP Idle.
            (raw, false, submitted_turn)
        } else if silent_switch_settled {
            // Retiring stale level state is neither a finish nor readiness
            // evidence for a turn in the replacement conversation.
            self.provider_settled = false;
            (raw, false, false)
        } else if raw_attributable {
            latch_done_after_readiness(
                self.prev_raw,
                raw,
                self.done_latch,
                can_latch_completion(
                    !working_markers.is_empty() || self.antigravity_ui,
                    self.semantic_title_status.is_some(),
                ),
                self.completion_armed || screen_done,
                submitted_turn,
            )
        } else {
            // An old screen marker must not start an edge which completes when
            // it disappears. Keep the new binding's explicit submission only.
            (raw, false, submitted_turn)
        };
        // Title, marker, hook, bell and program-status evidence can describe
        // the same edge. Count it once; retain additional title completions
        // from this batch. Every program Working edge counts, whatever the
        // provider: a held close must see a turn that ran while it waited.
        let mut completions = if raw_attributable {
            title_completions.max(u64::from(latch && !self.done_latch))
        } else {
            0
        };
        completions = completions.max(new_explicit + new_idle);
        if exited && self.reason != TerminalStatusReason::ProcessExit {
            completions = completions.max(1);
        }
        self.launch_completion_revision = self.launch_completion_revision.wrapping_add(completions);
        // Codex reports a finished turn, but tmux doesn't pass that on. There its titles tell,
        // and a whole turn can run between two looks of the app.
        if title_provider == TitleProvider::Codex
            && session.titles_are_passed_on()
            && raw_attributable
        {
            self.completion_revision = self.completion_revision.wrapping_add(title_completions);
        }
        self.prev_raw =
            (program_root.is_none() && raw_attributable && !silent_switch_settled && !is_starting)
                .then_some(raw);
        self.done_latch = latch;
        self.completion_armed = armed;

        if program_root.is_none()
            && let Some(deadline) = fallback_status_deadline(now, idle, status, activity_fallback)
                .into_iter()
                .chain(settle_deadline)
                .min()
        {
            next_deadline = Some(next_deadline.map_or(deadline, |old| old.min(deadline)));
        }

        let reason = masked_blocked
            .or(background_held.then_some(TerminalStatusReason::BackgroundWork))
            .or(screen_done.then_some(TerminalStatusReason::ProviderScreen))
            .unwrap_or_else(|| {
                program_root.map_or_else(
                    || {
                        if silent_switch_settled {
                            TerminalStatusReason::Quiet
                        } else if hook == Some(status) {
                            TerminalStatusReason::ProviderHook
                        } else {
                            status_reason(
                                status,
                                exited,
                                bell,
                                title,
                                provider_screen,
                                working_marker,
                                blocked_marker,
                            )
                        }
                    },
                    program_status_reason,
                )
            });
        let reason = if background_holds && reason == TerminalStatusReason::ProviderScreen {
            TerminalStatusReason::BackgroundWork
        } else {
            reason
        };
        // The root guards send and close while the prompt is covered. Don't
        // record a new turn in the gap and ring again on the same finish.
        let attributable =
            !prompt_gap && status_is_attributable(settling, self.screen_held, reason);
        if exited {
            next_deadline = None;
        }
        // A report that the provider isn't working settles it, as an Idle
        // title does. A Working report alone is not readiness: Codex reports
        // Working while it boots a resumed session, with no prompt.
        if screen_done || program_root.is_some_and(|root| root.state != ProgramState::Working) {
            self.provider_settled = true;
        }
        let completion_ready = self.provider_settled || submitted_turn;
        let coverage = if program_root.is_some() {
            TerminalStatusCoverage::ProgramStatus
        } else if title_provider == TitleProvider::Antigravity
            && (program_status.reported || self.antigravity_ui)
        {
            TerminalStatusCoverage::ProviderVisible
        } else {
            self.fallback_coverage
        };
        let background = background.filter(|_| !exited);
        let public_changed = status != self.status
            || background != self.background
            || reason != self.reason
            || coverage != self.coverage
            || attributable != self.attributable
            || binding_changed
            || completions > 0
            || completion_ready != self.completion_ready
            || self.completion_revision != previous_completion_revision;
        if public_changed {
            self.snapshot_seq = self.snapshot_seq.wrapping_add(1);
        }
        self.working_after_submission = match (self.status, status) {
            (_, s) if s != AgentStatus::Working => false,
            (AgentStatus::Working, _) => self.working_after_submission,
            _ => session.first_submission_at().is_some(),
        };
        match (self.status, status) {
            (AgentStatus::Blocked, AgentStatus::Blocked) => {}
            (_, AgentStatus::Blocked) => self.draft_before_question = session.unsent_text(),
            (AgentStatus::Blocked, _) => session.question_over(self.draft_before_question),
            _ => {}
        }
        self.status = status;
        self.background = background;
        self.reason = reason;
        self.only_starting = is_starting
            && status == AgentStatus::Working
            && reason == TerminalStatusReason::ProviderTitle;
        let by_title = session.titles_are_passed_on()
            && reason == TerminalStatusReason::ProviderTitle
            && !blocked_marker;
        // Without the place, a card on the screen of tmux can be a split's. In the agent's own
        // pane it's the agent's, whatever the title says.
        let by_card = reason == TerminalStatusReason::ProviderScreen && self.choice_card;
        let own_card = self.choice_card && matches!(session.agent_place(), PanePlace::Here(_));
        self.asks_out_of_sight =
            status == AgentStatus::Blocked && (away || ((by_title || by_card) && !own_card));
        self.coverage = coverage;
        self.attributable = attributable;
        self.binding_rev = binding_rev;
        self.completion_ready = completion_ready;
        if public_changed && let Some(root) = program_root {
            log::debug!(
                "program status source=osc7501 launch={} state={:?} kind={:?} badge={:?}",
                session.id,
                root.state,
                root.kind,
                status
            );
        }
        (public_changed, next_deadline)
    }
}

fn program_status_state(root: &RootStatus) -> AgentStatus {
    match root.state {
        ProgramState::Idle => AgentStatus::Idle,
        ProgramState::Working => AgentStatus::Working,
        ProgramState::Blocked => AgentStatus::Blocked,
        // The four-badge model has no Error badge. A failed, stopped turn is
        // finished for ctl wait and attention, with the error source retained.
        ProgramState::Done | ProgramState::Error => AgentStatus::Done,
        ProgramState::Clear => AgentStatus::Idle, // clear never creates a root record
    }
}

fn program_status_reason(root: &RootStatus) -> TerminalStatusReason {
    if root.state == ProgramState::Error {
        TerminalStatusReason::ProgramStatusError
    } else {
        TerminalStatusReason::ProgramStatus(root.kind)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleProvider {
    Claude,
    Codex,
    Grok,
    Muse,
    Antigravity,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AgentTitleFrame {
    status: Option<AgentStatus>,
    name: Option<String>,
}

impl TitleProvider {
    /// Whether a `ctl new --prompt` task may be typed: only these providers
    /// have a verified readiness and acceptance protocol.
    fn has_startup_protocol(self) -> bool {
        matches!(self, Self::Claude | Self::Codex | Self::Grok)
    }

    /// Whether the pane's program is a known OSC 7501 reporter. Only these
    /// panes accept a report as status. Anything a shell, opencode or Amp
    /// pane prints can carry one, `cat` of a file included, and a report's
    /// origin can't be checked.
    fn reports_program_status(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::Grok | Self::Muse | Self::Antigravity
        )
    }

    fn from_program(program: &str) -> Self {
        let leaf = program
            .trim()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let stem = leaf
            .strip_suffix(".exe")
            .or_else(|| leaf.strip_suffix(".cmd"))
            .or_else(|| leaf.strip_suffix(".bat"))
            .unwrap_or(&leaf);
        match stem {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "grok" => Self::Grok,
            "muse" => Self::Muse,
            "agy" | "antigravity" => Self::Antigravity,
            _ => Self::Other,
        }
    }
}

/// Parse one provider-owned title frame into independent lifecycle and naming
/// observations. Unknown titles produce neither: every process sharing the PTY
/// can emit OSC titles, and those events carry no process identity.
fn parse_agent_title(provider: TitleProvider, title: Option<&str>) -> Option<AgentTitleFrame> {
    let title = title?.trim();
    match provider {
        TitleProvider::Claude => {
            let marker = title.chars().next()?;
            let status = match marker {
                // Claude owns this title protocol. Claude 2.1.228+ uses
                // half-circle busy frames; older releases used braille frames.
                // Long-running tools can leave one frame unchanged for minutes,
                // so age is not completion evidence.
                '◐' | '◑' | '◒' | '◓' => AgentStatus::Working,
                marker if ('\u{2800}'..='\u{28ff}').contains(&marker) => AgentStatus::Working,
                '✳' => AgentStatus::Idle,
                _ => return None,
            };
            let rest = &title[marker.len_utf8()..];
            if !rest.is_empty() && !rest.chars().next().is_some_and(char::is_whitespace) {
                return None;
            }
            let name = rest.trim().to_string();
            Some(AgentTitleFrame {
                status: Some(status),
                name: (!name.is_empty()).then_some(name),
            })
        }
        TitleProvider::Codex => {
            // Codex 0.147 publishes action-required before the thread field.
            // Its normal contract is `thread | run-state [spinner]`; older
            // releases used `thread | run-state · activity`.
            for prefix in ["[ ! ] Action Required", "[ . ] Action Required"] {
                if let Some(rest) = title.strip_prefix(prefix) {
                    let name = if rest.is_empty() {
                        None
                    } else {
                        let name = rest.strip_prefix(" | ")?.trim();
                        (!name.is_empty()).then_some(name.to_string())
                    };
                    return Some(AgentTitleFrame {
                        status: Some(AgentStatus::Blocked),
                        name,
                    });
                }
            }

            // Parse state only from the final segment: thread names may contain
            // words such as "working", "ready", or "action required".
            let (name, state) = title.rsplit_once(" | ")?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(AgentTitleFrame {
                status: Some(codex_title_state(state)?),
                name: Some(name.to_string()),
            })
        }
        TitleProvider::Grok => {
            let parts = title.split(" - ").map(str::trim).collect::<Vec<_>>();
            if parts.last() != Some(&"grok") {
                return None;
            }
            let payload = &parts[..parts.len() - 1];
            let (status, name_start) = match payload {
                ["⚠ Action Required", spinner, _activity, ..] if is_grok_spinner(spinner) => {
                    (Some(AgentStatus::Blocked), 3)
                }
                [spinner, _activity, ..] if is_grok_spinner(spinner) => {
                    // The spinner is Grok's semantic busy bit. Activity prose is
                    // intentionally open-ended and changes as tools are added.
                    // Grok removes both fields when it returns to Idle.
                    (Some(AgentStatus::Working), 2)
                }
                [reserved, ..] if *reserved == "⚠ Action Required" || is_grok_spinner(reserved) =>
                {
                    // A partial reserved prefix may come from a custom title
                    // layout or a generated name. Keep the name, but make no
                    // lifecycle claim without the complete provider frame.
                    (None, 0)
                }
                // With no complete state/activity prefix, every segment before
                // the provider sentinel belongs to the generated session name.
                _ => (Some(AgentStatus::Idle), 0),
            };
            let name = payload[name_start..]
                .iter()
                .filter(|part| !part.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" - ");
            Some(AgentTitleFrame {
                status,
                name: (!name.is_empty()).then_some(name),
            })
        }
        TitleProvider::Muse => {
            let name = title
                .split_once(' ')
                .filter(|(spinner, _)| is_codex_spinner(spinner))
                .map(|(_, name)| name)
                .unwrap_or(title);
            (!name.is_empty() && !name.contains(['/', '\\', ':'])).then(|| AgentTitleFrame {
                status: None,
                name: Some(name.to_string()),
            })
        }
        TitleProvider::Antigravity | TitleProvider::Other => None,
    }
}

fn is_codex_spinner(value: &str) -> bool {
    matches!(
        value,
        "⠋" | "⠙" | "⠹" | "⠸" | "⠼" | "⠴" | "⠦" | "⠧" | "⠇" | "⠏"
    )
}

fn codex_title_state(state: &str) -> Option<AgentStatus> {
    let state = state.trim();
    if let Some((run_state, activity)) = state.split_once('·') {
        if activity.contains('·') {
            return None;
        }
        let run_state = run_state.trim().to_ascii_lowercase();
        let activity = activity.trim().to_ascii_lowercase();
        return match (run_state.as_str(), activity.as_str()) {
            ("ready", "action required") => Some(AgentStatus::Blocked),
            ("ready", "") => Some(AgentStatus::Idle),
            ("starting" | "working" | "thinking" | "waiting", activity) if !activity.is_empty() => {
                Some(AgentStatus::Working)
            }
            _ => None,
        };
    }

    let mut parts = state.split_whitespace();
    let run_state = parts.next()?.to_ascii_lowercase();
    let activity = parts.next();
    if parts.next().is_some() {
        return None;
    }
    match (run_state.as_str(), activity) {
        ("ready", None) => Some(AgentStatus::Idle),
        ("starting" | "working" | "thinking" | "waiting", None) => Some(AgentStatus::Working),
        ("starting" | "working" | "thinking" | "waiting", Some(spinner))
            if is_codex_spinner(spinner) =>
        {
            Some(AgentStatus::Working)
        }
        _ => None,
    }
}

fn title_status(
    provider: TitleProvider,
    title: Option<&str>,
    _age: Option<Duration>,
) -> Option<AgentStatus> {
    parse_agent_title(provider, title).and_then(|frame| frame.status)
}

fn title_status_trace(
    provider: TitleProvider,
    muse_cwd_label: Option<&str>,
    titles: &[Option<String>],
) -> Vec<AgentStatus> {
    titles
        .iter()
        .filter_map(|title| match provider {
            TitleProvider::Muse => muse_title_status(title.as_deref(), muse_cwd_label),
            provider => title_status(provider, title.as_deref(), None),
        })
        .collect()
}

/// Muse's title carries state only as the pane's cwd label, spinner-prefixed
/// while working; any other title says nothing about this pane.
fn muse_title_status(title: Option<&str>, cwd_label: Option<&str>) -> Option<AgentStatus> {
    match muxel_core::muse::title_state(title?, cwd_label?)? {
        muxel_core::muse::MuseState::Working => Some(AgentStatus::Working),
        _ => Some(AgentStatus::Idle),
    }
}

/// Muse's root-session hooks. A permission prompt outranks Muse's
/// still-spinning title, and a finished turn stays Done until a title or the
/// screen shows new work. Hooked work adds nothing: an interrupted turn fires
/// no hook, so titles or output activity tell when work stops.
fn muse_hook_status(
    hook: Option<muxel_core::muse::MuseState>,
    title: Option<AgentStatus>,
    screen_working: bool,
) -> Option<AgentStatus> {
    use muxel_core::muse::MuseState;
    match hook? {
        MuseState::Blocked => Some(AgentStatus::Blocked),
        MuseState::Done if !screen_working && title != Some(AgentStatus::Working) => {
            Some(AgentStatus::Done)
        }
        MuseState::Idle | MuseState::Working | MuseState::Done => None,
    }
}

fn has_working_to_nonworking_edge(statuses: &[AgentStatus]) -> bool {
    let mut saw_working = false;
    for status in statuses {
        if saw_working && *status != AgentStatus::Working {
            return true;
        }
        saw_working |= *status == AgentStatus::Working;
    }
    false
}

/// Once a provider proves its semantic title protocol, an unrelated OSC title
/// must not erase that observation or reactivate the weak PTY activity heuristic.
fn sticky_title_status(
    previous: Option<AgentStatus>,
    observed: Option<AgentStatus>,
) -> Option<AgentStatus> {
    observed.or(previous)
}

/// Leave Claude's input box and Codex's editor out of every screen-based status
/// source, markers included, so a draft can't set status. Chrome outside them
/// still counts: a permission form's `❯ 1.` row, or the `esc to interrupt`
/// footer below Claude's box in a tmux pane, which never sees Claude's title.
fn status_screen_context(provider: TitleProvider, screen: &crate::startup::Screen) -> Cow<'_, str> {
    let context = match provider {
        TitleProvider::Claude => screen.claude_status_context(),
        TitleProvider::Codex => screen.codex_status_context(),
        _ => None,
    };
    context.map_or(Cow::Borrowed(screen.text.as_str()), Cow::Owned)
}

/// Whether `provider` is asking to trust its folder, from its recorded question.
/// Muse's isn't recorded, so muxel can't tell.
fn folder_trust_card(provider: TitleProvider, screen: &crate::startup::Screen) -> bool {
    match provider {
        // A folder, or the repository it is in.
        TitleProvider::Claude => screen.trust_card(
            ["No, exit", "Yes, I trust this "],
            "enter to confirm · esc to cancel",
        ),
        TitleProvider::Codex => {
            screen.codex_folder_card()
                || screen.trust_card(
                    ["1. Trust and continue", "2. "],
                    "enter continue · esc back",
                )
        }
        // Full screen, or `--minimal`.
        TitleProvider::Grok => {
            screen.trust_card(["Yes, proceed", "No, quit"], "Grok Build ")
                || screen.trust_card(["y Yes, proceed", "n No, quit"], "Enter or y to trust")
        }
        TitleProvider::Antigravity => screen.antigravity_trust_card(),
        TitleProvider::Muse | TitleProvider::Other => false,
    }
}

/// The question on `screen` that a startup task must not be typed into. Any of
/// Claude's counts, told by the key hints under it, so one it rewords still does.
fn startup_question(
    provider: TitleProvider,
    screen: &crate::startup::Screen,
    own: bool,
) -> Option<StartupQuestion> {
    if folder_trust_card(provider, screen) {
        return Some(StartupQuestion::FolderTrust);
    }
    let waiting = match provider {
        TitleProvider::Claude | TitleProvider::Codex => {
            let context = status_screen_context(provider, screen);
            let keys = if provider == TitleProvider::Claude {
                muxel_core::control::claude_question_keys
            } else {
                muxel_core::control::codex_question_keys
            };
            // A card quoted above or in a live composer isn't asking us.
            (provider == TitleProvider::Claude && is_claude_blocked_prompt(&context))
                || (matches!(context, Cow::Borrowed(_))
                    && muxel_core::control::asks_for_a_choice(&context, own, keys))
        }
        TitleProvider::Grok => is_grok_question(&screen.text),
        TitleProvider::Antigravity => screen.antigravity_waiting_for_answer(),
        TitleProvider::Muse | TitleProvider::Other => false,
    };
    waiting.then_some(StartupQuestion::Other)
}

/// Provider-owned visible UI that adds state not carried by the terminal title.
fn provider_screen_status(provider: TitleProvider, screen: &str) -> Option<AgentStatus> {
    let (status, background) = provider_screen_read(provider, screen);
    status.or(background.map(|_| AgentStatus::Working))
}

/// What the turn itself is doing, and apart from that what runs beside it.
fn provider_screen_read(
    provider: TitleProvider,
    screen: &str,
) -> (Option<AgentStatus>, Option<BackgroundWork>) {
    match provider {
        TitleProvider::Claude => {
            let work = claude_screen_work(screen);
            let status = if is_claude_blocked_prompt(screen) {
                Some(AgentStatus::Blocked)
            } else {
                work.foreground.then_some(AgentStatus::Working)
            };
            (status, work.background)
        }
        TitleProvider::Grok => grok_screen_read(screen),
        TitleProvider::Muse => (None, muse_background(screen)),
        _ => (None, None),
    }
}

/// Muse leaves its Backgrounded message in the transcript. Only the tree
/// below the composer lists live terminals. Its spinner can change every frame.
fn muse_background(screen: &str) -> Option<BackgroundWork> {
    let rows: Vec<_> = screen.lines().map(str::trim).collect();
    let rule = rows
        .iter()
        .rposition(|row| !row.is_empty() && row.chars().all(|ch| ch == '─'))?;
    let mut footer = rows[rule + 1..].iter().filter(|row| !row.is_empty());
    if !footer.next()?.ends_with(" · ↓ to select") {
        return None;
    }
    let shells = footer
        .take_while(|row| row.starts_with(['├', '└', '│']))
        .filter(|row| {
            let row = row.trim_start_matches(['├', '└', '│', '─', ' ']);
            let mut columns = row
                .rsplit("  ")
                .map(str::trim)
                .filter(|column| !column.is_empty());
            match columns.next() {
                Some("running") => true,
                Some(_) => columns.next() == Some("running"),
                None => false,
            }
        })
        .count() as u32;
    (shells > 0).then_some(BackgroundWork {
        shells,
        ..Default::default()
    })
}

#[cfg(test)]
fn antigravity_card_fixture(name: &str) -> String {
    serde_json::from_str::<std::collections::HashMap<String, String>>(include_str!(
        "fixtures/agy-1.5.13-screens.json"
    ))
    .unwrap()
    .remove(name)
    .unwrap()
}

#[cfg(test)]
fn antigravity_screen_fixture(name: &str) -> String {
    serde_json::from_str::<std::collections::HashMap<String, String>>(include_str!(
        "fixtures/agy-1.5.14-screens.json"
    ))
    .unwrap()
    .remove(name)
    .unwrap()
}

#[cfg(test)]
fn paint_antigravity_card(session: &TerminalSession, screen: &str) {
    session
        .process_probe_output(format!("\x1b[2J\x1b[H{}", screen.replace('\n', "\r\n")).as_bytes());
    session.set_idle_for_test(Duration::from_secs(5));
}

/// A finished turn beside listed subagents reads Working. Shells and monitors
/// remain metadata. Listings may outlive the work, so every hold is bounded.
/// A released turn stays released until new foreground work is observed.
const BACKGROUND_HOLD: Duration = Duration::from_secs(3 * 60 * 60);
/// When subagent work ends the agent wakes for it, moments later. Done in that
/// gap would alert and float the pane just before it starts working again.
const BACKGROUND_WAKE_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default)]
struct BackgroundHold {
    turn_ended_at: Option<Instant>,
    holding: bool,
    cleared_at: Option<Instant>,
    released: bool,
}

impl BackgroundHold {
    /// Whether this finished turn still reads Working, and when that may change.
    fn observe(
        &mut self,
        work: Option<BackgroundWork>,
        turn_running: bool,
        now: Instant,
    ) -> (bool, Option<Instant>) {
        if turn_running {
            *self = Self::default();
            return (false, None);
        }
        if self.released {
            return (false, None);
        }
        if work.is_some_and(|work| work.subagents) {
            let until = *self.turn_ended_at.get_or_insert(now) + BACKGROUND_HOLD;
            self.cleared_at = None;
            if now < until {
                self.holding = true;
                return (true, Some(until));
            }
            self.release(now);
            return (false, None);
        }
        if self.holding {
            let until = *self.cleared_at.get_or_insert(now) + BACKGROUND_WAKE_GRACE;
            let until = self
                .turn_ended_at
                .map_or(until, |ended| until.min(ended + BACKGROUND_HOLD));
            if now < until {
                return (true, Some(until));
            }
        }
        self.release(now);
        (false, None)
    }

    fn release(&mut self, now: Instant) {
        self.turn_ended_at.get_or_insert(now);
        self.holding = false;
        self.cleared_at = None;
        self.released = true;
    }
}

/// Grok's panel sits directly above its composer: a header with a count, then a
/// row per item. `v Tasks 1` / `· Run Sleep 45 seconds`. A loop under Watchers is
/// a scheduled wake, not running work.
fn grok_panel_background(screen: &str) -> BackgroundWork {
    let rows: Vec<&str> = screen
        .lines()
        .map(str::trim)
        .filter(|row| !row.is_empty())
        .collect();
    let mut work = BackgroundWork::default();
    // Grok's custom status line below the box can start with a corner too.
    // Look for one or more input rows and the matching bottom edge.
    let Some(composer) = (0..rows.len()).rfind(|&i| {
        let bottom = match rows[i].chars().next() {
            Some('╭') => '╰',
            Some('┌') => '└',
            _ => return false,
        };
        let below = &rows[i + 1..];
        let sides = below.iter().take_while(|row| row.starts_with('│')).count();
        sides > 0 && below.get(sides).is_some_and(|row| row.starts_with(bottom))
    }) else {
        return work;
    };
    let mut items: Vec<&str> = Vec::new();
    for row in rows[..composer].iter().rev().take(24) {
        let mut words = row.split_whitespace();
        let header = match (words.next(), words.next(), words.next(), words.next()) {
            (Some("v" | ">"), Some(group), Some(count), None) => {
                count.parse::<u32>().ok().map(|count| (group, count))
            }
            _ => None,
        };
        let Some((group, count)) = header else {
            items.push(row);
            continue;
        };
        if items.len() > count as usize {
            break;
        }
        match group {
            "Tasks" => work.shells += count,
            "Subagents" => work.subagents |= count > 0,
            "Watchers" => {
                work.monitors += items
                    .iter()
                    .filter(|item| item.split_whitespace().nth(1) == Some("Monitor"))
                    .count() as u32;
            }
            _ => break,
        }
        items.clear();
    }
    work
}

fn grok_screen_read(screen: &str) -> (Option<AgentStatus>, Option<BackgroundWork>) {
    let panel = grok_panel_background(screen);
    let mut work = BackgroundWork::default();
    let mut foreground = false;
    // Older Grok draws counted rows instead of the panel.
    for line in screen.lines() {
        let counts = live_background_counts(
            line,
            &["◎", "·"],
            &["command", "monitor", "loop", "subagent"],
            false,
        );
        for (count, kind) in counts.into_iter().flatten() {
            match kind.trim_end_matches('s') {
                "command" => {
                    foreground = true;
                    work.shells += count;
                }
                "monitor" | "loop" => work.monitors += count,
                _ => work.subagents = true,
            }
        }
    }
    let background = if !panel.is_empty() { panel } else { work };
    let status = if is_grok_question(screen) {
        Some(AgentStatus::Blocked)
    } else {
        foreground.then_some(AgentStatus::Working)
    };
    (status, (!background.is_empty()).then_some(background))
}

/// Grok's unanswered question card, read only while the card's own footer is
/// the screen's last row: a card quoted above the composer is not one. Under a
/// tmux status bar the card isn't read, and the title's Working stands.
fn is_grok_question(screen: &str) -> bool {
    let rows: Vec<_> = screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(footer) = rows.last() else {
        return false;
    };
    if !footer.starts_with("Tab:next answer")
        || !footer.contains("Esc:scrollback")
        || !footer.ends_with("Shift+x:dismiss")
    {
        return false;
    }
    rows.iter()
        .any(|row| row.starts_with("♦ Waiting on answers for "))
        && rows
            .iter()
            .any(|row| row.contains("↑/↓ navigate · y copy") && row.contains("Enter:submit"))
        && rows
            .iter()
            .filter(|row| {
                let row = row.trim_start_matches('│').trim();
                row.split_once(" (○) ")
                    .or_else(|| row.split_once(" (●) "))
                    .is_some_and(|(number, label)| {
                        number.parse::<usize>().is_ok_and(|number| number > 0)
                            && !label.trim().is_empty()
                    })
            })
            .count()
            >= 2
}

/// A redraw between tools can briefly leave the prompt without a busy hint.
const SCREEN_DONE_SETTLE: Duration = Duration::from_secs(3);

#[derive(Default)]
struct ScreenTurnEnd {
    submission: u64,
    deadline: Option<Instant>,
    /// A finish has already counted and no new work has been seen.
    counted: bool,
}

/// Only the last activity above the live prompt and its own footer count.
/// A covered box says nothing about whether work resumed.
fn claude_prompt_status(screen: &crate::startup::Screen) -> Option<AgentStatus> {
    let rows = screen
        .claude_input_rows(true)
        .or_else(|| screen.claude_input_rows(false))?;
    let busy = screen.claude_footer_busy(rows.end);
    if busy == Some(true) {
        return Some(AgentStatus::Working);
    }
    // Claude can add a wrapped recap below the finish.
    let mut finished = None;
    let mut recap = false;
    for line in screen.text.lines().take(rows.start - 1).map(str::trim) {
        if line.is_empty() {
            recap = false;
        } else if finished == Some(true) && line.starts_with("※ recap: ") {
            recap = true;
        } else if !recap {
            finished = Some(is_claude_completed_foreground_row(line));
        }
    }
    if finished? {
        busy.map(|_| AgentStatus::Done)
    } else {
        Some(AgentStatus::Working)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ClaudeScreenWork {
    foreground: bool,
    background: Option<BackgroundWork>,
}

/// Newest row first, as a redraw leaves older rows above. The footer is live, so
/// once it has said what's running a finished turn's old count means nothing.
fn claude_screen_work(screen: &str) -> ClaudeScreenWork {
    let mut newer_rows = [None, None];
    let mut footer_read = false;
    let mut footer_proves_empty = false;
    let mut background = None;
    for line in screen.lines().rev() {
        if !footer_read && let Some(listed) = claude_mode_footer(line) {
            footer_read = true;
            footer_proves_empty = listed.is_none();
            background = listed;
        }
        if is_claude_live_foreground_row(line)
            || (!footer_proves_empty
                && live_background_counts(line, &["·"], &["command"], true).is_some())
        {
            return ClaudeScreenWork {
                foreground: true,
                background,
            };
        }
        if !footer_read {
            if let Some(footer) = claude_live_task_footer(line, newer_rows) {
                let listed = claude_task_footer_work(&footer);
                footer_read = true;
                background = (!listed.is_empty()).then_some(listed);
            } else if let Some(listed) = claude_background_row_work(line) {
                return ClaudeScreenWork {
                    foreground: false,
                    background: Some(listed),
                };
            }
        }
        if is_claude_completed_foreground_row(line) {
            return ClaudeScreenWork {
                foreground: false,
                background,
            };
        }
        newer_rows[1] = newer_rows[0];
        newer_rows[0] = Some(line);
    }
    ClaudeScreenWork {
        foreground: false,
        background,
    }
}

/// Claude's footer in every permission mode: `⏵⏵ auto mode on · 3 shells · ← 4
/// agents`. `← 4 agents` is on every footer and is not a running count. Outer
/// `None` when this isn't the footer, inner when it lists nothing.
fn claude_mode_footer(line: &str) -> Option<Option<BackgroundWork>> {
    if !crate::startup::claude_mode_line(line) {
        return None;
    }
    let mut work = BackgroundWork::default();
    for segment in line.trim().split(" · ").skip(1) {
        let segment = segment.trim();
        if segment == "/tasks to see subagents" {
            work.subagents = true;
        } else if let Some((count, kind)) = segment.split_once(' ')
            && let Ok(count) = count.parse::<u32>()
        {
            match kind {
                "shell" | "shells" => work.shells += count,
                "monitor" | "monitors" => work.monitors += count,
                _ => {}
            }
        }
    }
    Some((!work.is_empty()).then_some(work))
}

fn claude_task_footer_work(footer: &str) -> BackgroundWork {
    let mut work = BackgroundWork::default();
    let summary = footer.trim().trim_start_matches("Auto mode on · ");
    for task in summary.split(" · ").flat_map(|group| group.split(", ")) {
        if let Some((count, kind)) = task.split_once(' ')
            && let Ok(count) = count.parse::<u32>()
        {
            match kind {
                "shell" | "shells" => work.shells += count,
                "monitor" | "monitors" => work.monitors += count,
                _ => {}
            }
        }
    }
    work
}

fn claude_live_task_footer(line: &str, newer_rows: [Option<&str>; 2]) -> Option<String> {
    if is_claude_live_task_footer_line(line) {
        return Some(line.trim().to_string());
    }
    if !line.trim().starts_with("Auto mode") {
        return None;
    }

    let mut footer = line.trim().to_string();
    let mut previous = line;
    for row in newer_rows.into_iter().flatten() {
        if row.trim().is_empty() {
            return None;
        }
        if previous.ends_with(char::is_whitespace) || row.starts_with(char::is_whitespace) {
            footer.push(' ');
        }
        footer.push_str(row.trim());
        if is_claude_live_task_footer_line(&footer) {
            return Some(footer);
        }
        previous = row;
    }
    None
}

fn is_claude_live_task_footer_line(line: &str) -> bool {
    let Some(summary) = line.trim().strip_prefix("Auto mode on · ") else {
        return false;
    };
    let mut tasks = summary
        .split(" · ")
        .flat_map(|group| group.split(", "))
        .peekable();
    tasks.peek().is_some() && tasks.all(is_claude_live_task_count)
}

fn is_claude_live_task_count(task: &str) -> bool {
    let Some((count, kind)) = task.split_once(' ') else {
        return false;
    };
    let Ok(count) = count.parse::<usize>() else {
        return false;
    };
    if count == 0 {
        return false;
    }
    let base = if count == 1 {
        kind
    } else {
        let Some(base) = kind.strip_suffix('s') else {
            return false;
        };
        base
    };
    matches!(
        base,
        "shell"
            | "monitor"
            | "agent"
            | "team"
            | "local agent"
            | "cloud session"
            | "background task"
            | "background dynamic workflow"
            | "MCP task"
            | "remote dynamic workflow"
    )
}

fn is_claude_live_foreground_row(line: &str) -> bool {
    // Claude cycles its spinner glyph every frame; any frame is the same row.
    let Some(status) = ["✻ ", "✶ ", "✽ ", "✢ ", "✳ ", "· ", "* "]
        .iter()
        .find_map(|glyph| line.trim().strip_prefix(glyph))
    else {
        return false;
    };
    let Some((activity, metrics)) = status.rsplit_once(" (") else {
        return false;
    };
    if activity
        .trim_end()
        .strip_suffix('…')
        .is_none_or(|label| label.trim().is_empty())
    {
        return false;
    }
    let Some(metrics) = metrics.strip_suffix(')') else {
        return false;
    };
    let Some((elapsed, tokens)) = metrics.split_once(" · ") else {
        return false;
    };
    is_claude_elapsed(elapsed.trim())
        && tokens
            .trim()
            .strip_suffix(" tokens")
            .is_some_and(|count| is_claude_token_count(count.trim()))
}

fn is_claude_completed_foreground_row(line: &str) -> bool {
    let Some(status) = line.trim().strip_prefix("✻ ") else {
        return false;
    };
    let Some((summary, finished_at)) = status.rsplit_once(" · done ") else {
        return false;
    };
    let Some((activity, elapsed)) = summary.rsplit_once(" for ") else {
        return false;
    };
    let finished_at = match finished_at.rsplit_once(" · ") {
        Some((time, _)) if claude_background_row_work(line).is_some() => time,
        _ => finished_at,
    };
    !activity.trim().is_empty()
        && is_claude_elapsed(elapsed.trim())
        && is_claude_clock_time(finished_at.trim())
}

fn is_claude_clock_time(value: &str) -> bool {
    let Some((clock, meridiem)) = value.rsplit_once(' ') else {
        return false;
    };
    if !matches!(meridiem, "AM" | "PM") {
        return false;
    }
    let Some((hour, minute)) = clock.split_once(':') else {
        return false;
    };
    let Ok(hour) = hour.parse::<u8>() else {
        return false;
    };
    hour != 0
        && hour <= 12
        && minute.len() == 2
        && minute.bytes().all(|byte| byte.is_ascii_digit())
        && minute.parse::<u8>().is_ok_and(|minute| minute < 60)
}

fn is_claude_token_count(value: &str) -> bool {
    // Claude 2.1.318 draws the count without an arrow between streams.
    let value = value
        .strip_prefix("↑ ")
        .or_else(|| value.strip_prefix("↓ "))
        .unwrap_or(value);
    let (number, scaled) = value
        .strip_suffix('k')
        .or_else(|| value.strip_suffix('m'))
        .map_or((value, false), |number| (number, true));
    let mut parts = number.split('.');
    let Some(whole) = parts.next() else {
        return false;
    };
    let fraction = parts.next();
    !whole.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.is_none_or(|fraction| {
            scaled && !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
        && parts.next().is_none()
}

fn is_claude_elapsed(value: &str) -> bool {
    let mut previous_rank = 4;
    for part in value.split_whitespace() {
        let Some((unit, digits)) = part
            .char_indices()
            .next_back()
            .map(|(index, unit)| (unit, &part[..index]))
        else {
            return false;
        };
        let rank = match unit {
            'h' => 3,
            'm' => 2,
            's' => 1,
            _ => return false,
        };
        if rank >= previous_rank
            || digits.is_empty()
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            return false;
        }
        previous_rank = rank;
    }
    previous_rank != 4
}

fn claude_background_row_work(line: &str) -> Option<BackgroundWork> {
    let (activity, summary) = line.trim().rsplit_once(" · ")?;
    if !activity.trim().starts_with("✻ ") {
        return None;
    }
    let shells = live_background_counts(&format!("· {summary}"), &["·"], &["shell"], false)?
        .into_iter()
        .map(|(count, _)| count)
        .sum();
    Some(BackgroundWork {
        shells,
        ..BackgroundWork::default()
    })
}

fn is_claude_blocked_prompt(screen: &str) -> bool {
    // Prompt chrome is transient and lives near the bottom of the viewport.
    // Restricting the scan avoids matching an old prompt quoted in scrollback.
    let recent = screen
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(16)
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    let has_cancel = recent.contains("esc to cancel");
    if !has_cancel {
        return false;
    }

    if recent.contains("run a dynamic workflow?") {
        return true;
    }

    let has_choice = recent.lines().any(|line| {
        let choice = line.trim().trim_start_matches(['┃', '❯']).trim();
        choice == "yes"
            || choice.starts_with("1. yes")
            || choice.starts_with("2. yes")
            || choice.starts_with("2. no")
            || choice.starts_with("3. no")
    });
    if recent.contains("do you want to proceed?") && has_choice {
        return true;
    }

    let has_navigation = [
        "tab/arrow keys to navigate",
        "arrow keys to navigate",
        "arrows to navigate",
        "↑/↓ to navigate",
        "↑↓ to navigate",
    ]
    .into_iter()
    .any(|hint| recent.contains(hint));
    recent.contains("enter to confirm") || (recent.contains("enter to select") && has_navigation)
}

/// The counts in a provider's `N kind still running` row, or `None` for any other row.
fn live_background_counts<'a>(
    line: &'a str,
    provider_markers: &[&str],
    allowed_kinds: &[&str],
    require_interrupt_hint: bool,
) -> Option<Vec<(u32, &'a str)>> {
    let words: Vec<_> = line.split_whitespace().collect();
    if words
        .first()
        .is_none_or(|word| !provider_markers.contains(word))
    {
        return None;
    }

    const INTERRUPT_HINT: [&str; 6] = ["·", "send", "a", "message", "to", "interrupt"];
    let summary_end = if words.ends_with(&INTERRUPT_HINT) {
        words.len() - INTERRUPT_HINT.len()
    } else if require_interrupt_hint {
        return None;
    } else {
        words.len()
    };
    if summary_end < 4 || words[summary_end - 2..summary_end] != ["still", "running"] {
        return None;
    }

    let summary = &words[1..summary_end - 2];
    let mut counts = Vec::new();
    let mut index = 0;
    while index < summary.len() {
        let kind = summary.get(index + 1)?;
        let count = summary[index].parse::<u32>().ok()?;
        if count == 0
            || !allowed_kinds.iter().any(|base| {
                (count == 1 && kind == base) || (count > 1 && kind.strip_suffix('s') == Some(*base))
            })
        {
            return None;
        }
        counts.push((count, *kind));
        index += 2;
        if index == summary.len() {
            return Some(counts);
        }
        if summary[index] != "·" {
            return None;
        }
        index += 1;
    }
    None
}

/// Grok's title spinner frame. Releases up to 1.0.70 animate it in braille;
/// 1.0.77 uses the ASCII frames its on-screen spinner row already drew. Only a
/// Grok pane's title ending in `grok` is read this way, so a shell's `| - …`
/// title stays a title.
fn is_grok_spinner(part: &str) -> bool {
    matches!(
        part,
        "⠋" | "⠙" | "⠹" | "⠸" | "⠼" | "⠴" | "⠦" | "⠧" | "|" | "/" | "-" | "\\"
    )
}

fn combine_title_status(
    exited: bool,
    base: AgentStatus,
    title: Option<AgentStatus>,
    screen_working: bool,
) -> AgentStatus {
    if exited {
        return AgentStatus::Done;
    }
    if base == AgentStatus::Blocked || title == Some(AgentStatus::Blocked) {
        return AgentStatus::Blocked;
    }
    // Provider-owned visible UI is independent strong evidence. Claude can
    // leave its semantic title in the Idle shape while a background command or
    // permission form remains visible.
    if screen_working {
        return AgentStatus::Working;
    }
    match title {
        Some(AgentStatus::Working) => AgentStatus::Working,
        // A bell is a stronger completion edge than an idle title.
        Some(AgentStatus::Idle) if base != AgentStatus::Done => AgentStatus::Idle,
        _ => base,
    }
}

/// Grok blinks its action-required title item off for roughly half of each
/// second while unfocused. Hold Blocked through that documented off-frame; a
/// stable Idle title clears it immediately, while approval may leave at most a
/// short tail before Working becomes visible.
fn hold_grok_blocked(
    status: Option<AgentStatus>,
    blocked_age: Option<Duration>,
) -> Option<AgentStatus> {
    match status {
        Some(AgentStatus::Working)
            if blocked_age.is_some_and(|age| age <= Duration::from_millis(750)) =>
        {
            Some(AgentStatus::Blocked)
        }
        other => other,
    }
}

/// Grok's exact foreground background-work row can disappear for a repaint.
/// Debounce only a previously observed positive row; stable absence expires.
fn hold_grok_screen_working(observed: bool, last_seen_age: Option<Duration>) -> bool {
    observed || last_seen_age.is_some_and(|age| age <= GROK_SCREEN_WORKING_HOLD)
}

fn grok_screen_working_state(
    base_working: bool,
    provider_working: bool,
    last_seen: Option<Instant>,
    now: Instant,
) -> (bool, Option<Instant>, Option<Instant>) {
    if provider_working {
        return (true, Some(now), None);
    }
    let age = last_seen.map(|at| now.saturating_duration_since(at));
    if hold_grok_screen_working(false, age) {
        let deadline = last_seen.map(|at| at + GROK_SCREEN_WORKING_HOLD + Duration::from_millis(1));
        (true, last_seen, deadline)
    } else {
        (base_working, None, None)
    }
}

/// Remove provider lifecycle decoration before a title is considered for the
/// pane's persisted automatic name. A title containing only state is not a name.
pub fn clean_agent_title(program: &str, title: &str) -> Option<String> {
    match TitleProvider::from_program(program) {
        TitleProvider::Other => Some(title.to_string()),
        provider => parse_agent_title(provider, Some(title))?.name,
    }
}

fn program_auto_title(
    session: &TerminalSession,
    provider: TitleProvider,
    exited: bool,
) -> Option<String> {
    if exited || provider != TitleProvider::Claude {
        return None;
    }
    let program_status = session.program_status_snapshot();
    if let Some(name) = program_status
        .root
        .as_ref()
        .and_then(|root| root.title.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return Some(name.to_string());
    }
    if !program_status.reported {
        return None;
    }
    let title = session.title()?;
    if let Some(frame) = parse_agent_title(provider, Some(&title)) {
        return frame.name;
    }
    // Claude drops its lifecycle glyph for the rest of the launch once its
    // capability probe succeeds, which any root report shows. So a glyph-less
    // title still names the pane after `/clear`, `/resume`, RIS or a switch
    // retires the root. This exception is for naming; title_status stays strict.
    let name = title.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Decide an agent's lifecycle state from its signals. Pure (unit-testable):
/// exit wins; then on-screen markers (working spinner, blocked prompt); then a
/// rung bell means a finished turn; then recent output is an opt-in fallback
/// for unknown terminals only.
#[cfg(test)]
fn classify(
    exited: bool,
    screen: &str,
    working: &[String],
    blocked: &[String],
    bell: bool,
    activity_fallback: bool,
    idle: Duration,
) -> AgentStatus {
    classify_facts(
        exited,
        working.iter().any(|m| screen.contains(m)),
        blocked.iter().any(|m| screen.contains(m)),
        bell,
        activity_fallback && working.is_empty(),
        idle,
    )
}

fn classify_facts(
    exited: bool,
    working: bool,
    blocked: bool,
    bell: bool,
    activity_fallback: bool,
    idle: Duration,
) -> AgentStatus {
    if exited {
        return AgentStatus::Done;
    }
    if blocked {
        return AgentStatus::Blocked;
    }
    // User-actionable input wins when a provider leaves its working marker on
    // screen behind an approval prompt.
    if working {
        return AgentStatus::Working;
    }
    if bell {
        return AgentStatus::Done;
    }
    // Raw PTY churn is useful only for unknown terminals. Known providers own
    // semantic signals; using echoed typing here would forge Working.
    if activity_fallback && idle < Duration::from_secs(2) {
        return AgentStatus::Working;
    }
    AgentStatus::Idle
}

/// Promote a working→idle transition to `Done`, latching it until the agent works
/// again. Returns `(displayed status, new latch state)`.
/// Pure half of the runtime reducer's done-latch, so a finished turn shows
/// Done even when the agent never rang the bell.
///
/// `can_latch` gates the mechanism to agents whose `Working` state has reliable
/// marker or semantic-title evidence. Other terminals infer Working from recent
/// output alone, where incidental repaint output would create a bogus Done.
fn latch_done(
    prev_raw: Option<AgentStatus>,
    raw: AgentStatus,
    latched: bool,
    can_latch: bool,
) -> (AgentStatus, bool) {
    match raw {
        // New activity or an input request replaces the previous completion.
        AgentStatus::Working | AgentStatus::Blocked => (raw, false),
        // Bell/exit is precise completion evidence. Latch it so acknowledging the
        // notification cannot turn lifecycle back into Idle.
        AgentStatus::Done => (AgentStatus::Done, true),
        AgentStatus::Idle => {
            if can_latch && (latched || prev_raw == Some(AgentStatus::Working)) {
                (AgentStatus::Done, true)
            } else {
                (AgentStatus::Idle, false)
            }
        }
    }
}

fn latch_done_after_readiness(
    prev_raw: Option<AgentStatus>,
    raw: AgentStatus,
    latched: bool,
    can_latch: bool,
    armed: bool,
    submitted: bool,
) -> (AgentStatus, bool, bool) {
    let armed_before_edge = armed || submitted;
    let (status, latched) = latch_done(prev_raw, raw, latched, can_latch && armed_before_edge);
    (
        status,
        latched,
        armed_before_edge || raw == AgentStatus::Idle,
    )
}

fn can_latch_completion(has_working_markers: bool, semantic_title_seen: bool) -> bool {
    has_working_markers || semantic_title_seen
}

fn provider_settled_after_title(
    settled: bool,
    observed_title: Option<AgentStatus>,
    submitted: bool,
) -> bool {
    settled || submitted || observed_title == Some(AgentStatus::Idle)
}

fn status_reason(
    status: AgentStatus,
    exited: bool,
    bell: bool,
    title: Option<AgentStatus>,
    provider_screen: Option<AgentStatus>,
    working_marker: bool,
    blocked_marker: bool,
) -> TerminalStatusReason {
    if exited {
        return TerminalStatusReason::ProcessExit;
    }
    match status {
        AgentStatus::Blocked if provider_screen == Some(AgentStatus::Blocked) => {
            TerminalStatusReason::ProviderScreen
        }
        AgentStatus::Blocked if title == Some(AgentStatus::Blocked) => {
            TerminalStatusReason::ProviderTitle
        }
        AgentStatus::Blocked if blocked_marker => TerminalStatusReason::BlockedMarker,
        AgentStatus::Working if provider_screen == Some(AgentStatus::Working) => {
            TerminalStatusReason::ProviderScreen
        }
        AgentStatus::Working if working_marker => TerminalStatusReason::WorkingMarker,
        AgentStatus::Working if title == Some(AgentStatus::Working) => {
            TerminalStatusReason::ProviderTitle
        }
        AgentStatus::Working => TerminalStatusReason::RecentOutput,
        AgentStatus::Done if bell => TerminalStatusReason::Bell,
        AgentStatus::Done if title.is_some() => TerminalStatusReason::ProviderTitle,
        AgentStatus::Idle if title.is_some() => TerminalStatusReason::ProviderTitle,
        AgentStatus::Done | AgentStatus::Idle => TerminalStatusReason::Quiet,
        AgentStatus::Blocked => TerminalStatusReason::BlockedMarker,
    }
}

/// Whether the status can be attributed to the current provider binding, so
/// the app may notify for it and record it as the last status seen. While a
/// switch reported out of band settles, the status still shows level state,
/// but that may be the old conversation's: a blocked title or prompt read just
/// before or after the switch. A process exit is this launch's own fact, and
/// a bell rings only for output read after the switch window. A status read
/// from a screen marker stays non-attributable while `screen_held`, which
/// starts at the switch, however fresh the output around it.
fn status_is_attributable(settling: bool, screen_held: bool, reason: TerminalStatusReason) -> bool {
    match reason {
        TerminalStatusReason::ProcessExit | TerminalStatusReason::Bell => true,
        // The binding switch clears the old root, so a current root report is
        // provider-owned evidence even while an older title is settling.
        TerminalStatusReason::ProgramStatus(_) | TerminalStatusReason::ProgramStatusError => true,
        TerminalStatusReason::ProviderScreen
        | TerminalStatusReason::BackgroundWork
        | TerminalStatusReason::BlockedMarker
        | TerminalStatusReason::WorkingMarker
            if screen_held =>
        {
            false
        }
        _ => !settling,
    }
}

/// Whether status read from a screen marker is still held as possibly the old
/// conversation's. The hold starts when a binding switches out of band; the
/// screen isn't captured at that moment, so later captures decide. Fresh bytes
/// alone don't make an unchanged prompt the new conversation's; the hold ends
/// the first time a screen capture shows no marker, or when a title read after
/// the switch window reports the state the screen shows.
fn screen_hold_after(
    held: bool,
    screen: Option<AgentStatus>,
    fresh_title: Option<AgentStatus>,
) -> bool {
    held && screen.is_some() && fresh_title != screen
}

fn status_coverage(
    provider: TitleProvider,
    working_markers: &[String],
    blocked_markers: &[String],
) -> TerminalStatusCoverage {
    if !matches!(provider, TitleProvider::Other | TitleProvider::Antigravity) {
        TerminalStatusCoverage::ProviderVisible
    } else if !working_markers.is_empty() || !blocked_markers.is_empty() {
        TerminalStatusCoverage::VisibleMarkers
    } else {
        TerminalStatusCoverage::ActivityOnly
    }
}

fn should_capture_status_screen(
    previous_generation: u64,
    current_generation: u64,
    has_visible_sources: bool,
) -> bool {
    has_visible_sources && previous_generation != current_generation
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusScreenCapture {
    None,
    Now,
    At(Instant),
}

fn status_screen_capture_plan(
    previous_generation: u64,
    current_generation: u64,
    has_visible_sources: bool,
    last_capture: Option<Instant>,
    now: Instant,
) -> StatusScreenCapture {
    if !should_capture_status_screen(previous_generation, current_generation, has_visible_sources) {
        return StatusScreenCapture::None;
    }
    if let Some(deadline) = last_capture.map(|at| at + STATUS_SCREEN_SCAN_INTERVAL)
        && now < deadline
    {
        return StatusScreenCapture::At(deadline);
    }
    StatusScreenCapture::Now
}

/// When Working read from recent output expires, for a terminal judged by
/// output activity.
fn fallback_status_deadline(
    now: Instant,
    idle: Duration,
    status: AgentStatus,
    activity_fallback: bool,
) -> Option<Instant> {
    (status == AgentStatus::Working && activity_fallback && idle < Duration::from_secs(2))
        .then(|| now + (Duration::from_secs(2) - idle))
}

/// The wall-clock time `at` stands for.
fn wall_time_at(at: Instant) -> SystemTime {
    let (now, wall) = (Instant::now(), SystemTime::now());
    if at >= now {
        wall.checked_add(at - now).unwrap_or(wall)
    } else {
        wall.checked_sub(now - at).unwrap_or(wall)
    }
}

fn runtime_timer_is_current(current: u64, callback: u64) -> bool {
    current == callback
}

/// How long to wait for a runtime deadline. One that already passed (typically
/// while the refresh that computed it was still running) fires at once rather
/// than being dropped: a pending screen capture or fallback expiry must still be
/// serviced. Every deadline is computed strictly after its refresh's `now`, so a
/// zero-delay refresh makes progress instead of rescheduling itself.
fn runtime_timer_delay(deadline: Instant, now: Instant) -> Duration {
    deadline.saturating_duration_since(now)
}

pub(crate) fn is_submission_input(bytes: &[u8]) -> bool {
    bytes == b"\r"
}

/// How the mouse copies/pastes in a terminal pane (a global setting parsed from
/// `Settings.terminal_mouse`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalMouseMode {
    /// Right-click copies the selection, or pastes when nothing is selected.
    #[default]
    CopyPaste,
    /// Right-click opens a Copy/Paste menu; selection stays manual.
    RightClickMenu,
    /// Selecting text copies it immediately; right-click pastes.
    CopyOnSelect,
}

impl TerminalMouseMode {
    /// Parse the persisted setting string; unknown values fall back to the default.
    pub fn from_setting(s: &str) -> Self {
        match s {
            "menu" => Self::RightClickMenu,
            "copy_on_select" => Self::CopyOnSelect,
            _ => Self::CopyPaste,
        }
    }
}

/// Default cursor shape for a terminal pane (a global setting parsed from
/// `Settings.cursor_shape`). Programs that emit DECSCUSR (`CSI Ps SP q`) or
/// `OSC 50` still override this per pane until they reset with `CSI 0 SP q`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalCursorShape {
    /// Solid block cursor (hollow outline when unfocused).
    #[default]
    Block,
    /// Thin vertical bar (beam) at the leading edge of the cell.
    Bar,
    /// Thin horizontal underline at the bottom of the cell.
    Underline,
}

impl TerminalCursorShape {
    /// Parse the persisted setting string; unknown values fall back to the default.
    pub fn from_setting(s: &str) -> Self {
        match s {
            "bar" | "beam" => Self::Bar,
            "underline" => Self::Underline,
            _ => Self::Block,
        }
    }

    pub(crate) fn to_alacritty(self) -> alacritty_terminal::vte::ansi::CursorShape {
        use alacritty_terminal::vte::ansi::CursorShape;
        match self {
            Self::Block => CursorShape::Block,
            Self::Bar => CursorShape::Beam,
            Self::Underline => CursorShape::Underline,
        }
    }
}

/// How a child ended, carried from `ProfiledPtyChunk::Exit` to the view in one piece so
/// the three same-typed optionals can't be transposed at a call site.
struct ExitInfo {
    code: Option<i32>,
    signal: Option<String>,
    read_error: Option<String>,
}

/// Drain whatever is already buffered on the channel into `output`, stopping
/// at an Exit event or once [`MAX_BYTES_PER_TURN`] is buffered (the rest stays
/// queued for the next drain turn).
fn coalesce_pending(
    rx: &ProfiledPtyReceiver,
    instance_id: Uuid,
    output: &mut PtyOutput,
    exit: &mut Option<ExitInfo>,
) {
    while let Ok(more) = rx.try_recv() {
        match more {
            ProfiledPtyChunk::Output {
                bytes,
                timing,
                read_at,
            } => {
                if let Some(timing) = timing {
                    profile::output_drained(instance_id, timing, rx.take_profile_peak());
                }
                output.push(&bytes, read_at);
            }
            ProfiledPtyChunk::Exit {
                code,
                signal,
                read_error,
            } => {
                *exit = Some(ExitInfo {
                    code,
                    signal,
                    read_error,
                });
                return;
            }
        }
        if output.len() >= MAX_BYTES_PER_TURN {
            return;
        }
    }
}

pub struct TerminalView {
    instance_id: Uuid,
    session: Arc<TerminalSession>,
    forward_macos_agent_edit_keys: bool,
    startup_turn: Option<muxel_core::control::StartupTurn>,
    focus_handle: FocusHandle,
    focus_window: FocusWindow,
    /// Enter or Escape pressed in this terminal and not yet released.
    pressed_key: Option<String>,
    ime_window: Option<ImeWindowBinding>,
    palette: TerminalPalette,
    font_family: SharedString,
    font_size: f32,
    mouse_mode: TerminalMouseMode,
    cursor_shape: TerminalCursorShape,
    exited: bool,
    /// The child's exit code once it has exited (`None` = still running or the
    /// code wasn't reported by the OS/PTY). `Some(1)` may mean a signal — see
    /// `exit_signal`.
    exit_code: Option<i32>,
    /// The signal that killed the child, when one did (see `ProfiledPtyChunk::Exit`).
    exit_signal: Option<String>,
    /// Set when the session ended on a PTY read error rather than a clean EOF —
    /// the child may still have been healthy (see `ProfiledPtyChunk::Exit`).
    exit_read_error: Option<String>,
    /// Error from a failed launch (e.g. the agent program isn't on PATH), captured
    /// for the dev console. `None` when the program launched fine.
    launch_error: Option<String>,
    /// Latched when the child first draws non-whitespace content. Kept here so
    /// an animated loading overlay does not rescan the terminal grid every frame.
    has_visible_content: bool,
    /// Until the terminal is first drawn: whether its pane has the keyboard,
    /// which something else can hold for it meanwhile.
    undrawn_focus: Option<bool>,
    /// On-screen markers that classify the agent's status (per-agent).
    working_markers: Vec<String>,
    blocked_markers: Vec<String>,
    title_provider: TitleProvider,
    runtime: RuntimeStatusState,
    /// Last time we `cx.notify()`'d a paint from the drain loop (background throttle).
    last_paint_notify: std::cell::Cell<std::time::Instant>,
    /// Profiler correlation only: advances once per output-driven `cx.notify()`.
    /// State is fixed-size per pane and no terminal content is retained.
    profile_notify_generation: std::cell::Cell<u64>,
    profile_last_notify_cause: std::cell::Cell<Option<TerminalNotifyCause>>,
    profile_focus: bool,
    /// A throttled batch must still paint if output stops before the next batch.
    /// The generation invalidates an older, later timer when interactive output
    /// brings the deadline forward.
    pending_paint_deadline: std::cell::Cell<Option<std::time::Instant>>,
    paint_timer_generation: std::cell::Cell<u64>,
    /// The deadline of a pending paint that a cursor-hide hold
    /// ([`CURSOR_HIDE_HOLD`]) set, while it is pending. A status repaint from
    /// any path waits for it too, so it can't draw the frame the hold skips.
    paint_hold_until: std::cell::Cell<Option<std::time::Instant>>,
    /// Which windows display this terminal. See [`DisplayEpoch`].
    displayed_in: std::cell::RefCell<DisplayStamps>,
    /// While no window displays it: the facts its last repaint carried.
    hidden_facts: Option<RenderFacts>,
    _drain: Task<()>,
    _runtime_events: Task<()>,
}

/// The window whose keyboard a terminal's program hears about: the one that shows
/// it. Popping a pane out, docking it or giving its project a window of its own
/// moves the terminal to another one.
struct FocusWindow {
    id: WindowId,
    observer: Option<TerminalFocusObserver>,
    _listeners: [Subscription; 4],
}

impl FocusWindow {
    fn watch(
        focus: &FocusHandle,
        observer: Option<TerminalFocusObserver>,
        window: &mut Window,
        cx: &mut Context<TerminalView>,
    ) -> Self {
        let id = window.window_handle().window_id();
        let focus_in = cx.on_focus_in(focus, window, |view, window, cx| {
            view.keyboard_moved(true, window, cx);
        });
        let focus_out = cx.on_focus_out(focus, window, |view, _, window, cx| {
            view.keyboard_moved(false, window, cx);
        });
        // Those two come with a frame, and a minimized window draws none.
        let left = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.keyboard_moved(false, window, cx);
            }
        });
        // Neither does one that closed.
        let view = cx.weak_entity();
        let closed = cx.on_window_closed(move |cx, closed| {
            let _ = view.update(cx, |view, _| {
                if closed == id && view.has_keyboard() {
                    view.report_focus(false);
                }
            });
        });
        Self {
            id,
            observer,
            _listeners: [focus_in, focus_out, left, closed],
        }
    }
}

struct ImeWindowBinding {
    id: WindowId,
    lifetime: Rc<()>,
    _blur: Subscription,
    _activation: Subscription,
}

/// Optional app-owned diagnostic invoked at the existing GPUI terminal focus
/// edge. Muxel injects it only while the opt-in profiler is enabled, keeping
/// platform/window knowledge out of this crate without creating a dependency
/// cycle.
pub type TerminalFocusObserver = fn(Uuid, bool, &mut Window, &mut App);

/// Provider evidence for one ctl paste-and-submit operation. Capture before
/// pasting; the caller owns deadlines, input-revision guards and the one retry.
pub struct PromptSubmission {
    session: std::sync::Weak<TerminalSession>,
    binding_revision: u64,
    provider: TitleProvider,
    instance_id: Uuid,
    input: String,
    expected_input: String,
    before_title: u64,
    /// The program's latest Working turn as Enter went in
    /// ([`ProgramStatusSnapshot::working_revision`]), from
    /// [`Self::enter_pressed`]. Until then no report confirms the prompt.
    before_report: Option<u64>,
    allow_working_title: bool,
    before_prompt: Option<String>,
    origin: Option<PromptOriginProof>,
    observable: bool,
}

impl PromptSubmission {
    /// Whether this pane can show a receipt for this prompt at all. Without
    /// one, waiting for confirmation only delays the caller.
    pub fn observable(&self) -> bool {
        self.observable
    }

    /// Take the status report sample as Enter goes in. Call it in the UI
    /// update that presses Enter: output is parsed on the UI thread, so no
    /// report lands between the two. A turn that began before, even between
    /// the paste and the Enter, then can't confirm this prompt.
    pub fn enter_pressed(&mut self) {
        self.before_report = self
            .session
            .upgrade()
            .map(|session| session.program_status_snapshot().working_revision);
    }
}

struct PromptOriginProof {
    frame: crate::startup::CodexCtlOrigin,
    title_generation: u64,
    resize_revision: u64,
    first_binding_title: std::cell::Cell<Option<u64>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptSubmissionState {
    Accepted,
    Retryable,
    Unconfirmed,
    Interrupted,
}

fn with_startup_view<R>(
    view: &WeakEntity<TerminalView>,
    session: &Arc<TerminalSession>,
    cx: &mut AsyncApp,
    action: impl FnOnce(&TerminalView) -> R,
) -> Result<R, crate::startup::Stop> {
    view.update(cx, |view, _| {
        (!view.exited && Arc::ptr_eq(&view.session, session)).then(|| action(view))
    })
    .ok()
    .flatten()
    .ok_or(crate::startup::Stop::Interrupted)
}

fn claude_startup_ready(
    screen: &crate::startup::Screen,
    title: Option<&str>,
    blocked_markers: &[String],
    empty: bool,
) -> bool {
    let Some(context) = screen.claude_composer_context(empty) else {
        return false;
    };
    parse_agent_title(TitleProvider::Claude, title).and_then(|frame| frame.status)
        != Some(AgentStatus::Working)
        && provider_screen_status(TitleProvider::Claude, &context).is_none()
        && !blocked_markers
            .iter()
            .any(|marker| !marker.is_empty() && context.contains(marker))
}

fn startup_ready(
    provider: TitleProvider,
    screen: &crate::startup::Screen,
    title: Option<&str>,
    blocked_markers: &[String],
    empty: bool,
) -> bool {
    if provider == TitleProvider::Claude {
        return claude_startup_ready(screen, title, blocked_markers, empty);
    }
    let context = match provider {
        TitleProvider::Codex => screen.codex_composer_context(empty),
        // Grok supports configurable/hidden prompt prefixes and multiline
        // editors. Its semantic idle title, after its configured startup settle,
        // is the supported admission signal; do not guess a universal glyph.
        TitleProvider::Grok => Some(screen.text.clone()),
        _ => return false,
    };
    let Some(context) = context else {
        return false;
    };
    parse_agent_title(provider, title).and_then(|frame| frame.status) == Some(AgentStatus::Idle)
        && provider_screen_status(provider, &context).is_none()
        && (provider != TitleProvider::Codex
            || ![
                "Trust this folder?",
                "Folder access",
                "enter continue · esc quit",
            ]
            .iter()
            .any(|chrome| context.contains(chrome)))
        && !blocked_markers
            .iter()
            .any(|marker| !marker.is_empty() && context.contains(marker))
}

/// Starting/Waiting are useful display states but do not establish that a new
/// user task was accepted. Do not use the sticky display status or our CR marker.
fn startup_title_working(provider: TitleProvider, title: Option<&str>) -> bool {
    if parse_agent_title(provider, title).and_then(|frame| frame.status)
        != Some(AgentStatus::Working)
    {
        return false;
    }
    if provider == TitleProvider::Codex {
        let Some((_, state)) = title.and_then(|title| title.rsplit_once(" | ")) else {
            return false;
        };
        return matches!(
            state
                .split_whitespace()
                .next()
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("working" | "thinking")
        );
    }
    true
}

fn startup_draft_matches(
    provider: TitleProvider,
    screen: &crate::startup::Screen,
    input: &str,
) -> bool {
    match provider {
        TitleProvider::Claude => screen.claude_draft_matches(input),
        TitleProvider::Codex => screen.codex_draft_matches(input),
        _ => false,
    }
}

fn startup_empty_composer(provider: TitleProvider, screen: &crate::startup::Screen) -> bool {
    match provider {
        TitleProvider::Claude => screen.claude_composer_context(true).is_some(),
        TitleProvider::Codex => screen.codex_composer_context(true).is_some(),
        _ => false,
    }
}

fn startup_pending_draft_matches(
    provider: TitleProvider,
    screen: &crate::startup::Screen,
    input: &str,
) -> bool {
    match provider {
        TitleProvider::Claude => screen.claude_exact_draft(input),
        TitleProvider::Codex => screen.codex_exact_retry_draft(input),
        _ => false,
    }
}

struct StartupAttempt<'a> {
    provider: TitleProvider,
    input: &'a str,
    expected_input: String,
    before_title: u64,
    /// The program's latest Working turn as Enter went in
    /// ([`ProgramStatusSnapshot::working_revision`]). `None`: no report
    /// confirms the prompt.
    before_report: Option<u64>,
    // ctl sends begun during an existing turn need matching transcript proof.
    // Startup attempts keep their existing title-based confirmation. Either
    // way, the working-title and working-report receipts share this gate.
    allow_working_title: bool,
    before_prompt: Option<String>,
    instance_id: Uuid,
}

fn startup_has_fresh_user_row(attempt: &StartupAttempt<'_>, prompt: Option<&str>) -> bool {
    prompt.is_some_and(|prompt| {
        crate::startup::normalized(prompt) == attempt.expected_input
            && attempt.before_prompt.as_deref() != Some(attempt.expected_input.as_str())
    })
}

fn startup_retry_allowed(
    attempt: &StartupAttempt<'_>,
    screen: &crate::startup::Screen,
    title: Option<&str>,
    blocked_markers: &[String],
    prompt: Option<&str>,
) -> bool {
    attempt.provider == TitleProvider::Codex
        && !startup_has_fresh_user_row(attempt, prompt)
        && screen.codex_exact_retry_draft(attempt.input)
        && startup_ready(attempt.provider, screen, title, blocked_markers, false)
}

fn startup_provider_accepted(
    attempt: &StartupAttempt<'_>,
    screen: &crate::startup::Screen,
    title: Option<&str>,
    title_generation: u64,
    prompt: Option<&str>,
) -> bool {
    if startup_draft_matches(attempt.provider, screen, attempt.input) {
        return false;
    }
    let fresh_user_row = startup_has_fresh_user_row(attempt, prompt)
        && startup_empty_composer(attempt.provider, screen);
    fresh_user_row
        || (attempt.allow_working_title
            && title_generation != attempt.before_title
            && startup_title_working(attempt.provider, title))
}

/// Where a turn can confirm the prompt, a root report that began a Working turn
/// after the Enter (`working_report` is the program's latest) is a receipt
/// too, unless the prompt still sits in the composer; a turn already running at
/// the Enter is not one, however often it reports. A program that reports its
/// turns through OSC 7501 drops its title's status glyph (Claude does), so for
/// a prompt with a blank line, which no transcript row can match, it is the
/// only receipt.
fn startup_report_accepted(
    attempt: &StartupAttempt<'_>,
    screen: &crate::startup::Screen,
    working_report: u64,
) -> bool {
    attempt.allow_working_title
        && attempt.provider.reports_program_status()
        && attempt
            .before_report
            .is_some_and(|before| working_report > before)
        && !startup_draft_matches(attempt.provider, screen, attempt.input)
}

/// The provider title a controller task's startup judges, with its change
/// generation: a tmux-wrapped pane's title read through tmux, else the PTY's own.
fn startup_title(
    session: &TerminalSession,
    probe: Option<&crate::startup::TitleProbe>,
) -> (u64, Option<String>) {
    match probe {
        Some(probe) => probe.snapshot(),
        None => session.title_as_proof(),
    }
}

fn ctl_title_can_confirm(
    provider: TitleProvider,
    screen: &crate::startup::Screen,
    title: Option<&str>,
    status: AgentStatus,
) -> bool {
    matches!(status, AgentStatus::Idle | AgentStatus::Done)
        && !matches!(
            parse_agent_title(provider, title).and_then(|frame| frame.status),
            Some(AgentStatus::Working | AgentStatus::Blocked)
        )
        && !matches!(
            provider_screen_read(provider, &screen.text).0,
            Some(AgentStatus::Working | AgentStatus::Blocked)
        )
}

/// A ctl receipt is either a turn starting after an idle pane, which needs a
/// provider status title muxel can read (not one it has tmux pass on) or a launch
/// that reports its turns through OSC 7501 (`reports`; tmux drops those too),
/// or a fresh transcript row beside an empty composer. Those readers stop at
/// the first blank line, so only a prompt without one can match; a row
/// repeating the previous prompt is never fresh; and Grok's composer is never
/// known empty.
fn ctl_acceptance_observable(
    provider: TitleProvider,
    title: Option<&str>,
    reports: bool,
    allow_working_title: bool,
    input: &str,
    before_prompt: Option<&str>,
) -> bool {
    let title_receipt = allow_working_title
        && (reports
            || parse_agent_title(provider, title)
                .and_then(|frame| frame.status)
                .is_some());
    let transcript_receipt = matches!(provider, TitleProvider::Claude | TitleProvider::Codex)
        && !input.trim().lines().any(|line| line.trim().is_empty())
        && before_prompt != Some(crate::startup::normalized(input).as_str());
    title_receipt || transcript_receipt
}

fn prompt_submission_state(
    attempt: &StartupAttempt<'_>,
    screen: &crate::startup::Screen,
    title: Option<&str>,
    title_generation: u64,
    prompt: Option<&str>,
    marker_sets: [&[String]; 2],
    origin: Option<&PromptOriginProof>,
) -> PromptSubmissionState {
    if startup_provider_accepted(attempt, screen, title, title_generation, prompt) {
        PromptSubmissionState::Accepted
    } else if cfg!(windows)
        && attempt.provider == TitleProvider::Codex
        && !startup_has_fresh_user_row(attempt, prompt)
        && origin.is_some_and(|proof| {
            (proof.title_generation == title_generation
                || proof.first_binding_title.get() == Some(title_generation))
                && screen.codex_ctl_retry_draft(attempt.input, &proof.frame)
        })
        && codex_ctl_ready(screen, title, marker_sets, false)
    {
        PromptSubmissionState::Retryable
    } else {
        PromptSubmissionState::Unconfirmed
    }
}

/// Existing panes may deliberately publish only their thread name. A strict
/// ctl editor proof does not require a semantic Idle title, but positive work,
/// permission and menu evidence must still veto the retry.
fn codex_ctl_ready(
    screen: &crate::startup::Screen,
    title: Option<&str>,
    marker_sets: [&[String]; 2],
    empty: bool,
) -> bool {
    let Some(context) = screen.codex_composer_context(empty) else {
        return false;
    };
    if matches!(
        parse_agent_title(TitleProvider::Codex, title).and_then(|frame| frame.status),
        Some(AgentStatus::Working | AgentStatus::Blocked)
    ) {
        return false;
    }
    if title.is_some_and(|title| {
        matches!(
            title.trim().to_ascii_lowercase().as_str(),
            "working" | "thinking" | "starting" | "waiting" | "blocked" | "action required"
        )
    }) {
        return false;
    }
    if title
        .and_then(|title| title.rsplit_once(" | "))
        .is_some_and(|(_, state)| {
            let state = state.trim().to_ascii_lowercase();
            matches!(
                state.split_whitespace().next(),
                Some("working" | "thinking" | "starting" | "waiting" | "blocked")
            ) || state.starts_with("action required")
        })
    {
        return false;
    }
    let lower = context.to_ascii_lowercase();
    ![
        "esc to interrupt",
        "esc interrupt",
        "ctrl+c to interrupt",
        "trust this folder?",
        "folder access",
        "enter continue · esc quit",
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
    .any(|chrome| lower.contains(chrome))
        && !marker_sets
            .into_iter()
            .flatten()
            .any(|marker| !marker.is_empty() && context.contains(marker))
}

fn ctl_transcript_prompt(
    provider: TitleProvider,
    screen: &crate::startup::Screen,
    history: impl FnOnce() -> String,
) -> Option<String> {
    match provider {
        TitleProvider::Antigravity => None,
        TitleProvider::Codex => screen.codex_ctl_transcript_prompt(),
        _ => muxel_core::readaloud::prompt_from_screen(&history()),
    }
}

async fn confirm_startup_submission(
    view: &WeakEntity<TerminalView>,
    session: &Arc<TerminalSession>,
    cx: &mut AsyncApp,
    guard: &mut crate::startup::Guard,
    armed_at: Instant,
    attempt: &StartupAttempt<'_>,
    probe: Option<&crate::startup::TitleProbe>,
) -> Result<(), crate::startup::Stop> {
    use crate::startup::{Acceptance, AcceptanceAction};
    let mut acceptance = Acceptance::default();
    let started = Instant::now();
    loop {
        let (accepted, retryable) = with_startup_view(view, session, cx, |view| {
            guard.check(armed_at.elapsed(), session.input_rev())?;
            let (generation, title) = startup_title(session, probe);
            let working_report = session.program_status_snapshot().working_revision;
            let screen = session.startup_screen();
            let history = session.recent_text(500);
            let prompt = muxel_core::readaloud::prompt_from_screen(&history);
            let accepted = startup_provider_accepted(
                attempt,
                &screen,
                title.as_deref(),
                generation,
                prompt.as_deref(),
            ) || startup_report_accepted(attempt, &screen, working_report);
            // Grok can restore a previously stashed draft after accepting a
            // task. Its retained text is not a safe Enter-retry predicate.
            let retryable = startup_retry_allowed(
                attempt,
                &screen,
                title.as_deref(),
                &view.blocked_markers,
                prompt.as_deref(),
            );
            Ok::<_, crate::startup::Stop>((accepted, retryable))
        })??;
        match acceptance.observe(started.elapsed(), accepted, retryable) {
            AcceptanceAction::Accepted => {
                guard.submitted(startup_now_ms());
                return Ok(());
            }
            AcceptanceAction::RetryEnter => {
                // Recheck session, ownership and input revision on admission;
                // never re-paste the task or retry an ambiguous provider.
                write_startup_input(
                    view,
                    session,
                    cx,
                    guard,
                    armed_at,
                    crate::ControlInput::Submit,
                )
                .await?;
                guard.input_finished();
                profile::startup_event(
                    attempt.instance_id,
                    "codex",
                    "automation-enter-retry",
                    armed_at.elapsed(),
                    1,
                );
            }
            AcceptanceAction::Failed => {
                guard.fail(crate::startup::Stop::NotAccepted);
                return Err(crate::startup::Stop::NotAccepted);
            }
            AcceptanceAction::Observe => {
                if !acceptance.can_retry() {
                    guard.input_finished();
                }
            }
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

const STARTUP_POLL_MS: u64 = 100;
/// Codex's own file is read at one startup poll in this many.
const CODEX_ROLLOUT_POLLS: u32 = 5;
const STARTUP_SETTLE_MS: u128 = 2000;
const STARTUP_MAX_WAIT_MS: u64 = 30_000;
const STARTUP_KEY_GAP_MS: u64 = 150;
const STARTUP_PRE_TYPE_MS: u64 = 300;
// The prompt is typed in one burst; wait before the submit Enter so the agent
// has finished ingesting the text and treats it as a deliberate submit rather
// than a newline within a paste.
const STARTUP_SUBMIT_DELAY_MS: u64 = 400;
const STARTUP_TMUX_WAIT_MS: u64 = 2_000;
/// How long a controller task keeps checking for a ready composer after the
/// settle cap and its own fixed pauses, before it reports `NotReady`.
const STARTUP_READY_GRACE_MS: u64 = 5_000;
/// How often a tmux-wrapped controller task reads its pane title through tmux.
const STARTUP_TITLE_POLL_MS: u64 = 250;
const SHIFT_TAB: &[u8] = b"\x1b[Z";

/// A controller task's readiness deadline. The settle loop may use its whole
/// cap (a UI that never goes quiet) and the configured delay; the auto-mode
/// keys, the pre-type and pre-submit pauses that follow, and one readiness
/// window must still fit, or a slow UI would always be refused at its write.
fn controlled_startup_deadline(startup_delay_ms: u32, auto_mode_presses: u8) -> Duration {
    let keys = match auto_mode_presses {
        0 => 0,
        presses => (u64::from(presses) + 1) * STARTUP_KEY_GAP_MS,
    };
    Duration::from_millis(
        STARTUP_MAX_WAIT_MS
            + u64::from(startup_delay_ms)
            + keys
            + STARTUP_PRE_TYPE_MS
            + STARTUP_SUBMIT_DELAY_MS
            + STARTUP_READY_GRACE_MS,
    )
}

/// A key to the program takes over the prompt, even if it only opens a
/// search or recalls history. An answer goes to the card instead. Look at
/// that card when the key is sent, before the program can dismiss it.
pub(crate) struct StartupKeyboard {
    provider: TitleProvider,
    state: parking_lot::Mutex<StartupKeyboardState>,
}

enum StartupKeyboardState {
    Waiting,
    Answered(StartupQuestion, Option<Box<muxel_core::control::Question>>),
    Taken,
}

/// Normalize a recognized question card so moving the highlight cursor
/// (including on unnumbered cards like Claude's or Antigravity's trust card)
/// does not make a late redraw look like a second distinct question.
fn normalized_card(screen: &str, own: bool) -> Option<muxel_core::control::Question> {
    let mut card = muxel_core::control::question_on(screen, own)?;
    for option in &mut card.options {
        option.selected = false;
    }
    if card.options.is_empty() {
        card.text = card
            .text
            .lines()
            .map(|line| {
                line.trim_start()
                    .trim_start_matches(['❯', '›', '>', '●', '•', '▸', '▶'])
                    .trim_start()
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    Some(card)
}

fn card_accepts_yes(
    provider: TitleProvider,
    kind: StartupQuestion,
    screen: &str,
    card: Option<&muxel_core::control::Question>,
) -> bool {
    if kind == StartupQuestion::FolderTrust && provider == TitleProvider::Grok {
        return true;
    }
    let has_yes_hint = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains("(y)")
            || lower.contains("(y/n)")
            || lower.contains("[y/n]")
            || lower.contains("y to trust")
    };
    has_yes_hint(screen)
        || card.is_some_and(|q| {
            has_yes_hint(&q.text) || q.options.iter().any(|opt| has_yes_hint(&opt.label))
        })
}

impl StartupKeyboard {
    pub(crate) fn taken(&self) -> bool {
        matches!(*self.state.lock(), StartupKeyboardState::Taken)
    }

    pub(crate) fn note_input(&self, session: &TerminalSession, key: StartupKey) {
        use StartupKeyboardState::{Answered, Taken, Waiting};
        let mut state = self.state.lock();
        if matches!(*state, Taken) {
            return;
        }
        if matches!(key, StartupKey::Text)
            || matches!(self.provider, TitleProvider::Muse | TitleProvider::Other)
        {
            *state = Taken;
            return;
        }
        let screen = session.startup_screen();
        let own = session.shows_only_the_agent();
        let Some(kind) = startup_question(self.provider, &screen, own) else {
            *state = Taken;
            return;
        };
        // Enter can reach the program before the last arrow's redraw reaches
        // us. Moving the highlight doesn't make this a new question.
        let card = normalized_card(&screen.text, own);
        let same_card = matches!(
            &*state,
            Answered(previous, answered)
                if *previous == kind
                    && (kind == StartupQuestion::FolderTrust
                        || answered.as_deref() == card.as_ref())
        );
        if same_card {
            *state = Taken;
            return;
        }
        *state = match key {
            StartupKey::Navigate => Waiting,
            StartupKey::Answer => Answered(kind, card.map(Box::new)),
            StartupKey::Digit(digit) => {
                let valid = card.as_ref().is_some_and(|q| {
                    q.options
                        .iter()
                        .any(|option| option.key.as_bytes() == [digit])
                });
                if valid {
                    Answered(kind, card.map(Box::new))
                } else {
                    Taken
                }
            }
            StartupKey::Yes => {
                if card_accepts_yes(self.provider, kind, &screen.text, card.as_ref()) {
                    Answered(kind, card.map(Box::new))
                } else {
                    Taken
                }
            }
            StartupKey::Text => Taken,
        };
    }
}

/// The terminal side of [`quiet_startup`], so its timing can be tested
/// without a PTY.
trait QuietStartupTarget {
    fn accepts_input_epoch(&self, epoch: u64) -> bool;
    fn has_output(&self) -> bool;
    fn idle_for(&self) -> Duration;
    fn write_input(&self, data: &[u8]);
    fn paste(&self, text: &str) -> std::io::Result<()>;
    fn mark_turn_submitted(&self);
    fn output_unparsed(&self) -> bool;
    fn pending_tmux_input(&self) -> bool {
        false
    }
    /// See [`TerminalSession::startup_input_state`].
    fn startup_input_state(&self) -> (u64, bool);
    /// The question `provider` has up, for a person to answer.
    fn question(&self, provider: TitleProvider) -> Option<StartupQuestion>;
    fn keys_reach_agent(&self) -> bool;
    fn agent_is_gone(&self) -> bool;
    /// Have the app say that the task was given up.
    fn task_not_started(&self, why: TaskNotStarted);
}

impl QuietStartupTarget for TerminalSession {
    fn accepts_input_epoch(&self, epoch: u64) -> bool {
        TerminalSession::accepts_input_epoch(self, epoch)
    }
    fn has_output(&self) -> bool {
        TerminalSession::has_output(self)
    }
    fn idle_for(&self) -> Duration {
        TerminalSession::idle_for(self)
    }
    fn write_input(&self, data: &[u8]) {
        self.write_startup_key(data)
    }
    fn paste(&self, text: &str) -> std::io::Result<()> {
        self.write_paste(text)
    }
    fn mark_turn_submitted(&self) {
        TerminalSession::mark_prompt_submitted(self)
    }
    fn output_unparsed(&self) -> bool {
        TerminalSession::output_unparsed(self)
    }
    fn pending_tmux_input(&self) -> bool {
        TerminalSession::pending_tmux_input(self)
    }
    fn startup_input_state(&self) -> (u64, bool) {
        TerminalSession::startup_input_state(self)
    }
    fn question(&self, provider: TitleProvider) -> Option<StartupQuestion> {
        startup_question(
            provider,
            &self.startup_screen(),
            self.shows_only_the_agent(),
        )
    }
    fn keys_reach_agent(&self) -> bool {
        TerminalSession::keys_reach_agent(self)
    }
    fn agent_is_gone(&self) -> bool {
        TerminalSession::agent_is_gone(self)
    }
    fn task_not_started(&self, why: TaskNotStarted) {
        *self.task_not_started.lock() = Some(why);
    }
}

struct QuietStartup {
    provider: TitleProvider,
    input: Option<String>,
    auto_mode_presses: u8,
    startup_delay_ms: u32,
    submit: bool,
    pending: Option<crate::startup::PendingInput>,
}

/// What startup automation has typed that no Enter has taken yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typed {
    Nothing,
    /// Shift+Tab, which can open Claude's question about auto mode. The Enter that follows is
    /// there to answer that one, so only the folder-trust question counts.
    ModeKey,
    /// The keyboard revision just after our paste.
    Task(u64),
}

/// Whether startup automation may send its next key. If not, the task is given up: while the
/// agent has a question up, whose answer is for a person, and while its pane in tmux doesn't
/// have the keyboard and another one would get the key.
async fn may_type<T: QuietStartupTarget + ?Sized, F: std::future::Future<Output = ()>>(
    target: &T,
    plan: &QuietStartup,
    typed: Typed,
    timer: &mut impl FnMut(u64) -> F,
    can_write: &impl Fn() -> bool,
) -> bool {
    let known = !matches!(plan.provider, TitleProvider::Muse | TitleProvider::Other);
    // Give any in-flight tmux control key (such as `ctl answer` or Enter)
    // a moment to finish landing before deciding whether someone intervened.
    let mut waited_tmux = 0;
    while target.pending_tmux_input() && waited_tmux < STARTUP_TMUX_WAIT_MS {
        timer(STARTUP_POLL_MS).await;
        waited_tmux += STARTUP_POLL_MS;
    }
    // Give output that has arrived a moment to reach the screen.
    let mut waited = 0;
    while known && target.output_unparsed() && waited < STARTUP_SUBMIT_DELAY_MS {
        timer(STARTUP_POLL_MS).await;
        waited += STARTUP_POLL_MS;
    }
    if !can_write() {
        return false;
    }
    // Before pasting, leave the keyboard to the person who took it.
    // After the paste any key can edit the task. Enter sent it already.
    let (revision, taken) = target.startup_input_state();
    let busy = target.pending_tmux_input();
    let intervened = match typed {
        Typed::Task(pasted) => taken || busy || revision != pasted,
        Typed::Nothing | Typed::ModeKey => taken || busy,
    };
    let pasted = matches!(typed, Typed::Task(_));
    // If the keyboard also moved in tmux, don't suggest pressing Enter
    // on a task the person has changed or already sent.
    let why = if intervened {
        (!pasted || revision != 0).then_some(TaskNotStarted::KeyboardInput { pasted })
    } else if !target.keys_reach_agent() {
        Some(TaskNotStarted::NoKeyboard {
            typed: pasted,
            gone: target.agent_is_gone(),
        })
    } else if known {
        target
            .question(plan.provider)
            .filter(|asked| {
                typed != Typed::ModeKey
                    || plan.provider != TitleProvider::Claude
                    || *asked == StartupQuestion::FolderTrust
            })
            .map(TaskNotStarted::Asked)
    } else {
        None // No question muxel knows.
    };
    // A reopened runner only switches modes. It has no task to run again.
    if let Some(why) = why
        && plan.input.is_some()
    {
        target.task_not_started(why);
    }
    why.is_none() && !intervened
}

/// Whether a pane's program started with this launch. Not if its tmux session ran
/// already, and no answer counts as that: an agent takes these keys for a person's.
/// Once the pane isn't `open` any more, there's nothing to ask for.
async fn program_is_new(
    session: &Arc<TerminalSession>,
    input_epoch: u64,
    executor: &gpui::BackgroundExecutor,
    open: impl Fn() -> bool,
) -> bool {
    if !session.delivers_through_tmux() {
        return true;
    }
    let asking = async {
        let mut wait = 1;
        loop {
            executor.timer(Duration::from_secs(wait)).await;
            if !session.accepts_input_epoch(input_epoch) || !open() {
                return false;
            }
            let asked = session.clone();
            let answer = executor.spawn(async move { asked.made_its_tmux_session() });
            if let Some(new) = answer.await {
                return new;
            }
            // Its session may not be there yet, and to a host each question can be a login.
            wait = (wait * 2).min(8);
        }
    };
    let limit = Duration::from_millis(STARTUP_MAX_WAIT_MS);
    asking
        .with_timeout(limit, executor)
        .await
        .unwrap_or_else(|_| {
            log::warn!("startup input not typed: no answer whether the tmux session is new");
            false
        })
}

/// Startup automation for runners, TypeIn presets and loops — everything but a
/// controller task, which has its own verified protocol.
///
/// "Ready" = the child has produced output AND has then been quiet for
/// SETTLE_MS. This adapts to slow starters (e.g. opencode, whose first output —
/// clearing the screen — comes early but whose input box only appears seconds
/// later, once it stops emitting): we wait for the load output to actually stop,
/// not a guessed delay. SETTLE_MS is generous so a brief pause mid-load isn't
/// mistaken for ready. Capped by MAX_WAIT in case a UI never goes quiet: the
/// input is still typed at the cap. No provider title or composer is required,
/// so this works the same under tmux, for any agent and any Codex footer.
async fn quiet_startup<T: QuietStartupTarget + ?Sized, F: std::future::Future<Output = ()>>(
    target: &T,
    input_epoch: u64,
    mut timer: impl FnMut(u64) -> F,
    plan: QuietStartup,
    mut event: impl FnMut(&'static str, usize),
) {
    let can_write = || {
        target.accepts_input_epoch(input_epoch)
            && !plan
                .pending
                .as_ref()
                .is_some_and(|pending| pending.interrupted())
    };
    if !can_write() {
        return;
    }
    // Wait for the agent's first output (it has started up).
    let mut waited = 0u64;
    while !target.has_output() && waited < STARTUP_MAX_WAIT_MS {
        timer(STARTUP_POLL_MS).await;
        if !can_write() {
            return;
        }
        waited += STARTUP_POLL_MS;
    }
    event("automation-first-output", 0);
    if plan.startup_delay_ms > 0 {
        // Preset-configured fixed delay after first output — for agents that
        // keep loading well past their first draw (e.g. opencode).
        timer(plan.startup_delay_ms as u64).await;
        if !can_write() {
            return;
        }
    } else {
        // Auto: wait until output goes quiet (UI finished drawing).
        while waited < STARTUP_MAX_WAIT_MS && target.idle_for().as_millis() < STARTUP_SETTLE_MS {
            timer(STARTUP_POLL_MS).await;
            if !can_write() {
                return;
            }
            waited += STARTUP_POLL_MS;
        }
    }
    event("automation-settled", 0);
    for press in 0..plan.auto_mode_presses {
        let typed = if press > 0 {
            Typed::ModeKey
        } else {
            Typed::Nothing
        };
        if !may_type(target, &plan, typed, &mut timer, &can_write).await {
            return;
        }
        target.write_input(SHIFT_TAB);
        timer(STARTUP_KEY_GAP_MS).await;
    }
    // Confirm the mode switch with a single Enter.
    if plan.auto_mode_presses > 0 {
        if !may_type(target, &plan, Typed::ModeKey, &mut timer, &can_write).await {
            return;
        }
        target.write_input(b"\r");
        if plan.input.is_some() {
            timer(STARTUP_KEY_GAP_MS).await;
            if !can_write() {
                return;
            }
        }
    }
    if let Some(input) = &plan.input {
        timer(STARTUP_PRE_TYPE_MS).await;
        if !may_type(target, &plan, Typed::Nothing, &mut timer, &can_write).await {
            return;
        }
        if let Err(error) = target.paste(input) {
            log::warn!("startup paste refused: {error}");
            event("automation-paste-refused", 0);
            return;
        }
        let pasted = Typed::Task(target.startup_input_state().0);
        event("automation-pasted", input.len());
        // On restore, leave the prompt typed but unsubmitted.
        if plan.submit {
            timer(STARTUP_SUBMIT_DELAY_MS).await;
            if !may_type(target, &plan, pasted, &mut timer, &can_write).await {
                return;
            }
            target.mark_turn_submitted();
            target.write_input(b"\r");
            event("automation-submitted", 1);
        }
    }
}

fn startup_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// How long an agent launched with its task has to begin the turn. Codex gets
/// what a typed task gets for its composer and its acceptance together, and the
/// time it says it is starting doesn't count.
fn argument_patience(provider: TitleProvider) -> Duration {
    let ready = Duration::from_millis(STARTUP_MAX_WAIT_MS);
    match provider {
        TitleProvider::Codex => ready + crate::startup::ACCEPTANCE_WINDOW,
        _ => ready,
    }
}

/// One look at an agent launched with its task as an argument, settling the
/// task when the look decides it. `saved` is set once Codex has saved the user's
/// message, and says whether that has the task's words.
fn observe_startup_argument(
    provider: TitleProvider,
    session: &TerminalSession,
    owner: &muxel_core::control::StartupTurnOwner,
    receipt: &mut crate::startup::ArgumentReceipt,
    elapsed: Duration,
    saved: Option<bool>,
) {
    use crate::startup::ArgumentStep;
    let codex = provider == TitleProvider::Codex;
    let title = session.title();
    let title = title.as_deref();
    let reported = session.program_status_snapshot().working_revision > 0;
    // Codex asks about trust and login before it has a thread. It names the
    // thread in its title before it draws the task, so from then on a menu on
    // the screen is only the task quoting one.
    let has_thread = session.session_id_hint().is_some();
    let past_menus = has_thread || reported;
    // Nothing was typed for this turn, and a turn ends as Done only when the
    // session knows of one. The title can tell it that. Codex saves the task a
    // few seconds later, so the title doesn't show that the task was taken.
    let working = if has_thread {
        startup_title_working(provider, title)
    } else {
        reported
    };
    if codex && receipt.began_at.is_none() && (working || saved.is_some()) {
        receipt.began_at = Some(startup_now_ms());
        session.mark_argument_submitted();
    }
    let blocker = (codex && !past_menus)
        .then(|| session.startup_screen().startup_blocker())
        .flatten();
    let held = blocker.is_some() || (codex && title.is_some_and(codex_title_starting));
    let turn = if codex {
        saved
    } else {
        reported.then_some(true)
    };
    let step = receipt.observe(elapsed, held, turn);
    match blocker {
        Some(blocker) => owner.blocked(blocker),
        None => owner.unblocked(),
    }
    match step {
        ArgumentStep::Wait => {}
        ArgumentStep::Started if codex => {
            owner.argument_accepted(receipt.began_at.unwrap_or_else(startup_now_ms), session.id);
        }
        ArgumentStep::Started => owner.submitted(startup_now_ms(), session.id),
        ArgumentStep::Unconfirmed => {
            owner.fail(muxel_core::control::StartupFailure::ArgumentUnconfirmed);
        }
    }
}

async fn wait_startup_composer(
    view: &WeakEntity<TerminalView>,
    session: &Arc<TerminalSession>,
    cx: &mut AsyncApp,
    guard: &mut crate::startup::Guard,
    armed_at: Instant,
    empty: bool,
    probe: Option<&crate::startup::TitleProbe>,
) -> Result<(), crate::startup::Stop> {
    loop {
        let ready = with_startup_view(view, session, cx, |view| {
            let screen = session.startup_screen();
            let title = startup_title(session, probe).1;
            let ready = guard.ready(
                armed_at.elapsed(),
                session.input_rev(),
                startup_ready(
                    view.title_provider,
                    &screen,
                    title.as_deref(),
                    &view.blocked_markers,
                    empty,
                ),
            );
            // After paste, a quoted menu in the task is not a startup blocker.
            if empty
                && matches!(ready, Ok(false))
                && let Some(blocker) = screen.startup_blocker()
            {
                guard.blocked(blocker);
                return Err(crate::startup::Stop::NotReady);
            }
            ready
        })??;
        if ready {
            return Ok(());
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

/// One write of a controller task, through the terminal's outside-control
/// input: PTY bytes, or tmux commands for a tmux client (see
/// [`TerminalSession::control_write`]). The guard admits it on the UI thread; a
/// tmux write then counts only once tmux answers, before anything else checks.
async fn write_startup_input(
    view: &WeakEntity<TerminalView>,
    session: &Arc<TerminalSession>,
    cx: &mut AsyncApp,
    guard: &mut crate::startup::Guard,
    armed_at: Instant,
    input: crate::ControlInput,
) -> Result<(), crate::startup::Stop> {
    let submit = input == crate::ControlInput::Submit;
    let paste = matches!(input, crate::ControlInput::Paste(_));
    let (write, admitted_at) = with_startup_view(view, session, cx, |_| {
        let admitted_at = startup_now_ms();
        let mut write = None;
        let written = guard.write(armed_at.elapsed(), session.input_rev(), || {
            let pending = session.control_write_tracked(input);
            let written = match pending.ready() {
                Some(Err(error)) => Err(std::io::Error::other(error.to_string())),
                _ => Ok(()),
            };
            write = Some(pending);
            written
        });
        if paste && let Some(pending) = &write {
            guard.record_paste(
                !matches!(pending.ready(), Some(Err(error)) if !error.may_have_typed()),
            );
            if let Some(Err(error)) = pending.ready() {
                guard.write_error(error.to_string());
            }
        }
        written?;
        Ok::<_, crate::startup::Stop>((write, admitted_at))
    })??;
    let mut admitted_at = admitted_at;
    if let Some(write) = write.filter(crate::ControlWrite::is_queued) {
        if let Err(error) = write.finish().await {
            log::warn!("terminal startup automation: tmux input failed: {error}");
            if paste {
                guard.record_paste(error.may_have_typed());
            }
            guard.write_error(error.to_string());
            guard.fail(crate::startup::Stop::WriteFailed);
            return Err(crate::startup::Stop::WriteFailed);
        }
        // A tmux Enter lands when tmux runs it, not when it was queued.
        admitted_at = startup_now_ms();
    }
    if submit {
        guard.enter_admitted(admitted_at);
    }
    Ok(())
}

/// Why the drain loop most recently notified GPUI to request a redraw.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalNotifyCause {
    Immediate,
    Timer,
}

/// Content-free state sampled only when the app-level UI profiler observes a
/// focus-path failure. These counters describe notification scheduling, not
/// completion of a paint or native presentation.
#[derive(Clone, Copy, Debug)]
pub struct TerminalFocusProfile {
    pub content_generation: u64,
    pub notify_generation: u64,
    pub last_notify_age: Option<Duration>,
    pub last_notify_cause: Option<TerminalNotifyCause>,
    pub notify_pending: bool,
}

/// A window's render count, for telling which terminals it still displays.
///
/// The window advances it at the start of each render, and every terminal that
/// render displays records the new count ([`TerminalView::mark_displayed`]). A
/// window that never advances keeps its terminals displayed.
#[derive(Clone, Default)]
pub struct DisplayEpoch(std::rc::Rc<std::cell::Cell<u64>>);

impl DisplayEpoch {
    /// Call at the start of the window's render, before it displays anything.
    pub fn advance(&self) {
        self.0.set(self.0.get().wrapping_add(1));
    }
}

/// The windows that displayed a terminal, each with its render count then.
#[derive(Default)]
struct DisplayStamps(Vec<(std::rc::Weak<std::cell::Cell<u64>>, u64)>);

impl DisplayStamps {
    fn record(&mut self, epoch: &DisplayEpoch) {
        self.0.retain(|(window, _)| window.strong_count() > 0);
        let count = epoch.0.get();
        let window = std::rc::Rc::as_ptr(&epoch.0);
        match self.0.iter_mut().find(|(seen, _)| seen.as_ptr() == window) {
            Some((_, seen)) => *seen = count,
            None => self.0.push((std::rc::Rc::downgrade(&epoch.0), count)),
        }
    }

    /// Some open window displayed the terminal in its latest render, or hasn't
    /// rendered since. One that never did counts as not displaying it.
    fn displayed(&self) -> bool {
        self.0.iter().any(|(window, count)| {
            window
                .upgrade()
                .is_some_and(|current| current.get() == *count)
        })
    }
}

/// What the app reads from a terminal while rendering its sidebar rows, tab
/// pills and dashboard, apart from the screen itself. A terminal no window
/// displays still repaints when one of these changes.
#[derive(Debug, PartialEq, Eq)]
struct RenderFacts {
    /// Advances with every public runtime change (status, reason, completion).
    /// Input revisions aren't rendered, so typing alone isn't a change.
    status_seq: u64,
    submitted_turn: bool,
    /// The title as the app names a pane by it: an agent's title without its
    /// lifecycle glyph, so a spinner frame alone isn't a change.
    title_name: Option<String>,
    program_name: Option<String>,
    has_visible_content: bool,
    exited: bool,
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        if let Some(startup) = &self.startup_turn {
            startup.cancel();
        }
        profile::pane_closed(self.instance_id);
    }
}

/// A spawned terminal not yet wrapped in a view: the spec that actually ran
/// (the requested one, or the fallback shell), the live session + its output
/// receiver, and the launch error when the requested program failed to start.
/// Splitting the fallible spawn from the (infallible) gpui entity construction
/// is what lets a total launch failure surface as an error instead of a panic.
pub struct TerminalLaunch {
    spec: CommandSpec,
    rx: ProfiledPtyReceiver,
    session: Arc<TerminalSession>,
    launch_error: Option<String>,
}

/// Owns the two resources captured by the output-drain task in teardown order.
/// Rust drops struct fields in declaration order: closing the receiver first
/// wakes a backpressured PTY reader before the final session owner closes the
/// platform PTY.
struct DrainTransport {
    rx: ProfiledPtyReceiver,
    session: Arc<TerminalSession>,
}

impl TerminalLaunch {
    pub fn is_startup_cancelled(error: &anyhow::Error) -> bool {
        error.is::<crate::session::StartupLaunchCancelled>()
    }

    /// Discard the startup prompt of a late launch while keeping its new route usable.
    pub fn suppress_startup(&self) {
        self.session.suppress_startup();
    }

    /// Suppress startup typing when installing this launch during departure.
    pub fn interrupt_pending_input(&self) {
        self.session.interrupt_pending_input();
    }

    /// Spawn `spec` at `size` (`(cols, rows)`); if it can't be launched (e.g. the
    /// agent isn't installed), fall back to a shell that prints the error. Literal
    /// commands and outside-created panes surface their error without replacing
    /// the program. Other launches return `Err` only when even the fallback shell
    /// can't spawn.
    ///
    /// `size` should be the grid the pane will actually render at — see
    /// [`TerminalSession::size`]. Getting it right up front is what keeps a
    /// `tmux attach` from painting its first frame at the wrong size.
    pub fn spawn(spec: CommandSpec, size: (u16, u16)) -> anyhow::Result<Self> {
        Self::spawn_with_fallback(spec, CommandSpec::shell(), size, None)
    }

    /// Spawn for one pane, attributing PTY timings to it and giving any local
    /// fallback shell that pane's identity.
    pub fn spawn_for_instance(
        spec: CommandSpec,
        size: (u16, u16),
        instance_id: Uuid,
    ) -> anyhow::Result<Self> {
        Self::spawn_with_fallback(spec, CommandSpec::shell(), size, Some(instance_id))
    }

    /// Testable inner half of [`Self::spawn`]: the fallback spec is injectable.
    fn spawn_with_fallback(
        mut spec: CommandSpec,
        fallback: CommandSpec,
        (cols, rows): (u16, u16),
        instance_id: Option<Uuid>,
    ) -> anyhow::Result<Self> {
        if spec.startup_argument.is_some()
            && spec
                .startup_turn
                .as_ref()
                .is_some_and(|owner| !owner.is_pending())
        {
            return Err(crate::session::StartupLaunchCancelled.into());
        }
        // The view types what the launch doesn't carry, so settle it here, before
        // the two get their own copies.
        spec.type_task_unfit_for_argv();
        let spawn = |spec| TerminalSession::spawn_internal(spec, cols, rows, instance_id);
        let result = spawn(spec.clone());
        spec.task_launch_token = None;
        match result {
            Ok((session, rx)) => Ok(Self {
                spec,
                session,
                rx,
                launch_error: None,
            }),
            Err(e)
                if Self::is_startup_cancelled(&e)
                    || spec.literal_argv
                    || !spec.allow_shell_fallback =>
            {
                Err(e)
            }
            Err(e) => {
                // Capture the full error (incl. the OS code) for the dev console.
                let launch_error = format!("{e:#}");
                let prog = spec.program.replace(['\'', '"'], "");
                // `{e:#}` includes the full anyhow context chain (e.g. the real
                // OS error: "No such file or directory"), not just the top context.
                let detail = launch_error.replace(['\'', '"', '\n', '\r'], " ");
                let mut shell = fallback
                    .with_startup_input(format!(
                        "printf '%s\\n' 'muxel: could not launch {prog}: {detail}'"
                    ))
                    // The fallback runs locally in the same pane, under its limit.
                    .with_memory_limit(spec.memory_limit);
                if let Some(instance_id) = instance_id {
                    // The fallback is a local program even when the failed command
                    // was ssh or tmux. Give it only its own id, not transport env.
                    shell.env.push((
                        muxel_core::control::INSTANCE_ID_ENV.to_string(),
                        instance_id.to_string(),
                    ));
                }
                let (session, rx) = spawn(shell.clone())
                    .with_context(|| format!("fallback shell (after `{prog}` failed: {detail})"))?;
                Ok(Self {
                    spec: shell,
                    session,
                    rx,
                    launch_error: Some(launch_error),
                })
            }
        }
    }

    /// The error from a failed launch of the requested program (the fallback
    /// shell is running instead). `None` when the program launched fine.
    pub fn launch_error(&self) -> Option<&str> {
        self.launch_error.as_deref()
    }
}

/// A link under the pointer in a terminal pane: its resolved target URL and the
/// visible text displayed in the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalLink {
    pub url: String,
    pub text: String,
}

impl TerminalView {
    /// Notify now or arm one trailing-edge notify. A leading-edge throttle alone
    /// can leave the final output batch stale forever when output stops inside
    /// the interval.
    ///
    /// Every path that calls `cx.notify()` here must also arm the Windows
    /// present pump ([`crate::present_flag`]): gpui-on-Windows can draw without
    /// presenting, so a frame we schedule but never mark stays off-screen.
    fn schedule_paint(&mut self, min_interval: Duration, defer: Duration, cx: &mut Context<Self>) {
        let now = Instant::now();
        let schedule = next_paint_schedule(
            self.last_paint_notify.get(),
            self.pending_paint_deadline.get(),
            now,
            min_interval,
            defer,
        );
        self.paint_hold_until
            .set(hold_after(schedule, defer, self.paint_hold_until.get()));
        let deadline = match schedule {
            PaintSchedule::Now => {
                self.pending_paint_deadline.set(None);
                self.paint_timer_generation
                    .set(self.paint_timer_generation.get().wrapping_add(1));
                self.last_paint_notify.set(now);
                if self.profile_focus {
                    self.profile_notify_generation
                        .set(self.profile_notify_generation.get().wrapping_add(1));
                    self.profile_last_notify_cause
                        .set(Some(TerminalNotifyCause::Immediate));
                }
                cx.notify();
                profile::notify_scheduled(
                    self.instance_id,
                    profile::PaintRequest::Now,
                    min_interval,
                );
                crate::present_flag::mark_present_needed();
                return;
            }
            PaintSchedule::KeepPending => return,
            PaintSchedule::At(deadline) => deadline,
        };

        self.pending_paint_deadline.set(Some(deadline));
        let generation = self.paint_timer_generation.get().wrapping_add(1);
        self.paint_timer_generation.set(generation);
        let delay = deadline.saturating_duration_since(now);
        cx.spawn(async move |view: WeakEntity<Self>, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, |view, cx| {
                if view.paint_timer_generation.get() != generation {
                    return;
                }
                view.pending_paint_deadline.set(None);
                view.paint_hold_until.set(None);
                view.last_paint_notify.set(Instant::now());
                if view.profile_focus {
                    view.profile_notify_generation
                        .set(view.profile_notify_generation.get().wrapping_add(1));
                    view.profile_last_notify_cause
                        .set(Some(TerminalNotifyCause::Timer));
                }
                cx.notify();
                profile::notify_scheduled(
                    view.instance_id,
                    profile::PaintRequest::Timer,
                    min_interval,
                );
                crate::present_flag::mark_present_needed();
            });
        })
        .detach();
    }

    /// Wrap a spawned terminal in a view and wire up its output drain.
    pub fn new(
        launch: TerminalLaunch,
        instance_id: Uuid,
        startup_started: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_focus_observer(launch, instance_id, startup_started, None, window, cx)
    }

    /// [`Self::new`] with an optional app-owned diagnostic at the exact GPUI
    /// focus edge. Kept separate so the normal public constructor remains
    /// source-compatible for other workspace consumers.
    pub fn new_with_focus_observer(
        launch: TerminalLaunch,
        instance_id: Uuid,
        startup_started: Instant,
        focus_observer: Option<TerminalFocusObserver>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let TerminalLaunch {
            spec,
            session,
            rx,
            launch_error,
        } = launch;
        let startup_input = spec.startup_input.clone();
        let startup_argument = spec.startup_argument.clone();
        let codex_folder = spec
            .cwd
            .as_deref()
            .and_then(|cwd| muxel_core::codex_launch_folder(&spec.args, cwd.as_ref()));
        let startup_owner = spec.startup_turn.clone();
        let title_source = spec.title_source.clone();
        let startup_turn = startup_owner
            .as_ref()
            .map(muxel_core::control::StartupTurnOwner::signal);
        let auto_mode_presses = spec.auto_mode_presses;
        let relaunched = spec.relaunched;
        let startup_delay_ms = spec.startup_delay_ms;
        let submit = spec.submit;
        let working_markers = spec.working_markers.clone();
        let blocked_markers = spec.blocked_markers.clone();
        let startup_program = spec.program.clone();
        let title_provider =
            TitleProvider::from_program(spec.status_program.as_deref().unwrap_or(&startup_program));
        let muse_cwd_label = spec
            .cwd
            .as_deref()
            .filter(|_| title_provider == TitleProvider::Muse)
            .and_then(|cwd| muxel_core::muse::cwd_label(std::path::Path::new(cwd)))
            .map(str::to_string);
        let focus_handle = cx.focus_handle();

        // Forward focus in/out to the PTY (DECSET 1004) so agents like Claude
        // know when their pane is the one the user is looking at — and only
        // notify when it isn't.
        //
        // These MUST be the `Context` (entity-scoped) subscriptions, never
        // `window.on_focus_in(…).detach()`. A window-scoped focus listener lives
        // as long as the *window*, and a closure capturing `session.clone()`
        // therefore pins the `TerminalSession` — and its PTY master fd, its
        // writer-thread fd dup, and that parked thread — for the rest of the
        // process. Remote panes respawn on every dropped SSH connection, so that
        // leaked ~2 fds per reconnect until the whole app hit EMFILE ("Too many
        // open files") and could no longer spawn anything. The entity-scoped
        // form holds only a `WeakEntity` and prunes itself once the view is gone.
        let focus_window = FocusWindow::watch(&focus_handle, focus_observer, window, cx);

        // Startup automation (runners + type-in injection): once the agent is
        // ready, optionally send Shift+Tab a few times to reach auto-accept mode,
        // press Enter to confirm it, then type the prompt and press Enter.
        //
        // Runners, TypeIn presets and loops keep the quiet-then-type behavior
        // ([`quiet_startup`]). A controller task (`ctl new --prompt`) instead
        // needs its provider's verified composer, then independent acceptance:
        // silence is not an editable composer.
        if let Some(input) = startup_input.as_ref() {
            profile::startup_event(
                instance_id,
                &startup_program,
                "automation-armed",
                startup_started.elapsed(),
                input.len(),
            );
        }
        if let Some(task) = startup_argument {
            if let Some(owner) = startup_owner.clone() {
                let session = session.clone();
                let task: Arc<str> = task.into();
                let mut rollout = session.codex_sessions().map(|sessions| {
                    muxel_core::CodexLaunchRollout::new(
                        sessions.into(),
                        session.launched_at(),
                        codex_folder,
                    )
                });
                cx.spawn(async move |view: WeakEntity<Self>, cx| {
                    let started = Instant::now();
                    let mut receipt =
                        crate::startup::ArgumentReceipt::new(argument_patience(title_provider));
                    let mut polls = 0_u32;
                    while owner.is_pending() {
                        let title = session.session_id_hint();
                        let thread = title.as_deref().and_then(session_thread_field);
                        let mut saved = None;
                        if polls.is_multiple_of(CODEX_ROLLOUT_POLLS)
                            && let Some(thread) = thread.map(str::to_owned)
                            && let Some(mut reading) = rollout.take()
                        {
                            let task = task.clone();
                            let read = cx.background_executor().spawn(async move {
                                let message = reading.first_message(&thread);
                                let same_words = message.map(|message| {
                                    message.split_whitespace().eq(task.split_whitespace())
                                });
                                (reading, same_words)
                            });
                            let (reading, same_words) = read.await;
                            rollout = Some(reading);
                            saved = same_words;
                        }
                        polls = polls.wrapping_add(1);
                        let step = with_startup_view(&view, &session, cx, |_| {
                            observe_startup_argument(
                                title_provider,
                                &session,
                                &owner,
                                &mut receipt,
                                started.elapsed(),
                                saved,
                            )
                        });
                        if step.is_err() {
                            owner.cancel();
                        }
                        if !owner.is_pending() {
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(STARTUP_POLL_MS))
                            .await;
                    }
                })
                .detach();
            }
        } else if (auto_mode_presses > 0 || startup_input.is_some())
            && let Some(owner) = startup_owner.clone()
        {
            let session = session.clone();
            let automation_program = startup_program.clone();
            let known_provider = title_provider.has_startup_protocol();
            let framed_readiness =
                matches!(title_provider, TitleProvider::Claude | TitleProvider::Codex);
            let armed_at = Instant::now();
            let deadline = controlled_startup_deadline(startup_delay_ms, auto_mode_presses);
            let mut guard = crate::startup::Guard::new(session.input_rev(), Some(deadline))
                .with_control_turn(Some(owner))
                .with_launch(session.id)
                .with_pending_input(session.begin_startup_input());
            // Only a task that is still waiting pays for reading the title
            // through tmux, and only until its startup settles either way.
            let probe = title_source.map(|source| {
                crate::startup::TitleProbe::spawn(
                    source,
                    Duration::from_millis(STARTUP_TITLE_POLL_MS),
                    deadline + crate::startup::ACCEPTANCE_WINDOW + Duration::from_secs(5),
                )
            });
            cx.spawn(async move |view: WeakEntity<Self>, cx| {
                let probe = probe.as_ref();
                let result: Result<(), crate::startup::Stop> = async {
                    if !known_provider {
                        guard.fail(crate::startup::Stop::UnsupportedProvider);
                        return Err(crate::startup::Stop::UnsupportedProvider);
                    }
                    // Wait for the agent's first output (it has started up).
                    let mut waited = 0u64;
                    loop {
                        let has_output = with_startup_view(&view, &session, cx, |_| {
                            guard.check(armed_at.elapsed(), session.input_rev())?;
                            Ok::<_, crate::startup::Stop>(session.has_output())
                        })??;
                        if has_output || waited >= STARTUP_MAX_WAIT_MS {
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(STARTUP_POLL_MS))
                            .await;
                        waited += STARTUP_POLL_MS;
                    }
                    profile::startup_event(
                        instance_id,
                        &automation_program,
                        "automation-first-output",
                        startup_started.elapsed(),
                        0,
                    );
                    if startup_delay_ms > 0 {
                        // Preset-configured fixed delay after first output — for agents
                        // that keep loading well past their first draw (e.g. opencode).
                        cx.background_executor()
                            .timer(Duration::from_millis(startup_delay_ms as u64))
                            .await;
                    } else if !framed_readiness {
                        // Auto: wait until output goes quiet (UI finished drawing).
                        while waited < STARTUP_MAX_WAIT_MS
                            && session.idle_for().as_millis() < STARTUP_SETTLE_MS
                        {
                            with_startup_view(&view, &session, cx, |_| {
                                guard.check(armed_at.elapsed(), session.input_rev())
                            })??;
                            cx.background_executor()
                                .timer(Duration::from_millis(STARTUP_POLL_MS))
                                .await;
                            waited += STARTUP_POLL_MS;
                        }
                    }
                    wait_startup_composer(&view, &session, cx, &mut guard, armed_at, true, probe)
                        .await?;
                    profile::startup_event(
                        instance_id,
                        &automation_program,
                        "automation-settled",
                        startup_started.elapsed(),
                        0,
                    );
                    for _ in 0..auto_mode_presses {
                        write_startup_input(
                            &view,
                            &session,
                            cx,
                            &mut guard,
                            armed_at,
                            crate::ControlInput::Keys {
                                keys: vec![muxel_core::control::Key::BackTab],
                                app_cursor: false,
                            },
                        )
                        .await?;
                        cx.background_executor()
                            .timer(Duration::from_millis(STARTUP_KEY_GAP_MS))
                            .await;
                    }
                    // Confirm the mode switch with a single Enter.
                    if auto_mode_presses > 0 {
                        write_startup_input(
                            &view,
                            &session,
                            cx,
                            &mut guard,
                            armed_at,
                            crate::ControlInput::Keys {
                                keys: vec![muxel_core::control::Key::Enter],
                                app_cursor: false,
                            },
                        )
                        .await?;
                        if startup_input.is_some() {
                            cx.background_executor()
                                .timer(Duration::from_millis(STARTUP_KEY_GAP_MS))
                                .await;
                        }
                    }
                    if let Some(input) = startup_input {
                        cx.background_executor()
                            .timer(Duration::from_millis(STARTUP_PRE_TYPE_MS))
                            .await;
                        guard.reset_ready();
                        wait_startup_composer(
                            &view, &session, cx, &mut guard, armed_at, true, probe,
                        )
                        .await?;
                        write_startup_input(
                            &view,
                            &session,
                            cx,
                            &mut guard,
                            armed_at,
                            crate::ControlInput::Paste(input.clone()),
                        )
                        .await?;
                        profile::startup_event(
                            instance_id,
                            &automation_program,
                            "automation-pasted",
                            startup_started.elapsed(),
                            input.len(),
                        );
                        // On restore, leave the prompt typed but unsubmitted.
                        if submit {
                            cx.background_executor()
                                .timer(Duration::from_millis(STARTUP_SUBMIT_DELAY_MS))
                                .await;
                            guard.reset_ready();
                            wait_startup_composer(
                                &view, &session, cx, &mut guard, armed_at, false, probe,
                            )
                            .await?;
                            let attempt = StartupAttempt {
                                provider: title_provider,
                                input: &input,
                                expected_input: crate::startup::normalized(&input),
                                before_title: startup_title(&session, probe).0,
                                // Taken in the poll that writes the Enter below:
                                // output is parsed on this thread, so no report
                                // lands between.
                                before_report: Some(
                                    session.program_status_snapshot().working_revision,
                                ),
                                allow_working_title: true,
                                before_prompt: muxel_core::readaloud::prompt_from_screen(
                                    &session.recent_text(500),
                                )
                                .map(|prompt| crate::startup::normalized(&prompt)),
                                instance_id,
                            };
                            write_startup_input(
                                &view,
                                &session,
                                cx,
                                &mut guard,
                                armed_at,
                                crate::ControlInput::Submit,
                            )
                            .await?;
                            if title_provider != TitleProvider::Codex {
                                guard.input_finished();
                            }
                            profile::startup_event(
                                instance_id,
                                &automation_program,
                                "automation-enter-admitted",
                                startup_started.elapsed(),
                                1,
                            );
                            confirm_startup_submission(
                                &view, &session, cx, &mut guard, armed_at, &attempt, probe,
                            )
                            .await?;
                            profile::startup_event(
                                instance_id,
                                &automation_program,
                                "automation-submitted",
                                startup_started.elapsed(),
                                0,
                            );
                        }
                    }
                    Ok(())
                }
                .await;
                if let Err(reason) = result {
                    let phase = match reason {
                        crate::startup::Stop::Interrupted => "automation-interrupted",
                        crate::startup::Stop::NotReady => "automation-not-ready",
                        crate::startup::Stop::NotAccepted => "automation-not-accepted",
                        crate::startup::Stop::UnsupportedProvider => {
                            "automation-unsupported-provider"
                        }
                        crate::startup::Stop::WriteFailed => "automation-write-failed",
                    };
                    profile::startup_event(
                        instance_id,
                        &automation_program,
                        phase,
                        startup_started.elapsed(),
                        0,
                    );
                    log::warn!("terminal startup automation stopped: {reason:?}");
                }
            })
            .detach();
        } else if auto_mode_presses > 0 || startup_input.is_some() {
            let session = session.clone();
            // Capture before queuing the future: a close/Undo can happen
            // before its first poll as well as between its timed writes.
            let input_epoch = session.input_epoch();
            let automation_program = startup_program.clone();
            session.startup_keyboard.get_or_init(|| StartupKeyboard {
                provider: title_provider,
                state: parking_lot::Mutex::new(StartupKeyboardState::Waiting),
            });
            let plan = QuietStartup {
                provider: title_provider,
                input: startup_input,
                auto_mode_presses,
                startup_delay_ms,
                submit,
                pending: Some(session.begin_startup_input()),
            };
            cx.spawn(async move |view: WeakEntity<Self>, cx| {
                let executor = cx.background_executor().clone();
                // Its client may exit first, as `ssh` does while the host is down.
                let open = || view.read_with(cx, |view, _| !view.exited).unwrap_or(false);
                if relaunched && !program_is_new(&session, input_epoch, &executor, open).await {
                    return;
                }
                quiet_startup(
                    &*session,
                    input_epoch,
                    |ms| executor.timer(Duration::from_millis(ms)),
                    plan,
                    |phase, bytes| {
                        profile::startup_event(
                            instance_id,
                            &automation_program,
                            phase,
                            startup_started.elapsed(),
                            bytes,
                        )
                    },
                )
                .await;
            })
            .detach();
        }

        let drain_transport = DrainTransport {
            rx,
            session: session.clone(),
        };
        let drain = cx.spawn(async move |view: WeakEntity<Self>, cx| {
            let transport = drain_transport;
            let mut first_output = true;
            loop {
                let chunk = match transport.rx.recv().await {
                    Ok(c) => c,
                    Err(_) => break,
                };

                let mut output = PtyOutput::default();
                let mut exit: Option<ExitInfo> = None;
                match chunk {
                    ProfiledPtyChunk::Output {
                        bytes,
                        timing,
                        read_at,
                    } => {
                        if let Some(timing) = timing {
                            profile::output_drained(
                                instance_id,
                                timing,
                                transport.rx.take_profile_peak(),
                            );
                        }
                        output.push(&bytes, read_at);
                    }
                    ProfiledPtyChunk::Exit {
                        code,
                        signal,
                        read_error,
                    } => {
                        exit = Some(ExitInfo {
                            code,
                            signal,
                            read_error,
                        });
                    }
                }
                coalesce_pending(&transport.rx, instance_id, &mut output, &mut exit);

                // Coalesce before taking the UI lock: bg agents always; focused
                // stream bursts too (interaction priority is decided after parsing).
                // A pane that was just resized is read like a focused one: Windows'
                // console tells the program of the size once muxel has answered it,
                // and not at all if the size is gone by then.
                // So is one that someone else is looking at.
                let focused_hint = transport.session.is_focused()
                    || transport.session.just_resized()
                    || transport.session.is_watched();
                if exit.is_none() && output.len() < MAX_BYTES_PER_TURN {
                    let wait = if !focused_hint {
                        Some(BACKGROUND_PAINT_INTERVAL)
                    } else if output.len() >= 4096 {
                        Some(FOCUSED_STREAM_INTERVAL)
                    } else {
                        None
                    };
                    if let Some(d) = wait {
                        transport.session.hold_output();
                        // What you type next would wait along with it.
                        let read_now = transport.session.read_now().recv();
                        let _ = read_now.with_timeout(d, cx.background_executor()).await;
                        coalesce_pending(&transport.rx, instance_id, &mut output, &mut exit);
                    }
                }

                let batch_len = output.len();
                if first_output && batch_len > 0 {
                    profile::startup_event(
                        instance_id,
                        &startup_program,
                        "first-output",
                        startup_started.elapsed(),
                        batch_len,
                    );
                    first_output = false;
                }
                if batch_len > 0 {
                    profile::output_update_requested(instance_id);
                }
                let stop = view
                    .update(cx, |view, cx| {
                        let focused = view.session.is_focused();
                        // Sampled around `process_drained` so only the *transition*
                        // to hidden defers: a program that keeps its cursor hidden
                        // throughout is never slowed down.
                        let cursor_was_visible = view.session.cursor_visible();
                        if !output.is_empty() {
                            profile::output_update_started(instance_id);
                            let t0 = Instant::now();
                            view.session.process_drained(&output);
                            if !view.has_visible_content && !view.session.is_blank() {
                                view.has_visible_content = true;
                                profile::startup_event(
                                    instance_id,
                                    &startup_program,
                                    "first-screen",
                                    startup_started.elapsed(),
                                    batch_len,
                                );
                            }
                            profile::process_output(instance_id, batch_len, t0.elapsed(), focused);
                            if focused && profile::is_enabled() {
                                let (col, row) = view.session.cursor_position();
                                profile::cursor_probe_update(instance_id, col, row);
                            }
                            for (ty, text) in view.session.take_clipboard_stores() {
                                write_clipboard(ty, text, cx);
                            }
                        }
                        let stop = exit.is_some();
                        if let Some(info) = exit.take() {
                            view.exited = true;
                            view.exit_code = info.code;
                            view.exit_signal = info.signal;
                            view.exit_read_error = info.read_error;
                        }
                        let runtime_changed = view.update_runtime(cx);
                        // A screen no window shows needs no repaint, unless the
                        // app's rows, pills or badges read something that changed.
                        // A window that shows it again draws the current screen:
                        // GPUI keeps no cached paint for a view its last frame
                        // didn't draw.
                        if !stop && view.skip_hidden_repaint() {
                            return stop;
                        }
                        // Priority scheduler (see docs/terminal-paint-architecture.md):
                        // Recent input ≫ stream; every throttled batch gets one
                        // trailing-edge notify if no later output arrives.
                        let interactive = view.session.is_interactive();
                        let min_interval = paint_min_interval(focused, interactive, stop);
                        // An exit must be drawn at once; otherwise let a batch that
                        // just hid the cursor wait for the show that follows it.
                        let defer = if !stop && cursor_was_visible && !view.session.cursor_visible()
                        {
                            CURSOR_HIDE_HOLD
                        } else {
                            Duration::ZERO
                        };
                        // An earlier batch's hold still matters while the cursor
                        // it hid stays hidden; once shown, there's no frame to skip.
                        let held_for = if view.session.cursor_visible() {
                            Duration::ZERO
                        } else {
                            status_paint_defer(view.paint_hold_until.get(), Instant::now())
                        };
                        let (min_interval, defer) =
                            paint_request(runtime_changed, min_interval, defer, held_for);
                        view.schedule_paint(min_interval, defer, cx);
                        stop
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        });

        let runtime_events = session.runtime_events();
        let runtime_event_task = cx.spawn(async move |view: WeakEntity<Self>, cx| {
            while runtime_events.recv().await.is_ok() {
                if view
                    .update(cx, |view, cx| view.refresh_runtime(cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let coverage = status_coverage(title_provider, &working_markers, &blocked_markers);
        let mut view = Self {
            instance_id,
            session,
            forward_macos_agent_edit_keys: spec.forward_macos_agent_edit_keys,
            startup_turn,
            focus_handle,
            focus_window,
            pressed_key: None,
            ime_window: None,
            palette: TerminalPalette::default(),
            font_family: SharedString::default(),
            font_size: 14.0,
            mouse_mode: TerminalMouseMode::default(),
            cursor_shape: TerminalCursorShape::default(),
            exited: false,
            exit_code: None,
            exit_signal: None,
            exit_read_error: None,
            launch_error,
            has_visible_content: false,
            undrawn_focus: Some(false),
            working_markers,
            blocked_markers,
            title_provider,
            runtime: RuntimeStatusState {
                muse_cwd_label,
                ..RuntimeStatusState::new(coverage)
            },
            last_paint_notify: std::cell::Cell::new(std::time::Instant::now()),
            profile_notify_generation: std::cell::Cell::new(0),
            profile_last_notify_cause: std::cell::Cell::new(None),
            profile_focus: focus_observer.is_some(),
            pending_paint_deadline: std::cell::Cell::new(None),
            paint_timer_generation: std::cell::Cell::new(0),
            paint_hold_until: std::cell::Cell::new(None),
            displayed_in: Default::default(),
            hidden_facts: None,
            _drain: drain,
            _runtime_events: runtime_event_task,
        };
        view.refresh_runtime(cx);
        view
    }

    pub fn session(&self) -> &Arc<TerminalSession> {
        &self.session
    }

    /// Whether the terminal's pane has the keyboard, also before the terminal is drawn.
    fn has_keyboard(&self) -> bool {
        self.undrawn_focus.unwrap_or(self.session.is_focused())
    }

    /// The terminal got its window's keyboard, or lost it. More than one thing says so,
    /// and the program is told once.
    fn keyboard_moved(&mut self, here: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !here {
            self.pressed_key = None;
        }
        if here == self.has_keyboard() {
            return;
        }
        profile::focus_changed(self.instance_id, here);
        if let Some(observer) = self.focus_window.observer {
            observer(self.instance_id, here, window, cx);
        }
        self.report_focus(here);
    }

    /// Watch the keyboard of `window`, which shows the terminal now, or its pane if
    /// that is still starting. It may have had it here since before this first draw,
    /// and the window it left is no longer watched, so the program hears what changed
    /// once the draw is done.
    pub fn follow_focus_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_window.id == window.window_handle().window_id() {
            return;
        }
        let observer = self.focus_window.observer;
        self.pressed_key = None;
        self.focus_window = FocusWindow::watch(&self.focus_handle, observer, window, cx);
        cx.defer_in(window, |view, window, cx| {
            let here = window.is_window_active() && view.focus_handle.contains_focused(window, cx);
            view.keyboard_moved(here, window, cx);
        });
    }

    /// Tell the program, if it asked, whether its pane has the keyboard. A pane
    /// that gets it before its terminal is drawn says so with the first draw:
    /// what the program prints by then is what asks. Losing it again doesn't wait
    /// for that: the window can be minimized or closed by then.
    fn report_focus(&mut self, focused: bool) {
        if let Some(waiting) = &mut self.undrawn_focus {
            *waiting = focused;
            if focused {
                return;
            }
        }
        self.session.report_focus(focused);
    }

    /// Snapshot evidence before the caller pastes. This never marks a turn as
    /// submitted and does not authorize any subsequent write.
    pub fn begin_prompt_submission(&self, text: &str) -> Option<PromptSubmission> {
        if self.exited
            || !matches!(
                self.title_provider,
                TitleProvider::Codex
                    | TitleProvider::Claude
                    | TitleProvider::Grok
                    | TitleProvider::Antigravity
            )
            || text.trim().is_empty()
        {
            return None;
        }
        let binding_revision = self.session.binding_revision();
        let resize_revision = self.session.resize_revision();
        let (before_title, title) = self.session.title_as_proof();
        let report = self.session.program_status_snapshot();
        let screen = self.session.startup_screen();
        // A turn held for its background work is over, so a new turn's title can
        // confirm this prompt.
        let status = if self.runtime.reason == TerminalStatusReason::BackgroundWork {
            AgentStatus::Done
        } else {
            self.status()
        };
        let allow_working_title =
            ctl_title_can_confirm(self.title_provider, &screen, title.as_deref(), status);
        let before_prompt = ctl_transcript_prompt(self.title_provider, &screen, || {
            self.session.recent_text(500)
        })
        .map(|prompt| crate::startup::normalized(&prompt));
        let origin = if cfg!(windows)
            && self.title_provider == TitleProvider::Codex
            && codex_ctl_ready(
                &screen,
                title.as_deref(),
                [&self.working_markers, &self.blocked_markers],
                true,
            ) {
            screen
                .codex_ctl_origin()
                .filter(|_| {
                    before_title == self.session.title_as_proof().0
                        && resize_revision == self.session.resize_revision()
                        && binding_revision == self.session.binding_revision()
                })
                .map(|frame| PromptOriginProof {
                    frame,
                    title_generation: before_title,
                    resize_revision,
                    first_binding_title: std::cell::Cell::new(None),
                })
        } else {
            None
        };
        let observable = origin.is_some()
            || ctl_acceptance_observable(
                self.title_provider,
                title.as_deref(),
                report.reported,
                allow_working_title,
                text,
                before_prompt.as_deref(),
            );
        // Preserve this generation even if it changes while reading history.
        // Returning None would incorrectly downgrade a switch to an unsupported
        // provider and skip the caller's pre-Enter interruption check.
        Some(PromptSubmission {
            session: Arc::downgrade(&self.session),
            binding_revision,
            provider: self.title_provider,
            instance_id: self.instance_id,
            input: text.to_owned(),
            expected_input: crate::startup::normalized(text),
            before_title,
            before_report: None,
            allow_working_title,
            before_prompt,
            origin,
            observable,
        })
    }

    /// Observe real provider receipts. Retryable is only a Windows Codex draft
    /// proof; the app must still recheck lifetime, permissions and input revision.
    pub fn observe_prompt_submission(&self, snapshot: &PromptSubmission) -> PromptSubmissionState {
        let current = || {
            !self.exited
                && snapshot.instance_id == self.instance_id
                && snapshot.provider == self.title_provider
                && snapshot.session.ptr_eq(&Arc::downgrade(&self.session))
                && self
                    .session
                    .prompt_binding_is_current(snapshot.binding_revision)
        };
        if !current() {
            return PromptSubmissionState::Interrupted;
        }
        let resize_revision = self.session.resize_revision();
        let (generation, title) = self.session.title_as_proof();
        let working_report = self.session.program_status_snapshot().working_revision;
        if snapshot.binding_revision == 0
            && self.session.binding_revision() == 1
            && let Some(proof) = &snapshot.origin
            && proof.first_binding_title.get().is_none()
        {
            proof.first_binding_title.set(Some(generation));
        }
        let screen = self.session.startup_screen();
        let prompt = ctl_transcript_prompt(self.title_provider, &screen, || {
            self.session.recent_text(500)
        });
        let attempt = StartupAttempt {
            provider: snapshot.provider,
            input: &snapshot.input,
            expected_input: snapshot.expected_input.clone(),
            before_title: snapshot.before_title,
            before_report: snapshot.before_report,
            allow_working_title: snapshot.allow_working_title,
            before_prompt: snapshot.before_prompt.clone(),
            instance_id: snapshot.instance_id,
        };
        let observed = if startup_report_accepted(&attempt, &screen, working_report) {
            PromptSubmissionState::Accepted
        } else {
            prompt_submission_state(
                &attempt,
                &screen,
                title.as_deref(),
                generation,
                prompt.as_deref(),
                [&self.working_markers, &self.blocked_markers],
                snapshot
                    .origin
                    .as_ref()
                    .filter(|proof| proof.resize_revision == resize_revision),
            )
        };
        if current()
            && observed == PromptSubmissionState::Retryable
            && (resize_revision != self.session.resize_revision()
                || generation != self.session.title_as_proof().0)
        {
            PromptSubmissionState::Unconfirmed
        } else if current() {
            observed
        } else {
            PromptSubmissionState::Interrupted
        }
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    /// Whether the agent has ended beside a tmux split while it was working or asking. The
    /// split keeps this terminal open, so [`Self::exited`] doesn't tell.
    pub fn ended_mid_turn(&self) -> bool {
        self.runtime.ended_mid_turn
    }

    /// The question on the part of the screen that is the agent's.
    pub fn pending_question(&self) -> Option<muxel_core::control::Question> {
        let own = self.session.shows_only_the_agent();
        muxel_core::control::question_on(&self.visible_text(), own)
    }

    /// What can be chosen in that question, for somebody without the keys to do it here.
    pub fn choices(&self) -> Option<muxel_core::control::Choices> {
        let own = self.session.shows_only_the_agent();
        let (cols, _) = self.session.size();
        muxel_core::control::choices_on(&self.visible_text(), own, cols.into())
    }

    /// Whether this reads Blocked and muxel can't tell which question it is: something else
    /// covers the agent in tmux, or only the title says that it asks, or a card that can be a
    /// split's, as tmux didn't tell where the agent's pane is.
    pub fn asks_out_of_sight(&self) -> bool {
        self.runtime.asks_out_of_sight
    }

    /// Whether tmux told that the reply on the screen isn't the agent's.
    pub fn reply_out_of_sight(&self) -> bool {
        matches!(
            self.session.agent_place(),
            PanePlace::Away | PanePlace::Gone
        )
    }

    /// Whether this reads Working only because Codex's title says Starting, in tmux.
    pub fn only_starting(&self) -> bool {
        self.runtime.only_starting
    }

    /// A complete live draft, never a clipped prefix or collapsed paste marker.
    pub fn prompt_in_composer(&self, text: &str) -> bool {
        let screen = self.session.startup_screen();
        let title = self.session.title_as_proof().1;
        startup_pending_draft_matches(self.title_provider, &screen, text)
            && startup_ready(
                self.title_provider,
                &screen,
                title.as_deref(),
                &self.blocked_markers,
                false,
            )
    }

    /// The agent here, if it's one whose input box can be read.
    fn send_agent(&self) -> Option<crate::send_check::Agent> {
        match self.title_provider {
            TitleProvider::Claude => Some(crate::send_check::Agent::Claude),
            TitleProvider::Codex => Some(crate::send_check::Agent::Codex),
            _ => None,
        }
    }

    /// Whether sends wait for a match against Claude's or Codex's input box.
    pub fn checks_sends(&self) -> bool {
        self.send_agent().is_some()
    }

    /// Check the live footer even between status scans. A task can wake
    /// Antigravity without a new report, including between paste and Enter.
    pub fn antigravity_busy(&self) -> bool {
        self.title_provider == TitleProvider::Antigravity
            && self.session.startup_screen().antigravity_busy()
    }

    /// Why an unforced `muxel ctl send` would type nothing here. Not to be asked
    /// while a send is under way: it can forget a prompt that is still to be drawn.
    pub fn send_refusal(&self) -> Option<crate::SendRefusal> {
        if self.antigravity_busy() {
            return Some(crate::SendRefusal::Working);
        }
        let agent = self.send_agent()?;
        let refusal = self.session.send_screen().refusal(
            agent,
            self.session.delivers_through_tmux(),
            self.session.since_enter(),
        );
        // Then the box was seen empty, also of a prompt left there. Text that is in
        // it later is somebody else's.
        if refusal.is_none() {
            self.session.leftover_gone();
        }
        refusal
    }

    /// Whether [`Self::send_refusal`] is only for a key or paste of a moment ago, which the
    /// input box may not show yet. That passes by itself.
    pub fn input_settling(&self) -> bool {
        self.send_agent().is_some_and(|agent| {
            let since = self.session.since_enter();
            let through_tmux = self.session.delivers_through_tmux();
            self.session
                .send_screen()
                .refusal(agent, through_tmux, since)
                == Some(crate::SendRefusal::RecentInput)
        })
    }

    /// What the input box of the agent here holds. `None` is never an empty box: muxel
    /// can't read one, since a question is in its place, say, or the agent is starting,
    /// or it's an agent muxel has no reader for. In a shell or over ssh it looks for
    /// either agent, which somebody can have started there.
    pub fn input_box(&self) -> Option<crate::InputBox> {
        self.input_box_on(&self.session.send_screen())
    }

    fn input_box_on(&self, screen: &crate::send_check::SendScreen) -> Option<crate::InputBox> {
        use crate::send_check::Agent::{Claude, Codex};
        let since = self.session.since_enter();
        if self.title_provider == TitleProvider::Other {
            let mut read = [Claude, Codex]
                .into_iter()
                .filter_map(|agent| screen.framed_input_box(agent, since));
            // One that reads as both is neither for sure.
            return read.next().filter(|_| read.next().is_none());
        }
        screen.input_box(self.send_agent()?, since)
    }

    /// The input box and the text outside it, unless Claude will continue on its own.
    pub fn auto_continue_screen(&self) -> Option<(Option<crate::InputBox>, String)> {
        use crate::send_check::Agent::{Claude, Codex};
        let screen = self.session.send_screen();
        if matches!(
            self.title_provider,
            TitleProvider::Claude | TitleProvider::Other
        ) && screen.screen.claude_continues_automatically()
        {
            return None;
        }
        let input_box = self.input_box_on(&screen);
        let rest = match input_box {
            Some(crate::InputBox::Empty | crate::InputBox::Text(_)) => [Claude, Codex]
                .into_iter()
                .find_map(|agent| screen.beside_input_box(agent)),
            _ => None,
        };
        Some((input_box, rest.unwrap_or(screen.screen.text)))
    }

    /// Whether Claude or Codex here isn't at its prompt, as far as its screen shows.
    /// Never for another program.
    pub fn prompt_hidden(&self) -> bool {
        self.send_agent().is_some_and(|agent| {
            let through_tmux = self.session.delivers_through_tmux();
            let screen = self.session.send_screen();
            screen.refusal(agent, through_tmux, Default::default())
                == Some(crate::SendRefusal::PromptHidden)
        })
    }

    /// Whether the Claude or Codex that `prompt` was just pasted into can have the Enter
    /// for it. A question may have come up over its input box. Never for another program,
    /// a shell too, whichever agent somebody started there.
    pub fn takes_enter(&self, prompt: &str) -> bool {
        self.checks_sends() && self.enter_refusal(prompt).is_none()
    }

    /// Check the live prompt and footer together, just before pressing Enter.
    pub fn enter_refusal(&self, prompt: &str) -> Option<crate::SendRefusal> {
        let agent = self.send_agent()?;
        self.session.send_screen().enter_refusal(
            agent,
            self.session.delivers_through_tmux(),
            prompt,
        )
    }

    /// The agent that muxel started here, if it's one whose input box it can read.
    pub fn box_agent(&self) -> Option<&'static str> {
        self.send_agent().map(|agent| match agent {
            crate::send_check::Agent::Claude => "Claude",
            crate::send_check::Agent::Codex => "Codex",
        })
    }

    /// Auto can also see Claude started in a shell.
    pub fn claude_interrupt_hint(&self) -> bool {
        matches!(
            self.title_provider,
            TitleProvider::Claude | TitleProvider::Other
        ) && self.session.send_screen().screen.claude_interrupt_hint()
    }

    /// Whether `text` is all that's in Codex's prompt, also where [`Self::input_box`] can't
    /// read the box: with the menu of commands below it, or in a Codex before 0.179.
    pub fn codex_holds(&self, text: &str) -> bool {
        matches!(
            self.title_provider,
            TitleProvider::Codex | TitleProvider::Other
        ) && crate::send_check::codex_holds(&self.session.startup_screen(), text)
    }

    /// Whether the child has drawn anything a person can see. Agent TUIs often
    /// emit control sequences immediately, then spend seconds starting before
    /// their first text; those bytes must not dismiss loading UI.
    pub fn has_visible_content(&self) -> bool {
        self.has_visible_content
    }

    /// Whether the program is asking to trust its folder. That is a person's
    /// call: a yes is saved in the provider's own settings.
    pub fn folder_trust_card(&self) -> bool {
        folder_trust_card(self.title_provider, &self.session.startup_screen())
    }

    /// Record that the window behind `epoch` displays this terminal in the
    /// render now running. Every render that displays it must call this.
    pub fn mark_displayed(&self, epoch: &DisplayEpoch) {
        self.displayed_in.borrow_mut().record(epoch);
    }

    /// Whether some window still displays this terminal (see [`DisplayEpoch`]).
    pub fn is_displayed(&self) -> bool {
        self.displayed_in.borrow().displayed()
    }

    /// Whether an output batch can skip its repaint: no window displays the
    /// terminal, and nothing the app renders from it changed since its last.
    fn skip_hidden_repaint(&mut self) -> bool {
        if self.is_displayed() {
            self.hidden_facts = None;
            return false;
        }
        let facts = self.render_facts();
        if self.hidden_facts.as_ref() == Some(&facts) {
            return true;
        }
        self.hidden_facts = Some(facts);
        false
    }

    fn render_facts(&self) -> RenderFacts {
        let title = self.session.title();
        let title_name = match self.title_provider {
            TitleProvider::Other => title,
            provider => title.and_then(|title| parse_agent_title(provider, Some(&title))?.name),
        };
        RenderFacts {
            status_seq: self.runtime.snapshot_seq,
            submitted_turn: self.session.has_submitted_turn(),
            title_name,
            program_name: self.program_auto_title(),
            has_visible_content: self.has_visible_content,
            exited: self.exited,
        }
    }

    /// The child's exit code if it has exited and the OS reported one. `None`
    /// while running or when the code is unknown (e.g. a bare PTY close).
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    /// The signal that killed the child (`"Hangup"`, `"Killed"`, …), when one
    /// did. A pane whose child was signalled reports `exit_code() == Some(1)`,
    /// so this is the only way to tell it apart from a genuine `exit(1)`.
    pub fn exit_signal(&self) -> Option<&str> {
        self.exit_signal.as_deref()
    }

    /// The PTY read error that ended the session, when it wasn't a clean EOF.
    /// The child may not have exited at all — surfaced for diagnostics.
    pub fn exit_read_error(&self) -> Option<&str> {
        self.exit_read_error.as_deref()
    }

    /// The error from a failed launch (program not on PATH, etc.), for the dev
    /// console. `None` when the program launched (a fallback shell still ran).
    pub fn launch_error(&self) -> Option<&str> {
        self.launch_error.as_deref()
    }

    /// Snapshot fixed-size redraw correlation state for an app-level focus-path
    /// loss. Callers keep this behind the opt-in profiler gate.
    pub fn focus_profile(&self) -> TerminalFocusProfile {
        let last_notify_cause = self.profile_last_notify_cause.get();
        TerminalFocusProfile {
            content_generation: self.session.content_generation(),
            notify_generation: self.profile_notify_generation.get(),
            last_notify_age: last_notify_cause.map(|_| self.last_paint_notify.get().elapsed()),
            last_notify_cause,
            notify_pending: self.pending_paint_deadline.get().is_some(),
        }
    }

    /// Reconcile runtime state at an actual observation edge, and repaint when
    /// the public snapshot changed: at once, ahead of the throttle, unless a
    /// cursor-hide hold is pending, whose paint then draws the change.
    fn refresh_runtime(&mut self, cx: &mut Context<Self>) {
        if self.update_runtime(cx) {
            let defer = status_paint_defer(self.paint_hold_until.get(), Instant::now());
            self.schedule_paint(Duration::ZERO, defer, cx);
        }
    }

    /// Reconcile runtime state at an actual observation edge. This is the only
    /// place that scans the visible grid or advances the lifecycle reducer. The
    /// facts are current for readers on return; the caller decides when to paint.
    /// Returns whether the public snapshot changed.
    fn update_runtime(&mut self, cx: &mut Context<Self>) -> bool {
        let previous_binding = self.runtime.binding_rev;
        let (changed, deadline) = self.runtime.reconcile(
            &self.session,
            self.title_provider,
            &self.working_markers,
            &self.blocked_markers,
            self.exited,
            Instant::now(),
        );
        self.schedule_runtime_deadline(deadline, previous_binding != self.runtime.binding_rev, cx);
        changed
    }

    fn schedule_runtime_deadline(
        &mut self,
        deadline: Option<Instant>,
        identity_changed: bool,
        cx: &mut Context<Self>,
    ) {
        if !identity_changed {
            match (self.runtime.deadline, deadline) {
                (current, next) if current == next => return,
                (Some(current), Some(next)) if current <= next => return,
                _ => {}
            }
        }
        self.runtime.timer_generation = self.runtime.timer_generation.wrapping_add(1);
        let generation = self.runtime.timer_generation;
        self.runtime.deadline = deadline;
        let Some(deadline) = deadline else {
            return;
        };
        let delay = runtime_timer_delay(deadline, Instant::now());
        cx.spawn(async move |view: WeakEntity<Self>, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, |view, cx| {
                if !runtime_timer_is_current(view.runtime.timer_generation, generation) {
                    return;
                }
                view.runtime.deadline = None;
                view.refresh_runtime(cx);
            });
        })
        .detach();
    }

    pub fn runtime_snapshot(&self) -> TerminalRuntimeSnapshot {
        self.runtime.snapshot(&self.session)
    }

    /// A saved tmux /resume can change conversations on the same binding.
    /// The child's wake grace can still be running after its flag is gone.
    pub fn clear_codex_subagents(&mut self, cx: &mut Context<Self>) {
        if self.title_provider == TitleProvider::Codex
            && (self.runtime.codex_child_binding.is_some() || self.runtime.background_hold.holding)
        {
            self.runtime.codex_child_binding = None;
            self.runtime.background_hold = BackgroundHold::default();
            self.refresh_runtime(cx);
        }
    }

    /// A delayed observation cannot apply to a new process or conversation.
    pub fn set_codex_subagents(
        &mut self,
        launch: Uuid,
        binding: u64,
        running: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.exited
            && self.title_provider == TitleProvider::Codex
            && self.session.id == launch
            && self.session.binding_revision() == binding
            && (self.runtime.codex_child_binding == Some(binding)) != running
        {
            self.runtime.codex_child_binding = running.then_some(binding);
            self.refresh_runtime(cx);
        }
    }

    /// Current-binding background metadata, without capturing the input state.
    pub fn background_work(&self) -> Option<BackgroundWork> {
        self.runtime
            .background
            .filter(|_| self.runtime.binding_rev == self.session.binding_revision())
    }

    /// Whether the terminal is Working in a spell that began after this
    /// launch's first submitted turn. Working already present when that turn
    /// went in, such as an agent still starting up, is not that turn.
    pub fn working_after_submission(&self) -> bool {
        self.runtime.status == AgentStatus::Working && self.runtime.working_after_submission
    }

    /// Fresh completion edges observed in this PTY launch. Cached reads do
    /// not advance it; provider binding changes preserve the launch history.
    pub fn launch_completion_revision(&self) -> u64 {
        self.runtime.launch_completion_revision
    }

    /// Pure immutable projection used by render/sidebar callers.
    pub fn status(&self) -> AgentStatus {
        self.runtime.status
    }

    /// Whether [`Self::status`] can be attributed to the current provider
    /// conversation. It can't while a binding switched out of band settles and
    /// the status rests on evidence that may be the old conversation's; the
    /// app then neither notifies for it nor records it as the last status seen.
    pub fn status_attributable(&self) -> bool {
        self.runtime_snapshot()
            .is_attributable_to(self.session.binding_revision())
    }

    /// Whether this terminal has observed provider-owned Ready/Idle or a
    /// submitted turn. Fallback PTY quiet is not startup-readiness evidence.
    pub fn completion_ready(&self) -> bool {
        self.runtime_snapshot().completion_ready
    }

    /// Report the latest hook from this Muse pane's root session.
    pub fn set_muse_hook_state(
        &mut self,
        metadata: &muxel_core::muse::MuseMetadata,
        cx: &mut Context<Self>,
    ) {
        let label = muxel_core::muse::cwd_label(&metadata.cwd).map(str::to_string);
        let state = Some(metadata.state);
        if self.runtime.muse_cwd_label != label || self.runtime.muse_hook_state != state {
            self.runtime.muse_cwd_label = label;
            self.runtime.muse_hook_state = state;
            self.refresh_runtime(cx);
        }
    }

    /// Whether `needle` appears in the current visible grid — used by the app to
    /// spot an agent's "session not found" error for resume recovery.
    pub fn screen_has(&self, needle: &str) -> bool {
        self.session.visible_text().contains(needle)
    }

    /// The current visible grid as text (rows joined by newlines). Used by the
    /// app's auto-continue to scan an agent's todo list.
    pub fn visible_text(&self) -> String {
        self.session.visible_text()
    }

    /// The last `max_lines` lines of scrollback + screen as text, soft wraps
    /// rejoined. Used by read-aloud to find an agent's last reply.
    pub fn recent_text(&self, max_lines: usize) -> String {
        self.session.recent_text(max_lines)
    }

    /// The same as the user sees it: in tmux also what is beside the agent or in front of it.
    pub fn client_text(&self, max_lines: usize) -> String {
        self.session.client_text(max_lines)
    }

    pub fn title(&self) -> Option<String> {
        self.session.title()
    }

    /// A name authorized by the current program-status root, independent of status.
    pub fn program_auto_title(&self) -> Option<String> {
        program_auto_title(&self.session, self.title_provider, self.exited)
    }

    /// See [`TerminalSession::provider_switched`].
    pub fn provider_switched(&self, from: std::time::SystemTime, to: std::time::SystemTime) {
        self.session.provider_switched(from, to);
    }

    pub fn session_id_hint(&self) -> Option<String> {
        self.session.session_id_hint()
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.session.child_pid()
    }

    /// The palette used for terminal painting and OSC color replies.
    pub fn palette(&self) -> &TerminalPalette {
        &self.palette
    }

    /// Replace the palette used to render this terminal and answer OSC queries.
    pub fn set_palette(&mut self, palette: TerminalPalette) {
        self.session.set_palette(palette.clone());
        self.palette = palette;
    }

    /// Replace the font family + size (already scaled by zoom) used to render.
    /// An empty family means "use the built-in per-OS monospace default".
    pub fn set_config(&mut self, font_family: SharedString, font_size: f32) {
        self.font_family = font_family;
        self.font_size = font_size;
    }

    /// The active mouse copy/paste mode.
    pub fn mouse_mode(&self) -> TerminalMouseMode {
        self.mouse_mode
    }

    /// The pane (instance) this terminal belongs to.
    pub fn instance_id(&self) -> Uuid {
        self.instance_id
    }

    /// Link under the last pointer position, if the terminal grid can resolve one.
    /// Used by the right-click context menu, so issue numbers are excluded and
    /// right-clicking `#N` keeps its ordinary terminal behavior.
    pub fn link_at_pointer(&self, cx: &App) -> Option<TerminalLink> {
        let hit = self.session.pointer_hit()?;
        crate::element::link_at(
            &self.session,
            point(px(hit.local_x), px(hit.local_y)),
            px(hit.cell_width),
            px(hit.line_height),
            hit.cols,
            hit.rows,
            crate::element::LinkScope::Standard,
            cx.background_executor(),
        )
        .map(|link| TerminalLink {
            url: link.url,
            text: link.text,
        })
    }

    /// Returns `true` once when the most recent right-click already copied an
    /// active text selection so the wrapping context menu stays closed.
    pub fn take_right_click_copied(&self) -> bool {
        self.session.take_right_click_copied()
    }

    /// Take the underline off a link the pointer is on, until it moves.
    pub fn unmark_link(&self, cx: &mut Context<Self>) {
        if self.session.set_hovered_link(None) {
            cx.notify();
        }
    }

    /// Set the mouse copy/paste mode (pushed from settings).
    pub fn set_mouse_mode(&mut self, mode: TerminalMouseMode) {
        self.mouse_mode = mode;
    }

    /// Set the default cursor shape (pushed from settings). Programs that emit
    /// DECSCUSR (`CSI Ps SP q`) still override this per pane.
    pub fn set_cursor_shape(&mut self, shape: TerminalCursorShape) {
        self.cursor_shape = shape;
        self.session.set_default_cursor_shape(shape.to_alacritty());
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let t0 = Instant::now();
        let held = event.is_held;
        let m = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        // A dialog can give focus back before the key that closed it comes up.
        // Its repeats would submit a draft or interrupt an agent.
        let dialog_key = matches!(key, "enter" | "return" | "kp_enter" | "escape");
        if !held {
            self.pressed_key = dialog_key.then(|| key.to_owned());
        } else if dialog_key && self.pressed_key.as_deref() != Some(key) {
            cx.stop_propagation();
            return;
        }

        // Copy / paste. On macOS the platform shortcut is ⌘C / ⌘V; elsewhere
        // ctrl-shift-c / ctrl-shift-v (plain ctrl-c must stay SIGINT).
        //
        // Plain Ctrl+V is host-side smart paste (Windows Terminal / VS Code
        // style): text and file paths are injected into the PTY; an image
        // forwards raw 0x16 so agents that read the OS clipboard (Grok) can
        // attach it. Leaving Ctrl+V as bare 0x16 broke text paste in Claude —
        // it does not host-paste on 0x16. Claude's image chord is Alt+V
        // (ESC v via the keymap); we never intercept that.
        // Classic Insert: Ctrl+Insert = copy, Shift+Insert = paste.
        //
        // Always `stop_propagation` when we consume a key. On Windows, Alt+letter
        // is `WM_SYSKEYDOWN`; if gpui returns unhandled, DefWindowProc rings the
        // system ding (Windows Terminal never does — it eats the message).
        if key == "insert" || key == "ins" {
            if m.control && !m.alt && !m.shift {
                if let Some(text) = self.session.selection_to_string()
                    && !text.is_empty()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                cx.stop_propagation();
                return;
            }
            if m.shift && !m.control && !m.alt {
                paste_clipboard_into_session(&self.session, cx);
                self.session.clear_selection();
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        // Plain Ctrl+V — smart paste (see above). Must run before key_to_bytes
        // would turn it into C0 0x16 unconditionally.
        if key == "v" && m.control && !m.shift && !m.alt && !m.platform {
            paste_clipboard_into_session(&self.session, cx);
            self.session.clear_selection();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let mods = KeyModifiers {
            control: m.control,
            shift: m.shift,
            alt: m.alt,
            platform: m.platform,
        };
        let macos_command = cfg!(target_os = "macos") && mods.is_platform_only();
        let forward_edit_key = if macos_command && self.forward_macos_agent_edit_keys {
            crate::keymap::agent_edit_key(key)
        } else {
            None
        };
        let copy_paste = (m.control && m.shift && !m.alt) || macos_command;
        if copy_paste {
            match key {
                "c" => {
                    if let Some(text) = self.session.selection_to_string()
                        && !text.is_empty()
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        cx.stop_propagation();
                        return;
                    }
                    if forward_edit_key.is_none() {
                        cx.stop_propagation();
                        return;
                    }
                }
                "v" => {
                    paste_clipboard_into_session(&self.session, cx);
                    self.session.clear_selection();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        let bytes = forward_edit_key.map(<[u8]>::to_vec).or_else(|| {
            key_to_bytes(
                key,
                event.keystroke.key_char.as_deref(),
                &mods,
                self.session.is_app_cursor_mode(),
            )
        });
        if let Some(bytes) = bytes {
            // Typing dismisses any selection highlight. The terminal doesn't
            // echo locally — the typed character is drawn when the PTY echoes it
            // back (which schedules its own repaint), so only repaint here when a
            // selection was actually cleared. This halves repaints when a key is
            // held down (e.g. Enter), keeping output smooth.
            let cleared = self.session.clear_selection();
            let cleared_preedit = self.session.clear_ime_preedit();
            if is_submission_input(&bytes) {
                self.session.mark_turn_submitted();
            }
            profile::key_started(self.instance_id, t0);
            self.session.write_user_input(&bytes);
            if cleared || cleared_preedit {
                cx.notify();
            }
            // Key path: gpui may sync-draw without presenting — arm the pump.
            crate::present_flag::mark_present_needed();
            cx.stop_propagation();
            profile::key_finished(held, t0.elapsed());
        }
    }
}

/// A paste that names this machine's files rather than carrying text: what a
/// [`LocalPasteHandler`] receives.
#[derive(Clone, Debug)]
pub enum LocalPaste {
    /// An image on the clipboard (a screenshot, an image copied from a browser).
    Image(Image),
    /// Files copied in a file manager, or dropped on the pane.
    Paths(Vec<std::path::PathBuf>),
}

/// Takes over a pane's [`LocalPaste`]s (see
/// [`TerminalSession::set_local_paste_handler`]). Called on the UI thread; whatever
/// it pastes into the pane it does later, through the session, once it is ready.
pub type LocalPasteHandler = Arc<dyn Fn(LocalPaste, &App) + Send + Sync>;

/// Report a refused local file list without deferring successful terminal input.
pub type PathPasteErrorHandler =
    Arc<dyn Fn(muxel_core::path_paste::PastePathError, &App) + Send + Sync>;

/// Report a refused text paste without writing any of its payload.
pub type TextPasteErrorHandler = Arc<dyn Fn(String, &App) + Send + Sync>;

/// Paste from the system clipboard into the PTY.
/// Image → forward Ctrl+V (0x16) so the agent reads the OS clipboard.
/// File paths → shell-quoted paths. Text → bracketed paste.
///
/// A pane with a [`LocalPasteHandler`] hands images and file paths to it instead:
/// the far side of an ssh pane can't read this machine's clipboard or its files.
pub fn paste_clipboard_into_session(session: &TerminalSession, cx: &App) {
    let Some(item) = cx.read_from_clipboard() else {
        return;
    };
    // Only ever a user's own paste (a key or a mouse button), never automation.
    session.mark_user_input();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                match session.local_paste_handler() {
                    Some(handler) => handler(LocalPaste::Image(image.clone()), cx),
                    None => session.write_input(&[0x16]),
                }
                return;
            }
            ClipboardEntry::ExternalPaths(paths) => {
                let paths: Vec<_> = paths.paths().to_vec();
                if !paths.is_empty() {
                    paste_local_paths(session, paths, cx);
                    return;
                }
            }
            _ => {}
        }
    }
    if let Some(text) = item.text()
        && let Err(error) = session.try_paste(&text)
    {
        match session.text_paste_error_handler() {
            Some(handler) => handler(error.to_string(), cx),
            None => log::warn!("text paste refused: {error}"),
        }
    }
}

/// Paste local files into the pane: their quoted paths, or — when the pane has a
/// [`LocalPasteHandler`] — whatever it makes of them.
fn paste_local_paths(session: &TerminalSession, paths: Vec<std::path::PathBuf>, cx: &App) {
    match session.local_paste_handler() {
        Some(handler) => handler(LocalPaste::Paths(paths), cx),
        None => {
            if let Err(error) = session.paste_paths(&paths) {
                match session.path_paste_error_handler() {
                    Some(handler) => handler(error, cx),
                    None => log::warn!("file paste refused: {error:?}"),
                }
            }
        }
    }
}

/// Land an OSC-52 copy on the system clipboard — the primary selection where
/// the platform has one, the normal clipboard otherwise.
fn write_clipboard(ty: ClipboardType, text: String, cx: &mut Context<TerminalView>) {
    if text.is_empty() {
        return;
    }
    let item = ClipboardItem::new_string(text);
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if ty == ClipboardType::Selection {
        cx.write_to_primary(item);
        return;
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    let _ = ty;
    cx.write_to_clipboard(item);
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalView {
    /// Drop the word being typed with an input method, before it is finished.
    pub fn clear_ime_preedit(&self, cx: &mut Context<Self>) {
        if self.session.clear_ime_preedit() {
            cx.notify();
        }
    }

    pub(crate) fn ime_window_lifetime(&self) -> Weak<()> {
        self.ime_window
            .as_ref()
            .map_or_else(Weak::new, |binding| Rc::downgrade(&binding.lifetime))
    }

    fn bind_ime_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = window.window_handle().window_id();
        if self
            .ime_window
            .as_ref()
            .is_some_and(|binding| binding.id == id)
        {
            return;
        }
        // Pop-out and dock move this view. The previous window can keep its
        // focus ID and its painted input handler until its next frame.
        self.session.clear_ime_preedit();
        let blur = cx.on_focus_out(&self.focus_handle, window, |view, _, _, cx| {
            view.clear_ime_preedit(cx);
        });
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.clear_ime_preedit(cx);
            }
        });
        self.ime_window = Some(ImeWindowBinding {
            id,
            lifetime: Rc::new(()),
            _blur: blur,
            _activation: activation,
        });
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.bind_ime_window(window, cx);
        self.follow_focus_window(window, cx);
        if self.undrawn_focus.take() == Some(true) {
            self.session.report_focus(true);
        }
        // A minimized window may be back without having drawn a frame as it left. gpui
        // compares frames, so then it doesn't say that the keyboard is here again.
        if window.is_window_active() && self.focus_handle.is_focused(window) {
            self.keyboard_moved(true, window, cx);
        }
        div()
            .track_focus(&self.focus_handle)
            .key_context("Terminal")
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if this.pressed_key.as_ref() == Some(&event.keystroke.key) {
                    this.pressed_key = None;
                }
            }))
            .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, window, cx| {
                crate::element::handle_modifiers_changed(
                    &this.session,
                    cx.entity_id(),
                    e,
                    window,
                    cx,
                );
            }))
            // OS file drops (Explorer → pane) arrive as an internal gpui drag of
            // ExternalPaths, not as FileDropEvent listeners. Same path Zed uses.
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.session.mark_user_input();
                paste_local_paths(&this.session, paths.paths().to_vec(), cx);
                this.session.clear_selection();
                cx.notify();
            }))
            .size_full()
            // Fill the inset margin with the terminal background and inset the
            // element so the grid (sized from the inner area) never butts against
            // the pane edge — a too-wide TUI truncates inside the margin.
            .bg(self.palette.background_hsla())
            .p(TERM_INSET)
            .child(TerminalElement::new(
                self.instance_id,
                self.session.clone(),
                cx.entity_id(),
                self.focus_handle.clone(),
                self.ime_window_lifetime(),
                self.palette.clone(),
                self.font_family.clone(),
                px(self.font_size),
                self.mouse_mode,
            ))
    }
}

#[cfg(test)]
mod launch_identity_tests {
    use super::TerminalLaunch;
    use crate::session::{CommandSpec, ProfiledPtyChunk};
    use muxel_core::control::INSTANCE_ID_ENV;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    #[test]
    fn outside_startup_launch_failure_refuses_a_real_fallback_and_cancels_its_task() {
        use muxel_core::control::{StartupTurn, StartupTurnState};
        for allow_fallback in [true, false] {
            let marker = std::env::temp_dir().join(format!("muxel-fallback-{}", Uuid::new_v4()));
            #[cfg(windows)]
            let fallback = CommandSpec::program(
                "powershell.exe",
                vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    format!(
                        "[System.IO.File]::WriteAllText('{}', 'fallback')",
                        marker.display().to_string().replace('\'', "''")
                    ),
                ],
            );
            #[cfg(not(windows))]
            let fallback = CommandSpec::program(
                "/bin/sh",
                vec![
                    "-c".into(),
                    "printf fallback > \"$1\"".into(),
                    "muxel-test".into(),
                    marker.display().to_string(),
                ],
            );
            let signal = StartupTurn::default();
            let mut requested = CommandSpec::program(
                std::env::temp_dir()
                    .join(format!("muxel-missing-{}.exe", Uuid::new_v4()))
                    .display()
                    .to_string(),
                vec![],
            );
            requested.allow_shell_fallback = allow_fallback;
            if !allow_fallback {
                requested.startup_turn = signal.claim();
            }
            let result = TerminalLaunch::spawn_with_fallback(requested, fallback, (80, 24), None);
            if allow_fallback {
                let launch = result.expect("ordinary UI preset retains its fallback");
                let deadline = Instant::now() + Duration::from_secs(15);
                let marker_complete = loop {
                    if std::fs::read_to_string(&marker).ok().as_deref() == Some("fallback") {
                        break true;
                    }
                    if Instant::now() >= deadline {
                        break false;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                // File creation precedes the completed write, and kill does not
                // wait for the writer to release its Windows file handle.
                launch.session.kill();
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    match launch.rx.try_recv() {
                        Ok(ProfiledPtyChunk::Exit { .. }) => break,
                        Err(async_channel::TryRecvError::Closed) => break,
                        Ok(ProfiledPtyChunk::Output { .. }) => {}
                        Err(async_channel::TryRecvError::Empty) => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                let deadline = Instant::now() + Duration::from_secs(15);
                let cleanup = loop {
                    match std::fs::remove_file(&marker) {
                        Ok(()) => break Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => break Ok(()),
                        Err(error) if Instant::now() >= deadline => break Err(error),
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                };
                assert!(
                    marker_complete,
                    "the injected fallback must finish its write"
                );
                cleanup.expect("remove fallback marker after bounded retries");
            } else {
                assert!(
                    result.is_err(),
                    "outside-approved program failure must surface"
                );
                assert!(!marker.exists(), "no replacement shell may execute");
                assert_eq!(signal.state(), StartupTurnState::Cancelled);
            }
        }
    }

    #[test]
    fn failed_launch_fallback_has_own_identity() {
        const CHILD: &str = "MUXEL_FALLBACK_ID_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Isolate inherited environment without mutating a parallel test's
            // process environment. Cover both a foreign pane id and no id.
            for inherited in [Some(Uuid::from_u128(1).to_string()), None] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                let test_name =
                    concat!(module_path!(), "::failed_launch_fallback_has_own_identity");
                let (_, test_name) = test_name
                    .split_once("::")
                    .expect("crate-qualified test name");
                child.args(["--exact", test_name, "--nocapture", "--test-threads=1"]);
                child
                    .env(CHILD, "1")
                    .env_remove("MUXEL_TEST_TRANSPORT_ONLY");
                if let Some(id) = inherited {
                    child.env(INSTANCE_ID_ENV, id);
                } else {
                    child.env_remove(INSTANCE_ID_ENV);
                }
                let result = child.output().expect("run isolated fallback regression");
                assert!(
                    result.status.success()
                        && String::from_utf8_lossy(&result.stdout).contains("1 passed;"),
                    "fallback regression failed: {}{}",
                    String::from_utf8_lossy(&result.stdout),
                    String::from_utf8_lossy(&result.stderr)
                );
            }
            return;
        }

        let own_id = Uuid::from_u128(2);
        let mut requested = CommandSpec::program(
            std::env::temp_dir()
                .join(format!("muxel-missing-program-{}", Uuid::new_v4()))
                .to_string_lossy(),
            Vec::new(),
        );
        requested.env = vec![
            (INSTANCE_ID_ENV.into(), Uuid::from_u128(3).to_string()),
            (
                "MUXEL_TEST_TRANSPORT_ONLY".into(),
                "requested-transport-only".into(),
            ),
        ];
        // A deterministic shell prints its real environment without a user
        // profile or GUI. Only the fallback command is injected; failure and
        // fallback dispatch run through the production path.
        #[cfg(windows)]
        let fallback = CommandSpec::program(
            "powershell.exe",
            vec![
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "[Console]::WriteLine('MUXEL_FALLBACK_ENV=' + $env:MUXEL_INSTANCE_ID + ':' + $env:MUXEL_TEST_TRANSPORT_ONLY)".into(),
            ],
        );
        #[cfg(not(windows))]
        let fallback = CommandSpec::program(
            "/bin/sh",
            vec![
                "-c".into(),
                "printf 'MUXEL_FALLBACK_ENV=%s:%s\\n' \"$MUXEL_INSTANCE_ID\" \"${MUXEL_TEST_TRANSPORT_ONLY-}\""
                    .into(),
            ],
        );
        let launch =
            TerminalLaunch::spawn_with_fallback(requested, fallback, (120, 24), Some(own_id))
                .expect("fallback shell should spawn");
        assert!(
            launch.launch_error().is_some(),
            "requested launch must fail"
        );
        let expected = format!("MUXEL_FALLBACK_ENV={own_id}:\r\n");
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut output = Vec::new();
        while Instant::now() < deadline {
            match launch.rx.try_recv() {
                Ok(ProfiledPtyChunk::Output { bytes, .. }) => {
                    launch.session.process_output(&bytes);
                    output.extend(bytes);
                    if output
                        .windows(expected.len())
                        .any(|w| w == expected.as_bytes())
                    {
                        break;
                    }
                }
                Ok(ProfiledPtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => {
                    break;
                }
                Err(async_channel::TryRecvError::Empty) => {}
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        launch.session.kill();
        assert!(
            output
                .windows(expected.len())
                .any(|w| w == expected.as_bytes()),
            "fallback must have its own id and no requested transport env: {:?}",
            String::from_utf8_lossy(&output)
        );
    }
}

#[cfg(test)]
mod literal_launch_tests {
    use super::TerminalLaunch;
    use crate::session::CommandSpec;

    #[test]
    fn literal_failure_never_substitutes_a_fallback_program() {
        let missing =
            std::env::temp_dir().join(format!("muxel-missing-{}.exe", uuid::Uuid::new_v4()));
        let fallback = CommandSpec::program(missing.display().to_string(), vec![]);
        let literal =
            CommandSpec::literal(missing.display().to_string(), vec!["opening brief".into()]);
        let error = TerminalLaunch::spawn_with_fallback(literal, fallback, (80, 24), None)
            .err()
            .expect("literal launch must fail");
        assert!(
            !format!("{error:#}").contains("fallback shell"),
            "{error:#}"
        );
    }
}

// Existing launch smoke tests use Unix programs.
#[cfg(all(test, unix))]
mod launch_tests {
    // Import specifically (not `super::*`) so `#[test]` resolves to the built-in
    // macro, not gpui's glob-imported `test` attribute.
    use super::TerminalLaunch;
    use crate::session::CommandSpec;

    #[test]
    fn bad_program_falls_back_to_shell_with_error() {
        let launch = TerminalLaunch::spawn(
            CommandSpec::program("/definitely/not/here-muxel", vec![]),
            (80, 24),
        )
        .expect("fallback shell should spawn");
        assert!(
            launch.launch_error().is_some(),
            "the original failure is kept for the dev console"
        );
        launch.session.kill();
    }

    #[test]
    fn double_failure_is_an_error_not_a_panic() {
        let bogus = CommandSpec::program("/definitely/not/here-muxel", vec![]);
        let result = TerminalLaunch::spawn_with_fallback(bogus.clone(), bogus, (80, 24), None);
        assert!(result.is_err(), "total failure must surface as Err");
    }

    #[test]
    fn good_program_has_no_launch_error() {
        let launch = TerminalLaunch::spawn(CommandSpec::program("/bin/cat", vec![]), (80, 24))
            .expect("spawn cat");
        assert!(launch.launch_error().is_none());
        launch.session.kill();
    }
}

/// Whether a pane that is started again asks if its agent is new.
#[cfg(all(test, unix))]
mod program_is_new_tests {
    use super::program_is_new;
    use crate::TmuxInputRoute;
    use crate::session::{CommandSpec, TerminalSession};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// While a host is down, each `ssh` to it exits and another pane follows. A closed
    /// one that went on asking would hold up Quit for its startup input.
    #[test]
    fn a_pane_whose_client_exited_stops_asking() {
        let cx = gpui::TestAppContext::single();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let route = TmuxInputRoute::new("work", true, move |_: &[String], _: Option<&[u8]>| {
            count.fetch_add(1, Ordering::Relaxed);
            Err(std::io::ErrorKind::TimedOut.into())
        });
        let spec = CommandSpec::program("sleep", vec!["60".into()]).with_tmux_input(route);
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn sleep");
        let open = Rc::new(Cell::new(true));
        let new = Rc::new(Cell::new(None));
        let task = {
            let (session, open, new) = (session.clone(), open.clone(), new.clone());
            let executor = cx.background_executor.clone();
            cx.foreground_executor.spawn(async move {
                let epoch = session.input_epoch();
                new.set(Some(
                    program_is_new(&session, epoch, &executor, || open.get()).await,
                ));
            })
        };
        let wait = |secs| {
            cx.run_until_parked();
            cx.background_executor
                .advance_clock(Duration::from_secs(secs));
            cx.run_until_parked();
        };
        wait(1);
        assert_eq!((asked.load(Ordering::Relaxed), new.get()), (1, None));
        open.set(false);
        wait(2);
        assert_eq!((asked.load(Ordering::Relaxed), new.get()), (1, Some(false)));
        drop(task);
        session.kill();
    }
}

/// A controller task in a real tmux pane, on a throwaway socket no muxel
/// profile uses. Skipped where tmux isn't installed.
#[cfg(all(test, unix))]
mod tmux_startup_tests {
    use super::{
        AgentStatus, PanePlace, RuntimeStatusState, TerminalStatusCoverage, TitleProvider,
        startup_ready,
    };
    use crate::TmuxInputRoute;
    use crate::session::{CommandSpec, PtyChunk, PtyReceiver, TerminalSession};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// A stand-in for Codex's idle editor: its Ready title, bracketed paste, a
    /// visible cursor at the empty prompt and a non-GPT model status line.
    const FAKE_CODEX: &str = r#"printf '\033]2;scratch | Ready\033\\'
printf '\033[?2004h\033[2J\033[HOpenAI Codex\r\n› Ask Codex to do anything\r\n\r\n'
printf '  o4-mini medium · scratch\033[2;3H\033[?25h'
sleep 30
"#;

    struct Server {
        socket: String,
        dir: std::path::PathBuf,
    }

    impl Server {
        fn tmux(&self) -> Command {
            let mut tmux = Command::new("tmux");
            tmux.args(["-L", &self.socket, "-f", "/dev/null"])
                .env_remove("TMUX");
            tmux
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let path = self
                .tmux()
                .args(["display-message", "-p", "#{socket_path}"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
                .filter(|path| path.ends_with(&self.socket));
            let _ = self.tmux().arg("kill-server").output();
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A session as muxel starts Codex in, with `script` for Codex, and what muxel reads
    /// from the client attached to it.
    struct Codex {
        server: Server,
        session: Arc<TerminalSession>,
        rx: PtyReceiver,
        runtime: RuntimeStatusState,
        /// Codex, unless a test puts another agent in its place.
        provider: TitleProvider,
    }

    impl Codex {
        /// `script` gets the fixture's folder as its argument. With `running` the client
        /// attaches to a session that an older muxel started, without passing titles on.
        /// `None` without tmux.
        fn start(script: &str, running: bool) -> Option<Self> {
            if Command::new("tmux").arg("-V").output().is_err() {
                eprintln!("tmux is not installed; skipping");
                return None;
            }
            let id = uuid::Uuid::new_v4().simple().to_string();
            let server = Server {
                socket: format!("mxltest-{id}"),
                dir: std::env::temp_dir().join(format!("muxel-tmux-titles-{id}")),
            };
            std::fs::create_dir_all(&server.dir).unwrap();
            let path = server.dir.join("codex.sh");
            std::fs::write(&path, script).unwrap();
            let program = [path, server.dir.clone()].map(|path| path.display().to_string());
            if running {
                let started = server
                    .tmux()
                    .args(["new-session", "-d", "-s", "codex", "--"])
                    .args(muxel_core::tmux::control_pane_program("sh", &program))
                    .status()
                    .unwrap();
                assert!(started.success());
            }
            let mut args: Vec<String> = ["-L", &server.socket, "-f", "/dev/null"]
                .map(String::from)
                .into();
            args.extend(muxel_core::tmux::launch_session_args(
                "codex",
                None,
                Some("sh"),
                &program,
            ));
            args.extend(muxel_core::tmux::agent_title_args("codex", Some("codex")));
            let route = TmuxInputRoute::new("codex", true, |_: &[String], _: Option<&[u8]>| {
                Err(std::io::Error::other("nothing is typed here"))
            });
            let mut spec = CommandSpec::program("tmux", args)
                .with_titles_of(Some("codex".into()))
                .with_tmux_input(route);
            spec.env_remove.push("TMUX".into());
            let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn tmux client");
            Some(Self {
                server,
                session,
                rx,
                runtime: RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible),
                provider: TitleProvider::Codex,
            })
        }

        /// Read what tmux sends until `seen` holds for the status and the title.
        fn until(&mut self, what: &str, seen: impl Fn(AgentStatus, &str) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                while let Ok(chunk) = self.rx.try_recv() {
                    if let PtyChunk::Output(bytes) = chunk {
                        self.session.process_output(&bytes);
                    }
                }
                self.runtime.reconcile(
                    &self.session,
                    self.provider,
                    &[],
                    &[],
                    false,
                    Instant::now(),
                );
                let status = self.runtime.snapshot(&self.session).status;
                let title = self.session.title().unwrap_or_default();
                if seen(status, &title) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "never {what}: {status:?}, title {title:?}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// The agent's pane, once it's there and tmux has told where.
        fn agent_pane(&mut self) -> String {
            let session = self.session.clone();
            self.until("where the agent is", |_, _| {
                session.agent_place() != PanePlace::Unknown
            });
            let note = ["show-options", "-v", "-t", "=codex:", "@muxel_control_pane"];
            let pane = self.tmux(&note);
            assert!(!pane.is_empty());
            pane
        }

        fn tmux(&self, args: &[&str]) -> String {
            let out = self.server.tmux().args(args).output().unwrap();
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "tmux {args:?}: {error}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
    }

    impl Drop for Codex {
        fn drop(&mut self) {
            self.session.kill();
        }
    }

    /// Codex says in its title alone that it works or asks. A split that takes the focus
    /// has a title of its own, and goes on when Codex ends.
    #[test]
    fn codex_in_tmux_has_the_state_its_own_title_tells() {
        let script = r#"id=00000000-0000-4000-8000-000000000001
title() { printf '\033]0;%s\007' "$1"; }
step() { until [ -e "$dir/$1" ]; do sleep 0.05; done; }
dir=$1
title "$id | Ready"
step working; title "$id | Working ⠋"
step asking; title "[ ! ] Action Required | $id"
step answered; title "$id | Working ⠙"
step gone
"#;
        for running in [false, true] {
            let Some(mut codex) = Codex::start(script, running) else {
                return;
            };
            let dir = codex.server.dir.clone();
            let step = |name: &str| std::fs::write(dir.join(name), "").unwrap();
            step("working");
            codex.until("working", |status, _| status == AgentStatus::Working);
            let other = "printf '\\033]0;other | Ready\\007'; sleep 60";
            codex.tmux(&["split-window", "-t", "=codex:", other]);
            step("asking");
            codex.until("asking", |status, _| status == AgentStatus::Blocked);
            step("answered");
            codex.until("working again", |status, _| status == AgentStatus::Working);
            let session = codex.session.clone();
            assert_ne!(session.agent_place(), PanePlace::Gone);
            step("gone");
            codex.until("over", |status, _| status == AgentStatus::Idle);
            codex.until("gone", |_, _| session.agent_place() == PanePlace::Gone);
            assert!(!session.keys_reach_agent());
            let panes = codex.tmux(&["list-panes", "-t", "=codex:", "-F", "pane"]);
            assert_eq!(panes, "pane", "the split goes on");
            // It could have been another session's title.
            assert_eq!(codex.session.session_id_hint(), None);
            // Only this session has its titles passed on.
            assert_eq!(codex.tmux(&["show-options", "-gv", "set-titles"]), "off");
        }
    }

    /// Somebody switches the client to another session: one that muxel also made for a
    /// Codex, or one whose titles they pass on themselves.
    #[test]
    fn a_title_of_another_tmux_session_changes_nothing() {
        let script = r#"printf '\033]0;%s | Working\007' 00000000-0000-4000-8000-000000000001
until [ -e "$1/finish" ]; do sleep 0.05; done
printf '\033]0;%s | Ready\007' 00000000-0000-4000-8000-000000000001
sleep 60
"#;
        let Some(mut codex) = Codex::start(script, false) else {
            return;
        };
        codex.until("working", |status, _| status == AgentStatus::Working);
        let (session, own) = (codex.session.clone(), codex.session.title());
        let client = codex.tmux(&["list-clients", "-F", "#{client_name}"]);
        for other in ["muxels", "theirs"] {
            let title = "00000000-0000-4000-8000-000000000002 | Ready";
            let show = format!(r"printf '\033]0;{title}\007this is {other}'; sleep 60");
            let program = muxel_core::tmux::control_pane_program("sh", &["-c".into(), show]);
            let mut create = vec!["new-session", "-d", "-s", other, "--"];
            create.extend(program.iter().map(String::as_str));
            codex.tmux(&create);
            if other == "muxels" {
                let options = muxel_core::tmux::agent_title_args(other, Some("codex"));
                let options: Vec<&str> = options.iter().skip(1).map(String::as_str).collect();
                codex.tmux(&options);
            } else {
                codex.tmux(&["set", "-t", "=theirs:", "set-titles", "on"]);
                codex.tmux(&[
                    "set",
                    "-t",
                    "=theirs:",
                    "set-titles-string",
                    "#{pane_title}",
                ]);
            }
            let to = format!("={other}:");
            let deadline = Instant::now() + Duration::from_secs(15);
            while codex.tmux(&["list-panes", "-t", &to, "-F", "#{pane_title}"]) != title {
                assert!(Instant::now() < deadline, "{other} never set its title");
                std::thread::sleep(Duration::from_millis(20));
            }
            codex.tmux(&["switch-client", "-c", &client, "-t", &to]);
            // tmux sends the title before it draws the session.
            let shown = format!("this is {other}");
            codex.until(&shown, |_, _| session.client_text(24).contains(&shown));
            assert_eq!(
                codex.runtime.snapshot(&session).status,
                AgentStatus::Working,
                "{other}"
            );
            assert_eq!(session.title(), own, "{other}");
        }
        // Renamed meanwhile, it's still the same session.
        codex.tmux(&["rename-session", "-t", "=codex", "renamed"]);
        codex.tmux(&["switch-client", "-c", &client, "-t", "=renamed"]);
        std::fs::write(codex.server.dir.join("finish"), "").unwrap();
        codex.until("over", |status, _| status != AgentStatus::Working);
    }

    /// What muxel takes for the agent's screen is what tmux has in the agent's pane, wherever
    /// that is, and nothing while tmux shows something else.
    #[test]
    fn only_the_agents_own_pane_is_read_in_tmux() {
        let script = r#"n=0
while [ $n -lt 4 ]; do n=$((n+1)); printf 'AGENT %s abcdefghijklmnopqrstuvwxyz\r\n' $n; done
printf 'AGENT> '
sleep 60
"#;
        let Some(mut codex) = Codex::start(script, false) else {
            return;
        };
        let agent = codex.agent_pane();
        let session = codex.session.clone();
        let other = "printf 'OTHER 1\\nOTHER 2\\nOTHER> '; sleep 60";
        let split = |side: &'static [&'static str]| -> Vec<&str> {
            [&["split-window", "-t", "{agent}"], side, &[other]].concat()
        };
        let steps: [(&str, Vec<Vec<&str>>, bool); 15] = [
            ("alone", vec![], true),
            ("a split below", vec![split(&["-v"])], true),
            ("a split above", vec![split(&["-v", "-b"])], true),
            ("a split on the left", vec![split(&["-h", "-b"])], true),
            (
                "narrower",
                vec![vec!["resize-pane", "-t", "{agent}", "-x", "20"]],
                true,
            ),
            (
                "with the focus",
                vec![vec!["select-pane", "-t", "{agent}"]],
                true,
            ),
            (
                "zoomed",
                vec![vec!["resize-pane", "-Z", "-t", "{agent}"]],
                true,
            ),
            (
                "behind a zoomed split",
                vec![
                    vec!["resize-pane", "-Z", "-t", "{agent}"],
                    vec!["select-pane", "-t", "{agent}", "-L"],
                    vec!["resize-pane", "-Z"],
                ],
                false,
            ),
            ("beside it again", vec![vec!["resize-pane", "-Z"]], true),
            (
                "the status line on top",
                vec![vec!["set", "-g", "status-position", "top"]],
                true,
            ),
            (
                "two rows of it",
                vec![vec!["set", "-g", "status", "2"]],
                true,
            ),
            ("none", vec![vec!["set", "-g", "status", "off"]], true),
            (
                "another window",
                vec![vec!["new-window", "-t", "=codex:", other]],
                false,
            ),
            ("back", vec![vec!["last-window", "-t", "=codex:"]], true),
            ("copy mode", vec![vec!["copy-mode", "-t", "{agent}"]], false),
        ];
        let rows = |text: &str| -> Vec<String> {
            let mut rows: Vec<String> = text.lines().map(|row| row.trim_end().into()).collect();
            rows.truncate(
                rows.iter()
                    .rposition(|row| !row.is_empty())
                    .map_or(0, |n| n + 1),
            );
            rows
        };
        for (step, commands, here) in steps {
            for command in commands {
                let command: Vec<&str> = command
                    .into_iter()
                    .map(|arg| if arg == "{agent}" { &agent } else { arg })
                    .collect();
                codex.tmux(&command);
            }
            // The others leave the keyboard with a split, another window or copy mode.
            let keys = matches!(step, "alone" | "with the focus" | "zoomed");
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                codex.until(step, |_, _| true);
                let seen = rows(&session.startup_screen().text);
                let shown = rows(&session.client_text(24));
                let own = rows(&codex.tmux(&["capture-pane", "-p", "-t", &agent]));
                let settled = if here {
                    seen == own && own.last().is_some_and(|row| row == "AGENT>")
                } else {
                    seen.is_empty() && !shown.is_empty()
                };
                if settled && session.keys_reach_agent() == keys {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{step}: {:?}, read {seen:#?} of {shown:#?}, {agent} has {own:#?}",
                    session.agent_place()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(
                rows(&session.recent_text(500)),
                rows(&session.startup_screen().text)
            );
            // tmux sends no title when only the cursor moves, so muxel has it only from the
            // client, and that has it in the pane with the focus.
            if step == "a split below" {
                let screen = session.startup_screen();
                assert!(!screen.cursor_visible && screen.bracketed_paste);
            }
            if step == "with the focus" {
                let place = "#{cursor_x} #{cursor_y}";
                let cursor = codex.tmux(&["display-message", "-p", "-t", &agent, place]);
                codex.until("the cursor", |_, _| {
                    let screen = session.startup_screen();
                    screen.cursor_visible
                        && cursor == format!("{} {}", screen.cursor_column, screen.cursor_row)
                });
            }
        }
    }

    /// tmux gives every pane the host's name for a title.
    #[test]
    fn the_hosts_name_is_no_agents_title() {
        let Some(mut codex) = Codex::start("sleep 60", false) else {
            return;
        };
        let agent = codex.agent_pane();
        let [title, host, short] = ["#{pane_title}", "#{host}", "#{host_short}"]
            .map(|format| codex.tmux(&["display-message", "-p", "-t", &agent, format]));
        assert_eq!(title, host);
        assert_eq!(codex.session.title().unwrap_or_default(), "");
        for own in [&short, &host] {
            codex.tmux(&["select-pane", "-t", &agent, "-T", "a, b}"]);
            codex.until("a title", |_, title| title == "a, b}");
            codex.tmux(&["select-pane", "-t", &agent, "-T", own]);
            codex.until("none", |_, title| title.is_empty());
        }
    }

    /// Closing the agent ends the session, and with it whatever else runs there.
    #[test]
    fn tmux_tells_whether_the_agent_is_alone_in_its_session() {
        let Some(mut codex) = Codex::start("sleep 60", false) else {
            return;
        };
        let agent = codex.agent_pane();
        let session = codex.session.clone();
        assert!(!session.has_other_tmux_panes());
        let steps: [(&[&str], bool); 6] = [
            (&["split-window", "-d", "-t", &agent, "sleep 60"], true),
            (&["kill-pane", "-a", "-t", &agent], false),
            (&["new-window", "-d", "-t", "=codex:", "sleep 60"], true),
            (&["kill-window", "-a", "-t", &agent], false),
            (&["split-window", "-d", "-t", &agent, "sleep 60"], true),
            // The one pane that's left isn't the agent's.
            (&["kill-pane", "-t", &agent], true),
        ];
        for (command, others) in steps {
            codex.tmux(command);
            codex.until(&command.join(" "), |_, _| {
                session.has_other_tmux_panes() == others
            });
        }
        codex.until("gone", |_, _| session.agent_place() == PanePlace::Gone);
        assert!(session.has_other_tmux_panes());
    }

    /// An agent that is judged by its output alone, so no title takes the end back.
    #[test]
    fn an_agent_that_is_moved_out_of_its_tmux_session_and_back_goes_on() {
        let script = "while :; do echo work; sleep 0.2; done";
        let Some(mut agent) = Codex::start(script, false) else {
            return;
        };
        agent.provider = TitleProvider::Other;
        let pane = agent.agent_pane();
        agent.until("at work", |status, _| status == AgentStatus::Working);
        agent.tmux(&["split-window", "-d", "-t", &pane, "sleep 60"]);
        agent.tmux(&["new-session", "-d", "-s", "other", "sleep 60"]);
        agent.tmux(&["join-pane", "-d", "-s", &pane, "-t", "=other:"]);
        let session = agent.session.clone();
        agent.until("over", |status, _| {
            status == AgentStatus::Idle && session.agent_place() == PanePlace::Gone
        });
        assert!(agent.runtime.ended_mid_turn);
        agent.tmux(&["join-pane", "-d", "-s", &pane, "-t", "=codex:"]);
        agent.until("at work again", |status, _| status == AgentStatus::Working);
        assert!(!agent.runtime.ended_mid_turn);
    }

    /// Without the note that muxel leaves with an agent it starts, the session is somebody
    /// else's, and so are its options.
    #[test]
    fn a_tmux_session_that_muxel_did_not_make_keeps_its_options() {
        let Some(mut codex) = Codex::start("sleep 60", false) else {
            return;
        };
        codex.agent_pane();
        codex.tmux(&["new-session", "-d", "-s", "theirs", "sleep 60"]);
        for (session, set) in [("codex", "on"), ("theirs", "")] {
            let options = muxel_core::tmux::agent_title_args(session, Some("codex"));
            let options: Vec<&str> = options.iter().skip(1).map(String::as_str).collect();
            codex.tmux(&options);
            let target = format!("={session}:");
            let set_titles = codex.tmux(&["show-options", "-v", "-t", &target, "set-titles"]);
            assert_eq!(set_titles, set, "{session}");
        }
    }

    /// What a title says is Codex's text, or a model's. tmux 3.7 writes `_(` for `#(`.
    #[test]
    fn tmux_runs_and_expands_nothing_in_a_title() {
        let script =
            "printf '\\033]0;#(touch %s/ran) #{pane_id}, } | Working\\007' \"$1\"; sleep 60";
        let Some(mut codex) = Codex::start(script, false) else {
            return;
        };
        let dir = codex.server.dir.clone();
        let sent = format!("#(touch {}/ran) #{{pane_id}}, }} | Working", dir.display());
        codex.until("the title as it was sent", |_, title| {
            title.replacen("_(", "#(", 1) == sent
        });
        assert!(!dir.join("ran").exists());
    }

    #[test]
    fn a_tmux_wrapped_codex_is_ready_only_through_its_tmux_pane_title() {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let server = Server {
            socket: format!("mxltest-{id}"),
            dir: std::env::temp_dir().join(format!("muxel-tmux-startup-{id}")),
        };
        std::fs::create_dir_all(&server.dir).unwrap();
        let script = server.dir.join("codex.sh");
        std::fs::write(&script, FAKE_CODEX).unwrap();
        let name = format!("muxel_startup_{}", &id[..8]);
        let mut args: Vec<String> = ["-L", &server.socket, "-f", "/dev/null"]
            .map(String::from)
            .into();
        args.extend(["new-session", "-A", "-s", &name, "--", "sh"].map(String::from));
        args.push(script.display().to_string());
        let mut spec = CommandSpec::program("tmux", args);
        spec.env_remove.push("TMUX".into());
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn tmux client");

        let deadline = Instant::now() + Duration::from_secs(15);
        let screen = loop {
            while let Ok(chunk) = rx.try_recv() {
                if let PtyChunk::Output(bytes) = chunk {
                    session.process_output(&bytes);
                }
            }
            let screen = session.startup_screen();
            if screen.codex_composer_context(true).is_some() {
                break screen;
            }
            if Instant::now() >= deadline {
                session.kill();
                panic!("the tmux client never showed the editor: {:?}", screen.text);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // tmux forwards the editor, its cursor and bracketed paste, but not the
        // program's title: from the PTY alone, Codex could never become ready.
        assert_ne!(session.title().as_deref(), Some("scratch | Ready"));
        assert!(!startup_ready(
            TitleProvider::Codex,
            &screen,
            session.title().as_deref(),
            &[],
            true
        ));
        // Read through tmux, as a controller task's probe reads it, it is.
        let (socket, target) = (server.socket.clone(), name.clone());
        let probe = crate::startup::TitleProbe::spawn(
            crate::TitleSource::new(move || {
                let out = Command::new("tmux")
                    .args(["-L", &socket, "-f", "/dev/null"])
                    .args(muxel_core::tmux::pane_title_args(&target))
                    .env_remove("TMUX")
                    .output()
                    .ok()?;
                muxel_core::tmux::parse_pane_title(&target, &String::from_utf8_lossy(&out.stdout))
            }),
            Duration::from_millis(50),
            Duration::from_secs(20),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while probe.snapshot().1.as_deref() != Some("scratch | Ready") {
            if Instant::now() >= deadline {
                session.kill();
                panic!("tmux never reported the title: {:?}", probe.snapshot());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(startup_ready(
            TitleProvider::Codex,
            &screen,
            probe.snapshot().1.as_deref(),
            &[],
            true
        ));
        drop(probe);
        session.kill();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_agent_edit_tests {
    use super::{TerminalLaunch, TerminalView};
    use crate::CommandSpec;
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::{Selection, SelectionType};
    use gpui::{KeyDownEvent, Keystroke, TestAppContext};
    use std::time::Instant;

    #[test]
    fn agent_shortcuts_are_opt_in_and_terminal_copy_keeps_priority() {
        let spec = CommandSpec {
            forward_macos_agent_edit_keys: true,
            ..CommandSpec::program("/bin/cat", vec![])
        };
        let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let window = cx.add_window(|window, cx| {
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        let shell = cx.add_window(|window, cx| {
            let launch =
                TerminalLaunch::spawn(CommandSpec::program("/bin/cat", vec![]), (80, 24)).unwrap();
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        window
            .update(&mut cx, |view, window, cx| {
                let session = view.session().clone();
                let before = session.input_rev();
                view.on_key_down(&key("cmd-a"), window, cx);
                view.on_key_down(&key("cmd-c"), window, cx);
                assert_eq!(session.input_rev(), before + 2);

                session.process_output(b"terminal history");
                session.with_term_mut(|term| {
                    term.selection = Some(Selection::new(
                        SelectionType::Lines,
                        Point::new(Line(0), Column(0)),
                        Side::Left,
                    ));
                });
                view.on_key_down(&key("cmd-c"), window, cx);
                assert_eq!(session.input_rev(), before + 2);
                let copied = cx.read_from_clipboard().and_then(|item| item.text());
                assert_eq!(copied.as_deref().map(str::trim), Some("terminal history"));
                session.kill();
            })
            .unwrap();

        let shell_writes = shell
            .update(&mut cx, |view, window, cx| {
                let session = view.session().clone();
                let before = session.input_rev();
                view.on_key_down(&key("cmd-a"), window, cx);
                view.on_key_down(&key("cmd-c"), window, cx);
                session.kill();
                session.input_rev() - before
            })
            .unwrap();
        assert_eq!(shell_writes, 0);
    }

    fn key(chord: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(chord).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }
}

#[cfg(test)]
mod output_drain_tests {
    use super::{TerminalLaunch, TerminalView};
    use crate::session::CommandSpec;
    use gpui::TestAppContext;
    use std::time::{Duration, Instant};

    /// A program that prints what it's given.
    fn echo() -> TerminalLaunch {
        #[cfg(windows)]
        let spec = CommandSpec::program("cmd.exe", vec!["/d".into(), "/q".into(), "/k".into()]);
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        TerminalLaunch::spawn(spec, (80, 24)).expect("spawn echo fixture")
    }

    /// What a pane prints while you're elsewhere is held back a moment. A click on it ends
    /// that, or the first thing you type there would wait along. The clock stands still
    /// here, so nothing else does.
    #[test]
    fn what_you_type_after_a_click_waits_for_nothing() {
        let mut launch = echo();
        let session = launch.session.clone();
        let (print, output) = session.test_output();
        let _unread = std::mem::replace(&mut launch.rx, output);
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let _window = cx.add_window(|window, cx| {
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        let screen = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            session.visible_text().trim().to_string()
        };
        let elsewhere = ["a", "b"].map(|text| {
            print(text.as_bytes());
            screen(&mut cx)
        });
        session.report_focus(true);
        let clicked = screen(&mut cx);
        session.kill();
        assert_eq!(
            elsewhere,
            ["", ""],
            "a pane you aren't in shows its output at once"
        );
        assert_eq!(clicked, "ab");
    }

    /// The clock stands still here, so whatever waits out a background pane's
    /// delay is never read.
    #[test]
    fn a_new_size_makes_a_pane_without_focus_read_at_once() {
        let launch = echo();
        let session = launch.session.clone();
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let _window = cx.add_window(|window, cx| {
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        session.write_input(b"echoed");
        let mut cols = 80;
        let mut read = false;
        // Few sizes, since the console may draw its screen again for each one and
        // stands still once too much of that is left unread.
        for _ in 0..20 {
            cols = if cols == 80 { 81 } else { 80 };
            session.apply_test_resize(cols, 24);
            let end = Instant::now() + Duration::from_millis(400);
            while !read && Instant::now() < end {
                cx.run_until_parked();
                read = session.visible_text().contains("echoed");
                std::thread::sleep(Duration::from_millis(1));
            }
            if read {
                break;
            }
        }
        session.kill();
        assert!(read, "the pane left its output unread after a new size");
    }
}

#[cfg(test)]
mod working_report_receipt_tests {
    use super::{
        AgentStatus, PromptSubmissionState, TerminalLaunch, TerminalView, TitleProvider,
        observe_startup_argument,
    };
    use crate::session::CommandSpec;
    use gpui::TestAppContext;
    use muxel_core::control::{PromptDelivery, PromptOutcome, StartupBlockerKind};
    use std::time::{Duration, Instant};

    #[test]
    fn antigravity_working_report_confirms_the_enter() {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let launch = TerminalLaunch::spawn(spec.with_status_program(Some("agy".into())), (80, 24))
            .expect("spawn fixture");
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let window = cx.add_window(|window, cx| {
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        window
            .update(&mut cx, |view, _, cx| {
                let mut wire = include_bytes!("fixtures/agy-1.5.13-7501.osc")
                    .split_inclusive(|byte| *byte == b'\x07')
                    .skip(1);
                let session = view.session().clone();
                session.process_output(wire.next().unwrap());
                super::paint_antigravity_card(
                    &session,
                    &super::antigravity_card_fixture("permission"),
                );
                view.update_runtime(cx);
                let mut submission = view
                    .begin_prompt_submission("Reply exactly OK. Do not use tools or write files.")
                    .expect("Antigravity takes ctl prompts");
                assert!(submission.observable());
                submission.enter_pressed();
                assert_eq!(
                    view.observe_prompt_submission(&submission),
                    PromptSubmissionState::Unconfirmed
                );
                session.process_output(wire.next().unwrap());
                assert_eq!(
                    view.observe_prompt_submission(&submission),
                    PromptSubmissionState::Accepted
                );
                session.process_output(wire.next().unwrap());
                assert_eq!(
                    view.observe_prompt_submission(&submission),
                    PromptSubmissionState::Accepted
                );
                session.kill();
            })
            .unwrap();
    }

    /// Feed output to a Codex launched with its task, as `run` says: seconds
    /// since the launch, what Codex wrote and whether it has saved the task, for
    /// the delivery and the status muxel then has.
    fn watch_launched_codex(
        run: impl FnOnce(&mut dyn FnMut(u64, &str, bool) -> (PromptDelivery, AgentStatus)),
    ) {
        use muxel_core::control::StartupTurn;
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let launch =
            TerminalLaunch::spawn(spec.with_status_program(Some("codex".into())), (100, 24))
                .expect("spawn fixture");
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let window = cx.add_window(|window, cx| {
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        window
            .update(&mut cx, |view, _, cx| {
                let session = view.session().clone();
                let turn = StartupTurn::default();
                let owner = turn.claim().unwrap();
                assert!(owner.argument_admitted());
                owner.argument_finished(Some(1));
                let mut receipt = crate::startup::ArgumentReceipt::new(Duration::from_secs(90));
                run(&mut |seconds, output, saved| {
                    session.process_output(output.as_bytes());
                    observe_startup_argument(
                        TitleProvider::Codex,
                        &session,
                        &owner,
                        &mut receipt,
                        Duration::from_secs(seconds),
                        saved.then_some(true),
                    );
                    view.update_runtime(cx);
                    (turn.delivery("pane", false), view.runtime_snapshot().status)
                });
                session.kill();
            })
            .unwrap();
    }

    fn codex_title(state: &str) -> String {
        format!("\x1b]0;019a0000-0000-7000-8000-000000000001 | {state}\x07")
    }

    /// The turn of a Codex launched with its task has no Enter behind it. It
    /// still has to end as Done, or nothing says the task has finished.
    #[test]
    fn a_codex_task_passed_at_launch_waits_out_trust_and_finishes_as_done() {
        watch_launched_codex(|show| {
            let clear = "\x1b[2J\x1b[H";
            let (held, _) = show(
                0,
                "\x1b[2J\x1b[HFolder access\r\nTrust this folder?\r\n› 1. Trust and continue\r\n  2. Back to Agent Command Center\r\n",
                false,
            );
            assert!(held.prompt_pending);
            assert_eq!(held.blocked_by, Some(StartupBlockerKind::FolderTrust));
            let starting = format!("{clear}{}", codex_title("Starting"));
            let (starting, status) = show(0, &starting, false);
            assert!(starting.prompt_pending && starting.blocked_by.is_none());
            assert_ne!(status, AgentStatus::Done);
            let (working, status) = show(0, &codex_title("Working"), false);
            assert!(working.prompt_pending, "a restart now would lose the task");
            assert_eq!(status, AgentStatus::Working);
            // A short turn can be over before muxel has read that it was saved.
            let (_, status) = show(0, &codex_title("Ready"), false);
            assert_eq!(status, AgentStatus::Done);
            let (saved, _) = show(0, "", true);
            assert_eq!(saved.outcome, Some(PromptOutcome::Submitted));
        });
    }

    /// A footer muxel can't read leaves the task's own words as the only thing
    /// on the screen that could be a menu.
    #[test]
    fn a_codex_task_that_quotes_a_menu_is_not_held_at_one() {
        for task in [
            "Reword 'Trust this folder?' and its 'No, quit' choice.",
            "Test the page that offers Sign in with ChatGPT or an API key.",
        ] {
            let screen = format!("\x1b[2J\x1b[H› {task}\r\n\r\n  my own footer\r\n");
            watch_launched_codex(|show| {
                assert!(show(0, &screen, false).0.prompt_pending);
                for state in ["Starting", "Ready"] {
                    let (waiting, _) = show(1, &codex_title(state), false);
                    assert!(waiting.prompt_pending);
                    assert_eq!(waiting.blocked_by, None, "{state}: {task}");
                }
            });
            // An administrator can set another title, which names no thread.
            watch_launched_codex(|show| {
                let working = format!("{screen}\x1b]7501;state=working\x07");
                assert_eq!(show(1, &working, false).0.blocked_by, None, "{task}");
            });
        }
    }

    /// Codex 0.163 to 0.173 reports Working while its MCP servers start, then
    /// Idle. The task hasn't run, so that is no finished turn.
    #[test]
    fn a_codex_reporting_its_own_startup_has_not_finished_a_turn() {
        watch_launched_codex(|show| {
            let first = format!("\x1b]7501;state=working\x07{}", codex_title("Starting"));
            show(0, &first, false);
            let ready = format!("\x1b]7501;state=idle\x07{}", codex_title("Ready"));
            assert_ne!(show(1, &ready, false).1, AgentStatus::Done);
        });
    }

    /// Its MCP servers can take longer to start than a turn may take to begin.
    #[test]
    fn a_codex_slow_to_start_does_not_run_out_of_time() {
        watch_launched_codex(|show| {
            assert!(show(0, &codex_title("Starting"), false).0.prompt_pending);
            assert!(show(300, "", false).0.prompt_pending);
            assert!(show(389, &codex_title("Ready"), false).0.prompt_pending);
            let (late, _) = show(390, "", false);
            assert_eq!(late.outcome, Some(PromptOutcome::Unconfirmed));
        });
    }

    /// The whole watch, against a recorded Codex rollout in a store that
    /// `CODEX_HOME` has moved.
    #[test]
    fn a_codex_launch_task_is_submitted_once_codex_has_saved_it() {
        use muxel_core::control::StartupTurn;
        #[cfg(windows)]
        let (program, args) = (std::env::var("ComSpec").unwrap(), ["/d", "/q", "/k", "rem"]);
        #[cfg(unix)]
        let (program, args) = ("/bin/sh".to_string(), ["-c", "cat"]);
        let here = std::env::temp_dir().to_string_lossy().into_owned();
        // Someone who declined the trust card can start another conversation, or
        // open one from another folder.
        for (first, folder, outcome) in [
            (
                "Reply with READY.",
                here.as_str(),
                Some(PromptOutcome::Submitted),
            ),
            (
                "Something else.",
                here.as_str(),
                Some(PromptOutcome::Unconfirmed),
            ),
            ("Reply with READY.", "/work/project", None),
        ] {
            let codex_home =
                std::env::temp_dir().join(format!("muxel-rollout-{}", uuid::Uuid::new_v4()));
            let mut spec = CommandSpec::program(program.clone(), args.map(String::from).to_vec())
                .with_status_program(Some("codex".into()));
            spec.cwd = Some(here.clone());
            let home = codex_home.to_string_lossy().into_owned();
            spec.env.push(("CODEX_HOME".into(), home));
            let turn = StartupTurn::default();
            spec.startup_turn = turn.claim();
            spec.startup_argument = Some("Reply with READY.".into());
            let launch = TerminalLaunch::spawn(spec, (100, 24)).expect("spawn fixture");
            assert!(turn.delivery("pane", false).launched_with_task);
            let mut cx = TestAppContext::single();
            cx.skip_drawing();
            let window = cx.add_window(|window, cx| {
                TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
            });
            let session = window
                .update(&mut cx, |view, _, _| view.session().clone())
                .unwrap();
            let executor = cx.executor();
            let a_second_later = || {
                for _ in 0..10 {
                    executor.advance_clock(Duration::from_millis(100));
                    executor.run_until_parked();
                }
                turn.delivery("pane", false)
            };

            // Codex names a conversation by the time it began.
            let now = chrono::Local::now();
            let id = ((now.timestamp_millis() as u128) << 80) | (7 << 76) | (2 << 62) | 1;
            let id = uuid::Uuid::from_u128(id).to_string();
            let title = format!("\x1b]0;{}... | Working\x07", &id[..29]);
            session.process_output(title.as_bytes());
            assert!(a_second_later().prompt_pending, "nothing is saved yet");
            let day = codex_home.join(now.format("sessions/%Y/%m/%d").to_string());
            std::fs::create_dir_all(&day).unwrap();
            let rollout = include_str!(
                "../../muxel-core/src/agent/fixtures/codex-0.179-launched-with-a-task.jsonl"
            );
            let rollout = rollout
                .replace("Reply with READY.", first)
                .replace("/work/project", &folder.replace('\\', "\\\\"));
            std::fs::write(day.join(format!("rollout-{id}.jsonl")), rollout).unwrap();
            assert_eq!(a_second_later().outcome, outcome, "{first} {folder}");
            session.kill();
            std::fs::remove_dir_all(codex_home).unwrap();
        }
    }

    /// In tmux a Working title can be another session's, or of a turn that somebody else
    /// began before the Enter. The prompt has a blank line, so no transcript row can match.
    /// That is for the titles muxel has tmux pass on. Grok's come through only where
    /// somebody's own tmux.conf passes them on, and count as they always have.
    #[test]
    fn a_working_title_confirms_no_ctl_prompt_in_tmux() {
        let codex =
            ["Ready", "Working"].map(|s| format!("00000000-0000-4000-8000-000000000001 | {s}"));
        let grok = ["grok", "/ - Thinking - grok"].map(String::from);
        let seen = [
            ("codex", &codex, None, false),
            ("codex", &codex, Some("$1:codex:"), true),
            ("grok", &grok, None, true),
        ]
        .map(|(program, [ready, working], mark, in_tmux)| {
            let title = |title: &str| {
                format!("\x1b]0;{}{title}\x07", mark.unwrap_or_default()).into_bytes()
            };
            #[cfg(windows)]
            let spec = CommandSpec::program(
                "cmd.exe",
                vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
            );
            #[cfg(unix)]
            let spec = CommandSpec::program("/bin/cat", vec![]);
            let mut spec = spec
                .with_status_program(Some(program.into()))
                .with_titles_of(mark.map(|_| program.into()));
            if in_tmux {
                spec = spec.with_tmux_input(crate::TmuxInputRoute::new(
                    program,
                    true,
                    |_: &[String], _: Option<&[u8]>| {
                        Err(std::io::Error::other("nothing is typed here"))
                    },
                ));
            }
            let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn fixture");
            let mut cx = TestAppContext::single();
            cx.skip_drawing();
            let window = cx.add_window(|window, cx| {
                TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
            });
            window
                .update(&mut cx, |view, _, cx| {
                    let session = view.session().clone();
                    session.process_output(&title(ready));
                    view.update_runtime(cx);
                    let mut submission = view
                        .begin_prompt_submission("first paragraph\n\nsecond paragraph")
                        .expect("Codex and Grok take ctl prompts");
                    session.process_output(&title(working));
                    submission.enter_pressed();
                    view.update_runtime(cx);
                    let state = view.observe_prompt_submission(&submission);
                    session.kill();
                    // It still shows as working.
                    (submission.observable(), state, view.status())
                })
                .unwrap()
        });
        assert_eq!(
            seen,
            [
                (true, PromptSubmissionState::Accepted, AgentStatus::Working),
                (
                    false,
                    PromptSubmissionState::Unconfirmed,
                    AgentStatus::Working
                ),
                (true, PromptSubmissionState::Accepted, AgentStatus::Working),
            ]
        );
    }

    /// A Claude that reports its turns through OSC 7501 drops its title's
    /// status glyph, so a ctl prompt with a blank line, which no transcript row
    /// can match, has the report as its only receipt: a Working turn begun
    /// after the Enter, even one over before the next poll. A turn begun
    /// between the paste and the Enter is not one, however often it reports.
    #[test]
    fn a_reporting_claude_confirms_a_ctl_prompt_with_a_turn_begun_after_its_enter() {
        use PromptSubmissionState::{Accepted, Unconfirmed};
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let launch =
            TerminalLaunch::spawn(spec.with_status_program(Some("claude".into())), (80, 24))
                .expect("spawn fixture");
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        let window = cx.add_window(|window, cx| {
            TerminalView::new(launch, uuid::Uuid::new_v4(), Instant::now(), window, cx)
        });
        // Claude's empty input box, with no title.
        let idle_box = "\x1b[2J\x1b[H\x1b[?2004h────────────────\r\n❯ \r\n────────────────\r\n  ? for shortcuts\x1b[2;3H\x1b[?25h";
        let report = |state: &str| format!("\x1b]7501;state={state}\x07");
        let seen = window
            .update(&mut cx, |view, _, cx| {
                let session = view.session().clone();
                session.process_output(format!("{}{idle_box}", report("idle")).as_bytes());
                view.update_runtime(cx);
                let mut submission = view
                    .begin_prompt_submission("first paragraph\n\nsecond paragraph")
                    .expect("Claude takes ctl prompts");
                // The paste is in; a turn begins before the Enter.
                session.process_output(report("working").as_bytes());
                let pasted = view.observe_prompt_submission(&submission);
                submission.enter_pressed();
                let entered = view.observe_prompt_submission(&submission);
                // That turn reports Working again, then ends.
                session.process_output(report("working").as_bytes());
                let repeated = view.observe_prompt_submission(&submission);
                session.process_output(report("idle").as_bytes());
                let ended = view.observe_prompt_submission(&submission);
                // The next turn began after the Enter.
                session.process_output(report("working").as_bytes());
                let began = view.observe_prompt_submission(&submission);
                session.process_output(report("idle").as_bytes());
                let over = view.observe_prompt_submission(&submission);
                session.kill();
                (
                    submission.observable(),
                    [pasted, entered, repeated, ended, began, over],
                )
            })
            .unwrap();
        assert_eq!(
            seen,
            (
                true,
                [
                    Unconfirmed,
                    Unconfirmed,
                    Unconfirmed,
                    Unconfirmed,
                    Accepted,
                    Accepted
                ]
            )
        );
    }
}

#[cfg(test)]
mod startup_readiness_tests {
    use super::{
        PromptOriginProof, PromptSubmissionState, QuietStartup, QuietStartupTarget, SHIFT_TAB,
        STARTUP_KEY_GAP_MS, STARTUP_MAX_WAIT_MS, STARTUP_PRE_TYPE_MS, STARTUP_SUBMIT_DELAY_MS,
        StartupAttempt, TitleProvider, claude_startup_ready, codex_ctl_ready,
        controlled_startup_deadline, ctl_acceptance_observable, ctl_title_can_confirm,
        ctl_transcript_prompt, prompt_submission_state, quiet_startup, startup_has_fresh_user_row,
        startup_pending_draft_matches, startup_provider_accepted, startup_ready,
        startup_retry_allowed,
    };
    use crate::startup::{Screen, StartupQuestion, TaskNotStarted};

    fn codex_screen(draft: &str) -> Screen {
        Screen {
            // Codex 0.163's passive status line replaces the shortcut hint,
            // including in the empty editor; drafts hide that hint as well.
            text: format!(
                "OpenAI Codex\n› {draft}\n\n  gpt-5.4 high fast · scratch · Context 0% used\n  ⚠ 1 · f2"
            ),
            cursor_row: 1,
            cursor_column: if draft == "Ask Codex to do anything" {
                2
            } else {
                draft.chars().count() + 2
            },
            cursor_visible: true,
            bracketed_paste: true,
        }
    }

    #[derive(Default)]
    struct FakeUi {
        clock: std::rc::Rc<std::cell::Cell<u64>>,
        epoch_session: Option<std::sync::Arc<crate::session::TerminalSession>>,
        output_at: Option<u64>,
        never_quiet: bool,
        /// A question and when it draws.
        asked: Option<(StartupQuestion, u64)>,
        /// Whether the first Enter answers it. Else it stays up.
        enter_answers: bool,
        /// From when another tmux pane has the keyboard.
        away_from: Option<u64>,
        /// Whether the agent has ended by then.
        gone: bool,
        /// A person's input and when it happens.
        person: Option<(u64, &'static [u8])>,
        /// Until when an in-flight tmux control key is still landing.
        tmux_busy_until: Option<u64>,
        writes: std::cell::RefCell<Vec<(u64, Vec<u8>)>>,
        submitted: std::cell::Cell<bool>,
        given_up: std::cell::RefCell<Vec<TaskNotStarted>>,
    }

    impl QuietStartupTarget for FakeUi {
        fn accepts_input_epoch(&self, epoch: u64) -> bool {
            self.epoch_session
                .as_ref()
                .map_or(epoch == 0, |session| session.accepts_input_epoch(epoch))
        }
        fn has_output(&self) -> bool {
            self.output_at.is_some_and(|at| self.clock.get() >= at)
        }
        fn idle_for(&self) -> std::time::Duration {
            match self.output_at {
                Some(at) if !self.never_quiet => {
                    std::time::Duration::from_millis(self.clock.get().saturating_sub(at))
                }
                _ => std::time::Duration::ZERO,
            }
        }
        fn write_input(&self, data: &[u8]) {
            self.writes
                .borrow_mut()
                .push((self.clock.get(), data.to_vec()));
        }
        fn paste(&self, text: &str) -> std::io::Result<()> {
            self.write_input(text.as_bytes());
            Ok(())
        }
        fn mark_turn_submitted(&self) {
            self.submitted.set(true);
        }
        fn output_unparsed(&self) -> bool {
            false
        }
        fn pending_tmux_input(&self) -> bool {
            self.tmux_busy_until
                .is_some_and(|until| self.clock.get() < until)
        }
        fn startup_input_state(&self) -> (u64, bool) {
            let writes = self.writes.borrow().len() as u64;
            match self.person {
                Some((at, keys)) if self.clock.get() >= at => {
                    (if keys == b"\r" { 0 } else { writes + 1 }, true)
                }
                _ => (writes, false),
            }
        }
        fn question(&self, _: TitleProvider) -> Option<StartupQuestion> {
            let (question, at) = self.asked?;
            let entered = || self.writes.borrow().iter().any(|(_, keys)| keys == b"\r");
            (self.clock.get() >= at && !(self.enter_answers && entered())).then_some(question)
        }
        fn keys_reach_agent(&self) -> bool {
            self.away_from.is_none_or(|at| self.clock.get() < at)
        }
        fn agent_is_gone(&self) -> bool {
            self.gone && !self.keys_reach_agent()
        }
        fn task_not_started(&self, why: TaskNotStarted) {
            self.given_up.borrow_mut().push(why);
        }
    }

    /// Run a future whose timers are all already elapsed (the fake clock).
    fn run_now<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => panic!("fake timers never wait"),
        }
    }

    /// Timed writes, whether a turn was submitted, and the profile phases.
    type QuietRun = (Vec<(u64, Vec<u8>)>, bool, Vec<&'static str>);

    fn quiet_run(output_at: Option<u64>, never_quiet: bool, presses: u8, delay: u32) -> QuietRun {
        let clock = std::rc::Rc::new(std::cell::Cell::new(0));
        let ui = FakeUi {
            clock: clock.clone(),
            output_at,
            never_quiet,
            ..Default::default()
        };
        let mut events = Vec::new();
        run_now(quiet_startup(
            &ui,
            0,
            |ms| {
                clock.set(clock.get() + ms);
                std::future::ready(())
            },
            QuietStartup {
                provider: TitleProvider::Codex,
                input: Some("review the diff".into()),
                auto_mode_presses: presses,
                startup_delay_ms: delay,
                submit: true,
                pending: None,
            },
            |phase, _| events.push(phase),
        ));
        assert!(ui.given_up.borrow().is_empty());
        (ui.writes.into_inner(), ui.submitted.get(), events)
    }

    #[test]
    fn quiet_startup_hold_and_undo_drop_old_enter_but_allow_a_fresh_run() {
        #[cfg(windows)]
        let spec = crate::session::CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = crate::session::CommandSpec::program("/bin/cat", vec![]);
        let (session, _receiver) = crate::session::TerminalSession::spawn(spec, 80, 24).unwrap();
        let clock = std::rc::Rc::new(std::cell::Cell::new(0));
        let ui = FakeUi {
            clock: clock.clone(),
            epoch_session: Some(session.clone()),
            output_at: Some(0),
            ..Default::default()
        };
        let plan = || QuietStartup {
            provider: TitleProvider::Codex,
            input: Some("review the diff".into()),
            auto_mode_presses: 0,
            startup_delay_ms: 0,
            submit: true,
            pending: None,
        };
        let admitted_epoch = session.input_epoch();
        let mut events = Vec::new();
        run_now(quiet_startup(
            &ui,
            admitted_epoch,
            |ms| {
                clock.set(clock.get() + ms);
                if ms == STARTUP_SUBMIT_DELAY_MS {
                    assert_eq!(ui.writes.borrow().last().unwrap().1, b"review the diff");
                    session.hold_input();
                    session.resume_input();
                }
                std::future::ready(())
            },
            plan(),
            |phase, _| events.push(phase),
        ));
        assert_eq!(
            ui.writes
                .borrow()
                .iter()
                .map(|(_, bytes)| bytes.clone())
                .collect::<Vec<_>>(),
            [b"review the diff".to_vec()]
        );
        assert!(!ui.submitted.get());
        assert!(!events.contains(&"automation-submitted"));

        // New automation admitted after Undo uses the new epoch and completes.
        ui.writes.borrow_mut().clear();
        run_now(quiet_startup(
            &ui,
            session.input_epoch(),
            |ms| {
                clock.set(clock.get() + ms);
                std::future::ready(())
            },
            plan(),
            |_, _| {},
        ));
        assert_eq!(
            ui.writes
                .borrow()
                .iter()
                .map(|(_, bytes)| bytes.clone())
                .collect::<Vec<_>>(),
            [b"review the diff".to_vec(), b"\r".to_vec()]
        );
        assert!(ui.submitted.get());

        // Capture at admission, rather than first poll of a queued future.
        ui.writes.borrow_mut().clear();
        ui.submitted.set(false);
        let queued_epoch = session.input_epoch();
        session.hold_input();
        session.resume_input();
        run_now(quiet_startup(
            &ui,
            queued_epoch,
            |ms| {
                clock.set(clock.get() + ms);
                std::future::ready(())
            },
            plan(),
            |_, _| {},
        ));
        assert!(ui.writes.borrow().is_empty());
        assert!(!ui.submitted.get());

        // Each later timer is a distinct actor-write boundary: the next
        // Shift+Tab, mode Enter, paste, and submission Enter all stay cancelled.
        let full_sequence = [SHIFT_TAB, SHIFT_TAB, b"\r", b"review the diff", b"\r"];
        for (cancel_at, expected_writes) in [(1, 1), (2, 2), (3, 3), (4, 3), (5, 4)] {
            clock.set(100_000);
            ui.writes.borrow_mut().clear();
            ui.submitted.set(false);
            let mut waits = 0;
            run_now(quiet_startup(
                &ui,
                session.input_epoch(),
                |ms| {
                    clock.set(clock.get() + ms);
                    waits += 1;
                    if waits == cancel_at {
                        session.hold_input();
                        session.resume_input();
                    }
                    std::future::ready(())
                },
                QuietStartup {
                    auto_mode_presses: 2,
                    ..plan()
                },
                |_, _| {},
            ));
            assert_eq!(
                ui.writes
                    .borrow()
                    .iter()
                    .map(|(_, bytes)| bytes.clone())
                    .collect::<Vec<_>>(),
                full_sequence[..expected_writes]
                    .iter()
                    .map(|bytes| bytes.to_vec())
                    .collect::<Vec<_>>(),
                "cancellation at delay {cancel_at}",
            );
            assert!(!ui.submitted.get());
        }
        session.kill();
    }

    #[test]
    fn departure_interrupts_startup_before_its_first_paste() {
        #[cfg(windows)]
        let spec = crate::session::CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = crate::session::CommandSpec::program("/bin/cat", vec![]);
        // Exercise both an installed startup and a launch interrupted before
        // its view exists. Neither may type after an aborted departure.
        for before_install in [false, true] {
            let (session, _receiver) =
                crate::session::TerminalSession::spawn(spec.clone(), 80, 24).unwrap();
            if before_install {
                session.interrupt_pending_input();
            }
            let pending = session.begin_startup_input();
            assert_eq!(session.pending_startup_input(), !before_install);
            assert!(!session.pending_tmux_input());
            let clock = std::rc::Rc::new(std::cell::Cell::new(0));
            let ui = FakeUi {
                clock: clock.clone(),
                epoch_session: Some(session.clone()),
                output_at: Some(0),
                ..Default::default()
            };
            let input_epoch = session.input_epoch();
            run_now(quiet_startup(
                &ui,
                input_epoch,
                |ms| {
                    clock.set(clock.get() + ms);
                    if ms == STARTUP_PRE_TYPE_MS {
                        assert!(session.pending_startup_input());
                        session.interrupt_pending_input();
                    }
                    std::future::ready(())
                },
                QuietStartup {
                    provider: TitleProvider::Codex,
                    input: Some("review the diff".into()),
                    auto_mode_presses: 0,
                    startup_delay_ms: 1,
                    submit: true,
                    pending: Some(pending),
                },
                |_, _| {},
            ));
            assert_eq!(session.input_epoch(), input_epoch);
            assert!(!session.pending_startup_input());
            assert!(ui.writes.borrow().is_empty());
            assert!(!ui.submitted.get());
            session.kill();
        }
    }

    #[test]
    fn refused_startup_paste_never_submits() {
        struct Refused;
        impl QuietStartupTarget for Refused {
            fn accepts_input_epoch(&self, _: u64) -> bool {
                true
            }
            fn has_output(&self) -> bool {
                true
            }
            fn idle_for(&self) -> std::time::Duration {
                std::time::Duration::from_secs(10)
            }
            fn write_input(&self, _: &[u8]) {
                panic!("a refused paste must not press Enter");
            }
            fn paste(&self, _: &str) -> std::io::Result<()> {
                Err(std::io::Error::other("refused"))
            }
            fn mark_turn_submitted(&self) {
                panic!("a refused paste must not submit a turn");
            }
            fn output_unparsed(&self) -> bool {
                false
            }
            fn startup_input_state(&self) -> (u64, bool) {
                (0, false)
            }
            fn question(&self, _: TitleProvider) -> Option<StartupQuestion> {
                None
            }
            fn keys_reach_agent(&self) -> bool {
                true
            }
            fn agent_is_gone(&self) -> bool {
                false
            }
            fn task_not_started(&self, why: TaskNotStarted) {
                panic!("nothing in the way: {why:?}");
            }
        }
        let mut phases = Vec::new();
        run_now(quiet_startup(
            &Refused,
            0,
            |_| std::future::ready(()),
            QuietStartup {
                provider: TitleProvider::Codex,
                input: Some("task".into()),
                auto_mode_presses: 0,
                startup_delay_ms: 0,
                submit: true,
                pending: None,
            },
            |phase, _| phases.push(phase),
        ));
        assert!(phases.contains(&"automation-paste-refused"));
        assert!(!phases.contains(&"automation-submitted"));
    }

    const TASK: &str = "review the diff";

    /// Run startup with one mode press and the task, or none, while `ui` asks
    /// something. Returns what went in.
    fn startup_asked(ui: &FakeUi, input: Option<&str>) -> Vec<String> {
        startup_of(TitleProvider::Claude, ui, input)
    }

    fn startup_of(provider: TitleProvider, ui: &FakeUi, input: Option<&str>) -> Vec<String> {
        run_now(quiet_startup(
            ui,
            0,
            |ms| {
                ui.clock.set(ui.clock.get() + ms);
                std::future::ready(())
            },
            QuietStartup {
                provider,
                input: input.map(str::to_owned),
                auto_mode_presses: 1,
                startup_delay_ms: 0,
                submit: true,
                pending: None,
            },
            |_, _| {},
        ));
        let writes = ui.writes.borrow();
        let written = writes.iter().map(|(_, bytes)| bytes.clone());
        written
            .map(|bytes| String::from_utf8(bytes).unwrap())
            .collect()
    }

    #[test]
    fn a_startup_task_is_given_up_at_a_question() {
        use StartupQuestion::{FolderTrust, Other};
        // When the question draws, and what went in before it.
        for (question, asked_at, expected) in [
            (FolderTrust, 0, vec![]),
            (FolderTrust, 2_050, vec!["\x1b[Z"]),
            (FolderTrust, 2_200, vec!["\x1b[Z", "\r"]),
            (FolderTrust, 2_650, vec!["\x1b[Z", "\r", TASK]),
            (Other, 0, vec![]),
            // The Enter that ends the mode switch still goes in.
            (Other, 2_050, vec!["\x1b[Z", "\r"]),
            (Other, 2_200, vec!["\x1b[Z", "\r"]),
            (Other, 2_650, vec!["\x1b[Z", "\r", TASK]),
        ] {
            let ui = FakeUi {
                output_at: Some(0),
                asked: Some((question, asked_at)),
                ..Default::default()
            };
            let case = format!("{question:?} at {asked_at}");
            assert_eq!(startup_asked(&ui, Some(TASK)), expected, "{case}");
            assert!(!ui.submitted.get(), "{case}");
            assert_eq!(
                *ui.given_up.borrow(),
                [TaskNotStarted::Asked(question)],
                "{case}"
            );
        }
        // A reopened runner switches modes and has no task to give up.
        let reopened = FakeUi {
            output_at: Some(0),
            asked: Some((Other, 0)),
            ..Default::default()
        };
        assert!(startup_asked(&reopened, None).is_empty());
        assert!(reopened.given_up.borrow().is_empty());
    }

    #[test]
    fn a_startup_task_is_given_up_at_a_persons_draft() {
        const DRAFT: &[u8] = b"half a prompt";
        const ALL: [&str; 4] = ["\x1b[Z", "\r", TASK, "\r"];
        // When they press keys, how much goes in, and whether that's reported.
        let cases: [(u64, &'static [u8], usize, bool); 11] = [
            (0, DRAFT, 0, true),
            (2_050, DRAFT, 1, true),
            (2_200, DRAFT, 2, true),
            (2_650, DRAFT, 3, true),
            // Any key to the prompt takes over, even before the mode confirmation.
            (0, b"\r", 0, true),
            (0, b"\x1b[B", 0, true),
            (2_050, b"\t", 1, true),
            (2_200, b"\x7f", 2, true),
            // After that, any key may have changed it. Their Enter sent it.
            (2_650, b"\x1b[B", 3, true),
            (2_650, b"\x7f", 3, true),
            (2_650, b"\r", 3, false),
        ];
        for (at, keys, goes_in, told) in cases {
            let ui = FakeUi {
                output_at: Some(0),
                person: Some((at, keys)),
                ..Default::default()
            };
            let case = format!("{:?} at {at}", String::from_utf8_lossy(keys));
            assert_eq!(startup_asked(&ui, Some(TASK)), ALL[..goes_in], "{case}");
            assert_eq!(ui.submitted.get(), goes_in == 4, "{case}");
            let given_up = if told {
                vec![TaskNotStarted::KeyboardInput {
                    pasted: goes_in == 3,
                }]
            } else {
                vec![]
            };
            assert_eq!(*ui.given_up.borrow(), given_up, "{case}");
        }
    }

    #[test]
    fn in_flight_tmux_answer_waits_instead_of_aborting_startup() {
        let ui = FakeUi {
            output_at: Some(0),
            tmux_busy_until: Some(2_300),
            ..Default::default()
        };
        assert_eq!(startup_asked(&ui, Some(TASK)), ["\x1b[Z", "\r", TASK, "\r"]);
        assert!(ui.submitted.get());
        assert!(ui.given_up.borrow().is_empty());
    }

    #[test]
    fn startup_keyboard_card_rules_cover_yes_ascii_escape_and_unnumbered_redraws() {
        use super::{StartupKeyboard, StartupKeyboardState};
        use crate::session::{CommandSpec, TerminalSession};

        fn new_session(
            provider: TitleProvider,
        ) -> (
            std::sync::Arc<TerminalSession>,
            crate::session::PtyReceiver,
            crate::startup::PendingInput,
        ) {
            #[cfg(windows)]
            let spec = CommandSpec::program(
                "cmd.exe",
                vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
            );
            #[cfg(unix)]
            let spec = CommandSpec::program("/bin/cat", vec![]);
            let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn session");
            let pending = session.begin_startup_input();
            let _ = session.startup_keyboard.set(StartupKeyboard {
                provider,
                state: parking_lot::Mutex::new(StartupKeyboardState::Waiting),
            });
            (session, rx, pending)
        }

        // 1. Grok trust card: `y` answers cleanly; a subsequent key takes the keyboard.
        let (session, _rx, _pending) = new_session(TitleProvider::Grok);
        let grok_trust = "Do you trust the contents of this directory?\r\n/work/demo\r\n\r\nGrok Build may run or modify contents in this directory,\r\nposing security risks.\r\n\r\ny Yes, proceed\r\nn No, quit\r\n\r\nEnter or y to trust · n or Esc to quit";
        session.process_probe_output(format!("\x1b[2J\x1b[H{grok_trust}").as_bytes());
        session.try_write_input(b"y").unwrap();
        assert!(
            !session.startup_input_state().1,
            "y should answer Grok trust"
        );
        session.try_write_input(b"f").unwrap();
        assert!(
            session.startup_input_state().1,
            "typing after y on Grok trust must take the keyboard"
        );
        session.kill();

        // 2. Claude unnumbered trust card: late highlight redraw after Enter still
        // counts as the same card so the next key takes the keyboard.
        let (session, _rx, _pending) = new_session(TitleProvider::Claude);
        let claude_trust = "────────────────────────────────────────\r\n Trust this folder?\r\n\r\n /work/demo\r\n\r\n Files here can run code without asking.\r\n\r\n ❯ No, exit\r\n   Yes, I trust this folder\r\n\r\n enter to confirm · esc to cancel";
        let claude_moved = claude_trust
            .replace(" ❯ No, exit", "   No, exit")
            .replace("   Yes, I trust this folder", " ❯ Yes, I trust this folder");
        session.process_probe_output(format!("\x1b[2J\x1b[H{claude_trust}").as_bytes());
        session.try_write_input(b"\x1b[B").unwrap();
        assert!(
            !session.startup_input_state().1,
            "Down navigates trust card"
        );
        session.try_write_input(b"\r").unwrap();
        assert!(!session.startup_input_state().1, "Enter answers trust card");
        session.process_probe_output(format!("\x1b[2J\x1b[H{claude_moved}").as_bytes());
        session.try_write_input(b"\x1b[A").unwrap();
        assert!(
            session.startup_input_state().1,
            "key after late highlight redraw on unnumbered trust card must take the keyboard"
        );
        session.kill();

        // 3. Single-byte ASCII typing and Esc on a Codex approval card take the keyboard.
        for key in [b"f".as_slice(), b"\x1b".as_slice(), b"\x03".as_slice()] {
            let (session, _rx, _pending) = new_session(TitleProvider::Codex);
            let approval = "Allow this command?\r\n› 1. Yes, proceed (y)\r\n  2. No, tell Codex what to do differently (esc)\r\n\r\n  Press enter to confirm or esc to cancel";
            session.process_probe_output(format!("\x1b[2J\x1b[H{approval}").as_bytes());
            session.try_write_input(key).unwrap();
            assert!(
                session.startup_input_state().1,
                "{key:?} on approval card must take the keyboard"
            );
            session.kill();
        }

        // 4. Refused paste writes zero bytes and must not cancel startup.
        let (mut session, _rx, _pending) = new_session(TitleProvider::Codex);
        std::sync::Arc::get_mut(&mut session)
            .expect("unique session")
            .control_paste = crate::control_paste::ControlPaste::WindowsCodex;
        assert!(session.try_paste("bad\x01paste").is_err());
        assert!(
            !session.startup_input_state().1,
            "a refused paste wrote nothing and must leave startup alone"
        );
        session.kill();
    }

    /// In tmux the keys go to the pane with the focus, and that can be a split.
    #[test]
    fn a_startup_task_is_given_up_when_another_pane_has_the_keyboard() {
        // Before each key and each text, and how many of them have gone in by then.
        for (from, before) in [(1_900, 0), (2_050, 1), (2_250, 2), (2_700, 3)] {
            for (provider, gone) in [
                (TitleProvider::Claude, false),
                (TitleProvider::Claude, true),
                (TitleProvider::Other, false),
            ] {
                let ui = FakeUi {
                    output_at: Some(0),
                    away_from: Some(from),
                    gone,
                    ..Default::default()
                };
                let expected = &["\x1b[Z", "\r", TASK][..before];
                assert_eq!(startup_of(provider, &ui, Some(TASK)), expected, "{from}");
                assert!(!ui.submitted.get(), "{from}");
                let typed = before == 3;
                let why = TaskNotStarted::NoKeyboard { typed, gone };
                assert_eq!(*ui.given_up.borrow(), [why], "{provider:?} at {from}");
            }
        }
    }

    /// The runner's Shift+Tab can open Claude's question about auto mode, and the
    /// Enter after it is there to answer that.
    #[test]
    fn a_question_the_mode_switch_opened_is_answered() {
        let ui = FakeUi {
            output_at: Some(0),
            asked: Some((StartupQuestion::Other, 2_050)),
            enter_answers: true,
            ..Default::default()
        };
        assert_eq!(startup_asked(&ui, Some(TASK)), ["\x1b[Z", "\r", TASK, "\r"]);
        assert!(ui.given_up.borrow().is_empty());
    }

    #[test]
    fn runner_automation_types_at_the_cap_without_any_provider_evidence() {
        // No title, no composer, no tmux pane title: runners, TypeIn presets and
        // loops never wait on provider evidence. A UI that never goes quiet, or
        // never prints, still gets its task typed and submitted at the cap.
        for output_at in [Some(500), None] {
            let (writes, submitted, events) = quiet_run(output_at, true, 0, 0);
            assert_eq!(
                writes,
                [
                    (
                        STARTUP_MAX_WAIT_MS + STARTUP_PRE_TYPE_MS,
                        b"review the diff".to_vec()
                    ),
                    (
                        STARTUP_MAX_WAIT_MS + STARTUP_PRE_TYPE_MS + STARTUP_SUBMIT_DELAY_MS,
                        b"\r".to_vec()
                    ),
                ]
            );
            assert!(submitted);
            assert_eq!(
                events,
                [
                    "automation-first-output",
                    "automation-settled",
                    "automation-pasted",
                    "automation-submitted"
                ]
            );
        }
        // A UI that goes quiet is typed into once it has been quiet long enough.
        let (writes, _, _) = quiet_run(Some(1000), false, 0, 0);
        assert_eq!(writes[0].0, 1000 + 2000 + STARTUP_PRE_TYPE_MS);
        // Auto mode, then the configured delay instead of the quiet wait.
        let (writes, _, _) = quiet_run(Some(1000), true, 2, 4000);
        let sent: Vec<_> = writes.iter().map(|(_, bytes)| bytes.as_slice()).collect();
        assert_eq!(
            sent,
            [SHIFT_TAB, SHIFT_TAB, b"\r", b"review the diff", b"\r"]
        );
        assert_eq!(writes[0].0, 1000 + 4000);
    }

    #[test]
    fn controller_deadline_leaves_room_for_the_writes_after_a_capped_settle() {
        use crate::startup::{Guard, Stop};
        for (delay, presses) in [(0u32, 0u8), (0, 3), (4000, 0), (4000, 3)] {
            let deadline = controlled_startup_deadline(delay, presses);
            let mut guard = Guard::new(0, Some(deadline));
            // The settle loop ran to its cap (plus a second of timer slack),
            // then readiness took a moment before the fixed pauses.
            let mut at = STARTUP_MAX_WAIT_MS + u64::from(delay) + 1_000 + 500;
            let mut revision = 0;
            let mut write = |guard: &mut Guard, at: u64| {
                let admitted =
                    guard.write(std::time::Duration::from_millis(at), revision, || Ok(()));
                revision += 1;
                admitted
            };
            for _ in 0..presses {
                write(&mut guard, at).unwrap();
                at += STARTUP_KEY_GAP_MS;
            }
            if presses > 0 {
                write(&mut guard, at).unwrap();
                at += STARTUP_KEY_GAP_MS;
            }
            at += STARTUP_PRE_TYPE_MS;
            write(&mut guard, at).expect("paste after a capped settle");
            at += STARTUP_SUBMIT_DELAY_MS;
            write(&mut guard, at).expect("Enter after a capped settle");
            // Still a deadline: readiness never falls through to typing.
            assert_eq!(
                Guard::new(0, Some(deadline)).check(deadline, 0),
                Err(Stop::NotReady)
            );
        }
    }

    #[test]
    fn codex_readiness_rejects_starting_titles_and_folder_trust() {
        let mut screen = codex_screen("Ask Codex to do anything");
        assert!(startup_ready(
            TitleProvider::Codex,
            &screen,
            Some("scratch | Ready"),
            &[],
            true
        ));
        for title in [
            None,
            Some("scratch | Starting"),
            Some("scratch | Waiting"),
            Some("scratch | Working"),
        ] {
            assert!(!startup_ready(
                TitleProvider::Codex,
                &screen,
                title,
                &[],
                true
            ));
        }
        screen
            .text
            .insert_str(0, "Folder access\nTrust this folder?\n");
        screen.cursor_row += 2;
        assert!(!startup_ready(
            TitleProvider::Codex,
            &screen,
            Some("scratch | Ready"),
            &[],
            true
        ));
    }

    #[test]
    fn ctl_busy_send_cannot_confirm_from_a_previous_turns_title() {
        use super::AgentStatus;

        // A paste can still be invisible while an earlier turn publishes work.
        let empty = codex_screen("Ask Codex to do anything");
        for (provider, working) in [
            (TitleProvider::Codex, "scratch | Working"),
            (TitleProvider::Claude, "◐ scratch"),
            (TitleProvider::Grok, "⠋ - Thinking - scratch - grok"),
        ] {
            for status in [AgentStatus::Working, AgentStatus::Blocked] {
                assert!(!ctl_title_can_confirm(provider, &empty, None, status));
            }
            assert!(!ctl_title_can_confirm(
                provider,
                &empty,
                Some(working),
                AgentStatus::Idle
            ));
            let attempt = StartupAttempt {
                provider,
                input: "task",
                expected_input: "task".into(),
                before_title: 8,
                before_report: None,
                allow_working_title: false,
                before_prompt: None,
                instance_id: uuid::Uuid::new_v4(),
            };
            assert_eq!(
                prompt_submission_state(&attempt, &empty, Some(working), 9, None, [&[], &[]], None),
                PromptSubmissionState::Unconfirmed
            );
            if provider == TitleProvider::Codex {
                assert_eq!(
                    prompt_submission_state(
                        &attempt,
                        &empty,
                        Some(working),
                        9,
                        Some("task"),
                        [&[], &[]],
                        None
                    ),
                    PromptSubmissionState::Accepted
                );
            }
        }
        for status in [AgentStatus::Idle, AgentStatus::Done] {
            assert!(ctl_title_can_confirm(
                TitleProvider::Codex,
                &empty,
                Some("scratch | Ready"),
                status
            ));
        }
    }

    /// A held turn is over, so a new turn's title can confirm a send. A turn the
    /// screen shows still running can't, whatever runs beside it.
    #[test]
    fn a_send_to_a_held_turn_can_confirm_from_its_title() {
        use super::AgentStatus;
        let screen = |text: &str| Screen {
            text: text.to_string(),
            ..codex_screen("")
        };
        let footer = "  [>_>] pane\n  ⏵⏵ auto mode on · 1 shell · ← 4 agents";
        assert!(ctl_title_can_confirm(
            TitleProvider::Claude,
            &screen(&format!("● Done.\n\n{footer}")),
            Some("✳ scratch"),
            AgentStatus::Done
        ));
        assert!(!ctl_title_can_confirm(
            TitleProvider::Claude,
            &screen(&format!(
                "● Done.\n\n✻ Chewing on it… (20s · ↓ 171 tokens)\n\n{footer}"
            )),
            Some("✳ scratch"),
            AgentStatus::Done
        ));
    }

    #[test]
    fn ctl_send_waits_only_where_a_receipt_can_be_seen() {
        let multi = "first paragraph\n\nsecond paragraph";
        for (provider, idle) in [
            (TitleProvider::Codex, "scratch | Ready"),
            (TitleProvider::Claude, "✳ scratch"),
            (TitleProvider::Grok, "scratch - grok"),
        ] {
            // A readable status title confirms any prompt sent while idle.
            assert!(ctl_acceptance_observable(
                provider,
                Some(idle),
                false,
                true,
                multi,
                Some("first paragraph")
            ));
            // tmux hides the title and a busy pane can't use it either; then
            // only a fresh transcript row the readers return whole can confirm.
            for (title, allow) in [(None, true), (Some(idle), false)] {
                assert!(!ctl_acceptance_observable(
                    provider, title, false, allow, multi, None
                ));
                assert_eq!(
                    ctl_acceptance_observable(
                        provider,
                        title,
                        false,
                        allow,
                        "one\nparagraph\n",
                        None
                    ),
                    provider != TitleProvider::Grok
                );
                // The same prompt again leaves the newest row unchanged.
                assert!(!ctl_acceptance_observable(
                    provider,
                    title,
                    false,
                    allow,
                    "continue ",
                    Some("continue")
                ));
            }
        }
        // A Codex thread-only title carries no run state to watch.
        assert!(!ctl_acceptance_observable(
            TitleProvider::Codex,
            Some("scratch"),
            false,
            true,
            multi,
            None
        ));
    }

    #[test]
    fn ctl_prompt_confirmation_requires_fresh_provider_evidence() {
        let empty = codex_screen("Ask Codex to do anything");
        for (provider, working) in [
            (TitleProvider::Codex, "scratch | Working"),
            (TitleProvider::Claude, "◐ scratch"),
            (TitleProvider::Grok, "⠋ - Thinking - scratch - grok"),
        ] {
            let attempt = StartupAttempt {
                provider,
                input: "task",
                expected_input: "task".into(),
                before_title: 8,
                before_report: None,
                allow_working_title: true,
                before_prompt: None,
                instance_id: uuid::Uuid::new_v4(),
            };
            assert_eq!(
                prompt_submission_state(&attempt, &empty, Some(working), 8, None, [&[], &[]], None),
                PromptSubmissionState::Unconfirmed
            );
            assert_eq!(
                prompt_submission_state(&attempt, &empty, Some(working), 9, None, [&[], &[]], None),
                PromptSubmissionState::Accepted
            );
        }
        let attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: "task",
            expected_input: "task".into(),
            before_title: 8,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        assert_eq!(
            prompt_submission_state(
                &attempt,
                &empty,
                Some("scratch | Ready"),
                9,
                Some("task"),
                [&[], &[]],
                None
            ),
            PromptSubmissionState::Accepted
        );
        let repeated = StartupAttempt {
            before_prompt: Some("task".into()),
            ..attempt
        };
        assert_eq!(
            prompt_submission_state(
                &repeated,
                &empty,
                Some("scratch | Ready"),
                9,
                Some("task"),
                [&[], &[]],
                None
            ),
            PromptSubmissionState::Unconfirmed
        );
    }

    fn ctl_grid(draft: &[&str], consumed: bool) -> Screen {
        let mut rows = vec![String::new(); 51];
        rows[0] = "OpenAI Codex".into();
        let top = 49 - 1 - draft.len() - usize::from(consumed);
        for (index, piece) in draft.iter().enumerate() {
            rows[top + index] = format!("{}{piece}", if index == 0 { "› " } else { "  " });
        }
        rows[49] = "  GPT-6.1-Sol · scratch".into();
        rows[50] = "  ? for shortcuts".into();
        Screen {
            text: rows
                .iter()
                .map(|row| format!("{row}{}", " ".repeat(41 - row.chars().count())))
                .collect::<Vec<_>>()
                .join("\n"),
            cursor_row: (top + draft.len() - usize::from(!consumed)) as i32,
            cursor_column: if consumed {
                2
            } else {
                2 + draft.last().unwrap().chars().count()
            },
            cursor_visible: true,
            bracketed_paste: true,
        }
    }

    fn ctl_set_row(screen: &mut Screen, index: usize, text: &str) {
        let mut rows = screen.text.lines().map(str::to_owned).collect::<Vec<_>>();
        rows[index] = format!("{text}{}", " ".repeat(41 - text.chars().count()));
        screen.text = rows.join("\n");
    }

    fn ctl_origin_proof() -> PromptOriginProof {
        let mut empty = ctl_grid(&["Ask Codex to do anything"], false);
        empty.cursor_column = 2;
        assert!(codex_ctl_ready(&empty, None, [&[], &[]], true));
        PromptOriginProof {
            frame: empty.codex_ctl_origin().unwrap(),
            title_generation: 8,
            resize_revision: 0,
            first_binding_title: std::cell::Cell::new(None),
        }
    }

    #[test]
    fn first_attachment_can_adopt_only_one_title_generation_for_retry() {
        let proof = ctl_origin_proof();
        let screen = ctl_grid(&["task"], true);
        let attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: "task",
            expected_input: "task".into(),
            before_title: 8,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        let observe = |generation| {
            prompt_submission_state(
                &attempt,
                &screen,
                Some("scratch | Ready"),
                generation,
                None,
                [&[], &[]],
                Some(&proof),
            )
        };
        assert_eq!(observe(9), PromptSubmissionState::Unconfirmed);
        proof.first_binding_title.set(Some(9));
        assert_eq!(
            observe(9),
            if cfg!(windows) {
                PromptSubmissionState::Retryable
            } else {
                PromptSubmissionState::Unconfirmed
            }
        );
        assert_eq!(observe(10), PromptSubmissionState::Unconfirmed);
    }

    #[test]
    fn ctl_prompt_retry_is_windows_codex_only_and_fresh_receipts_veto_it() {
        let proof = ctl_origin_proof();
        let retained = ctl_grid(&["task"], true);
        let pending = ctl_grid(&["task"], false);
        for (provider, title) in [
            (TitleProvider::Codex, "scratch | Ready"),
            (TitleProvider::Claude, "✳ scratch"),
            (TitleProvider::Grok, "scratch - grok"),
        ] {
            let attempt = StartupAttempt {
                provider,
                input: "task",
                expected_input: "task".into(),
                before_title: 8,
                before_report: None,
                allow_working_title: true,
                before_prompt: None,
                instance_id: uuid::Uuid::new_v4(),
            };
            assert_eq!(
                prompt_submission_state(
                    &attempt,
                    &pending,
                    Some(title),
                    8,
                    None,
                    [&[], &[]],
                    Some(&proof)
                ),
                PromptSubmissionState::Unconfirmed,
                "end cursor does not prove the first CR was read"
            );
            assert_eq!(
                prompt_submission_state(
                    &attempt,
                    &retained,
                    Some(title),
                    8,
                    None,
                    [&[], &[]],
                    Some(&proof)
                ),
                if cfg!(windows) && provider == TitleProvider::Codex {
                    PromptSubmissionState::Retryable
                } else {
                    PromptSubmissionState::Unconfirmed
                }
            );
            assert_eq!(
                prompt_submission_state(
                    &attempt,
                    &retained,
                    Some(title),
                    8,
                    Some("task"),
                    [&[], &[]],
                    Some(&proof)
                ),
                PromptSubmissionState::Unconfirmed,
                "fresh matching user receipt vetoes retry"
            );
            assert_eq!(
                prompt_submission_state(
                    &attempt,
                    &retained,
                    Some(title),
                    8,
                    None,
                    [&[], &[]],
                    None
                ),
                PromptSubmissionState::Unconfirmed,
                "no compact initial origin proof"
            );
            assert_eq!(
                prompt_submission_state(
                    &attempt,
                    &retained,
                    Some(title),
                    9,
                    None,
                    [&[], &[]],
                    Some(&proof)
                ),
                PromptSubmissionState::Unconfirmed,
                "any title-generation change vetoes retry"
            );
        }
    }

    fn long_codex_ctl_screen() -> (String, Screen) {
        // One 31-column word per 38-column textarea row; eighteen rows exceed
        // the general read-aloud scan's bounded composer reach.
        let words: Vec<_> = (0..18)
            .map(|index| format!("segment{index:02}abcdefghijklmnopqrstuv"))
            .collect();
        let pieces = words.iter().map(String::as_str).collect::<Vec<_>>();
        (words.join(" "), ctl_grid(&pieces, true))
    }

    #[test]
    fn ctl_codex_no_title_long_own_composer_is_not_a_transcript_receipt() {
        let (task, retained) = long_codex_ctl_screen();
        let generic = muxel_core::readaloud::prompt_from_screen(&retained.text).unwrap();
        assert_eq!(
            crate::startup::normalized(&generic),
            task,
            "reproduce generic long-composer echo"
        );
        assert_eq!(
            ctl_transcript_prompt(TitleProvider::Codex, &retained, || retained.text.clone()),
            None
        );
        let proof = ctl_origin_proof();
        let attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: &task,
            expected_input: task.clone(),
            before_title: 8,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        for title in [
            None,
            Some("a thread name without semantic status"),
            Some("scratch | Ready"),
        ] {
            assert!(codex_ctl_ready(&retained, title, [&[], &[]], false));
            assert!(
                !startup_ready(TitleProvider::Codex, &retained, None, &[], false),
                "startup title admission stays unchanged"
            );
            assert_eq!(
                prompt_submission_state(
                    &attempt,
                    &retained,
                    title,
                    8,
                    None,
                    [&[], &[]],
                    Some(&proof)
                ),
                if cfg!(windows) {
                    PromptSubmissionState::Retryable
                } else {
                    PromptSubmissionState::Unconfirmed
                }
            );
        }
    }

    #[test]
    fn ctl_codex_readiness_vetoes_explicit_work_chrome_and_both_marker_sets() {
        let (_, retained) = long_codex_ctl_screen();
        for title in [
            "scratch | Working",
            "scratch | Starting",
            "scratch | Waiting",
            "scratch | Blocked",
            "scratch | Action Required",
            "[ ! ] Action Required | scratch",
            "Working",
            "Blocked",
        ] {
            assert!(
                !codex_ctl_ready(&retained, Some(title), [&[], &[]], false),
                "{title}"
            );
        }
        // Only provider chrome owns configured markers, not a quoted task.
        let quoted = vec!["segment07".into()];
        assert!(codex_ctl_ready(&retained, None, [&quoted, &quoted], false));
        let custom = vec!["OpenAI Codex".into()];
        assert!(!codex_ctl_ready(&retained, None, [&custom, &[]], false));
        assert!(!codex_ctl_ready(&retained, None, [&[], &custom], false));
        for chrome in [
            "esc to interrupt",
            "Trust this folder?",
            "Enter to select",
            "Type to filter",
        ] {
            let mut blocked = long_codex_ctl_screen().1;
            ctl_set_row(&mut blocked, 0, chrome);
            assert!(
                !codex_ctl_ready(&blocked, None, [&[], &[]], false),
                "{chrome}"
            );
            let mut origin = ctl_grid(&[""], false);
            ctl_set_row(&mut origin, 0, chrome);
            assert!(
                !codex_ctl_ready(&origin, None, [&[], &[]], true),
                "origin: {chrome}"
            );
        }
        let origin = ctl_grid(&[""], false);
        assert!(!codex_ctl_ready(&origin, Some("Working"), [&[], &[]], true));
        assert!(!codex_ctl_ready(&origin, None, [&custom, &[]], true));
        assert!(!codex_ctl_ready(&origin, None, [&[], &custom], true));
    }

    #[test]
    fn ctl_codex_fresh_rendered_transcript_vetoes_retry_and_can_confirm_empty_editor() {
        let (task, mut retained) = long_codex_ctl_screen();
        let proof = ctl_origin_proof();
        let attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: &task,
            expected_input: task.clone(),
            before_title: 8,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        for (index, word) in task.split(' ').enumerate() {
            ctl_set_row(
                &mut retained,
                index + 1,
                &format!("{}{word}", if index == 0 { "› " } else { "  " }),
            );
        }
        let prompt =
            ctl_transcript_prompt(TitleProvider::Codex, &retained, || retained.text.clone());
        assert_eq!(prompt.as_deref(), Some(task.as_str()));
        assert!(startup_has_fresh_user_row(&attempt, prompt.as_deref()));
        assert_eq!(
            prompt_submission_state(
                &attempt,
                &retained,
                None,
                8,
                prompt.as_deref(),
                [&[], &[]],
                Some(&proof)
            ),
            PromptSubmissionState::Unconfirmed
        );
        let mut empty = ctl_grid(&["Ask Codex to do anything"], false);
        empty.cursor_column = 2;
        ctl_set_row(&mut empty, 1, "› task");
        ctl_set_row(&mut empty, 2, "Assistant reply");
        let prompt = ctl_transcript_prompt(TitleProvider::Codex, &empty, || empty.text.clone());
        assert_eq!(prompt.as_deref(), Some("task"));
        let small_attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: "task",
            expected_input: "task".into(),
            before_title: 8,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        assert_eq!(
            prompt_submission_state(
                &small_attempt,
                &empty,
                None,
                8,
                prompt.as_deref(),
                [&[], &[]],
                None
            ),
            PromptSubmissionState::Accepted
        );
    }

    #[test]
    fn startup_acceptance_rejects_own_echo_stale_work_and_boot_activity() {
        let attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: "task",
            expected_input: "task".into(),
            before_title: 8,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        let empty = codex_screen("Ask Codex to do anything");
        for (generation, title) in [
            (8, "scratch | Working"),
            (9, "scratch | Starting"),
            (9, "scratch | Waiting"),
        ] {
            assert!(!startup_provider_accepted(
                &attempt,
                &empty,
                Some(title),
                generation,
                None
            ));
        }
        assert!(!startup_provider_accepted(
            &attempt,
            &codex_screen("task"),
            Some("scratch | Working"),
            9,
            Some("task")
        ));
        assert!(startup_provider_accepted(
            &attempt,
            &empty,
            Some("scratch | Working"),
            9,
            None
        ));
        // A fast real turn can finish before a poll; its rendered user row and
        // cleared live editor still prove acceptance without a caught spinner.
        assert!(startup_provider_accepted(
            &attempt,
            &empty,
            Some("scratch | Ready"),
            10,
            Some("task")
        ));
        assert!(!startup_provider_accepted(
            &attempt,
            &empty,
            Some("scratch | Ready"),
            10,
            Some("other task")
        ));
        let old_row = StartupAttempt {
            before_prompt: Some("task".into()),
            ..attempt
        };
        assert!(!startup_provider_accepted(
            &old_row,
            &empty,
            Some("scratch | Ready"),
            10,
            Some("task")
        ));
    }

    #[test]
    fn pending_receipt_requires_exact_whitespace() {
        for (provider, text) in [
            (
                TitleProvider::Codex,
                "OpenAI Codex\n› first second\n\n  GPT-6.1-Sol · scratch\n  ? for shortcuts",
            ),
            (
                TitleProvider::Claude,
                "────────────────\n❯ first second\n────────────────\n? for shortcuts",
            ),
        ] {
            let screen = crate::startup::Screen {
                text: text.into(),
                cursor_column: 14,
                cursor_row: 1,
                cursor_visible: true,
                bracketed_paste: true,
            };
            if provider == TitleProvider::Claude {
                assert!(startup_pending_draft_matches(
                    provider,
                    &screen,
                    "first second"
                ));
            }
            for input in [
                "first\nsecond",
                "first  second",
                " first second",
                "first second ",
            ] {
                let turn = muxel_core::control::StartupTurn::default();
                let owner = turn.claim().unwrap();
                let launch = uuid::Uuid::new_v4();
                owner.record_guard(launch, 1);
                owner.record_paste(true);
                owner.fail(muxel_core::control::StartupFailure::NotReady);
                let delivery = turn.delivery(
                    "fixture",
                    turn.can_inspect_draft(launch, 1)
                        && startup_pending_draft_matches(provider, &screen, input),
                );
                assert_eq!(
                    delivery.outcome,
                    Some(muxel_core::control::PromptOutcome::Unconfirmed),
                    "whitespace-altered {input:?} must not be presented as a complete retained draft"
                );
            }
        }
    }

    #[test]
    fn pending_proof_accepts_a_complete_single_row_codex_draft() {
        assert!(startup_pending_draft_matches(
            TitleProvider::Codex,
            &codex_screen("first second"),
            "first second"
        ));
    }

    #[test]
    fn codex_retry_refuses_any_receipt_changed_whitespace_and_unproven_editor_geometry() {
        let attempt = StartupAttempt {
            provider: TitleProvider::Codex,
            input: "a  b",
            expected_input: "a b".into(),
            before_title: 2,
            before_report: None,
            allow_working_title: true,
            before_prompt: None,
            instance_id: uuid::Uuid::new_v4(),
        };
        assert!(startup_retry_allowed(
            &attempt,
            &codex_screen("a  b"),
            Some("scratch | Ready"),
            &[],
            None
        ));
        assert!(!startup_retry_allowed(
            &attempt,
            &codex_screen("a b"),
            Some("scratch | Ready"),
            &[],
            None
        ));
        // A fresh matching user row independently forbids a second CR, even
        // when the provider has retained or restored identical draft text.
        assert!(!startup_retry_allowed(
            &attempt,
            &codex_screen("a  b"),
            Some("scratch | Ready"),
            &[],
            Some("a  b")
        ));
        let mut suffix = codex_screen("a  b changed");
        suffix.cursor_column = 6;
        assert!(!startup_retry_allowed(
            &attempt,
            &suffix,
            Some("scratch | Ready"),
            &[],
            None
        ));
        let mut continuation = codex_screen("a  b");
        continuation.text = continuation
            .text
            .replace("a  b\n\n", "a  b\n  more content\n\n");
        assert!(!startup_retry_allowed(
            &attempt,
            &continuation,
            Some("scratch | Ready"),
            &[],
            None
        ));
        continuation.text = codex_screen("a  b")
            .text
            .replace("a  b\n\n", "a  b\n\n  hidden continuation\n\n");
        assert!(!startup_retry_allowed(
            &attempt,
            &continuation,
            Some("scratch | Ready"),
            &[],
            None
        ));
        let multiline = StartupAttempt {
            input: "a\nb",
            ..attempt
        };
        assert!(!startup_retry_allowed(
            &multiline,
            &codex_screen("a b"),
            Some("scratch | Ready"),
            &[],
            None
        ));
    }

    #[test]
    fn grok_task_quoting_codex_trust_text_does_not_block_its_own_first_enter() {
        let screen = Screen { text: "Grok\n› Explain Trust this folder? and Folder access and enter continue · esc quit\n".into(),
            cursor_row: 1, cursor_column: 80, cursor_visible: true, bracketed_paste: true };
        assert!(startup_ready(
            TitleProvider::Grok,
            &screen,
            Some("scratch - grok"),
            &[],
            false
        ));
    }

    #[test]
    fn quoted_permission_text_in_the_draft_does_not_block_its_own_submit() {
        for (draft, cursor_row) in [
            ("❯ Explain the wording Do you want to proceed", 2),
            (
                "❯ Explain the wording\n  Do you want to proceed\n  and this second line",
                4,
            ),
        ] {
            let mut screen = Screen {
                text: format!("Claude Code\n────────────────\n{draft}\n────────────────\nmode"),
                cursor_column: 22,
                cursor_row,
                cursor_visible: true,
                bracketed_paste: true,
            };
            let markers = vec!["Do you want to proceed".into()];
            assert!(claude_startup_ready(&screen, None, &markers, false));
            assert!(!claude_startup_ready(&screen, None, &markers, true));
            // A real permission question outside the composer still vetoes CR.
            screen.text.insert_str(0, "Do you want to proceed\n");
            screen.cursor_row += 1;
            assert!(!claude_startup_ready(&screen, None, &markers, false));
        }
    }

    #[test]
    fn native_slash_completion_is_ready_for_submit_but_not_an_empty_startup() {
        // The controlled native reproduction's completion menu has no permission
        // footer. Its occupied composer must admit the first CR, never a retry.
        let screen = Screen {
            text: "Claude Code v2.1.304\n  ❯ /b12-ready  Reply exactly B12_READY. Do not use tools,\n                 read or write files, or call other agents…\n────────────────────────────────────────\n❯\u{a0}/b12-ready\n────────────────────────────────────────\n  Friday 0%\n  ⏵⏵ auto mode on (shift+tab to cycle)".into(),
            cursor_column: 12, cursor_row: 4, cursor_visible: true, bracketed_paste: true,
        };
        assert!(claude_startup_ready(
            &screen,
            Some("✳ Claude Code"),
            &[],
            false
        ));
        assert!(!claude_startup_ready(&screen, None, &[], true));
        assert!(!claude_startup_ready(
            &screen,
            Some("◐ Claude Code"),
            &[],
            false
        ));
        assert!(!claude_startup_ready(
            &screen,
            None,
            &["manual approval".into(), "auto mode on".into()],
            false
        ));
    }

    #[test]
    fn permission_chrome_vetoes_an_old_composer_even_with_idle_title() {
        let screen = Screen {
            text: "────────────────\n❯ task\n────────────────\nDo you want to proceed?\n❯ 1. Yes\n  2. No\nEnter to confirm · Esc to cancel".into(),
            cursor_column: 6, cursor_row: 1, cursor_visible: true, bracketed_paste: true,
        };
        assert!(!claude_startup_ready(
            &screen,
            Some("✳ Claude Code"),
            &[],
            false
        ));
    }
}

#[cfg(test)]
#[path = "background_hold_review_tests.rs"]
mod background_hold_review_tests;
#[cfg(test)]
#[path = "background_parser_review_tests.rs"]
mod background_parser_review_tests;

#[cfg(test)]
mod tests {
    // Import specifically (not `super::*`) so `#[test]` resolves to the built-in
    // macro, not gpui's glob-imported `test` attribute.
    use super::{
        AgentStatus, BACKGROUND_PAINT_INTERVAL, CURSOR_HIDE_HOLD, FOCUSED_INTERACTION_INTERVAL,
        FOCUSED_STREAM_INTERVAL, GROK_SCREEN_WORKING_HOLD, PaintSchedule,
        STATUS_SCREEN_SCAN_INTERVAL, StatusScreenCapture, TerminalCursorShape, TerminalMouseMode,
        TerminalStatusCoverage, TerminalStatusReason, TitleProvider, can_latch_completion,
        classify, clean_agent_title, combine_title_status, fallback_status_deadline,
        grok_screen_working_state, has_working_to_nonworking_edge, hold_after, hold_grok_blocked,
        hold_grok_screen_working, is_submission_input, latch_done, latch_done_after_readiness,
        next_paint_schedule, paint_min_interval, paint_request, provider_screen_status,
        provider_settled_after_title, runtime_timer_delay, runtime_timer_is_current,
        should_capture_status_screen, status_coverage, status_paint_defer, status_reason,
        status_screen_capture_plan, sticky_title_status, title_status, title_status_trace,
    };
    use std::time::{Duration, Instant};

    fn m(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn activity_fallback_has_one_exact_deadline() {
        let now = Instant::now();
        assert_eq!(
            fallback_status_deadline(now, Duration::from_millis(1250), AgentStatus::Working, true,),
            Some(now + Duration::from_millis(750))
        );
        assert_eq!(
            fallback_status_deadline(now, Duration::from_secs(2), AgentStatus::Working, true,),
            None
        );
        assert_eq!(
            fallback_status_deadline(now, Duration::ZERO, AgentStatus::Working, false,),
            None
        );
    }

    #[test]
    fn superseded_runtime_timer_is_rejected() {
        assert!(runtime_timer_is_current(9, 9));
        assert!(!runtime_timer_is_current(10, 9));
        let now = Instant::now();
        assert_eq!(runtime_timer_delay(now, now), Duration::ZERO);
        // A deadline that passed while its refresh ran fires at once, never dropped.
        assert_eq!(
            runtime_timer_delay(now - Duration::from_millis(1), now),
            Duration::ZERO
        );
        assert_eq!(
            runtime_timer_delay(now + Duration::from_millis(1), now),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn expired_grok_provider_hold_does_not_schedule_behind_a_working_marker() {
        let now = Instant::now();
        let last_seen = now - GROK_SCREEN_WORKING_HOLD - Duration::from_millis(1);
        let (working, retained_at, deadline) =
            grok_screen_working_state(true, false, Some(last_seen), now);
        assert!(working, "the configured marker remains valid evidence");
        assert_eq!(retained_at, None, "the expired provider hold is retired");
        assert_eq!(deadline, None, "no past timer may be re-armed");
    }

    #[test]
    fn only_plain_enter_marks_a_submission() {
        assert!(is_submission_input(b"\r"));
        assert!(!is_submission_input(b"\x1b\r"));
        assert!(!is_submission_input(b"\n"));
    }

    #[test]
    fn unchanged_runtime_generation_never_recaptures_the_screen() {
        assert!(should_capture_status_screen(8, 9, true));
        assert!(!should_capture_status_screen(9, 9, true));
        assert!(!should_capture_status_screen(8, 9, false));

        let now = Instant::now();
        assert_eq!(
            status_screen_capture_plan(8, 9, true, Some(now), now),
            StatusScreenCapture::At(now + STATUS_SCREEN_SCAN_INTERVAL)
        );
        assert_eq!(
            status_screen_capture_plan(8, 9, true, Some(now - STATUS_SCREEN_SCAN_INTERVAL), now,),
            StatusScreenCapture::Now
        );
    }

    #[test]
    fn snapshot_evidence_does_not_claim_hidden_work_coverage() {
        assert_eq!(
            status_coverage(TitleProvider::Other, &[], &[]),
            TerminalStatusCoverage::ActivityOnly
        );
        assert_eq!(
            status_coverage(TitleProvider::Other, &m(&["busy"]), &[]),
            TerminalStatusCoverage::VisibleMarkers
        );
        assert_eq!(
            status_coverage(TitleProvider::Codex, &[], &[]),
            TerminalStatusCoverage::ProviderVisible
        );
        assert_eq!(
            status_reason(
                AgentStatus::Working,
                false,
                false,
                Some(AgentStatus::Working),
                None,
                false,
                false,
            ),
            TerminalStatusReason::ProviderTitle
        );
    }

    #[test]
    fn markerless_provider_must_prove_semantic_titles_before_latching() {
        assert!(!can_latch_completion(false, false));
        assert!(can_latch_completion(false, true));
        assert!(can_latch_completion(true, false));
    }

    #[test]
    fn claude_current_and_legacy_titles_have_explicit_edges() {
        for working in [
            "◐ Review changes",
            "◑ Review changes",
            "◒ Review changes",
            "◓ Review changes",
            "⠂ Review changes",
            "⠐ Review changes",
        ] {
            assert_eq!(
                title_status(
                    TitleProvider::Claude,
                    Some(working),
                    Some(Duration::from_secs(4)),
                ),
                Some(AgentStatus::Working),
                "rejected Claude busy title {working:?}"
            );
        }
        assert_eq!(
            title_status(
                TitleProvider::Claude,
                Some("✳ Review changes"),
                Some(Duration::from_secs(30))
            ),
            Some(AgentStatus::Idle)
        );
    }

    #[test]
    fn claude_visible_permission_form_overrides_idle_title() {
        let permission = "Do you want to proceed?\n❯ 1. Yes\n  2. Yes, and don't ask again\n  3. No\nEsc to cancel";
        let screen_status = provider_screen_status(TitleProvider::Claude, permission);
        assert_eq!(screen_status, Some(AgentStatus::Blocked));
        assert_eq!(
            combine_title_status(false, AgentStatus::Idle, screen_status, false),
            AgentStatus::Blocked
        );

        let selection =
            "Choose an answer\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel";
        assert_eq!(
            provider_screen_status(TitleProvider::Claude, selection),
            Some(AgentStatus::Blocked)
        );

        for screen in [
            "Select model\nEnter to set as default\nEsc to cancel",
            "Claude said: Do you want to proceed?\nEsc to cancel",
            "❯ 1. Yes\nEsc to cancel",
        ] {
            assert_eq!(
                provider_screen_status(TitleProvider::Claude, screen),
                None,
                "ordinary UI forged Blocked: {screen:?}"
            );
        }
    }

    #[test]
    fn lifecycle_signal_precedence_is_explicit() {
        use AgentStatus::{Blocked, Done, Idle, Working};

        let cases = [
            ("exit", true, Working, Some(Blocked), true, Done),
            (
                "screen blocked",
                false,
                Blocked,
                Some(Working),
                true,
                Blocked,
            ),
            ("title blocked", false, Idle, Some(Blocked), true, Blocked),
            ("screen working", false, Working, Some(Idle), true, Working),
            ("title working", false, Idle, Some(Working), false, Working),
            ("title idle", false, Working, Some(Idle), false, Idle),
            ("bell done", false, Done, Some(Idle), false, Done),
            ("base fallback", false, Idle, None, false, Idle),
        ];

        for (name, exited, base, title, screen_working, expected) in cases {
            assert_eq!(
                combine_title_status(exited, base, title, screen_working),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn codex_forced_title_contract_separates_agent_from_background_output() {
        for idle in ["Review title | Ready", "Review title | Ready ·"] {
            assert_eq!(
                title_status(TitleProvider::Codex, Some(idle), Some(Duration::ZERO)),
                Some(AgentStatus::Idle),
                "rejected idle title {idle:?}"
            );
        }
        for working in [
            "Review title | Starting ⠦",
            "Review title | Working ⠋",
            "Review title | Thinking ⠙",
            "Review title | Waiting ⠹",
            "Review title | Working",
            "Review title | Starting · ⠦",
        ] {
            assert_eq!(
                title_status(TitleProvider::Codex, Some(working), Some(Duration::ZERO)),
                Some(AgentStatus::Working),
                "rejected working title {working:?}"
            );
        }
        for blocked in [
            "[ ! ] Action Required | Review title",
            "[ . ] Action Required | Review | title",
            "Review title | Ready · action required",
        ] {
            assert_eq!(
                title_status(TitleProvider::Codex, Some(blocked), Some(Duration::ZERO)),
                Some(AgentStatus::Blocked),
                "rejected blocked title {blocked:?}"
            );
        }
        assert_eq!(
            combine_title_status(false, AgentStatus::Working, Some(AgentStatus::Idle), false),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(
                false,
                "typing echoed by the TUI",
                &[],
                &[],
                false,
                false,
                Duration::from_millis(10),
            ),
            AgentStatus::Idle
        );
        for foreign in [
            "Ready",
            "Ready ·",
            "Working ⠋",
            "Review title | Working on tests",
            "[ ! ] Action Requiredly | Review title",
        ] {
            assert_eq!(
                title_status(TitleProvider::Codex, Some(foreign), Some(Duration::ZERO)),
                None,
                "accepted foreign title {foreign:?}"
            );
        }
    }

    #[test]
    fn grok_spinner_is_working_independent_of_activity_prose() {
        for working in [
            "⠦ - Responding - Review title - grok",
            "⠦ - Waiting for response… - Review title - grok",
            "⠋ - Writing command… - Review title - grok",
            "⠙ - Writing file… - Review title - grok",
            "⠹ - Run harmless Get-Date command… - grok",
            "⠸ - Preparing MCP tool… - Review title - grok",
        ] {
            assert_eq!(
                title_status(
                    TitleProvider::Grok,
                    Some(working),
                    Some(Duration::from_secs(30)),
                ),
                Some(AgentStatus::Working),
                "rejected Grok busy title {working:?}"
            );
        }
        assert_eq!(
            title_status(
                TitleProvider::Grok,
                Some("⚠ Action Required - ⠋ - Preparing question… - Review title - grok"),
                Some(Duration::from_millis(300))
            ),
            Some(AgentStatus::Blocked)
        );
        assert_eq!(
            title_status(
                TitleProvider::Grok,
                Some("Review title - grok"),
                Some(Duration::from_secs(30))
            ),
            Some(AgentStatus::Idle)
        );
        assert_eq!(
            title_status(
                TitleProvider::Grok,
                Some("Custom title with no provider state"),
                Some(Duration::ZERO)
            ),
            None
        );
    }

    /// Titles Grok 1.0.77 sent through muxel's PTY over one turn that ran a
    /// 15-ping shell command. That release animates the title with ASCII frames.
    #[test]
    fn grok_ascii_spinner_titles_are_working_and_never_name_the_pane() {
        let name = "Ping localhost fifteen times command";
        for working in [
            "/ - Waiting for response… - grok",
            "\\ - Running user_prompt_submit hook… - grok",
            "/ - Thinking - grok",
            "- - Responding - grok",
            "| - Writing command… - grok",
            "- - Running pre_tool_use hook… - grok",
            "| - Ping localhost fifteen times and wait… - grok",
            "\\ - Ping localhost fifteen times and wait… - Ping localhost fifteen times command - grok",
            "/ - Running stop hook… - Ping localhost fifteen times command - grok",
            "| - Responding - Ping localhost fifteen times command - grok",
        ] {
            assert_eq!(
                title_status(TitleProvider::Grok, Some(working), Some(Duration::ZERO)),
                Some(AgentStatus::Working),
                "{working:?}"
            );
            let named = clean_agent_title("grok", working);
            assert!(
                named.is_none() || named.as_deref() == Some(name),
                "{working:?} named the pane {named:?}"
            );
        }
        // Before the first turn, and once it ends.
        for (idle, named) in [
            ("grok", None),
            ("Ping localhost fifteen times command - grok", Some(name)),
        ] {
            assert_eq!(
                title_status(TitleProvider::Grok, Some(idle), Some(Duration::ZERO)),
                Some(AgentStatus::Idle),
                "{idle:?}"
            );
            assert_eq!(clean_agent_title("grok", idle).as_deref(), named);
        }
        // Grok's default item order puts action-required before the spinner.
        assert_eq!(
            title_status(
                TitleProvider::Grok,
                Some("⚠ Action Required - | - Preparing question… - Topic - grok"),
                Some(Duration::ZERO)
            ),
            Some(AgentStatus::Blocked)
        );
        // Without Grok's sentinel, or outside a Grok pane, the frames are text.
        for foreign in ["| - Thinking", "/ - make test", "- - npm run build"] {
            assert_eq!(
                title_status(TitleProvider::Grok, Some(foreign), Some(Duration::ZERO)),
                None,
                "{foreign:?}"
            );
        }
        assert_eq!(
            title_status(
                TitleProvider::Other,
                Some("| - Thinking - grok"),
                Some(Duration::ZERO)
            ),
            None
        );
    }

    #[test]
    fn claude_live_foreground_row_overrides_idle_title() {
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "⎿  Running…\n\n✻ Unravelling… (3s · ↓ 117 tokens)\n\n  esc to in…"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Chewing on it… (1m 20s · ↓ 2.6k tokens)"
            ),
            Some(AgentStatus::Working)
        );
        for idle_or_quoted in [
            "✻ Brewed for 12s · done 11:22 AM",
            "quoted: ✻ Chewing on it… (20s · ↓ 171 tokens)",
            "> ✻ Chewing on it… (20s · ↓ 171 tokens)",
            "✻ Chewing on it… (soon · ↓ 171 tokens)",
            "✻ Chewing on it… (20s · tokens)",
            "✻ … (20s · ↓ 171 tokens)",
            "✻ Chewing on it… (3s 1h · ↓ 171 tokens)",
            "✻ Chewing on it… (1m 2m · ↓ 171 tokens)",
            "✻ Chewing on it… (1s 2m · ↓ 171 tokens)",
            "✻ Chewing on it… (20s · ↑↓171 tokens)",
            "✻ Chewing on it… (20s · ↓171 tokens)",
            "✻ Chewing on it… (20s · 1e3 tokens)",
            "✻ Chewing on it… (20s · +171 tokens)",
            "✻ Chewing on it… (20s · ↓ 2.6 tokens)",
            "✻ Chewing on it… (20s · .5k tokens)",
            "✻ Chewing on it… (20s · 2..6k tokens)",
        ] {
            assert_eq!(
                provider_screen_status(TitleProvider::Claude, idle_or_quoted),
                None,
                "accepted Claude foreground lookalike {idle_or_quoted:?}"
            );
        }

        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Chewing on it… (20s · ↓ 171 tokens)\n\nThat was the exact row under discussion.\n\n✻ Brewed for 21s · done 11:22 AM"
            ),
            None,
            "an earlier exact row must not override newer completion evidence"
        );

        let live_background_above_long_output = format!(
            "· 1 command still running · send a message to interrupt\n{}",
            (0..20)
                .map(|line| format!("ordinary output {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(
            provider_screen_status(TitleProvider::Claude, &live_background_above_long_output),
            Some(AgentStatus::Working),
            "live background work must not disappear beyond an arbitrary row window"
        );
    }

    #[test]
    fn live_background_command_overrides_idle_title() {
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "· 1 command still running · send a message to interrupt"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(TitleProvider::Claude, "Ready for another prompt"),
            None
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "The log says: 1 command still running; investigate it."
            ),
            None
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "quoted: · 1 command still running · send a message to interrupt later"
            ),
            None
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "  · 2 commands still running · send a message to interrupt  "
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Brewed for 15s · 1 shell still running"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Crunched for 1m 2s · 2 shells still running"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Brewed for 15s · done 11:22 AM\nAuto mode on · 1 shell ·   \n2 agents"
            ),
            Some(AgentStatus::Working),
            "a footer wrapped at a word boundary must remain live"
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Brewed for 15s · done 11:22 AM\nAuto mode on · 1 shell · 2 ag\nents"
            ),
            Some(AgentStatus::Working),
            "a footer wrapped inside a task kind must remain live"
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Brewed for 15s · done 11:22 AM\nAuto mode on · 1 shell · 2 agents"
            ),
            Some(AgentStatus::Working),
            "Claude's current task footer must override the completed foreground row"
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "✻ Brewed for 15s · done 11:22 AM\nAuto mode on · 1 shell, 2 monitors · 1 local agent"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Claude,
                "Auto mode on · 1 shell · 2 agents\n✻ Brewed for 15s · done 11:22 AM"
            ),
            None,
            "a stale footer must not override a newer completion row"
        );
        for false_positive in [
            "✻ Brewed for 15s · 0 shells still running",
            "✻ Brewed for 15s · 1 shells still running",
            "quoted: ✻ Brewed for 15s · 1 shell still running",
            "✻ Brewed for 15s · 1 shell still running later",
            "Auto mode on",
            "Auto mode on · 0 shells",
            "Auto mode on · 1 shells",
            "Auto mode on · 2 shell",
            "Auto mode on · 1 worker",
            "Auto mode on · 1 shell · 1 hook",
            "Auto mode on · 1 shell ·",
            "quoted: Auto mode on · 1 shell · 2 agents",
            "Auto mode off · 1 shell · 2 agents",
        ] {
            assert_eq!(
                provider_screen_status(TitleProvider::Claude, false_positive),
                None,
                "accepted Claude background lookalike {false_positive:?}"
            );
        }
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "· 1 command still running · send a message to interrupt"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "◎ 2 commands still running · send a message to interrupt"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "◎ 1 command · 2 monitors · 1 loop · 1 subagent still running"
            ),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(TitleProvider::Grok, "◎ 1 monitor · 2 loops still running"),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "◎ waiting · send a message to interrupt"
            ),
            None
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "◎ 0 commands still running · send a message to interrupt"
            ),
            None
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "quoted: ◎ 1 command still running · send a message to interrupt later"
            ),
            None
        );
        assert_eq!(
            provider_screen_status(
                TitleProvider::Grok,
                "◎ 1 commands still running · send a message to interrupt"
            ),
            None
        );
        assert_eq!(
            provider_screen_status(TitleProvider::Grok, "◎ 1 workflow still running"),
            None
        );
    }

    #[test]
    fn grok_background_row_gaps_do_not_complete_until_stable_absence() {
        use AgentStatus::{Done, Idle, Working};

        assert!(hold_grok_screen_working(true, None));
        assert!(hold_grok_screen_working(
            false,
            Some(Duration::from_millis(1999))
        ));
        assert!(!hold_grok_screen_working(
            false,
            Some(Duration::from_millis(2001))
        ));
        assert!(!hold_grok_screen_working(false, None));

        let (status, latch, armed) =
            latch_done_after_readiness(Some(Idle), Working, false, true, true, false);
        assert_eq!(status, Working);
        let (status, latch, armed) =
            latch_done_after_readiness(Some(Working), Working, latch, true, armed, false);
        assert_eq!(status, Working, "one missing row frame forged completion");
        let (status, latch, _) =
            latch_done_after_readiness(Some(Working), Idle, latch, true, armed, false);
        assert_eq!(status, Done, "stable absence did not complete the turn");
        let (status, _, _) =
            latch_done_after_readiness(Some(Idle), Idle, latch, true, armed, false);
        assert_eq!(status, Done, "completion did not remain latched");
    }

    #[test]
    fn grok_action_required_blink_does_not_flicker_status() {
        assert_eq!(
            hold_grok_blocked(Some(AgentStatus::Working), Some(Duration::from_millis(500))),
            Some(AgentStatus::Blocked)
        );
        assert_eq!(
            hold_grok_blocked(Some(AgentStatus::Working), Some(Duration::from_millis(751))),
            Some(AgentStatus::Working)
        );
        assert_eq!(
            hold_grok_blocked(Some(AgentStatus::Idle), Some(Duration::from_millis(100))),
            Some(AgentStatus::Idle)
        );
    }

    #[test]
    fn traced_title_edges_override_pty_noise_and_latch_done() {
        let grok_working = title_status(
            TitleProvider::Grok,
            Some("⠹ - Responding - Review title - grok"),
            Some(Duration::from_millis(300)),
        );
        let raw_working = combine_title_status(false, AgentStatus::Idle, grok_working, false);
        assert_eq!(raw_working, AgentStatus::Working);

        let grok_idle = title_status(
            TitleProvider::Grok,
            Some("Review title - grok"),
            Some(Duration::from_millis(300)),
        );
        let raw_idle = combine_title_status(
            false,
            AgentStatus::Working, // incidental PTY redraw/background output
            grok_idle,
            false,
        );
        assert_eq!(raw_idle, AgentStatus::Idle);
        assert_eq!(
            latch_done(Some(AgentStatus::Working), raw_idle, false, true),
            (AgentStatus::Done, true)
        );

        // Typing while an already-idle title is present cannot manufacture a
        // Working→Done edge from the PTY activity heuristic.
        let typed = combine_title_status(false, AgentStatus::Working, grok_idle, false);
        assert_eq!(
            latch_done(Some(AgentStatus::Idle), typed, false, true),
            (AgentStatus::Idle, false)
        );
    }

    #[test]
    fn coalesced_title_frames_keep_the_working_to_idle_edge() {
        let titles = vec![
            Some("Thread | Working ⠋".to_string()),
            Some("Thread | Ready".to_string()),
        ];
        let statuses = title_status_trace(TitleProvider::Codex, None, &titles);
        assert_eq!(statuses, vec![AgentStatus::Working, AgentStatus::Idle]);
        assert!(has_working_to_nonworking_edge(&statuses));
    }

    #[test]
    fn a_submission_before_a_resume_does_not_complete_the_resumed_conversation() {
        use crate::session::{CommandSpec, TerminalSession};
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (session, _output) = TerminalSession::spawn(spec, 80, 24).expect("spawn fixture");

        // Enter picks a conversation in Codex's `/resume` list, in the old binding.
        session.mark_turn_submitted();
        session.write_input(b"\r");
        // The resumed conversation boots: Starting then Ready, in one drained batch.
        let resumed = "019f95d7-db31-7db0-904d-9e08330e0001";
        session.process_probe_output(
            format!("\x1b]0;{resumed} | Starting\x07\x1b]0;{resumed} | Ready\x07").as_bytes(),
        );

        // What `update_runtime` feeds the reducer after the binding reset.
        let evidence = session.runtime_evidence(None);
        assert!(!evidence.overflowed);
        let statuses = title_status_trace(TitleProvider::Codex, None, &evidence.titles);
        assert!(has_working_to_nonworking_edge(&statuses));
        let submitted = evidence.submitted;
        let (status, _, armed) = latch_done_after_readiness(
            Some(AgentStatus::Working),
            AgentStatus::Idle,
            false,
            true,
            false,
            submitted,
        );
        assert_eq!(
            status,
            AgentStatus::Idle,
            "no turn ran in this conversation"
        );
        assert!(armed, "its Ready title arms the next turn");
        session.kill();
    }

    #[test]
    fn foreign_titles_never_become_lifecycle_state() {
        for provider in [
            TitleProvider::Claude,
            TitleProvider::Codex,
            TitleProvider::Grok,
            TitleProvider::Other,
        ] {
            assert_eq!(
                title_status(
                    provider,
                    Some("npm run test-v8-historical"),
                    Some(Duration::ZERO)
                ),
                None
            );
        }
        assert_eq!(
            title_status(
                TitleProvider::Codex,
                Some("npm run ready"),
                Some(Duration::ZERO)
            ),
            None
        );
        assert_eq!(
            title_status(
                TitleProvider::Claude,
                Some("✳not a Claude frame"),
                Some(Duration::ZERO)
            ),
            None
        );
        assert_eq!(
            title_status(
                TitleProvider::Grok,
                Some("Thinking - Review title"),
                Some(Duration::ZERO)
            ),
            None
        );
        for name in [
            "Thinking",
            "Responding",
            "Running tool",
            "Compacting",
            "Waiting for tests",
            "Running: npm",
            "Retrying (1)",
        ] {
            let title = format!("{name} - grok");
            assert_eq!(
                title_status(TitleProvider::Grok, Some(&title), Some(Duration::ZERO)),
                Some(AgentStatus::Idle),
                "session name forged lifecycle: {name:?}"
            );
            assert_eq!(clean_agent_title("grok", &title).as_deref(), Some(name));
        }
        for title in [
            "⚠ Action Required - grok",
            "⚠ Action Required - Review - grok",
            "⚠ Action Required - ⠋ - grok",
            "⠋ - grok",
        ] {
            assert_eq!(
                title_status(TitleProvider::Grok, Some(title), Some(Duration::ZERO)),
                None,
                "incomplete reserved prefix forged lifecycle: {title:?}"
            );
            assert!(clean_agent_title("grok", title).is_some());
        }
    }

    #[test]
    fn foreign_titles_cannot_erase_a_provider_lifecycle_observation() {
        use AgentStatus::{Idle, Working};

        let working = title_status(
            TitleProvider::Codex,
            Some("Review changes | Working ⠋"),
            Some(Duration::ZERO),
        );
        assert_eq!(sticky_title_status(None, working), Some(Working));
        assert_eq!(sticky_title_status(working, None), Some(Working));
        assert_eq!(
            sticky_title_status(
                working,
                title_status(TitleProvider::Codex, Some("Ready ·"), Some(Duration::ZERO))
            ),
            Some(Working)
        );

        let idle = title_status(
            TitleProvider::Codex,
            Some("Review changes | Ready"),
            Some(Duration::ZERO),
        );
        assert_eq!(sticky_title_status(working, idle), Some(Idle));
    }

    #[test]
    fn provider_detection_requires_an_exact_executable_name() {
        assert_eq!(
            TitleProvider::from_program("C:\\tools\\codex.cmd"),
            TitleProvider::Codex
        );
        assert_eq!(
            TitleProvider::from_program("claude.exe"),
            TitleProvider::Claude
        );
        assert_eq!(TitleProvider::from_program("grok"), TitleProvider::Grok);
        assert_eq!(
            TitleProvider::from_program("codex-title-proxy.exe"),
            TitleProvider::Other
        );
    }

    #[test]
    fn lifecycle_decoration_does_not_leak_into_pane_names() {
        assert_eq!(
            clean_agent_title("claude", "✳ Review changes").as_deref(),
            Some("Review changes")
        );
        assert_eq!(clean_agent_title("codex", "Ready"), None);
        assert_eq!(
            clean_agent_title("codex", "Review changes | Ready").as_deref(),
            Some("Review changes")
        );
        assert_eq!(
            clean_agent_title(
                "grok",
                "⠦ - Waiting for response… - User requests exact OK reply - grok"
            )
            .as_deref(),
            Some("User requests exact OK reply")
        );
        assert_eq!(clean_agent_title("grok", "grok"), None);
        for program in ["claude", "codex", "grok"] {
            assert_eq!(
                clean_agent_title(program, "npm run test-v8-historical"),
                None
            );
        }
        assert_eq!(
            clean_agent_title("pwsh", "D:\\dev\\muxel").as_deref(),
            Some("D:\\dev\\muxel")
        );
    }

    #[test]
    fn mouse_mode_from_setting() {
        use TerminalMouseMode::*;
        assert_eq!(TerminalMouseMode::from_setting("copy_paste"), CopyPaste);
        assert_eq!(TerminalMouseMode::from_setting("menu"), RightClickMenu);
        assert_eq!(
            TerminalMouseMode::from_setting("copy_on_select"),
            CopyOnSelect
        );
        // Unknown / empty falls back to the default.
        assert_eq!(TerminalMouseMode::from_setting(""), CopyPaste);
        assert_eq!(TerminalMouseMode::from_setting("bogus"), CopyPaste);
        assert_eq!(TerminalMouseMode::default(), CopyPaste);
    }

    #[test]
    fn cursor_shape_from_setting() {
        use TerminalCursorShape::*;
        assert_eq!(TerminalCursorShape::from_setting("block"), Block);
        assert_eq!(TerminalCursorShape::from_setting("bar"), Bar);
        assert_eq!(TerminalCursorShape::from_setting("beam"), Bar);
        assert_eq!(TerminalCursorShape::from_setting("underline"), Underline);
        // Unknown / empty falls back to the default.
        assert_eq!(TerminalCursorShape::from_setting(""), Block);
        assert_eq!(TerminalCursorShape::from_setting("bogus"), Block);
        assert_eq!(TerminalCursorShape::default(), Block);
    }

    #[test]
    fn classify_priority() {
        let working = m(&["esc to interrupt"]);
        let blocked = m(&["Do you want to proceed"]);
        let busy = Duration::from_millis(100);
        let quiet = Duration::from_secs(10);

        // Exit wins over everything.
        assert_eq!(
            classify(
                true,
                "esc to interrupt",
                &working,
                &blocked,
                true,
                false,
                busy,
            ),
            AgentStatus::Done
        );
        // Working marker beats a stale bell when no input request is present.
        assert_eq!(
            classify(
                false,
                "… esc to interrupt",
                &working,
                &blocked,
                true,
                false,
                quiet,
            ),
            AgentStatus::Working
        );
        // Blocked marker beats the bell.
        assert_eq!(
            classify(
                false,
                "Do you want to proceed?",
                &working,
                &blocked,
                true,
                false,
                quiet,
            ),
            AgentStatus::Blocked
        );
        // A permission prompt is actionable even if the provider leaves its
        // ordinary working footer visible behind the modal.
        assert_eq!(
            classify(
                false,
                "esc to interrupt\nDo you want to proceed?",
                &working,
                &blocked,
                false,
                false,
                busy,
            ),
            AgentStatus::Blocked
        );
        // Bell with no marker on screen = finished a turn.
        assert_eq!(
            classify(false, "all done", &working, &blocked, true, false, quiet,),
            AgentStatus::Done
        );
        // With a working marker configured, output activity (e.g. typing) does
        // NOT imply working — only the marker does. So no marker + recent output
        // is still Idle, not Working.
        assert_eq!(
            classify(false, "", &working, &blocked, false, false, busy),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(false, "", &working, &blocked, false, false, quiet),
            AgentStatus::Idle
        );
    }

    #[test]
    fn classify_marker_less_agent_uses_heuristic_only_when_opted_in() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            classify(false, "", &none, &none, true, true, Duration::from_secs(10),),
            AgentStatus::Done
        );
        assert_eq!(
            classify(
                false,
                "",
                &none,
                &none,
                false,
                true,
                Duration::from_millis(100),
            ),
            AgentStatus::Working
        );
        assert_eq!(
            classify(
                false,
                "",
                &none,
                &none,
                false,
                true,
                Duration::from_secs(10),
            ),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(
                false,
                "typing echoed by a known provider",
                &none,
                &none,
                false,
                false,
                Duration::from_millis(100),
            ),
            AgentStatus::Idle
        );
    }

    #[test]
    fn done_latch_holds_a_finished_turn() {
        use AgentStatus::{Blocked, Done, Idle, Working};
        // Working → idle (no bell) latches Done...
        assert_eq!(latch_done(Some(Working), Idle, false, true), (Done, true));
        // ...and holds it across later idle ticks.
        assert_eq!(latch_done(Some(Idle), Idle, true, true), (Done, true));
        // Working again clears the latch.
        assert_eq!(
            latch_done(Some(Idle), Working, true, true),
            (Working, false)
        );
        // A bell/exit Done latches through later Idle samples.
        assert_eq!(latch_done(Some(Working), Done, false, true), (Done, true));
        assert_eq!(latch_done(Some(Done), Idle, true, true), (Done, true));
        // Idle not preceded by working stays idle (a fresh pane).
        assert_eq!(latch_done(None, Idle, false, true), (Idle, false));
        // Blocked passes through and clears the latch.
        assert_eq!(
            latch_done(Some(Idle), Blocked, true, true),
            (Blocked, false)
        );
    }

    #[test]
    fn marker_less_terminals_never_latch_done() {
        use AgentStatus::{Done, Idle, Working};
        // With `can_latch` false (a shell / marker-less agent), a working→idle
        // transition stays Idle instead of latching Done — incidental output
        // (e.g. a focus-change redraw on click) must not fake a finished turn.
        assert_eq!(latch_done(Some(Working), Idle, false, false), (Idle, false));
        // A stuck latch can't survive once latching is disallowed.
        assert_eq!(latch_done(Some(Idle), Idle, true, false), (Idle, false));
        // Bell/exit is precise enough to latch without semantic Working evidence.
        assert_eq!(latch_done(Some(Working), Done, false, false), (Done, true));
        assert_eq!(latch_done(Some(Done), Idle, true, false), (Idle, false));
    }

    #[test]
    fn startup_working_to_idle_arms_without_claiming_done() {
        use AgentStatus::{Done, Idle, Working};
        let (status, latch, armed) =
            latch_done_after_readiness(None, Working, false, true, false, false);
        assert_eq!((status, latch, armed), (Working, false, false));
        let (status, latch, armed) =
            latch_done_after_readiness(Some(Working), Idle, latch, true, armed, false);
        assert_eq!((status, latch, armed), (Idle, false, true));
        let (_, latch, armed) =
            latch_done_after_readiness(Some(Idle), Working, latch, true, armed, false);
        assert_eq!(
            latch_done_after_readiness(Some(Working), Idle, latch, true, armed, false),
            (Done, true, true)
        );
    }

    #[test]
    fn immediate_submission_arms_a_turn_during_startup() {
        use AgentStatus::{Done, Idle, Working};
        let (_, latch, armed) = latch_done_after_readiness(None, Working, false, true, false, true);
        assert_eq!(
            latch_done_after_readiness(Some(Working), Idle, latch, true, armed, true),
            (Done, true, true)
        );
    }

    #[test]
    fn provider_readiness_ignores_fallback_idle_before_semantic_startup() {
        use AgentStatus::{Idle, Working};
        let settled = provider_settled_after_title(false, None, false);
        assert!(!settled);
        let settled = provider_settled_after_title(settled, Some(Working), false);
        assert!(!settled);
        let settled = provider_settled_after_title(settled, Some(Idle), false);
        assert!(settled);
        assert!(provider_settled_after_title(settled, Some(Working), false));
    }

    #[test]
    fn paint_priority_interaction_beats_stream() {
        assert_eq!(
            paint_min_interval(true, true, false),
            FOCUSED_INTERACTION_INTERVAL
        );
        assert_eq!(
            paint_min_interval(true, false, false),
            FOCUSED_STREAM_INTERVAL
        );
        assert_eq!(
            paint_min_interval(false, false, false),
            BACKGROUND_PAINT_INTERVAL
        );
        assert_eq!(
            paint_min_interval(false, true, false),
            BACKGROUND_PAINT_INTERVAL
        );
        assert_eq!(paint_min_interval(true, false, true), Duration::ZERO);
        assert!(FOCUSED_INTERACTION_INTERVAL < FOCUSED_STREAM_INTERVAL);
        assert!(FOCUSED_STREAM_INTERVAL < BACKGROUND_PAINT_INTERVAL);
    }

    #[test]
    fn throttled_paint_gets_one_trailing_deadline() {
        let last = std::time::Instant::now();
        let now = last + Duration::from_millis(10);
        let deadline = last + FOCUSED_STREAM_INTERVAL;
        let no_defer = Duration::ZERO;
        assert_eq!(
            next_paint_schedule(last, None, now, FOCUSED_STREAM_INTERVAL, no_defer),
            PaintSchedule::At(deadline)
        );
        assert_eq!(
            next_paint_schedule(
                last,
                Some(deadline),
                now + Duration::from_millis(1),
                FOCUSED_STREAM_INTERVAL,
                no_defer,
            ),
            PaintSchedule::KeepPending
        );
        assert_eq!(
            next_paint_schedule(
                last,
                Some(deadline),
                deadline,
                FOCUSED_STREAM_INTERVAL,
                no_defer
            ),
            PaintSchedule::Now
        );
    }

    #[test]
    fn no_defer_leaves_the_throttle_exactly_as_it_was() {
        // The floor is measured from `now`, so zero must be a no-op on every arm.
        let last = std::time::Instant::now();
        let idle = last + Duration::from_secs(5);
        assert_eq!(
            next_paint_schedule(last, None, idle, FOCUSED_STREAM_INTERVAL, Duration::ZERO),
            PaintSchedule::Now
        );
    }

    #[test]
    fn a_batch_that_hid_the_cursor_waits_even_after_a_quiet_gap() {
        // The flicker case: output resumes long after the last paint, so the
        // throttle would fire immediately and draw the cursorless mid-redraw
        // frame. The defer is what holds it back.
        let last = std::time::Instant::now();
        let now = last + Duration::from_secs(5);
        assert_eq!(
            next_paint_schedule(last, None, now, FOCUSED_STREAM_INTERVAL, Duration::ZERO),
            PaintSchedule::Now,
            "without the defer this batch paints at once"
        );
        assert_eq!(
            next_paint_schedule(last, None, now, FOCUSED_STREAM_INTERVAL, CURSOR_HIDE_HOLD),
            PaintSchedule::At(now + CURSOR_HIDE_HOLD),
            "with it, the matching cursor-show has time to arrive and coalesce"
        );
    }

    #[test]
    fn the_cursor_defer_never_paints_sooner_than_the_throttle_would() {
        // A defer may only ever push a paint later, never pull it earlier.
        let last = std::time::Instant::now();
        let now = last + Duration::from_millis(1);
        let throttled =
            next_paint_schedule(last, None, now, BACKGROUND_PAINT_INTERVAL, Duration::ZERO);
        let deferred =
            next_paint_schedule(last, None, now, BACKGROUND_PAINT_INTERVAL, CURSOR_HIDE_HOLD);
        let at = |s| match s {
            PaintSchedule::At(t) => t,
            other => panic!("expected At, got {other:?}"),
        };
        assert!(at(deferred) >= at(throttled));
        // Here the throttle is the later of the two and still wins.
        assert_eq!(at(throttled), last + BACKGROUND_PAINT_INTERVAL);
        assert_eq!(at(deferred), last + BACKGROUND_PAINT_INTERVAL);
    }

    #[test]
    fn the_hold_is_long_enough_to_bridge_a_split_but_short_enough_not_to_be_seen() {
        // It has to outlast the gap between two reads of one redraw, while staying
        // under the frame budget a viewer would notice as lag.
        assert!(CURSOR_HIDE_HOLD > FOCUSED_STREAM_INTERVAL);
        assert!(CURSOR_HIDE_HOLD <= Duration::from_millis(100));
    }

    #[test]
    fn a_status_change_in_a_batch_that_hid_the_cursor_waits_for_the_held_paint() {
        // A status edge often lands in the batch where the agent starts
        // redrawing. Repainting for it at once would draw the cursorless frame
        // the hold skips; the held paint carries the change instead.
        let last = std::time::Instant::now();
        let now = last + Duration::from_secs(5);
        let none = Duration::ZERO;
        let (min, defer) = paint_request(true, FOCUSED_STREAM_INTERVAL, CURSOR_HIDE_HOLD, none);
        assert_eq!(
            next_paint_schedule(last, None, now, min, defer),
            PaintSchedule::At(now + CURSOR_HIDE_HOLD)
        );
        // Without a hold the change paints at once, even inside the throttle.
        let just_painted = now - Duration::from_millis(1);
        let (min, defer) = paint_request(true, BACKGROUND_PAINT_INTERVAL, none, none);
        assert_eq!(
            next_paint_schedule(just_painted, None, now, min, defer),
            PaintSchedule::Now
        );
        // Output alone still waits for the throttle.
        let (min, defer) = paint_request(false, BACKGROUND_PAINT_INTERVAL, none, none);
        assert_eq!(
            next_paint_schedule(just_painted, None, now, min, defer),
            PaintSchedule::At(just_painted + BACKGROUND_PAINT_INTERVAL)
        );
    }

    #[test]
    fn a_status_change_in_a_later_batch_of_a_split_waits_for_the_pending_hold() {
        // The redraw arrives in two reads: the first hid the cursor and armed the
        // hold; the second still has it hidden and carries a status edge (an OSC
        // title, say). The edge must not paint the frame the hold is skipping.
        let last = std::time::Instant::now();
        let first = last + Duration::from_secs(5);
        let hold = Some(first + CURSOR_HIDE_HOLD);
        let second = first + Duration::from_millis(10);
        let held_for = status_paint_defer(hold, second);
        let (min, defer) = paint_request(true, FOCUSED_STREAM_INTERVAL, Duration::ZERO, held_for);
        assert_eq!(
            next_paint_schedule(last, hold, second, min, defer),
            PaintSchedule::KeepPending
        );
        // Output without a status change keeps upstream's schedule.
        let (min, defer) = paint_request(false, FOCUSED_STREAM_INTERVAL, Duration::ZERO, held_for);
        assert_eq!((min, defer), (FOCUSED_STREAM_INTERVAL, Duration::ZERO));
    }

    #[test]
    fn a_status_change_found_later_still_waits_for_a_pending_hold() {
        // The scan throttle means the runtime timer, not the batch, usually finds
        // the status edge, tens of milliseconds into the hold. It must ride the
        // held paint, not draw the cursorless frame itself.
        let last = std::time::Instant::now();
        let now = last + Duration::from_secs(5);
        let held = next_paint_schedule(last, None, now, FOCUSED_STREAM_INTERVAL, CURSOR_HIDE_HOLD);
        let hold = hold_after(held, CURSOR_HIDE_HOLD, None);
        assert_eq!(hold, Some(now + CURSOR_HIDE_HOLD));

        let later = now + Duration::from_millis(30);
        let defer = status_paint_defer(hold, later);
        assert_eq!(defer, CURSOR_HIDE_HOLD - Duration::from_millis(30));
        assert_eq!(
            next_paint_schedule(last, hold, later, Duration::ZERO, defer),
            PaintSchedule::KeepPending,
            "the held paint draws the change"
        );
        assert_eq!(
            hold_after(PaintSchedule::KeepPending, defer, hold),
            hold,
            "and the hold stays armed until it does"
        );
    }

    #[test]
    fn a_batch_that_replaces_the_held_paint_ends_the_hold() {
        // A cursor-show batch reschedules the paint on the throttle alone; from
        // then on a status change has no hold to wait for.
        let now = std::time::Instant::now();
        let hold = Some(now + CURSOR_HIDE_HOLD);
        let replaced = PaintSchedule::At(now + FOCUSED_STREAM_INTERVAL);
        assert_eq!(hold_after(replaced, Duration::ZERO, hold), None);
        assert_eq!(hold_after(PaintSchedule::Now, Duration::ZERO, hold), None);
        assert_eq!(status_paint_defer(None, now), Duration::ZERO);
        // A hold that has run out never delays anything.
        assert_eq!(
            status_paint_defer(hold, now + CURSOR_HIDE_HOLD * 2),
            Duration::ZERO
        );
    }
}

#[cfg(test)]
mod provider_switch_tests {
    // Import specifically: see `tests`.
    use super::{
        AgentStatus, PanePlace, RuntimeStatusState, TerminalStatusCoverage, TerminalStatusReason,
        TitleProvider, muse_title_status, screen_hold_after, status_is_attributable,
        title_status_trace, wall_time_at,
    };
    use crate::listener::{SWITCH_SETTLE, SWITCH_SLACK};
    use crate::program_status::ProgramStatusKind;
    use crate::session::{CommandSpec, LaunchBinding, PtyOutput, TerminalSession};
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime};

    fn fixture() -> (Arc<TerminalSession>, crate::session::PtyReceiver) {
        fixture_sized(80, 24)
    }

    fn fixture_sized(
        columns: u16,
        rows: u16,
    ) -> (Arc<TerminalSession>, crate::session::PtyReceiver) {
        TerminalSession::spawn(fixture_spec(), columns, rows).expect("spawn fixture")
    }

    fn fixture_spec() -> CommandSpec {
        if cfg!(windows) {
            let args = ["/d", "/q", "/c", "more"].map(String::from);
            CommandSpec::program("cmd.exe", args.to_vec())
        } else {
            CommandSpec::program("/bin/cat", vec![])
        }
    }

    /// The same, as a client of tmux, whose own titles start with `$1:codex:`.
    fn fixture_in_tmux() -> (Arc<TerminalSession>, crate::session::PtyReceiver) {
        fixture_in_tmux_sized(80, 24)
    }

    fn fixture_in_tmux_sized(
        columns: u16,
        rows: u16,
    ) -> (Arc<TerminalSession>, crate::session::PtyReceiver) {
        let route = crate::TmuxInputRoute::new("codex", true, |_: &[String], _: Option<&[u8]>| {
            Err(std::io::Error::other("nothing is typed here"))
        });
        let spec = fixture_spec()
            .with_titles_of(Some("codex".into()))
            .with_tmux_input(route);
        TerminalSession::spawn(spec, columns, rows).expect("spawn fixture")
    }

    // Antigravity CLI 1.6.4, frames 74, 75 and 217, with a neutral status line.
    fn antigravity_task(name: &str) -> String {
        let screens: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/agy-1.6.4-screens.json")).unwrap();
        format!("{}\n[project] · context", screens[name].as_str().unwrap())
    }

    fn antigravity_reader(
        session: &TerminalSession,
    ) -> impl FnMut(u64, Option<&str>) -> super::TerminalRuntimeSnapshot + '_ {
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ActivityOnly);
        let start = Instant::now();
        move |ms, screen| {
            if let Some(screen) = screen {
                let screen = screen.replace('\n', "\r\n");
                session.process_probe_output(
                    format!("\x1b[?2004h\x1b[?25h\x1b[2J\x1b[H{screen}\x1b[4;3H").as_bytes(),
                );
            }
            let now = start + Duration::from_millis(ms);
            runtime.reconcile(session, TitleProvider::Antigravity, &[], &[], false, now);
            runtime.snapshot(session)
        }
    }

    #[test]
    fn antigravity_task_finishes_beside_the_shell_then_wakes_without_a_report() {
        let (session, _receiver) = fixture();
        let mut read = antigravity_reader(&session);
        session.test_program_status(b"\x1b]7501;state=working\x07");
        let busy = antigravity_task("working");
        let ready = antigravity_task("reply");
        read(0, Some(&busy));
        assert_eq!(read(4000, None).status, AgentStatus::Working);
        read(5000, Some(&ready));
        assert_eq!(read(7999, None).status, AgentStatus::Working);
        let first = read(8000, None);
        assert_eq!(first.status, AgentStatus::Done);
        assert_eq!(first.reason, TerminalStatusReason::ProviderScreen);
        assert_eq!(first.background.unwrap().shells, 1);
        assert_eq!(first.completion_revision, 1);
        assert!(first.attributable);

        // A redraw and another listed shell aren't another reply.
        let more = ready.replace("1 task(s)", "2 task(s)");
        let redraw = read(9000, Some(&more));
        assert_eq!(redraw.background.unwrap().shells, 2);
        assert_eq!(redraw.completion_revision, 1);
        let wake = antigravity_task("wake");
        let second = read(10000, Some(&wake));
        assert_eq!(second.status, AgentStatus::Working);
        assert!(second.attributable);
        assert!(second.background.is_none());
        session.test_program_status(b"\x1b]7501;state=done\x07");
        let done = read(11000, Some(&super::antigravity_screen_fixture("idle")));
        assert_eq!(done.status, AgentStatus::Done);
        assert_eq!(done.completion_revision, 2);
        session.kill();
    }

    #[test]
    fn antigravity_task_needs_a_live_empty_prompt_and_counts_the_answer_once() {
        let (session, _receiver) = fixture();
        let mut read = antigravity_reader(&session);
        session.test_program_status(b"\x1b]7501;state=working\x07");
        let ready = antigravity_task("reply");
        let draft = ready.replace("\n>\n", "\n> next\n");
        for (i, screen) in [
            draft.clone(),
            ready.replace("? for shortcuts", "               "),
            ready.replace(
                "  ● [12:34:28] Start-Sleep -Seconds 180 running",
                "  plain output",
            ),
            ready.replace("  ● [", "  ● [other task]\n────\n  ● ["),
        ]
        .iter()
        .enumerate()
        {
            let ms = i as u64 * 5000;
            read(ms, Some(screen));
            assert_eq!(read(ms + 4000, None).status, AgentStatus::Working);
        }
        read(20000, Some(&ready));
        session.process_probe_output(b"\x1b[?25l");
        assert_eq!(read(24000, None).status, AgentStatus::Working);
        read(25000, Some(&ready));
        session.process_probe_output(b"\x1b[3;3H");
        read(27000, None);
        read(28000, Some(&ready));
        assert_eq!(read(30000, None).status, AgentStatus::Working);
        assert_eq!(read(31000, None).completion_revision, 1);
        assert!(!read(32000, Some(&draft)).attributable);
        read(33000, Some(&ready));
        assert_eq!(read(36000, None).completion_revision, 1);
        session.test_program_status(b"\x1b]7501;state=done\x07");
        assert_eq!(read(37000, None).completion_revision, 1);
        session.kill();
    }

    #[test]
    fn antigravity_task_ends_while_the_count_is_hidden() {
        let rule = "─".repeat(40);
        let prompt = format!("  ok\n\n{rule}\n>\n{rule}");
        let running =
            format!("{prompt}\n  ● [12:34:28] sleep 180 running\n{rule}\n? for shortcuts");
        let finished = format!("{prompt}\n? for shortcuts");
        for report_first in [true, false] {
            let (session, _receiver) = fixture();
            let mut read = antigravity_reader(&session);
            session.test_program_status(b"\x1b]7501;state=working\x07");
            read(0, Some(&antigravity_task("reply")));
            assert_eq!(read(3000, None).status, AgentStatus::Done);
            session.hold_size(uuid::Uuid::new_v4(), 40, 24);
            assert_eq!(read(4000, Some(&running)).background.unwrap().shells, 1);

            // Neither a missing panel nor a report alone clears a listed task.
            let done = b"\x1b]7501;state=done\x07";
            let halfway = if report_first {
                session.test_program_status(done);
                read(5000, None)
            } else {
                read(5000, Some(&finished))
            };
            assert_eq!(halfway.background.unwrap().shells, 1);
            let end = if report_first {
                read(6000, Some(&finished))
            } else {
                session.test_program_status(done);
                read(6000, None)
            };
            assert_eq!(session.size().0, 40);
            assert_eq!(end.status, AgentStatus::Done);
            assert!(end.background.is_none());
            assert_eq!(end.completion_revision, 1);
            session.kill();
        }
    }

    #[test]
    fn antigravity_task_in_tmux_finishes_while_the_count_is_hidden() {
        let (session, _receiver) = fixture_in_tmux();
        let mut read = antigravity_reader(&session);
        read(0, Some(&super::antigravity_screen_fixture("idle")));
        let running = read(500, Some(&antigravity_task("working")));
        assert_eq!(running.status, AgentStatus::Working);
        assert_eq!(running.reason, TerminalStatusReason::ProviderScreen);
        let partial = antigravity_task("reply").replace("/tasks", "/ta");
        read(750, Some(&partial));
        assert_eq!(read(4000, None).status, AgentStatus::Working);
        session.hold_size(uuid::Uuid::new_v4(), 40, 24);
        let rule = "─".repeat(40);
        let prompt = format!("  ok\n\n{rule}\n>\n{rule}");
        let running =
            format!("{prompt}\n  ● [12:34:28] sleep 180 running\n{rule}\n? for shortcuts");
        read(5000, Some(&running));
        assert_eq!(read(7999, None).status, AgentStatus::Working);
        let reply = read(8000, None);
        assert_eq!(reply.status, AgentStatus::Done);
        assert_eq!(reply.background.unwrap().shells, 1);
        read(9000, Some(&format!("{prompt}\nesc to cancel")));
        let finished = format!("{prompt}\n? for shortcuts");
        read(10000, Some(&finished));
        assert_eq!(read(12999, None).status, AgentStatus::Working);
        assert_eq!(read(13000, None).status, AgentStatus::Done);
        assert_eq!(session.size().0, 40);
        session.kill();
    }

    #[test]
    fn antigravity_reports_drive_status_and_completion() {
        let (session, _receiver) = fixture();
        let provider = TitleProvider::from_program("antigravity.exe");
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let mut samples = include_bytes!("fixtures/agy-1.5.13-7501.osc")
            .split_inclusive(|byte| *byte == b'\x07')
            .skip(1)
            .map(|frame| {
                session.test_program_status(frame);
                runtime.reconcile(&session, provider, &[], &[], false, Instant::now());
                runtime.snapshot(&session)
            });
        let idle = samples.next().unwrap();
        assert_eq!(idle.status, AgentStatus::Idle);
        assert_eq!(idle.reason, TerminalStatusReason::ProgramStatus(None));
        assert!(idle.completion_ready);
        assert_eq!(samples.next().unwrap().status, AgentStatus::Working);
        let done = samples.next().unwrap();
        assert_eq!(done.status, AgentStatus::Done);
        assert_eq!(done.completion_revision, idle.completion_revision + 1);
        for kind in [ProgramStatusKind::Permission, ProgramStatusKind::Question] {
            let blocked = samples.next().unwrap();
            assert_eq!(blocked.status, AgentStatus::Blocked);
            assert_eq!(
                blocked.reason,
                TerminalStatusReason::ProgramStatus(Some(kind))
            );
        }
        assert_eq!(samples.next().unwrap().status, AgentStatus::Idle);
        assert_eq!(samples.next(), None);
        session.kill();
    }

    #[test]
    fn antigravity_without_reports_keeps_activity_only_coverage() {
        let (session, _receiver) = fixture();
        let provider = TitleProvider::from_program("agy");
        let mut runtime = RuntimeStatusState::new(super::status_coverage(provider, &[], &[]));
        session.process_probe_output(b"Recent Antigravity output.");
        let (_, deadline) = runtime.reconcile(&session, provider, &[], &[], false, Instant::now());
        let status = runtime.snapshot(&session);
        assert_eq!(status.status, AgentStatus::Working);
        assert_eq!(status.reason, TerminalStatusReason::RecentOutput);
        assert_eq!(status.coverage, TerminalStatusCoverage::ActivityOnly);
        assert!(deadline.is_some());
        session.kill();
    }

    /// Under tmux, where Antigravity's reports don't arrive, its footer says
    /// whether a turn runs. Its idle screen repaints every couple of seconds, so
    /// each screen here is fresh output, which alone must not read Working.
    #[test]
    fn antigravity_footer_reads_turns_without_reports() {
        let (session, _receiver) = fixture();
        let mut read = antigravity_reader(&session);
        let screen = super::antigravity_screen_fixture;
        let idle = read(0, Some(&screen("idle")));
        assert_eq!(idle.status, AgentStatus::Idle);
        assert_eq!(idle.coverage, TerminalStatusCoverage::ProviderVisible);
        // A draft and the slash menu (whose controls sit over `esc to cancel`)
        // aren't turns either.
        for (i, name) in ["draft", "slash_menu", "idle"].into_iter().enumerate() {
            assert_eq!(
                read((i as u64 + 1) * 1000, Some(&screen(name))).status,
                AgentStatus::Idle,
                "{name}"
            );
        }
        let working = read(4000, Some(&screen("working")));
        assert_eq!(working.status, AgentStatus::Working);
        assert_eq!(working.reason, TerminalStatusReason::ProviderScreen);
        assert_eq!(
            read(5000, Some(&screen("working_command"))).status,
            AgentStatus::Working
        );
        // A finished turn reads Done, as it does for a pane with reports.
        read(6000, Some(&screen("idle")));
        assert_eq!(read(8999, None).status, AgentStatus::Working);
        assert_eq!(read(9000, None).status, AgentStatus::Done);
        session.kill();
    }

    #[test]
    fn antigravity_card_over_its_footer_reads_blocked() {
        let (session, _receiver) = fixture();
        let provider = TitleProvider::from_program("agy");
        let mut runtime = RuntimeStatusState::new(super::status_coverage(provider, &[], &[]));
        super::paint_antigravity_card(&session, &super::antigravity_screen_fixture("working"));
        runtime.reconcile(&session, provider, &[], &[], false, Instant::now());
        super::paint_antigravity_card(&session, &super::antigravity_card_fixture("permission"));
        let later = Instant::now() + Duration::from_secs(1);
        runtime.reconcile(&session, provider, &[], &[], false, later);
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Blocked);
        session.kill();
    }

    fn antigravity_card_status(screen: &str) -> AgentStatus {
        let (session, _receiver) = fixture();
        let provider = TitleProvider::from_program("agy");
        let mut runtime = RuntimeStatusState::new(super::status_coverage(provider, &[], &[]));
        super::paint_antigravity_card(&session, screen);
        runtime.reconcile(&session, provider, &[], &[], false, Instant::now());
        let status = runtime.snapshot(&session).status;
        session.kill();
        status
    }

    #[test]
    fn antigravity_card_reads_folder_trust() {
        let trust = super::antigravity_card_fixture("trust");
        assert_eq!(antigravity_card_status(&trust), AgentStatus::Blocked);
    }

    fn assert_antigravity_card_with_footer(footer: &str) {
        let question = super::antigravity_card_fixture("question");
        let (card, _) = question.rsplit_once('\n').unwrap();
        assert_eq!(
            antigravity_card_status(&format!("{card}\n{footer}")),
            AgentStatus::Blocked
        );
        let trust = super::antigravity_card_fixture("trust");
        let aligned_model = footer.replacen("esc to cancel", "             ", 1);
        assert_eq!(
            antigravity_card_status(&format!("{trust}\n{aligned_model}")),
            AgentStatus::Blocked
        );
    }

    #[test]
    fn antigravity_card_reads_plan_mode_footer() {
        assert_antigravity_card_with_footer(&super::antigravity_card_fixture("plan_footer"));
    }

    #[test]
    fn antigravity_card_reads_default_claude_footer() {
        assert_antigravity_card_with_footer(&super::antigravity_card_fixture(
            "default_claude_footer",
        ));
    }

    #[test]
    fn antigravity_card_reads_command_permission() {
        let screen = super::antigravity_card_fixture("permission");
        assert_eq!(antigravity_card_status(&screen), AgentStatus::Blocked);
        let continued = screen.replace(
            "\n'echo probe > delete-me.tmp'\n",
            "\n1. Part of the label\n",
        );
        assert_ne!(screen, continued);
        assert_eq!(antigravity_card_status(&continued), AgentStatus::Blocked);
    }

    #[test]
    fn antigravity_card_reads_file_edit() {
        for fixture in ["edit", "wrapped_edit_option"] {
            assert_eq!(
                antigravity_card_status(&super::antigravity_card_fixture(fixture)),
                AgentStatus::Blocked
            );
        }
        // A narrow pane drops the model from the footer, over a status line too.
        let narrow = super::antigravity_card_fixture("wrapped_edit_option");
        assert_eq!(
            antigravity_card_status(&format!("{narrow}\n[>_>] · demo")),
            AgentStatus::Blocked
        );
    }

    #[test]
    fn antigravity_card_reads_wrapped_last_edit_option() {
        let captured = super::antigravity_card_fixture("wrapped_edit_option");
        let joined = captured.replace("↑/↓ Navigate\n  f full diff", "↑/↓ Navigate · f full diff");
        assert_ne!(captured, joined);
        assert_eq!(antigravity_card_status(&joined), AgentStatus::Blocked);
    }

    #[test]
    fn antigravity_card_reads_split_edit_navigation() {
        let captured = super::antigravity_card_fixture("wrapped_edit_option");
        let joined = captured.replace("reject this\nchange", "reject this change");
        assert_ne!(captured, joined);
        assert_eq!(antigravity_card_status(&joined), AgentStatus::Blocked);
    }

    #[test]
    fn antigravity_card_reads_questions_with_wrapped_headings() {
        for fixture in ["question", "wrapped_question_heading"] {
            assert_eq!(
                antigravity_card_status(&super::antigravity_card_fixture(fixture)),
                AgentStatus::Blocked
            );
        }
    }

    #[test]
    fn antigravity_card_rejects_quoted_controls_and_trailing_output() {
        let trust = super::antigravity_card_fixture("trust");
        let question = super::antigravity_card_fixture("question");
        let wrapped = super::antigravity_card_fixture("wrapped_question_heading");
        let edit = super::antigravity_card_fixture("wrapped_edit_option");
        let inactive = [
            format!(
                "{}\nesc to cancel Priority · high",
                question.rsplit_once('\n').unwrap().0
            ),
            question.replace("> 1.", "  1."),
            question.replace("\n\n  ↑/↓ Navigate", "\nUnrelated output\n\n  ↑/↓ Navigate"),
            wrapped.replacen('\n', "\n\n", 1),
            edit.replace("reject this\nchange", "reject this\n1. change"),
            "Requesting permission for:\nRun this command?\nAn example response\nesc to cancel"
                .to_owned(),
        ];
        for screen in inactive {
            assert_eq!(
                antigravity_card_status(&screen),
                AgentStatus::Idle,
                "{screen}"
            );
        }
        // Under the trust question, a row like this can be a custom status line.
        let trust = format!("{trust}\nPriority · high");
        assert_eq!(antigravity_card_status(&trust), AgentStatus::Blocked);
    }

    fn trust_question(provider: &str) -> String {
        serde_json::from_str::<std::collections::HashMap<String, String>>(include_str!(
            "fixtures/folder-trust-screens.json"
        ))
        .unwrap()
        .remove(provider)
        .unwrap()
    }

    /// tmux's default status bar, on the screen's bottom row.
    const TMUX_BAR: &str = "[muxel_demo0:node*            \"user@host: ~/demo\" 14:50 22-Dec-26";

    /// The agent whose question `name` is. How it was drawn follows the agent.
    fn asking(name: &str) -> TitleProvider {
        TitleProvider::from_program(name.split('_').next().unwrap())
    }

    /// Whether a pane reads blocked at `card`, and once that is answered.
    fn reads_blocked(
        (session, _receiver): (Arc<TerminalSession>, crate::session::PtyReceiver),
        provider: TitleProvider,
        card: &str,
        markers: &[String],
    ) -> [bool; 2] {
        let mut runtime = RuntimeStatusState::new(super::status_coverage(provider, &[], markers));
        let blocked = [card, "Ready"].map(|screen| {
            super::paint_antigravity_card(&session, screen);
            // Past the pause between two screen reads.
            std::thread::sleep(Duration::from_millis(60));
            runtime.reconcile(&session, provider, &[], markers, false, Instant::now());
            runtime.snapshot(&session).status == AgentStatus::Blocked
        });
        session.kill();
        blocked
    }

    /// Whether a pane of `rows` rows reads blocked at `card`, at the same over tmux's bar in a
    /// session that muxel didn't make, and once either is answered.
    fn blocked_at(provider: TitleProvider, card: &str, markers: &[String], rows: u16) -> [bool; 3] {
        let under_tmux = format!("{card}\x1b[{rows};1H{TMUX_BAR}");
        let (plain, tmux) = (fixture_sized(120, rows), fixture_in_tmux_sized(120, rows));
        let [plain, answered] = reads_blocked(plain, provider, card, markers);
        let [tmux, answered_there] = reads_blocked(tmux, provider, &under_tmux, markers);
        [plain, tmux, answered || answered_there]
    }

    /// Codex and Grok report nothing at their question. Antigravity's reports
    /// don't cross tmux, and a custom status line sits under its card there.
    #[test]
    fn a_recorded_trust_question_reads_blocked_without_a_report() {
        let recorded = [
            "codex",
            "grok",
            "grok_minimal",
            "grok_minimal_40_columns",
            "claude",
            "claude_2_1_356",
            "claude_2_1_356_40_columns",
            "claude_2_1_356_30_columns",
            "claude_2_1_356_repository",
            "claude_2_1_356_repository_40_columns",
            "antigravity",
        ];
        // The question draws at the top, far above tmux's bar. Grok's fills the screen, so
        // its pane has one more row for the bar.
        let blocked = recorded.map(|name| {
            let card = trust_question(name);
            let rows = 40.max(card.lines().count() as u16 + 1);
            (name, blocked_at(asking(name), &card, &[], rows))
        });
        assert_eq!(blocked, recorded.map(|name| (name, [true, true, false])));
    }

    /// Codex 0.164 asks to run a command.
    const CODEX_APPROVAL: &str = "• Running cargo test\n\n\n  Would you like to run the following command?\n\n  Environment: local\n\n  Reason: May I run the tests?\n\n  $ cargo test\n\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel";

    /// Its question, right below what it was sent.
    const CODEX_QUESTION: &str = "› Ask me which one comes first.\n\n\n\n  Question 1/1 (1 unanswered)\n  Which one comes first?\n\n  › 1. Alpha (Recommended)  Do Alpha.\n    2. Beta                 Do Beta.\n    3. None of the above    Optionally, add details in notes (tab)\n\n  tab to add notes | enter to submit answer | esc to interrupt";

    /// Claude 2.1.322 asks to write a file.
    const CLAUDE_PERMISSION: &str = "● Write(note.txt)\n\n────────────────────────────────────────\n Create file\n note.txt\n╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌\n  1 hi\n╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌\n Do you want to create note.txt?\n ❯ 1. Yes\n   2. Yes, and switch to accept edits\n   3. No\n\n Esc to cancel · Tab to amend";

    /// In a tmux session that muxel didn't make, neither the agent's report nor its title gets
    /// here. Outside tmux they do, and a menu that somebody opened looks the same as a card.
    #[test]
    fn a_card_with_choices_reads_blocked_without_a_report() {
        // What the app looks for in a Claude pane, and a preset's own in place of it.
        let builtin = ["❯ 1.", "Do you want to proceed"].map(String::from);
        let own = ["Shall I go on?"].map(String::from);
        let second = CLAUDE_PERMISSION.replace(" ❯ 1. Yes\n   2.", "   1. Yes\n ❯ 2.");
        // Wrapped by hand, as a pane of 30 columns would.
        let narrow = second.replace(
            "2. Yes, and switch to accept edits",
            "2. Yes, and allow\n      Claude to edit its own\n      settings for this\n      session (shift+tab)",
        );
        let (codex, claude) = (TitleProvider::Codex, TitleProvider::Claude);
        let cards: [(&str, _, &str, &[String], bool); 5] = [
            ("approval", codex, CODEX_APPROVAL, &[], true),
            ("question", codex, CODEX_QUESTION, &[], true),
            ("second choice", claude, &second, &builtin, true),
            // A tmux split's rows could be beside it there, so no choice is read past two rows.
            ("narrow", claude, &narrow, &builtin, false),
            ("own markers", claude, CLAUDE_PERMISSION, &own, true),
        ];
        for (name, provider, card, markers, under_tmux) in cards {
            let rows = card.lines().count() as u16 + 2;
            let blocked = blocked_at(provider, card, markers, rows);
            assert_eq!(blocked, [false, under_tmux, false], "{name}");
            // Where tmux says that the agent's pane is all but its bar.
            let own = fixture_in_tmux_sized(120, rows);
            let place = format!("on.bottom.0.1.1.1/0.0.120.{}.1.0.1.0.0", rows - 1);
            own.0
                .process_output(format!("\x1b]0;$1:codex:{place}:\x07").as_bytes());
            let blocked = reads_blocked(own, provider, card, markers);
            assert_eq!(blocked, [true, false], "{name}, in the agent's own pane");
        }
    }

    /// Codex 0.167.2 just after its start draws nothing under its input box, so a numbered list
    /// there looks like a question up to its last line. It's a draft wherever the keyboard is.
    #[test]
    fn a_numbered_draft_in_codex_is_no_question() {
        let draft =
            "  >_ OpenAI Codex (v0.167.2)\n\n› 1. Add a name field.\n  2. Add a button.\n  ";
        let [here, beside] =
            ["1", "0"].map(|focused| format!("on.bottom.0.1.1.1/0.0.120.9.1.0.{focused}.0.0:"));
        for last in [
            "Use Enter to submit the form.",
            "Keyboard shortcuts │ Enter to submit",
        ] {
            // The last is a session that muxel didn't make.
            for place in [here.as_str(), beside.as_str(), ""] {
                let pane = fixture_in_tmux_sized(120, 10);
                pane.0
                    .process_output(format!("\x1b]0;$1:codex:{place}\x07").as_bytes());
                let screen = format!("{draft}{last}");
                let blocked = reads_blocked(pane, TitleProvider::Codex, &screen, &[]);
                assert_eq!(blocked, [false, false], "{place} {last}");
            }
        }
    }

    /// In a session that muxel didn't make, a split's text is in the rows of Claude's input box, so
    /// the box isn't found, and a draft in it is read like the rest of the screen.
    #[test]
    fn a_numbered_draft_in_claude_beside_a_split_is_no_question() {
        let edge = "─".repeat(28);
        for last in ["Esc to cancel the upload", "Esc to cancel, Enter to save"] {
            let last = format!("  {last}");
            let rows = [
                &edge,
                "❯ 1) Add an upload button",
                "  2) Show progress",
                &last,
                &edge,
                "  ? for shortcuts",
            ];
            let screen = rows.map(|row| format!("{row:<34}│log output")).join("\n");
            let pane = fixture_in_tmux_sized(120, 10);
            let blocked = reads_blocked(pane, TitleProvider::Claude, &screen, &[]);
            assert_eq!(blocked, [false, false], "{last}");
        }
    }

    fn drawn(text: String) -> crate::startup::Screen {
        crate::startup::Screen {
            text,
            cursor_column: 0,
            cursor_row: 0,
            cursor_visible: true,
            bracketed_paste: true,
        }
    }

    fn asks_trust(provider: TitleProvider, text: String) -> bool {
        super::folder_trust_card(provider, &drawn(text))
    }

    #[test]
    fn a_question_claude_rewords_still_stops_a_startup_task() {
        use crate::startup::StartupQuestion::{FolderTrust, Other};
        let claude = TitleProvider::from_program("claude");
        let asked = |text| super::startup_question(claude, &drawn(text), true);
        let recorded = trust_question("claude_2_1_356");
        let reworded = recorded
            .replace("No, exit", "Leave")
            .replace("Yes, I trust this folder", "Open it");
        assert_eq!(asked(recorded), Some(FolderTrust));
        assert_eq!(asked(reworded), Some(Other));
        // The task, typed and waiting for its Enter, names the hints itself.
        let rule = "─".repeat(80);
        let typed = "❯ Say what enter to confirm · esc to cancel means";
        let composer = format!("Claude Code\n\n{rule}\n{typed}\n{rule}\n  ? for shortcuts");
        assert_eq!(asked(composer), None);
    }

    /// `screen` as a pane `columns` wide wraps it: between words, or inside one
    /// that is wider than the pane.
    fn wrapped(screen: &str, columns: usize) -> String {
        let mut rows = Vec::new();
        for row in screen.lines() {
            let indent = &row[..row.len() - row.trim_start().len()];
            let room = columns - indent.len();
            let mut line = String::new();
            for word in row.split_whitespace() {
                let mut word: Vec<char> = word.chars().collect();
                if !line.is_empty() && line.chars().count() + 1 + word.len() > room {
                    rows.push(format!("{indent}{line}"));
                    line.clear();
                }
                while word.len() > room {
                    rows.push(format!(
                        "{indent}{}",
                        word.drain(..room).collect::<String>()
                    ));
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.extend(word);
            }
            rows.push(format!("{indent}{line}"));
        }
        rows.join("\n")
    }

    /// Enter trusts the folder at these, so a pane too small to show the
    /// question as it was recorded must not hide it from what types the Enter,
    /// nor from what reports a task as waiting there.
    #[test]
    fn a_trust_question_is_seen_in_a_pane_of_any_size() {
        use muxel_core::control::StartupBlockerKind::FolderTrust;
        let seen = |name: &str, screen: String| {
            let blocker = drawn(screen.clone()).startup_blocker();
            let named = blocker.is_some_and(|blocker| blocker.kind == FolderTrust);
            (asks_trust(asking(name), screen), named)
        };
        let mut missed = vec![];
        for name in [
            "codex",
            "claude",
            "claude_2_1_356",
            "claude_2_1_356_repository",
        ] {
            let question = trust_question(name);
            for columns in 10..=80 {
                // From here on the heading doesn't matter: Codex may reword it.
                let question = wrapped(&question.replace("Folder access", "Folder"), columns);
                for bar in ["", TMUX_BAR] {
                    if seen(name, format!("{question}\n{bar}")) != (true, true) {
                        missed.push((name, columns, 0));
                    }
                    let quoted = format!("{question}\n\n› \n\n  hint\n{bar}");
                    assert!(!asks_trust(asking(name), quoted), "{name} {columns} {bar}");
                }
            }
        }
        // Codex draws from the top, and leaves out what the pane has no rows for.
        let question = trust_question("codex");
        let (heading, rest) = question.split_once('\n').unwrap();
        for columns in 10..=80 {
            let heading: String = heading.chars().take(columns).collect();
            let question = format!("{heading}\n{}", wrapped(rest, columns));
            for rows in 2..=question.lines().count() {
                let shown: Vec<&str> = question.lines().take(rows).collect();
                let shown = shown.join("\n");
                for bar in ["", TMUX_BAR] {
                    if seen("codex", format!("{shown}\n{bar}")) != (true, true) {
                        missed.push(("codex", columns, rows));
                    }
                }
                let quoted = format!("{shown}\n› \n\n  hint");
                assert!(!asks_trust(asking("codex"), quoted), "{columns} {rows}");
            }
        }
        assert!(
            missed.is_empty(),
            "{} missed: {:?}",
            missed.len(),
            &missed[..missed.len().min(12)]
        );
    }

    /// Recorded from agy 1.6.2, or a recording with one row changed.
    #[test]
    fn antigravity_trust_question_is_live_in_every_layout() {
        let question = trust_question("antigravity");
        let agy = TitleProvider::from_program("agy");
        let mut missed = vec![];
        for (layout, screen) in [
            (
                "a status line in place of the footer",
                trust_question("antigravity_status_line_only"),
            ),
            (
                "a status line that starts like a hint",
                trust_question("antigravity_status_line_only").replace("[>_>]", "? for shortcuts"),
            ),
            (
                "the model near the left edge",
                question.replace(&" ".repeat(53), "   "),
            ),
            (
                "the controls on two rows",
                question.replace("Navigate · enter", "Navigate\n  enter"),
            ),
            ("40 columns", trust_question("antigravity_40_columns")),
            ("26 columns", trust_question("antigravity_26_columns")),
        ] {
            if !asks_trust(agy, screen) {
                missed.push(layout);
            }
        }
        assert!(missed.is_empty(), "{missed:?}");
    }

    #[test]
    fn a_trust_question_quoted_above_a_composer_is_not_live() {
        let recorded: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/provider-state-screens.json")).unwrap();
        let idle = |provider: &str| {
            recorded["providers"][provider]["idle"]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let codex = "› Ask Codex to do anything\n\n  Daybreak Blue low · Context 100% left · C:\\work\\demo-app · ← for agents\n";
        let status_line = "[>_>] · demo";
        let rule = "─".repeat(40);
        let narrow = format!("{rule}\n❯ \n{rule}\n  ? for shortcuts");
        for (name, composer) in [
            ("claude", idle("claude")),
            ("claude_2_1_356", idle("claude")),
            ("claude_2_1_356_repository", idle("claude")),
            ("claude_2_1_356_40_columns", narrow.clone()),
            ("claude_2_1_356_30_columns", narrow.clone()),
            ("claude_2_1_356_repository_40_columns", narrow),
            ("grok", idle("grok")),
            ("grok_minimal", idle("grok")),
            ("grok_minimal_40_columns", idle("grok")),
            ("codex", codex.to_owned()),
            ("codex", "› \n\n  gpt-5.4 high · scratch".to_owned()),
            // On the last row, with nothing under it.
            ("codex", "› ".to_owned()),
            ("claude", "❯ ".to_owned()),
            ("claude_2_1_356_40_columns", "❯ ".to_owned()),
            ("claude_2_1_356_40_columns", "> ".to_owned()),
            (
                "antigravity",
                format!(
                    "{}\n{status_line}",
                    super::antigravity_screen_fixture("idle")
                ),
            ),
        ] {
            let provider = asking(name);
            let live = trust_question(name);
            // Claude's marker in a terminal it takes for a basic one.
            assert!(asks_trust(provider, live.replace('❯', ">")), "{name}");
            for bar in ["", TMUX_BAR] {
                assert!(
                    asks_trust(provider, format!("{live}\n{bar}")),
                    "{name} {bar}"
                );
                let quoted = format!("{live}\n\n{composer}\n{bar}");
                assert!(!asks_trust(provider, quoted), "{name} {bar}");
            }
        }
        // Answered, with only its model row left between it and the composer.
        let question = trust_question("antigravity");
        let (card, _status_line) = question.rsplit_once('\n').unwrap();
        let agy = TitleProvider::from_program("agy");
        for composer in [">\n? for shortcuts", ">\n[>_>] · demo"] {
            for bar in ["", TMUX_BAR] {
                let quoted = format!("{card}\n{composer}\n{bar}");
                assert!(!asks_trust(agy, quoted), "{composer} {bar}");
            }
        }
    }

    #[test]
    fn antigravity_card_yields_to_program_status_for_the_rest_of_the_launch() {
        let (session, _receiver) = fixture();
        let provider = TitleProvider::from_program("agy");
        let mut runtime = RuntimeStatusState::new(super::status_coverage(provider, &[], &[]));
        let screen = super::antigravity_card_fixture("permission");
        let now = Instant::now();
        super::paint_antigravity_card(&session, &screen);
        runtime.reconcile(&session, provider, &[], &[], false, now);
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Blocked);

        session.test_program_status(b"\x1b]7501;state=working\x07");
        runtime.reconcile(
            &session,
            provider,
            &[],
            &[],
            false,
            now + Duration::from_secs(1),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Working);

        session.test_program_status(b"\x1b]7501;state=clear\x07");
        super::paint_antigravity_card(&session, &screen);
        runtime.reconcile(
            &session,
            provider,
            &[],
            &[],
            false,
            now + Duration::from_secs(2),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Idle);
        assert_ne!(
            runtime.last_screen_capture,
            Some(now + Duration::from_secs(2))
        );
        session.kill();
    }

    mod program_name_tests {
        use super::{
            AgentStatus, RuntimeStatusState, TerminalStatusCoverage, TitleProvider, fixture,
        };
        use crate::view::{clean_agent_title, program_auto_title, title_status};
        use std::time::Instant;

        #[test]
        fn claude_glyphless_title_names_pane_while_program_status_is_current() {
            let (session, _receiver) = fixture();
            session.test_program_status(b"\x1b]7501;state=working\x07\x1b]0;Review changes\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false).as_deref(),
                Some("Review changes")
            );
            assert_eq!(
                title_status(TitleProvider::Claude, Some("Review changes"), None),
                None
            );
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            runtime.reconcile(
                &session,
                TitleProvider::Claude,
                &[],
                &[],
                false,
                Instant::now(),
            );
            assert_eq!(runtime.snapshot(&session).status, AgentStatus::Working);
            session.kill();
        }

        #[test]
        fn claude_glyphless_title_is_ignored_until_claude_reports() {
            let (session, _receiver) = fixture();
            session.test_program_status(b"\x1b]0;Review changes\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false),
                None
            );
            assert_eq!(clean_agent_title("claude", "Review changes"), None);
            session.test_program_status(b"\x1b]7501;state=working:id=worker\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false),
                None,
                "a child report does not show the program dropped its glyphs"
            );
            session.test_program_status(b"\x1b]7501;state=working\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, true),
                None
            );
            assert_eq!(
                program_auto_title(&session, TitleProvider::Codex, false),
                None
            );
            session.kill();
        }

        /// Once Claude has reported, it sends glyph-less titles for the rest
        /// of the launch, including while no root is current.
        #[test]
        fn claude_names_the_pane_after_clear_ris_and_a_switch_retire_its_root() {
            let (session, _receiver) = fixture();
            session.test_program_status(b"\x1b]7501;state=idle\x07\x1b]0;Review changes\x07");
            let name = || program_auto_title(&session, TitleProvider::Claude, false);
            assert_eq!(name().as_deref(), Some("Review changes"));
            // `/clear` and `/resume`.
            session.test_program_status(b"\x1b]7501;state=clear\x07\x1b]0;Fix the parser\x07");
            assert_eq!(session.program_status_snapshot().root, None);
            assert_eq!(name().as_deref(), Some("Fix the parser"));
            // RIS.
            session.test_program_status(b"\x1bc\x1b]0;After reset\x07");
            assert_eq!(session.program_status_snapshot().root, None);
            assert_eq!(name().as_deref(), Some("After reset"));
            // A report inside an out-of-band switch window, wiped by the
            // switch, and the conversation's next title.
            session.test_program_status(b"\x1b]7501;state=working\x07");
            let now = std::time::SystemTime::now();
            session.provider_switched(now, now);
            assert_eq!(session.program_status_snapshot().root, None);
            session.test_program_status(b"\x1b]0;Resumed topic\x07");
            assert_eq!(name().as_deref(), Some("Resumed topic"));
            assert_eq!(
                title_status(TitleProvider::Claude, Some("Resumed topic"), None),
                None
            );
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, true),
                None
            );
            session.kill();
        }

        #[test]
        fn program_status_title_field_names_pane() {
            let (session, _receiver) = fixture();
            session.test_program_status(b"\x1b]0;Other topic\x07\x1b]7501;state=blocked:kind=permission:title=UFNQIHBhbmU=\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false).as_deref(),
                Some("PSP pane")
            );
            session.test_program_status(b"\x1b]7501;state=working:id=child:title=Q2hpbGQ=\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false).as_deref(),
                Some("PSP pane")
            );
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            runtime.reconcile(
                &session,
                TitleProvider::Claude,
                &[],
                &[],
                false,
                Instant::now(),
            );
            assert_eq!(runtime.snapshot(&session).status, AgentStatus::Blocked);
            session.test_program_status(b"\x1b]7501;state=working\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false).as_deref(),
                Some("Other topic")
            );
            session.test_program_status(b"\x1b]7501;state=clear\x07");
            assert_eq!(
                program_auto_title(&session, TitleProvider::Claude, false).as_deref(),
                Some("Other topic"),
                "the reported title goes with its root; the pane title remains"
            );
            session.kill();
        }

        #[test]
        fn claude_2_1_310_control_stream_names_pane_with_and_without_program_status() {
            for (wire, supported) in [
                (
                    include_bytes!("fixtures/claude-2.1.310-7501.osc").as_slice(),
                    true,
                ),
                (
                    include_bytes!("fixtures/claude-2.1.310-no-7501.osc").as_slice(),
                    false,
                ),
            ] {
                let (session, _receiver) = fixture();
                // The real stream contains both BEL and ST; split every control frame.
                for byte in wire {
                    session.test_program_status(std::slice::from_ref(byte));
                }
                assert_eq!(session.program_status_snapshot().root.is_some(), supported);
                let name = program_auto_title(&session, TitleProvider::Claude, false)
                    .or_else(|| clean_agent_title("claude", &session.title().unwrap()));
                assert_eq!(name.as_deref(), Some("Exact OK reply"));
                if supported {
                    let mut runtime =
                        RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
                    runtime.reconcile(
                        &session,
                        TitleProvider::Claude,
                        &[],
                        &[],
                        false,
                        Instant::now(),
                    );
                    assert_eq!(runtime.snapshot(&session).status, AgentStatus::Done);
                }
                session.kill();
            }
        }
    }

    #[test]
    fn known_launch_keeps_program_report_through_its_first_confirming_title() {
        let id = "019f95d7-db31-7db0-904d-9e08330e0001";
        for initial in [Some(id.to_string()), None] {
            for title_id in [id.to_string(), format!("{}...", &id[..29])] {
                #[cfg(windows)]
                let mut spec = CommandSpec::program(
                    "cmd.exe",
                    vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
                );
                #[cfg(unix)]
                let mut spec = CommandSpec::program("/bin/cat", vec![]);
                spec.binding = LaunchBinding::Known(initial.clone());
                let (session, _receiver) = TerminalSession::spawn(spec, 80, 24).unwrap();
                assert_eq!(session.binding_revision(), 1);
                let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
                runtime.reconcile(
                    &session,
                    TitleProvider::Codex,
                    &[],
                    &[],
                    false,
                    Instant::now(),
                );
                session.test_program_status(b"\x1b]7501;state=working\x07");
                assert!(session.program_status_snapshot().root.is_some());
                session.test_program_status(format!("\x1b]0;{title_id} | Working\x07").as_bytes());
                runtime.reconcile(
                    &session,
                    TitleProvider::Codex,
                    &[],
                    &[],
                    false,
                    Instant::now(),
                );
                assert_eq!(session.binding_revision(), 1);
                assert_eq!(runtime.snapshot(&session).status, AgentStatus::Working);
                assert_eq!(
                    session.program_status_snapshot().root.unwrap().state,
                    crate::program_status::ProgramState::Working
                );
                session.test_program_status(
                    b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0002 | Ready\x07",
                );
                assert_eq!(session.binding_revision(), 2);
                assert_eq!(session.program_status_snapshot().root, None);
                session.kill();
            }
        }
    }

    #[test]
    fn synchronized_second_title_consumes_known_launch_confirmation_once() {
        let id = "019f95d7-db31-7db0-904d-9e08330e0001";
        #[cfg(windows)]
        let mut spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let mut spec = CommandSpec::program("/bin/cat", vec![]);
        spec.binding = LaunchBinding::Known(Some(id.to_string()));
        let (session, _receiver) = TerminalSession::spawn(spec, 80, 24).unwrap();
        let abbreviated = format!("{}...", &id[..29]);
        session.test_program_status(
            format!(
                "\x1b[?2026h\x1b]0;{id} | Working\x07\x1b]0;{abbreviated} | Working\x07\x1b]7501;state=blocked:kind=permission\x07\x1b[?2026l"
            )
            .as_bytes(),
        );
        assert_eq!(session.binding_revision(), 2);
        let program_status = session.program_status_snapshot();
        assert_eq!(program_status.binding_revision, 2);
        assert_eq!(
            program_status.root,
            Some(crate::program_status::RootStatus {
                state: crate::program_status::ProgramState::Blocked,
                kind: Some(crate::program_status::ProgramStatusKind::Permission),
                title: None,
                progress: None,
                msg: None,
            })
        );
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            Instant::now(),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Blocked);
        session.kill();
    }

    #[test]
    fn synchronized_stale_report_cannot_cross_an_out_of_band_switch() {
        let (session, _receiver) = fixture();
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            "\x1b[?2026h",
            hook - Duration::from_millis(500),
        )]));
        session.provider_switched_at(hook, hook, hook);
        session.process_drained(&drained(&[(
            "\x1b]7501;state=working\x07\x1b[?2026l",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert_eq!(session.program_status_snapshot().root, None);
        session.process_drained(&drained(&[(
            "\x1b]7501;state=working\x07",
            hook + SWITCH_SLACK + Duration::from_millis(200),
        )]));
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        session.kill();
    }

    #[test]
    fn fresh_program_report_after_stale_sync_end_in_one_read_is_attributable() {
        let (session, _receiver) = fixture();
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            "\x1b[?2026h",
            hook - Duration::from_millis(500),
        )]));
        session.provider_switched_at(hook, hook, hook);
        session.process_drained(&drained(&[(
            "\x1b]7501;state=done\x07\x1b[?2026l\x1b]7501;state=working\x07",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        session.kill();
    }

    #[test]
    fn title_binding_orders_program_reports_within_one_read() {
        let title = b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0001 | Ready\x07";
        let working = b"\x1b]7501;state=working\x07";

        let (before, _receiver) = fixture();
        let mut wire = working.to_vec();
        wire.extend_from_slice(title);
        before.process_output(&wire);
        assert_eq!(before.binding_revision(), 1);
        assert_eq!(before.program_status_snapshot().root, None);
        before.kill();

        let (after, _receiver) = fixture();
        let mut wire = title.to_vec();
        wire.extend_from_slice(working);
        after.process_output(&wire);
        assert_eq!(after.binding_revision(), 1);
        assert_eq!(
            after.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        after.process_output(
            b"\x1b]7501;state=idle\x07\x1b]0;019f95d7-db31-7db0-904d-9e08330e0002 | Ready\x07",
        );
        let switched = after.program_status_snapshot();
        assert_eq!(after.binding_revision(), 2);
        assert_eq!(switched.root, None);
        assert_eq!(switched.idle_completions, 0);
        after.kill();

        let (synchronized, _receiver) = fixture();
        synchronized.process_output(
            b"\x1b[?2026h\x1b]0;019f95d7-db31-7db0-904d-9e08330e0003 | Ready\x07\x1b]7501;state=working\x07\x1b[?2026l",
        );
        assert_eq!(synchronized.binding_revision(), 1);
        assert_eq!(
            synchronized.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        synchronized.kill();

        let (retired, _receiver) = fixture();
        retired.process_output(
            b"\x1b[?2026h\x1b]7501;state=working\x07\x1b]0;019f95d7-db31-7db0-904d-9e08330e0004 | Ready\x07\x1b[?2026l",
        );
        assert_eq!(retired.binding_revision(), 1);
        assert_eq!(retired.program_status_snapshot().root, None);
        retired.kill();

        let (split, _receiver) = fixture();
        split.process_output(b"\x1b[?2026h\x1b]0;019f95d7-db31-7db0-904d-9e08330e0005 | Ready\x07");
        split.process_output(b"\x1b]7501;state=working\x07");
        assert_eq!(split.binding_revision(), 0);
        assert_eq!(split.program_status_snapshot().root, None);
        split.process_output(b"\x1b[?2026l");
        assert_eq!(split.binding_revision(), 1);
        assert_eq!(
            split.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        split.kill();

        let (twice, _receiver) = fixture();
        twice.process_output(
            b"\x1b[?2026h\x1b]0;019f95d7-db31-7db0-904d-9e08330e0006 | Ready\x07\x1b]7501;state=working\x07\x1b]0;019f95d7-db31-7db0-904d-9e08330e0007 | Ready\x07\x1b]7501;state=blocked\x07\x1b[?2026l",
        );
        assert_eq!(twice.binding_revision(), 2);
        assert_eq!(
            twice.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Blocked
        );
        twice.kill();

        let (st, _receiver) = fixture();
        st.process_output(
            b"\x1b[?2026h\x1b]0;019f95d7-db31-7db0-904d-9e08330e0008 | Re\x01ady\x1b",
        );
        st.process_output(b"\\\x1b]7501;state=working\x07");
        assert_eq!(st.program_status_snapshot().root, None);
        st.process_output(b"\x1b[?2026l");
        assert_eq!(st.binding_revision(), 1);
        assert_eq!(
            st.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        st.process_output(
            b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0009 | Ready\x1b\\\x1b]7501;state=blocked\x07",
        );
        assert_eq!(st.binding_revision(), 2);
        assert_eq!(
            st.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Blocked
        );
        st.kill();

        let (oversized, _receiver) = fixture();
        let title = format!(
            "\x1b]0;019f95d7-db31-7db0-904d-9e08330e0010 | {}\x07\x1b]7501;state=working\x07",
            "x".repeat(5000)
        );
        oversized.process_output(title.as_bytes());
        assert_eq!(oversized.binding_revision(), 1);
        assert_eq!(oversized.program_status_snapshot().root, None);
        oversized.process_output(b"\x1b]7501;state=blocked\x07");
        assert_eq!(
            oversized.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Blocked
        );
        oversized.process_output(
            b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0010 | Ready\x07\x1b]7501;state=idle\x07",
        );
        assert_eq!(oversized.binding_revision(), 1);
        assert_eq!(
            oversized.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Idle
        );
        oversized.kill();
    }

    #[test]
    fn unterminated_synchronized_title_flushes_on_runtime_deadline() {
        let (session, _receiver) = fixture();
        session.process_output(
            b"\x1b[?2026h\x1b]0;019f95d7-db31-7db0-904d-9e08330e0016 | Ready\x07\x1b]7501;state=working\x07",
        );
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let (_, deadline) = runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            Instant::now(),
        );
        if session.binding_revision() == 0 {
            let sync_deadline = session
                .program_status_sync_deadline()
                .expect("BSU has a timeout");
            assert!(deadline.is_some_and(|deadline| deadline <= sync_deadline));
            assert_eq!(runtime.snapshot(&session).status, AgentStatus::Idle);
            std::thread::sleep(
                sync_deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(10),
            );
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                Instant::now(),
            );
        }
        assert_eq!(session.binding_revision(), 1);
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Working);
        session.kill();
    }

    #[test]
    fn shell_prompt_retires_busy_program_status_in_the_terminal_drain() {
        let (session, _receiver) = fixture();
        session.process_output(b"\x1b]7501;state=blocked\x07\x1b]133;A\x07");
        assert_eq!(session.program_status_snapshot().root, None);
        session.process_output(b"\x1b]7501;state=done\x07\x1b]133;A\x07");
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Done
        );
        session.kill();
    }

    #[test]
    fn program_status_root_overrides_visible_fallback_until_clear_or_exit() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        let mut sample = |wire: &[u8], offset_ms| {
            session.test_program_status(wire);
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                now + Duration::from_millis(offset_ms),
            );
            runtime.snapshot(&session)
        };
        let working = sample(b"\x1b]7501;state=working\x07", 0);
        assert_eq!(working.status, AgentStatus::Working);
        assert!(
            !working.completion_ready,
            "a Working report alone is not readiness"
        );
        assert_eq!(working.coverage, TerminalStatusCoverage::ProgramStatus);
        assert_eq!(working.reason, TerminalStatusReason::ProgramStatus(None));

        let child = sample(b"\x1b]7501;state=blocked:kind=question:id=worker\x07", 1);
        assert_eq!(child.status, AgentStatus::Working);
        assert!(!child.completion_ready);
        let blocked = sample(b"\x1b]7501;state=blocked:kind=permission\x07", 2);
        assert_eq!(blocked.status, AgentStatus::Blocked);
        assert!(blocked.completion_ready);
        assert_eq!(
            blocked.reason,
            TerminalStatusReason::ProgramStatus(Some(ProgramStatusKind::Permission))
        );
        let idle = sample(b"\x1b]7501;state=idle\x07", 3);
        assert_eq!(idle.status, AgentStatus::Idle);
        let done = sample(b"\x1b]7501;state=done\x07", 4);
        assert_eq!(done.status, AgentStatus::Done);
        assert_eq!(done.reason, TerminalStatusReason::ProgramStatus(None));
        let error = sample(b"\x1b]7501;state=error\x07", 5);
        assert_eq!(error.status, AgentStatus::Done);
        assert_eq!(error.reason, TerminalStatusReason::ProgramStatusError);
        let clear = sample(b"\x1b]7501;state=clear\x07", 6);
        assert_eq!(clear.status, AgentStatus::Idle);
        assert_eq!(clear.coverage, TerminalStatusCoverage::ProviderVisible);
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            true,
            now + Duration::from_millis(7),
        );
        let exit = runtime.snapshot(&session);
        assert_eq!(exit.status, AgentStatus::Done);
        assert_eq!(exit.reason, TerminalStatusReason::ProcessExit);
        session.kill();

        let (restarted, _receiver) = fixture();
        let mut fresh = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        fresh.reconcile(
            &restarted,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(8),
        );
        assert_eq!(fresh.snapshot(&restarted).status, AgentStatus::Idle);
        assert_eq!(fresh.coverage, TerminalStatusCoverage::ProviderVisible);
        restarted.kill();
    }

    /// `cat` of a file holding reports, or a reporter run inside the pane and
    /// then lost (crash, SIGKILL, ssh drop), says nothing about these panes.
    #[test]
    fn reports_in_a_shell_opencode_or_amp_pane_cannot_set_status() {
        for program in ["claude", "codex.exe", "grok", "muse.cmd"] {
            assert!(
                TitleProvider::from_program(program).reports_program_status(),
                "{program}"
            );
        }
        for program in ["bash", "pwsh.exe", "opencode", "amp"] {
            let provider = TitleProvider::from_program(program);
            assert!(!provider.reports_program_status(), "{program}");
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(super::status_coverage(provider, &[], &[]));
            let now = Instant::now();
            session.test_program_status(
                b"\x1b]7501;state=blocked:kind=permission\x07\x1b]7501;state=working\x07",
            );
            let (_, deadline) = runtime.reconcile(&session, provider, &[], &[], false, now);
            let snapshot = runtime.snapshot(&session);
            assert_ne!(snapshot.status, AgentStatus::Blocked, "{program}");
            assert_ne!(
                snapshot.coverage,
                TerminalStatusCoverage::ProgramStatus,
                "{program}"
            );
            assert!(
                !matches!(
                    snapshot.reason,
                    TerminalStatusReason::ProgramStatus(_)
                        | TerminalStatusReason::ProgramStatusError
                ),
                "{program}"
            );
            // The activity fallback owns the pane: recent output reads as
            // Working with a deadline to go quiet, never Working indefinitely.
            assert_eq!(
                deadline.is_some(),
                snapshot.status == AgentStatus::Working,
                "{program}"
            );
            assert!(
                matches!(
                    snapshot.reason,
                    TerminalStatusReason::RecentOutput | TerminalStatusReason::Quiet
                ),
                "{program}: {:?}",
                snapshot.reason
            );
            session.test_program_status(b"\x1b]7501;state=done\x07");
            runtime.reconcile(
                &session,
                provider,
                &[],
                &[],
                false,
                now + Duration::from_millis(1),
            );
            assert_eq!(runtime.snapshot(&session).completion_revision, 0);
            session.kill();
        }
    }

    #[test]
    fn visible_blocked_beats_a_working_report_that_missed_it() {
        // Codex: the action-required title.
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        session.test_program_status(b"\x1b]7501;state=working\x07\x1b]0;[ ! ] Action Required\x07");
        runtime.reconcile(&session, TitleProvider::Codex, &[], &[], false, now);
        let blocked = runtime.snapshot(&session);
        assert_eq!(blocked.status, AgentStatus::Blocked);
        assert_eq!(blocked.reason, TerminalStatusReason::ProviderTitle);
        assert_eq!(blocked.coverage, TerminalStatusCoverage::ProgramStatus);
        assert!(blocked.attributable);
        session.test_program_status(b"\x1b]0;Fix the parser | Working\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(100),
        );
        let working = runtime.snapshot(&session);
        assert_eq!(working.status, AgentStatus::Working);
        assert_eq!(working.reason, TerminalStatusReason::ProgramStatus(None));
        session.kill();

        // Claude: its permission prompt on screen.
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        session.test_program_status(
            "\x1b]7501;state=working\x07Do you want to proceed?\r\n\u{276f} 1. Yes\r\n  2. No\r\n\r\nEsc to cancel\r\n"
                .as_bytes(),
        );
        runtime.reconcile(&session, TitleProvider::Claude, &[], &[], false, now);
        let blocked = runtime.snapshot(&session);
        assert_eq!(blocked.status, AgentStatus::Blocked);
        assert_eq!(blocked.reason, TerminalStatusReason::ProviderScreen);
        assert!(blocked.attributable);
        // Its own report of the prompt keeps the report's kind.
        session.test_program_status(b"\x1b]7501;state=blocked:kind=permission\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            now + Duration::from_millis(100),
        );
        assert_eq!(
            runtime.snapshot(&session).reason,
            TerminalStatusReason::ProgramStatus(Some(ProgramStatusKind::Permission))
        );
        session.kill();

        // A configured blocked marker beats Working only; other reports stand.
        let markers = vec!["Approve this?".to_string()];
        for (report, status) in [
            ("working", AgentStatus::Blocked),
            ("idle", AgentStatus::Idle),
            ("done", AgentStatus::Done),
        ] {
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            session.test_program_status(
                format!("\x1b]7501;state={report}\x07Approve this?\r\n").as_bytes(),
            );
            runtime.reconcile(&session, TitleProvider::Grok, &[], &markers, false, now);
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.status, status, "{report}");
            if status == AgentStatus::Blocked {
                assert_eq!(snapshot.reason, TerminalStatusReason::BlockedMarker);
            }
            session.kill();
        }
    }

    /// Codex 0.165.0 `codex resume <id>` with no prompt, captured from the
    /// system ConPTY (thread id replaced): it reports Working while it boots,
    /// after the Ready title that already settled the provider.
    #[test]
    fn codex_resume_reports_working_at_boot_without_a_turn() {
        let thread = "019f95d7-db31-7db0-904d-9e08330e0021";
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        let mut sample = |wire: String, offset_ms| {
            session.test_program_status(wire.as_bytes());
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                now + Duration::from_millis(offset_ms),
            );
            runtime.snapshot(&session)
        };
        // 2.25 s and 2.26 s.
        let ready = sample(format!("\x1b]0;Ready\x07\x1b]0;{thread} | Ready\x07"), 0);
        assert_eq!(ready.status, AgentStatus::Idle);
        assert!(ready.completion_ready, "the Ready title settles Codex");
        // 2.68 s.
        let booting = sample(
            format!(
                "\x1b]0;{thread} | Starting \u{283c}\x07\x1b]7501;state=working:app=codex\x1b\\"
            ),
            420,
        );
        assert_eq!(booting.status, AgentStatus::Working);
        assert_eq!(booting.reason, TerminalStatusReason::ProgramStatus(None));
        assert!(!session.has_submitted_turn());
        // 2.70 s.
        let idle = sample(
            format!("\x1b]0;{thread} | Ready\x07\x1b]7501;state=idle:app=codex\x1b\\"),
            440,
        );
        assert_eq!(idle.status, AgentStatus::Idle);
        assert_eq!(idle.completion_revision, 0, "no turn ran");
        session.kill();

        // A Working report with no title before it is not readiness.
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        session.test_program_status(b"\x1b]7501;state=working:app=codex\x1b\\");
        runtime.reconcile(&session, TitleProvider::Codex, &[], &[], false, now);
        assert!(!runtime.snapshot(&session).completion_ready);
        session.test_program_status(b"\x1b]7501;state=idle:app=codex\x1b\\");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(20),
        );
        assert!(runtime.snapshot(&session).completion_ready);
        session.kill();
    }

    #[test]
    fn incomplete_st_cannot_replace_the_current_program_status() {
        let (session, _receiver) = fixture();
        session.test_program_status(b"\x1b]7501;state=working\x07");
        session.test_program_status(b"\x1b]7501;state=done\x1b");
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        session.test_program_status(b"[2J");
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        session.test_program_status(b"\x1b]7501;state=done\x1b");
        session.test_program_status(b"\\");
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Done
        );
        session.kill();
    }

    #[test]
    fn codex_idle_after_working_finishes_only_an_armed_turn_and_resets_on_resume() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        session.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
        runtime.reconcile(&session, TitleProvider::Codex, &[], &[], false, now);
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Idle);

        session.mark_turn_submitted();
        session.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(1),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Done);

        let switched = SystemTime::now() - Duration::from_secs(5);
        session.provider_switched_at(switched, switched, switched);
        session.test_program_status(b"\x1b]7501;state=idle\x07");
        // The test helper now uses the production output parser, so the new
        // report itself is fresh evidence after the out-of-band switch.
        assert!(!session.runtime_evidence(None).settling);
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(2),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Idle);
        assert!(runtime.snapshot(&session).attributable);

        session.process_drained(&drained(&[("fresh", SystemTime::now())]));
        session.mark_turn_submitted();
        session.test_program_status(b"\x1b]7501;state=working\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(3),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Working);
        session.test_program_status(b"\x1b]7501;state=blocked\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(4),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Blocked);
        session.test_program_status(b"\x1b]7501;state=idle\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(5),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Done);
        session.kill();
    }

    #[test]
    fn codex_initial_title_after_submission_keeps_only_its_own_protocol_completion() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        session.paste("A real prompt");
        session.mark_prompt_submitted();
        session.process_output(b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0011 | Ready\x07");
        assert_eq!(session.binding_revision(), 1);
        assert!(!session.runtime_evidence(None).submitted);
        assert_eq!(session.first_submission_binding(), None);
        session.test_program_status(
            b"\x1b]7501;state=working\x07\x1b]7501;state=blocked\x07\x1b]7501;state=idle\x07",
        );
        runtime.reconcile(&session, TitleProvider::Codex, &[], &[], false, now);
        let first = runtime.snapshot(&session);
        assert_eq!(first.status, AgentStatus::Done);
        assert_eq!(first.completion_revision, 1);
        assert_eq!(session.first_submission_binding(), None);

        session.process_output(b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0012 | Ready\x07");
        session.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            now + Duration::from_millis(1),
        );
        let switched = runtime.snapshot(&session);
        assert_eq!(switched.status, AgentStatus::Idle);
        assert_eq!(switched.completion_revision, 0);
        session.kill();

        let (selector, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        selector.mark_turn_submitted(); // Bare Enter selecting a resumed session.
        selector.process_output(b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0013 | Ready\x07");
        selector.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
        runtime.reconcile(&selector, TitleProvider::Codex, &[], &[], false, now);
        assert_eq!(runtime.snapshot(&selector).status, AgentStatus::Idle);
        selector.kill();

        let (navigation, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        navigation.write_input(b"\x1b[B"); // Down in the resume picker.
        assert!(navigation.input_snapshot().1);
        navigation.mark_turn_submitted();
        navigation.process_output(b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0014 | Ready\x07");
        navigation.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
        runtime.reconcile(&navigation, TitleProvider::Codex, &[], &[], false, now);
        assert_eq!(runtime.snapshot(&navigation).status, AgentStatus::Idle);
        navigation.kill();
    }

    #[test]
    fn known_initial_prompt_keeps_working_across_first_uuid_title() {
        for title in [
            "019f95d7-db31-7db0-904d-9e08330e0015",
            "01a163d0-b2d5-7232-8ffe-fb1e6...",
        ] {
            for sync in [false, true] {
                for title_first in [false, true] {
                    let (session, _receiver) = fixture();
                    let mut runtime =
                        RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
                    session.paste("A real prompt");
                    session.mark_prompt_submitted();
                    let working = "\x1b]7501;state=working\x07";
                    let title_frame = format!("\x1b]0;{title} | Ready\x07");
                    let idle = "\x1b]7501;state=idle\x07";
                    let wire = format!(
                        "{}{}{}{}{}",
                        if sync { "\x1b[?2026h" } else { "" },
                        if title_first { &title_frame } else { working },
                        if title_first { working } else { &title_frame },
                        idle,
                        if sync { "\x1b[?2026l" } else { "" },
                    );
                    session.test_program_status(wire.as_bytes());
                    runtime.reconcile(
                        &session,
                        TitleProvider::Codex,
                        &[],
                        &[],
                        false,
                        Instant::now(),
                    );
                    let snapshot = runtime.snapshot(&session);
                    assert_eq!(
                        session.binding_revision(),
                        1,
                        "{title} sync={sync} first={title_first}"
                    );
                    assert_eq!(
                        snapshot.status,
                        AgentStatus::Done,
                        "{title} sync={sync} first={title_first}"
                    );
                    assert_eq!(
                        snapshot.completion_revision, 1,
                        "{title} sync={sync} first={title_first}"
                    );
                    session.kill();
                }
            }
        }
    }

    #[test]
    fn protocol_idle_is_authoritative_except_for_codex_current_binding_work() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        session.mark_turn_submitted();
        session.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
        runtime.reconcile(&session, TitleProvider::Claude, &[], &[], false, now);
        let cancelled = runtime.snapshot(&session);
        assert_eq!(cancelled.status, AgentStatus::Idle);
        assert_eq!(cancelled.completion_revision, 0);

        // A fallback Working title is not PSP Working evidence. Even when it
        // precedes the Idle report in the same drain, it cannot finish a turn.
        session.process_output("\x1b]0;◐ Task\x07\x1b]7501;state=idle\x07".as_bytes());
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            now + Duration::from_millis(1),
        );
        let idle = runtime.snapshot(&session);
        assert_eq!(idle.status, AgentStatus::Idle);
        assert_eq!(idle.completion_revision, 0);
        session.kill();
    }

    #[test]
    fn consecutive_coalesced_codex_turns_have_distinct_completion_revisions() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        session.mark_turn_submitted();
        for expected in [1, 2] {
            session.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                now + Duration::from_millis(expected),
            );
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.status, AgentStatus::Done);
            assert_eq!(snapshot.completion_revision, expected);
        }
        session.kill();
    }

    #[test]
    fn clear_or_ris_then_idle_retires_previous_codex_completion() {
        for reset in [b"\x1b]7501;state=clear\x07".as_slice(), b"\x1bc".as_slice()] {
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            session.mark_turn_submitted();
            session.test_program_status(b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07");
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                Instant::now(),
            );
            assert_eq!(runtime.snapshot(&session).status, AgentStatus::Done);
            let mut wire = reset.to_vec();
            wire.extend_from_slice(b"\x1b]7501;state=idle\x07");
            session.test_program_status(&wire);
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                Instant::now(),
            );
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.status, AgentStatus::Idle, "reset={reset:?}");
            assert_eq!(snapshot.completion_revision, 1);
            session.kill();
        }
    }

    #[test]
    fn coalesced_completion_pulses_when_newer_work_is_current() {
        for completion in ["idle", "done"] {
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            session.mark_turn_submitted();
            let wire = format!(
                "\x1b]7501;state=working\x07\x1b]7501;state={completion}\x07\x1b]7501;state=working\x07"
            );
            session.test_program_status(wire.as_bytes());
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                &[],
                &[],
                false,
                Instant::now(),
            );
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.status, AgentStatus::Working, "{completion}");
            assert_eq!(snapshot.completion_revision, 1, "{completion}");
            session.kill();
        }
    }

    #[test]
    fn completion_revision_survives_clear_or_exit_to_fallback() {
        for exited in [false, true] {
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            session.test_program_status(b"\x1b]7501;state=working\x07");
            runtime.reconcile(
                &session,
                TitleProvider::Claude,
                &[],
                &[],
                false,
                Instant::now(),
            );
            assert_eq!(runtime.snapshot(&session).completion_revision, 0);
            if exited {
                session.test_program_status(b"\x1b]7501;state=done\x07");
            } else {
                session.test_program_status(b"\x1b]7501;state=done\x07\x1b]7501;state=clear\x07");
            }
            runtime.reconcile(
                &session,
                TitleProvider::Claude,
                &[],
                &[],
                exited,
                Instant::now(),
            );
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.coverage, TerminalStatusCoverage::ProviderVisible);
            assert_eq!(snapshot.completion_revision, 1);
            session.kill();
        }
    }

    #[test]
    fn program_working_blocked_done_has_one_completion_revision() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        session.mark_turn_submitted();
        for (wire, status, completion_revision) in [
            (
                b"\x1b]7501;state=working\x07".as_slice(),
                AgentStatus::Working,
                0,
            ),
            (
                b"\x1b]7501;state=blocked\x07".as_slice(),
                AgentStatus::Blocked,
                0,
            ),
            (b"\x1b]7501;state=done\x07".as_slice(), AgentStatus::Done, 1),
        ] {
            session.test_program_status(wire);
            runtime.reconcile(&session, TitleProvider::Claude, &[], &[], false, now);
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.status, status);
            assert_eq!(snapshot.completion_revision, completion_revision);
        }
        session.kill();
    }

    mod status_user_text_tests {
        use super::{
            AgentStatus, RuntimeStatusState, TerminalSession, TerminalStatusCoverage,
            TitleProvider, fixture, fixture_in_tmux_sized,
        };
        use crate::session::PtyReceiver;
        use std::sync::Arc;
        use std::time::Instant;

        fn markers(values: &[&str]) -> Vec<String> {
            values.iter().map(|value| value.to_string()).collect()
        }

        /// The marker lists the app supplies for Claude when none are edited.
        fn builtin() -> (Vec<String>, Vec<String>) {
            (
                markers(&["esc to interrupt"]),
                markers(&["❯ 1.", "Do you want to proceed"]),
            )
        }

        fn claude_sample_with(
            text: &str,
            cursor: (usize, usize),
            working: &[String],
            blocked: &[String],
        ) -> AgentStatus {
            claude_sample_in(fixture(), text, cursor, working, blocked)
        }

        fn claude_sample_in(
            (session, _receiver): (Arc<TerminalSession>, PtyReceiver),
            text: &str,
            (cursor_row, cursor_column): (usize, usize),
            working: &[String],
            blocked: &[String],
        ) -> AgentStatus {
            session.process_output(
                format!(
                    "\x1b[2J\x1b[H\x1b]0;✳ Test pane\x07\x1b[?2004h{}\x1b[{};{}H\x1b[?25h",
                    text.replace('\n', "\r\n"),
                    cursor_row + 1,
                    cursor_column + 1,
                )
                .as_bytes(),
            );
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            runtime.reconcile(
                &session,
                TitleProvider::Claude,
                working,
                blocked,
                false,
                Instant::now(),
            );
            let status = runtime.snapshot(&session).status;
            session.kill();
            status
        }

        fn claude_sample(text: &str, cursor_row: usize, cursor_column: usize) -> AgentStatus {
            let (working, blocked) = builtin();
            claude_sample_with(text, (cursor_row, cursor_column), &working, &blocked)
        }

        /// Codex with the user's own markers, its cursor on `cursor_row` and
        /// shown or hidden.
        fn codex_sample_with(
            text: &str,
            cursor_row: usize,
            shown: bool,
            working: &[String],
            blocked: &[String],
        ) -> AgentStatus {
            codex_sample_in(fixture(), text, cursor_row, shown, working, blocked)
        }

        fn codex_sample_in(
            (session, _receiver): (Arc<TerminalSession>, PtyReceiver),
            text: &str,
            cursor_row: usize,
            shown: bool,
            working: &[String],
            blocked: &[String],
        ) -> AgentStatus {
            session.process_output(
                format!(
                    "\x1b[2J\x1b[H\x1b[?2004h{}\x1b[{};3H\x1b[?25{}",
                    text.replace('\n', "\r\n"),
                    cursor_row + 1,
                    if shown { 'h' } else { 'l' },
                )
                .as_bytes(),
            );
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            runtime.reconcile(
                &session,
                TitleProvider::Codex,
                working,
                blocked,
                false,
                Instant::now(),
            );
            let status = runtime.snapshot(&session).status;
            session.kill();
            status
        }

        #[test]
        fn codex_markers_match_outside_its_editor_but_not_in_a_draft() {
            let busy = markers(&["custom busy"]);
            let asking = markers(&["Allow this command"]);
            let footer = "  gpt-5.4 high · scratch";
            // Above the editor both still count, as before.
            let reply = format!("• Reply: custom busy, Allow this command\n\n› \n\n{footer}");
            assert_eq!(
                codex_sample_with(&reply, 2, true, &busy, &[]),
                AgentStatus::Working
            );
            assert_eq!(
                codex_sample_with(&reply, 2, true, &[], &asking),
                AgentStatus::Blocked
            );
            // A menu has no footer, and an earlier prompt above a footer frames
            // the transcript, not an editor, so the whole screen is still read.
            let menu = "Allow this command?\n› 1. Yes\n  2. No\n\n  Press enter to confirm or esc to cancel";
            assert_eq!(
                codex_sample_with(menu, 1, false, &[], &asking),
                AgentStatus::Blocked
            );
            let transcript = format!("› Earlier prompt\n\n• custom busy\n\n{footer}");
            assert_eq!(
                codex_sample_with(&transcript, 0, false, &busy, &[]),
                AgentStatus::Working
            );
            // In a draft neither counts, with the cursor shown or hidden, and a
            // `›` pasted into the draft doesn't cut the editor short.
            let draft =
                format!("Earlier output\n\n› custom busy\n  › Allow this command\n\n{footer}");
            for shown in [true, false] {
                assert_eq!(
                    codex_sample_with(&draft, 3, shown, &busy, &[]),
                    AgentStatus::Idle,
                    "shown: {shown}"
                );
                assert_eq!(
                    codex_sample_with(&draft, 3, shown, &[], &asking),
                    AgentStatus::Idle,
                    "shown: {shown}"
                );
            }
        }

        /// Since 0.179 Codex draws a line above and under its editor.
        #[test]
        fn codex_markers_do_not_match_in_a_draft_between_two_lines() {
            let asking = markers(&["Allow this command"]);
            let line = "─".repeat(40);
            let editor = |draft: &str, footer: &str| {
                format!("Earlier output\n\n{line}\n› {draft}\n{line}\n  {footer}")
            };
            let quoting = "Explain this:\n  › Allow this command";
            let own_footer = editor(quoting, "my-status · main");
            let footer = editor(quoting, "gpt-5.4 high · scratch");
            for (screen, shown) in [(&own_footer, true), (&footer, true), (&footer, false)] {
                assert_eq!(
                    codex_sample_with(screen, 4, shown, &[], &asking),
                    AgentStatus::Idle,
                    "shown: {shown}\n{screen}"
                );
            }
            let asked = footer.replace("Earlier output", "Allow this command?");
            assert_eq!(
                codex_sample_with(&asked, 4, true, &[], &asking),
                AgentStatus::Blocked
            );
        }

        /// Codex has no markers of its own. Claude's built-in `❯ 1.` counts in a reply too
        /// (`markers_match_as_written_outside_the_input_box`), a card's choices don't.
        #[test]
        fn a_card_quoted_above_a_prompt_is_not_live() {
            use super::{CLAUDE_PERMISSION, CODEX_APPROVAL};
            let edge = "─".repeat(40);
            let claude = format!("{CLAUDE_PERMISSION}\n\n{edge}\n❯ \n{edge}\n? for shortcuts");
            let row = CLAUDE_PERMISSION.lines().count() + 2;
            let own = markers(&["Shall I go on?"]);
            // With tmux's bar turned off, the agent's footer is on the last row, where the bar
            // would be. Then only the prompt tells that the card is quoted.
            let tmux = |text: &str| fixture_in_tmux_sized(80, text.lines().count() as u16);
            assert_ne!(
                claude_sample_in(tmux(&claude), &claude, (row, 2), &[], &own),
                AgentStatus::Blocked
            );
            let codex = format!("{CODEX_APPROVAL}\n\n› \n\n  gpt-5.4 high · scratch");
            let row = CODEX_APPROVAL.lines().count() + 1;
            for shown in [true, false] {
                assert_ne!(
                    codex_sample_in(tmux(&codex), &codex, row, shown, &[], &[]),
                    AgentStatus::Blocked,
                    "shown: {shown}"
                );
            }
        }

        #[test]
        fn pasted_permission_transcript_in_composer_is_not_blocked() {
            let text = "Claude Code\n────────────\n❯ Do you want to proceed?\n  1. Yes\n  3. No\n  Esc to cancel\n────────────\n? for shortcuts";
            assert_eq!(claude_sample(text, 5, 15), AgentStatus::Idle);
        }

        #[test]
        fn quoted_permission_question_in_prompt_is_not_blocked() {
            let text = "Earlier output\n────────────\n❯ Explain the phrase Do you want to proceed\n────────────\n? for shortcuts";
            assert_eq!(claude_sample(text, 2, 43), AgentStatus::Idle);
        }

        #[test]
        fn real_permission_dialog_still_blocks() {
            let text = "Do you want to proceed?\n❯ 1. Yes\n  2. Yes, and don't ask again\n  3. No\nEsc to cancel";
            assert_eq!(claude_sample(text, 1, 2), AgentStatus::Blocked);
        }

        #[test]
        fn draft_with_its_own_rule_line_is_still_removed() {
            // Draft rows sit under the prompt, two columns in. A rule typed
            // there, even one as long as the box's edges, is not an edge, so
            // the whole box is still found and left out.
            let text = "Claude Code\n────────────\n❯ Check this:\n  ────────────\n  Do you want to proceed?\n  1. Yes\n  3. No\n  Esc to cancel\n────────────\n? for shortcuts";
            assert_eq!(claude_sample(text, 7, 15), AgentStatus::Idle);
        }

        #[test]
        fn permission_form_under_a_shorter_transcript_rule_frames_no_box() {
            use crate::startup::Screen;
            // Claude 2.1.322's file permission form, from a recording, has
            // one rule above it and none below. A shorter rule higher up sits
            // right above a `❯ ` prompt in the transcript; the two rules must
            // not be read as Claude's box around the transcript.
            let text = format!(
                "Claude Code v2.1.322\n{}\n❯ Create note.txt containing hi.\n\n● Write(note.txt)\n\n{}\n Create file\n note.txt\n{dash}\n  1 hi\n{dash}\n Do you want to create note.txt?\n ❯ 1. Yes\n   2. Yes, and switch to accept edits (auto-approve file edits and common file commands) for this session (shift+tab)\n   3. No\n\n Esc to cancel · Tab to amend",
                "─".repeat(40),
                "─".repeat(60),
                dash = "╌".repeat(60),
            );
            let screen = Screen {
                text: text.clone(),
                cursor_row: 13,
                cursor_column: 1,
                cursor_visible: true,
                bracketed_paste: true,
            };
            assert_eq!(screen.claude_status_context(), None);
            assert_eq!(claude_sample(&text, 13, 1), AgentStatus::Blocked);
        }

        #[test]
        fn hidden_composer_cannot_supply_status_or_authorize_input() {
            use crate::startup::Screen;
            use crate::view::{provider_screen_status, status_screen_context};
            // In the box, and in a tmux split beside Claude.
            for (cursor_row, cursor_column) in [(5, 15), (-1, 0)] {
                let screen = Screen {
                    text: "Previous output\n────────────\n❯ Do you want to proceed?\n  1. Yes\n  3. No\n  Esc to cancel\n────────────\n? for shortcuts".to_string(),
                    cursor_row,
                    cursor_column,
                    cursor_visible: false,
                    bracketed_paste: true,
                };
                let context = status_screen_context(TitleProvider::Claude, &screen);
                assert!(!context.contains("Do you want to proceed"));
                assert_eq!(
                    provider_screen_status(TitleProvider::Claude, &context),
                    None
                );
                assert!(!context.contains("Esc to cancel"));
                assert!(screen.claude_composer_context(false).is_none());
            }
        }

        #[test]
        fn markers_match_as_written_outside_the_input_box() {
            // Built-in and edited lists alike match anywhere but the input
            // box, so a reply quoting one counts, as on master.
            let reply = "The quoted phrase is esc to interrupt\n────────────\n❯ Explain that phrase\n────────────\n? for shortcuts";
            assert_eq!(claude_sample(reply, 2, 20), AgentStatus::Working);
            let busy = markers(&["esc to interrupt", "custom busy"]);
            assert_eq!(
                claude_sample_with(reply, (2, 20), &busy, &[]),
                AgentStatus::Working
            );
            let quoted = "Reply quoted: Do you want to proceed?\n────────────\n❯ Explain the phrase\n────────────\n? for shortcuts";
            assert_eq!(claude_sample(quoted, 2, 20), AgentStatus::Blocked);
            let asking = markers(&["Do you want to proceed"]);
            assert_eq!(
                claude_sample_with(quoted, (2, 20), &[], &asking),
                AgentStatus::Blocked
            );
            // Inside the input box the user's own marker doesn't match either.
            let draft =
                "Earlier output\n────────────\n❯ custom busy\n────────────\n? for shortcuts";
            assert_eq!(
                claude_sample_with(draft, (2, 13), &markers(&["custom busy"]), &[]),
                AgentStatus::Idle
            );
        }

        #[test]
        fn grok_question_card_counts_only_while_its_footer_ends_the_screen() {
            // Grok's input box is not removed. A quoted card above the idle
            // composer is rejected because the card's footer must be the last row.
            use crate::view::provider_screen_status;
            let data: serde_json::Value =
                serde_json::from_str(include_str!("fixtures/provider-state-screens.json")).unwrap();
            let samples = &data["providers"]["grok"];
            let card = samples["blocked"]["text"].as_str().unwrap().trim_end();
            let idle = samples["idle"]["text"].as_str().unwrap();
            assert_eq!(
                provider_screen_status(TitleProvider::Grok, card),
                Some(AgentStatus::Blocked)
            );
            let quoted = format!("{card}\n\n{idle}");
            assert_eq!(provider_screen_status(TitleProvider::Grok, &quoted), None);
            // Under a tmux status bar the card isn't read, and the Working
            // that Grok's title reports stands, as on master.
            let tmux = format!(
                "{card}\n[0] 0:grok*                              \"host\" 14:32 29-Oct-26"
            );
            assert_eq!(provider_screen_status(TitleProvider::Grok, &tmux), None);
        }

        fn provider_fixture(provider: &str, state: &str, expected: AgentStatus) {
            use crate::session::{CommandSpec, LaunchBinding, TerminalSession};
            use std::time::Duration;
            let data: serde_json::Value =
                serde_json::from_str(include_str!("fixtures/provider-state-screens.json")).unwrap();
            let provider_kind = match provider {
                "claude" => TitleProvider::Claude,
                "grok" => TitleProvider::Grok,
                _ => unreachable!(),
            };
            let samples = &data["providers"][provider];
            #[cfg(windows)]
            let command = CommandSpec::program(
                "cmd.exe",
                vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
            );
            #[cfg(unix)]
            let command = CommandSpec::program("/bin/cat", vec![]);
            let (session, _receiver) =
                TerminalSession::spawn(command.with_binding(LaunchBinding::Known(None)), 120, 40)
                    .unwrap();
            let draw = |sample: &serde_json::Value| {
                let mut wire = format!(
                    "\x1b[2J\x1b[H\x1b]0;{}\x07",
                    sample["title"].as_str().unwrap()
                );
                for (row, line) in sample["text"].as_str().unwrap().lines().enumerate() {
                    wire.push_str(&format!("\x1b[{};1H{line}", row + 1));
                }
                wire.push_str(if sample["bracketed_paste"].as_bool().unwrap() {
                    "\x1b[?2004h"
                } else {
                    "\x1b[?2004l"
                });
                wire.push_str(&format!(
                    "\x1b[{};{}H",
                    sample["cursor_row"].as_i64().unwrap() + 1,
                    sample["cursor_column"].as_u64().unwrap() + 1
                ));
                wire.push_str(if sample["cursor_visible"].as_bool().unwrap() {
                    "\x1b[?25h"
                } else {
                    "\x1b[?25l"
                });
                session.process_output(wire.as_bytes());
            };
            let (working, blocked) = if provider == "claude" {
                builtin()
            } else {
                (vec![], vec![])
            };
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let now = Instant::now();
            draw(&samples["idle"]);
            runtime.reconcile(&session, provider_kind, &working, &blocked, false, now);
            if state != "idle" {
                session.mark_turn_submitted();
                draw(&samples[if state == "done" { "working" } else { state }]);
                runtime.reconcile(
                    &session,
                    provider_kind,
                    &working,
                    &blocked,
                    false,
                    now + Duration::from_millis(100),
                );
            }
            if state == "done" {
                draw(&samples["done"]);
                runtime.reconcile(
                    &session,
                    provider_kind,
                    &working,
                    &blocked,
                    false,
                    now + Duration::from_millis(200),
                );
            }
            let snapshot = runtime.snapshot(&session);
            assert_eq!(snapshot.status, expected, "{provider} {state}");
            if state == "done" {
                assert!(snapshot.completion_ready);
            }
            session.kill();
        }

        macro_rules! fixture_test {
            ($name:ident, $provider:literal, $state:literal, $expected:ident) => {
                #[test]
                fn $name() {
                    provider_fixture($provider, $state, AgentStatus::$expected);
                }
            };
        }
        fixture_test!(claude_idle_fixture, "claude", "idle", Idle);
        fixture_test!(claude_working_fixture, "claude", "working", Working);
        fixture_test!(claude_blocked_fixture, "claude", "blocked", Blocked);
        fixture_test!(claude_done_fixture, "claude", "done", Done);
        fixture_test!(grok_idle_fixture, "grok", "idle", Idle);
        fixture_test!(grok_working_fixture, "grok", "working", Working);
        fixture_test!(grok_blocked_fixture, "grok", "blocked", Blocked);
        fixture_test!(grok_done_fixture, "grok", "done", Done);

        /// Probe screens for Claude 2.1.312 in the 80×24 `fixture` pane, laid
        /// out like the AskUserQuestion capture: a dialog replaces the input
        /// box under a full-width rule. Dialog strings are as the CLI composes
        /// them; the file name, command and host are placeholders.
        const HEADER: &str = "\n ▐▛███▛█   Claude Code v2.1.312\n▝▜██████▀  Sonnet 5.5 · Claude Team\n ▝▝   ▝▝   [project]\n\n❯ Update the parser, then check its docs.\n";
        const TMUX_BAR: &str =
            "[0] 0:claude*                                        \"host\" 14:32 29-Oct-26";
        const IDLE_FOOTER: &str = "  ? for shortcuts";
        const BUSY_FOOTER: &str = "  ⏵⏵ accept edits on (shift+tab to cycle) · esc to interrupt";

        fn rule() -> String {
            "─".repeat(80)
        }

        fn input_box(draft: &str, footer: &str) -> String {
            let rule = rule();
            format!("{rule}\n❯ {draft}\n{rule}\n{footer}")
        }

        fn idle_screen(draft: &str) -> String {
            format!("{HEADER}\n{}", input_box(draft, IDLE_FOOTER))
        }

        fn working_screen(spinner: &str, draft: &str) -> String {
            format!(
                "{HEADER}\n{spinner} Scheming… (3s · ↑ 1.2k tokens)\n\n{}",
                input_box(draft, BUSY_FOOTER)
            )
        }

        fn finished_screen(draft: &str) -> String {
            format!(
                "{HEADER}\n● Done.\n\n✻ Baked for 4s · done 6:51 AM\n\n{}",
                input_box(draft, IDLE_FOOTER)
            )
        }

        fn dialog_screen(dialog: &str) -> String {
            format!("{HEADER}\n● Update(src/parser.rs)\n\n{}\n{dialog}", rule())
        }

        /// Each Claude 2.1.312 dialog that shows numbered choices, by name.
        fn dialogs() -> Vec<(&'static str, String)> {
            let dashed = "╌".repeat(80);
            let edit = |question: &str| {
                format!(
                    " Edit file\n src/parser.rs\n{dashed}\n 12 -    let value = parse(input);\n 12 +    let value = parse(input)?;\n{dashed}\n {question}\n ❯ 1. Yes\n   2. Yes, allow all edits during this session (shift+tab)\n   3. No\n\n Esc to cancel · Tab to amend"
                )
            };
            vec![
                ("edit", edit("Do you want to make this edit to parser.rs?")),
                ("create", edit("Do you want to create parser.rs?")),
                ("overwrite", edit("Do you want to overwrite parser.rs?")),
                ("write", edit("Do you want to write to parser.rs?")),
                (
                    "fetch",
                    " Fetch\n\n   https://example.com/docs\n   Claude wants to fetch content from example.com\n\n Do you want to allow Claude to fetch this content?\n ❯ 1. Yes\n   2. Yes, and don't ask again for example.com\n   3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel".to_string(),
                ),
                (
                    "plan",
                    " Ready to code?\n\n Here is Claude's plan:\n ╭────────────────────────────────╮\n │ 1. Fix the parser's error path │\n ╰────────────────────────────────╯\n\n Claude has written up a plan and is ready to execute. Would you like to\n proceed?\n\n ❯ 1. Yes, and auto-accept edits\n   2. Yes, and manually approve edits\n   3. No, keep planning".to_string(),
                ),
                (
                    "network",
                    " Network request\n\n   Host: registry.example.com\n\n Do you want to allow this connection?\n ❯ 1. Yes\n   2. Yes, and don't ask again for registry.example.com\n   3. No\n\n Esc to cancel".to_string(),
                ),
                (
                    "bash",
                    " Bash command\n\n   cargo test --workspace\n   Run the test suite\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for cargo test commands in [project]\n   3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel · Tab to amend · ctrl+e to explain".to_string(),
                ),
                // A narrow pane wraps the question card's hint, which then
                // misses the strict parser; its choice row still counts.
                (
                    "narrow question",
                    format!(
                        " ☐ Parser\n\n Which fix do you want?\n\n ❯ 1. Return an error\n   2. Fall back to the default\n   3. Type something.\n{}\n   4. Chat about this\n\n Enter to select · ↑/↓ to\n navigate · Esc to cancel",
                        rule()
                    ),
                ),
            ]
        }

        /// Draw one screen with Claude's paste mode on: the cursor sits in the
        /// input box when there is one and is hidden otherwise. `None` sends no
        /// title, as in a tmux pane.
        fn draw(session: &crate::session::TerminalSession, title: Option<&str>, screen: &str) {
            let mut wire = "\x1b[2J\x1b[H".to_string();
            if let Some(title) = title {
                wire.push_str(&format!("\x1b]0;{title}\x07"));
            }
            wire.push_str("\x1b[?2004h");
            let rows: Vec<_> = screen.lines().collect();
            for (row, line) in rows.iter().enumerate() {
                wire.push_str(&format!("\x1b[{};1H{line}", row + 1));
            }
            let composer = (1..rows.len())
                .rev()
                .find(|&row| rows[row].starts_with("❯ ") && rows[row - 1] == rule());
            wire.push_str(&match composer {
                Some(row) => format!("\x1b[{};3H\x1b[?25h", row + 1),
                None => "\x1b[H\x1b[?25l".to_string(),
            });
            session.process_output(wire.as_bytes());
        }

        /// Reconcile each `(title, screen)` step 100 ms apart with Claude's
        /// built-in markers, submitting the turn after the first step as its
        /// Enter would. Returns each step's status.
        fn probe(steps: &[(Option<&str>, String)]) -> Vec<AgentStatus> {
            use std::time::Duration;
            let (working, blocked) = builtin();
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let mut seen = Vec::new();
            for (index, (title, screen)) in steps.iter().enumerate() {
                if index == 1 {
                    session.mark_turn_submitted();
                }
                draw(&session, *title, screen);
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    start + Duration::from_millis(100 * index as u64),
                );
                seen.push(runtime.snapshot(&session).status);
            }
            session.kill();
            seen
        }

        #[test]
        fn every_numbered_permission_dialog_reads_blocked() {
            use crate::view::status_screen_context;
            for (name, dialog) in dialogs() {
                let screen = dialog_screen(&dialog);
                // No dialog passes for the input box: its choice row is kept.
                let (session, _receiver) = fixture();
                draw(&session, None, &screen);
                let captured = session.startup_screen();
                assert!(
                    status_screen_context(TitleProvider::Claude, &captured).contains("❯ 1. "),
                    "{name}"
                );
                session.kill();
                // Claude can leave an idle-shaped title up behind the form,
                // where missing its `❯ 1.` row would latch a false Done.
                for title in ["✳ Update parser", "◑ Update parser"] {
                    assert_eq!(
                        probe(&[
                            (Some("✳ Claude Code"), idle_screen("")),
                            (Some("◑ Update parser"), working_screen("✶", "")),
                            (Some(title), screen.clone()),
                        ]),
                        [
                            AgentStatus::Idle,
                            AgentStatus::Working,
                            AgentStatus::Blocked
                        ],
                        "{name} under {title}"
                    );
                }
            }
        }

        /// Claude reports `done` when a turn ends, whatever the turn left running.
        /// A Done here would alert and float the pane while it waits on subagents. The
        /// rows are real ones captured from Claude 2.1.318.
        #[test]
        fn a_finished_turn_holds_at_working_beside_background_work() {
            use crate::view::{BACKGROUND_WAKE_GRACE, TerminalStatusReason};
            use muxel_core::control::BackgroundWork;
            use std::time::Duration;
            let (working, blocked) = builtin();
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let mut report = |at: u64, row: &str, footer: &str, state: Option<&[u8]>| {
                let screen = format!(
                    "{HEADER}\n● Waiting on the eight checks.\n\n{row}\n\n{}\n❯ \n{}\n  {footer}",
                    rule(),
                    rule()
                );
                draw(&session, Some("✳ Waiting on checks"), &screen);
                if let Some(state) = state {
                    session.test_program_status(state);
                }
                let now = start + Duration::from_secs(at);
                let (_, deadline) = runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    now,
                );
                (runtime.snapshot(&session), deadline, now)
            };
            const WORKING: &[u8] = b"\x1b]7501;state=working\x07";
            const DONE: &[u8] = b"\x1b]7501;state=done\x07";
            const BUSY: &str = "✻ Brewing… (27m 39s · 12.3k tokens)";
            const RUNNING: &str = "✻ Brewed for 27m 40s · done 5:42 AM · 1 shell still running";
            const BACKGROUND: &str =
                "⏵⏵ auto mode on · 1 shell · /tasks to see subagents · ← 4 agents";
            const NOTHING: &str = "⏵⏵ auto mode on (shift+tab to cycle) · ← 4 agents";

            report(0, BUSY, BACKGROUND, Some(WORKING));
            let (held, deadline, now) = report(1, RUNNING, BACKGROUND, Some(DONE));
            assert_eq!(held.status, AgentStatus::Working);
            assert_eq!(held.reason, TerminalStatusReason::BackgroundWork);
            assert_eq!(held.coverage, TerminalStatusCoverage::ProgramStatus);
            assert!(held.attributable);
            assert_eq!(
                held.background,
                Some(BackgroundWork {
                    shells: 1,
                    subagents: true,
                    ..Default::default()
                })
            );
            assert_eq!(held.completion_revision, 0, "a count would float the pane");
            assert!(
                deadline.is_some_and(|at| at > now),
                "the limit needs a wake"
            );

            // The listed work ends. The agent gets a moment to wake before this reads done.
            let (waiting, deadline, now) = report(60, "● Done.", NOTHING, None);
            assert_eq!(waiting.status, AgentStatus::Working);
            assert_eq!(waiting.background, None);
            assert_eq!(deadline, Some(now + BACKGROUND_WAKE_GRACE));

            // It does wake, finishes, and that is the one completion.
            let (awake, _, _) = report(61, BUSY, NOTHING, Some(WORKING));
            assert_eq!(awake.status, AgentStatus::Working);
            assert_eq!(awake.reason, TerminalStatusReason::ProgramStatus(None));
            let (finished, _, _) =
                report(62, "✻ Worked for 12s · done 5:43 AM", NOTHING, Some(DONE));
            assert_eq!(finished.status, AgentStatus::Done);
            assert_eq!(finished.reason, TerminalStatusReason::ProgramStatus(None));
            assert_eq!(finished.completion_revision, 1);

            // No wake comes: the release itself is the change of status.
            report(70, BUSY, BACKGROUND, Some(WORKING));
            report(71, RUNNING, BACKGROUND, Some(DONE));
            report(90, "● Done.", NOTHING, None);
            let (released, _, _) = report(96, "● Done.", NOTHING, None);
            assert_eq!(released.status, AgentStatus::Done);

            // A count left on screen above an empty footer says nothing.
            report(100, BUSY, NOTHING, Some(WORKING));
            let (stale, _, _) = report(101, RUNNING, NOTHING, Some(DONE));
            assert_eq!(stale.status, AgentStatus::Done);
            assert_eq!(stale.background, None);

            // A failed turn needs looking at, whatever it left behind.
            report(110, BUSY, BACKGROUND, Some(WORKING));
            let (failed, _, _) =
                report(111, RUNNING, BACKGROUND, Some(b"\x1b]7501;state=error\x07"));
            assert_eq!(failed.status, AgentStatus::Done);
            assert_eq!(failed.reason, TerminalStatusReason::ProgramStatusError);
            session.kill();
        }

        // Claude 2.1.358. The count on the finished row can outlive the
        // shell. Only the footer below the live box says what's running now.
        const SHELL_DONE: &str = "✻ Worked for 23s · done 6:36 AM · 1 shell still running";
        const SHELL_FOOTER: &str = "⏵⏵ auto mode on · 1 shell · ← 5 agents · ↓ to manage";
        const SHELL_BUSY: &str = "⏵⏵ auto mode on · 1 shell · esc to interrupt";

        fn shell_screen(activity: &str, footer: &str) -> String {
            format!(
                "❯ Check the build.\n\n● Checked.\n\n{activity}\n\n{}",
                input_box("", &format!("  [project]\n  {footer}"))
            )
        }

        fn shell_reader(
            session: &TerminalSession,
        ) -> impl FnMut(u64, Option<&str>) -> (crate::view::TerminalRuntimeSnapshot, Option<Instant>) + '_
        {
            use std::time::Duration;
            let (working, blocked) = builtin();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            session.mark_turn_submitted();
            session.test_program_status(b"\x1b]7501;state=working\x07");
            move |ms, screen| {
                if let Some(screen) = screen {
                    draw(session, None, screen);
                }
                let (_, deadline) = runtime.reconcile(
                    session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    start + Duration::from_millis(ms),
                );
                (runtime.snapshot(session), deadline)
            }
        }

        #[test]
        fn claude_shell_turn_releases_the_prompt_once_after_a_stable_finish() {
            use crate::send_check::Agent;
            use crate::view::TerminalStatusReason;
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            let busy = shell_screen(SHELL_DONE, SHELL_BUSY);
            read(0, Some(&busy));
            assert_eq!(read(5000, None).0.status, AgentStatus::Working);
            // The interrupt hint returns just as the timer fires, inside
            // the scan throttle. The older screen can't free the prompt.
            read(5100, Some(&done));
            read(8099, Some(&done));
            assert_eq!(read(8100, Some(&busy)).0.status, AgentStatus::Working);
            assert_eq!(read(9000, None).0.completion_revision, 0);
            let (pending, deadline) = read(9100, Some(&done));
            assert_eq!(pending.status, AgentStatus::Working);
            assert!(deadline.is_some(), "a silent pane needs a wake");
            assert_eq!(read(12099, None).0.status, AgentStatus::Working);
            let (finished, deadline) = read(12100, None);
            assert_eq!(finished.status, AgentStatus::Done);
            assert_eq!(finished.reason, TerminalStatusReason::ProviderScreen);
            assert!(finished.is_attributable_to(session.binding_revision()));
            assert!(finished.completion_ready);
            assert_eq!(finished.completion_revision, 1);
            assert_eq!(finished.background.unwrap().shells, 1);
            assert_eq!(deadline, None);
            assert_eq!(
                session
                    .send_screen()
                    .refusal(Agent::Claude, false, session.since_enter()),
                None
            );
            let same = read(13000, Some(&done)).0;
            assert_eq!(same.snapshot_seq, finished.snapshot_seq);
            let recap = done.replace("1 shell", "2 shells").replace(
                "still running",
                "still running\n\n※ recap: The checks\npassed.",
            );
            let updated = read(13100, Some(&recap)).0;
            assert_eq!(updated.status, AgentStatus::Done);
            assert_eq!(updated.background.unwrap().shells, 2);
            assert_eq!(updated.completion_revision, 1);

            session.kill();
        }

        #[test]
        fn claude_shell_review_return_to_the_live_prompt_wakes_a_quiet_pane() {
            let (session, _receiver) = fixture();
            let events = session.runtime_events();
            let mut read = shell_reader(&session);
            session.process_output("\r\n".repeat(40).as_bytes());
            session.set_display_offset(2);
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            assert_eq!(read(0, Some(&done)).0.status, AgentStatus::Working);
            assert_ne!(session.grid_metrics().1, 0);
            let _ = events.try_recv();
            session.set_display_offset(1);
            assert!(events.is_empty());
            session.set_display_offset(0);
            assert_eq!(events.try_recv(), Ok(()), "scrollbar");
            read(100, None);
            assert_eq!(read(3100, None).0.status, AgentStatus::Done);

            session.scroll_wheel(2.0, 1.0, 0, 0);
            assert_eq!(read(3200, None).0.status, AgentStatus::Working);
            session.scroll_wheel(-1.0, 1.0, 0, 0);
            assert!(events.is_empty());
            session.scroll_wheel(-5.0, 1.0, 0, 0);
            assert_eq!(events.try_recv(), Ok(()), "wheel past the bottom");
            session.scroll_wheel(-1.0, 1.0, 0, 0);
            assert!(events.is_empty());
            assert_eq!(read(3300, None).0.status, AgentStatus::Working);
            let back = read(6300, None).0;
            assert_eq!(back.status, AgentStatus::Done);
            assert_eq!(back.completion_revision, 1);
            session.kill();
        }

        #[test]
        fn claude_shell_review_live_footer_stops_a_send_before_the_next_status_scan() {
            use crate::send_check::Agent;
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            read(0, Some(&done));
            read(3000, Some(&done));
            let busy = shell_screen(SHELL_DONE, SHELL_BUSY);
            assert_eq!(read(3001, Some(&busy)).0.status, AgentStatus::Done);
            let screen = session.send_screen();
            assert!(
                screen
                    .refusal(Agent::Claude, false, session.since_enter())
                    .is_some()
            );
            session.kill();
        }

        #[test]
        fn claude_shell_review_bare_enter_does_not_count_a_late_done_twice() {
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            for intervening_read in [true, false] {
                let (session, _receiver) = fixture();
                let mut read = shell_reader(&session);
                read(0, Some(&done));
                assert_eq!(read(3000, None).0.completion_revision, 1);
                session.mark_turn_submitted();
                if intervening_read {
                    assert_eq!(read(3100, None).0.status, AgentStatus::Working);
                    assert_eq!(read(3200, Some(&done)).0.status, AgentStatus::Working);
                }
                session.test_program_status(b"\x1b]7501;state=done\x07");
                let late = read(3300, None).0;
                assert_eq!(late.status, AgentStatus::Done);
                assert_eq!(late.completion_revision, 1);
                session.test_program_status(b"\x1b]7501;state=working\x07");
                read(3400, None);
                session.test_program_status(b"\x1b]7501;state=done\x07");
                assert_eq!(read(3500, None).0.completion_revision, 2);
                session.kill();
            }
        }

        #[test]
        fn claude_shell_settle_a_new_report_restarts_the_three_seconds() {
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            read(0, Some(&done));
            session.test_program_status(b"\x1b]7501;state=working\x07");
            read(1000, Some(&done));
            assert_eq!(read(3999, None).0.status, AgentStatus::Working);
            assert_eq!(read(4000, None).0.status, AgentStatus::Done);
            session.kill();
        }

        #[test]
        fn claude_shell_turn_needs_a_current_finish_and_a_live_prompt() {
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            for (i, screen) in [
                shell_screen(SHELL_DONE, ""),
                shell_screen(&format!("{SHELL_DONE}\n❯ Next task."), SHELL_FOOTER),
                shell_screen("✻ Reading… (12s · ↑ 45 tokens)", SHELL_FOOTER),
                done.replace("❯ \n", "Menu\n"),
            ]
            .iter()
            .enumerate()
            {
                let ms = i as u64 * 6000;
                read(ms, Some(screen));
                assert_eq!(read(ms + 5000, None).0.status, AgentStatus::Working);
            }
            session.process_output("\r\n".repeat(40).as_bytes());
            read(24000, Some(&done));
            session.set_display_offset(2);
            assert_ne!(session.grid_metrics().1, 0);
            read(25000, None);
            assert_eq!(read(30000, None).0.status, AgentStatus::Working);
            session.set_display_offset(0);
            read(31000, None);
            assert_eq!(read(35000, None).0.status, AgentStatus::Done);
            session.kill();

            let (tmux, _receiver) = super::fixture_in_tmux();
            let mut read = shell_reader(&tmux);
            read(0, Some(&done));
            assert_eq!(read(5000, None).0.status, AgentStatus::Working);
            tmux.kill();
        }

        #[test]
        fn claude_shell_settle_text_after_the_footer_does_not_block_a_send() {
            use crate::send_check::Agent;
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            let done = shell_screen(
                SHELL_DONE,
                &format!("{SHELL_FOOTER}\n  stale esc to interrupt"),
            );
            read(0, Some(&done));
            assert_eq!(read(3000, None).0.status, AgentStatus::Done);
            let screen = session.send_screen();
            assert_eq!(
                screen.refusal(Agent::Claude, false, session.since_enter()),
                None
            );
            assert_eq!(screen.enter_refusal(Agent::Claude, false, "continue"), None);
            session.kill();
        }

        #[test]
        fn claude_shell_settle_wrapped_interrupt_hint_keeps_working_and_blocks_send() {
            use crate::send_check::{Agent, SendRefusal};
            for footer in [
                "⏵⏵ auto mode on (shift+tab to cycle) · 1 shell\n  · esc to interrupt",
                "⏵⏵ auto mode on (shift+tab to cycle) · 1 shell ·\n  esc to interrupt",
                "⏵⏵ auto mode on (shift+tab to cycle)\n  · 1 shell\n  · esc to interrupt",
            ] {
                let (session, _receiver) = fixture();
                let mut read = shell_reader(&session);
                let busy = shell_screen(SHELL_DONE, footer);
                read(0, Some(&busy));
                assert_eq!(read(5000, None).0.status, AgentStatus::Working, "{footer}");
                let screen = session.send_screen();
                assert_eq!(
                    screen.refusal(Agent::Claude, false, session.since_enter()),
                    Some(SendRefusal::Working),
                    "{footer}"
                );
                assert_eq!(
                    screen.enter_refusal(Agent::Claude, false, "continue"),
                    Some(SendRefusal::Working),
                    "{footer}"
                );
                session.kill();
            }
        }

        #[test]
        fn claude_shell_settle_bare_enter_needs_no_redraw_or_native_done() {
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            read(0, Some(&shell_screen(SHELL_DONE, SHELL_FOOTER)));
            assert_eq!(read(3000, None).0.completion_revision, 1);
            session.mark_turn_submitted();
            let (pending, wake) = read(3100, None);
            assert_eq!(pending.status, AgentStatus::Working);
            assert!(wake.is_some());
            assert_eq!(read(6099, None).0.status, AgentStatus::Working);
            let back = read(6100, None).0;
            assert_eq!(back.status, AgentStatus::Done);
            assert_eq!(back.completion_revision, 1);
            session.kill();
        }

        #[test]
        fn claude_shell_settle_a_report_under_a_cover_cannot_rearm_attention() {
            let (session, _receiver) = fixture();
            let mut read = shell_reader(&session);
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            read(0, Some(&done));
            assert_eq!(read(3000, None).0.completion_revision, 1);
            assert!(!read(3100, Some("Loading…")).0.attributable);
            session.test_program_status(b"\x1b]7501;state=working\x07");
            let covered = read(3200, None).0;
            read(7000, Some(&done));
            let pending = read(9999, None).0;
            let back = read(10000, None).0;
            assert_eq!(back.status, AgentStatus::Done);
            assert_eq!(back.completion_revision, 1);
            assert_eq!(pending.status, AgentStatus::Working);
            assert!(!covered.attributable && !pending.attributable);
            assert!(back.attributable);
            session.test_program_status(b"\x1b]7501;state=done\x07");
            assert_eq!(read(11000, None).0.completion_revision, 1);
            session.kill();
        }

        #[test]
        fn claude_shell_settle_identical_replies_count_when_work_was_visible() {
            let done = shell_screen(SHELL_DONE, SHELL_FOOTER);
            for work in [
                shell_screen(SHELL_DONE, SHELL_BUSY),
                shell_screen(&format!("{SHELL_DONE}\n❯ Next task."), SHELL_FOOTER),
            ] {
                let (session, _receiver) = fixture();
                let mut read = shell_reader(&session);
                read(0, Some(&done));
                assert_eq!(read(3000, None).0.completion_revision, 1);
                assert_eq!(read(3100, Some(&work)).0.status, AgentStatus::Working);
                read(3200, Some(&done));
                let second = read(6200, None).0;
                assert_eq!(second.status, AgentStatus::Done);
                assert_eq!(second.completion_revision, 2);
                session.test_program_status(b"\x1b]7501;state=done\x07");
                assert_eq!(read(6300, None).0.completion_revision, 2);
                session.kill();
            }
        }

        #[test]
        fn claude_shell_settle_only_a_start_after_a_native_end_is_new_work() {
            for (reports, expected) in [
                ("working\x07\x1b]7501;state=done", 1),
                ("done\x07\x1b]7501;state=working", 1),
                ("idle\x07\x1b]7501;state=working", 1),
                ("done\x07\x1b]7501;state=working\x07\x1b]7501;state=done", 2),
            ] {
                let (session, _receiver) = fixture();
                let mut read = shell_reader(&session);
                read(0, Some(&shell_screen(SHELL_DONE, SHELL_FOOTER)));
                assert_eq!(read(4000, None).0.completion_revision, 1);
                session.test_program_status(format!("\x1b]7501;state={reports}\x07").as_bytes());
                assert_eq!(
                    read(5000, None).0.completion_revision,
                    expected,
                    "{reports:?}"
                );
                session.kill();
            }
        }

        /// Shell and monitor listings finish normally; only subagents get a hold.
        #[test]
        fn only_subagents_hold_a_finished_turn() {
            use crate::view::{BACKGROUND_HOLD, TerminalStatusReason};
            use std::time::Duration;
            let (working, blocked) = builtin();
            for (footer, limited) in [
                ("⏵⏵ auto mode on · 1 shell · ← 4 agents", true),
                ("⏵⏵ auto mode on · 1 monitor · ← 4 agents", true),
                (
                    "⏵⏵ auto mode on (shift+tab to cycle) · /tasks to see subagents · ← 4 agents",
                    false,
                ),
            ] {
                let (session, _receiver) = fixture();
                let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
                let start = Instant::now();
                let screen = format!(
                    "{HEADER}\n● Left it running.\n\n{}\n❯ \n{}\n  {footer}",
                    rule(),
                    rule()
                );
                let mut sample = |at: Duration, state: Option<&[u8]>| {
                    draw(&session, Some("✳ Left it running"), &screen);
                    if let Some(state) = state {
                        session.test_program_status(state);
                    }
                    runtime.reconcile(
                        &session,
                        TitleProvider::Claude,
                        &working,
                        &blocked,
                        false,
                        start + at,
                    );
                    runtime.snapshot(&session)
                };
                sample(Duration::ZERO, Some(b"\x1b]7501;state=working\x07"));
                let ended = Duration::from_secs(1);
                let held = sample(ended, Some(b"\x1b]7501;state=done\x07"));
                let status = if limited {
                    AgentStatus::Done
                } else {
                    AgentStatus::Working
                };
                assert_eq!(held.status, status, "{footer}");
                assert_eq!(held.completion_revision, u64::from(limited));
                assert!(
                    held.background.is_some(),
                    "counts remain after foreground completion"
                );
                let near = sample(ended + BACKGROUND_HOLD - Duration::from_secs(1), None);
                assert_eq!(near.status, status, "{footer}");
                let past = sample(ended + BACKGROUND_HOLD, None);
                assert_eq!(past.status, AgentStatus::Done, "{footer}");
                assert_eq!(past.reason, TerminalStatusReason::ProgramStatus(None));
                assert!(past.background.is_some(), "the row still lists the work");
                session.kill();
            }
        }

        /// `/clear` and `/resume` switch the conversation while subagents live on. The
        /// next turn's own report decides. Between turns no title reads Working, the only
        /// thing that would confirm the footer, so nothing else can release the guard.
        #[test]
        fn a_finished_turn_still_holds_after_a_conversation_switch() {
            use crate::view::TerminalStatusReason;
            use std::time::{Duration, SystemTime};
            let (working, blocked) = builtin();
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let screen = format!(
                "{HEADER}\n● Sure.\n\n{}\n❯ \n{}\n  ⏵⏵ auto mode on · /tasks to see subagents · ← 4 agents",
                rule(),
                rule()
            );
            let mut sample = |at: u64, state: Option<&[u8]>| {
                draw(&session, Some("Sure"), &screen);
                if let Some(state) = state {
                    session.test_program_status(state);
                }
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    start + Duration::from_secs(at),
                );
                runtime.snapshot(&session)
            };
            let hook = SystemTime::now() - Duration::from_secs(30);
            session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
            let during = sample(0, None);
            assert_eq!(
                during.status,
                AgentStatus::Working,
                "the old row still reads as work"
            );
            assert!(!during.attributable);

            session.mark_turn_submitted();
            sample(1, Some(b"\x1b]7501;state=working\x07"));
            let held = sample(2, Some(b"\x1b]7501;state=done\x07"));
            assert_eq!(held.status, AgentStatus::Working);
            assert_eq!(held.reason, TerminalStatusReason::BackgroundWork);
            assert!(held.attributable, "this is the new conversation's own turn");
            assert_eq!(held.completion_revision, 0, "a count would float the pane");
            session.kill();
        }

        /// A foreground marker must not become the background-only control exception.
        #[test]
        fn foreground_markers_prevent_a_background_only_hold() {
            for (marker, expected) in [
                ("FOREGROUND_BUSY", AgentStatus::Working),
                ("FOREGROUND_PERMISSION", AgentStatus::Blocked),
            ] {
                let (session, _receiver) = fixture();
                let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
                let screen = format!(
                    "{HEADER}\n{marker}\n\n{}\n❯ \n{}\n  ⏵⏵ auto mode on · 1 shell · ← 4 agents",
                    rule(),
                    rule()
                );
                draw(&session, None, &screen);
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &["FOREGROUND_BUSY".into()],
                    &["FOREGROUND_PERMISSION".into()],
                    false,
                    Instant::now(),
                );
                let observed = runtime.snapshot(&session);
                assert_eq!(observed.status, expected);
                assert_ne!(
                    observed.reason,
                    crate::view::TerminalStatusReason::BackgroundWork
                );
                assert!(!runtime.background_hold.holding);
                assert!(observed.background.is_some());
                session.kill();
            }
        }

        /// A switch leaves no report until the next turn, and between turns no title reads
        /// Working, the only thing that would confirm a footer. So the footer alone must
        /// not pin the pane busy: shell metadata leaves its composer free immediately.
        #[test]
        fn listed_work_after_a_switch_leaves_the_composer_free() {
            use crate::view::BACKGROUND_HOLD;
            use std::time::{Duration, SystemTime};
            let (working, blocked) = builtin();
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let screen = format!(
                "{HEADER}\n> /clear\n\n{}\n❯ \n{}\n  ⏵⏵ auto mode on · 1 shell · ← 4 agents",
                rule(),
                rule()
            );
            let hook = SystemTime::now() - Duration::from_secs(30);
            session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
            let mut sample = |at: Duration| {
                draw(&session, Some("Claude Code"), &screen);
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    start + at,
                );
                runtime.snapshot(&session)
            };
            let cleared = sample(Duration::ZERO);
            assert_eq!(cleared.status, AgentStatus::Idle);
            assert!(
                cleared.background.is_some(),
                "current metadata keeps the composer free"
            );
            assert_eq!(cleared.completion_revision, 0, "no turn ran");
            let past = sample(BACKGROUND_HOLD + Duration::from_secs(1));
            assert_ne!(past.status, AgentStatus::Working, "a dev server isn't work");
            assert!(past.background.is_some());
            assert_eq!(past.completion_revision, 0, "no turn ran");
            session.kill();
        }

        /// The binding switch clears the old report, so one read while the switch settles
        /// is this conversation's own. It holds as it would a moment later.
        #[test]
        fn a_report_during_a_switch_settle_holds_too() {
            use crate::listener::SWITCH_SLACK;
            use crate::session::PtyOutput;
            use crate::view::TerminalStatusReason;
            use std::time::{Duration, SystemTime};
            let (working, blocked) = builtin();
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let screen = format!(
                "{HEADER}\n● Sure.\n\n{}\n❯ \n{}\n  ⏵⏵ auto mode on · /tasks to see subagents · ← 4 agents",
                rule(),
                rule()
            );
            let hook = SystemTime::now();
            session.provider_switched_at(hook, hook, hook);
            // A title read inside the window can't end the settle.
            draw(&session, Some("Sure"), &screen);
            session.mark_turn_submitted();
            let mut report = |state: &str, after_ms: u64| {
                let mut output = PtyOutput::default();
                output.push(
                    format!("\x1b]7501;state={state}\x07").as_bytes(),
                    hook + SWITCH_SLACK + Duration::from_millis(after_ms),
                );
                session.process_drained(&output);
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    start + Duration::from_millis(after_ms),
                );
                runtime.snapshot(&session)
            };
            report("working", 100);
            let held = report("done", 200);
            assert_eq!(held.status, AgentStatus::Working);
            assert_eq!(held.reason, TerminalStatusReason::BackgroundWork);
            assert_eq!(held.completion_revision, 0, "a count would float the pane");
            session.kill();
        }

        /// A pane in tmux gets no report, only titles. Same rule.
        #[test]
        fn a_finished_turn_holds_without_a_program_report_too() {
            use crate::view::{BACKGROUND_HOLD, TerminalStatusReason};
            use std::time::Duration;
            let (working, blocked) = builtin();
            let (session, _receiver) = fixture();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let screen = format!(
                "{HEADER}\n● Left it running.\n\n{}\n❯ \n{}\n  ⏵⏵ auto mode on · /tasks to see subagents · ← 4 agents",
                rule(),
                rule()
            );
            session.mark_turn_submitted();
            let mut sample = |at: Duration, title: &str| {
                draw(&session, Some(title), &screen);
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    start + at,
                );
                runtime.snapshot(&session)
            };
            sample(Duration::ZERO, "⠂ Left it running");
            let ended = Duration::from_secs(1);
            let held = sample(ended, "✳ Left it running");
            assert_eq!(held.status, AgentStatus::Working);
            assert_eq!(held.reason, TerminalStatusReason::BackgroundWork);
            let past = sample(ended + BACKGROUND_HOLD, "✳ Left it running");
            assert_eq!(past.status, AgentStatus::Done);
            assert!(past.background.is_some());
            session.kill();
        }

        /// Real footers from Claude 2.1.318, including every permission mode and a
        /// row a narrow pane cut short. `← 4 agents` is on all of them, idle or not.
        #[test]
        fn claude_footers_say_what_is_running() {
            use muxel_core::control::BackgroundWork;
            let read = |footer: &str| {
                crate::view::provider_screen_read(
                    TitleProvider::Claude,
                    &format!("{HEADER}\n● Done.\n\n  [>_>] pane · 397k · sonnet med\n  {footer}"),
                )
            };
            let shells = |shells| BackgroundWork {
                shells,
                ..Default::default()
            };
            for (footer, expected) in [
                ("⏵⏵ auto mode on · 1 shell · ← 4 agents", shells(1)),
                ("⏸ manual mode on · 1 shell · ← 4 agents", shells(1)),
                ("⏵⏵ accept edits on · 1 shell · ← 4 agents", shells(1)),
                ("⏸ plan mode on · 1 shell · ← 4 agents", shells(1)),
                ("⏵⏵ bypass permissions on · 1 shell · ← 4 agents", shells(1)),
                ("⏵⏵ auto mode on · 3 shells · ⧉ X · ← 4 agents", shells(3)),
                (
                    "⏵⏵ auto mode on · 1 shell · ← 4 agents · 1 feedback…",
                    shells(1),
                ),
                ("⏵⏵ auto mode on · 2 shells · ← 4 age…", shells(2)),
                (
                    "⏵⏵ auto mode on · 1 monitor · ← 4 agents",
                    BackgroundWork {
                        monitors: 1,
                        ..Default::default()
                    },
                ),
                (
                    "⏵⏵ auto mode on (shift+tab to cycle) · /tasks to see subagents · ← 4 agents",
                    BackgroundWork {
                        subagents: true,
                        ..Default::default()
                    },
                ),
            ] {
                assert_eq!(read(footer), (None, Some(expected)), "{footer}");
            }
            for footer in [
                "⏵⏵ auto mode on (shift+tab to cycle) · ← 4 agents",
                "⏵⏵ auto mode on (shift+tab to cycle) · ← 4 agents · PR #12",
                "? for shortcuts",
            ] {
                assert_eq!(read(footer), (None, None), "{footer}");
            }
            // Nor does a quoted row stand against an empty footer.
            let row = "· 1 command still running · send a message to interrupt";
            let quoted_row = crate::view::provider_screen_read(
                TitleProvider::Claude,
                &format!(
                    "{HEADER}\n● The row read:\n{row}\n\n  [>_>] pane\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← 4 agents"
                ),
            );
            assert_eq!(quoted_row, (None, None));
            // A reply quoting a footer is not one, and the real footer below decides.
            let quoted = crate::view::provider_screen_read(
                TitleProvider::Claude,
                &format!(
                    "{HEADER}\n● The row read:\n  ⏵⏵ auto mode on · 1 shell · ← 4 agents\n\n  [>_>] pane\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← 4 agents"
                ),
            );
            assert_eq!(quoted, (None, None));
            // A turn still running is the turn, whatever runs beside it.
            let running = crate::view::provider_screen_read(
                TitleProvider::Claude,
                &format!(
                    "{HEADER}\n● Reading.\n\n✻ Chewing on it… (20s · ↓ 171 tokens)\n\n  [>_>] pane\n  ⏵⏵ auto mode on · 1 shell · ← 4 agents"
                ),
            );
            assert_eq!(running, (Some(AgentStatus::Working), Some(shells(1))));
        }

        /// Real panels from Grok 1.0.70. A loop is a scheduled wake, not running work.
        #[test]
        fn grok_panels_say_what_is_running() {
            use muxel_core::control::BackgroundWork;
            let read = |panel: &str| {
                let screen = format!(
                    "> Start it.\n\nI started it.\n\n{panel}\n╭─────────────╮\n│ >           │\n╰─────────────╯\n[>_>] pane · grok xh\nShift+Tab:mode  │  Ctrl+x:shortcuts"
                );
                crate::view::provider_screen_read(TitleProvider::Grok, &screen).1
            };
            assert_eq!(
                read("v Tasks 1\n· Run Sleep 45 seconds in the background"),
                Some(BackgroundWork {
                    shells: 1,
                    ..Default::default()
                })
            );
            assert_eq!(
                read("v Watchers 1\n· Monitor Watch sleep then finished"),
                Some(BackgroundWork {
                    monitors: 1,
                    ..Default::default()
                })
            );
            assert_eq!(
                read("v Subagents 1\n. Subagent Sleep 40s then OK · Sleep for 40 seconds…"),
                Some(BackgroundWork {
                    subagents: true,
                    ..Default::default()
                })
            );
            assert_eq!(
                read(
                    "v Tasks 1\n· Run Build\nv Watchers 1\n♦ Loop say the word tick   every 2 minutes (next in 1m9s)"
                ),
                Some(BackgroundWork {
                    shells: 1,
                    ..Default::default()
                })
            );
            assert_eq!(
                read("v Watchers 1\n♦ Loop say the word tick   every 2 minutes (next in 1m9s)"),
                None
            );
            // One command is one shell, even if an older row is still drawn too.
            assert_eq!(
                read("◎ 1 command still running\nv Tasks 1\n· Run Build"),
                Some(BackgroundWork {
                    shells: 1,
                    ..Default::default()
                })
            );
            // A reply describing a panel is not directly above the composer.
            assert_eq!(
                read("v Tasks 1\nthat is the row\nand this row\nand this one"),
                None
            );
        }

        /// The agent's prompt is free once its turn is over, whatever runs beside it.
        #[test]
        fn subagent_hold_wakes_at_its_safety_limit() {
            use crate::view::{BACKGROUND_HOLD, BackgroundHold};
            use muxel_core::control::BackgroundWork;
            use std::time::Duration;
            let now = Instant::now();
            let shell = BackgroundWork {
                shells: 1,
                ..Default::default()
            };
            let subagents = BackgroundWork {
                subagents: true,
                ..Default::default()
            };
            let mut hold = BackgroundHold::default();
            assert_eq!(hold.observe(Some(shell), false, now), (false, None));
            let mut hold = BackgroundHold::default();
            assert_eq!(
                hold.observe(Some(subagents), false, now),
                (true, Some(now + BACKGROUND_HOLD)),
            );
            // A new turn restarts the clock: the limit counts from the last finish.
            let mut hold = BackgroundHold::default();
            hold.observe(Some(subagents), false, now);
            let later = now + Duration::from_secs(600);
            assert_eq!(hold.observe(Some(subagents), true, later), (false, None));
            assert_eq!(
                hold.observe(Some(subagents), false, later),
                (true, Some(later + BACKGROUND_HOLD))
            );
            // Past the limit nothing is held, so the listing ending changes nothing.
            let past = later + BACKGROUND_HOLD;
            assert_eq!(hold.observe(Some(subagents), false, past), (false, None));
            assert_eq!(hold.observe(None, false, past), (false, None));
        }

        #[test]
        fn visible_dialog_beats_a_working_program_report() {
            // A Working report can miss the form Claude waits on, as #110
            // allows; the form on screen still beats it.
            use super::TerminalStatusReason;
            let (working, blocked) = builtin();
            for (name, dialog) in dialogs() {
                let (session, _receiver) = fixture();
                let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
                draw(&session, Some("◑ Update parser"), &dialog_screen(&dialog));
                session.test_program_status(b"\x1b]7501;state=working\x07");
                runtime.reconcile(
                    &session,
                    TitleProvider::Claude,
                    &working,
                    &blocked,
                    false,
                    Instant::now(),
                );
                let snapshot = runtime.snapshot(&session);
                assert_eq!(
                    snapshot.coverage,
                    TerminalStatusCoverage::ProgramStatus,
                    "{name}"
                );
                assert_eq!(snapshot.status, AgentStatus::Blocked, "{name}");
                // Only the Bash form also passes the strict parser.
                let reason = if name == "bash" {
                    TerminalStatusReason::ProviderScreen
                } else {
                    TerminalStatusReason::BlockedMarker
                };
                assert_eq!(snapshot.reason, reason, "{name}");
                assert!(snapshot.attributable, "{name}");
                session.kill();
            }
        }

        #[test]
        fn interrupt_footer_keeps_every_spinner_frame_working_without_a_title() {
            // A tmux client forwards no title, so the footer below the input
            // box is the Working evidence for frames the strict row parser
            // doesn't know.
            let tmux = |screen: String| (None, format!("{screen}\n{TMUX_BAR}"));
            let mut steps = vec![tmux(idle_screen(""))];
            for spinner in ["✶", "✻", "✽", "·"] {
                steps.push(tmux(working_screen(spinner, "")));
            }
            steps.push(tmux(finished_screen("")));
            assert_eq!(
                probe(&steps),
                [
                    AgentStatus::Idle,
                    AgentStatus::Working,
                    AgentStatus::Working,
                    AgentStatus::Working,
                    AgentStatus::Working,
                    AgentStatus::Done,
                ]
            );
        }

        #[test]
        fn draft_quoting_a_dialog_cannot_set_blocked() {
            // The draft stays in the box through a whole turn. With no title,
            // as in a tmux pane, the footer still carries Working.
            for draft in [
                "Do you want to proceed?",
                "❯ 1. Yes",
                "Why did it ask Do you want to proceed? ❯ 1. Yes",
            ] {
                for title in [Some("✳ Claude Code"), None] {
                    let bar = if title.is_none() { TMUX_BAR } else { "" };
                    let working_title = title.map(|_| "◑ Update parser");
                    assert_eq!(
                        probe(&[
                            (title, format!("{}\n{bar}", idle_screen(draft))),
                            (
                                working_title,
                                format!("{}\n{bar}", working_screen("✶", draft))
                            ),
                            (title, format!("{}\n{bar}", finished_screen(draft))),
                        ]),
                        [AgentStatus::Idle, AgentStatus::Working, AgentStatus::Done],
                        "{draft:?} under {title:?}"
                    );
                }
            }
        }
    }

    /// Codex 0.164 turns, whose title is a bare thread UUID and which has no
    /// markers: a reasoning header, a queued follow-up, a model footer the
    /// parser doesn't know, and popups after the turn. Its screen is not a
    /// status source, so each sequence reduces exactly as on master: Idle
    /// until the bell rings, then Done.
    mod codex_master_parity_tests {
        use super::{AgentStatus, RuntimeStatusState, TerminalStatusCoverage, TitleProvider};
        use crate::session::{CommandSpec, LaunchBinding, TerminalSession};
        use std::time::{Duration, Instant};

        const THREAD: &str = "00000000-0000-4000-8000-000000000001";
        const DAYBREAK: &str = "Daybreak Blue low · [project]";
        const SUNSET: &str = "Sunset Gold low · [project]";
        const BANNER: &str = "\n  >_ OpenAI Codex (v0.164.0)\n     [project]\n";
        const WORKING: &str = "• Working (0s • esc to interrupt)";
        const FINISHED: &str = "• B1_OK\n\n  Worked for 3s • 06:53";

        fn editor(footer: &str) -> String {
            format!("› Ask Codex to do anything\n\n  {footer}")
        }

        fn idle(footer: &str) -> String {
            format!("{BANNER}\n{}", editor(footer))
        }

        /// A turn's screen: the submitted prompt, its activity, then whatever
        /// Codex draws below that (its editor and footer, or a popup).
        fn turn(activity: &str, bottom: &str) -> String {
            format!(
                "{BANNER}\n› Reply with exactly B1_OK. Do not use tools.\n\n{activity}\n\n{bottom}"
            )
        }

        /// Reconcile each `(ms, screen, bell)` step `ms` after the start,
        /// drawing a non-empty screen and then ringing the bell where marked.
        /// The turn is submitted after the first step, as its Enter would be.
        /// Returns each step's status and snapshot sequence.
        fn reduce(steps: &[(u64, &str, bool)]) -> Vec<(AgentStatus, u64)> {
            #[cfg(windows)]
            let command = CommandSpec::program(
                "cmd.exe",
                vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
            );
            #[cfg(unix)]
            let command = CommandSpec::program("/bin/cat", vec![]);
            let binding = LaunchBinding::Known(Some(THREAD.to_string()));
            let (session, _receiver) =
                TerminalSession::spawn(command.with_binding(binding), 120, 40).unwrap();
            let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
            let start = Instant::now();
            let mut seen = Vec::new();
            for (index, (ms, screen, bell)) in steps.iter().enumerate() {
                if index == 1 {
                    session.mark_turn_submitted();
                }
                let mut wire = String::new();
                if !screen.is_empty() {
                    wire.push_str(&format!("\x1b[2J\x1b[H\x1b]0;{THREAD}\x07\x1b[?2004h"));
                    let rows: Vec<_> = screen.lines().collect();
                    for (row, line) in rows.iter().enumerate() {
                        wire.push_str(&format!("\x1b[{};1H{line}", row + 1));
                    }
                    let editor = rows
                        .iter()
                        .rposition(|line| line.starts_with('›'))
                        .unwrap_or_default();
                    wire.push_str(&format!("\x1b[{};3H\x1b[?25h", editor + 1));
                }
                if *bell {
                    wire.push('\x07');
                }
                session.process_output(wire.as_bytes());
                runtime.reconcile(
                    &session,
                    TitleProvider::Codex,
                    &[],
                    &[],
                    false,
                    start + Duration::from_millis(*ms),
                );
                let snapshot = runtime.snapshot(&session);
                seen.push((snapshot.status, snapshot.snapshot_seq));
            }
            session.kill();
            seen
        }

        fn statuses(steps: &[(u64, &str, bool)]) -> Vec<AgentStatus> {
            reduce(steps)
                .into_iter()
                .map(|(status, _)| status)
                .collect()
        }

        #[test]
        fn codex_reasoning_header_stays_idle_as_on_master() {
            let working = turn(WORKING, &editor(DAYBREAK));
            let reasoning = turn(
                "• Exploring the repository (4s • esc to interrupt)",
                &editor(DAYBREAK),
            );
            assert_eq!(
                statuses(&[
                    (100, &idle(DAYBREAK), false),
                    (200, &working, false),
                    (300, &reasoning, false),
                    (400, &reasoning, false),
                ]),
                [AgentStatus::Idle; 4]
            );
        }

        #[test]
        fn codex_queued_follow_up_row_stays_idle_as_on_master() {
            let working = turn(WORKING, &editor(DAYBREAK));
            let queued = turn(
                "• Working (4s • esc to interrupt)\n\n  ↳ Also update the changelog.",
                &editor(DAYBREAK),
            );
            assert_eq!(
                statuses(&[
                    (100, &idle(DAYBREAK), false),
                    (200, &working, false),
                    (300, &queued, false),
                    (400, &queued, false),
                ]),
                [AgentStatus::Idle; 4]
            );
        }

        #[test]
        fn codex_unrecognised_model_footer_is_done_on_the_bell_as_on_master() {
            let working = turn(WORKING, &editor(SUNSET));
            let finished = turn(FINISHED, &editor(SUNSET));
            assert_eq!(
                statuses(&[
                    (100, &idle(SUNSET), false),
                    (200, &working, false),
                    (300, &finished, false),
                    (400, "", true),
                    // Ten minutes later, nothing has changed it.
                    (600_400, "", false),
                ]),
                [
                    AgentStatus::Idle,
                    AgentStatus::Idle,
                    AgentStatus::Idle,
                    AgentStatus::Done,
                    AgentStatus::Done,
                ]
            );
        }

        #[test]
        fn codex_popups_after_a_turn_publish_nothing_as_on_master() {
            let working = turn(WORKING, &editor(DAYBREAK));
            let finished = turn(FINISHED, &editor(DAYBREAK));
            let slash = turn(
                FINISHED,
                "› /\n\n  /model     choose what model and reasoning effort to use\n  /review    review my current changes and find issues\n  /new       start a new chat during a conversation",
            );
            let esc_again = turn(
                FINISHED,
                "› Ask Codex to do anything\n\n  esc again to edit previous message",
            );
            let ctrl_c = turn(
                FINISHED,
                "› Ask Codex to do anything\n\n  ctrl + c again to quit",
            );
            let seen = reduce(&[
                (100, &idle(DAYBREAK), false),
                (200, &working, false),
                (300, &finished, false),
                (400, &slash, false),
                (500, &esc_again, false),
                (600, &ctrl_c, false),
                (700, &finished, false),
            ]);
            assert!(
                seen.iter().all(|(status, _)| *status == AgentStatus::Idle),
                "{seen:?}"
            );
            // Once the turn has finished, no popup publishes a change.
            assert!(
                seen[2..].iter().all(|(_, seq)| *seq == seen[2].1),
                "{seen:?}"
            );
        }
    }

    fn drained(reads: &[(&str, SystemTime)]) -> PtyOutput {
        let mut output = PtyOutput::default();
        for (bytes, read_at) in reads {
            output.push(bytes.as_bytes(), *read_at);
        }
        output
    }

    #[test]
    fn only_providers_with_a_startup_protocol_receive_a_ctl_task() {
        for program in ["claude", "codex.exe", "grok"] {
            assert!(TitleProvider::from_program(program).has_startup_protocol());
        }
        for program in ["muse", "muse.cmd", "opencode", "bash"] {
            assert!(!TitleProvider::from_program(program).has_startup_protocol());
        }
    }

    #[test]
    fn muse_titles_count_only_as_this_panes_cwd_label() {
        use AgentStatus::{Idle, Working};
        assert_eq!(muse_title_status(Some("repo"), Some("repo")), Some(Idle));
        assert_eq!(
            muse_title_status(Some("\u{280b} repo"), Some("repo")),
            Some(Working)
        );
        assert_eq!(
            muse_title_status(Some("\u{280b} other"), Some("repo")),
            None
        );
        assert_eq!(
            muse_title_status(Some("C:/bin/muse.exe"), Some("repo")),
            None
        );
        assert_eq!(muse_title_status(Some("repo"), None), None);
        let trace = title_status_trace(
            TitleProvider::Muse,
            Some("repo"),
            &[
                Some("\u{280b} repo".into()),
                Some("elsewhere".into()),
                Some("repo".into()),
            ],
        );
        assert_eq!(trace, vec![Working, Idle]);
    }

    #[test]
    fn muse_hooks_mark_permission_and_completion_while_activity_tells_hidden_work() {
        use AgentStatus::{Blocked, Done, Working};
        use TerminalStatusReason::{ProviderHook, RecentOutput};
        use muxel_core::muse::MuseState;
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState {
            muse_cwd_label: Some("repo".into()),
            ..RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible)
        };
        let observe = |runtime: &mut RuntimeStatusState, hook| {
            runtime.muse_hook_state = Some(hook);
            runtime.reconcile(
                &session,
                TitleProvider::Muse,
                &[],
                &[],
                false,
                Instant::now(),
            );
            (runtime.status, runtime.reason)
        };
        // No title reaches a tmux or remote pane's view. Output activity tells
        // work, since an interrupted turn fires no hook; hooks report blocked
        // and finished turns.
        assert_eq!(
            observe(&mut runtime, MuseState::Working),
            (Working, RecentOutput)
        );
        assert_eq!(
            observe(&mut runtime, MuseState::Blocked),
            (Blocked, ProviderHook)
        );
        assert_eq!(observe(&mut runtime, MuseState::Done), (Done, ProviderHook));
        // A spinning title is new work after a finished turn, but Muse keeps
        // spinning through a permission prompt.
        session.process_drained(&drained(&[("\x1b]0;\u{280b} repo\x07", SystemTime::now())]));
        assert_eq!(observe(&mut runtime, MuseState::Done).0, Working);
        assert_eq!(
            observe(&mut runtime, MuseState::Blocked),
            (Blocked, ProviderHook)
        );
        // Once titles arrive they, not output, tell work.
        session.process_drained(&drained(&[("\x1b]0;repo\x07", SystemTime::now())]));
        assert_eq!(observe(&mut runtime, MuseState::Done), (Done, ProviderHook));
        let (_, reason) = observe(&mut runtime, MuseState::Working);
        assert!(!matches!(reason, ProviderHook | RecentOutput), "{reason:?}");
        // A process exit outranks every hook.
        runtime.reconcile(
            &session,
            TitleProvider::Muse,
            &[],
            &[],
            true,
            Instant::now(),
        );
        assert_eq!(runtime.reason, TerminalStatusReason::ProcessExit);
        session.kill();
    }

    #[test]
    fn muse_background_terminals_stay_listed_beside_a_finished_reply() {
        use muxel_core::control::BackgroundWork;
        use muxel_core::muse::MuseState;
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Muse);
        viewer.runtime.muse_hook_state = Some(MuseState::Done);
        let prompt = "◆ Backgrounded\r\n──────────────\r\n❯\r\n──────────────\r\n";
        let tasks = "main · ↓ to select\r\n\
                     ├ ◈ Preview  running  13s\r\n\
                     ├ ◇ Tests  completed  2s\r\n\
                     └ ◆ Watch  running  8s";
        session.process_output(format!("{prompt}{tasks}").as_bytes());
        assert_eq!(viewer.sample(&session).0, AgentStatus::Done);
        assert_eq!(
            viewer.runtime.background,
            Some(BackgroundWork {
                shells: 2,
                ..Default::default()
            })
        );

        // Only the live tree counts. Its old rows and the Backgrounded message
        // can still be in view after the last terminal exits.
        session.process_output(format!("\r\n{prompt}  project").as_bytes());
        assert_eq!(viewer.sample(&session).0, AgentStatus::Done);
        assert_eq!(viewer.runtime.background, None);
        session.kill();
    }

    #[test]
    fn muse_background_redraw_does_not_restart_a_quiet_spinner() {
        use muxel_core::muse::MuseState;
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Muse);
        viewer.runtime.muse_cwd_label = Some("repo".into());
        viewer.runtime.muse_hook_state = Some(MuseState::Done);
        let spinner = "\x1b]0;⠋ repo\x07".as_bytes();
        session.process_output(spinner);
        let quiet = Duration::from_secs(5);
        session.set_idle_for_test(quiet);
        assert_eq!(viewer.sample(&session).0, AgentStatus::Working);
        session.set_title_age_for_test(quiet);
        session.process_output(b"reply");
        assert_eq!(viewer.sample(&session).0, AgentStatus::Working);

        session.set_idle_for_test(quiet);
        assert_eq!(viewer.sample(&session).0, AgentStatus::Done);
        let finished = viewer.runtime.snapshot_seq;
        session.process_output(b"\r\nrepaint");
        assert_eq!(viewer.sample(&session).0, AgentStatus::Done);
        assert_eq!(viewer.runtime.snapshot_seq, finished);
        // The same spinner sent again is a fresh title event.
        session.process_output(spinner);
        assert_eq!(viewer.sample(&session).0, AgentStatus::Working);
        session.kill();
    }

    #[test]
    fn program_status_overrides_muse_hooks_until_clear() {
        use muxel_core::muse::MuseState;
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        runtime.muse_hook_state = Some(MuseState::Blocked);
        session.test_program_status(b"\x1b]7501;state=working\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Muse,
            &[],
            &[],
            false,
            Instant::now(),
        );
        assert_eq!(runtime.status, AgentStatus::Working);
        assert_eq!(runtime.reason, TerminalStatusReason::ProgramStatus(None));
        session.test_program_status(b"\x1b]7501;state=clear\x07");
        runtime.reconcile(
            &session,
            TitleProvider::Muse,
            &[],
            &[],
            false,
            Instant::now(),
        );
        assert_eq!(runtime.status, AgentStatus::Blocked);
        assert_eq!(runtime.reason, TerminalStatusReason::ProviderHook);
        session.kill();
    }

    #[test]
    fn a_current_muse_hook_survives_silent_title_retirement() {
        use muxel_core::muse::MuseState;
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Muse);
        viewer.runtime.muse_cwd_label = Some("repo".into());
        session.process_output("\x1b]0;\u{280b} repo\x07".as_bytes());
        assert_eq!(viewer.sample(&session).0, AgentStatus::Working);
        let hook = SystemTime::now();
        session.provider_switched_at(hook, hook, hook);
        let switched_at = viewer.clock;
        viewer.sample_at(&session, switched_at);
        viewer.runtime.muse_hook_state = Some(MuseState::Blocked);
        session.set_idle_for_test(Duration::from_secs(6));
        let (snapshot, _) = viewer.sample_at(&session, switched_at + Duration::from_secs(6));
        assert_eq!(snapshot.status, AgentStatus::Blocked);
        assert_eq!(snapshot.reason, TerminalStatusReason::ProviderHook);
        assert!(snapshot.attributable);
        session.kill();
    }

    #[test]
    fn split_old_osc_title_cannot_rebind_on_a_fresh_terminator() {
        let (session, _receiver) = fixture();
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let c = uuid::Uuid::new_v4();
        let old = SystemTime::now() - Duration::from_secs(3);
        let hook = old + Duration::from_secs(1);
        let fresh = hook + Duration::from_secs(4);
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{a} | Ready\x07"),
            old - Duration::from_secs(1),
        )]));
        session.process_drained(&drained(&[(&format!("\x1b]0;{b} | Ready"), old)]));
        session.provider_switched_at(hook, hook, SystemTime::now());
        let switched = session.binding_revision();
        session.process_drained(&drained(&[("\x07", fresh)]));
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&a.to_string())
        );

        // A title whose opening bytes were read after the hook still binds.
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{c} | Ready\x07"),
            fresh + Duration::from_millis(1),
        )]));
        assert!(session.binding_revision() > switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&c.to_string())
        );
        session.kill();
    }

    #[test]
    fn synchronized_old_title_keeps_its_opening_read_time() {
        let (session, _receiver) = fixture();
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let old = SystemTime::now() - Duration::from_secs(3);
        let hook = old + Duration::from_secs(1);
        let fresh = hook + Duration::from_secs(4);
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{a} | Working\x07"),
            old - Duration::from_secs(1),
        )]));
        session.process_drained(&drained(&[(
            &format!("\x1b[?2026h\x1b]0;{b} | Ready\x07"),
            old,
        )]));
        session.provider_switched_at(hook, hook, SystemTime::now());
        let switched = session.binding_revision();
        session.process_drained(&drained(&[("\x1b[?2026l", fresh)]));
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&a.to_string())
        );
        session.kill();
    }

    #[test]
    fn escape_controls_keep_an_old_title_old_but_a_fresh_bell_fresh() {
        let (session, _receiver) = fixture();
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let old = SystemTime::now() - Duration::from_secs(3);
        let hook = old + Duration::from_secs(1);
        let fresh = hook + Duration::from_secs(4);
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{a} | Working\x07"),
            old - Duration::from_secs(1),
        )]));
        session.process_drained(&drained(&[("\x1b", old)]));
        session.provider_switched_at(hook, hook, SystemTime::now());
        let switched = session.binding_revision();
        session.process_drained(&drained(&[(&format!("\x00\x07]0;{b} | Ready\x07"), fresh)]));
        assert!(session.has_bell());
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&a.to_string())
        );
        session.kill();
    }

    #[test]
    fn a_switch_with_no_fresh_evidence_settles_at_its_deadline_without_completing() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let clock = Instant::now();
        let hook = SystemTime::now() - Duration::from_secs(1);
        let learned = SystemTime::now() + Duration::from_secs(1);
        session.mark_turn_submitted();
        session.provider_switched_at(hook, hook, learned);
        assert_eq!(session.first_submission_binding(), None);
        session.process_drained(&drained(&[
            (
                "\x1b]0;\u{25d0} Task\x07",
                learned - Duration::from_millis(20),
            ),
            (
                "\x1b]0;\u{2733} Task\x07",
                learned - Duration::from_millis(10),
            ),
        ]));
        // No more output arrives, as from an idle Claude after `/clear`.
        let (_, deadline) =
            runtime.reconcile(&session, TitleProvider::Claude, &[], &[], false, clock);
        let snapshot = runtime.snapshot(&session);
        assert!(
            !snapshot.attributable,
            "the final title was read in the window"
        );
        assert!(
            snapshot.completion_ready,
            "input after the hook still arms a turn"
        );
        // The reducer wakes itself when the window has been closed for
        // SWITCH_SETTLE; it doesn't wait for output that may never come.
        let deadline = deadline.expect("a settle deadline");
        let settles = learned + SWITCH_SETTLE;
        let due = Instant::now() + settles.duration_since(SystemTime::now()).unwrap();
        assert!(
            deadline + Duration::from_millis(100) >= due
                && deadline <= due + Duration::from_millis(100)
        );
        let mut earlier = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        earlier.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            deadline - Duration::from_millis(500),
        );
        assert!(!earlier.snapshot(&session).attributable);
        for elapsed in [Duration::ZERO, Duration::from_secs(30 * 60)] {
            runtime.reconcile(
                &session,
                TitleProvider::Claude,
                &[],
                &[],
                false,
                deadline + elapsed,
            );
            let snapshot = runtime.snapshot(&session);
            assert!(snapshot.attributable, "ctl may send to an idle pane again");
            assert_eq!(snapshot.status, AgentStatus::Idle);
            assert!(snapshot.completion_ready);
            // The turn finished inside the window: settling forms no edge.
            assert_ne!(snapshot.status, AgentStatus::Done);
        }
        // A later turn in the new conversation completes as usual.
        let later = settles + Duration::from_secs(1);
        session.mark_turn_submitted();
        session.process_drained(&drained(&[("\x1b]0;\u{25d0} Next\x07", later)]));
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            deadline + Duration::from_secs(2),
        );
        assert_eq!(runtime.snapshot(&session).status, AgentStatus::Working);
        session.process_drained(&drained(&[(
            "\x1b]0;\u{2733} Next\x07",
            later + Duration::from_millis(10),
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            deadline + Duration::from_secs(3),
        );
        let done = runtime.snapshot(&session);
        assert_eq!(done.status, AgentStatus::Done);
        assert!(done.attributable);
        session.kill();
    }

    #[test]
    fn a_silent_switch_retires_an_old_working_title_without_completing() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        session.mark_turn_submitted();
        session.process_output("\x1b]0;\u{25d0} Old task\x07".as_bytes());
        assert_eq!(viewer.sample(&session).0, AgentStatus::Working);

        let hook = SystemTime::now();
        session.provider_switched_at(hook, hook, hook);
        let switched_at = viewer.clock;
        let (snapshot, deadline) = viewer.sample_at(&session, switched_at);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(!snapshot.attributable);
        assert!(!snapshot.completion_ready);
        assert!(deadline.is_some(), "the silent switch schedules a check");

        // The two-second switch allowance plus two-second evidence settle
        // ends before the five-second quiet retirement. Sample after both;
        // ending that window must not discard the retirement timer.
        session.set_idle_for_test(Duration::from_secs(6));
        let (snapshot, deadline) =
            viewer.sample_at(&session, switched_at + Duration::from_millis(4500));
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert_eq!(deadline, Some(switched_at + Duration::from_secs(5)));
        session.set_idle_for_test(Duration::from_secs(1));
        let (snapshot, deadline) = viewer.sample_at(&session, switched_at + Duration::from_secs(6));
        assert_eq!(
            snapshot.status,
            AgentStatus::Working,
            "PTY output delays retirement"
        );
        assert!(deadline.is_some_and(|at| at > switched_at + Duration::from_secs(9)));
        session.set_idle_for_test(Duration::from_secs(6));
        for elapsed in [11, 60] {
            let (snapshot, _) =
                viewer.sample_at(&session, switched_at + Duration::from_secs(elapsed));
            assert_eq!(snapshot.status, AgentStatus::Idle);
            assert_eq!(snapshot.reason, TerminalStatusReason::Quiet);
            assert!(snapshot.attributable);
            assert!(!snapshot.completion_ready);
            assert!(!viewer.runtime.done_latch);
            assert!(!viewer.runtime.completion_armed);
            assert_eq!(viewer.runtime.prev_raw, None);
        }
        session.kill();
    }

    #[test]
    fn a_silent_switch_keeps_new_submitted_or_fresh_titled_work() {
        for submitted in [false, true] {
            let (session, _receiver) = fixture();
            let mut viewer = Viewer::new(TitleProvider::Claude);
            session.process_output("\x1b]0;\u{25d0} Old task\x07".as_bytes());
            viewer.sample(&session);
            let hook = SystemTime::now();
            session.provider_switched_at(hook, hook, hook);
            let switched_at = viewer.clock;
            viewer.sample_at(&session, switched_at);
            if submitted {
                session.mark_turn_submitted();
            } else {
                session.process_drained(&drained(&[(
                    "\x1b]0;\u{25d0} New task\x07",
                    hook + SWITCH_SLACK + Duration::from_millis(100),
                )]));
            }
            session.set_idle_for_test(Duration::from_secs(6));
            let (snapshot, _) = viewer.sample_at(&session, switched_at + Duration::from_secs(6));
            assert_eq!(
                snapshot.status,
                AgentStatus::Working,
                "submitted={submitted}"
            );
            assert!(snapshot.attributable, "submitted={submitted}");
            assert!(!viewer.runtime.done_latch);
            assert!(viewer.runtime.silent_switch_until.is_none());
            session.kill();
        }
    }

    #[test]
    fn silent_switch_settle_does_not_retire_a_fresh_program_report() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let clock = Instant::now();
        session.process_probe_output("\x1b]0;◐ Old task\x07".as_bytes());
        runtime.reconcile(&session, TitleProvider::Claude, &[], &[], false, clock);
        let hook = SystemTime::now();
        session.provider_switched_at(hook, hook, hook);
        session.process_drained(&drained(&[(
            "\x1b]7501;state=blocked:kind=permission\x07",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            clock + Duration::from_millis(1),
        );
        let current = runtime.snapshot(&session);
        assert_eq!(current.status, AgentStatus::Blocked);
        assert!(current.attributable);
        assert_eq!(current.coverage, TerminalStatusCoverage::ProgramStatus);
        session.set_idle_for_test(Duration::from_secs(6));
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            clock + Duration::from_secs(6),
        );
        let settled = runtime.snapshot(&session);
        assert_eq!(settled.status, AgentStatus::Blocked);
        assert_eq!(
            settled.reason,
            TerminalStatusReason::ProgramStatus(Some(ProgramStatusKind::Permission))
        );
        assert!(settled.attributable);
        session.kill();
    }

    #[test]
    fn stale_uuid_title_cannot_advance_an_out_of_band_binding() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        assert_eq!(session.binding_revision(), 1);
        let hook = SystemTime::now();
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        assert_eq!(switched, 2);
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{stale} | Working\x07"),
            hook - Duration::from_millis(500),
        )]));
        assert_eq!(session.binding_revision(), switched);
        assert!(session.runtime_evidence(None).settling);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );

        session.process_drained(&drained(&[(
            &format!("\x1b]0;{new} | Ready\x07"),
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert_eq!(session.binding_revision(), switched + 1);
        session.kill();
    }

    #[test]
    fn synchronized_stale_uuid_title_keeps_its_original_read_time() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            &format!("\x1b[?2026h\x1b]0;{stale} | Working\x07"),
            hook - Duration::from_millis(500),
        )]));
        assert_eq!(session.binding_revision(), 1);
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        session.process_drained(&drained(&[(
            "\x1b[?2026l",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );
        session.kill();
    }

    #[test]
    fn expired_synchronized_title_cannot_rebind_after_a_switch() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            &format!("\x1b[?2026h\x1b]0;{stale} | Working\x07"),
            hook - Duration::from_millis(500),
        )]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        std::thread::sleep(Duration::from_millis(250));
        session.process_drained(&PtyOutput::default());
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );
        session.kill();
    }

    #[test]
    fn runtime_deadline_flush_keeps_a_stale_title_in_the_old_binding() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        let old_read = hook - Duration::from_millis(500);
        session.process_drained(&drained(&[(
            &format!("\x1b[?2026h\x1b]0;{stale} | Working\x07"),
            old_read,
        )]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        let deadline = session.program_status_sync_deadline().unwrap();
        std::thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(10),
        );
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            Instant::now(),
        );
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );
        session.process_drained(&drained(&[("\x1b]7501;state=done\x07", old_read)]));
        assert_eq!(session.program_status_snapshot().root, None);
        assert!(session.runtime_evidence(None).settling);
        session.kill();
    }

    #[test]
    fn split_osc_title_keeps_the_read_time_of_its_body() {
        for split in [18, 44] {
            let (session, _receiver) = fixture();
            let first = uuid::Uuid::new_v4();
            let stale = uuid::Uuid::new_v4();
            session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
            let hook = SystemTime::now();
            let title = format!("\x1b]0;{stale} | Working\x07");
            session.process_drained(&drained(&[(
                &title[..split],
                hook - Duration::from_millis(500),
            )]));
            session.provider_switched_at(hook, hook, hook);
            let switched = session.binding_revision();
            session.process_drained(&drained(&[(
                &title[split..],
                hook + SWITCH_SLACK + Duration::from_millis(100),
            )]));
            assert_eq!(
                session.binding_revision(),
                switched,
                "split at byte {split}"
            );
            assert!(
                session
                    .session_id_hint()
                    .unwrap()
                    .starts_with(&first.to_string())
            );
            session.kill();
        }
    }

    #[test]
    fn split_osc_st_terminator_keeps_the_read_time_of_its_body() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{stale} | Working"),
            hook - Duration::from_millis(500),
        )]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        session.process_drained(&drained(&[(
            "\x1b",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        session.process_drained(&drained(&[(
            "\\",
            hook + SWITCH_SLACK + Duration::from_millis(120),
        )]));
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );
        session.kill();
    }

    #[test]
    fn split_osc_opening_escape_keeps_its_first_read_time() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[("\x1b", hook - Duration::from_millis(500))]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        session.process_drained(&drained(&[(
            &format!("]0;{stale} | Working\x07"),
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );
        session.kill();
    }

    #[test]
    fn c0_and_del_between_escape_and_osc_keep_the_opening_read_time() {
        for control in ["\x00", "\x1c", "\x7f", "\x1b"] {
            let (session, _receiver) = fixture();
            let first = uuid::Uuid::new_v4();
            let stale = uuid::Uuid::new_v4();
            session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
            let hook = SystemTime::now();
            session.process_drained(&drained(&[(
                &format!("\x1b{control}]0;{stale} | Ready"),
                hook - Duration::from_millis(500),
            )]));
            session.provider_switched_at(hook, hook, hook);
            let switched = session.binding_revision();
            session.process_drained(&drained(&[(
                "\x07",
                hook + SWITCH_SLACK + Duration::from_millis(100),
            )]));
            assert_eq!(session.binding_revision(), switched, "control {control:?}");
            assert!(
                session
                    .session_id_hint()
                    .unwrap()
                    .starts_with(&first.to_string()),
                "control {control:?}"
            );
            session.process_drained(&drained(&[(
                "\x1b]7501;state=done\x07",
                hook - Duration::from_millis(400),
            )]));
            assert_eq!(
                session.program_status_snapshot().root,
                None,
                "control {control:?}"
            );
            session.kill();
        }
    }

    #[test]
    fn a_fresh_bell_inside_an_old_escape_keeps_its_own_read_time() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[("\x1b", hook - Duration::from_millis(500))]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        session.process_drained(&drained(&[(
            &format!("\x00\x07]0;{stale} | Ready\x07"),
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert!(
            session.has_bell(),
            "the executed BEL was read after the switch"
        );
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );
        session.kill();
    }

    #[test]
    fn fresh_bell_does_not_refresh_a_program_report_opened_by_an_old_escape() {
        let (session, _receiver) = fixture();
        let hook = SystemTime::now();
        session.process_drained(&drained(&[("\x1b", hook - Duration::from_millis(500))]));
        session.provider_switched_at(hook, hook, hook);
        session.process_drained(&drained(&[(
            "\x00\x07]7501;state=done\x07",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert!(session.has_bell());
        assert_eq!(session.program_status_snapshot().root, None);
        session.kill();
    }

    #[test]
    fn a_fresh_title_after_a_stale_terminator_in_one_read_can_bind() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        let fresh = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{stale} | Working"),
            hook - Duration::from_millis(500),
        )]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        session.process_drained(&drained(&[(
            &format!("\x07\x1b]0;{fresh} | Ready\x07"),
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert_eq!(session.binding_revision(), switched + 1);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&fresh.to_string())
        );
        session.kill();
    }

    #[test]
    fn consecutive_sync_frames_use_each_frames_read_time() {
        let (session, _receiver) = fixture();
        let first = uuid::Uuid::new_v4();
        let next = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
        let hook = SystemTime::now();
        session.process_drained(&drained(&[(
            &format!("\x1b[?2026h\x1b]0;{first} | Working\x07"),
            hook - Duration::from_millis(500),
        )]));
        session.provider_switched_at(hook, hook, hook);
        let switched = session.binding_revision();
        let fresh = hook + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[(
            &format!("\x1b[?2026l\x1b[?2026h\x1b]0;{next} | Ready\x07"),
            fresh,
        )]));
        session.process_drained(&drained(&[(
            "\x1b[?2026l",
            fresh + Duration::from_millis(20),
        )]));
        assert_eq!(session.binding_revision(), switched + 1);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&next.to_string())
        );
        session.kill();
    }

    #[test]
    fn replacement_before_first_uuid_cannot_complete_the_unidentified_submission() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let clock = Instant::now();
        let read_at = SystemTime::now();
        let first = uuid::Uuid::new_v4();
        session.mark_turn_submitted();
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{first} | Working\x07"),
            read_at,
        )]));
        runtime.reconcile(&session, TitleProvider::Codex, &[], &[], false, clock);
        let working = runtime.snapshot(&session);
        assert_eq!(working.status, AgentStatus::Working);
        assert!(working.attributable);
        assert_eq!(session.first_submission_binding(), None);
        session.process_drained(&drained(&[(
            &format!("\x1b]0;{first} | Ready\x07"),
            read_at + Duration::from_millis(10),
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Codex,
            &[],
            &[],
            false,
            clock + Duration::from_millis(10),
        );
        let done = runtime.snapshot(&session);
        assert_eq!(done.status, AgentStatus::Idle);
        assert!(done.attributable);
        assert!(done.completion_ready);
        assert_eq!(session.first_submission_binding(), None);
        session.kill();
    }

    #[test]
    fn production_reducer_does_not_complete_when_a_held_working_marker_clears() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::VisibleMarkers);
        let markers = vec!["WORKING_MARKER".to_string()];
        let hook = SystemTime::now() - Duration::from_secs(10);
        let clock = Instant::now();
        session.process_drained(&drained(&[(
            "WORKING_MARKER",
            hook - Duration::from_secs(3),
        )]));
        runtime.reconcile(&session, TitleProvider::Other, &markers, &[], false, clock);
        assert_eq!(runtime.status, AgentStatus::Working);

        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
        runtime.reconcile(
            &session,
            TitleProvider::Other,
            &markers,
            &[],
            false,
            clock + Duration::from_millis(60),
        );
        session.mark_turn_submitted();
        let fresh = hook + SWITCH_SLACK + Duration::from_millis(1);
        session.process_drained(&drained(&[("\r\nfresh bytes", fresh)]));
        runtime.reconcile(
            &session,
            TitleProvider::Other,
            &markers,
            &[],
            false,
            clock + Duration::from_millis(120),
        );
        assert!(!session.runtime_evidence(None).settling);
        assert!(runtime.screen_held);
        assert!(!runtime.attributable);
        assert_eq!(runtime.prev_raw, None);
        assert!(
            runtime.completion_armed,
            "the new submission survives the hold"
        );

        session.process_drained(&drained(&[(
            "\x1b[2J\x1b[H",
            fresh + Duration::from_millis(1),
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Other,
            &markers,
            &[],
            false,
            clock + Duration::from_millis(180),
        );
        assert!(!runtime.screen_held);
        assert!(runtime.attributable);
        assert_eq!(
            runtime.status,
            AgentStatus::Idle,
            "retiring old Working cannot complete a new turn"
        );
        assert!(!runtime.done_latch);
        assert!(runtime.completion_armed);

        // A later attributable Working really can complete the submitted turn.
        session.process_drained(&drained(&[(
            "WORKING_MARKER",
            fresh + Duration::from_millis(2),
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Other,
            &markers,
            &[],
            false,
            clock + Duration::from_millis(240),
        );
        assert_eq!(runtime.prev_raw, Some(AgentStatus::Working));
        session.process_drained(&drained(&[(
            "\x1b[2J\x1b[H",
            fresh + Duration::from_millis(3),
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Other,
            &markers,
            &[],
            false,
            clock + Duration::from_millis(300),
        );
        assert_eq!(runtime.status, AgentStatus::Done);
        assert!(runtime.attributable);
    }

    #[test]
    fn production_snapshot_rejects_a_switch_before_the_queued_reconcile() {
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = SystemTime::now();
        session.mark_turn_submitted();
        session.process_drained(&drained(&[(
            "\x1b]0;\u{280b} Old\x07\x1b]0;\u{2733} Old\x07",
            now,
        )]));
        runtime.reconcile(
            &session,
            TitleProvider::Claude,
            &[],
            &[],
            false,
            Instant::now(),
        );
        let cached = runtime.snapshot(&session);
        assert_eq!(cached.status, AgentStatus::Done);
        assert!(cached.attributable);

        session.provider_switched(now, now);
        // Do not receive the runtime event or reconcile: this is the adoption tick.
        assert!(!cached.is_attributable_to(session.binding_revision()));
        let current_read = runtime.snapshot(&session);
        assert_eq!(current_read.status, AgentStatus::Done);
        assert!(!current_read.attributable);
        assert!(!current_read.completion_ready);
    }

    #[test]
    fn grok_working_hold_uses_only_attributable_rows() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Grok);
        let clock = viewer.clock;
        let hook = SystemTime::now() - Duration::from_secs(10);
        let row = "v Subagents 1\r\n. Subagent Build\r\n╭─────────────╮\r\n│ >           │\r\n╰─────────────╯\r\nShift+Tab:mode  │  Ctrl+x:shortcuts";
        session.process_drained(&drained(&[(row, hook - Duration::from_secs(3))]));
        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
        let (snapshot, _) = viewer.sample_at(&session, clock);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(!snapshot.attributable);
        assert_eq!(viewer.runtime.grok_screen_working_at, None);

        session.mark_turn_submitted();
        let fresh = hook + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[("\x1b]0;New - grok\x07", fresh)]));
        let (snapshot, _) = viewer.sample_at(&session, clock + Duration::from_millis(60));
        assert!(!session.runtime_evidence(None).settling);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(
            !snapshot.attributable,
            "the fresh Idle title cannot adopt the old row"
        );
        assert_eq!(viewer.runtime.grok_screen_working_at, None);

        session.process_drained(&drained(&[(
            "\x1b[2J\x1b[H",
            fresh + Duration::from_millis(1),
        )]));
        // Removal arrives before the next permitted capture. Reconcile at its
        // returned deadline, just as the view's runtime timer does.
        let (snapshot, deadline) = viewer.sample_at(&session, clock + Duration::from_millis(80));
        assert!(!snapshot.attributable);
        let deadline = deadline.expect("trailing screen capture");
        assert_eq!(deadline, clock + Duration::from_millis(110));
        let (snapshot, _) = viewer.sample_at(&session, deadline);
        assert_eq!(snapshot.status, AgentStatus::Idle);
        assert!(snapshot.attributable);
        assert!(!viewer.runtime.done_latch);
        assert!(
            viewer.runtime.completion_armed,
            "the explicit submission survives"
        );
        let (snapshot, _) = viewer.sample_at(&session, clock + Duration::from_secs(3));
        assert_eq!(
            snapshot.status,
            AgentStatus::Idle,
            "no old hold expires into Done"
        );

        // A new turn, retained even when its titles share a read, can hold for
        // attributable subagents. A redraw alone cannot reopen the released turn.
        // Once the listing goes the agent gets a moment to wake.
        session.process_drained(&drained(&[
            (
                "\x1b]0;⠙ - New - grok\x07\x1b]0;New - grok\x07",
                fresh + Duration::from_millis(2),
            ),
            (row, fresh + Duration::from_millis(3)),
        ]));
        let seen_at = clock + Duration::from_secs(4);
        let (snapshot, _) = viewer.sample_at(&session, seen_at);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert_eq!(
            snapshot.reason,
            crate::view::TerminalStatusReason::BackgroundWork
        );
        assert!(snapshot.attributable);
        session.process_drained(&drained(&[(
            "\x1b[2J\x1b[H",
            fresh + Duration::from_millis(4),
        )]));
        let cleared_at = seen_at + Duration::from_millis(60);
        let (snapshot, deadline) = viewer.sample_at(&session, cleared_at);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(snapshot.attributable);
        let deadline = deadline.expect("the wake grace");
        assert_eq!(deadline, cleared_at + crate::view::BACKGROUND_WAKE_GRACE);
        let (snapshot, _) = viewer.sample_at(&session, deadline - Duration::from_millis(1));
        assert_eq!(snapshot.status, AgentStatus::Working);
        let (snapshot, _) = viewer.sample_at(&session, deadline);
        assert_eq!(snapshot.status, AgentStatus::Done, "no second hold follows");
        assert!(snapshot.attributable);
    }

    /// Grok redraws its rows, so one beside a running turn can blink out without
    /// the work having ended.
    #[test]
    fn grok_keeps_its_repaint_hold_for_a_row_beside_a_running_turn() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Grok);
        let clock = viewer.clock;
        let at = SystemTime::now();
        session.mark_turn_submitted();
        session.process_drained(&drained(&[
            ("\x1b]0;⠙ - New - grok\x07", at),
            (
                "◎ 1 command still running · send a message to interrupt",
                at,
            ),
        ]));
        let seen_at = clock + Duration::from_millis(100);
        let (snapshot, _) = viewer.sample_at(&session, seen_at);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert_eq!(viewer.runtime.grok_screen_working_at, Some(seen_at));

        session.process_drained(&drained(&[
            ("\x1b]0;New - grok\x07", at + Duration::from_millis(1)),
            ("\x1b[2J\x1b[H", at + Duration::from_millis(1)),
        ]));
        let (snapshot, deadline) = viewer.sample_at(&session, seen_at + Duration::from_millis(60));
        assert_eq!(snapshot.status, AgentStatus::Working);
        let deadline = deadline.expect("the repaint hold");
        assert_eq!(
            deadline,
            seen_at + super::GROK_SCREEN_WORKING_HOLD + Duration::from_millis(1)
        );
        let (snapshot, _) = viewer.sample_at(&session, seen_at + super::GROK_SCREEN_WORKING_HOLD);
        assert_eq!(
            snapshot.status,
            AgentStatus::Working,
            "the inclusive hold boundary remains"
        );
        let (snapshot, _) = viewer.sample_at(&session, deadline);
        assert_eq!(snapshot.status, AgentStatus::Done);
        assert!(snapshot.attributable);
    }

    #[test]
    fn grok_blocked_hold_uses_only_attributable_titles() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Grok);
        let clock = viewer.clock;
        // Recent enough that the window's settle deadline is still ahead.
        let hook = SystemTime::now() - Duration::from_secs(1);
        let blocked = "\x1b]0;\u{26a0} Action Required - \u{280b} - Preparing question\u{2026} - Topic - grok\x07";
        let working = "\x1b]0;\u{2839} - Responding - Topic - grok\x07";
        session.process_drained(&drained(&[(blocked, hook + Duration::from_millis(100))]));
        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
        let (snapshot, _) = viewer.sample_at(&session, clock);
        assert_eq!(snapshot.status, AgentStatus::Blocked);
        assert!(!snapshot.attributable);
        assert_eq!(viewer.runtime.grok_blocked_at, None);

        let fresh = hook + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[(working, fresh)]));
        let (snapshot, _) = viewer.sample_at(&session, clock + Duration::from_millis(60));
        assert_eq!(
            snapshot.status,
            AgentStatus::Working,
            "old Blocked cannot override fresh Working"
        );
        assert!(snapshot.attributable);
        assert_eq!(viewer.runtime.grok_blocked_at, None);

        // A fresh Blocked observation still survives the documented blink and
        // releases Working at its original 750 ms boundary.
        session.process_drained(&drained(&[(blocked, fresh + Duration::from_millis(1))]));
        let blocked_at = clock + Duration::from_millis(120);
        let (snapshot, _) = viewer.sample_at(&session, blocked_at);
        assert_eq!(snapshot.status, AgentStatus::Blocked);
        assert!(snapshot.attributable);
        assert_eq!(viewer.runtime.grok_blocked_at, Some(blocked_at));
        session.process_drained(&drained(&[(working, fresh + Duration::from_millis(2))]));
        let (snapshot, deadline) =
            viewer.sample_at(&session, blocked_at + Duration::from_millis(60));
        assert_eq!(snapshot.status, AgentStatus::Blocked);
        assert!(snapshot.attributable);
        let deadline = deadline.expect("attributable Blocked hold");
        assert_eq!(deadline, blocked_at + Duration::from_millis(751));
        let (snapshot, _) = viewer.sample_at(&session, blocked_at + Duration::from_millis(750));
        assert_eq!(
            snapshot.status,
            AgentStatus::Blocked,
            "the inclusive hold boundary remains"
        );
        let (snapshot, _) = viewer.sample_at(&session, deadline);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(snapshot.attributable);
        assert_eq!(viewer.runtime.grok_blocked_at, None);
    }

    #[test]
    fn uncertain_titles_do_not_seed_sticky_status_or_readiness() {
        for (old_title, old_status) in [
            ("\x1b]0;\u{280b} Old\x07", AgentStatus::Working),
            ("\x1b]0;\u{2733} Old\x07", AgentStatus::Idle),
        ] {
            let (session, _receiver) = fixture();
            let mut viewer = Viewer::new(TitleProvider::Claude);
            // Recent enough that the window's settle deadline is still ahead.
            let hook = SystemTime::now() - Duration::from_secs(1);
            session.process_drained(&drained(&[(old_title, hook + Duration::from_millis(100))]));
            session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
            assert_eq!(viewer.sample(&session), (old_status, false));
            assert_eq!(viewer.runtime.semantic_title_status, None);
            assert!(!viewer.runtime.provider_settled);
            assert!(!viewer.runtime.completion_ready);

            let fresh = hook + SWITCH_SLACK + Duration::from_millis(100);
            session.process_drained(&drained(&[("\x1b]0;shell banner\x07", fresh)]));
            assert_eq!(viewer.sample(&session), (AgentStatus::Idle, true));
            assert_eq!(viewer.runtime.semantic_title_status, None);
            assert!(!viewer.runtime.provider_settled);
            session.mark_turn_submitted();
            session.process_drained(&drained(&[(
                "\x1b]0;\u{2733} New\x07",
                fresh + Duration::from_millis(1),
            )]));
            assert_eq!(viewer.sample(&session), (AgentStatus::Idle, true));
            assert_eq!(
                viewer.runtime.semantic_title_status,
                Some(AgentStatus::Idle)
            );
            assert!(viewer.runtime.provider_settled);
            // Once observed freshly, semantic state remains sticky through an
            // unrelated title, as it does outside a provider switch.
            session.process_drained(&drained(&[(
                "\x1b]0;shell banner\x07",
                fresh + Duration::from_millis(2),
            )]));
            assert_eq!(viewer.sample(&session), (AgentStatus::Idle, true));
            assert_eq!(
                viewer.runtime.semantic_title_status,
                Some(AgentStatus::Idle)
            );
            session.process_drained(&drained(&[(
                "\x1b]0;\u{280b} New\x07",
                fresh + Duration::from_millis(3),
            )]));
            assert_eq!(viewer.sample(&session), (AgentStatus::Working, true));
            session.process_drained(&drained(&[(
                "\x1b]0;shell banner\x07",
                fresh + Duration::from_millis(4),
            )]));
            assert_eq!(viewer.sample(&session), (AgentStatus::Working, true));
            session.process_drained(&drained(&[(
                "\x1b]0;\u{2733} New\x07",
                fresh + Duration::from_millis(5),
            )]));
            assert_eq!(viewer.sample(&session), (AgentStatus::Done, true));
        }
    }

    #[test]
    fn launch_completion_revision_counts_submitted_turns_without_counting_cached_reads() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        session.process_drained(&drained(&[(
            "\x1b]0;\u{2733} Topic\x07",
            SystemTime::now(),
        )]));
        viewer.sample(&session);
        assert_eq!(viewer.runtime.launch_completion_revision, 0);
        for expected in 1..=2 {
            session.try_submit_input(b"\r").unwrap();
            session.process_drained(&drained(&[(
                "\x1b]0;\u{280b} Topic\x07",
                SystemTime::now(),
            )]));
            viewer.sample(&session);
            assert_eq!(viewer.runtime.launch_completion_revision, expected - 1);
            session.process_drained(&drained(&[(
                "\x1b]0;\u{2733} Topic\x07",
                SystemTime::now(),
            )]));
            assert_eq!(viewer.sample(&session).0, AgentStatus::Done);
            assert_eq!(viewer.runtime.launch_completion_revision, expected);
            for _ in 0..3 {
                let _ = viewer.runtime.snapshot(&session);
                viewer.sample(&session);
                assert_eq!(viewer.runtime.launch_completion_revision, expected);
            }
        }
        session.kill();
    }

    #[test]
    fn launch_completion_revision_keeps_every_coalesced_title_completion() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        session.process_drained(&drained(&[(
            "\x1b]0;\u{2733} Topic\x07",
            SystemTime::now(),
        )]));
        viewer.sample(&session);
        let trace = "\x1b]0;\u{280b} Topic\x07\x1b]0;\u{2733} Topic\x07";
        session.process_drained(&drained(&[(trace, SystemTime::now())]));
        viewer.sample(&session);
        assert_eq!(viewer.runtime.launch_completion_revision, 1);
        // The entire next pair of turns is hidden inside one UI drain. The
        // input checkpoint and final cached Done badge are unchanged.
        let before = viewer.runtime.snapshot(&session);
        session.process_drained(&drained(&[(&trace.repeat(2), SystemTime::now())]));
        viewer.sample(&session);
        let after = viewer.runtime.snapshot(&session);
        assert_eq!(after.status, before.status);
        assert_eq!(after.input_rev, before.input_rev);
        assert_eq!(viewer.runtime.launch_completion_revision, 3);
        viewer.sample(&session);
        assert_eq!(viewer.runtime.launch_completion_revision, 3);
        session.kill();
    }

    #[test]
    fn launch_completion_revision_preserves_launch_history_across_binding_and_exit() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        session.try_submit_input(b"\r").unwrap();
        session.process_drained(&drained(&[(
            "\x1b]0;\u{280b} Topic\x07\x1b]0;\u{2733} Topic\x07",
            SystemTime::now(),
        )]));
        viewer.sample(&session);
        assert_eq!(viewer.runtime.launch_completion_revision, 1);
        let switched = SystemTime::now();
        session.provider_switched(switched, switched);
        viewer.sample(&session);
        assert_eq!(
            viewer.runtime.launch_completion_revision, 1,
            "a binding switch is not completion"
        );
        for _ in 0..2 {
            viewer.runtime.reconcile(
                &session,
                TitleProvider::Claude,
                &[],
                &[],
                true,
                Instant::now(),
            );
            assert_eq!(
                viewer.runtime.launch_completion_revision, 2,
                "exit is one observed edge"
            );
        }
        assert_eq!(
            RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible)
                .launch_completion_revision,
            0
        );
        session.kill();
    }

    #[test]
    fn launch_completion_revision_counts_every_program_report_turn() {
        // Claude's Working-to-Idle report finishes no badge turn, but a held
        // close compares the launch count and must still see that it ran.
        let (session, _receiver) = fixture();
        let mut runtime = RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible);
        let now = Instant::now();
        for (wire, launch) in [
            (b"\x1b]7501;state=working\x07".as_slice(), 0),
            (b"\x1b]7501;state=idle\x07".as_slice(), 1),
            (b"\x1b]7501;state=idle\x07".as_slice(), 1),
            (
                b"\x1b]7501;state=working\x07\x1b]7501;state=done\x07".as_slice(),
                2,
            ),
        ] {
            session.test_program_status(wire);
            runtime.reconcile(&session, TitleProvider::Claude, &[], &[], false, now);
            assert_eq!(runtime.launch_completion_revision, launch);
        }
        assert_eq!(runtime.snapshot(&session).completion_revision, 1);
        session.kill();
    }

    #[test]
    fn automated_submissions_complete_once_per_turn_without_marking_human_activity() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        let mut last_status = AgentStatus::Idle;
        let mut completions = 0;
        let mut sample = || {
            let (status, _) = viewer.sample(&session);
            if status == AgentStatus::Done && last_status != AgentStatus::Done {
                completions += 1;
            }
            last_status = status;
            (status, completions)
        };

        let working = "\x1b]0;\u{280b} Topic\x07";
        let idle = "\x1b]0;\u{2733} Topic\x07";
        session.process_drained(&drained(&[(working, SystemTime::now())]));
        assert_eq!(sample(), (AgentStatus::Working, 0));

        // Auto types its configurable message, then deliberately submits it.
        // That arms even a pane which has not yet shown a startup Idle.
        session.write_input(b"please continue the remaining work");
        assert!(session.input_snapshot().1);
        assert!(!session.runtime_evidence(None).submitted);
        session.mark_turn_submitted();
        session.write_input(b"\r");
        assert!(!session.input_snapshot().1);
        assert_eq!(session.last_user_input(), None);
        session.process_drained(&drained(&[(idle, SystemTime::now())]));
        assert_eq!(sample(), (AgentStatus::Done, 1));
        assert_eq!(sample(), (AgentStatus::Done, 1));

        // A later automated turn has its own Working and completion. The
        // repeated Idle after it remains the same completion.
        session.write_input(b"continue");
        assert!(session.input_snapshot().1);
        session.mark_turn_submitted();
        session.write_input(b"\r");
        assert!(!session.input_snapshot().1);
        session.process_drained(&drained(&[(working, SystemTime::now())]));
        assert_eq!(sample(), (AgentStatus::Working, 1));
        session.process_drained(&drained(&[(idle, SystemTime::now())]));
        assert_eq!(sample(), (AgentStatus::Done, 2));
        assert_eq!(sample(), (AgentStatus::Done, 2));
        assert_eq!(session.last_user_input(), None);
        session.kill();
    }

    /// Drives the production reducer with observation times far enough apart
    /// to permit the same screen captures as distinct UI drain turns.
    struct Viewer {
        provider: TitleProvider,
        runtime: RuntimeStatusState,
        clock: Instant,
    }

    impl Viewer {
        fn new(provider: TitleProvider) -> Self {
            Self {
                provider,
                runtime: RuntimeStatusState::new(TerminalStatusCoverage::ProviderVisible),
                clock: Instant::now(),
            }
        }

        fn sample(&mut self, session: &TerminalSession) -> (AgentStatus, bool) {
            let (snapshot, _) = self.sample_at(session, self.clock);
            (snapshot.status, snapshot.attributable)
        }

        fn sample_at(
            &mut self,
            session: &TerminalSession,
            now: Instant,
        ) -> (super::TerminalRuntimeSnapshot, Option<Instant>) {
            let (_, deadline) =
                self.runtime
                    .reconcile(session, self.provider, &[], &[], false, now);
            self.clock = now + Duration::from_millis(60);
            (self.runtime.snapshot(session), deadline)
        }

        fn completion(
            &mut self,
            session: &TerminalSession,
        ) -> (AgentStatus, Option<AgentStatus>, bool) {
            let (status, _) = self.sample(session);
            (status, self.runtime.prev_raw, self.runtime.completion_armed)
        }
    }

    /// A tmux client can be switched to another session, and sends that one's title then.
    #[test]
    fn a_title_through_tmux_sets_the_status_and_names_no_conversation() {
        // Somebody's own options can pass titles on as well, in a session that muxel didn't
        // make. Those count as they always have.
        for (in_tmux, mark, conversations) in [
            (false, "", [Some(1), Some(2)]),
            (true, "", [Some(1), Some(2)]),
            (true, "$1:codex:", [None, None]),
        ] {
            let (session, _receiver) = if in_tmux {
                fixture_in_tmux()
            } else {
                fixture()
            };
            let mut viewer = Viewer::new(TitleProvider::Codex);
            for (n, state, status) in [
                (1, "Ready", AgentStatus::Idle),
                (2, "Working", AgentStatus::Working),
            ] {
                let id = format!("00000000-0000-4000-8000-00000000000{n}");
                session.process_output(format!("\x1b]0;{mark}{id} | {state}\x07").as_bytes());
                assert_eq!(viewer.sample(&session).0, status, "in tmux: {in_tmux}");
                assert_eq!(session.title(), Some(format!("{id} | {state}")));
                let conversation = conversations[n - 1];
                let hint = session.session_id_hint();
                assert_eq!(hint.is_some(), conversation.is_some(), "in tmux: {in_tmux}");
                assert_eq!(session.binding_revision(), conversation.unwrap_or(0));
            }
            session.kill();
        }
    }

    /// What the own session said before still holds: its Codex goes on working.
    #[test]
    fn a_title_without_the_own_sessions_mark_is_dropped() {
        let (session, _receiver) = fixture_in_tmux();
        let mut viewer = Viewer::new(TitleProvider::Codex);
        let mut show = |title: &str| {
            session.process_output(format!("\x1b]0;{title}\x07").as_bytes());
            viewer.sample(&session).0
        };
        let id = "00000000-0000-4000-8000-000000000001";
        show(&format!("$1:codex:{id} | Ready"));
        show(&format!("$1:codex:{id} | Working"));
        for other in [
            format!("$2:codex2:{id} | Ready"),
            // Made with the old name after somebody renamed this one.
            format!("$2:codex:{id} | Ready"),
            format!("{id} | Ready"),
            "[ ! ] Action Required | codex".into(),
            "$2:codex2:".into(),
            String::new(),
        ] {
            assert_eq!(show(&other), AgentStatus::Working, "{other:?}");
            assert_eq!(
                session.title(),
                Some(format!("{id} | Working")),
                "{other:?}"
            );
        }
        // The number stays when somebody renames the session.
        assert_eq!(show(&format!("$1:renamed:{id} | Ready")), AgentStatus::Done);
        session.kill();
    }

    /// Behind another window Claude's question is still open. Its title tells when it goes on.
    #[test]
    fn another_window_in_front_of_an_agent_changes_no_state() {
        let (session, _receiver) = fixture_in_tmux();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        let mut show = |shown: u8, title: &str, screen: &str| {
            let title = format!("$1:codex:on.bottom.0.1.1.1/0.0.80.23.{shown}.0.1.0.0:{title}");
            let screen = screen.replace('\n', "\r\n");
            session.process_output(format!("\x1b]0;{title}\x07\x1b[2J\x1b[H{screen}").as_bytes());
            viewer.sample(&session).0
        };
        let card = "Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";
        // A turn finishes only for an agent that muxel has seen waiting before.
        assert_eq!(show(1, "✳ Note", ""), AgentStatus::Idle);
        assert_eq!(show(1, "✳ Note", card), AgentStatus::Blocked);
        assert_eq!(show(0, "✳ Note", "$ ls"), AgentStatus::Blocked);
        assert_eq!(show(0, "⠂ Note", "$ ls"), AgentStatus::Working);
        assert_eq!(show(0, "✳ Note", card), AgentStatus::Done);
        // A muxel on another computer that knows no places has set its own format.
        // The whole screen is read then, so the card goes first.
        session.process_output("\x1b]0;$1:codex:⠂ Note\x07\x1b[2J\x1b[H".as_bytes());
        assert_eq!(viewer.sample(&session).0, AgentStatus::Working);
        assert_eq!(session.agent_place(), PanePlace::Unknown);
        session.kill();
    }

    /// A split keeps the session then, and no title takes back what the agent's said last.
    #[test]
    fn an_agent_that_ended_beside_a_tmux_split_is_busy_no_more() {
        let card = "Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\n\r\nEsc to cancel";
        for (provider, title, screen, status) in [
            (TitleProvider::Claude, "⠂ Note", "", AgentStatus::Working),
            (TitleProvider::Claude, "✳ Note", card, AgentStatus::Blocked),
            (
                TitleProvider::Grok,
                "/ - Thinking - grok",
                "",
                AgentStatus::Working,
            ),
            // Judged by its output alone, and the split has output too.
            (TitleProvider::Other, "", "$ ls", AgentStatus::Working),
        ] {
            let (session, _receiver) = fixture_in_tmux();
            let mut viewer = Viewer::new(provider);
            let titled =
                |place: &str, title: &str| format!("$1:codex:on.bottom.0.1.1.2/{place}:{title}");
            let mut show = |place: &str, title: &str, screen: &str| {
                let title = titled(place, title);
                let sent = format!("\x1b]0;{title}\x07\x1b[2J\x1b[H{screen}");
                session.process_output(sent.as_bytes());
                viewer.sample(&session).0
            };
            let here = "0.0.80.23.1.0.1.0.0";
            assert_eq!(show(here, title, screen), status, "{title}");
            // That isn't the end: most agents set none at first.
            assert_eq!(show(here, "", screen), status, "{title}");
            // Closed, and kept by `remain-on-exit`.
            for gone in ["", "0.0.80.23.1.0.1.0.1"] {
                assert_eq!(show(gone, "", "$ ls"), AgentStatus::Idle, "{title}");
            }
            assert_eq!(viewer.runtime.launch_completion_revision, 0, "{title}");
            assert!(viewer.runtime.ended_mid_turn, "{title}");
            // Neither another session's title nor a muxel on another computer that knows no
            // places tells that it goes on.
            for other in ["$2:other:their title", "$1:codex:"] {
                session.process_output(format!("\x1b]0;{other}\x07").as_bytes());
                viewer.sample(&session);
                assert!(viewer.runtime.ended_mid_turn, "{title}: {other}");
            }
            // Its pane was only moved, and is back.
            session.process_output(format!("\x1b]0;{}\x07", titled(here, "")).as_bytes());
            viewer.sample(&session);
            assert!(!viewer.runtime.ended_mid_turn, "{title}");
            session.kill();
        }
    }

    /// The window can have the size of a larger client then, and the title doesn't tell where
    /// this one shows the pane.
    #[test]
    fn an_agent_is_back_in_its_tmux_session_whatever_the_windows_size() {
        let (session, _receiver) = fixture_in_tmux();
        let mut viewer = Viewer::new(TitleProvider::Other);
        for (sent, place, ended) in [
            ("0.1.1.2/0.0.80.11.1.0.1.0.0", None, false),
            ("0.1.1.1/", Some(PanePlace::Gone), true),
            (
                "1.1.1.2/0.0.200.30.1.0.0.0.0",
                Some(PanePlace::Unknown),
                false,
            ),
        ] {
            let title = format!("\x1b]0;$1:codex:on.bottom.{sent}:\x07work\r\n");
            session.process_output(title.as_bytes());
            viewer.sample(&session);
            if let Some(place) = place {
                assert_eq!(session.agent_place(), place, "{sent}");
            }
            assert_eq!(viewer.runtime.ended_mid_turn, ended, "{sent}");
        }
        session.kill();
    }

    /// An agent that ends with its turn can have both in one read.
    #[test]
    fn a_turn_that_finished_before_the_agent_ended_in_tmux_counts() {
        let (session, _receiver) = fixture_in_tmux();
        let mut viewer = Viewer::new(TitleProvider::Claude);
        let sent = |place: &str, title: &str| {
            format!("\x1b]0;$1:codex:on.bottom.0.1.1.1/{place}:{title}\x07")
        };
        let here = "0.0.80.23.1.0.1.0.0";
        let mut statuses = Vec::new();
        for batch in [
            sent(here, "✳ Note"),
            sent(here, "⠂ Note"),
            sent(here, "✳ Note") + &sent("", ""),
        ] {
            session.process_output(batch.as_bytes());
            statuses.push(viewer.sample(&session).0);
        }
        use AgentStatus::{Done, Idle, Working};
        assert_eq!(statuses, [Idle, Working, Done]);
        assert!(!viewer.runtime.ended_mid_turn);
        session.kill();
    }

    /// The titles of `codex_resume_reports_working_at_boot_without_a_turn`, without the
    /// reports, which tmux drops.
    #[test]
    fn a_codex_that_only_starts_has_finished_no_turn() {
        let thread = "$1:codex:019f95d7-db31-7db0-904d-9e08330e0021";
        let titles = ["Ready", "Starting ⠼", "Ready"].map(|s| format!("\x1b]0;{thread} | {s}\x07"));
        for (batches, seen) in [
            (
                titles.to_vec(),
                vec![AgentStatus::Idle, AgentStatus::Working, AgentStatus::Idle],
            ),
            (vec![titles.concat()], vec![AgentStatus::Idle]),
        ] {
            let (session, _receiver) = fixture_in_tmux();
            let mut viewer = Viewer::new(TitleProvider::Codex);
            let mut show = |titles: &str| {
                session.process_output(titles.as_bytes());
                viewer.sample(&session).0
            };
            let statuses: Vec<_> = batches.iter().map(|batch| show(batch)).collect();
            assert_eq!(statuses, seen);
            // The first real turn still finishes.
            show(&format!("\x1b]0;{thread} | Working ⠼\x07"));
            assert_eq!(show(&titles[0]), AgentStatus::Done);
            assert_eq!(viewer.runtime.launch_completion_revision, 1);
            session.kill();
        }
    }

    /// muxel can attach in the middle of a turn, after a restart or a lost connection. The
    /// first title is Working then, and nobody has submitted anything here.
    #[test]
    fn a_codex_in_tmux_finishes_the_turn_muxel_found_it_in() {
        let [ready, working, starting] = ["Ready", "Working ⠼", "Starting ⠼"]
            .map(|s| format!("\x1b]0;$1:codex:00000000-0000-4000-8000-000000000001 | {s}\x07"));
        let (done, idle) = ((AgentStatus::Done, 1), (AgentStatus::Idle, 0));
        for (batches, end) in [
            (vec![working.clone(), ready.clone()], done),
            (vec![working.clone() + &ready], done),
            (vec![ready.clone() + &working, ready.clone()], done),
            (vec![starting.clone(), working.clone(), ready.clone()], done),
            // It only started.
            (vec![starting.clone(), ready.clone()], idle),
        ] {
            let (session, _receiver) = fixture_in_tmux();
            let mut viewer = Viewer::new(TitleProvider::Codex);
            let mut last = AgentStatus::Idle;
            for batch in &batches {
                session.process_output(batch.as_bytes());
                last = viewer.sample(&session).0;
            }
            let finished = viewer.runtime.launch_completion_revision;
            assert_eq!((last, finished), end, "{batches:?}");
            session.kill();
        }
    }

    /// Starting drops a turn that is still open, and none that had finished before it.
    #[test]
    fn a_codex_that_starts_again_has_not_finished_the_turn_it_left_open() {
        let titles = [
            "Ready",
            "Working ⠼",
            "Ready",
            "Working ⠼",
            "Starting ⠼",
            "Ready",
        ]
        .map(|state| format!("\x1b]0;$1:codex:00000000-0000-4000-8000-000000000001 | {state}\x07"));
        // One read can end after any of them, also after the last.
        let cuts = (1..=titles.len())
            .map(|cut| vec![titles[..cut].concat(), titles[cut..].concat()])
            .chain([titles.to_vec()]);
        for batches in cuts {
            let (session, _receiver) = fixture_in_tmux();
            let mut viewer = Viewer::new(TitleProvider::Codex);
            let mut last = AgentStatus::Idle;
            for batch in &batches {
                session.process_output(batch.as_bytes());
                last = viewer.sample(&session).0;
            }
            assert_eq!(last, AgentStatus::Idle, "{batches:?}");
            assert_eq!(viewer.runtime.launch_completion_revision, 1, "{batches:?}");
            session.kill();
        }
    }

    /// Without tmux Starting counts as the work it shows as. A turn can end while Codex still
    /// starts its MCP servers, and then Ready comes right after it.
    #[test]
    fn a_codex_without_tmux_finishes_a_turn_that_ends_while_it_starts() {
        let id = "00000000-0000-4000-8000-000000000001";
        let titles = ["Working ⠼", "Starting ⠼", "Ready"].map(|s| format!("\x1b]0;{id} | {s}\x07"));
        for batches in [titles.to_vec(), vec![titles.concat()]] {
            let (session, _receiver) = fixture();
            let mut viewer = Viewer::new(TitleProvider::Codex);
            session.process_output(titles[2].as_bytes());
            viewer.sample(&session);
            session.try_submit_input(b"\r").unwrap();
            let mut last = AgentStatus::Idle;
            for batch in &batches {
                session.process_output(batch.as_bytes());
                last = viewer.sample(&session).0;
            }
            assert_eq!(last, AgentStatus::Done, "{batches:?}");
            assert_eq!(viewer.runtime.launch_completion_revision, 1, "{batches:?}");
            session.kill();
        }
    }

    /// Codex clears its title when it ends, and tmux passes an empty one on once Codex's
    /// pane has ended beside a split. Nothing later would say that it no longer works.
    #[test]
    fn an_empty_title_ends_codexs_busy_state_and_finishes_nothing() {
        let id = "00000000-0000-4000-8000-000000000001";
        let (ready, working) = (format!("{id} | Ready"), format!("{id} | Working ⠋"));
        let asking = format!("[ ! ] Action Required | {id}");
        for (last, before, after) in [
            (&working, AgentStatus::Working, AgentStatus::Idle),
            (&asking, AgentStatus::Blocked, AgentStatus::Idle),
            // A turn that had finished stays finished.
            (&ready, AgentStatus::Done, AgentStatus::Done),
        ] {
            let (session, _receiver) = fixture();
            let mut viewer = Viewer::new(TitleProvider::Codex);
            let mut show = |title: &str| {
                session.process_output(format!("\x1b]0;{title}\x07").as_bytes());
                viewer.sample(&session).0
            };
            show(&ready);
            session.try_submit_input(b"\r").unwrap();
            show(&working);
            assert_eq!(show(last), before);
            assert_eq!(show(""), after, "{last}");
            let finished = u64::from(before == AgentStatus::Done);
            assert_eq!(
                viewer.runtime.launch_completion_revision, finished,
                "{last}"
            );
            session.kill();
        }
    }

    /// A Grok 1.0.77 turn, titled as that release titled one through muxel's
    /// PTY: Working while it works and Done once only the session name is left,
    /// so ctl sees the prompt it sent start and finish.
    #[test]
    fn a_grok_turn_titled_with_ascii_frames_works_until_it_is_done() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Grok);
        session.process_output(b"\x1b]0;grok\x07");
        assert_eq!(viewer.sample(&session).0, AgentStatus::Idle);
        session.mark_turn_submitted();
        for title in [
            "| - Waiting for response… - grok",
            "/ - Thinking - grok",
            "\\ - Ping localhost fifteen times and wait… - Ping localhost fifteen times command - grok",
            "- - Running stop hook… - Ping localhost fifteen times command - grok",
        ] {
            session.process_output(format!("\x1b]0;{title}\x07").as_bytes());
            assert_eq!(viewer.sample(&session).0, AgentStatus::Working, "{title:?}");
        }
        session.process_output("\x1b]0;Ping localhost fifteen times command - grok\x07".as_bytes());
        assert_eq!(viewer.sample(&session), (AgentStatus::Done, true));
        session.kill();
    }

    #[test]
    fn while_a_switch_settles_process_exit_bell_and_program_status_are_attributable() {
        use TerminalStatusReason::*;
        for reason in [
            ProcessExit,
            ProgramStatus(None),
            ProgramStatus(Some(ProgramStatusKind::Question)),
            ProgramStatusError,
            BlockedMarker,
            WorkingMarker,
            ProviderTitle,
            ProviderScreen,
            Bell,
            ProviderHook,
            RecentOutput,
            Quiet,
        ] {
            assert!(status_is_attributable(false, false, reason), "{reason:?}");
            assert_eq!(
                status_is_attributable(true, false, reason),
                matches!(
                    reason,
                    ProcessExit | Bell | ProgramStatus(_) | ProgramStatusError
                ),
                "{reason:?}"
            );
            // A held screen marker stays the old conversation's after the
            // window too.
            assert_eq!(
                status_is_attributable(false, true, reason),
                !matches!(reason, ProviderScreen | BlockedMarker | WorkingMarker),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn an_old_blocked_title_around_a_switch_shows_but_is_not_attributable() {
        let (session, _receiver) = fixture();
        let registered = SystemTime::now() - Duration::from_secs(1);
        // Grok's old conversation asked for approval just before it switched.
        session.process_drained(&drained(&[(
            "\x1b]0;\u{26a0} Action Required - \u{280b} - Preparing question\u{2026} - Old - grok\x07",
            registered - Duration::from_millis(500),
        )]));
        let mut viewer = Viewer::new(TitleProvider::Grok);
        session.provider_switched_at(registered, registered, SystemTime::now());

        assert!(session.runtime_evidence(None).settling);
        assert_eq!(
            viewer.sample(&session),
            (AgentStatus::Blocked, false),
            "shown as level state, but no notification can come of it"
        );

        // The new conversation asks for approval, read after the window.
        session.process_drained(&drained(&[(
            "\x1b]0;\u{26a0} Action Required - \u{280b} - Preparing question\u{2026} - New - grok\x07",
            registered + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert!(!session.runtime_evidence(None).settling);
        assert_eq!(
            viewer.sample(&session),
            (AgentStatus::Blocked, true),
            "a Blocked from fresh evidence notifies"
        );
        session.kill();
    }

    #[test]
    fn an_old_blocked_prompt_around_a_switch_shows_but_is_not_attributable() {
        let (session, _receiver) = fixture();
        let hook = SystemTime::now() - Duration::from_secs(1);
        let prompt = "Do you want to proceed?\r\n\u{276f} 1. Yes\r\n  2. Yes, and don't ask again\r\n  3. No\r\nEsc to cancel";
        // The old conversation's permission prompt, drawn just before Claude
        // switched; no title.
        session.process_drained(&drained(&[(prompt, hook - Duration::from_millis(500))]));
        let mut viewer = Viewer::new(TitleProvider::Claude);
        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));

        assert!(session.runtime_evidence(None).settling);
        assert_eq!(
            viewer.sample(&session),
            (AgentStatus::Blocked, false),
            "the prompt still shows, but no notification can come of it"
        );

        // Harmless output read after the window (the cursor hidden and shown
        // again) ends settling but leaves the old prompt on screen.
        let fresh = hook + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[("\x1b[?25l\x1b[?25h", fresh)]));
        assert!(!session.runtime_evidence(None).settling);
        assert_eq!(
            viewer.sample(&session),
            (AgentStatus::Blocked, false),
            "fresh bytes don't make an unchanged prompt the new conversation's"
        );

        // The prompt goes, then the new conversation draws its own.
        session.process_drained(&drained(&[(
            "\x1b[2J\x1b[H",
            fresh + Duration::from_millis(100),
        )]));
        assert_eq!(viewer.sample(&session), (AgentStatus::Idle, true));
        session.process_drained(&drained(&[(prompt, fresh + Duration::from_millis(200))]));
        assert_eq!(
            viewer.sample(&session),
            (AgentStatus::Blocked, true),
            "a prompt drawn after the old one went notifies"
        );
        session.kill();
    }

    #[test]
    fn the_settle_deadline_does_not_release_a_held_screen_marker() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Grok);
        let clock = viewer.clock;
        let hook = SystemTime::now() - Duration::from_secs(1);
        let row = "◎ 1 command still running · send a message to interrupt";
        let working = "\x1b]0;\u{2839} - Responding - Topic - grok\x07";
        // A running row and a Working title, both read inside the window.
        session.process_drained(&drained(&[
            (row, hook + Duration::from_millis(100)),
            (working, hook + Duration::from_millis(110)),
        ]));
        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
        let (snapshot, deadline) = viewer.sample_at(&session, clock);
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(!snapshot.attributable);
        // Past the settle deadline the title is level state, but it was read
        // inside the window: it can't confirm the old row as the new one's.
        let late = deadline.expect("a settle deadline") + Duration::from_secs(5);
        let (snapshot, _) = viewer.sample_at(&session, late);
        assert!(
            !session
                .runtime_evidence_at(None, wall_time_at(late))
                .settling
        );
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(!snapshot.attributable, "the row is still held");
        assert!(viewer.runtime.screen_held);
        // A title read after the window that agrees ends the hold.
        let fresh = hook + SWITCH_SLACK + SWITCH_SETTLE + Duration::from_secs(1);
        session.process_drained(&drained(&[(working, fresh)]));
        let (snapshot, _) = viewer.sample_at(&session, late + Duration::from_millis(60));
        assert!(!viewer.runtime.screen_held);
        assert!(snapshot.attributable);
        session.kill();
    }

    #[test]
    fn a_split_title_opened_inside_the_window_cannot_release_a_screen_hold() {
        let (session, _receiver) = fixture();
        let mut viewer = Viewer::new(TitleProvider::Grok);
        let clock = viewer.clock;
        let hook = SystemTime::now() - Duration::from_secs(1);
        let row = "◎ 1 command still running · send a message to interrupt";
        let working_prefix = "\x1b]0;\u{2839} - Responding - Topic - grok";
        let working = "\x1b]0;\u{2839} - Responding - Topic - grok\x07";
        session.process_drained(&drained(&[
            (row, hook + Duration::from_millis(90)),
            (working_prefix, hook + Duration::from_millis(100)),
        ]));
        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
        let (_, deadline) = viewer.sample_at(&session, clock);
        assert!(viewer.runtime.screen_held);

        // VTE dispatches the title on this later BEL, but its read time is
        // still the prefix's time inside the switch window.
        let after_window = hook + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[("\x07", after_window)]));
        let late = deadline.expect("a settle deadline") + Duration::from_secs(5);
        let (snapshot, _) = viewer.sample_at(&session, late);
        assert!(
            !session
                .runtime_evidence_at(None, wall_time_at(late))
                .title_fresh
        );
        assert_eq!(snapshot.status, AgentStatus::Working);
        assert!(!snapshot.attributable);
        assert!(viewer.runtime.screen_held);

        // A newly opened title read after the window confirms the marker.
        let fresh = after_window + Duration::from_secs(1);
        session.process_drained(&drained(&[(working, fresh)]));
        let (snapshot, _) = viewer.sample_at(&session, late + Duration::from_millis(60));
        assert!(
            session
                .runtime_evidence_at(None, wall_time_at(late))
                .title_fresh
        );
        assert!(!viewer.runtime.screen_held);
        assert!(snapshot.attributable);
        session.kill();
    }

    #[test]
    fn a_screen_hold_ends_when_the_marker_goes_or_a_fresh_title_agrees() {
        use AgentStatus::*;
        assert!(screen_hold_after(true, Some(Blocked), None));
        assert!(screen_hold_after(true, Some(Blocked), Some(Idle)));
        assert!(!screen_hold_after(true, None, None), "the marker went");
        assert!(
            !screen_hold_after(true, Some(Working), Some(Working)),
            "a title read after the window agrees"
        );
        assert!(
            !screen_hold_after(false, Some(Blocked), None),
            "once ended, a marker that reappears is the new conversation's"
        );
    }

    #[test]
    fn a_fresh_bell_while_a_switch_settles_is_attributable() {
        let (session, _receiver) = fixture();
        let hook = SystemTime::now() - Duration::from_secs(1);
        session.process_drained(&drained(&[(
            "\x1b]0;\u{2733} Topic\x07",
            hook + Duration::from_millis(200),
        )]));
        let mut viewer = Viewer::new(TitleProvider::Claude);
        session.provider_switched_at(hook, hook, hook + Duration::from_millis(400));
        // The title read inside the window is still current, but the bell
        // was read after it: the new conversation rang it.
        session.process_drained(&drained(&[(
            "\x07",
            hook + SWITCH_SLACK + Duration::from_millis(100),
        )]));
        assert!(session.runtime_evidence(None).settling);
        assert!(session.has_bell());
        assert_eq!(viewer.sample(&session), (AgentStatus::Done, true));
        session.kill();
    }

    #[test]
    fn an_enter_before_a_whole_second_registration_ends_never_arms() {
        let (session, _receiver) = fixture();
        // Grok registered the resumed session in the second that began at
        // `second` and wrote that second whole; it switched later in it. The
        // old conversation's Enter came before the switch.
        let second = SystemTime::now() - Duration::from_millis(300);
        session.mark_turn_submitted();
        // muxel reports the switch as that whole second, up to its last instant.
        session.provider_switched_at(second, second + Duration::from_secs(1), SystemTime::now());
        assert!(
            !session.runtime_evidence(None).submitted,
            "the Enter went to the old conversation"
        );

        // The new conversation works and finishes, read after the window.
        let fresh = second + Duration::from_secs(1) + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[
            ("\x1b]0;\u{2839} - Responding - Review - grok\x07", fresh),
            (
                "\x1b]0;Review - grok\x07",
                fresh + Duration::from_millis(10),
            ),
        ]));
        let (status, _, _) = Viewer::new(TitleProvider::Grok).completion(&session);
        assert_eq!(status, AgentStatus::Idle, "no completion for the old Enter");
        session.kill();
    }

    #[test]
    fn a_turn_queued_before_a_switch_never_completes_after_it() {
        let (session, _receiver) = fixture();
        // Claude's hook ran at `hook`; muxel read its record at `learned`.
        let hook = SystemTime::now() - Duration::from_secs(1);
        let learned = hook + Duration::from_millis(400);
        session.provider_switched_at(hook, hook, learned);
        // The old conversation's last turn ended as Claude switched: Working,
        // Idle and its bell, read just after the hook ran and drained only now.
        session.process_drained(&drained(&[
            (
                "\x1b]0;\u{25d0} Old topic\x07",
                hook + Duration::from_millis(20),
            ),
            (
                "\x1b]0;\u{2733} Old topic\x07\x07",
                hook + Duration::from_millis(30),
            ),
        ]));

        assert!(!session.has_bell(), "its bell rings for no binding");
        let evidence = session.runtime_evidence(None);
        assert!(evidence.titles.is_empty(), "no edge to complete");
        assert!(evidence.settling);
        // The current title still shows, as level state.
        assert_eq!(session.title().as_deref(), Some("\u{2733} Old topic"));
        let mut viewer = Viewer::new(TitleProvider::Claude);
        let (status, prev_raw, armed) = viewer.completion(&session);
        assert_eq!(status, AgentStatus::Idle, "no Done, so no notification");
        assert_eq!((prev_raw, armed), (None, false), "nor a Done later");
        session.kill();
    }

    #[test]
    fn a_switch_keeps_the_new_title_and_waits_for_fresh_evidence() {
        let (session, _receiver) = fixture();
        let hook = SystemTime::now() - Duration::from_secs(1);
        let learned = hook + Duration::from_millis(800);
        session.process_drained(&drained(&[
            // Long before the switch: the old conversation's title.
            (
                "\x1b]0;\u{2733} Old topic\x07",
                hook - Duration::from_secs(10),
            ),
            // After the hook ran, before muxel's tick read its record: the
            // new conversation's.
            (
                "\x1b]0;\u{2733} New topic\x07",
                hook + Duration::from_millis(200),
            ),
        ]));
        session.provider_switched_at(hook, hook, learned);
        assert_eq!(
            session.title().as_deref(),
            Some("\u{2733} New topic"),
            "new output before the tick is kept"
        );
        let evidence = session.runtime_evidence(None);
        assert!(evidence.titles.is_empty());
        assert!(evidence.settling);
        let mut viewer = Viewer::new(TitleProvider::Claude);
        let (status, prev_raw, armed) = viewer.completion(&session);
        assert_eq!((status, prev_raw, armed), (AgentStatus::Idle, None, false));

        // A turn submitted after the switch, its frames read after the window.
        session.mark_turn_submitted();
        session.write_input(b"\r");
        let fresh = hook + SWITCH_SLACK + Duration::from_millis(100);
        session.process_drained(&drained(&[
            ("\x1b]0;\u{25d0} New topic\x07", fresh),
            (
                "\x1b]0;\u{2733} New topic\x07",
                fresh + Duration::from_millis(10),
            ),
        ]));
        let evidence = session.runtime_evidence(None);
        assert!(!evidence.settling);
        assert!(evidence.submitted);
        assert_eq!(
            title_status_trace(TitleProvider::Claude, None, &evidence.titles),
            vec![AgentStatus::Working, AgentStatus::Idle]
        );
        let (status, _, _) = viewer.completion(&session);
        assert_eq!(status, AgentStatus::Done, "the new conversation's turn");
        session.kill();
    }

    #[test]
    fn a_legacy_grok_switch_keeps_new_evidence_and_completes_nothing() {
        let (session, _receiver) = fixture();
        let scanned_at = SystemTime::now();
        let previous_scan = scanned_at - Duration::from_secs(1);
        // Between two registry reads, the resumed conversation works,
        // finishes and rings.
        session.process_drained(&drained(&[
            (
                "\x1b]0;\u{2839} - Responding - Review - grok\x07",
                previous_scan + Duration::from_millis(300),
            ),
            (
                "\x1b]0;Review - grok\x07\x07",
                previous_scan + Duration::from_millis(600),
            ),
        ]));
        // The second read finds a row with no registration time.
        session.provider_switched_at(previous_scan, scanned_at, scanned_at);

        assert_eq!(
            session.title().as_deref(),
            Some("Review - grok"),
            "the new conversation's title is not retired"
        );
        assert!(!session.has_bell());
        let evidence = session.runtime_evidence(None);
        assert!(evidence.titles.is_empty());
        assert!(evidence.settling);
        let (status, prev_raw, armed) = Viewer::new(TitleProvider::Grok).completion(&session);
        assert_eq!(status, AgentStatus::Idle, "no fabricated completion");
        assert_eq!((prev_raw, armed), (None, false));
        session.kill();
    }
}

#[cfg(test)]
mod display_tests {
    use super::{DisplayEpoch, DisplayStamps};

    #[test]
    fn a_terminal_is_displayed_until_its_window_renders_without_it() {
        let mut stamps = DisplayStamps::default();
        assert!(!stamps.displayed(), "never shown");

        let main = DisplayEpoch::default();
        main.advance();
        stamps.record(&main);
        assert!(
            stamps.displayed(),
            "shown until its window renders again, so never if it doesn't"
        );
        main.advance();
        assert!(!stamps.displayed(), "the next render left it out");

        // Hidden in one window, shown in another.
        let popout = DisplayEpoch::default();
        popout.advance();
        stamps.record(&popout);
        main.advance();
        assert!(stamps.displayed());
        drop(popout);
        assert!(!stamps.displayed(), "a closed window shows nothing");

        main.advance();
        stamps.record(&main);
        assert!(stamps.displayed(), "shown again");
    }
}
