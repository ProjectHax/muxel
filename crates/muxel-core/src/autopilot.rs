//! Auto-continue: nudge a stalled agent to keep going when its plan isn't done.
//!
//! Agents that lay out a multi-phase plan sometimes finish the first phase and
//! stop, waiting, even though the todo list still has unchecked items. This is the
//! pure, I/O-free brain behind the pane's **Auto** toggle: given what an agent
//! pane is doing and what's on its screen, it decides whether to type `continue`.
//!
//! Everything here is deterministic and unit-tested. The app (`muxel` crate)
//! samples each auto-enabled pane every tick, feeds its status and visible screen
//! to [`AutoContinue::step`], and acts on the returned [`AutoAction`]. No timers,
//! no I/O, no agent-specific coupling beyond the todo-list heuristics below.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// What gets typed (then Enter) when the agent is nudged, unless the user has set
/// their own in Settings → General ([`crate::Settings::auto_continue_message`]).
pub const AUTO_CONTINUE_MESSAGE: &str = "continue";

/// The auto-continue message to save for what the user typed into the setting.
/// It is typed into the agent's prompt and followed by Enter, so a line break
/// inside it would submit half of it, and any other control character is a key
/// there: what they part is joined with spaces. Blank restores the default, since
/// an empty message would only press Enter on an empty prompt.
pub fn auto_continue_message(typed: &str) -> String {
    let joined = typed
        .split(char::is_control)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        AUTO_CONTINUE_MESSAGE.to_string()
    } else {
        joined
    }
}

/// A pane's own auto-continue message for what the user typed into its popup,
/// given the `default` from Settings. `None` means the pane follows the default:
/// a blank entry, or one that says the same as the default (the popup opens
/// pre-filled with it, so saving it untouched mustn't pin today's default to the
/// pane).
pub fn pane_auto_continue_message(typed: &str, default: &str) -> Option<String> {
    if typed.trim().is_empty() {
        return None;
    }
    let message = auto_continue_message(typed);
    (message != auto_continue_message(default)).then_some(message)
}

/// Whether a pane's saved message (`pane`) is its own rather than the `default`
/// from Settings — what the pane's **Auto** button marks with a `*` while it's on.
/// Compared as typed, since a default changed later can come to say the same thing.
pub fn has_own_auto_continue_message(pane: Option<&str>, default: &str) -> bool {
    pane.is_some_and(|message| auto_continue_message(message) != auto_continue_message(default))
}

/// How many times in a row `continue` may fire without the screen changing at all
/// before auto-continue gives up and hands the pane back to the user. This is the
/// guard against a dead loop — e.g. an agent that errors out the instant it
/// resumes, re-pausing on the very same screen, forever. A responsive agent that
/// keeps answering with fresh text never trips it, even if no todo item completes.
pub const MAX_NO_PROGRESS_CONTINUES: u32 = 3;

/// Ticks (the app samples ~once a second) to wait before nudging the *same*
/// unchanged screen again — grace for the agent to react to the last nudge before
/// we conclude it did nothing. A nudge is never delayed when the todo list has
/// actually moved; the cooldown only paces retries against a frozen screen.
pub const COOLDOWN_TICKS: u32 = 5;

/// How many consecutive ticks the *whole visible screen* must be unchanged before
/// the pane counts as genuinely idle rather than mid-work.
///
/// This is the real "is it working?" test, and it doesn't depend on any status
/// marker: a working agent repaints every tick — a rotating spinner glyph,
/// streaming output — so its screen is never still, while a paused one is frozen.
/// Waiting for stillness is what stops auto-continue from firing over an agent that
/// is plainly busy but whose "working" marker muxel happened not to recognize.
/// ("Still" ignores digits — see [`screen_digest`] — so a lone ticking counter on
/// an otherwise idle screen doesn't masquerade as work.)
pub const STABLE_TICKS_REQUIRED: u32 = 3;

/// How many ticks Auto waits before it tells the user what it waits for.
pub const WAITING_TICKS: u32 = 60;

/// What an agent pane is doing, coarsened from its lifecycle status: the two
/// paused states (idle / finished-a-turn) collapse to one, since auto-continue
/// treats them alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneActivity {
    /// Generating or running tools — nothing to do but wait.
    Working,
    /// Waiting on a permission/approval prompt. Never auto-continued: it needs a
    /// real yes/no, and `continue` isn't an answer to it.
    Blocked,
    /// Idle or finished a turn, with nothing in the way of the message — the state a
    /// nudge acts on.
    Paused,
    /// Paused, with text in the input box that hasn't been sent, or muxel can't tell yet
    /// that there's none. The message would go out with it.
    Drafted,
    /// Paused, and muxel can't read an input box here. The agent may be asking something,
    /// have ended or still be starting.
    Boxless,
}

/// What an agent's input box holds, as far as muxel can read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxSeen<'a> {
    /// Nothing but the agent's own suggestion.
    Empty,
    /// It looks empty, but something that went in may not be drawn yet.
    Settling,
    /// Text that hasn't been sent.
    Text(&'a str),
    /// There's no box that muxel can read. That's no empty one.
    Unread,
}

/// What the app should do with a pane this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoAction {
    /// Leave it alone.
    None,
    /// Type [`AUTO_CONTINUE_MESSAGE`] and press Enter.
    Continue,
    /// It has waited for a while on an agent that doesn't have the keyboard in tmux. Still
    /// on. The app tells the user, once until the agent has it back.
    WaitsForKeyboard,
    /// It has waited for a while on text in the input box. Still on. The app tells the
    /// user, once until the agent works again.
    WaitsForText,
    /// The same, while muxel can't read an input box.
    WaitsForBox,
    /// Auto-continue disarmed itself: `continue` fired repeatedly against a screen
    /// that never changed — a dead loop. The app tells the user and clears the toggle.
    StopStalled,
    /// Auto-continue disarmed itself: the agent says it has finished / has nothing
    /// left it can do. Nudging further just produces another "nothing to do" reply,
    /// so it stops. The app tells the user and clears the toggle.
    StopDone,
}

/// Per-pane auto-continue state. Runtime-only (never persisted): arming an agent
/// to keep itself going is not something to silently resume on a fresh launch.
#[derive(Clone, Debug, Default)]
pub struct AutoContinue {
    /// Whether the pane's Auto toggle is on.
    pub enabled: bool,
    /// Screen digest last tick, to notice repaints (the stillness signal).
    last_screen: Option<u64>,
    /// Consecutive ticks the screen has been unchanged (see [`STABLE_TICKS_REQUIRED`]).
    stable_ticks: u32,
    /// Ticks left before the same unchanged screen may be nudged again.
    cooldown: u32,
    /// The screen digest at the last nudge. A *change* from this means the agent
    /// produced something new — progress — and earns an immediate re-nudge; an
    /// unchanged one only re-nudges after the cooldown, and counts toward the stall
    /// guard. Using the whole screen (not just the todo counts) is deliberate: an
    /// agent that keeps answering with fresh analysis is making progress even when
    /// no checkbox moves, while a true dead loop repeats itself verbatim.
    last_nudge_screen: Option<u64>,
    /// Consecutive nudges fired against an unchanged screen.
    no_progress: u32,
    /// For how many ticks the agent has waited without the keyboard.
    keyless_ticks: u32,
    /// Whether the user was told of that.
    keyless_told: bool,
    /// Whether the last screen that could be read had work left. `None` when the agent has
    /// done something since.
    work_left: Option<bool>,
    /// What hasn't been sent: the text in the input box, or how much was typed where muxel
    /// can't read one. Blank while it can't tell yet that there's nothing.
    unsent: Option<String>,
    /// Whether muxel has read an input box here. Then it's Claude or Codex, whatever the
    /// pane was started with.
    box_read: bool,
    /// For how many ticks there has been no box to read, with work left.
    boxless_ticks: u32,
    /// What the user was told that it waits for: this `unsent`, or `None` for a box that
    /// muxel can read.
    told: Option<Option<String>>,
}

impl AutoContinue {
    /// Turn auto-continue on, ready to fire on the next pause with work left.
    pub fn enable(&mut self) {
        *self = Self {
            enabled: true,
            ..Self::default()
        };
    }

    /// Turn it off and forget everything.
    pub fn disable(&mut self) {
        *self = Self::default();
    }

    /// Drop the per-screen tracking (stillness, cooldown, last-nudge screen, stall
    /// count) while leaving the on/off state untouched.
    ///
    /// Call this whenever the pane's terminal is replaced under it — a restart, or
    /// a remote reattach that replays the old scrollback. Without it, the fresh
    /// screen is compared against the dead terminal's and cooldown, so `continue`
    /// can fire again for work the agent already did. After it, the new
    /// terminal is judged from scratch: it must settle, then it nudges at most once
    /// for the current state.
    pub fn rebaseline(&mut self) {
        if self.enabled {
            self.enable();
        }
    }

    /// A tick in which the agent itself promised to continue later (such as
    /// Claude's usage-limit reset). Reset stillness and wait counters so that
    /// cancelling the wait still requires a settled screen before nudging.
    pub fn waiting_for_agent(&mut self) {
        if !self.enabled {
            return;
        }
        self.last_screen = None;
        self.stable_ticks = 0;
        self.keyless_ticks = 0;
        self.boxless_ticks = 0;
    }

    /// A tick in which something else in tmux has the keyboard, such as a split or copy mode.
    /// Nothing is typed then, and the screen counts as still only from when the agent has it
    /// back. That can last, so the user is told if there's work left, or if muxel can't tell.
    /// `waiting` is whether the agent is paused, and `screen` what it shows, if that's in sight.
    pub fn without_keyboard(&mut self, waiting: bool, screen: Option<&str>) -> AutoAction {
        if !self.enabled {
            return AutoAction::None;
        }
        self.cooldown = self.cooldown.saturating_sub(1);
        self.last_screen = None;
        self.stable_ticks = 0;
        if !waiting {
            self.keyless_ticks = 0;
            self.work_left = None;
            return AutoAction::None;
        }
        if let Some(screen) = screen {
            self.work_left = Some(has_work(screen));
        }
        if self.work_left == Some(false) {
            return AutoAction::None;
        }
        self.keyless_ticks = self.keyless_ticks.saturating_add(1);
        // One who knows already that it waits here for something isn't told of this, too.
        if self.keyless_told || self.told.is_some() || self.keyless_ticks < WAITING_TICKS {
            return AutoAction::None;
        }
        self.keyless_told = true;
        AutoAction::WaitsForKeyboard
    }

    /// What a paused agent's input box makes of its state. `typed` is for an agent whose box
    /// muxel can't read: the input revision if text was typed there since the last Enter.
    /// `None` for Claude, Codex, and a shell or host that they can be started from.
    pub fn paused(&mut self, seen: BoxSeen<'_>, typed: Option<Option<u64>>) -> PaneActivity {
        self.box_read |= seen != BoxSeen::Unread;
        let typed = typed.filter(|_| !self.box_read);
        let unsent = match (seen, typed) {
            (BoxSeen::Text(text), _) => Some(text.to_owned()),
            (BoxSeen::Settling, _) => Some(String::new()),
            (BoxSeen::Unread, Some(Some(revision))) => Some(revision.to_string()),
            (BoxSeen::Empty | BoxSeen::Unread, _) => None,
        };
        if self.unsent != unsent {
            // [`Self::step`] isn't shown what's in the box, but nobody is still there.
            self.unsent = unsent;
            self.stable_ticks = 0;
        }
        match (seen, typed) {
            _ if self.unsent.is_some() => PaneActivity::Drafted,
            (BoxSeen::Unread, None) => PaneActivity::Boxless,
            _ => PaneActivity::Paused,
        }
    }

    /// The same while the agent works. In a shell any output looks like work, such as a clock
    /// on the screen, and that ends no wait. What does is a box that can be read again, with
    /// something else in it: the next wait is told again.
    pub fn working(&mut self, seen: BoxSeen<'_>, typed: Option<Option<u64>>) -> PaneActivity {
        match self.paused(seen, typed) {
            PaneActivity::Boxless => {}
            PaneActivity::Drafted if self.told.as_ref() == Some(&self.unsent) => {}
            _ => {
                self.boxless_ticks = 0;
                self.told = None;
            }
        }
        PaneActivity::Working
    }

    /// Whether muxel has read an input box here.
    pub fn box_read(&self) -> bool {
        self.box_read
    }

    /// `action` once it has waited long enough, and only once.
    fn tell(&mut self, waited: u32, action: AutoAction) -> AutoAction {
        if self.told.is_some() || waited < WAITING_TICKS {
            return AutoAction::None;
        }
        self.told = Some(self.unsent.clone());
        action
    }

    /// Decide what to do with the pane this tick, given what it's doing and the
    /// text on its `screen`, without what's in an input box that muxel can read: nobody
    /// has said that yet. Advances the internal state (stability, cooldown, stall).
    ///
    /// Two ideas do the work, neither leaning on a status marker being recognized:
    ///
    /// - **Is it idle?** — the whole screen must hold still for
    ///   [`STABLE_TICKS_REQUIRED`] ticks. A working agent repaints (spinner,
    ///   elapsed counter) every tick, so it never settles; this is what keeps a
    ///   nudge from landing on a busy agent even when muxel misreads its status.
    /// - **Should it nudge again?** — re-firing keys off the settled screen
    ///   *changing* since the last nudge: a responsive agent answers with something
    ///   new (progress), a dead loop repeats itself (stall). This also survives the
    ///   fast bounces (an agent that errors out and re-pauses in under a tick) that
    ///   slip through the sampling.
    pub fn step(&mut self, activity: PaneActivity, screen: &str) -> AutoAction {
        if !self.enabled {
            return AutoAction::None;
        }
        self.cooldown = self.cooldown.saturating_sub(1);
        self.keyless_ticks = 0;
        self.keyless_told = false;
        self.work_left = (activity != PaneActivity::Working).then(|| has_work(screen));

        // Track screen stillness every tick, whatever the status.
        let digest = screen_digest(screen);
        if self.last_screen == Some(digest) {
            self.stable_ticks = self.stable_ticks.saturating_add(1);
        } else {
            self.stable_ticks = 0;
            self.last_screen = Some(digest);
        }

        match activity {
            PaneActivity::Working | PaneActivity::Blocked => return AutoAction::None,
            PaneActivity::Boxless => {
                // Something else can move on the screen all the while, such as a clock.
                if has_work(screen) {
                    self.boxless_ticks = self.boxless_ticks.saturating_add(1);
                }
                return self.tell(self.boxless_ticks, AutoAction::WaitsForBox);
            }
            PaneActivity::Drafted => {
                self.boxless_ticks = 0;
                // Somebody who's still writing isn't told.
                if !has_work(screen) {
                    return AutoAction::None;
                }
                return self.tell(self.stable_ticks, AutoAction::WaitsForText);
            }
            PaneActivity::Paused => {
                self.boxless_ticks = 0;
                self.told = None;
            }
        }
        // Act only on a pane that is both reported paused (not Working, and never a
        // Blocked permission prompt) AND has stopped repainting — a working agent
        // fails the stillness test even if its status was misclassified.
        if self.stable_ticks < STABLE_TICKS_REQUIRED {
            return AutoAction::None;
        }
        // The agent explicitly says it's out of work it can do — stop, rather than
        // nudge a "there's nothing further I can do" reply into producing another,
        // reworded, forever. Only after we've actually been nudging (so enabling Auto
        // on an already-finished pane just stays quietly idle, ready if work appears).
        if looks_finished(screen) {
            if self.last_nudge_screen.is_some() {
                self.disable();
                return AutoAction::StopDone;
            }
            return AutoAction::None;
        }
        if !should_continue(screen) {
            return AutoAction::None; // the plan looks done and it isn't asking
        }

        // Progress = the settled screen differs from the one we last nudged at, i.e.
        // the agent answered with something new. A verbatim repeat is a dead loop.
        let progressed = self.last_nudge_screen != Some(digest);
        // Same screen as the last nudge, still cooling down → give the agent more
        // time to react before trying again.
        if !progressed && self.cooldown > 0 {
            return AutoAction::None;
        }
        if progressed {
            self.no_progress = 0;
        } else {
            self.no_progress += 1;
            // Nudged repeatedly and the screen never budged — it's achieving
            // nothing. Stand down and let the user look.
            if self.no_progress > MAX_NO_PROGRESS_CONTINUES {
                self.disable();
                return AutoAction::StopStalled;
            }
        }
        self.last_nudge_screen = Some(digest);
        self.cooldown = COOLDOWN_TICKS;
        AutoAction::Continue
    }
}

/// Hash the screen — for both stillness and progress — **ignoring ASCII digits**.
///
/// A paused agent's screen can still carry a live counter — an elapsed-time
/// readout, a "2 shells still running" timer — that ticks every second. Counting
/// those digits would make the screen look like it's always changing, i.e. always
/// working, so an idle agent would never be nudged (exactly the "phase completed
/// but it didn't continue" case) and no two nudges would ever compare equal.
/// Digits are the only thing dropped: letters, punctuation, and crucially a
/// rotating spinner glyph are all kept, so genuine activity still reads as
/// activity and a busy agent is still left alone.
fn screen_digest(screen: &str) -> u64 {
    let mut h = DefaultHasher::new();
    for c in screen.chars().filter(|c| !c.is_ascii_digit()) {
        c.hash(&mut h);
    }
    h.finish()
}

/// Whether the screen shows a todo list with unfinished work: an `N pending`
/// summary with N ≥ 1, or at least one empty checkbox. Deliberately narrow — a
/// bare word like "pending" in prose must not trip it, so only the numeric
/// summary and the checkbox glyphs count.
pub fn has_pending_tasks(screen: &str) -> bool {
    if count_before(screen, "pending").is_some_and(|n| n >= 1) {
        return true;
    }
    screen.chars().any(is_empty_checkbox)
}

/// Phrases an agent uses when it *voluntarily* stops mid-task to check in — a
/// "shall I keep going?" moment, or a soft "I'd hold here, but I could do X" that
/// offers more work. Seeing one is reason to nudge even with no todo list on
/// screen, since the agent has plainly parked something it could still do. Matched
/// case-insensitively. These express *willingness*, the opposite of the *inability*
/// in [`DONE_PHRASES`]; and since a finished screen is caught first (see
/// [`AutoContinue::step`]), a completion message that happens to say "hold" still
/// stops rather than being mistaken for one of these offers.
const CHECKPOINT_PHRASES: &[&str] = &[
    "pause here",
    "hold here",
    "shall i continue",
    "should i continue",
    "shall i proceed",
    "should i proceed",
    "want me to continue",
    "want me to proceed",
    "unless you want",
    "unless you'd like",
    "if you want me to",
    "if you'd like me to",
];

/// Whether the agent has stopped to ask (or recommend) whether to keep going —
/// e.g. "My recommendation is to pause here." or "Shall I continue?".
pub fn is_checkpoint_pause(screen: &str) -> bool {
    let lower = screen.to_lowercase();
    CHECKPOINT_PHRASES.iter().any(|p| lower.contains(p))
}

/// Phrases that mean the agent has run out of work it can responsibly do — it's
/// finished, or holding for the user to unblock it. These express *inability* or
/// *completion* ("nothing further I can do", "no responsible work left"), which is
/// the opposite of a check-in's *willingness* ("want me to keep going?"), so the
/// two don't overlap: a paused agent is either offering to continue or declaring
/// it's done. Matched case-insensitively.
const DONE_PHRASES: &[&str] = &[
    "no responsible work left",
    "no work left",
    "nothing left to do",
    "nothing left for me",
    "nothing more to do",
    "nothing more i can do",
    "nothing further i can",
    "nothing further to do",
    "nothing else i can do",
    "nothing i can responsibly do",
];

/// Whether the agent says it has nothing left it can do (finished, or blocked and
/// holding for the user) — the signal to stop nudging rather than loop on it.
pub fn looks_finished(screen: &str) -> bool {
    let lower = screen.to_lowercase();
    DONE_PHRASES.iter().any(|p| lower.contains(p))
}

/// Whether an idle pane's screen is one auto-continue should act on: either a
/// todo list with work left, or the agent explicitly checking in about continuing.
fn should_continue(screen: &str) -> bool {
    has_pending_tasks(screen) || is_checkpoint_pause(screen)
}

/// Whether there's something that waiting holds up.
fn has_work(screen: &str) -> bool {
    !looks_finished(screen) && should_continue(screen)
}

/// Empty (unchecked) todo-box glyphs an agent might render.
fn is_empty_checkbox(c: char) -> bool {
    matches!(c, '☐' | '⬜' | '▢' | '◻' | '◽' | '□')
}

/// Parse the number immediately before `word`, e.g. `count_before("+1 pending", "pending") == Some(1)`.
/// Skips whitespace between the number and the word; stops at the first non-digit.
fn count_before(hay: &str, word: &str) -> Option<u32> {
    let idx = hay.find(word)?;
    let digits: String = hay[..idx]
        .chars()
        .rev()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.chars().rev().collect::<String>().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{
        AUTO_CONTINUE_MESSAGE, AutoAction, AutoContinue, BoxSeen, PaneActivity,
        STABLE_TICKS_REQUIRED, WAITING_TICKS, auto_continue_message, has_own_auto_continue_message,
        has_pending_tasks, is_checkpoint_pause, looks_finished, pane_auto_continue_message,
    };

    #[test]
    fn only_a_pane_message_unlike_the_default_counts_as_its_own() {
        assert!(has_own_auto_continue_message(
            Some("finish phase 3"),
            "continue"
        ));
        // Following Settings, or saying what Settings says, is not its own.
        assert!(!has_own_auto_continue_message(None, "continue"));
        assert!(!has_own_auto_continue_message(
            Some("keep going"),
            "keep going"
        ));
        // Compared the way it is typed: line breaks and padding don't matter.
        assert!(!has_own_auto_continue_message(
            Some(" keep\n going "),
            "keep going"
        ));
    }

    #[test]
    fn a_pane_message_overrides_only_when_it_differs_from_the_default() {
        assert_eq!(
            pane_auto_continue_message("finish phase 3\nthen stop", "continue"),
            Some("finish phase 3 then stop".to_string())
        );
        // Saving the pre-filled default, or clearing the field, follows Settings.
        assert_eq!(pane_auto_continue_message("  continue ", "continue"), None);
        assert_eq!(pane_auto_continue_message("", "keep going"), None);
        assert_eq!(pane_auto_continue_message(" \n ", "keep going"), None);
        // "continue" is an override once the default says something else.
        assert_eq!(
            pane_auto_continue_message("continue", "keep going"),
            Some("continue".to_string())
        );
    }

    #[test]
    fn auto_continue_message_is_one_line_and_never_blank() {
        assert_eq!(
            auto_continue_message("  keep going, next phase  "),
            "keep going, next phase"
        );
        // A line break would press Enter mid-message.
        assert_eq!(
            auto_continue_message("continue\n  with phase 2\r\n"),
            "continue with phase 2"
        );
        // So would a lone return, and Escape is a key of its own.
        assert_eq!(
            auto_continue_message("continue\rwith\tphase 2\u{1b}"),
            "continue with phase 2"
        );
        for blank in ["", "   ", "\n\n"] {
            assert_eq!(auto_continue_message(blank), AUTO_CONTINUE_MESSAGE);
        }
    }

    // A todo panel like the one Claude renders, mid-plan.
    const MID_PLAN: &str = "\
Boogieing…
  ☐ Phase 2: Items, NPC services, alchemy
  ☐ Phase 3: Player economy (trade/stalls)
  … +1 pending, 5 completed
";
    // The same plan, one phase further along.
    const PROGRESSED: &str = "\
Boogieing…
  ☐ Phase 3: Player economy (trade/stalls)
  … +0 pending, 6 completed
";
    const ALL_DONE: &str = "\
Wrapped up.
  ☑ Phase 6: Social extras
  0 pending, 6 completed
";

    #[test]
    fn pending_is_detected_from_count_or_checkbox() {
        assert!(has_pending_tasks(MID_PLAN));
        // Checkbox alone, no summary.
        assert!(has_pending_tasks("  ☐ do the thing"));
        // Numeric summary alone, no glyph.
        assert!(has_pending_tasks("3 pending, 1 completed"));
    }

    #[test]
    fn a_finished_plan_and_bare_prose_do_not_count() {
        assert!(!has_pending_tasks(ALL_DONE));
        assert!(!has_pending_tasks("0 pending, 6 completed"));
        // The word in prose, with no number and no checkbox, must not trip it.
        assert!(!has_pending_tasks("the payment is pending confirmation"));
        assert!(!has_pending_tasks(""));
    }

    /// Hold the pane paused on one unchanging screen until it acts (clearing the
    /// stillness gate), or `None` if it never does within a generous window.
    fn nudge_after_settling(a: &mut AutoContinue, screen: &str) -> AutoAction {
        for _ in 0..super::STABLE_TICKS_REQUIRED + 1 {
            match a.step(PaneActivity::Paused, screen) {
                AutoAction::None => {}
                act => return act,
            }
        }
        AutoAction::None
    }

    #[test]
    fn disabled_does_nothing() {
        let mut a = AutoContinue::default();
        for _ in 0..10 {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
    }

    #[test]
    fn settles_before_the_first_nudge() {
        let mut a = AutoContinue::default();
        a.enable();
        // The screen must hold still first; only then does it fire.
        for _ in 0..super::STABLE_TICKS_REQUIRED {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::Continue);
        // Same still screen, now cooling down → no repeat.
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
    }

    #[test]
    fn a_working_agent_is_never_nudged() {
        // The over-fire bug: the agent is plainly busy — its spinner glyph rotates
        // every tick — but muxel misread the status as Paused and the todo list has
        // pending work. It must NOT nudge, because the screen never holds still.
        // (The rotating glyph is a non-digit change, so it survives the digit-blind
        // stillness test that ignores the elapsed-seconds counter beside it.)
        let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let mut a = AutoContinue::default();
        a.enable();
        for t in 0..30 {
            let g = spinner[t % spinner.len()];
            let screen = format!("{MID_PLAN}\n✳ Implementing… ({t}s) {g}");
            assert_eq!(a.step(PaneActivity::Paused, &screen), AutoAction::None);
        }
        assert!(a.enabled);
    }

    #[test]
    fn an_idle_agent_with_a_ticking_background_timer_is_still_nudged() {
        // The "phase completed but it didn't continue" case: the turn has ended
        // (status Done) with pending tasks, but a background "N shells still running"
        // elapsed counter ticks every second. Only digits change, so the pane counts
        // as still and gets nudged — a live timer must not read as the agent working.
        let mut a = AutoContinue::default();
        a.enable();
        let mut fired = false;
        for t in 10..40 {
            let screen = format!("{MID_PLAN}\nSautéed for 11m {t}s · 2 shells still running");
            if a.step(PaneActivity::Paused, &screen) == AutoAction::Continue {
                fired = true;
                break;
            }
        }
        assert!(
            fired,
            "an idle agent behind a ticking timer should still be nudged"
        );
    }

    #[test]
    fn a_permission_prompt_is_never_answered() {
        // A Blocked prompt sits perfectly still, so it clears the stillness gate —
        // but `continue` is not a yes/no, so it must never be typed at one.
        let mut a = AutoContinue::default();
        a.enable();
        for _ in 0..super::STABLE_TICKS_REQUIRED + 5 {
            assert_eq!(a.step(PaneActivity::Blocked, MID_PLAN), AutoAction::None);
        }
    }

    /// What Auto does in five times the ticks that it waits for the keyboard.
    fn told_without_keyboard(a: &mut AutoContinue, screen: Option<&str>) -> Vec<AutoAction> {
        (0..5 * WAITING_TICKS)
            .map(|_| a.without_keyboard(true, screen))
            .filter(|action| *action != AutoAction::None)
            .collect()
    }

    #[test]
    fn a_wait_for_the_keyboard_is_told_once_until_the_agent_has_it_back() {
        // In sight beside a split, and covered: by copy mode, a window or a zoomed split.
        for screen in [Some(MID_PLAN), None] {
            let mut a = AutoContinue::default();
            a.enable();
            for _ in 0..2 {
                assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
                for _ in 1..WAITING_TICKS {
                    assert_eq!(a.without_keyboard(true, screen), AutoAction::None);
                }
                assert_eq!(
                    told_without_keyboard(&mut a, screen),
                    [AutoAction::WaitsForKeyboard]
                );
                assert!(a.enabled);
                a.step(PaneActivity::Working, PROGRESSED);
            }
        }
    }

    #[test]
    fn a_wait_for_the_keyboard_that_holds_nothing_up_is_not_told() {
        let mut a = AutoContinue::default();
        assert_eq!(told_without_keyboard(&mut a, Some(MID_PLAN)), []);
        a.enable();
        a.step(PaneActivity::Paused, ALL_DONE);
        assert_eq!(told_without_keyboard(&mut a, Some(ALL_DONE)), []);
        assert_eq!(told_without_keyboard(&mut a, None), []);
        // While it works or asks, the pane says so itself.
        for _ in 0..5 * WAITING_TICKS {
            assert_eq!(a.without_keyboard(false, Some(MID_PLAN)), AutoAction::None);
        }
        // What it did there, nobody has seen.
        assert_eq!(
            told_without_keyboard(&mut a, None),
            [AutoAction::WaitsForKeyboard]
        );
    }

    #[test]
    fn a_finished_agent_stops_the_loop_even_while_rewording() {
        // Screenshot: the agent has run out of work it can do and keeps rewording
        // "there's nothing further I can do" every time it's nudged. The screen
        // changes each turn, so screen-change progress alone would loop forever —
        // the completion language is what stops it.
        assert!(looks_finished(
            "Holding — nothing has changed. Without one of those there's no responsible work left for me to do."
        ));
        assert!(looks_finished(
            "Still holding; otherwise there's nothing further I can responsibly do here."
        ));
        // A "want me to keep going?" check-in is willingness, not completion.
        assert!(!looks_finished("Want me to take on the mount visual next?"));

        let mut a = AutoContinue::default();
        a.enable();
        // First nudge on a normal pending screen.
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        // The agent replies that it's done — auto stops rather than nudging the
        // reworded "nothing further" replies forever.
        let done = "There's no responsible work left for me to do.";
        assert_eq!(nudge_after_settling(&mut a, done), AutoAction::StopDone);
        assert!(
            !a.enabled,
            "it should turn itself off when the agent is done"
        );
    }

    #[test]
    fn responsive_check_ins_keep_going_when_the_todo_counts_hold() {
        // The screenshot case: every remaining task is blocked on the user, so the
        // agent keeps answering with fresh analysis and a "want me to take on X?"
        // without any checkbox moving. Different screen each time = real responses,
        // so it must keep nudging rather than give up as an old todo-count guard did.
        let topics = [
            "storage", "alchemy", "trade", "pets", "pvp", "guilds", "cash",
        ];
        let mut a = AutoContinue::default();
        a.enable();
        for topic in topics.iter().cycle().take(20) {
            // Same pending todos (MID_PLAN), different message body each round.
            let screen = format!("{MID_PLAN}\nRoadmap: want me to take on {topic} next?");
            assert_eq!(nudge_after_settling(&mut a, &screen), AutoAction::Continue);
        }
        assert!(a.enabled, "a responsive agent must not be given up on");
    }

    #[test]
    fn refires_after_progress_but_only_once_the_new_state_settles() {
        // Fixes "it only typed continue once": after a nudge the agent produces a
        // new screen and re-pauses, without muxel ever catching a Working sample.
        // The changed screen earns another nudge — once it has settled.
        let mut a = AutoContinue::default();
        a.enable();
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        assert_eq!(
            nudge_after_settling(&mut a, PROGRESSED),
            AutoAction::Continue
        );
    }

    #[test]
    fn a_checkpoint_pause_is_continued_even_without_a_todo_list() {
        // The agent voluntarily stopped to check in.
        assert!(is_checkpoint_pause(
            "My recommendation is to pause here.\nfollow-up ideas to consider…"
        ));
        assert!(is_checkpoint_pause("Done with that. Shall I continue?"));
        assert!(is_checkpoint_pause("WANT ME TO PROCEED with the refactor?"));
        // A soft hold that still offers more work is a check-in, not a stop — and it
        // must NOT read as finished, since it isn't declaring inability.
        let soft_hold = "I'd hold here unless you want that scaled run.";
        assert!(is_checkpoint_pause(soft_hold));
        assert!(!looks_finished(soft_hold));
        // Ordinary prose (and a completion sign-off) must not trip it.
        assert!(!is_checkpoint_pause(
            "This section is about something else."
        ));
        assert!(!is_checkpoint_pause(
            "All phases complete. Let me know if you need anything."
        ));

        let mut a = AutoContinue::default();
        a.enable();
        let screen = "My recommendation is to pause here.\nfollow-up ideas…";
        assert_eq!(nudge_after_settling(&mut a, screen), AutoAction::Continue);
    }

    #[test]
    fn rebaseline_re_arms_a_replaced_terminal_without_flipping_the_toggle() {
        let mut a = AutoContinue::default();
        a.enable();
        // Settle and fire once, leaving it mid-cooldown with a remembered fingerprint.
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);

        // The terminal is replaced (a remote reattach). Re-baseline: it must forget
        // the old screen and start settling the new one from scratch — so the first
        // few ticks on the replayed scrollback do NOT immediately re-fire.
        a.rebaseline();
        assert!(a.enabled, "the Auto toggle must stay on across a reattach");
        for _ in 0..super::STABLE_TICKS_REQUIRED {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        // Then exactly one nudge for the reattached state.
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::Continue);

        // On a pane where Auto is off, re-baselining leaves it off.
        let mut off = AutoContinue::default();
        off.rebaseline();
        assert!(!off.enabled);
    }

    #[test]
    fn a_finished_plan_is_left_alone() {
        let mut a = AutoContinue::default();
        a.enable();
        // Settles, but there's nothing pending → never nudged.
        for _ in 0..super::STABLE_TICKS_REQUIRED + 5 {
            assert_eq!(a.step(PaneActivity::Paused, ALL_DONE), AutoAction::None);
        }
    }

    #[test]
    fn a_frozen_list_disarms_after_the_stall_limit() {
        let mut a = AutoContinue::default();
        a.enable();
        // A hung agent: the same unfinished screen, unchanging, forever. It settles,
        // nudges a bounded number of times (paced by the cooldown), then gives up.
        let mut continues = 0;
        let mut stopped = false;
        for _ in 0..1000 {
            match a.step(PaneActivity::Paused, MID_PLAN) {
                AutoAction::Continue => continues += 1,
                AutoAction::StopStalled => {
                    stopped = true;
                    break;
                }
                AutoAction::None => {} // settling or cooling down
                other => panic!("{other:?} at an empty box and an unfinished plan"),
            }
        }
        assert!(stopped, "auto-continue never gave up on a frozen list");
        // One initial nudge (progress unknown) + MAX_NO_PROGRESS_CONTINUES that saw
        // no movement, then it stops.
        assert_eq!(continues, 1 + super::MAX_NO_PROGRESS_CONTINUES);
        assert!(!a.enabled, "it should turn itself off when it gives up");
    }

    #[test]
    fn steady_progress_never_stalls() {
        let mut a = AutoContinue::default();
        a.enable();
        // A different list each pause: keeps nudging, never trips the stall guard.
        for i in 0..12 {
            let screen = if i % 2 == 0 { MID_PLAN } else { PROGRESSED };
            assert_eq!(nudge_after_settling(&mut a, screen), AutoAction::Continue);
        }
        assert!(a.enabled);
    }

    #[test]
    fn only_an_empty_box_takes_the_message() {
        use PaneActivity::{Boxless, Drafted, Paused};
        // The box, what was typed since Enter for an agent without one, and what that makes.
        let cases = [
            (BoxSeen::Empty, None, Paused),
            (BoxSeen::Settling, None, Drafted),
            (BoxSeen::Text("half a prompt"), None, Drafted),
            (BoxSeen::Unread, None, Boxless),
            (BoxSeen::Unread, Some(None), Paused),
            (BoxSeen::Unread, Some(Some(7)), Drafted),
        ];
        for (seen, typed, activity) in cases {
            let mut a = AutoContinue::default();
            assert_eq!(a.paused(seen, typed), activity, "{seen:?} {typed:?}");
        }
        // Claude in a program of the user's own. A question takes the place of its box.
        let mut a = AutoContinue::default();
        assert_eq!(a.paused(BoxSeen::Empty, Some(None)), Paused);
        assert_eq!(a.paused(BoxSeen::Unread, Some(None)), Boxless);
    }

    #[test]
    fn a_wait_is_told_once_and_ends_by_itself() {
        let waits = [
            (PaneActivity::Drafted, AutoAction::WaitsForText),
            (PaneActivity::Boxless, AutoAction::WaitsForBox),
        ];
        for (activity, told) in waits {
            let mut a = AutoContinue::default();
            a.enable();
            for _ in 0..2 {
                let did: Vec<_> = (0..5 * WAITING_TICKS)
                    .map(|_| a.step(activity, MID_PLAN))
                    .filter(|action| *action != AutoAction::None)
                    .collect();
                assert_eq!(did, [told]);
                assert!(a.enabled);
                assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
            }
            // Nobody needs to know while there's nothing left to do.
            let mut a = AutoContinue::default();
            a.enable();
            for _ in 0..5 * WAITING_TICKS {
                assert_eq!(a.step(activity, ALL_DONE), AutoAction::None);
            }
        }
    }

    #[test]
    fn a_wait_is_told_once_a_turn_whatever_moves_on_the_screen() {
        const UNREAD: BoxSeen = BoxSeen::Unread;
        const DRAFT: BoxSeen = BoxSeen::Text("half a prompt");
        const NEXT: BoxSeen = BoxSeen::Text("and then");
        // A clock on the screen looks like work for 2 of 15 seconds, as in a shell.
        let told = |a: &mut AutoContinue, (seen, typed)| {
            (0..5 * WAITING_TICKS)
                .filter(|tick| {
                    let activity = match tick % 15 {
                        0 | 1 => a.working(seen, typed),
                        _ => a.paused(seen, typed),
                    };
                    a.step(activity, MID_PLAN) != AutoAction::None
                })
                .count()
        };
        // What it waits for, what's there while the agent works, and what it waits for then.
        // The next text can be there before Auto has seen an empty box.
        for (first, works, then) in [
            ((DRAFT, None), (BoxSeen::Empty, None), (DRAFT, None)),
            ((DRAFT, None), (NEXT, None), (NEXT, None)),
            ((UNREAD, None), (BoxSeen::Empty, None), (UNREAD, None)),
            ((UNREAD, None), (DRAFT, None), (DRAFT, None)),
            (
                (UNREAD, Some(Some(7))),
                (UNREAD, Some(None)),
                (UNREAD, Some(Some(9))),
            ),
            (
                (UNREAD, Some(Some(7))),
                (UNREAD, Some(Some(9))),
                (UNREAD, Some(Some(9))),
            ),
        ] {
            let mut a = AutoContinue::default();
            a.enable();
            assert_eq!(told(&mut a, first), 1, "{first:?}");
            let activity = a.working(works.0, works.1);
            a.step(activity, MID_PLAN);
            assert_eq!(told(&mut a, then), 1, "{then:?} after {first:?}");
        }
    }

    #[test]
    fn a_key_after_a_long_rest_is_not_told_at_once() {
        for unsent in ["", "half a prompt"] {
            let mut a = AutoContinue::default();
            a.enable();
            a.paused(BoxSeen::Empty, None);
            for _ in 0..2 * WAITING_TICKS {
                a.step(PaneActivity::Blocked, MID_PLAN);
            }
            let seen = match unsent {
                "" => BoxSeen::Settling,
                text => BoxSeen::Text(text),
            };
            for _ in 0..WAITING_TICKS / 2 {
                let activity = a.paused(seen, None);
                assert_eq!(a.step(activity, MID_PLAN), AutoAction::None, "{seen:?}");
            }
        }
    }

    #[test]
    fn a_wait_is_no_progress() {
        let mut a = AutoContinue::default();
        a.enable();
        let mut continues = 0;
        while a.enabled {
            assert!(continues < 10, "it goes on forever");
            for _ in 0..super::COOLDOWN_TICKS + STABLE_TICKS_REQUIRED + 1 {
                match a.step(PaneActivity::Paused, MID_PLAN) {
                    AutoAction::Continue => {
                        continues += 1;
                        break;
                    }
                    AutoAction::StopStalled => break,
                    other => assert_eq!(other, AutoAction::None),
                }
            }
            for activity in [PaneActivity::Drafted, PaneActivity::Boxless] {
                for _ in 0..2 * STABLE_TICKS_REQUIRED {
                    a.step(activity, MID_PLAN);
                }
            }
        }
        assert_eq!(continues, 1 + super::MAX_NO_PROGRESS_CONTINUES);
    }

    #[test]
    fn waiting_for_agent_resets_stillness_without_disarming() {
        let mut a = AutoContinue::default();
        a.enable();
        for _ in 0..STABLE_TICKS_REQUIRED {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        a.waiting_for_agent();
        assert!(a.enabled);
        // After the agent's own wait ends, Auto must wait for a settled screen again.
        for _ in 0..STABLE_TICKS_REQUIRED {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::Continue);
    }
}
