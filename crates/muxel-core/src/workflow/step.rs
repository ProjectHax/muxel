//! Has a step's turn ended? The app samples a step's pane once a second and
//! hands each sample to [`step_progress`], which says whether the run keeps
//! waiting, needs a person, or has an answer.
//!
//! A wrong "settled" can delete work, so the rules lean towards waiting: an idle
//! agent with no sign it worked on this prompt is never settled, and the quiet
//! has to last [`SETTLE_MS`] without a break, in samples no further apart than
//! [`MAX_SAMPLE_GAP_MS`]. Nothing here reads a clock; every time arrives in the
//! sample.

use uuid::Uuid;

use super::DEFAULT_STEP_TIMEOUT_MINUTES;
use super::run::{DeliveryFailure, LostReason, TurnEnd};
use crate::control::AgentState;

/// How long an idle agent with no sign of work may sit before the step counts
/// as never started, in milliseconds after its prompt was submitted.
pub const NEVER_STARTED_MS: i64 = 120_000;
/// How long an agent must look settled, without a break, before its turn counts
/// as ended, in milliseconds.
pub const SETTLE_MS: i64 = 5_000;
/// The longest gap between two samples across which a quiet still counts as
/// unbroken, in milliseconds. A longer gap means the pane was not watched in
/// between.
pub const MAX_SAMPLE_GAP_MS: i64 = 3_000;

/// What the app sees of a step's pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneFact {
    /// The pane is open.
    Present {
        /// Identifies the process launch in the pane.
        launch: Uuid,
        /// Identifies the agent's conversation. 0 means not known yet.
        binding: u64,
    },
    /// The pane is closed.
    Gone,
}

/// Whether the step's prompt has been accepted by the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryFact {
    /// Not yet accepted.
    Pending,
    /// Accepted at `at_ms` (unix milliseconds).
    Submitted { at_ms: i64 },
    /// It never will be.
    Failed(DeliveryFailure),
}

/// One look at a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepSample {
    /// The time of this sample, in unix milliseconds.
    pub now_ms: i64,
    /// How long the step has been running.
    pub elapsed_secs: u64,
    /// The step's pane.
    pub pane: PaneFact,
    /// The step's prompt.
    pub delivery: DeliveryFact,
    /// What the agent is doing. `None` when it can't be told.
    pub state: Option<AgentState>,
    /// When the agent last started working, in unix milliseconds.
    pub work_started_at: Option<i64>,
    /// When the agent last finished a turn, in unix milliseconds.
    pub completed_at: Option<i64>,
    /// When the agent last became blocked, in unix milliseconds.
    pub blocked_at: Option<i64>,
}

/// What a step has seen of its pane so far. One per step; samples go through it
/// in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepWatch {
    timeout_secs: u64,
    /// The launch the prompt was submitted to.
    launch: Option<Uuid>,
    /// The first conversation the agent named.
    binding: Option<u64>,
    /// When the pane first looked settled in the run of samples that ends now.
    settled_since: Option<i64>,
    /// The time of the previous sample.
    last_sample_ms: Option<i64>,
}

impl StepWatch {
    /// Let the same author settle again after an empty change check. Keep
    /// the launch and conversation pinned to the original submission.
    pub fn wait_again(&mut self) {
        self.settled_since = None;
    }

    /// A watch that gives up on the step after `timeout_secs`. 0 means
    /// [`DEFAULT_STEP_TIMEOUT_MINUTES`].
    pub fn new(timeout_secs: u64) -> Self {
        let timeout_secs = if timeout_secs == 0 {
            u64::from(DEFAULT_STEP_TIMEOUT_MINUTES) * 60
        } else {
            timeout_secs
        };
        Self {
            timeout_secs,
            launch: None,
            binding: None,
            settled_since: None,
            last_sample_ms: None,
        }
    }
}

/// What a sample says about the step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepProgress {
    /// Keep watching.
    Waiting,
    /// The agent has asked for a permission or a choice since the prompt went in.
    Blocked,
    /// The turn is over, or can't be waited for any longer.
    Ended(TurnEnd),
}

/// Feed one sample of a step to its watch.
pub fn step_progress(watch: &mut StepWatch, sample: &StepSample) -> StepProgress {
    // Samples too far apart left the pane unwatched in between, so a quiet that
    // began before the gap is not known to have lasted through it.
    if watch
        .last_sample_ms
        .is_some_and(|previous| sample.now_ms.saturating_sub(previous) > MAX_SAMPLE_GAP_MS)
    {
        watch.settled_since = None;
    }
    watch.last_sample_ms = Some(sample.now_ms);

    let timed_out = sample.elapsed_secs >= watch.timeout_secs;
    let (launch, binding) = match sample.pane {
        PaneFact::Gone => return StepProgress::Ended(TurnEnd::Lost(LostReason::Closed)),
        PaneFact::Present { launch, binding } => (launch, binding),
    };
    let at_ms = match sample.delivery {
        DeliveryFact::Failed(failure) => {
            return StepProgress::Ended(TurnEnd::NotDelivered(failure));
        }
        DeliveryFact::Pending => {
            // A program that has ended will never take the prompt. A launch that
            // has not happened yet (`NotRunning`) still may.
            if matches!(sample.state, Some(AgentState::Exited | AgentState::Failed)) {
                return StepProgress::Ended(TurnEnd::Exited);
            }
            return if timed_out {
                StepProgress::Ended(TurnEnd::TimedOut)
            } else {
                StepProgress::Waiting
            };
        }
        DeliveryFact::Submitted { at_ms } => at_ms,
    };

    match watch.launch {
        Some(pinned) if pinned != launch => {
            return StepProgress::Ended(TurnEnd::Lost(LostReason::Relaunched));
        }
        Some(_) => {}
        None => watch.launch = Some(launch),
    }
    // A zero binding is "not known yet", never a different conversation.
    if binding != 0 {
        match watch.binding {
            Some(pinned) if pinned != binding => {
                return StepProgress::Ended(TurnEnd::Lost(LostReason::ConversationSwitched));
            }
            Some(_) => {}
            None => watch.binding = Some(binding),
        }
    }

    let progress = match sample.state {
        Some(AgentState::Exited | AgentState::Failed | AgentState::NotRunning) => {
            return StepProgress::Ended(TurnEnd::Exited);
        }
        Some(AgentState::Working | AgentState::Starting) | None => {
            watch.settled_since = None;
            StepProgress::Waiting
        }
        Some(AgentState::Blocked) => {
            watch.settled_since = None;
            // A block from before the prompt is the previous question still on screen.
            if sample.blocked_at.is_some_and(|at| at >= at_ms) {
                StepProgress::Blocked
            } else {
                StepProgress::Waiting
            }
        }
        Some(AgentState::Idle | AgentState::Done) => {
            let worked = sample.work_started_at.is_some_and(|at| at >= at_ms)
                || sample.completed_at.is_some_and(|at| at >= at_ms);
            if worked {
                let since = *watch.settled_since.get_or_insert(sample.now_ms);
                if sample.now_ms.saturating_sub(since) >= SETTLE_MS {
                    return StepProgress::Ended(TurnEnd::Settled);
                }
            } else {
                watch.settled_since = None;
                if sample.now_ms.saturating_sub(at_ms) >= NEVER_STARTED_MS {
                    return StepProgress::Ended(TurnEnd::Lost(LostReason::NeverStarted));
                }
            }
            StepProgress::Waiting
        }
    };

    if timed_out {
        StepProgress::Ended(TurnEnd::TimedOut)
    } else {
        progress
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        DeliveryFact, MAX_SAMPLE_GAP_MS, NEVER_STARTED_MS, PaneFact, SETTLE_MS, StepProgress,
        StepSample, StepWatch, step_progress,
    };
    use crate::control::AgentState;
    use crate::workflow::DEFAULT_STEP_TIMEOUT_MINUTES;
    use crate::workflow::run::{DeliveryFailure, LostReason, TurnEnd};

    /// When the prompt was submitted.
    const AT: i64 = 1_000_000;
    /// The watch's timeout, in seconds.
    const TIMEOUT: u64 = 600;

    const LAUNCH: Uuid = Uuid::from_u128(1);
    const OTHER_LAUNCH: Uuid = Uuid::from_u128(2);

    fn fresh() -> StepWatch {
        StepWatch::new(TIMEOUT)
    }

    fn present(launch: Uuid, binding: u64) -> PaneFact {
        PaneFact::Present { launch, binding }
    }

    /// A sample `after_ms` after the prompt was submitted, from the first launch,
    /// with the agent working and nothing yet known about the conversation.
    fn at(after_ms: i64) -> StepSample {
        StepSample {
            now_ms: AT + after_ms,
            elapsed_secs: 0,
            pane: present(LAUNCH, 0),
            delivery: DeliveryFact::Submitted { at_ms: AT },
            state: Some(AgentState::Working),
            work_started_at: None,
            completed_at: None,
            blocked_at: None,
        }
    }

    /// `at`, with the agent in `state`.
    fn in_state(after_ms: i64, state: Option<AgentState>) -> StepSample {
        StepSample {
            state,
            ..at(after_ms)
        }
    }

    /// `at`, idle, with `work_started_at` as the only sign of work.
    fn idle_after_work(after_ms: i64) -> StepSample {
        StepSample {
            state: Some(AgentState::Idle),
            work_started_at: Some(AT + 100),
            ..at(after_ms)
        }
    }

    fn ended(end: TurnEnd) -> StepProgress {
        StepProgress::Ended(end)
    }

    fn lost(reason: LostReason) -> StepProgress {
        ended(TurnEnd::Lost(reason))
    }

    /// What `watch` says to the sample `make` builds for each of `times` (ms
    /// after the prompt), in order.
    fn at_times(
        watch: &mut StepWatch,
        times: &[i64],
        make: impl Fn(i64) -> StepSample,
    ) -> Vec<StepProgress> {
        times
            .iter()
            .map(|&after_ms| step_progress(watch, &make(after_ms)))
            .collect()
    }

    /// `count` answers of waiting, then `last`.
    fn waiting_then(count: usize, last: StepProgress) -> Vec<StepProgress> {
        let mut answers = vec![StepProgress::Waiting; count];
        answers.push(last);
        answers
    }

    /// `at`, done, with `completed_at` as the only sign of work.
    fn done_after_work(after_ms: i64) -> StepSample {
        StepSample {
            state: Some(AgentState::Done),
            completed_at: Some(AT + 100),
            ..at(after_ms)
        }
    }

    const EVERY_DELIVERY: [DeliveryFact; 3] = [
        DeliveryFact::Pending,
        DeliveryFact::Submitted { at_ms: AT },
        DeliveryFact::Failed(DeliveryFailure::NotReady),
    ];

    #[test]
    fn a_closed_pane_beats_everything() {
        for delivery in EVERY_DELIVERY {
            let sample = StepSample {
                pane: PaneFact::Gone,
                delivery,
                state: Some(AgentState::Idle),
                work_started_at: Some(AT + 100),
                elapsed_secs: TIMEOUT * 2,
                ..at(60_000)
            };
            assert_eq!(
                step_progress(&mut fresh(), &sample),
                lost(LostReason::Closed),
                "{delivery:?}"
            );
            let dead = StepSample {
                state: Some(AgentState::Exited),
                ..sample
            };
            assert_eq!(
                step_progress(&mut fresh(), &dead),
                lost(LostReason::Closed),
                "{delivery:?}, exited"
            );
        }
    }

    #[test]
    fn a_failed_delivery_beats_the_agent_state_and_the_timeout() {
        let failures = [
            DeliveryFailure::NotReady,
            DeliveryFailure::NotAccepted,
            DeliveryFailure::WriteFailed,
            DeliveryFailure::UnsupportedProvider,
            DeliveryFailure::Cancelled,
            DeliveryFailure::FolderTrust,
            DeliveryFailure::AgentUpdate,
            DeliveryFailure::Login,
            DeliveryFailure::Busy,
        ];
        for failure in failures {
            for state in [Some(AgentState::Idle), Some(AgentState::Exited), None] {
                let sample = StepSample {
                    delivery: DeliveryFact::Failed(failure),
                    state,
                    work_started_at: Some(AT + 100),
                    elapsed_secs: TIMEOUT * 2,
                    ..at(60_000)
                };
                assert_eq!(
                    step_progress(&mut fresh(), &sample),
                    ended(TurnEnd::NotDelivered(failure))
                );
            }
        }
    }

    #[test]
    fn a_pending_prompt_waits_and_then_times_out() {
        let mut watch = fresh();
        let pending = |elapsed_secs| StepSample {
            delivery: DeliveryFact::Pending,
            elapsed_secs,
            ..at(0)
        };
        assert_eq!(
            step_progress(&mut watch, &pending(0)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &pending(TIMEOUT - 1)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &pending(TIMEOUT)),
            ended(TurnEnd::TimedOut)
        );
    }

    #[test]
    fn a_pending_prompt_for_a_program_that_has_ended_ends_the_turn() {
        for state in [AgentState::Exited, AgentState::Failed] {
            // Before the timeout, and past it.
            for elapsed_secs in [0, TIMEOUT - 1, TIMEOUT, TIMEOUT * 2] {
                let sample = StepSample {
                    delivery: DeliveryFact::Pending,
                    elapsed_secs,
                    ..in_state(60_000, Some(state))
                };
                assert_eq!(
                    step_progress(&mut fresh(), &sample),
                    ended(TurnEnd::Exited),
                    "{state:?} after {elapsed_secs}s"
                );
            }
        }
    }

    #[test]
    fn a_pending_prompt_for_any_other_state_keeps_waiting_until_the_timeout() {
        for state in [
            Some(AgentState::NotRunning),
            Some(AgentState::Working),
            Some(AgentState::Starting),
            Some(AgentState::Idle),
            Some(AgentState::Done),
            Some(AgentState::Blocked),
            None,
        ] {
            let sample = |elapsed_secs| StepSample {
                delivery: DeliveryFact::Pending,
                work_started_at: Some(AT + 100),
                blocked_at: Some(AT + 100),
                elapsed_secs,
                ..in_state(60_000, state)
            };
            let mut watch = fresh();
            assert_eq!(
                step_progress(&mut watch, &sample(0)),
                StepProgress::Waiting,
                "{state:?}"
            );
            assert_eq!(
                step_progress(&mut watch, &sample(TIMEOUT - 1)),
                StepProgress::Waiting,
                "{state:?}"
            );
            assert_eq!(
                step_progress(&mut watch, &sample(TIMEOUT)),
                ended(TurnEnd::TimedOut),
                "{state:?}"
            );
        }
    }

    #[test]
    fn the_launch_is_pinned_by_the_first_submitted_sample() {
        let mut watch = fresh();
        assert_eq!(step_progress(&mut watch, &at(0)), StepProgress::Waiting);
        assert_eq!(step_progress(&mut watch, &at(1_000)), StepProgress::Waiting);
        let relaunched = StepSample {
            pane: present(OTHER_LAUNCH, 0),
            ..at(2_000)
        };
        assert_eq!(
            step_progress(&mut watch, &relaunched),
            lost(LostReason::Relaunched)
        );
    }

    #[test]
    fn a_pending_sample_does_not_pin_the_launch() {
        let mut watch = fresh();
        let pending = StepSample {
            delivery: DeliveryFact::Pending,
            pane: present(OTHER_LAUNCH, 0),
            ..at(0)
        };
        assert_eq!(step_progress(&mut watch, &pending), StepProgress::Waiting);
        // The first submitted sample is the launch the prompt went to.
        assert_eq!(step_progress(&mut watch, &at(1_000)), StepProgress::Waiting);
        let back = StepSample {
            pane: present(OTHER_LAUNCH, 0),
            ..at(2_000)
        };
        assert_eq!(
            step_progress(&mut watch, &back),
            lost(LostReason::Relaunched)
        );
    }

    #[test]
    fn a_relaunch_beats_the_agent_state_and_the_binding() {
        for state in [Some(AgentState::Exited), Some(AgentState::Idle), None] {
            let mut watch = fresh();
            assert_eq!(
                step_progress(
                    &mut watch,
                    &StepSample {
                        pane: present(LAUNCH, 5),
                        ..at(0)
                    }
                ),
                StepProgress::Waiting
            );
            let sample = StepSample {
                pane: present(OTHER_LAUNCH, 6),
                state,
                work_started_at: Some(AT + 100),
                ..at(60_000)
            };
            assert_eq!(
                step_progress(&mut watch, &sample),
                lost(LostReason::Relaunched)
            );
        }
    }

    fn with_binding(after_ms: i64, binding: u64) -> StepSample {
        StepSample {
            pane: present(LAUNCH, binding),
            ..at(after_ms)
        }
    }

    #[test]
    fn a_binding_that_becomes_known_is_not_a_switch() {
        let mut watch = fresh();
        assert_eq!(
            step_progress(&mut watch, &with_binding(0, 0)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &with_binding(1_000, 5)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &with_binding(2_000, 5)),
            StepProgress::Waiting
        );
    }

    #[test]
    fn a_binding_that_goes_unknown_and_returns_is_not_a_switch() {
        let mut watch = fresh();
        for binding in [5, 0, 5, 0, 0, 5] {
            assert_eq!(
                step_progress(&mut watch, &with_binding(0, binding)),
                StepProgress::Waiting,
                "binding {binding}"
            );
        }
    }

    #[test]
    fn a_different_binding_is_a_switch() {
        let mut watch = fresh();
        assert_eq!(
            step_progress(&mut watch, &with_binding(0, 5)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &with_binding(1_000, 6)),
            lost(LostReason::ConversationSwitched)
        );
    }

    #[test]
    fn a_switch_is_caught_after_the_binding_went_unknown() {
        let mut watch = fresh();
        step_progress(&mut watch, &with_binding(0, 5));
        step_progress(&mut watch, &with_binding(1_000, 0));
        assert_eq!(
            step_progress(&mut watch, &with_binding(2_000, 6)),
            lost(LostReason::ConversationSwitched)
        );
    }

    #[test]
    fn a_switch_beats_the_agent_state() {
        let mut watch = fresh();
        step_progress(&mut watch, &with_binding(0, 5));
        let sample = StepSample {
            pane: present(LAUNCH, 6),
            state: Some(AgentState::Exited),
            ..at(1_000)
        };
        assert_eq!(
            step_progress(&mut watch, &sample),
            lost(LostReason::ConversationSwitched)
        );
    }

    #[test]
    fn a_pending_sample_does_not_pin_the_binding() {
        let mut watch = fresh();
        let pending = StepSample {
            delivery: DeliveryFact::Pending,
            pane: present(LAUNCH, 5),
            ..at(0)
        };
        assert_eq!(step_progress(&mut watch, &pending), StepProgress::Waiting);
        assert_eq!(
            step_progress(&mut watch, &with_binding(1_000, 6)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &with_binding(2_000, 5)),
            lost(LostReason::ConversationSwitched)
        );
    }

    #[test]
    fn an_ended_process_ends_the_turn() {
        for state in [
            AgentState::Exited,
            AgentState::Failed,
            AgentState::NotRunning,
        ] {
            let sample = StepSample {
                elapsed_secs: TIMEOUT * 2,
                work_started_at: Some(AT + 100),
                ..in_state(60_000, Some(state))
            };
            assert_eq!(
                step_progress(&mut fresh(), &sample),
                ended(TurnEnd::Exited),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_working_or_starting_agent_is_waited_for() {
        for state in [Some(AgentState::Working), Some(AgentState::Starting), None] {
            let sample = StepSample {
                work_started_at: Some(AT + 100),
                ..in_state(600_000, state)
            };
            assert_eq!(
                step_progress(&mut fresh(), &sample),
                StepProgress::Waiting,
                "{state:?}"
            );
        }
    }

    #[test]
    fn an_idle_agent_that_worked_settles_after_the_settle_time() {
        // The quiet begins at 10_000; samples stay within the allowed gap.
        let times = [
            10_000,
            12_000,
            14_000,
            10_000 + SETTLE_MS - 1,
            10_000 + SETTLE_MS,
        ];
        assert_eq!(
            at_times(&mut fresh(), &times, idle_after_work),
            waiting_then(4, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn samples_a_second_apart_settle_after_the_settle_time() {
        let times: Vec<i64> = (10..=15).map(|second| second * 1_000).collect();
        assert_eq!(
            at_times(&mut fresh(), &times, idle_after_work),
            waiting_then(5, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn a_done_agent_settles_the_same_way() {
        let times = [
            10_000,
            12_000,
            14_000,
            10_000 + SETTLE_MS - 1,
            10_000 + SETTLE_MS,
        ];
        assert_eq!(
            at_times(&mut fresh(), &times, done_after_work),
            waiting_then(4, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn work_started_alone_is_evidence_of_work() {
        for state in [AgentState::Idle, AgentState::Done] {
            let sample = |after_ms| StepSample {
                work_started_at: Some(AT),
                completed_at: None,
                ..in_state(after_ms, Some(state))
            };
            assert_eq!(
                at_times(&mut fresh(), &[10_000, 12_000, 14_000, 15_000], sample),
                waiting_then(3, ended(TurnEnd::Settled)),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_completed_turn_alone_is_evidence_of_work() {
        for state in [AgentState::Idle, AgentState::Done] {
            let sample = |after_ms| StepSample {
                work_started_at: None,
                completed_at: Some(AT),
                ..in_state(after_ms, Some(state))
            };
            assert_eq!(
                at_times(&mut fresh(), &[10_000, 12_000, 14_000, 15_000], sample),
                waiting_then(3, ended(TurnEnd::Settled)),
                "{state:?}"
            );
        }
    }

    #[test]
    fn working_restarts_the_settle_clock() {
        let mut watch = fresh();
        // Three seconds of quiet.
        assert_eq!(
            at_times(
                &mut watch,
                &[10_000, 11_000, 12_000, 13_000],
                idle_after_work
            ),
            [StepProgress::Waiting; 4]
        );
        assert_eq!(
            step_progress(&mut watch, &in_state(13_500, Some(AgentState::Working))),
            StepProgress::Waiting
        );
        // Idle again: five seconds from here, not from the first idle sample.
        let times = [
            14_000,
            16_000,
            18_000,
            14_000 + SETTLE_MS - 1,
            14_000 + SETTLE_MS,
        ];
        assert_eq!(
            at_times(&mut watch, &times, idle_after_work),
            waiting_then(4, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn any_unsettled_sample_restarts_the_settle_clock() {
        for state in [Some(AgentState::Starting), Some(AgentState::Blocked), None] {
            let mut watch = fresh();
            step_progress(&mut watch, &idle_after_work(10_000));
            step_progress(&mut watch, &in_state(12_000, state));
            // Would have settled at 15_000 had the clock not been reset.
            let times = [
                15_000,
                17_000,
                19_000,
                15_000 + SETTLE_MS - 1,
                15_000 + SETTLE_MS,
            ];
            assert_eq!(
                at_times(&mut watch, &times, idle_after_work),
                waiting_then(4, ended(TurnEnd::Settled)),
                "{state:?}"
            );
        }
    }

    #[test]
    fn idle_without_evidence_restarts_the_settle_clock() {
        let mut watch = fresh();
        step_progress(&mut watch, &idle_after_work(10_000));
        let no_evidence = StepSample {
            state: Some(AgentState::Idle),
            ..at(12_000)
        };
        assert_eq!(
            step_progress(&mut watch, &no_evidence),
            StepProgress::Waiting
        );
        // Would have settled at 15_000 had the clock not been reset.
        let times = [
            15_000,
            17_000,
            19_000,
            15_000 + SETTLE_MS - 1,
            15_000 + SETTLE_MS,
        ];
        assert_eq!(
            at_times(&mut watch, &times, idle_after_work),
            waiting_then(4, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn evidence_older_than_the_prompt_does_not_count() {
        for state in [AgentState::Idle, AgentState::Done] {
            let mut watch = fresh();
            let sample = |after_ms| StepSample {
                work_started_at: Some(AT - 1),
                completed_at: Some(AT - 1),
                ..in_state(after_ms, Some(state))
            };
            for after_ms in [0, 10_000, 60_000, NEVER_STARTED_MS - 1] {
                assert_eq!(
                    step_progress(&mut watch, &sample(after_ms)),
                    StepProgress::Waiting,
                    "{state:?} at {after_ms}"
                );
            }
            assert_eq!(
                step_progress(&mut watch, &sample(NEVER_STARTED_MS)),
                lost(LostReason::NeverStarted),
                "{state:?}"
            );
        }
    }

    #[test]
    fn evidence_at_the_moment_of_the_prompt_counts() {
        let sample = |after_ms| StepSample {
            work_started_at: Some(AT),
            ..in_state(after_ms, Some(AgentState::Idle))
        };
        assert_eq!(
            at_times(
                &mut fresh(),
                &[1_000, 3_000, 5_000, 1_000 + SETTLE_MS],
                sample
            ),
            waiting_then(3, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn a_long_gap_between_samples_stops_the_quiet_counting() {
        let mut watch = fresh();
        assert_eq!(
            step_progress(&mut watch, &idle_after_work(10_000)),
            StepProgress::Waiting
        );
        // Thirty seconds later: the pane was not watched in between, so this is
        // not settled however long the quiet might have been.
        assert_eq!(
            step_progress(&mut watch, &idle_after_work(40_000)),
            StepProgress::Waiting
        );
        // It settles after a fresh SETTLE_MS of closely spaced samples.
        let times = [
            41_000,
            42_000,
            43_000,
            44_000,
            40_000 + SETTLE_MS - 1,
            40_000 + SETTLE_MS,
        ];
        assert_eq!(
            at_times(&mut watch, &times, idle_after_work),
            waiting_then(5, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn a_gap_of_exactly_the_maximum_does_not_reset_the_quiet_and_one_more_millisecond_does() {
        // Exactly the maximum: the quiet that began at 10_000 still counts.
        let times = [10_000, 10_000 + MAX_SAMPLE_GAP_MS, 10_000 + SETTLE_MS];
        assert_eq!(
            at_times(&mut fresh(), &times, idle_after_work),
            waiting_then(2, ended(TurnEnd::Settled))
        );

        // One millisecond more: the quiet starts again at the sample after the gap.
        let restart = 10_000 + MAX_SAMPLE_GAP_MS + 1;
        let times = [
            10_000,
            restart,
            15_000,
            17_000,
            restart + SETTLE_MS - 1,
            restart + SETTLE_MS,
        ];
        assert_eq!(
            at_times(&mut fresh(), &times, idle_after_work),
            waiting_then(5, ended(TurnEnd::Settled))
        );
    }

    #[test]
    fn every_sample_counts_towards_the_gap_whatever_it_returns() {
        let pending = |after_ms| StepSample {
            delivery: DeliveryFact::Pending,
            ..in_state(after_ms, Some(AgentState::Idle))
        };

        // Samples that only wait still show the pane was watched, so the quiet
        // that began at 10_000 is unbroken.
        let mut watch = fresh();
        step_progress(&mut watch, &idle_after_work(10_000));
        assert_eq!(
            at_times(&mut watch, &[12_000, 14_000], pending),
            [StepProgress::Waiting, StepProgress::Waiting]
        );
        assert_eq!(
            step_progress(&mut watch, &idle_after_work(10_000 + SETTLE_MS)),
            ended(TurnEnd::Settled)
        );

        // And one that only waits, after a long gap, still breaks the quiet.
        let mut watch = fresh();
        step_progress(&mut watch, &idle_after_work(10_000));
        assert_eq!(
            step_progress(&mut watch, &pending(40_000)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &idle_after_work(41_000)),
            StepProgress::Waiting
        );
    }

    #[test]
    fn an_idle_agent_that_never_worked_is_never_settled() {
        for state in [AgentState::Idle, AgentState::Done] {
            let mut watch = fresh();
            for after_ms in (0..NEVER_STARTED_MS).step_by(1_000) {
                assert_eq!(
                    step_progress(&mut watch, &in_state(after_ms, Some(state))),
                    StepProgress::Waiting,
                    "{state:?} at {after_ms}"
                );
            }
        }
    }

    #[test]
    fn never_started_fires_at_exactly_the_limit() {
        for state in [AgentState::Idle, AgentState::Done] {
            let mut watch = fresh();
            assert_eq!(
                step_progress(&mut watch, &in_state(NEVER_STARTED_MS - 1, Some(state))),
                StepProgress::Waiting,
                "{state:?}"
            );
            assert_eq!(
                step_progress(&mut watch, &in_state(NEVER_STARTED_MS, Some(state))),
                lost(LostReason::NeverStarted),
                "{state:?}"
            );
        }
    }

    #[test]
    fn never_started_is_not_replaced_by_a_timeout() {
        let sample = StepSample {
            elapsed_secs: TIMEOUT,
            ..in_state(NEVER_STARTED_MS, Some(AgentState::Idle))
        };
        assert_eq!(
            step_progress(&mut fresh(), &sample),
            lost(LostReason::NeverStarted)
        );
    }

    #[test]
    fn a_block_from_before_the_prompt_is_still_waiting() {
        let mut watch = fresh();
        let sample = |blocked_at| StepSample {
            blocked_at,
            ..in_state(1_000, Some(AgentState::Blocked))
        };
        assert_eq!(
            step_progress(&mut watch, &sample(Some(AT - 1))),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &sample(None)),
            StepProgress::Waiting
        );
    }

    #[test]
    fn a_block_after_the_prompt_is_blocked() {
        let mut watch = fresh();
        let sample = |blocked_at| StepSample {
            blocked_at: Some(blocked_at),
            ..in_state(1_000, Some(AgentState::Blocked))
        };
        assert_eq!(
            step_progress(&mut watch, &sample(AT)),
            StepProgress::Blocked
        );
        assert_eq!(
            step_progress(&mut watch, &sample(AT + 500)),
            StepProgress::Blocked
        );
    }

    #[test]
    fn a_timeout_replaces_waiting_and_blocked() {
        let samples = [
            in_state(1_000, Some(AgentState::Working)),
            in_state(1_000, Some(AgentState::Starting)),
            in_state(1_000, None),
            StepSample {
                blocked_at: Some(AT + 500),
                ..in_state(1_000, Some(AgentState::Blocked))
            },
            // A block from before the prompt, which would only be waiting.
            StepSample {
                blocked_at: Some(AT - 1),
                ..in_state(1_000, Some(AgentState::Blocked))
            },
            // Idle with evidence of work, not yet settled.
            idle_after_work(1_000),
            // Idle without evidence of work, not yet given up on.
            in_state(1_000, Some(AgentState::Idle)),
        ];
        for sample in samples {
            let before = StepSample {
                elapsed_secs: TIMEOUT - 1,
                ..sample
            };
            let mut watch = fresh();
            assert_ne!(
                step_progress(&mut watch, &before),
                ended(TurnEnd::TimedOut),
                "{sample:?}"
            );
            let after = StepSample {
                elapsed_secs: TIMEOUT,
                ..sample
            };
            assert_eq!(
                step_progress(&mut watch, &after),
                ended(TurnEnd::TimedOut),
                "{sample:?}"
            );
        }
    }

    #[test]
    fn a_timeout_does_not_replace_settled_exited_or_lost() {
        // Settled: the watch has seen the quiet begin before the limit.
        let mut watch = fresh();
        let quiet = |after_ms, elapsed_secs| StepSample {
            elapsed_secs,
            ..idle_after_work(after_ms)
        };
        for after_ms in [10_000, 12_000, 14_000] {
            assert_eq!(
                step_progress(&mut watch, &quiet(after_ms, TIMEOUT - 1)),
                StepProgress::Waiting
            );
        }
        assert_eq!(
            step_progress(&mut watch, &quiet(10_000 + SETTLE_MS, TIMEOUT)),
            ended(TurnEnd::Settled)
        );

        // Exited.
        let exited = StepSample {
            elapsed_secs: TIMEOUT,
            ..in_state(1_000, Some(AgentState::Exited))
        };
        assert_eq!(step_progress(&mut fresh(), &exited), ended(TurnEnd::Exited));

        // Lost: closed, relaunched, switched, never started.
        let closed = StepSample {
            elapsed_secs: TIMEOUT,
            pane: PaneFact::Gone,
            ..at(1_000)
        };
        assert_eq!(
            step_progress(&mut fresh(), &closed),
            lost(LostReason::Closed)
        );
        let mut relaunch_watch = fresh();
        step_progress(&mut relaunch_watch, &at(0));
        let relaunched = StepSample {
            elapsed_secs: TIMEOUT,
            pane: present(OTHER_LAUNCH, 0),
            ..at(1_000)
        };
        assert_eq!(
            step_progress(&mut relaunch_watch, &relaunched),
            lost(LostReason::Relaunched)
        );
        let mut switch_watch = fresh();
        step_progress(&mut switch_watch, &with_binding(0, 5));
        let switched = StepSample {
            elapsed_secs: TIMEOUT,
            ..with_binding(1_000, 6)
        };
        assert_eq!(
            step_progress(&mut switch_watch, &switched),
            lost(LostReason::ConversationSwitched)
        );
    }

    #[test]
    fn a_timeout_of_zero_means_the_default() {
        let default_secs = u64::from(DEFAULT_STEP_TIMEOUT_MINUTES) * 60;
        let mut watch = StepWatch::new(0);
        let sample = |elapsed_secs| StepSample {
            elapsed_secs,
            ..at(1_000)
        };
        assert_eq!(
            step_progress(&mut watch, &sample(default_secs - 1)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &sample(default_secs)),
            ended(TurnEnd::TimedOut)
        );
    }

    #[test]
    fn a_timeout_other_than_zero_is_used_as_given() {
        let mut watch = StepWatch::new(30);
        let sample = |elapsed_secs| StepSample {
            elapsed_secs,
            ..at(1_000)
        };
        assert_eq!(
            step_progress(&mut watch, &sample(29)),
            StepProgress::Waiting
        );
        assert_eq!(
            step_progress(&mut watch, &sample(30)),
            ended(TurnEnd::TimedOut)
        );
    }
}
