//! What does a workflow run do next? [`step`] takes one event the app saw and
//! returns the actions the app should perform, moving the run's [`RunState`]
//! along.
//!
//! The app reads the world (panes, git, the clock) and feeds this code facts as
//! events; this code never touches any of it. An event that doesn't apply to
//! the phase the run is in changes nothing and asks for nothing, so a late or
//! repeated report is harmless.

use uuid::Uuid;

use super::run::{
    Attention, FailReason, InterruptReason, Phase, PublishStage, RunOutcome, StepKind, TurnEnd,
};
use super::verdict::Verdict;
use super::{MAX_FIX_ROUNDS, OnPass, Workflow};

/// The parts of a workflow a run needs to decide what comes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunPlan {
    /// How many review steps there are.
    pub reviews: usize,
    /// The most fix rounds the run may spend, across all review steps.
    pub max_fix_rounds: u8,
    /// What happens when every review passes.
    pub on_pass: OnPass,
    /// File a task when the run ends with changes still requested.
    pub task_on_changes: bool,
    /// Leave the run's panes open once it ends.
    pub keep_panes: bool,
}

impl RunPlan {
    /// The plan for a run of `workflow`, with the fix rounds held to
    /// [`MAX_FIX_ROUNDS`].
    pub fn of(workflow: &Workflow) -> Self {
        Self {
            reviews: workflow.reviews.len(),
            max_fix_rounds: workflow.max_fix_rounds.min(MAX_FIX_ROUNDS),
            on_pass: workflow.on_pass,
            task_on_changes: workflow.task_on_changes,
            keep_panes: workflow.keep_panes,
        }
    }
}

/// Where a run is up to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunState {
    /// What the run was started to do.
    pub plan: RunPlan,
    /// Where it is up to.
    pub phase: Phase,
    /// The author's pane, once it has been started.
    pub author_pane: Option<Uuid>,
    /// The pane of the review step being waited on. It is forgotten when the
    /// verdict is a pass, or a request for changes whose fix has been sent. A
    /// missing verdict, a fix that could not be sent and a run that finishes
    /// leave it recorded.
    pub review_pane: Option<Uuid>,
    /// The run works in a worktree of its own.
    pub has_worktree: bool,
    /// The current review step's attempt, from 1.
    pub attempt: u8,
    /// How many fix rounds the run has used.
    pub fix_rounds: u8,
    /// The instruction for the current fix round has reached the author. False
    /// from the moment a fix round begins until [`RunEvent::FixSent`] says so.
    pub fix_sent: bool,
    /// How the run ended. `None` until the phase is [`Phase::Done`].
    pub outcome: Option<RunOutcome>,
}

impl RunState {
    /// A run that has not started.
    pub fn new(plan: RunPlan) -> Self {
        Self {
            plan,
            phase: Phase::Preparing,
            author_pane: None,
            review_pane: None,
            has_worktree: false,
            attempt: 0,
            fix_rounds: 0,
            fix_sent: false,
            outcome: None,
        }
    }
}

/// Something the app saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// The run was begun.
    Start,
    /// The place to work is ready. `worktree` is whether it is a worktree made
    /// for this run.
    Prepared { worktree: bool },
    /// The place to work could not be made.
    PrepareFailed,
    /// A step's pane was started.
    Spawned { kind: StepKind, pane: Uuid },
    /// A step's pane could not be started.
    SpawnFailed { kind: StepKind },
    /// A step's turn ended.
    TurnEnded { pane: Uuid, end: TurnEnd },
    /// Git was asked whether the author changed anything. `Some` is its answer;
    /// `None` means the check itself failed.
    ChangesChecked(Option<bool>),
    /// A review's verdict was read.
    VerdictRead(Verdict),
    /// The instruction to fix what a review found was sent to the author, or
    /// could not be.
    FixSent(bool),
    /// A publishing stage finished, or failed.
    Published(bool),
    /// Someone or something is stopping the run.
    Cancel(InterruptReason),
}

/// Something the app should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunAction {
    /// Make the place to work.
    Prepare,
    /// Start the author's pane and give it the prompt.
    SpawnAuthor,
    /// Ask git whether the author changed anything.
    CheckChanges,
    /// Start a review step's pane and give it its prompt.
    SpawnReviewer { step: usize, attempt: u8 },
    /// Read the verdict a review step wrote.
    ReadVerdict { step: usize, attempt: u8 },
    /// Tell the author to fix what review step `step` found on its `attempt`.
    SendFix { step: usize, attempt: u8, round: u8 },
    /// Do one stage of publishing.
    Publish(PublishStage),
    /// File a task for the changes review step `step` still asks for on its
    /// `attempt`.
    CreateTask { step: usize, attempt: u8 },
    /// The run is done with a worktree that still holds changes: keep it for the
    /// person.
    ReleaseWorktree,
    /// Remove a worktree that holds nothing, and close its panes.
    DiscardWorktree,
    /// Close a pane.
    ClosePane(Uuid),
    /// The run is over, and how.
    Finish(RunOutcome),
}

/// Move the run on by one event, and say what the app should do about it.
/// Nothing applies once the run is done.
pub fn step(state: &mut RunState, event: RunEvent) -> Vec<RunAction> {
    if state.phase == Phase::Done {
        return Vec::new();
    }
    if let RunEvent::Cancel(reason) = event {
        return finish(state, RunOutcome::Interrupted(reason), None, Vec::new());
    }
    match state.phase {
        Phase::Preparing => preparing(state, event),
        Phase::Author => author(state, event),
        Phase::CheckingChanges => checking_changes(state, event),
        Phase::Review { step, attempt } => review(state, step, attempt, event),
        Phase::ReadingVerdict { step, attempt } => reading_verdict(state, step, attempt, event),
        Phase::Fixing { step, round } => fixing(state, step, round, event),
        Phase::Publishing(stage) => publishing(state, stage, event),
        Phase::Done => Vec::new(),
    }
}

fn preparing(state: &mut RunState, event: RunEvent) -> Vec<RunAction> {
    match event {
        RunEvent::Start => vec![RunAction::Prepare],
        RunEvent::Prepared { worktree } => {
            state.has_worktree = worktree;
            state.phase = Phase::Author;
            vec![RunAction::SpawnAuthor]
        }
        RunEvent::PrepareFailed => finish(
            state,
            RunOutcome::Failed(FailReason::Prepare),
            None,
            Vec::new(),
        ),
        _ => Vec::new(),
    }
}

fn author(state: &mut RunState, event: RunEvent) -> Vec<RunAction> {
    match event {
        // A pane is recorded once; a repeated report never replaces it.
        RunEvent::Spawned {
            kind: StepKind::Author,
            pane,
        } if state.author_pane.is_none() => {
            state.author_pane = Some(pane);
            Vec::new()
        }
        RunEvent::SpawnFailed {
            kind: StepKind::Author,
        } => {
            // Nothing has run in the worktree, so there is nothing to keep.
            let discard = if state.has_worktree {
                vec![RunAction::DiscardWorktree]
            } else {
                Vec::new()
            };
            finish(
                state,
                RunOutcome::Failed(FailReason::Spawn(StepKind::Author)),
                None,
                discard,
            )
        }
        RunEvent::TurnEnded { pane, end } if state.author_pane == Some(pane) => {
            if end == TurnEnd::Settled {
                state.phase = Phase::CheckingChanges;
                vec![RunAction::CheckChanges]
            } else {
                let attention = Attention::Step {
                    kind: StepKind::Author,
                    end,
                };
                finish(
                    state,
                    RunOutcome::NeedsAttention(attention),
                    None,
                    Vec::new(),
                )
            }
        }
        _ => Vec::new(),
    }
}

fn checking_changes(state: &mut RunState, event: RunEvent) -> Vec<RunAction> {
    let RunEvent::ChangesChecked(changed) = event else {
        return Vec::new();
    };
    match changed {
        Some(true) if state.plan.reviews == 0 => {
            finish(state, RunOutcome::Unreviewed, None, Vec::new())
        }
        Some(true) => {
            state.attempt = 1;
            state.phase = Phase::Review {
                step: 0,
                attempt: 1,
            };
            vec![RunAction::SpawnReviewer {
                step: 0,
                attempt: 1,
            }]
        }
        Some(false) => finish(state, RunOutcome::NoChanges, None, Vec::new()),
        None => finish(
            state,
            RunOutcome::NeedsAttention(Attention::ChangeCheckFailed),
            None,
            Vec::new(),
        ),
    }
}

fn review(state: &mut RunState, step: usize, attempt: u8, event: RunEvent) -> Vec<RunAction> {
    match event {
        // Only the review step and attempt the run is at, and only once.
        RunEvent::Spawned { kind, pane }
            if kind == StepKind::Review { step, attempt } && state.review_pane.is_none() =>
        {
            state.review_pane = Some(pane);
            Vec::new()
        }
        // The worktree holds the author's changes, so it is not touched.
        RunEvent::SpawnFailed { kind } if kind == StepKind::Review { step, attempt } => finish(
            state,
            RunOutcome::Failed(FailReason::Spawn(StepKind::Review { step, attempt })),
            None,
            Vec::new(),
        ),
        RunEvent::TurnEnded { pane, end } if state.review_pane == Some(pane) => {
            if end == TurnEnd::Settled {
                state.phase = Phase::ReadingVerdict { step, attempt };
                vec![RunAction::ReadVerdict { step, attempt }]
            } else {
                let attention = Attention::Step {
                    kind: StepKind::Review { step, attempt },
                    end,
                };
                finish(
                    state,
                    RunOutcome::NeedsAttention(attention),
                    None,
                    Vec::new(),
                )
            }
        }
        _ => Vec::new(),
    }
}

fn reading_verdict(
    state: &mut RunState,
    step: usize,
    attempt: u8,
    event: RunEvent,
) -> Vec<RunAction> {
    let RunEvent::VerdictRead(verdict) = event else {
        return Vec::new();
    };
    match verdict {
        // The review pane stays open, and stays recorded, for the person to read.
        Verdict::Missing => finish(
            state,
            RunOutcome::NeedsAttention(Attention::VerdictMissing { step }),
            None,
            Vec::new(),
        ),
        Verdict::Pass => {
            let mut actions = close_review_pane(state);
            if step + 1 < state.plan.reviews {
                state.attempt = 1;
                state.phase = Phase::Review {
                    step: step + 1,
                    attempt: 1,
                };
                actions.push(RunAction::SpawnReviewer {
                    step: step + 1,
                    attempt: 1,
                });
                actions
            } else if state.plan.on_pass == OnPass::DraftPr && state.has_worktree {
                state.phase = Phase::Publishing(PublishStage::Commit);
                actions.push(RunAction::Publish(PublishStage::Commit));
                actions
            } else {
                finish(state, RunOutcome::Passed, None, actions)
            }
        }
        Verdict::Changes => {
            if state.fix_rounds < state.plan.max_fix_rounds {
                // The review pane stays until the fix is known to have been sent.
                state.fix_rounds += 1;
                let round = state.fix_rounds;
                state.fix_sent = false;
                state.phase = Phase::Fixing { step, round };
                vec![RunAction::SendFix {
                    step,
                    attempt,
                    round,
                }]
            } else {
                let task = state
                    .plan
                    .task_on_changes
                    .then_some(RunAction::CreateTask { step, attempt });
                finish(state, RunOutcome::ChangesRequested, task, Vec::new())
            }
        }
    }
}

/// Forget the review pane, and close it unless the run keeps its panes.
fn close_review_pane(state: &mut RunState) -> Vec<RunAction> {
    let pane = state.review_pane.take();
    match pane {
        Some(pane) if !state.plan.keep_panes => vec![RunAction::ClosePane(pane)],
        _ => Vec::new(),
    }
}

fn fixing(state: &mut RunState, step: usize, round: u8, event: RunEvent) -> Vec<RunAction> {
    match event {
        // The app now watches the author's turn, and the review that asked for
        // the fix has done its job.
        RunEvent::FixSent(true) if !state.fix_sent => {
            state.fix_sent = true;
            close_review_pane(state)
        }
        RunEvent::FixSent(false) => finish(
            state,
            RunOutcome::NeedsAttention(Attention::FixNotSent),
            None,
            Vec::new(),
        ),
        // Until the fix has gone in, the author's turn is not about it.
        RunEvent::TurnEnded { pane, end } if state.fix_sent && state.author_pane == Some(pane) => {
            if end == TurnEnd::Settled {
                state.attempt = state.attempt.saturating_add(1);
                let attempt = state.attempt;
                state.phase = Phase::Review { step, attempt };
                vec![RunAction::SpawnReviewer { step, attempt }]
            } else {
                let attention = Attention::Step {
                    kind: StepKind::Fix { round },
                    end,
                };
                finish(
                    state,
                    RunOutcome::NeedsAttention(attention),
                    None,
                    Vec::new(),
                )
            }
        }
        _ => Vec::new(),
    }
}

fn publishing(state: &mut RunState, stage: PublishStage, event: RunEvent) -> Vec<RunAction> {
    let next = match event {
        RunEvent::Published(true) => match stage {
            PublishStage::Commit => Some(PublishStage::Push),
            PublishStage::Push => Some(PublishStage::PullRequest),
            PublishStage::PullRequest => None,
        },
        // The verdict stands; the app records the publishing error itself.
        RunEvent::Published(false) => None,
        _ => return Vec::new(),
    };
    match next {
        Some(next) => {
            state.phase = Phase::Publishing(next);
            vec![RunAction::Publish(next)]
        }
        None => finish(state, RunOutcome::Passed, None, Vec::new()),
    }
}

/// End the run: record the outcome and return `actions`, then what the outcome
/// leaves to clean up, then `task` where one is called for, then
/// [`RunAction::Finish`].
fn finish(
    state: &mut RunState,
    outcome: RunOutcome,
    task: Option<RunAction>,
    mut actions: Vec<RunAction>,
) -> Vec<RunAction> {
    state.phase = Phase::Done;
    state.outcome = Some(outcome);
    let close_panes = !state.plan.keep_panes;
    match outcome {
        RunOutcome::Passed | RunOutcome::Unreviewed | RunOutcome::ChangesRequested => {
            if state.has_worktree {
                actions.push(RunAction::ReleaseWorktree);
            }
            if close_panes {
                actions.extend(state.author_pane.map(RunAction::ClosePane));
                actions.extend(state.review_pane.map(RunAction::ClosePane));
            }
            actions.extend(task);
        }
        RunOutcome::NoChanges => {
            if close_panes {
                if state.has_worktree {
                    actions.push(RunAction::DiscardWorktree);
                } else {
                    actions.extend(state.author_pane.map(RunAction::ClosePane));
                }
            }
        }
        RunOutcome::NeedsAttention(_) | RunOutcome::Failed(_) | RunOutcome::Interrupted(_) => {}
    }
    actions.push(RunAction::Finish(outcome));
    actions
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use uuid::Uuid;

    use super::{RunAction, RunEvent, RunPlan, RunState, step};
    use crate::workflow::run::{
        Attention, DeliveryFailure, FailReason, InterruptReason, LostReason, Phase, PublishStage,
        RunOutcome, StepKind, TurnEnd,
    };
    use crate::workflow::verdict::Verdict;
    use crate::workflow::{MAX_FIX_ROUNDS, OnPass, ReviewStep, StepAgent, Workflow};

    const AUTHOR: Uuid = Uuid::from_u128(1);
    const OTHER: Uuid = Uuid::from_u128(2);

    /// The pane of review `attempt` of review step `step`.
    fn reviewer(step: usize, attempt: u8) -> Uuid {
        Uuid::from_u128(0x100 + (step as u128) * 0x10 + u128::from(attempt))
    }

    fn plan(reviews: usize, max_fix_rounds: u8) -> RunPlan {
        RunPlan {
            reviews,
            max_fix_rounds,
            on_pass: OnPass::Nothing,
            task_on_changes: false,
            keep_panes: false,
        }
    }

    fn settled(pane: Uuid) -> RunEvent {
        RunEvent::TurnEnded {
            pane,
            end: TurnEnd::Settled,
        }
    }

    fn review_kind(step: usize, attempt: u8) -> StepKind {
        StepKind::Review { step, attempt }
    }

    fn finished(outcome: RunOutcome) -> RunAction {
        RunAction::Finish(outcome)
    }

    fn needs_attention(attention: Attention) -> RunOutcome {
        RunOutcome::NeedsAttention(attention)
    }

    /// A run, and every action it has asked for so far.
    struct Run {
        state: RunState,
        asked: Vec<RunAction>,
    }

    impl Run {
        fn new(plan: RunPlan) -> Self {
            Self {
                state: RunState::new(plan),
                asked: Vec::new(),
            }
        }

        fn send(&mut self, event: RunEvent) -> Vec<RunAction> {
            let actions = step(&mut self.state, event);
            self.asked.extend(&actions);
            actions
        }

        /// Start, prepare and spawn the author.
        fn begin(&mut self, worktree: bool) {
            assert_eq!(self.send(RunEvent::Start), [RunAction::Prepare]);
            assert_eq!(
                self.send(RunEvent::Prepared { worktree }),
                [RunAction::SpawnAuthor]
            );
            assert!(
                self.send(RunEvent::Spawned {
                    kind: StepKind::Author,
                    pane: AUTHOR
                })
                .is_empty()
            );
        }

        /// The author settles and its changes are found. Leaves the first
        /// reviewer to be spawned.
        fn author_changed(&mut self) -> Vec<RunAction> {
            assert_eq!(
                self.send(settled(AUTHOR)),
                [RunAction::CheckChanges],
                "author settles"
            );
            self.send(RunEvent::ChangesChecked(Some(true)))
        }

        fn spawn_reviewer(&mut self, step: usize, attempt: u8) {
            let actions = self.send(RunEvent::Spawned {
                kind: review_kind(step, attempt),
                pane: reviewer(step, attempt),
            });
            assert!(actions.is_empty());
        }

        /// The reviewer of `step` and `attempt` settles and `verdict` is read.
        fn review(&mut self, step: usize, attempt: u8, verdict: Verdict) -> Vec<RunAction> {
            assert_eq!(
                self.send(settled(reviewer(step, attempt))),
                [RunAction::ReadVerdict { step, attempt }]
            );
            self.send(RunEvent::VerdictRead(verdict))
        }

        /// Start, author, change check and the first reviewer's spawn.
        fn reach_first_review(&mut self, worktree: bool) {
            self.begin(worktree);
            assert_eq!(
                self.author_changed(),
                [RunAction::SpawnReviewer {
                    step: 0,
                    attempt: 1
                }]
            );
            self.spawn_reviewer(0, 1);
        }

        /// A review of `step`'s `attempt` asks for changes, within budget, and
        /// the fix is sent, which lets the review pane go.
        fn fix(&mut self, step: usize, attempt: u8) {
            let actions = self.review(step, attempt, Verdict::Changes);
            assert!(
                actions
                    .iter()
                    .any(|a| matches!(a, RunAction::SendFix { .. })),
                "{actions:?}"
            );
            let sent = self.send(RunEvent::FixSent(true));
            if self.state.plan.keep_panes {
                assert!(sent.is_empty());
            } else {
                assert_eq!(sent, [RunAction::ClosePane(reviewer(step, attempt))]);
            }
        }
    }

    #[test]
    fn a_new_run_has_not_started() {
        let state = RunState::new(plan(2, 3));
        assert_eq!(state.plan, plan(2, 3));
        assert_eq!(state.phase, Phase::Preparing);
        assert_eq!(state.author_pane, None);
        assert_eq!(state.review_pane, None);
        assert!(!state.has_worktree);
        assert_eq!(state.attempt, 0);
        assert_eq!(state.fix_rounds, 0);
        assert!(!state.fix_sent);
        assert_eq!(state.outcome, None);
    }

    #[test]
    fn the_plan_of_a_workflow_clamps_the_fix_rounds() {
        let mut workflow = Workflow::new("Nightly", Uuid::from_u128(9));
        for index in 0..2 {
            workflow.reviews.push(ReviewStep {
                id: Uuid::from_u128(index),
                name: format!("Review {index}"),
                agent: StepAgent::default(),
                prompt: "Look.".to_string(),
            });
        }
        workflow.on_pass = OnPass::DraftPr;
        workflow.task_on_changes = true;
        workflow.keep_panes = true;

        workflow.max_fix_rounds = 99;
        assert_eq!(
            RunPlan::of(&workflow),
            RunPlan {
                reviews: 2,
                max_fix_rounds: MAX_FIX_ROUNDS,
                on_pass: OnPass::DraftPr,
                task_on_changes: true,
                keep_panes: true,
            }
        );
        workflow.max_fix_rounds = 2;
        assert_eq!(RunPlan::of(&workflow).max_fix_rounds, 2);
        workflow.max_fix_rounds = MAX_FIX_ROUNDS;
        assert_eq!(RunPlan::of(&workflow).max_fix_rounds, MAX_FIX_ROUNDS);

        let bare = Workflow::new("Bare", Uuid::from_u128(9));
        assert_eq!(
            RunPlan::of(&bare),
            RunPlan {
                reviews: 0,
                max_fix_rounds: 0,
                on_pass: OnPass::Nothing,
                task_on_changes: false,
                keep_panes: false,
            }
        );
    }

    #[test]
    fn the_happy_path_with_one_review_step() {
        let mut run = Run::new(plan(1, 0));
        assert_eq!(run.send(RunEvent::Start), [RunAction::Prepare]);
        assert_eq!(run.state.phase, Phase::Preparing);

        assert_eq!(
            run.send(RunEvent::Prepared { worktree: true }),
            [RunAction::SpawnAuthor]
        );
        assert_eq!(run.state.phase, Phase::Author);
        assert!(run.state.has_worktree);

        assert!(
            run.send(RunEvent::Spawned {
                kind: StepKind::Author,
                pane: AUTHOR
            })
            .is_empty()
        );
        assert_eq!(run.state.author_pane, Some(AUTHOR));
        assert_eq!(run.state.phase, Phase::Author);

        assert_eq!(run.send(settled(AUTHOR)), [RunAction::CheckChanges]);
        assert_eq!(run.state.phase, Phase::CheckingChanges);

        assert_eq!(
            run.send(RunEvent::ChangesChecked(Some(true))),
            [RunAction::SpawnReviewer {
                step: 0,
                attempt: 1
            }]
        );
        assert_eq!(
            run.state.phase,
            Phase::Review {
                step: 0,
                attempt: 1
            }
        );
        assert_eq!(run.state.attempt, 1);

        run.spawn_reviewer(0, 1);
        assert_eq!(run.state.review_pane, Some(reviewer(0, 1)));

        assert_eq!(
            run.send(settled(reviewer(0, 1))),
            [RunAction::ReadVerdict {
                step: 0,
                attempt: 1
            }]
        );
        assert_eq!(
            run.state.phase,
            Phase::ReadingVerdict {
                step: 0,
                attempt: 1
            }
        );

        assert_eq!(
            run.send(RunEvent::VerdictRead(Verdict::Pass)),
            [
                RunAction::ClosePane(reviewer(0, 1)),
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
        assert_eq!(run.state.phase, Phase::Done);
        assert_eq!(run.state.outcome, Some(RunOutcome::Passed));
        assert_eq!(run.state.review_pane, None);
        assert_eq!(run.state.fix_rounds, 0);
    }

    #[test]
    fn a_run_in_place_has_no_worktree_to_release() {
        let mut run = Run::new(plan(1, 0));
        run.reach_first_review(false);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 1)),
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
    }

    #[test]
    fn two_review_steps_run_one_after_the_other() {
        let mut run = Run::new(plan(2, 0));
        run.reach_first_review(true);

        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 1)),
                RunAction::SpawnReviewer {
                    step: 1,
                    attempt: 1
                },
            ]
        );
        assert_eq!(
            run.state.phase,
            Phase::Review {
                step: 1,
                attempt: 1
            }
        );
        assert_eq!(run.state.attempt, 1);
        assert_eq!(run.state.review_pane, None);
        assert_eq!(run.state.outcome, None);

        run.spawn_reviewer(1, 1);
        assert_eq!(
            run.review(1, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(1, 1)),
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
    }

    #[test]
    fn changes_with_no_review_steps_are_unreviewed() {
        let mut run = Run::new(plan(0, 0));
        run.begin(true);
        assert_eq!(run.send(settled(AUTHOR)), [RunAction::CheckChanges]);
        assert_eq!(
            run.send(RunEvent::ChangesChecked(Some(true))),
            [
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Unreviewed),
            ]
        );
        assert_eq!(run.state.phase, Phase::Done);
        assert_eq!(run.state.outcome, Some(RunOutcome::Unreviewed));
    }

    #[test]
    fn unreviewed_in_place_closes_the_author_without_a_worktree_action() {
        let mut run = Run::new(plan(0, 0));
        run.begin(false);
        run.send(settled(AUTHOR));
        assert_eq!(
            run.send(RunEvent::ChangesChecked(Some(true))),
            [
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Unreviewed)
            ]
        );
    }

    fn no_changes(plan: RunPlan, worktree: bool) -> Vec<RunAction> {
        let mut run = Run::new(plan);
        run.begin(worktree);
        run.send(settled(AUTHOR));
        let actions = run.send(RunEvent::ChangesChecked(Some(false)));
        assert_eq!(run.state.phase, Phase::Done);
        assert_eq!(run.state.outcome, Some(RunOutcome::NoChanges));
        actions
    }

    #[test]
    fn no_changes_in_a_worktree_discards_it() {
        assert_eq!(
            no_changes(plan(1, 0), true),
            [RunAction::DiscardWorktree, finished(RunOutcome::NoChanges)]
        );
    }

    #[test]
    fn no_changes_in_place_closes_the_author() {
        assert_eq!(
            no_changes(plan(1, 0), false),
            [
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::NoChanges)
            ]
        );
    }

    #[test]
    fn no_changes_with_keep_panes_closes_and_discards_nothing() {
        let kept = RunPlan {
            keep_panes: true,
            ..plan(1, 0)
        };
        for worktree in [true, false] {
            assert_eq!(
                no_changes(kept, worktree),
                [finished(RunOutcome::NoChanges)],
                "worktree {worktree}"
            );
        }
    }

    #[test]
    fn changes_then_a_fix_then_a_pass() {
        let mut run = Run::new(plan(1, 2));
        run.reach_first_review(true);
        assert_eq!(run.state.attempt, 1);
        assert_eq!(run.state.fix_rounds, 0);

        // The review pane stays until the fix is known to have gone in.
        assert_eq!(
            run.review(0, 1, Verdict::Changes),
            [RunAction::SendFix {
                step: 0,
                attempt: 1,
                round: 1
            }]
        );
        assert_eq!(run.state.phase, Phase::Fixing { step: 0, round: 1 });
        assert_eq!(run.state.fix_rounds, 1);
        assert_eq!(run.state.attempt, 1);
        assert_eq!(run.state.review_pane, Some(reviewer(0, 1)));
        assert!(!run.state.fix_sent);
        assert_eq!(run.state.outcome, None);

        assert_eq!(
            run.send(RunEvent::FixSent(true)),
            [RunAction::ClosePane(reviewer(0, 1))]
        );
        assert_eq!(run.state.phase, Phase::Fixing { step: 0, round: 1 });
        assert_eq!(run.state.review_pane, None);
        assert!(run.state.fix_sent);

        assert_eq!(
            run.send(settled(AUTHOR)),
            [RunAction::SpawnReviewer {
                step: 0,
                attempt: 2
            }]
        );
        assert_eq!(
            run.state.phase,
            Phase::Review {
                step: 0,
                attempt: 2
            }
        );
        assert_eq!(run.state.attempt, 2);
        assert_eq!(run.state.fix_rounds, 1);

        run.spawn_reviewer(0, 2);
        assert_eq!(
            run.review(0, 2, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 2)),
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
        assert_eq!(run.state.fix_rounds, 1);
    }

    #[test]
    fn the_fix_budget_is_for_the_whole_run() {
        let mut run = Run::new(plan(2, 1));
        run.reach_first_review(true);

        // Step 0 uses the only round.
        run.fix(0, 1);
        assert_eq!(run.send(settled(AUTHOR)).len(), 1);
        run.spawn_reviewer(0, 2);
        assert_eq!(
            run.review(0, 2, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 2)),
                RunAction::SpawnReviewer {
                    step: 1,
                    attempt: 1
                },
            ]
        );
        assert_eq!(run.state.attempt, 1);
        assert_eq!(run.state.fix_rounds, 1);

        // Step 1 has none left.
        run.spawn_reviewer(1, 1);
        assert_eq!(
            run.review(1, 1, Verdict::Changes),
            [
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                RunAction::ClosePane(reviewer(1, 1)),
                finished(RunOutcome::ChangesRequested),
            ]
        );
        assert_eq!(run.state.outcome, Some(RunOutcome::ChangesRequested));
        assert_eq!(run.state.fix_rounds, 1);
    }

    #[test]
    fn every_round_of_the_budget_can_be_spent() {
        let mut run = Run::new(plan(1, 3));
        run.reach_first_review(true);
        for round in 1..=3u8 {
            let actions = run.review(0, round, Verdict::Changes);
            assert_eq!(
                actions,
                [RunAction::SendFix {
                    step: 0,
                    attempt: round,
                    round
                }]
            );
            assert_eq!(
                run.send(RunEvent::FixSent(true)),
                [RunAction::ClosePane(reviewer(0, round))]
            );
            run.send(settled(AUTHOR));
            run.spawn_reviewer(0, round + 1);
            assert_eq!(run.state.attempt, round + 1);
            assert_eq!(run.state.fix_rounds, round);
        }
        assert_eq!(
            run.review(0, 4, Verdict::Changes),
            [
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                RunAction::ClosePane(reviewer(0, 4)),
                finished(RunOutcome::ChangesRequested),
            ]
        );
    }

    #[test]
    fn changes_with_the_budget_spent_files_a_task_only_when_asked() {
        for task_on_changes in [false, true] {
            let mut run = Run::new(RunPlan {
                task_on_changes,
                ..plan(1, 1)
            });
            run.reach_first_review(true);
            run.fix(0, 1);
            run.send(settled(AUTHOR));
            run.spawn_reviewer(0, 2);
            let mut expected = vec![
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                RunAction::ClosePane(reviewer(0, 2)),
            ];
            if task_on_changes {
                expected.push(RunAction::CreateTask {
                    step: 0,
                    attempt: 2,
                });
            }
            expected.push(finished(RunOutcome::ChangesRequested));
            assert_eq!(
                run.review(0, 2, Verdict::Changes),
                expected,
                "task_on_changes {task_on_changes}"
            );
        }
    }

    #[test]
    fn no_fix_rounds_goes_straight_to_changes_requested() {
        for task_on_changes in [false, true] {
            let mut run = Run::new(RunPlan {
                task_on_changes,
                ..plan(1, 0)
            });
            run.reach_first_review(true);
            let mut expected = vec![
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                RunAction::ClosePane(reviewer(0, 1)),
            ];
            if task_on_changes {
                expected.push(RunAction::CreateTask {
                    step: 0,
                    attempt: 1,
                });
            }
            expected.push(finished(RunOutcome::ChangesRequested));
            assert_eq!(run.review(0, 1, Verdict::Changes), expected);
            assert_eq!(run.state.fix_rounds, 0);
            assert_eq!(run.state.phase, Phase::Done);
        }
    }

    #[test]
    fn a_missing_verdict_never_passes_and_leaves_the_review_pane_open() {
        for (reviews, step) in [(1, 0), (2, 1)] {
            let mut run = Run::new(plan(reviews, 3));
            run.reach_first_review(true);
            if step == 1 {
                run.review(0, 1, Verdict::Pass);
                run.spawn_reviewer(1, 1);
            }
            let actions = run.review(step, 1, Verdict::Missing);
            let outcome = needs_attention(Attention::VerdictMissing { step });
            assert_eq!(actions, [finished(outcome)]);
            assert_eq!(run.state.outcome, Some(outcome));
            assert_eq!(run.state.phase, Phase::Done);
            assert_eq!(run.state.review_pane, Some(reviewer(step, 1)));
            assert_eq!(run.state.fix_rounds, 0);
            assert!(
                !run.asked
                    .iter()
                    .any(|a| matches!(a, RunAction::ClosePane(p) if *p == reviewer(step, 1)))
            );
        }
    }

    /// Every way a turn can end other than settling.
    fn unsettled_ends() -> Vec<TurnEnd> {
        vec![
            TurnEnd::NotDelivered(DeliveryFailure::NotReady),
            TurnEnd::NotDelivered(DeliveryFailure::Busy),
            TurnEnd::TimedOut,
            TurnEnd::Lost(LostReason::Closed),
            TurnEnd::Lost(LostReason::Relaunched),
            TurnEnd::Lost(LostReason::ConversationSwitched),
            TurnEnd::Lost(LostReason::NeverStarted),
            TurnEnd::Exited,
        ]
    }

    #[test]
    fn an_unsettled_author_turn_needs_attention() {
        for end in unsettled_ends() {
            let mut run = Run::new(plan(1, 1));
            run.begin(true);
            let outcome = needs_attention(Attention::Step {
                kind: StepKind::Author,
                end,
            });
            assert_eq!(
                run.send(RunEvent::TurnEnded { pane: AUTHOR, end }),
                [finished(outcome)]
            );
            assert_eq!(run.state.outcome, Some(outcome));
            assert_eq!(run.state.phase, Phase::Done);
            assert_eq!(run.state.author_pane, Some(AUTHOR));
        }
    }

    #[test]
    fn an_unsettled_review_turn_needs_attention() {
        for end in unsettled_ends() {
            let mut run = Run::new(plan(2, 1));
            run.reach_first_review(true);
            run.fix(0, 1);
            run.send(settled(AUTHOR));
            run.spawn_reviewer(0, 2);
            let outcome = needs_attention(Attention::Step {
                kind: review_kind(0, 2),
                end,
            });
            assert_eq!(
                run.send(RunEvent::TurnEnded {
                    pane: reviewer(0, 2),
                    end
                }),
                [finished(outcome)]
            );
            assert_eq!(run.state.outcome, Some(outcome));
            assert_eq!(run.state.review_pane, Some(reviewer(0, 2)));
        }
    }

    #[test]
    fn an_unsettled_review_turn_of_a_later_step_names_that_step() {
        let mut run = Run::new(plan(2, 0));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Pass);
        run.spawn_reviewer(1, 1);
        let end = TurnEnd::TimedOut;
        let outcome = needs_attention(Attention::Step {
            kind: review_kind(1, 1),
            end,
        });
        assert_eq!(
            run.send(RunEvent::TurnEnded {
                pane: reviewer(1, 1),
                end
            }),
            [finished(outcome)]
        );
    }

    #[test]
    fn an_unsettled_fix_turn_needs_attention() {
        for end in unsettled_ends() {
            let mut run = Run::new(plan(1, 2));
            run.reach_first_review(true);
            run.fix(0, 1);
            let outcome = needs_attention(Attention::Step {
                kind: StepKind::Fix { round: 1 },
                end,
            });
            assert_eq!(
                run.send(RunEvent::TurnEnded { pane: AUTHOR, end }),
                [finished(outcome)]
            );
            assert_eq!(run.state.outcome, Some(outcome));
            assert_eq!(run.state.fix_rounds, 1);
        }
    }

    #[test]
    fn an_unsettled_second_fix_turn_names_its_round() {
        let mut run = Run::new(plan(1, 2));
        run.reach_first_review(true);
        run.fix(0, 1);
        run.send(settled(AUTHOR));
        run.spawn_reviewer(0, 2);
        run.fix(0, 2);
        let end = TurnEnd::Exited;
        let outcome = needs_attention(Attention::Step {
            kind: StepKind::Fix { round: 2 },
            end,
        });
        assert_eq!(
            run.send(RunEvent::TurnEnded { pane: AUTHOR, end }),
            [finished(outcome)]
        );
    }

    #[test]
    fn a_failed_change_check_needs_attention_and_keeps_the_worktree() {
        let mut run = Run::new(plan(1, 1));
        run.begin(true);
        run.send(settled(AUTHOR));
        let outcome = needs_attention(Attention::ChangeCheckFailed);
        assert_eq!(
            run.send(RunEvent::ChangesChecked(None)),
            [finished(outcome)]
        );
        assert_eq!(run.state.outcome, Some(outcome));
    }

    #[test]
    fn a_fix_that_could_not_be_sent_needs_attention_and_closes_nothing() {
        let mut run = Run::new(plan(1, 1));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Changes);
        let outcome = needs_attention(Attention::FixNotSent);
        assert_eq!(run.send(RunEvent::FixSent(false)), [finished(outcome)]);
        assert_eq!(run.state.outcome, Some(outcome));
        assert_eq!(run.state.phase, Phase::Done);
        assert_eq!(run.state.fix_rounds, 1);
        // The review that asked for the fix is still there to be read.
        assert_eq!(run.state.review_pane, Some(reviewer(0, 1)));
        assert!(!closes_a_pane(&run.asked), "{:?}", run.asked);
    }

    #[test]
    fn a_fix_that_was_sent_lets_the_review_pane_go() {
        let mut run = Run::new(plan(1, 1));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Changes);
        assert_eq!(
            run.send(RunEvent::FixSent(true)),
            [RunAction::ClosePane(reviewer(0, 1))]
        );
        assert_eq!(run.state.review_pane, None);
        assert!(run.state.fix_sent);
        assert_eq!(run.state.phase, Phase::Fixing { step: 0, round: 1 });
        assert_eq!(run.state.outcome, None);
    }

    #[test]
    fn a_fix_that_was_sent_with_keep_panes_closes_nothing_but_forgets_the_pane() {
        let mut run = Run::new(RunPlan {
            keep_panes: true,
            ..plan(1, 1)
        });
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Changes);
        assert_eq!(run.state.review_pane, Some(reviewer(0, 1)));
        assert!(run.send(RunEvent::FixSent(true)).is_empty());
        assert_eq!(run.state.review_pane, None);
        assert!(run.state.fix_sent);
        assert_eq!(run.state.phase, Phase::Fixing { step: 0, round: 1 });
    }

    #[test]
    fn a_second_report_that_the_fix_was_sent_is_ignored() {
        let mut run = Run::new(plan(1, 1));
        run.reach_first_review(true);
        run.fix(0, 1);
        assert_ignored(
            &run.state,
            RunEvent::FixSent(true),
            "after the fix was sent",
        );
        // Even with a pane to close, which a real run no longer has by then.
        let mut with_pane = run.state.clone();
        with_pane.review_pane = Some(OTHER);
        assert_ignored(
            &with_pane,
            RunEvent::FixSent(true),
            "after the fix was sent, with a pane",
        );
    }

    #[test]
    fn a_turn_ending_before_the_fix_is_sent_is_ignored() {
        let mut run = Run::new(plan(1, 1));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Changes);
        assert!(!run.state.fix_sent);
        for end in unsettled_ends().into_iter().chain([TurnEnd::Settled]) {
            assert_ignored(
                &run.state,
                RunEvent::TurnEnded { pane: AUTHOR, end },
                "before the fix was sent",
            );
        }

        // The same event is acted on once the fix has gone in.
        run.send(RunEvent::FixSent(true));
        assert_eq!(
            run.send(settled(AUTHOR)),
            [RunAction::SpawnReviewer {
                step: 0,
                attempt: 2
            }]
        );
    }

    #[test]
    fn an_unsettled_turn_is_also_ignored_before_the_fix_is_sent_and_acted_on_after() {
        let mut run = Run::new(plan(1, 1));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Changes);
        let end = TurnEnd::TimedOut;
        assert_ignored(
            &run.state,
            RunEvent::TurnEnded { pane: AUTHOR, end },
            "before the fix was sent",
        );
        run.send(RunEvent::FixSent(true));
        let outcome = needs_attention(Attention::Step {
            kind: StepKind::Fix { round: 1 },
            end,
        });
        assert_eq!(
            run.send(RunEvent::TurnEnded { pane: AUTHOR, end }),
            [finished(outcome)]
        );
    }

    #[test]
    fn a_second_fix_round_starts_with_the_fix_unsent() {
        let mut run = Run::new(plan(1, 2));
        run.reach_first_review(true);
        run.fix(0, 1);
        assert!(run.state.fix_sent);
        run.send(settled(AUTHOR));
        run.spawn_reviewer(0, 2);

        assert_eq!(
            run.review(0, 2, Verdict::Changes),
            [RunAction::SendFix {
                step: 0,
                attempt: 2,
                round: 2
            }]
        );
        assert_eq!(run.state.phase, Phase::Fixing { step: 0, round: 2 });
        assert!(!run.state.fix_sent);
        // The author's turn from the first round does not count for this one.
        assert_ignored(&run.state, settled(AUTHOR), "second round, not sent");
        assert_eq!(
            run.send(RunEvent::FixSent(true)),
            [RunAction::ClosePane(reviewer(0, 2))]
        );
        assert!(run.state.fix_sent);
        assert_eq!(
            run.send(settled(AUTHOR)),
            [RunAction::SpawnReviewer {
                step: 0,
                attempt: 3
            }]
        );
    }

    #[test]
    fn a_second_spawn_does_not_replace_a_recorded_pane() {
        let mut run = Run::new(plan(1, 1));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        let spawned = |pane| RunEvent::Spawned {
            kind: StepKind::Author,
            pane,
        };
        run.send(spawned(AUTHOR));
        assert_ignored(&run.state, spawned(OTHER), "author recorded");
        assert_ignored(&run.state, spawned(AUTHOR), "author recorded");
        assert_eq!(run.state.author_pane, Some(AUTHOR));

        run.send(settled(AUTHOR));
        run.send(RunEvent::ChangesChecked(Some(true)));
        run.spawn_reviewer(0, 1);
        let respawned = RunEvent::Spawned {
            kind: review_kind(0, 1),
            pane: OTHER,
        };
        assert_ignored(&run.state, respawned, "reviewer recorded");
        assert_eq!(run.state.review_pane, Some(reviewer(0, 1)));
        // The pane that was recorded is still the one the run waits on.
        assert_eq!(
            run.send(settled(reviewer(0, 1))),
            [RunAction::ReadVerdict {
                step: 0,
                attempt: 1
            }]
        );
    }

    #[test]
    fn a_spawn_for_another_review_step_or_attempt_is_ignored() {
        let mut run = Run::new(plan(2, 1));
        run.reach_first_review(true);
        run.fix(0, 1);
        run.send(settled(AUTHOR));
        // The run is at step 0, attempt 2, and has no review pane yet.
        assert_eq!(
            run.state.phase,
            Phase::Review {
                step: 0,
                attempt: 2
            }
        );
        assert_eq!(run.state.review_pane, None);
        for (step, attempt) in [(0, 1), (0, 3), (1, 1), (1, 2)] {
            let kind = review_kind(step, attempt);
            assert_ignored(
                &run.state,
                RunEvent::Spawned { kind, pane: OTHER },
                "another step or attempt",
            );
            assert_ignored(
                &run.state,
                RunEvent::SpawnFailed { kind },
                "another step or attempt",
            );
        }

        // The right one still applies.
        run.spawn_reviewer(0, 2);
        assert_eq!(run.state.review_pane, Some(reviewer(0, 2)));
    }

    #[test]
    fn a_spawn_failure_for_the_review_the_run_is_at_still_fails_it() {
        let mut run = Run::new(plan(2, 1));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Pass);
        let outcome = RunOutcome::Failed(FailReason::Spawn(review_kind(1, 1)));
        assert_eq!(
            run.send(RunEvent::SpawnFailed {
                kind: review_kind(1, 1)
            }),
            [finished(outcome)]
        );
    }

    fn draft_pr(reviews: usize) -> RunPlan {
        RunPlan {
            on_pass: OnPass::DraftPr,
            ..plan(reviews, 0)
        }
    }

    #[test]
    fn a_pass_publishes_in_three_stages() {
        let mut run = Run::new(draft_pr(1));
        run.reach_first_review(true);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 1)),
                RunAction::Publish(PublishStage::Commit),
            ]
        );
        assert_eq!(run.state.phase, Phase::Publishing(PublishStage::Commit));
        assert_eq!(run.state.outcome, None);

        assert_eq!(
            run.send(RunEvent::Published(true)),
            [RunAction::Publish(PublishStage::Push)]
        );
        assert_eq!(run.state.phase, Phase::Publishing(PublishStage::Push));
        assert_eq!(
            run.send(RunEvent::Published(true)),
            [RunAction::Publish(PublishStage::PullRequest)]
        );
        assert_eq!(
            run.state.phase,
            Phase::Publishing(PublishStage::PullRequest)
        );
        assert_eq!(
            run.send(RunEvent::Published(true)),
            [
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
        assert_eq!(run.state.phase, Phase::Done);
        assert_eq!(run.state.outcome, Some(RunOutcome::Passed));
    }

    #[test]
    fn a_pass_publishes_only_after_the_last_review_step() {
        let mut run = Run::new(draft_pr(2));
        run.reach_first_review(true);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 1)),
                RunAction::SpawnReviewer {
                    step: 1,
                    attempt: 1
                },
            ]
        );
        run.spawn_reviewer(1, 1);
        assert_eq!(
            run.review(1, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(1, 1)),
                RunAction::Publish(PublishStage::Commit),
            ]
        );
    }

    #[test]
    fn a_publishing_failure_at_any_stage_still_passes() {
        for stage in 0..3 {
            let mut run = Run::new(draft_pr(1));
            run.reach_first_review(true);
            run.review(0, 1, Verdict::Pass);
            for _ in 0..stage {
                assert_eq!(run.send(RunEvent::Published(true)).len(), 1);
            }
            assert_eq!(
                run.send(RunEvent::Published(false)),
                [
                    RunAction::ReleaseWorktree,
                    RunAction::ClosePane(AUTHOR),
                    finished(RunOutcome::Passed),
                ],
                "failed at stage {stage}"
            );
            assert_eq!(run.state.phase, Phase::Done);
            assert_eq!(run.state.outcome, Some(RunOutcome::Passed));
        }
    }

    #[test]
    fn a_draft_pr_in_place_does_not_publish() {
        let mut run = Run::new(draft_pr(1));
        run.reach_first_review(false);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [
                RunAction::ClosePane(reviewer(0, 1)),
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
        assert!(!run.asked.iter().any(|a| matches!(a, RunAction::Publish(_))));
    }

    #[test]
    fn a_failed_prepare_fails_the_run() {
        let mut run = Run::new(plan(1, 1));
        assert_eq!(run.send(RunEvent::Start), [RunAction::Prepare]);
        let outcome = RunOutcome::Failed(FailReason::Prepare);
        assert_eq!(run.send(RunEvent::PrepareFailed), [finished(outcome)]);
        assert_eq!(run.state.phase, Phase::Done);
        assert_eq!(run.state.outcome, Some(outcome));
    }

    #[test]
    fn a_failed_author_spawn_discards_the_worktree_it_never_used() {
        let mut run = Run::new(plan(1, 1));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        let outcome = RunOutcome::Failed(FailReason::Spawn(StepKind::Author));
        assert_eq!(
            run.send(RunEvent::SpawnFailed {
                kind: StepKind::Author
            }),
            [RunAction::DiscardWorktree, finished(outcome)]
        );
        assert_eq!(run.state.outcome, Some(outcome));
    }

    #[test]
    fn a_failed_author_spawn_in_place_discards_nothing() {
        let mut run = Run::new(plan(1, 1));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: false });
        let outcome = RunOutcome::Failed(FailReason::Spawn(StepKind::Author));
        assert_eq!(
            run.send(RunEvent::SpawnFailed {
                kind: StepKind::Author
            }),
            [finished(outcome)]
        );
    }

    #[test]
    fn a_failed_author_spawn_discards_even_with_keep_panes() {
        let mut run = Run::new(RunPlan {
            keep_panes: true,
            ..plan(1, 1)
        });
        run.send(RunEvent::Prepared { worktree: true });
        let outcome = RunOutcome::Failed(FailReason::Spawn(StepKind::Author));
        assert_eq!(
            run.send(RunEvent::SpawnFailed {
                kind: StepKind::Author
            }),
            [RunAction::DiscardWorktree, finished(outcome)]
        );
    }

    #[test]
    fn a_failed_review_spawn_keeps_the_worktree() {
        let mut run = Run::new(plan(1, 1));
        run.begin(true);
        assert_eq!(
            run.author_changed(),
            [RunAction::SpawnReviewer {
                step: 0,
                attempt: 1
            }]
        );
        let outcome = RunOutcome::Failed(FailReason::Spawn(review_kind(0, 1)));
        assert_eq!(
            run.send(RunEvent::SpawnFailed {
                kind: review_kind(0, 1)
            }),
            [finished(outcome)]
        );
        assert_eq!(run.state.outcome, Some(outcome));
    }

    #[test]
    fn a_failed_review_spawn_names_the_step_and_attempt_the_run_is_at() {
        let mut run = Run::new(plan(1, 1));
        run.reach_first_review(true);
        run.fix(0, 1);
        run.send(settled(AUTHOR));
        let outcome = RunOutcome::Failed(FailReason::Spawn(review_kind(0, 2)));
        assert_eq!(
            run.send(RunEvent::SpawnFailed {
                kind: review_kind(0, 2)
            }),
            [finished(outcome)]
        );
    }

    #[test]
    fn keep_panes_forgets_the_review_pane_without_closing_it() {
        let kept = RunPlan {
            keep_panes: true,
            ..plan(2, 1)
        };
        let mut run = Run::new(kept);
        run.reach_first_review(true);
        assert_eq!(
            run.review(0, 1, Verdict::Changes),
            [RunAction::SendFix {
                step: 0,
                attempt: 1,
                round: 1
            }]
        );
        assert_eq!(run.state.review_pane, Some(reviewer(0, 1)));
        assert!(run.send(RunEvent::FixSent(true)).is_empty());
        assert_eq!(run.state.review_pane, None);
        run.send(settled(AUTHOR));
        run.spawn_reviewer(0, 2);
        assert_eq!(
            run.review(0, 2, Verdict::Pass),
            [RunAction::SpawnReviewer {
                step: 1,
                attempt: 1
            }]
        );
        assert_eq!(run.state.review_pane, None);
    }

    /// A way a run can go, as the events its app saw.
    struct Scenario {
        name: &'static str,
        plan: RunPlan,
        events: Vec<RunEvent>,
        outcome: RunOutcome,
        /// Whether, without `keep_panes`, it closes a pane.
        closes_panes: bool,
    }

    fn author_spawned(worktree: bool) -> Vec<RunEvent> {
        vec![
            RunEvent::Start,
            RunEvent::Prepared { worktree },
            RunEvent::Spawned {
                kind: StepKind::Author,
                pane: AUTHOR,
            },
        ]
    }

    /// Up to the change check, with the author settled.
    fn author_settled(worktree: bool) -> Vec<RunEvent> {
        then(author_spawned(worktree), [settled(AUTHOR)])
    }

    /// Up to the first review's verdict being read.
    fn first_review_settled(worktree: bool) -> Vec<RunEvent> {
        then(
            author_settled(worktree),
            [
                RunEvent::ChangesChecked(Some(true)),
                RunEvent::Spawned {
                    kind: review_kind(0, 1),
                    pane: reviewer(0, 1),
                },
                settled(reviewer(0, 1)),
            ],
        )
    }

    fn then(mut events: Vec<RunEvent>, more: impl IntoIterator<Item = RunEvent>) -> Vec<RunEvent> {
        events.extend(more);
        events
    }

    fn scenarios() -> Vec<Scenario> {
        let second_review = [
            RunEvent::Spawned {
                kind: review_kind(0, 2),
                pane: reviewer(0, 2),
            },
            settled(reviewer(0, 2)),
        ];
        let passed_after_a_fix = then(
            first_review_settled(true),
            [
                RunEvent::VerdictRead(Verdict::Changes),
                RunEvent::FixSent(true),
                settled(AUTHOR),
            ],
        );
        let passed_after_a_fix = then(
            then(passed_after_a_fix, second_review),
            [
                RunEvent::VerdictRead(Verdict::Pass),
                RunEvent::Published(true),
                RunEvent::Published(true),
                RunEvent::Published(true),
            ],
        );
        vec![
            Scenario {
                name: "passed after a fix and published",
                plan: RunPlan {
                    on_pass: OnPass::DraftPr,
                    ..plan(1, 1)
                },
                events: passed_after_a_fix,
                outcome: RunOutcome::Passed,
                closes_panes: true,
            },
            Scenario {
                name: "two reviews passed",
                plan: plan(2, 0),
                events: then(
                    first_review_settled(true),
                    [
                        RunEvent::VerdictRead(Verdict::Pass),
                        RunEvent::Spawned {
                            kind: review_kind(1, 1),
                            pane: reviewer(1, 1),
                        },
                        settled(reviewer(1, 1)),
                        RunEvent::VerdictRead(Verdict::Pass),
                    ],
                ),
                outcome: RunOutcome::Passed,
                closes_panes: true,
            },
            Scenario {
                name: "changes requested",
                plan: RunPlan {
                    task_on_changes: true,
                    ..plan(1, 0)
                },
                events: then(
                    first_review_settled(true),
                    [RunEvent::VerdictRead(Verdict::Changes)],
                ),
                outcome: RunOutcome::ChangesRequested,
                closes_panes: true,
            },
            Scenario {
                name: "unreviewed",
                plan: plan(0, 0),
                events: then(author_settled(true), [RunEvent::ChangesChecked(Some(true))]),
                outcome: RunOutcome::Unreviewed,
                closes_panes: true,
            },
            Scenario {
                name: "no changes",
                plan: plan(1, 0),
                events: then(
                    author_settled(true),
                    [RunEvent::ChangesChecked(Some(false))],
                ),
                outcome: RunOutcome::NoChanges,
                closes_panes: false,
            },
            Scenario {
                name: "no changes in place",
                plan: plan(1, 0),
                events: then(
                    author_settled(false),
                    [RunEvent::ChangesChecked(Some(false))],
                ),
                outcome: RunOutcome::NoChanges,
                closes_panes: true,
            },
            Scenario {
                name: "change check failed",
                plan: plan(1, 0),
                events: then(author_settled(true), [RunEvent::ChangesChecked(None)]),
                outcome: needs_attention(Attention::ChangeCheckFailed),
                closes_panes: false,
            },
            Scenario {
                name: "author timed out",
                plan: plan(1, 0),
                events: then(
                    author_spawned(true),
                    [RunEvent::TurnEnded {
                        pane: AUTHOR,
                        end: TurnEnd::TimedOut,
                    }],
                ),
                outcome: needs_attention(Attention::Step {
                    kind: StepKind::Author,
                    end: TurnEnd::TimedOut,
                }),
                closes_panes: false,
            },
            Scenario {
                name: "verdict missing",
                plan: plan(1, 1),
                events: then(
                    first_review_settled(true),
                    [RunEvent::VerdictRead(Verdict::Missing)],
                ),
                outcome: needs_attention(Attention::VerdictMissing { step: 0 }),
                closes_panes: false,
            },
            Scenario {
                name: "fix not sent",
                plan: plan(1, 1),
                events: then(
                    first_review_settled(true),
                    [
                        RunEvent::VerdictRead(Verdict::Changes),
                        RunEvent::FixSent(false),
                    ],
                ),
                outcome: needs_attention(Attention::FixNotSent),
                closes_panes: false,
            },
            Scenario {
                name: "passed after two fixes",
                plan: plan(1, 2),
                events: then(
                    first_review_settled(true),
                    [
                        RunEvent::VerdictRead(Verdict::Changes),
                        RunEvent::FixSent(true),
                        settled(AUTHOR),
                        RunEvent::Spawned {
                            kind: review_kind(0, 2),
                            pane: reviewer(0, 2),
                        },
                        settled(reviewer(0, 2)),
                        RunEvent::VerdictRead(Verdict::Changes),
                        RunEvent::FixSent(true),
                        settled(AUTHOR),
                        RunEvent::Spawned {
                            kind: review_kind(0, 3),
                            pane: reviewer(0, 3),
                        },
                        settled(reviewer(0, 3)),
                        RunEvent::VerdictRead(Verdict::Pass),
                    ],
                ),
                outcome: RunOutcome::Passed,
                closes_panes: true,
            },
            Scenario {
                name: "changes requested after a fix",
                plan: RunPlan {
                    task_on_changes: true,
                    ..plan(1, 1)
                },
                events: then(
                    first_review_settled(true),
                    [
                        RunEvent::VerdictRead(Verdict::Changes),
                        RunEvent::FixSent(true),
                        settled(AUTHOR),
                        RunEvent::Spawned {
                            kind: review_kind(0, 2),
                            pane: reviewer(0, 2),
                        },
                        settled(reviewer(0, 2)),
                        RunEvent::VerdictRead(Verdict::Changes),
                    ],
                ),
                outcome: RunOutcome::ChangesRequested,
                closes_panes: true,
            },
            Scenario {
                name: "fix turn timed out",
                plan: plan(1, 1),
                events: then(
                    first_review_settled(true),
                    [
                        RunEvent::VerdictRead(Verdict::Changes),
                        RunEvent::FixSent(true),
                        RunEvent::TurnEnded {
                            pane: AUTHOR,
                            end: TurnEnd::TimedOut,
                        },
                    ],
                ),
                outcome: needs_attention(Attention::Step {
                    kind: StepKind::Fix { round: 1 },
                    end: TurnEnd::TimedOut,
                }),
                closes_panes: true,
            },
            Scenario {
                name: "prepare failed",
                plan: plan(1, 1),
                events: vec![RunEvent::Start, RunEvent::PrepareFailed],
                outcome: RunOutcome::Failed(FailReason::Prepare),
                closes_panes: false,
            },
            Scenario {
                name: "author spawn failed",
                plan: plan(1, 1),
                events: vec![
                    RunEvent::Start,
                    RunEvent::Prepared { worktree: true },
                    RunEvent::SpawnFailed {
                        kind: StepKind::Author,
                    },
                ],
                outcome: RunOutcome::Failed(FailReason::Spawn(StepKind::Author)),
                closes_panes: false,
            },
            Scenario {
                name: "review spawn failed",
                plan: plan(1, 1),
                events: then(
                    author_settled(true),
                    [
                        RunEvent::ChangesChecked(Some(true)),
                        RunEvent::SpawnFailed {
                            kind: review_kind(0, 1),
                        },
                    ],
                ),
                outcome: RunOutcome::Failed(FailReason::Spawn(review_kind(0, 1))),
                closes_panes: false,
            },
            Scenario {
                name: "stopped",
                plan: plan(1, 1),
                events: then(
                    author_spawned(true),
                    [RunEvent::Cancel(InterruptReason::Stopped)],
                ),
                outcome: RunOutcome::Interrupted(InterruptReason::Stopped),
                closes_panes: false,
            },
        ]
    }

    /// The state before the first event of `scenario` and after each of them.
    fn walk(scenario: &Scenario) -> Vec<(String, RunState)> {
        let mut state = RunState::new(scenario.plan);
        let mut states = vec![(format!("{}: new", scenario.name), state.clone())];
        for event in &scenario.events {
            step(&mut state, *event);
            states.push((format!("{}: after {event:?}", scenario.name), state.clone()));
        }
        states
    }

    fn snapshots() -> Vec<(String, RunState)> {
        scenarios().iter().flat_map(walk).collect()
    }

    /// Everything `plan` asks for while `events` happen.
    fn play(plan: RunPlan, events: &[RunEvent]) -> Vec<RunAction> {
        let mut state = RunState::new(plan);
        events
            .iter()
            .flat_map(|event| step(&mut state, *event))
            .collect()
    }

    fn closes_a_pane(actions: &[RunAction]) -> bool {
        actions
            .iter()
            .any(|action| matches!(action, RunAction::ClosePane(_)))
    }

    #[test]
    fn every_scenario_ends_as_it_should() {
        for scenario in scenarios() {
            let (_, state) = walk(&scenario).pop().expect("a state");
            assert_eq!(state.phase, Phase::Done, "{}", scenario.name);
            assert_eq!(state.outcome, Some(scenario.outcome), "{}", scenario.name);
            let actions = play(scenario.plan, &scenario.events);
            assert_eq!(
                actions.last(),
                Some(&finished(scenario.outcome)),
                "{}",
                scenario.name
            );
        }
    }

    #[test]
    fn the_scenarios_visit_every_phase() {
        let phases: HashSet<_> = snapshots()
            .iter()
            .map(|(_, state)| std::mem::discriminant(&state.phase))
            .collect();
        assert_eq!(phases.len(), 8);
        // A fix round is seen both before its instruction went in and after.
        for sent in [false, true] {
            assert!(
                snapshots().iter().any(|(_, state)| {
                    matches!(state.phase, Phase::Fixing { .. }) && state.fix_sent == sent
                }),
                "fix_sent {sent}"
            );
        }
        for stage in [
            PublishStage::Commit,
            PublishStage::Push,
            PublishStage::PullRequest,
        ] {
            assert!(
                snapshots()
                    .iter()
                    .any(|(_, state)| state.phase == Phase::Publishing(stage)),
                "{stage:?}"
            );
        }
    }

    #[test]
    fn the_attempt_follows_the_review_phase() {
        for (name, state) in snapshots() {
            if let Phase::Review { attempt, .. } | Phase::ReadingVerdict { attempt, .. } =
                state.phase
            {
                assert_eq!(state.attempt, attempt, "{name}");
            }
        }
    }

    #[test]
    fn keep_panes_suppresses_every_close() {
        for scenario in scenarios() {
            let unkept = play(scenario.plan, &scenario.events);
            assert_eq!(
                closes_a_pane(&unkept),
                scenario.closes_panes,
                "{}: {unkept:?}",
                scenario.name
            );

            let kept = RunPlan {
                keep_panes: true,
                ..scenario.plan
            };
            let actions = play(kept, &scenario.events);
            assert!(!closes_a_pane(&actions), "{}: {actions:?}", scenario.name);
            assert_eq!(
                actions.contains(&RunAction::ReleaseWorktree),
                unkept.contains(&RunAction::ReleaseWorktree),
                "{}",
                scenario.name
            );
            assert_eq!(
                actions.last(),
                Some(&finished(scenario.outcome)),
                "{}",
                scenario.name
            );
        }
    }

    #[test]
    fn cancel_in_every_phase_only_finishes() {
        for reason in [
            InterruptReason::Stopped,
            InterruptReason::Quit,
            InterruptReason::Crashed,
        ] {
            for (name, state) in snapshots() {
                if state.phase == Phase::Done {
                    continue;
                }
                let mut run = state.clone();
                let outcome = RunOutcome::Interrupted(reason);
                assert_eq!(
                    step(&mut run, RunEvent::Cancel(reason)),
                    [finished(outcome)],
                    "{name}"
                );
                assert_eq!(run.phase, Phase::Done, "{name}");
                assert_eq!(run.outcome, Some(outcome), "{name}");
                // Panes and counters are left as they were.
                assert_eq!(run.author_pane, state.author_pane, "{name}");
                assert_eq!(run.review_pane, state.review_pane, "{name}");
                assert_eq!(run.fix_rounds, state.fix_rounds, "{name}");
            }
        }
    }

    /// Apply `event` to a copy of `state`, which must neither change nor ask for
    /// anything.
    fn assert_ignored(state: &RunState, event: RunEvent, why: &str) {
        let mut copy = state.clone();
        let actions = step(&mut copy, event);
        assert!(actions.is_empty(), "{why}: {event:?} asked for {actions:?}");
        assert_eq!(&copy, state, "{why}: {event:?} changed the state");
    }

    /// Which kind of event this is. Exhaustive, so a new event can't be left out
    /// of the tests below unnoticed.
    fn variant(event: &RunEvent) -> &'static str {
        match event {
            RunEvent::Start => "start",
            RunEvent::Prepared { .. } => "prepared",
            RunEvent::PrepareFailed => "prepare_failed",
            RunEvent::Spawned { .. } => "spawned",
            RunEvent::SpawnFailed { .. } => "spawn_failed",
            RunEvent::TurnEnded { .. } => "turn_ended",
            RunEvent::ChangesChecked(_) => "changes_checked",
            RunEvent::VerdictRead(_) => "verdict_read",
            RunEvent::FixSent(_) => "fix_sent",
            RunEvent::Published(_) => "published",
            RunEvent::Cancel(_) => "cancel",
        }
    }

    /// Whether events of this kind are ever acted on in `phase`.
    fn belongs(phase: Phase, event: &RunEvent) -> bool {
        let name = variant(event);
        match phase {
            Phase::Done => false,
            _ if name == "cancel" => true,
            Phase::Preparing => matches!(name, "start" | "prepared" | "prepare_failed"),
            Phase::Author | Phase::Review { .. } => {
                matches!(name, "spawned" | "spawn_failed" | "turn_ended")
            }
            Phase::CheckingChanges => name == "changes_checked",
            Phase::ReadingVerdict { .. } => name == "verdict_read",
            Phase::Fixing { .. } => matches!(name, "fix_sent" | "turn_ended"),
            Phase::Publishing(_) => name == "published",
        }
    }

    /// Every kind of event, with values that are and are not the ones a run
    /// would be waiting for.
    fn every_event() -> Vec<RunEvent> {
        let kinds = [
            StepKind::Author,
            review_kind(0, 1),
            review_kind(1, 2),
            StepKind::Fix { round: 1 },
        ];
        let panes = [AUTHOR, reviewer(0, 1), reviewer(0, 2), OTHER];
        let mut events = vec![
            RunEvent::Start,
            RunEvent::Prepared { worktree: true },
            RunEvent::Prepared { worktree: false },
            RunEvent::PrepareFailed,
            RunEvent::ChangesChecked(Some(true)),
            RunEvent::ChangesChecked(Some(false)),
            RunEvent::ChangesChecked(None),
            RunEvent::VerdictRead(Verdict::Pass),
            RunEvent::VerdictRead(Verdict::Changes),
            RunEvent::VerdictRead(Verdict::Missing),
            RunEvent::FixSent(true),
            RunEvent::FixSent(false),
            RunEvent::Published(true),
            RunEvent::Published(false),
            RunEvent::Cancel(InterruptReason::Stopped),
            RunEvent::Cancel(InterruptReason::Quit),
            RunEvent::Cancel(InterruptReason::Crashed),
        ];
        for kind in kinds {
            events.push(RunEvent::SpawnFailed { kind });
            for pane in panes {
                events.push(RunEvent::Spawned { kind, pane });
            }
        }
        let mut ends = unsettled_ends();
        ends.push(TurnEnd::Settled);
        for end in ends {
            for pane in panes {
                events.push(RunEvent::TurnEnded { pane, end });
            }
        }
        events
    }

    #[test]
    fn every_kind_of_event_is_tried() {
        let kinds: HashSet<_> = every_event().iter().map(variant).collect();
        assert_eq!(kinds.len(), 11);
    }

    #[test]
    fn events_that_belong_to_another_phase_are_ignored() {
        for (name, state) in snapshots() {
            for event in every_event() {
                if !belongs(state.phase, &event) {
                    assert_ignored(&state, event, &name);
                }
            }
        }
    }

    #[test]
    fn nothing_applies_once_the_run_is_done() {
        let mut outcomes = Vec::new();
        for (name, state) in snapshots() {
            if state.phase != Phase::Done {
                continue;
            }
            outcomes.push(state.outcome);
            for event in every_event() {
                assert_ignored(&state, event, &name);
            }
        }
        // Every kind of ending is among them.
        let kinds: HashSet<_> = outcomes
            .iter()
            .flatten()
            .map(std::mem::discriminant)
            .collect();
        assert_eq!(kinds.len(), 7);
    }

    #[test]
    fn a_turn_ending_in_a_pane_that_is_not_watched_is_ignored() {
        let ends = [TurnEnd::Settled, TurnEnd::Exited, TurnEnd::TimedOut];
        let ignore_in = |run: &Run, why: &str, panes: &[Uuid]| {
            for &pane in panes {
                for end in ends {
                    assert_ignored(&run.state, RunEvent::TurnEnded { pane, end }, why);
                }
            }
        };

        let mut run = Run::new(plan(1, 1));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        // No pane has been recorded yet, so none is watched.
        ignore_in(&run, "author, not spawned", &[AUTHOR, OTHER]);
        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        ignore_in(&run, "author", &[OTHER, reviewer(0, 1)]);

        run.send(settled(AUTHOR));
        run.send(RunEvent::ChangesChecked(Some(true)));
        ignore_in(
            &run,
            "review, not spawned",
            &[AUTHOR, reviewer(0, 1), OTHER],
        );
        run.spawn_reviewer(0, 1);
        // Not the author, and not another attempt's reviewer.
        ignore_in(&run, "review", &[AUTHOR, reviewer(0, 2), OTHER]);

        run.review(0, 1, Verdict::Changes);
        run.send(RunEvent::FixSent(true));
        // The author is the one being waited on, not the reviewer that is gone.
        ignore_in(&run, "fixing", &[reviewer(0, 1), OTHER]);
    }

    #[test]
    fn a_pane_of_another_kind_of_step_is_not_recorded() {
        let mut run = Run::new(plan(1, 1));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        for kind in [review_kind(0, 1), StepKind::Fix { round: 1 }] {
            assert_ignored(
                &run.state,
                RunEvent::Spawned { kind, pane: OTHER },
                "author",
            );
            assert_ignored(&run.state, RunEvent::SpawnFailed { kind }, "author");
        }

        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        run.send(settled(AUTHOR));
        run.send(RunEvent::ChangesChecked(Some(true)));
        for kind in [StepKind::Author, StepKind::Fix { round: 1 }] {
            assert_ignored(
                &run.state,
                RunEvent::Spawned { kind, pane: OTHER },
                "review",
            );
            assert_ignored(&run.state, RunEvent::SpawnFailed { kind }, "review");
        }
    }

    #[test]
    fn whatever_is_sent_a_run_finishes_at_most_once_and_last() {
        for (name, state) in snapshots() {
            for event in every_event() {
                let mut after = state.clone();
                let actions = step(&mut after, event);
                let context = format!("{name}: {event:?} gave {actions:?}");

                let finishes = actions
                    .iter()
                    .filter(|action| matches!(action, RunAction::Finish(_)))
                    .count();
                let ends_with_finish = matches!(actions.last(), Some(RunAction::Finish(_)));
                let unchanged = after == state && actions.is_empty();
                assert!(
                    unchanged || finishes == 0 || (finishes == 1 && ends_with_finish),
                    "{context}"
                );

                // The outcome is set exactly when the run is done, and a finish
                // says the same thing.
                assert_eq!(
                    after.outcome.is_some(),
                    after.phase == Phase::Done,
                    "{context}"
                );
                assert_eq!(
                    finishes == 1,
                    state.phase != Phase::Done && after.phase == Phase::Done,
                    "{context}"
                );
                if let Some(RunAction::Finish(outcome)) = actions.last() {
                    assert_eq!(after.outcome, Some(*outcome), "{context}");
                }
                if state.phase == Phase::Done {
                    assert!(unchanged, "{context}");
                }
            }
        }
    }
}
