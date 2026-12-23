//! Runtime ownership of the first task supplied by outside pane creation.
//!
//! Creation precedes PTY admission. Keep that interval distinct from the reply
//! grace period. Enter admission is not provider acceptance.

use super::{
    ANSWER_GRACE_MS, AgentState, PromptDelivery, PromptOutcome, REPLY_GRACE_MS, StartupBlocker,
    awaiting_reply,
};
use crate::AgentActivity;
use std::sync::{Arc, Mutex, MutexGuard};

static ARGUMENT_DISPATCH: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupTurnState {
    Pending,
    AwaitingAcceptance(i64),
    Submitted(i64),
    Failed(StartupFailure),
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupFailure {
    NotReady,
    NotAccepted,
    ArgumentUnconfirmed,
    WriteFailed,
    UnsupportedProvider,
}

impl StartupFailure {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotReady => {
                "Startup task was not sent: the provider's editable composer did not become ready."
            }
            Self::NotAccepted => {
                "Startup task submission was not confirmed by the provider after at most one Enter retry. Inspect the pane before sending another task."
            }
            Self::ArgumentUnconfirmed => {
                "The agent was launched with the startup task, but muxel couldn't confirm that it began. It may be working on the task already. Look at the pane before sending it again."
            }
            Self::WriteFailed => "Startup task could not be written to its terminal.",
            Self::UnsupportedProvider => {
                "Startup task was not sent: this provider has no verified input and acceptance protocol. Open the pane and submit the task directly."
            }
        }
    }
}

impl StartupTurnState {
    fn is_pending(self) -> bool {
        matches!(self, Self::Pending | Self::AwaitingAcceptance(_))
    }
}

#[derive(Debug)]
struct Tracked {
    state: StartupTurnState,
    claimed: bool,
    may_have_pasted: bool,
    argument_dispatching: bool,
    argument_dispatched: bool,
    /// The writer admitted the task's Enter. Kept when the task fails, which
    /// `state` alone forgets.
    entered: bool,
    /// Codex gets the task typed, even where it could be launched with it.
    typed_into_codex: bool,
    /// The task opens with a command for Codex, so it is typed where any other
    /// task would be a launch argument.
    codex_command: bool,
    guard: Option<(uuid::Uuid, u64)>,
    blocker: Option<StartupBlocker>,
    /// When `ctl` answered the card in `blocker`, which can stay on the screen
    /// for a moment after that.
    answered: Option<i64>,
    write_error: Option<String>,
    /// No turn in the pane from now on can be this task.
    retired: bool,
    /// The launch whose agent began the task.
    taken_by: Option<uuid::Uuid>,
}

impl Tracked {
    /// Whether an agent that is gone had the task and was never seen to begin it.
    fn lost(&self) -> bool {
        match self.state {
            StartupTurnState::Cancelled => {
                self.argument_dispatched || (self.entered && self.retired)
            }
            StartupTurnState::Failed(_) => {
                self.retired && (self.argument_dispatched || self.entered)
            }
            _ => false,
        }
    }
}

/// The controller's observation of a single startup task. Never persisted or
/// reused for a later task, even when the pane retains the same UUID.
#[derive(Clone, Debug)]
pub struct StartupTurn(Arc<Mutex<Tracked>>);

impl Default for StartupTurn {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Tracked {
            state: StartupTurnState::Pending,
            claimed: false,
            may_have_pasted: false,
            argument_dispatching: false,
            argument_dispatched: false,
            entered: false,
            typed_into_codex: false,
            codex_command: false,
            guard: None,
            blocker: None,
            answered: None,
            write_error: None,
            retired: false,
            taken_by: None,
        })))
    }
}

impl StartupTurn {
    fn lock(&self) -> MutexGuard<'_, Tracked> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// A task Codex gets typed, never as its launch argument.
    pub fn typed_into_codex() -> Self {
        let turn = Self::default();
        turn.lock().typed_into_codex = true;
        turn
    }

    pub fn state(&self) -> StartupTurnState {
        self.lock().state
    }

    /// The launch whose agent took the task, once it was seen to.
    pub fn taken_by(&self) -> Option<uuid::Uuid> {
        self.lock().taken_by
    }

    pub fn cancel(&self) {
        let mut tracked = self.lock();
        if tracked.state.is_pending() {
            tracked.state = StartupTurnState::Cancelled;
            tracked.blocker = None;
        }
    }

    /// Whether the task's Enter went in and no turn has been seen for it. An
    /// agent that lives on without its pane can still begin it.
    pub fn may_still_begin(&self) -> bool {
        let tracked = self.lock();
        tracked.entered
            && !tracked.retired
            && !matches!(tracked.state, StartupTurnState::Submitted(_))
    }

    /// Nothing the pane does from now on can be this task. What became of it
    /// stays on record.
    pub fn retire(&self) {
        self.cancel();
        let mut tracked = self.lock();
        tracked.retired = true;
        tracked.blocker = None;
    }

    /// Whether an agent was launched with the task and hasn't been seen to
    /// take it. It can still run it, so muxel can't take it back.
    pub fn with_the_agent(&self) -> bool {
        let tracked = self.lock();
        tracked.argument_dispatched && tracked.state.is_pending()
    }

    /// `ctl` has pressed keys that answer the card on the screen, if any.
    pub fn card_answered(&self, at: i64) {
        let mut tracked = self.lock();
        tracked.answered = tracked.blocker.is_some().then_some(at);
    }

    /// Whether the card on the screen is one `ctl` has only just answered.
    pub fn card_just_answered(&self, now: i64) -> bool {
        self.lock()
            .answered
            .is_some_and(|at| now < at.saturating_add(ANSWER_GRACE_MS))
    }

    /// One launch generation may own this task. Its reservation, command and
    /// automation can clone the lease; losing all owners cancels pending work.
    /// A second claim supersedes the old task rather than replaying its input.
    pub fn claim(&self) -> Option<StartupTurnOwner> {
        let mut tracked = self.lock();
        if tracked.claimed || tracked.state != StartupTurnState::Pending {
            if tracked.state.is_pending() {
                tracked.state = StartupTurnState::Cancelled;
            }
            return None;
        }
        tracked.claimed = true;
        Some(StartupTurnOwner(Arc::new(Lease(self.clone()))))
    }

    /// Whether [`Self::claim`] would hand out a lease now, asked without
    /// claiming or cancelling: a launch decides from it, before its command is
    /// built, whether the task it carries will be typed.
    pub fn claimable(&self) -> bool {
        let tracked = self.lock();
        !tracked.claimed && tracked.state == StartupTurnState::Pending
    }

    pub fn awaiting_reply(
        &self,
        state: Option<AgentState>,
        activity: &AgentActivity,
        now: i64,
    ) -> bool {
        match self.state() {
            StartupTurnState::Pending | StartupTurnState::AwaitingAcceptance(_) => matches!(
                state,
                Some(
                    AgentState::Starting
                        | AgentState::Working
                        | AgentState::Idle
                        | AgentState::Done
                        | AgentState::Blocked
                )
            ),
            StartupTurnState::Submitted(at) => {
                awaiting_reply(Some(at), REPLY_GRACE_MS, state, activity, now)
            }
            StartupTurnState::Cancelled | StartupTurnState::Failed(_) => false,
        }
    }

    pub fn failure(&self) -> Option<StartupFailure> {
        match self.state() {
            StartupTurnState::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn startup_error(&self) -> Option<String> {
        let tracked = self.lock();
        if tracked.lost() {
            return Some("The startup task went to the agent, but the agent ended or its pane was restarted before muxel could confirm that it began the task. Look at the pane before sending the task again.".into());
        }
        match (tracked.state, tracked.write_error.as_deref()) {
            (StartupTurnState::Failed(StartupFailure::WriteFailed), Some(error)) => Some(format!("Startup task input was refused or could not be confirmed: {error}")),
            (StartupTurnState::Failed(StartupFailure::NotReady), _) if tracked.may_have_pasted => Some(
                "Startup task input may be in the composer, but submission was not confirmed. Inspect the pane before any more input.".into()
            ),
            (StartupTurnState::Failed(reason @ StartupFailure::NotReady), _)
                if tracked.codex_command && tracked.blocker.is_none() =>
            {
                Some(format!(
                    "{} It opens with a command for Codex, which has to be typed. To send it as an ordinary task, put a word before the command.",
                    reason.message()
                ))
            }
            (StartupTurnState::Failed(reason), _) => Some(reason.message().to_owned()),
            (StartupTurnState::Cancelled, _) if tracked.retired => Some(
                "The pane was restarted or reconnected before muxel submitted the startup task. Look at the pane before sending the task again.".into()
            ),
            _ => None,
        }
    }

    pub fn can_inspect_draft(&self, launch: uuid::Uuid, input_revision: u64) -> bool {
        let tracked = self.lock();
        matches!(
            tracked.state,
            StartupTurnState::Failed(StartupFailure::NotReady)
        ) && tracked.may_have_pasted
            && tracked.blocker.is_none()
            && tracked.guard == Some((launch, input_revision))
    }

    pub fn delivery(&self, agent: &str, exact_draft: bool) -> PromptDelivery {
        let tracked = self.lock();
        let blocked_by = tracked.blocker.as_ref().map(|blocker| blocker.kind);
        let screen_excerpt = tracked
            .blocker
            .as_ref()
            .map(|blocker| blocker.excerpt.clone());
        let outcome = match tracked.state {
            StartupTurnState::Pending | StartupTurnState::AwaitingAcceptance(_) => {
                return PromptDelivery {
                    enter_admitted: tracked.entered,
                    launched_with_task: tracked.argument_dispatched,
                    blocked_by,
                    screen_excerpt,
                    ..PromptDelivery::pending(agent)
                };
            }
            StartupTurnState::Submitted(_) => PromptOutcome::Submitted,
            StartupTurnState::Failed(StartupFailure::NotReady)
                if exact_draft
                    && tracked.may_have_pasted
                    && tracked.guard.is_some()
                    && tracked.blocker.is_none() =>
            {
                PromptOutcome::PendingInComposer
            }
            StartupTurnState::Failed(_) | StartupTurnState::Cancelled
                if tracked.may_have_pasted || tracked.argument_dispatched =>
            {
                PromptOutcome::Unconfirmed
            }
            StartupTurnState::Failed(_) | StartupTurnState::Cancelled => {
                PromptOutcome::NotDelivered
            }
        };
        PromptDelivery {
            // No turn in the pane from now on can be a lost task.
            enter_admitted: tracked.entered && !tracked.lost(),
            launched_with_task: tracked.argument_dispatched && !tracked.lost(),
            blocked_by,
            screen_excerpt,
            ..PromptDelivery::new(agent, outcome)
        }
    }
}

#[derive(Debug)]
struct Lease(StartupTurn);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Owning launch/automation lease. The signal does not keep this lease alive.
#[derive(Clone, Debug)]
pub struct StartupTurnOwner(Arc<Lease>);

impl StartupTurnOwner {
    /// Keep new native spawn calls from claiming tasks while the app checks
    /// and confirms departure. Native spawn never holds this lock.
    pub fn hold_argument_dispatch() -> MutexGuard<'static, ()> {
        ARGUMENT_DISPATCH
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn record_guard(&self, launch: uuid::Uuid, input_revision: u64) {
        self.0.0.lock().guard = Some((launch, input_revision));
    }

    pub fn record_paste(&self, may_have_pasted: bool) {
        self.0.0.lock().may_have_pasted = may_have_pasted;
    }

    pub fn write_error(&self, error: String) {
        self.0.0.lock().write_error = Some(error);
    }

    /// A card the agent asks before it takes the task. One that differs from the
    /// card already there is a new question, which nobody has answered.
    pub fn blocked(&self, blocker: StartupBlocker) {
        let mut tracked = self.0.0.lock();
        if tracked.blocker.as_ref().map(|card| card.kind) != Some(blocker.kind) {
            tracked.answered = None;
        }
        tracked.blocker = Some(blocker);
    }

    /// The card an agent was holding its launch argument behind has gone.
    pub fn unblocked(&self) {
        let mut tracked = self.0.0.lock();
        tracked.blocker = None;
        tracked.answered = None;
    }

    pub fn typed_into_codex(&self) -> bool {
        self.0.0.lock().typed_into_codex
    }

    pub fn opens_with_codex_command(&self) {
        self.0.0.lock().codex_command = true;
    }

    pub fn signal(&self) -> StartupTurn {
        self.0.0.clone()
    }

    pub fn is_pending(&self) -> bool {
        self.0.0.state().is_pending()
    }

    pub fn cancel(&self) {
        self.0.0.cancel();
    }

    pub fn argument_dispatched(&self) -> bool {
        self.0.0.lock().argument_dispatched
    }

    pub fn argument_dispatching(&self) -> bool {
        self.0.0.lock().argument_dispatching
    }

    /// Cancel input that can still be withheld. Once the worker commits to
    /// native spawn, the argument belongs to the child and has no later write.
    pub fn cancel_for_departure(&self) -> bool {
        let mut tracked = self.0.0.lock();
        if tracked.argument_dispatching
            || tracked.argument_dispatched
            || !tracked.state.is_pending()
        {
            return false;
        }
        tracked.state = StartupTurnState::Cancelled;
        true
    }

    /// A successful writer admission only starts the bounded acceptance check.
    pub fn enter_admitted(&self, at: i64) {
        let mut tracked = self.0.0.lock();
        tracked.entered = true;
        if tracked.state == StartupTurnState::Pending {
            tracked.state = StartupTurnState::AwaitingAcceptance(at);
        }
    }

    /// Claim the argument once, immediately before the native process launch.
    /// It may run later, but it has neither received an Enter nor confirmed a turn.
    pub fn argument_admitted(&self) -> bool {
        let _dispatch = Self::hold_argument_dispatch();
        let mut tracked = self.0.0.lock();
        if tracked.state != StartupTurnState::Pending || tracked.argument_dispatching {
            return false;
        }
        tracked.argument_dispatching = true;
        true
    }

    pub fn argument_finished(&self, spawned_at: Option<i64>) {
        let mut tracked = self.0.0.lock();
        tracked.argument_dispatching = false;
        if let Some(at) = spawned_at {
            tracked.argument_dispatched = true;
            if tracked.state == StartupTurnState::Pending {
                tracked.state = StartupTurnState::AwaitingAcceptance(at);
            }
        } else if tracked.state == StartupTurnState::Pending {
            // The launch error reports why it failed. No child received the task.
            tracked.state = StartupTurnState::Cancelled;
        }
    }

    /// Fresh provider-owned turn evidence, observed by this launch's automation.
    /// Keep the first Enter timestamp so a fast reply predating this observation
    /// still belongs to the submitted task.
    pub fn submitted(&self, at: i64, launch: uuid::Uuid) {
        let mut tracked = self.0.0.lock();
        if tracked.state.is_pending() {
            let entered = match tracked.state {
                StartupTurnState::AwaitingAcceptance(entered) => entered,
                _ => at,
            };
            tracked.state = StartupTurnState::Submitted(entered);
            tracked.taken_by = Some(launch);
        }
    }

    /// [`Self::submitted`] for a task the agent can hold behind a card for as
    /// long as nobody answers it. The turn dates from its own evidence at
    /// `at`, not from the launch, so the reply grace has not already run out.
    pub fn argument_accepted(&self, at: i64, launch: uuid::Uuid) {
        let mut tracked = self.0.0.lock();
        if tracked.state.is_pending() {
            tracked.state = StartupTurnState::Submitted(at);
            tracked.taken_by = Some(launch);
        }
    }

    pub fn fail(&self, reason: StartupFailure) {
        let mut tracked = self.0.0.lock();
        if tracked.state.is_pending() {
            tracked.state = StartupTurnState::Failed(reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{StartupFailure, StartupTurn, StartupTurnState};
    use crate::AgentActivity;
    use crate::control::{AgentState, WaitOutcome, wait_outcome};
    use uuid::Uuid;

    #[test]
    fn antigravity_startup_argument_waits_for_acceptance() {
        use crate::control::PromptOutcome;
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        assert!(owner.argument_admitted());
        assert!(!owner.argument_admitted());
        assert!(owner.argument_dispatching());
        assert!(!owner.argument_dispatched());
        assert!(!owner.cancel_for_departure());
        owner.argument_finished(Some(10));
        assert!(!owner.argument_dispatching());
        assert!(owner.argument_dispatched());
        assert_eq!(turn.state(), StartupTurnState::AwaitingAcceptance(10));
        let pending = turn.delivery("pane", false);
        assert!(pending.prompt_pending && !pending.enter_admitted);
        owner.submitted(12, Uuid::nil());
        assert_eq!(turn.state(), StartupTurnState::Submitted(10));
        assert_eq!(
            turn.delivery("pane", false).outcome,
            Some(PromptOutcome::Submitted)
        );

        let unconfirmed = StartupTurn::default();
        let owner = unconfirmed.claim().unwrap();
        assert!(owner.argument_admitted());
        owner.argument_finished(Some(13));
        owner.fail(StartupFailure::ArgumentUnconfirmed);
        assert_eq!(
            unconfirmed.delivery("pane", false).outcome,
            Some(PromptOutcome::Unconfirmed)
        );
    }

    /// A card can stay up far longer than the reply grace. The turn it leads to
    /// must still get that grace, or a `wait` in its first moment reads the
    /// idle pane as a finished reply.
    #[test]
    fn a_task_held_behind_a_card_is_pending_and_its_turn_dates_from_its_start() {
        use crate::control::{StartupBlocker, StartupBlockerKind};
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        assert!(owner.argument_admitted());
        owner.argument_finished(Some(10));
        owner.blocked(StartupBlocker {
            kind: StartupBlockerKind::FolderTrust,
            excerpt: "Trust this folder?".into(),
        });
        let held = turn.delivery("pane", false);
        assert!(held.prompt_pending);
        assert_eq!(held.outcome, None);
        assert_eq!(held.blocked_by, Some(StartupBlockerKind::FolderTrust));
        assert_eq!(held.screen_excerpt.as_deref(), Some("Trust this folder?"));

        owner.unblocked();
        assert_eq!(turn.delivery("pane", false).blocked_by, None);
        owner.argument_accepted(600_000, Uuid::nil());
        let awaiting =
            |now| turn.awaiting_reply(Some(AgentState::Idle), &AgentActivity::default(), now);
        assert!(awaiting(600_001));
    }

    /// Without the error, a wait on the restarted pane reads its empty prompt
    /// as the task's finished reply.
    #[test]
    fn a_task_dropped_with_the_agent_that_had_it_is_an_error() {
        use crate::control::PromptOutcome;
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        assert!(owner.argument_admitted());
        owner.argument_finished(Some(10));
        owner.blocked(crate::control::StartupBlocker {
            kind: crate::control::StartupBlockerKind::FolderTrust,
            excerpt: "Trust this folder?".into(),
        });
        turn.cancel();
        assert!(turn.startup_error().is_some());
        let dropped = turn.delivery("pane", false);
        assert!(!dropped.launched_with_task && !dropped.prompt_pending);
        assert_eq!(dropped.outcome, Some(PromptOutcome::Unconfirmed));
        assert_eq!(dropped.blocked_by, None, "its card went with it");

        // One that never left muxel was withheld, not lost.
        let withheld = StartupTurn::default();
        let _owner = withheld.claim().unwrap();
        withheld.cancel();
        assert_eq!(withheld.startup_error(), None);
        assert_eq!(
            withheld.delivery("pane", false).outcome,
            Some(PromptOutcome::NotDelivered)
        );
    }

    #[test]
    fn a_refused_codex_command_says_how_to_send_it_as_a_task() {
        let refused = |blocked: bool| {
            let turn = StartupTurn::default();
            let owner = turn.claim().unwrap();
            owner.opens_with_codex_command();
            if blocked {
                owner.blocked(crate::control::StartupBlocker {
                    kind: crate::control::StartupBlockerKind::Login,
                    excerpt: "Sign in".into(),
                });
            }
            owner.fail(StartupFailure::NotReady);
            turn.startup_error().unwrap()
        };
        assert!(refused(false).contains("put a word before"));
        // Another first word would not get it past a card.
        assert!(!refused(true).contains("put a word before"));
    }

    #[test]
    fn startup_receipts_keep_undelivered_pending_and_uncertain_input_distinct() {
        use crate::control::{PromptOutcome, StartupBlocker, StartupBlockerKind};
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        assert!(turn.delivery("pane", false).prompt_pending);
        owner.blocked(StartupBlocker {
            kind: StartupBlockerKind::FolderTrust,
            excerpt: "Trust this folder?".into(),
        });
        owner.fail(StartupFailure::NotReady);
        let blocked = turn.delivery("pane", false);
        assert_eq!(blocked.outcome, Some(PromptOutcome::NotDelivered));
        assert_eq!(blocked.blocked_by, Some(StartupBlockerKind::FolderTrust));

        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        let launch = uuid::Uuid::new_v4();
        owner.record_guard(launch, 2);
        owner.record_paste(true);
        owner.fail(StartupFailure::NotReady);
        assert!(turn.can_inspect_draft(launch, 2));
        assert!(!turn.can_inspect_draft(launch, 3));
        assert!(!turn.can_inspect_draft(uuid::Uuid::new_v4(), 2));
        assert_eq!(
            turn.delivery("pane", true).outcome,
            Some(PromptOutcome::PendingInComposer)
        );
        assert_eq!(
            turn.delivery("pane", false).outcome,
            Some(PromptOutcome::Unconfirmed)
        );
        let uncertain = StartupTurn::default();
        let owner = uncertain.claim().unwrap();
        owner.record_guard(launch, 2);
        owner.record_paste(true);
        owner.fail(StartupFailure::NotAccepted);
        assert_eq!(
            uncertain.delivery("pane", true).outcome,
            Some(PromptOutcome::Unconfirmed)
        );
    }

    #[test]
    fn startup_wait_covers_creation_paste_and_the_actual_submitted_turn() {
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        let mut activity = AgentActivity {
            completed_at: Some(5),
            ..Default::default()
        };
        for state in [AgentState::Idle, AgentState::Done, AgentState::Blocked] {
            // Startup/readiness/paste may take longer than the reply grace.
            let awaiting = turn.awaiting_reply(Some(state), &activity, 90_000);
            assert!(awaiting);
            assert_eq!(wait_outcome(Some(state), awaiting), None);
        }
        // Pasting and our Enter do not settle ownership.
        assert_eq!(turn.state(), StartupTurnState::Pending);
        owner.enter_admitted(90_001);
        assert_eq!(turn.state(), StartupTurnState::AwaitingAcceptance(90_001));
        assert!(turn.awaiting_reply(Some(AgentState::Idle), &activity, 120_000));
        // Even after the ordinary grace, our CR cannot finish an unaccepted task.
        owner.submitted(90_001, Uuid::nil());
        assert!(turn.awaiting_reply(Some(AgentState::Idle), &activity, 90_002));
        activity.completed_at = Some(90_010);
        let awaiting = turn.awaiting_reply(Some(AgentState::Done), &activity, 90_011);
        assert!(!awaiting);
        assert_eq!(
            wait_outcome(Some(AgentState::Done), awaiting),
            Some(WaitOutcome::Finished)
        );
    }

    #[test]
    fn fast_reply_before_acceptance_poll_still_belongs_to_first_enter() {
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        owner.enter_admitted(10);
        owner.enter_admitted(20);
        let activity = AgentActivity {
            completed_at: Some(25),
            ..Default::default()
        };
        owner.submitted(30, Uuid::nil());
        assert_eq!(turn.state(), StartupTurnState::Submitted(10));
        assert!(!turn.awaiting_reply(Some(AgentState::Done), &activity, 31));
    }

    #[test]
    fn acceptance_failure_survives_owner_drop_and_late_provider_evidence() {
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        owner.enter_admitted(10);
        owner.enter_admitted(20); // The one retry does not replace the first CR.
        owner.fail(StartupFailure::NotAccepted);
        owner.submitted(30, Uuid::nil());
        drop(owner);
        assert_eq!(turn.failure(), Some(StartupFailure::NotAccepted));
        assert!(!turn.awaiting_reply(Some(AgentState::Idle), &AgentActivity::default(), 40));
        assert!(turn.claim().is_none());
    }

    #[test]
    fn dropping_the_last_launch_owner_cancels_without_waiting_for_grace() {
        let turn = StartupTurn::default();
        let reservation = turn.claim().unwrap();
        let command = reservation.clone();
        drop(reservation);
        assert_eq!(turn.state(), StartupTurnState::Pending);
        drop(command);
        assert_eq!(turn.state(), StartupTurnState::Cancelled);
        assert!(!turn.awaiting_reply(Some(AgentState::Idle), &AgentActivity::default(), 1));
    }

    #[test]
    fn cancellation_and_old_completion_cannot_replay_or_settle_a_new_task() {
        let old = StartupTurn::default();
        let owner = old.claim().unwrap();
        assert!(old.claim().is_none());
        assert!(!owner.is_pending());
        let new = StartupTurn::default();
        let new_owner = new.claim().unwrap();
        owner.submitted(10, Uuid::nil());
        assert_eq!(old.state(), StartupTurnState::Cancelled);
        assert_eq!(new.state(), StartupTurnState::Pending);
        new_owner.submitted(20, Uuid::nil());
        new.cancel();
        drop(new_owner);
        assert_eq!(new.state(), StartupTurnState::Submitted(20));
    }

    #[test]
    fn failed_exited_and_stopped_panes_do_not_keep_waiting_on_pending_input() {
        let turn = StartupTurn::default();
        for state in [
            AgentState::Failed,
            AgentState::Exited,
            AgentState::NotRunning,
        ] {
            assert!(!turn.awaiting_reply(Some(state), &AgentActivity::default(), 10));
            assert!(wait_outcome(Some(state), false).is_some());
        }
        turn.cancel();
        assert!(turn.claim().is_none());
    }
}
