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
use super::{MAX_FIX_ROUNDS, OnPass, PipelineItem, Workflow};

/// The parts of a workflow a run needs to decide what comes next.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// What the run does, in order: [`Workflow::pipeline`]. Without commands it
    /// is the author, then each review step. `reviews` is how many of its items
    /// are review steps.
    pub pipeline: Vec<PipelineItem>,
    /// For each command step, by its index in the workflow's commands, whether the
    /// run ends as failed when the command fails.
    pub stop_on_failure: Vec<bool>,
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
            pipeline: workflow.pipeline(),
            stop_on_failure: workflow
                .commands
                .iter()
                .map(|command| command.stop_on_failure)
                .collect(),
        }
    }

    /// The command that starts the commands run right before `item`, if any do:
    /// the earliest of the commands that sit directly before it in the pipeline.
    fn first_command_before(&self, item: PipelineItem) -> Option<usize> {
        let at = self.pipeline.iter().position(|other| *other == item)?;
        self.first_command_ending_at(at)
    }

    /// The command that starts the commands at the end of the pipeline, if any.
    fn first_command_at_end(&self) -> Option<usize> {
        self.first_command_ending_at(self.pipeline.len())
    }

    /// The earliest command of the run of commands that ends right before
    /// position `end` of the pipeline.
    fn first_command_ending_at(&self, end: usize) -> Option<usize> {
        let mut first = None;
        for item in self.pipeline[..end].iter().rev() {
            match item {
                PipelineItem::Command(command) => first = Some(*command),
                PipelineItem::Author | PipelineItem::Review(_) => break,
            }
        }
        first
    }

    /// What comes right after `command` in the pipeline. `None` when it is the
    /// last item (or is not in the pipeline at all).
    fn after_command(&self, command: usize) -> Option<PipelineItem> {
        let at = self
            .pipeline
            .iter()
            .position(|item| *item == PipelineItem::Command(command))?;
        self.pipeline.get(at + 1).copied()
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
    /// A command step ended, whichever way. `failed` is whether it failed: it
    /// exited with anything but 0, could not be started, or was stopped at its
    /// time limit.
    CommandDone { command: usize, failed: bool },
    /// Git was asked whether the author changed anything. `Some` is its answer;
    /// `None` means the check itself failed.
    ChangesChecked(Option<bool>),
    /// Git found nothing while the author still had work running.
    AuthorStillWorking,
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
    /// Run command step `command` of the workflow now, in the folder the run works
    /// in, and say how it went with [`RunEvent::CommandDone`].
    RunCommand { command: usize },
    /// Start the author's pane and give it the prompt.
    SpawnAuthor,
    /// Ask git whether the run's folder holds anything: what the author changed,
    /// or, after a command that ends the run when it fails has failed, what the
    /// author or any command did.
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
        Phase::Command(command) => running_command(state, command, event),
        Phase::CheckingFailedCommand(command) => checking_failed_command(state, command, event),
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
            // Nothing has run in the folder yet, bar the commands that come first.
            match state.plan.first_command_before(PipelineItem::Author) {
                Some(command) => run_command(state, command),
                None => {
                    state.phase = Phase::Author;
                    vec![RunAction::SpawnAuthor]
                }
            }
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

/// Start command step `command`.
fn run_command(state: &mut RunState, command: usize) -> Vec<RunAction> {
    state.phase = Phase::Command(command);
    vec![RunAction::RunCommand { command }]
}

/// A command step is running. When it ends the run goes on to what follows it in
/// the pipeline, unless it failed and ends the run when it does.
fn running_command(state: &mut RunState, command: usize, event: RunEvent) -> Vec<RunAction> {
    // Only the command the run is waiting for, and only once: it is no longer
    // the one running when the next thing starts.
    let RunEvent::CommandDone {
        command: done,
        failed,
    } = event
    else {
        return Vec::new();
    };
    if done != command {
        return Vec::new();
    }
    if failed && state.plan.stop_on_failure.get(command) == Some(&true) {
        // The command may have changed files in the folder the run works in, so
        // nothing is discarded until git has said what the folder holds.
        state.phase = Phase::CheckingFailedCommand(command);
        return vec![RunAction::CheckChanges];
    }
    match state.plan.after_command(command) {
        Some(PipelineItem::Command(next)) => run_command(state, next),
        Some(PipelineItem::Author) => {
            state.phase = Phase::Author;
            vec![RunAction::SpawnAuthor]
        }
        Some(PipelineItem::Review(step)) => {
            let attempt = state.attempt;
            state.phase = Phase::Review { step, attempt };
            vec![RunAction::SpawnReviewer { step, attempt }]
        }
        None => concluded(state, Vec::new()),
    }
}

/// Command step `command` failed and ends the run, and git is being asked whether
/// the run's folder holds anything. Either way the run ends as failed. When the
/// folder holds nothing it is cleaned up as a run that changed nothing is
/// ([`clean_up_unchanged`]), so a command that checks a precondition and fails
/// does not leave an empty worktree behind for every run. When it holds something,
/// or git could not say, nothing is discarded, released or closed: the folder is
/// left as it is for a person to look at, as when a review's pane cannot be
/// started.
fn checking_failed_command(
    state: &mut RunState,
    command: usize,
    event: RunEvent,
) -> Vec<RunAction> {
    let RunEvent::ChangesChecked(changed) = event else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    if changed == Some(false) {
        clean_up_unchanged(state, &mut actions);
    }
    finish(
        state,
        RunOutcome::Failed(FailReason::Command(command)),
        None,
        actions,
    )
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
    if event == RunEvent::AuthorStillWorking {
        state.phase = Phase::Author;
        return Vec::new();
    }
    let RunEvent::ChangesChecked(changed) = event else {
        return Vec::new();
    };
    match changed {
        Some(true) if state.plan.reviews == 0 => passed(state, Vec::new()),
        Some(true) => enter_review(state, 0, 1),
        Some(false) => finish(state, RunOutcome::NoChanges, None, Vec::new()),
        None => finish(
            state,
            RunOutcome::NeedsAttention(Attention::ChangeCheckFailed),
            None,
            Vec::new(),
        ),
    }
}

/// Begin review step `step`'s `attempt`: the commands that run before it, if it
/// has any (every time, so again after a fix round), then its pane.
fn enter_review(state: &mut RunState, step: usize, attempt: u8) -> Vec<RunAction> {
    state.attempt = attempt;
    match state.plan.first_command_before(PipelineItem::Review(step)) {
        Some(command) => run_command(state, command),
        None => {
            state.phase = Phase::Review { step, attempt };
            vec![RunAction::SpawnReviewer { step, attempt }]
        }
    }
}

/// The run's changes passed every review, or there are no reviews and the author
/// changed something: the commands at the end of the pipeline run before anything
/// is published. `actions` are what the caller has already asked for.
fn passed(state: &mut RunState, mut actions: Vec<RunAction>) -> Vec<RunAction> {
    match state.plan.first_command_at_end() {
        Some(command) => {
            actions.extend(run_command(state, command));
            actions
        }
        None => concluded(state, actions),
    }
}

/// What a run that has passed does once its commands at the end are done: with no
/// review steps it ends unreviewed; else it is published when it is to be, else it
/// passes.
fn concluded(state: &mut RunState, mut actions: Vec<RunAction>) -> Vec<RunAction> {
    if state.plan.reviews == 0 {
        finish(state, RunOutcome::Unreviewed, None, actions)
    } else if state.plan.on_pass == OnPass::DraftPr && state.has_worktree {
        state.phase = Phase::Publishing(PublishStage::Commit);
        actions.push(RunAction::Publish(PublishStage::Commit));
        actions
    } else {
        finish(state, RunOutcome::Passed, None, actions)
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
                actions.extend(enter_review(state, step + 1, 1));
                actions
            } else {
                passed(state, actions)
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
                let attempt = state.attempt.saturating_add(1);
                enter_review(state, step, attempt)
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

/// What a run that changed nothing leaves to clean up, unless it keeps its panes:
/// the worktree made for it, which takes its panes with it, or, in place, the
/// author's pane.
fn clean_up_unchanged(state: &RunState, actions: &mut Vec<RunAction>) {
    if state.plan.keep_panes {
        return;
    }
    if state.has_worktree {
        actions.push(RunAction::DiscardWorktree);
    } else {
        actions.extend(state.author_pane.map(RunAction::ClosePane));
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
        RunOutcome::NoChanges => clean_up_unchanged(state, &mut actions),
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
    use crate::workflow::{
        CommandSlot, CommandStep, MAX_FIX_ROUNDS, OnPass, PipelineItem, ReviewStep, StepAgent,
        Workflow,
    };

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
            pipeline: std::iter::once(PipelineItem::Author)
                .chain((0..reviews).map(PipelineItem::Review))
                .collect(),
            stop_on_failure: Vec::new(),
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
                pipeline: vec![
                    PipelineItem::Author,
                    PipelineItem::Review(0),
                    PipelineItem::Review(1),
                ],
                stop_on_failure: Vec::new(),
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
                pipeline: vec![PipelineItem::Author],
                stop_on_failure: Vec::new(),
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
                no_changes(kept.clone(), worktree),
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
        let mut state = RunState::new(scenario.plan.clone());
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
            let unkept = play(scenario.plan.clone(), &scenario.events);
            assert_eq!(
                closes_a_pane(&unkept),
                scenario.closes_panes,
                "{}: {unkept:?}",
                scenario.name
            );

            let kept = RunPlan {
                keep_panes: true,
                ..scenario.plan.clone()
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
            RunEvent::CommandDone { .. } => "command_done",
            RunEvent::ChangesChecked(_) => "changes_checked",
            RunEvent::AuthorStillWorking => "author_still_working",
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
            Phase::Command(_) => name == "command_done",
            Phase::CheckingFailedCommand(_) => name == "changes_checked",
            Phase::Author | Phase::Review { .. } => {
                matches!(name, "spawned" | "spawn_failed" | "turn_ended")
            }
            Phase::CheckingChanges => matches!(name, "changes_checked" | "author_still_working"),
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
            RunEvent::AuthorStillWorking,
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
        assert_eq!(kinds.len(), 12);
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

    // --- command steps ---

    /// The id of review step `index` of a workflow built by `command_plan`.
    fn review_id(index: usize) -> Uuid {
        Uuid::from_u128(0x500 + index as u128)
    }

    /// A command step that runs before `before`.
    fn command(before: CommandSlot, stop_on_failure: bool) -> CommandStep {
        CommandStep {
            id: Uuid::new_v4(),
            name: String::new(),
            command: "make".to_string(),
            before,
            timeout_minutes: 10,
            stop_on_failure,
        }
    }

    fn before_review(index: usize) -> CommandSlot {
        CommandSlot::Review {
            id: review_id(index),
        }
    }

    /// The plan of a workflow with `reviews` review steps, `max_fix_rounds` fix
    /// rounds and these command steps, each with whether it stops the run.
    fn command_plan(
        reviews: usize,
        max_fix_rounds: u8,
        commands: &[(CommandSlot, bool)],
    ) -> RunPlan {
        let mut workflow = Workflow::new("Nightly", Uuid::from_u128(9));
        workflow.reviews = (0..reviews)
            .map(|index| ReviewStep {
                id: review_id(index),
                name: String::new(),
                agent: StepAgent::default(),
                prompt: "Look.".to_string(),
            })
            .collect();
        workflow.max_fix_rounds = max_fix_rounds;
        workflow.commands = commands
            .iter()
            .map(|(before, stop)| command(*before, *stop))
            .collect();
        RunPlan::of(&workflow)
    }

    /// Command `command` ended without failing.
    fn done(command: usize) -> RunEvent {
        RunEvent::CommandDone {
            command,
            failed: false,
        }
    }

    /// Command `command` failed.
    fn failed(command: usize) -> RunEvent {
        RunEvent::CommandDone {
            command,
            failed: true,
        }
    }

    fn run_command(command: usize) -> RunAction {
        RunAction::RunCommand { command }
    }

    fn spawn_reviewer(step: usize, attempt: u8) -> RunAction {
        RunAction::SpawnReviewer { step, attempt }
    }

    /// Whether `actions` ask for any command to run.
    fn runs_a_command(actions: &[RunAction]) -> bool {
        actions
            .iter()
            .any(|action| matches!(action, RunAction::RunCommand { .. }))
    }

    #[test]
    fn the_plan_of_a_workflow_with_commands_holds_its_pipeline_and_which_stop() {
        let plan = command_plan(
            2,
            1,
            &[
                (CommandSlot::End, true),
                (CommandSlot::Author, false),
                (before_review(1), true),
            ],
        );
        assert_eq!(
            plan.pipeline,
            vec![
                PipelineItem::Command(1),
                PipelineItem::Author,
                PipelineItem::Review(0),
                PipelineItem::Command(2),
                PipelineItem::Review(1),
                PipelineItem::Command(0),
            ]
        );
        // By command, not by place in the pipeline.
        assert_eq!(plan.stop_on_failure, vec![true, false, true]);
        assert_eq!(plan.reviews, 2);
        // A workflow with none has the pipeline it always had, and nothing stops.
        assert_eq!(command_plan(2, 1, &[]), plan_of_reviews(2, 1));
    }

    /// What `plan(reviews, max_fix_rounds)` is, for comparing with `RunPlan::of`.
    fn plan_of_reviews(reviews: usize, max_fix_rounds: u8) -> RunPlan {
        plan(reviews, max_fix_rounds)
    }

    #[test]
    fn a_workflow_without_commands_acts_as_it_did() {
        // The plan a workflow makes and the plan the other tests build by hand give
        // the same run, action for action.
        for reviews in 0..3 {
            let play = |plan: RunPlan| {
                let mut run = Run::new(plan);
                if reviews == 0 {
                    run.begin(true);
                    run.send(settled(AUTHOR));
                    run.send(RunEvent::ChangesChecked(Some(true)));
                } else {
                    run.reach_first_review(true);
                    run.fix(0, 1);
                    run.send(settled(AUTHOR));
                    run.spawn_reviewer(0, 2);
                    run.review(0, 2, Verdict::Pass);
                    if reviews == 2 {
                        run.spawn_reviewer(1, 1);
                        run.review(1, 1, Verdict::Pass);
                    }
                }
                (run.asked, run.state)
            };
            let mut workflow = Workflow::new("Nightly", Uuid::from_u128(9));
            workflow.reviews = (0..reviews)
                .map(|index| ReviewStep {
                    id: review_id(index),
                    name: String::new(),
                    agent: StepAgent::default(),
                    prompt: "Look.".to_string(),
                })
                .collect();
            workflow.max_fix_rounds = 1;
            let (asked, state) = play(RunPlan::of(&workflow));
            let (by_hand, hand_state) = play(plan(reviews, 1));
            assert_eq!(asked, by_hand, "{reviews} reviews");
            assert!(!runs_a_command(&asked));
            assert_eq!(state.outcome, hand_state.outcome);
            assert_eq!(state.phase, Phase::Done);
        }
    }

    #[test]
    fn a_workflow_without_commands_never_asks_git_about_a_failed_command() {
        // Every run the existing scenarios walk asks git at most once, for the
        // author's changes, and is never in the phase that follows a failed command.
        for scenario in scenarios() {
            let actions = play(scenario.plan.clone(), &scenario.events);
            let checks = actions
                .iter()
                .filter(|action| **action == RunAction::CheckChanges)
                .count();
            assert!(checks <= 1, "{}: {actions:?}", scenario.name);
            assert!(!runs_a_command(&actions), "{}", scenario.name);
        }
        for (name, state) in snapshots() {
            assert!(
                !matches!(state.phase, Phase::CheckingFailedCommand(_)),
                "{name}"
            );
        }
        // A failure reported to a run with no commands is ignored in every phase.
        for (name, state) in snapshots() {
            for command in 0..3 {
                assert_ignored(&state, failed(command), &name);
            }
        }
    }

    // Commands before the author.

    #[test]
    fn commands_before_the_author_run_after_prepared_and_before_the_author() {
        let mut run = Run::new(command_plan(
            1,
            0,
            &[(CommandSlot::Author, false), (CommandSlot::Author, false)],
        ));
        assert_eq!(run.send(RunEvent::Start), [RunAction::Prepare]);
        assert_eq!(
            run.send(RunEvent::Prepared { worktree: true }),
            [run_command(0)]
        );
        assert_eq!(run.state.phase, Phase::Command(0));
        assert!(run.state.has_worktree);
        // The author is not started, and does not get ahead of its commands.
        assert_ignored(
            &run.state,
            RunEvent::Spawned {
                kind: StepKind::Author,
                pane: AUTHOR,
            },
            "a command is running",
        );
        assert_eq!(run.send(done(0)), [run_command(1)]);
        assert_eq!(run.state.phase, Phase::Command(1));
        assert_eq!(run.send(done(1)), [RunAction::SpawnAuthor]);
        assert_eq!(run.state.phase, Phase::Author);
        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        assert_eq!(run.state.author_pane, Some(AUTHOR));
        // And the run goes on as it does without them.
        assert_eq!(
            run.author_changed(),
            [RunAction::SpawnReviewer {
                step: 0,
                attempt: 1
            }]
        );
        assert_eq!(run.state.attempt, 1);
    }

    #[test]
    fn commands_before_the_author_run_once_and_not_in_a_fix_round() {
        let mut run = Run::new(command_plan(1, 2, &[(CommandSlot::Author, false)]));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        run.send(done(0));
        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        run.author_changed();
        run.spawn_reviewer(0, 1);
        run.fix(0, 1);
        // The author settles after the fix and the review begins at once.
        assert_eq!(run.send(settled(AUTHOR)), [spawn_reviewer(0, 2)]);
        run.spawn_reviewer(0, 2);
        run.fix(0, 2);
        assert_eq!(run.send(settled(AUTHOR)), [spawn_reviewer(0, 3)]);
        run.spawn_reviewer(0, 3);
        run.review(0, 3, Verdict::Pass);
        let commands = run
            .asked
            .iter()
            .filter(|action| matches!(action, RunAction::RunCommand { .. }))
            .count();
        assert_eq!(commands, 1);
    }

    // Commands before a review.

    #[test]
    fn a_reviews_commands_run_before_each_start_of_it_including_after_a_fix() {
        // Two before the first review, one before the second.
        let mut run = Run::new(command_plan(
            2,
            1,
            &[
                (before_review(0), false),
                (before_review(0), false),
                (before_review(1), false),
            ],
        ));
        run.begin(true);
        // The author's changes are found: the first review's commands run first.
        assert_eq!(run.author_changed(), [run_command(0)]);
        assert_eq!(run.state.phase, Phase::Command(0));
        assert_eq!(run.state.attempt, 1);
        assert_eq!(run.state.review_pane, None);
        assert_eq!(run.send(done(0)), [run_command(1)]);
        assert_eq!(run.send(done(1)), [spawn_reviewer(0, 1)]);
        assert_eq!(
            run.state.phase,
            Phase::Review {
                step: 0,
                attempt: 1
            }
        );
        run.spawn_reviewer(0, 1);
        run.fix(0, 1);
        // After the fix round the same commands run again before the review.
        assert_eq!(run.send(settled(AUTHOR)), [run_command(0)]);
        assert_eq!(run.state.phase, Phase::Command(0));
        assert_eq!(run.state.attempt, 2, "the review the commands are for");
        assert_eq!(run.state.fix_rounds, 1);
        assert_eq!(run.send(done(0)), [run_command(1)]);
        assert_eq!(run.send(done(1)), [spawn_reviewer(0, 2)]);
        assert_eq!(
            run.state.phase,
            Phase::Review {
                step: 0,
                attempt: 2
            }
        );
        run.spawn_reviewer(0, 2);
        // A pass closes the review, then the next review's commands run.
        assert_eq!(
            run.review(0, 2, Verdict::Pass),
            [RunAction::ClosePane(reviewer(0, 2)), run_command(2)]
        );
        assert_eq!(run.state.phase, Phase::Command(2));
        assert_eq!(run.state.attempt, 1);
        assert_eq!(run.send(done(2)), [spawn_reviewer(1, 1)]);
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
    fn a_review_without_commands_starts_at_once_beside_one_with_them() {
        let mut run = Run::new(command_plan(2, 0, &[(before_review(1), false)]));
        run.reach_first_review(true);
        // The first review has none: it started without a command.
        assert!(!runs_a_command(&run.asked));
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [RunAction::ClosePane(reviewer(0, 1)), run_command(0)]
        );
    }

    #[test]
    fn the_command_of_a_review_that_sits_after_the_authors_waits_for_its_review() {
        // Listed first, but it runs before the second review, not before the author.
        let mut run = Run::new(command_plan(
            2,
            0,
            &[(before_review(1), false), (CommandSlot::Author, false)],
        ));
        run.send(RunEvent::Start);
        assert_eq!(
            run.send(RunEvent::Prepared { worktree: false }),
            [run_command(1)]
        );
        assert_eq!(run.send(done(1)), [RunAction::SpawnAuthor]);
        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        assert_eq!(run.author_changed(), [spawn_reviewer(0, 1)]);
        run.spawn_reviewer(0, 1);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [RunAction::ClosePane(reviewer(0, 1)), run_command(0)]
        );
    }

    // Commands at the end.

    #[test]
    fn end_commands_run_after_the_last_pass_and_before_publishing() {
        let mut run = Run::new(RunPlan {
            on_pass: OnPass::DraftPr,
            ..command_plan(
                1,
                0,
                &[(CommandSlot::End, false), (CommandSlot::End, false)],
            )
        });
        run.reach_first_review(true);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [RunAction::ClosePane(reviewer(0, 1)), run_command(0)]
        );
        assert_eq!(run.state.phase, Phase::Command(0));
        assert_eq!(run.state.outcome, None);
        assert!(
            !run.asked
                .iter()
                .any(|action| matches!(action, RunAction::Publish(_)))
        );
        assert_eq!(run.send(done(0)), [run_command(1)]);
        assert_eq!(
            run.send(done(1)),
            [RunAction::Publish(PublishStage::Commit)]
        );
        assert_eq!(run.state.phase, Phase::Publishing(PublishStage::Commit));
        run.send(RunEvent::Published(true));
        run.send(RunEvent::Published(true));
        assert_eq!(
            run.send(RunEvent::Published(true)),
            [
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Passed),
            ]
        );
    }

    #[test]
    fn end_commands_run_before_a_pass_that_does_not_publish() {
        // In place a draft pull request is not opened, and nothing else follows.
        for (worktree, on_pass) in [
            (true, OnPass::Nothing),
            (false, OnPass::Nothing),
            (false, OnPass::DraftPr),
        ] {
            let mut run = Run::new(RunPlan {
                on_pass,
                ..command_plan(1, 0, &[(CommandSlot::End, false)])
            });
            run.reach_first_review(worktree);
            assert_eq!(
                run.review(0, 1, Verdict::Pass),
                [RunAction::ClosePane(reviewer(0, 1)), run_command(0)]
            );
            let mut expected = Vec::new();
            if worktree {
                expected.push(RunAction::ReleaseWorktree);
            }
            expected.extend([RunAction::ClosePane(AUTHOR), finished(RunOutcome::Passed)]);
            assert_eq!(run.send(done(0)), expected, "{worktree} {on_pass:?}");
            assert_eq!(run.state.outcome, Some(RunOutcome::Passed));
        }
    }

    #[test]
    fn end_commands_wait_for_the_last_of_several_reviews() {
        let mut run = Run::new(command_plan(2, 0, &[(CommandSlot::End, false)]));
        run.reach_first_review(true);
        assert_eq!(
            run.review(0, 1, Verdict::Pass),
            [RunAction::ClosePane(reviewer(0, 1)), spawn_reviewer(1, 1)]
        );
        run.spawn_reviewer(1, 1);
        assert_eq!(
            run.review(1, 1, Verdict::Pass),
            [RunAction::ClosePane(reviewer(1, 1)), run_command(0)]
        );
    }

    #[test]
    fn end_commands_run_when_there_are_no_reviews_and_the_author_changed_something() {
        let mut run = Run::new(command_plan(
            0,
            0,
            &[(CommandSlot::End, false), (CommandSlot::End, false)],
        ));
        run.begin(true);
        run.send(settled(AUTHOR));
        assert_eq!(
            run.send(RunEvent::ChangesChecked(Some(true))),
            [run_command(0)]
        );
        assert_eq!(run.state.phase, Phase::Command(0));
        assert_eq!(run.state.outcome, None);
        assert_eq!(run.send(done(0)), [run_command(1)]);
        assert_eq!(
            run.send(done(1)),
            [
                RunAction::ReleaseWorktree,
                RunAction::ClosePane(AUTHOR),
                finished(RunOutcome::Unreviewed),
            ]
        );
        assert_eq!(run.state.outcome, Some(RunOutcome::Unreviewed));
    }

    #[test]
    fn end_commands_do_not_run_when_the_run_ends_without_a_pass() {
        // No changes.
        for worktree in [true, false] {
            let mut run = Run::new(command_plan(1, 1, &[(CommandSlot::End, false)]));
            run.begin(worktree);
            run.send(settled(AUTHOR));
            let actions = run.send(RunEvent::ChangesChecked(Some(false)));
            assert_eq!(actions.last(), Some(&finished(RunOutcome::NoChanges)));
            assert!(!runs_a_command(&run.asked), "no changes, {worktree}");
        }
        // Without reviews too.
        let mut run = Run::new(command_plan(0, 0, &[(CommandSlot::End, false)]));
        run.begin(true);
        run.send(settled(AUTHOR));
        run.send(RunEvent::ChangesChecked(Some(false)));
        assert!(!runs_a_command(&run.asked));
        assert_eq!(run.state.outcome, Some(RunOutcome::NoChanges));

        // Changes still requested, with no fix rounds and with the rounds spent.
        let mut run = Run::new(command_plan(1, 0, &[(CommandSlot::End, false)]));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Changes);
        assert!(!runs_a_command(&run.asked));
        assert_eq!(run.state.outcome, Some(RunOutcome::ChangesRequested));
        let mut run = Run::new(command_plan(1, 1, &[(CommandSlot::End, false)]));
        run.reach_first_review(true);
        run.fix(0, 1);
        run.send(settled(AUTHOR));
        run.spawn_reviewer(0, 2);
        run.review(0, 2, Verdict::Changes);
        assert!(!runs_a_command(&run.asked));
        assert_eq!(run.state.outcome, Some(RunOutcome::ChangesRequested));

        // Nor when a person has to look.
        let mut run = Run::new(command_plan(1, 1, &[(CommandSlot::End, false)]));
        run.reach_first_review(true);
        run.review(0, 1, Verdict::Missing);
        assert!(!runs_a_command(&run.asked));
        let mut run = Run::new(command_plan(1, 1, &[(CommandSlot::End, false)]));
        run.begin(true);
        run.send(settled(AUTHOR));
        run.send(RunEvent::ChangesChecked(None));
        assert!(!runs_a_command(&run.asked));
    }

    // Failure.

    /// The positions in a pipeline where a command can run, as a plan whose
    /// commands are 0 before the author, 1 before review 0, 2 before review 1 and
    /// 3 at the end, and the events that lead to each.
    fn staged_plan(stops: bool) -> RunPlan {
        command_plan(
            2,
            1,
            &[
                (CommandSlot::Author, stops),
                (before_review(0), stops),
                (before_review(1), stops),
                (CommandSlot::End, stops),
            ],
        )
    }

    /// A run of `staged_plan` brought to where command `command` is running, and
    /// the actions asked on the way.
    fn run_at(plan: RunPlan, command: usize, worktree: bool) -> Run {
        let mut run = Run::new(plan);
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree });
        if command == 0 {
            return run;
        }
        run.send(done(0));
        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        run.send(settled(AUTHOR));
        run.send(RunEvent::ChangesChecked(Some(true)));
        if command == 1 {
            return run;
        }
        run.send(done(1));
        run.spawn_reviewer(0, 1);
        // The pass of review 0 is what runs command 2.
        run.review(0, 1, Verdict::Pass);
        if command == 2 {
            return run;
        }
        run.send(done(2));
        run.spawn_reviewer(1, 1);
        run.review(1, 1, Verdict::Pass);
        assert_eq!(run.state.phase, Phase::Command(3));
        run
    }

    #[test]
    fn the_staged_run_reaches_each_command_in_turn() {
        for command in 0..4 {
            let run = run_at(staged_plan(false), command, true);
            assert_eq!(
                run.state.phase,
                Phase::Command(command),
                "command {command}"
            );
            assert_eq!(run.state.outcome, None);
        }
    }

    #[test]
    fn a_failed_command_that_does_not_stop_the_run_changes_nothing() {
        for command in 0..4 {
            for worktree in [true, false] {
                let mut after_success = run_at(staged_plan(false), command, worktree);
                let mut after_failure = run_at(staged_plan(false), command, worktree);
                assert_eq!(after_success.state, after_failure.state);
                let success = after_success.send(done(command));
                let failure = after_failure.send(failed(command));
                assert_eq!(success, failure, "command {command}");
                assert_eq!(
                    after_success.state, after_failure.state,
                    "command {command}"
                );
                assert_ne!(after_failure.state.phase, Phase::Command(command));
            }
        }
    }

    #[test]
    fn a_command_that_succeeds_never_stops_the_run() {
        for command in 0..4 {
            let mut run = run_at(staged_plan(true), command, true);
            let actions = run.send(done(command));
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, RunAction::Finish(RunOutcome::Failed(_)))),
                "command {command}: {actions:?}"
            );
            // Only the last command of the run is the end of it.
            if command == 3 {
                assert_eq!(run.state.outcome, Some(RunOutcome::Passed));
            } else {
                assert_eq!(run.state.outcome, None, "command {command}");
            }
        }
    }

    /// The author's pane a run of `staged_plan` has when command `command` runs:
    /// none before the author starts.
    fn author_pane_at(command: usize) -> Option<Uuid> {
        (command > 0).then_some(AUTHOR)
    }

    /// What a run that changed nothing cleans up, where it works in a worktree or
    /// in place, and holds `author_pane`.
    fn unchanged_clean_up(
        worktree: bool,
        keep_panes: bool,
        author_pane: Option<Uuid>,
    ) -> Vec<RunAction> {
        if keep_panes {
            Vec::new()
        } else if worktree {
            vec![RunAction::DiscardWorktree]
        } else {
            author_pane.map(RunAction::ClosePane).into_iter().collect()
        }
    }

    /// A run of `staged_plan(true)` at command `command`, and the state it is in.
    fn staged_run(command: usize, worktree: bool, keep_panes: bool) -> Run {
        run_at(
            RunPlan {
                keep_panes,
                ..staged_plan(true)
            },
            command,
            worktree,
        )
    }

    #[test]
    fn a_failed_command_that_stops_the_run_first_asks_what_the_run_changed() {
        // At every point a command can run, with or without a worktree, and whether
        // or not the run keeps its panes. Nothing is discarded, released or closed
        // before git has answered.
        for command in 0..4 {
            for worktree in [true, false] {
                for keep_panes in [false, true] {
                    let mut run = staged_run(command, worktree, keep_panes);
                    let before = run.state.clone();
                    let why = format!("command {command}, worktree {worktree}, keep {keep_panes}");
                    assert_eq!(
                        run.send(failed(command)),
                        [RunAction::CheckChanges],
                        "{why}"
                    );
                    assert_eq!(
                        run.state.phase,
                        Phase::CheckingFailedCommand(command),
                        "{why}"
                    );
                    assert_eq!(run.state.outcome, None, "{why}");
                    // Nothing else about the run moved.
                    let mut expected = before;
                    expected.phase = Phase::CheckingFailedCommand(command);
                    assert_eq!(run.state, expected, "{why}");
                }
            }
        }
    }

    #[test]
    fn a_check_that_finds_nothing_ends_the_run_failed_as_a_run_with_no_changes_ends() {
        for command in 0..4 {
            for worktree in [true, false] {
                for keep_panes in [false, true] {
                    let mut run = staged_run(command, worktree, keep_panes);
                    let before = run.state.clone();
                    let why = format!("command {command}, worktree {worktree}, keep {keep_panes}");
                    run.send(failed(command));
                    let outcome = RunOutcome::Failed(FailReason::Command(command));
                    let mut expected =
                        unchanged_clean_up(worktree, keep_panes, author_pane_at(command));
                    expected.push(finished(outcome));
                    assert_eq!(
                        run.send(RunEvent::ChangesChecked(Some(false))),
                        expected,
                        "{why}"
                    );
                    assert_eq!(run.state.phase, Phase::Done, "{why}");
                    assert_eq!(run.state.outcome, Some(outcome), "{why}");
                    assert_eq!(run.state.has_worktree, worktree, "{why}");
                    assert_eq!(run.state.author_pane, before.author_pane, "{why}");
                    assert_eq!(run.state.review_pane, before.review_pane, "{why}");

                    // It is what a plain run that found no changes does, bar the
                    // outcome: the same actions in the same order.
                    if command > 0 {
                        let plain = no_changes(
                            RunPlan {
                                keep_panes,
                                ..plan(1, 0)
                            },
                            worktree,
                        );
                        assert_eq!(plain.last(), Some(&finished(RunOutcome::NoChanges)));
                        assert_eq!(
                            plain[..plain.len() - 1],
                            expected[..expected.len() - 1],
                            "{why}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_check_that_finds_something_or_fails_leaves_everything_as_it_is() {
        // When in doubt, nothing is discarded, released or closed.
        for answer in [Some(true), None] {
            for command in 0..4 {
                for worktree in [true, false] {
                    for keep_panes in [false, true] {
                        let mut run = staged_run(command, worktree, keep_panes);
                        let before = run.state.clone();
                        let why = format!(
                            "{answer:?}, command {command}, worktree {worktree}, keep {keep_panes}"
                        );
                        run.send(failed(command));
                        let outcome = RunOutcome::Failed(FailReason::Command(command));
                        assert_eq!(
                            run.send(RunEvent::ChangesChecked(answer)),
                            [finished(outcome)],
                            "{why}"
                        );
                        assert_eq!(run.state.phase, Phase::Done, "{why}");
                        assert_eq!(run.state.outcome, Some(outcome), "{why}");
                        assert_eq!(run.state.has_worktree, worktree, "{why}");
                        assert_eq!(run.state.author_pane, before.author_pane, "{why}");
                        assert_eq!(run.state.review_pane, before.review_pane, "{why}");
                    }
                }
            }
        }
    }

    #[test]
    fn cancel_while_git_is_asked_about_a_failed_command_interrupts_the_run() {
        for reason in [
            InterruptReason::Stopped,
            InterruptReason::Quit,
            InterruptReason::Crashed,
        ] {
            for command in 0..4 {
                for worktree in [true, false] {
                    let mut run = staged_run(command, worktree, false);
                    let before = run.state.clone();
                    run.send(failed(command));
                    let outcome = RunOutcome::Interrupted(reason);
                    assert_eq!(
                        run.send(RunEvent::Cancel(reason)),
                        [finished(outcome)],
                        "command {command}"
                    );
                    assert_eq!(run.state.phase, Phase::Done);
                    assert_eq!(run.state.outcome, Some(outcome));
                    assert_eq!(run.state.author_pane, before.author_pane);
                    assert_eq!(run.state.review_pane, before.review_pane);
                    // The answer, late, changes nothing.
                    for late in [Some(true), Some(false), None] {
                        assert_ignored(&run.state, RunEvent::ChangesChecked(late), "after cancel");
                    }
                }
            }
        }
    }

    #[test]
    fn the_check_after_a_failed_command_is_not_mistaken_for_the_authors() {
        for command in 0..4 {
            let mut run = staged_run(command, true, false);
            // While the command runs, an answer about changes is not for it.
            for answer in [Some(true), Some(false), None] {
                assert_ignored(
                    &run.state,
                    RunEvent::ChangesChecked(answer),
                    "a command runs",
                );
            }
            run.send(failed(command));
            // While git is asked, nothing but the answer moves the run.
            for event in every_command_event() {
                if !matches!(event, RunEvent::ChangesChecked(_) | RunEvent::Cancel(_)) {
                    assert_ignored(&run.state, event, "git is being asked");
                }
            }
        }
        // And the author's own check still ends in no changes, with commands about.
        let mut run = Run::new(command_plan(1, 0, &[(CommandSlot::End, true)]));
        run.begin(true);
        run.send(settled(AUTHOR));
        assert_eq!(run.state.phase, Phase::CheckingChanges);
        assert_eq!(
            run.send(RunEvent::ChangesChecked(Some(false))),
            [RunAction::DiscardWorktree, finished(RunOutcome::NoChanges)]
        );
    }

    #[test]
    fn a_command_that_stops_a_run_after_a_fix_round_ends_it_with_the_fix_counted() {
        for (worktree, answer) in [(true, Some(true)), (true, None), (false, Some(true))] {
            let mut run = Run::new(command_plan(1, 1, &[(before_review(0), true)]));
            run.begin(worktree);
            run.author_changed();
            run.send(done(0));
            run.spawn_reviewer(0, 1);
            run.fix(0, 1);
            assert_eq!(run.send(settled(AUTHOR)), [run_command(0)]);
            assert_eq!(run.send(failed(0)), [RunAction::CheckChanges]);
            let outcome = RunOutcome::Failed(FailReason::Command(0));
            assert_eq!(
                run.send(RunEvent::ChangesChecked(answer)),
                [finished(outcome)]
            );
            assert_eq!(run.state.fix_rounds, 1);
            assert_eq!(run.state.attempt, 2);
            assert_eq!(run.state.review_pane, None);
            assert_eq!(run.state.author_pane, Some(AUTHOR));
        }
        // With nothing found it ends as a run with no changes does: the worktree
        // goes, or in place the author's pane.
        for (worktree, expected) in [
            (true, RunAction::DiscardWorktree),
            (false, RunAction::ClosePane(AUTHOR)),
        ] {
            let mut run = Run::new(command_plan(1, 1, &[(before_review(0), true)]));
            run.begin(worktree);
            run.author_changed();
            run.send(done(0));
            run.spawn_reviewer(0, 1);
            run.fix(0, 1);
            run.send(settled(AUTHOR));
            run.send(failed(0));
            let outcome = RunOutcome::Failed(FailReason::Command(0));
            assert_eq!(
                run.send(RunEvent::ChangesChecked(Some(false))),
                [expected, finished(outcome)]
            );
        }
    }

    #[test]
    fn a_failure_that_stops_the_run_at_the_end_publishes_nothing() {
        for answer in [Some(true), Some(false), None] {
            let mut run = Run::new(RunPlan {
                on_pass: OnPass::DraftPr,
                ..command_plan(1, 0, &[(CommandSlot::End, true)])
            });
            run.reach_first_review(true);
            run.review(0, 1, Verdict::Pass);
            let outcome = RunOutcome::Failed(FailReason::Command(0));
            assert_eq!(run.send(failed(0)), [RunAction::CheckChanges]);
            let expected = if answer == Some(false) {
                vec![RunAction::DiscardWorktree, finished(outcome)]
            } else {
                vec![finished(outcome)]
            };
            assert_eq!(run.send(RunEvent::ChangesChecked(answer)), expected);
            assert!(
                !run.asked.iter().any(|action| matches!(
                    action,
                    RunAction::Publish(_) | RunAction::ReleaseWorktree
                )),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn stop_on_failure_is_the_flag_of_the_command_that_failed() {
        // The commands are listed in an order that is not their order in the run:
        // 0 runs last and stops the run, 1 runs first and does not.
        let plan = command_plan(
            1,
            0,
            &[(CommandSlot::End, true), (CommandSlot::Author, false)],
        );
        let mut run = Run::new(plan.clone());
        run.send(RunEvent::Start);
        assert_eq!(
            run.send(RunEvent::Prepared { worktree: true }),
            [run_command(1)]
        );
        assert_eq!(run.send(failed(1)), [RunAction::SpawnAuthor]);
        run.send(RunEvent::Spawned {
            kind: StepKind::Author,
            pane: AUTHOR,
        });
        run.author_changed();
        run.spawn_reviewer(0, 1);
        run.review(0, 1, Verdict::Pass);
        let outcome = RunOutcome::Failed(FailReason::Command(0));
        assert_eq!(run.send(failed(0)), [RunAction::CheckChanges]);
        assert_eq!(
            run.send(RunEvent::ChangesChecked(Some(true))),
            [finished(outcome)]
        );
    }

    #[test]
    fn a_failure_reported_for_a_command_the_plan_does_not_know_does_not_stop_the_run() {
        // No flag for it: the run is not stopped over a command it never planned.
        let mut run = Run::new(RunPlan {
            stop_on_failure: Vec::new(),
            ..command_plan(1, 0, &[(CommandSlot::Author, true)])
        });
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        assert_eq!(run.send(failed(0)), [RunAction::SpawnAuthor]);
    }

    // Cancelling and stray reports.

    #[test]
    fn cancel_while_a_command_runs_interrupts_the_run_like_any_other_phase() {
        for reason in [
            InterruptReason::Stopped,
            InterruptReason::Quit,
            InterruptReason::Crashed,
        ] {
            for command in 0..4 {
                for worktree in [true, false] {
                    let mut run = run_at(staged_plan(true), command, worktree);
                    let before = run.state.clone();
                    let outcome = RunOutcome::Interrupted(reason);
                    assert_eq!(
                        run.send(RunEvent::Cancel(reason)),
                        [finished(outcome)],
                        "command {command}"
                    );
                    assert_eq!(run.state.phase, Phase::Done);
                    assert_eq!(run.state.outcome, Some(outcome));
                    // Panes and counters are left as they were.
                    assert_eq!(run.state.author_pane, before.author_pane);
                    assert_eq!(run.state.review_pane, before.review_pane);
                    assert_eq!(run.state.fix_rounds, before.fix_rounds);
                    // The command's own report, late, changes nothing.
                    for late in [done(command), failed(command)] {
                        assert_ignored(&run.state, late, "after the cancel");
                    }
                }
            }
        }
    }

    #[test]
    fn a_report_for_a_command_that_is_not_the_one_running_is_ignored() {
        for command in 0..4 {
            let run = run_at(staged_plan(true), command, true);
            for other in (0..6).filter(|other| *other != command) {
                for event in [done(other), failed(other)] {
                    assert_ignored(&run.state, event, "another command");
                }
            }
        }
    }

    #[test]
    fn a_command_is_reported_once() {
        let mut run = Run::new(command_plan(
            1,
            0,
            &[(CommandSlot::Author, false), (CommandSlot::Author, false)],
        ));
        run.send(RunEvent::Start);
        run.send(RunEvent::Prepared { worktree: true });
        assert_eq!(run.send(done(0)), [run_command(1)]);
        // Command 0 reported again while command 1 runs: no effect.
        assert_ignored(&run.state, done(0), "repeated");
        assert_ignored(&run.state, failed(0), "repeated");
        assert_eq!(run.send(done(1)), [RunAction::SpawnAuthor]);
        // And once the author has started, neither is a command's to report.
        for event in [done(0), done(1), failed(0), failed(1)] {
            assert_ignored(&run.state, event, "the author is running");
        }
    }

    #[test]
    fn a_report_of_a_command_outside_a_command_phase_is_ignored_in_every_phase() {
        for (name, state) in command_snapshots() {
            for command in 0..5 {
                for event in [done(command), failed(command)] {
                    if state.phase != Phase::Command(command) {
                        assert_ignored(&state, event, &name);
                    }
                }
            }
        }
    }

    #[test]
    fn the_events_of_other_phases_are_ignored_while_a_command_runs() {
        for (name, state) in command_snapshots() {
            if !matches!(state.phase, Phase::Command(_)) {
                continue;
            }
            for event in every_event() {
                if !belongs(state.phase, &event) {
                    assert_ignored(&state, event, &name);
                }
            }
        }
    }

    /// Ways a run with commands in every place can go.
    fn command_scenarios() -> Vec<Scenario> {
        // 0 before the author, 1 before review 0, 2 before review 1, 3 and 4 at the end.
        let plan = |stops: [bool; 5]| RunPlan {
            on_pass: OnPass::DraftPr,
            ..command_plan(
                2,
                2,
                &[
                    (CommandSlot::Author, stops[0]),
                    (before_review(0), stops[1]),
                    (before_review(1), stops[2]),
                    (CommandSlot::End, stops[3]),
                    (CommandSlot::End, stops[4]),
                ],
            )
        };
        let start = |worktree| {
            vec![
                RunEvent::Start,
                RunEvent::Prepared { worktree },
                done(0),
                RunEvent::Spawned {
                    kind: StepKind::Author,
                    pane: AUTHOR,
                },
                settled(AUTHOR),
                RunEvent::ChangesChecked(Some(true)),
                done(1),
                RunEvent::Spawned {
                    kind: review_kind(0, 1),
                    pane: reviewer(0, 1),
                },
                settled(reviewer(0, 1)),
            ]
        };
        let fix_and_pass = [
            RunEvent::VerdictRead(Verdict::Changes),
            RunEvent::FixSent(true),
            settled(AUTHOR),
            done(1),
            RunEvent::Spawned {
                kind: review_kind(0, 2),
                pane: reviewer(0, 2),
            },
            settled(reviewer(0, 2)),
            RunEvent::VerdictRead(Verdict::Pass),
            done(2),
            RunEvent::Spawned {
                kind: review_kind(1, 1),
                pane: reviewer(1, 1),
            },
            settled(reviewer(1, 1)),
            RunEvent::VerdictRead(Verdict::Pass),
        ];
        let published = [
            RunEvent::Published(true),
            RunEvent::Published(true),
            RunEvent::Published(true),
        ];
        vec![
            Scenario {
                name: "commands everywhere, passed and published",
                plan: plan([false; 5]),
                events: then(
                    then(then(start(true), fix_and_pass), [done(3), failed(4)]),
                    published,
                ),
                outcome: RunOutcome::Passed,
                closes_panes: true,
            },
            Scenario {
                name: "a command before the author stops the run, the folder changed",
                plan: plan([true; 5]),
                events: vec![
                    RunEvent::Start,
                    RunEvent::Prepared { worktree: true },
                    failed(0),
                    RunEvent::ChangesChecked(Some(true)),
                ],
                outcome: RunOutcome::Failed(FailReason::Command(0)),
                closes_panes: false,
            },
            Scenario {
                name: "a command before the author stops the run, nothing changed",
                plan: plan([true; 5]),
                events: vec![
                    RunEvent::Start,
                    RunEvent::Prepared { worktree: true },
                    failed(0),
                    RunEvent::ChangesChecked(Some(false)),
                ],
                outcome: RunOutcome::Failed(FailReason::Command(0)),
                // The worktree goes, and its panes with it: no pane is closed itself.
                closes_panes: false,
            },
            Scenario {
                name: "a command before a review stops the run, the check failed",
                plan: plan([false, true, false, false, false]),
                events: then(
                    start(true)[..6].to_vec(),
                    [failed(1), RunEvent::ChangesChecked(None)],
                ),
                outcome: RunOutcome::Failed(FailReason::Command(1)),
                closes_panes: false,
            },
            Scenario {
                name: "a command before a review stops the run, in place, nothing changed",
                plan: plan([false, true, false, false, false]),
                events: then(
                    start(false)[..6].to_vec(),
                    [failed(1), RunEvent::ChangesChecked(Some(false))],
                ),
                outcome: RunOutcome::Failed(FailReason::Command(1)),
                closes_panes: true,
            },
            Scenario {
                name: "a command at the end stops the run, the folder changed",
                plan: plan([false, false, false, true, false]),
                events: then(
                    then(start(true), fix_and_pass),
                    [failed(3), RunEvent::ChangesChecked(Some(true))],
                ),
                outcome: RunOutcome::Failed(FailReason::Command(3)),
                // The reviews that passed closed their panes on the way.
                closes_panes: true,
            },
            Scenario {
                name: "a command at the end stops the run, nothing changed",
                plan: plan([false, false, false, true, false]),
                events: then(
                    then(start(true), fix_and_pass),
                    [failed(3), RunEvent::ChangesChecked(Some(false))],
                ),
                outcome: RunOutcome::Failed(FailReason::Command(3)),
                closes_panes: true,
            },
            Scenario {
                name: "stopped while git is asked about a failed command",
                plan: plan([false, true, false, false, false]),
                events: then(
                    start(true)[..6].to_vec(),
                    [failed(1), RunEvent::Cancel(InterruptReason::Quit)],
                ),
                outcome: RunOutcome::Interrupted(InterruptReason::Quit),
                closes_panes: false,
            },
            Scenario {
                name: "stopped while a command runs",
                plan: plan([false; 5]),
                events: then(
                    start(true)[..6].to_vec(),
                    [RunEvent::Cancel(InterruptReason::Stopped)],
                ),
                outcome: RunOutcome::Interrupted(InterruptReason::Stopped),
                closes_panes: false,
            },
            Scenario {
                name: "no changes beside commands",
                plan: plan([false; 5]),
                events: then(
                    start(false)[..5].to_vec(),
                    [RunEvent::ChangesChecked(Some(false))],
                ),
                outcome: RunOutcome::NoChanges,
                closes_panes: true,
            },
            Scenario {
                name: "unreviewed after the end commands",
                plan: RunPlan {
                    on_pass: OnPass::Nothing,
                    ..command_plan(
                        0,
                        0,
                        &[(CommandSlot::Author, false), (CommandSlot::End, false)],
                    )
                },
                events: vec![
                    RunEvent::Start,
                    RunEvent::Prepared { worktree: true },
                    done(0),
                    RunEvent::Spawned {
                        kind: StepKind::Author,
                        pane: AUTHOR,
                    },
                    settled(AUTHOR),
                    RunEvent::ChangesChecked(Some(true)),
                    done(1),
                ],
                outcome: RunOutcome::Unreviewed,
                closes_panes: true,
            },
        ]
    }

    fn command_snapshots() -> Vec<(String, RunState)> {
        command_scenarios().iter().flat_map(walk).collect()
    }

    /// `every_event`, and a report of each command either way.
    fn every_command_event() -> Vec<RunEvent> {
        let mut events = every_event();
        for command in 0..6 {
            events.extend([done(command), failed(command)]);
        }
        events
    }

    #[test]
    fn every_command_scenario_ends_as_it_should() {
        for scenario in command_scenarios() {
            let (_, state) = walk(&scenario).pop().expect("a state");
            assert_eq!(state.phase, Phase::Done, "{}", scenario.name);
            assert_eq!(state.outcome, Some(scenario.outcome), "{}", scenario.name);
            let actions = play(scenario.plan.clone(), &scenario.events);
            assert_eq!(
                actions.last(),
                Some(&finished(scenario.outcome)),
                "{}",
                scenario.name
            );
            // The panes a run closes are closed, or not, as the scenario says.
            let mut unkept = actions;
            unkept.retain(|action| matches!(action, RunAction::ClosePane(_)));
            assert_eq!(
                !unkept.is_empty(),
                scenario.closes_panes,
                "{}",
                scenario.name
            );
        }
    }

    #[test]
    fn the_command_scenarios_visit_every_command_and_phase() {
        let snapshots = command_snapshots();
        for command in 0..5 {
            assert!(
                snapshots
                    .iter()
                    .any(|(_, state)| state.phase == Phase::Command(command)),
                "command {command}"
            );
        }
        for command in [0, 1, 3] {
            assert!(
                snapshots
                    .iter()
                    .any(|(_, state)| state.phase == Phase::CheckingFailedCommand(command)),
                "the check after command {command}"
            );
        }
        for phase in [Phase::Author, Phase::CheckingChanges, Phase::Done] {
            assert!(snapshots.iter().any(|(_, state)| state.phase == phase));
        }
        assert!(
            snapshots
                .iter()
                .any(|(_, state)| matches!(state.phase, Phase::Fixing { .. }))
        );
        assert!(
            snapshots
                .iter()
                .any(|(_, state)| matches!(state.phase, Phase::Publishing(_)))
        );
    }

    #[test]
    fn a_command_is_asked_for_only_by_the_phase_that_waits_for_it() {
        for scenario in command_scenarios() {
            let mut state = RunState::new(scenario.plan.clone());
            for event in &scenario.events {
                let actions = step(&mut state, *event);
                for action in &actions {
                    if let RunAction::RunCommand { command } = action {
                        assert_eq!(
                            state.phase,
                            Phase::Command(*command),
                            "{}: {event:?} asked for {actions:?}",
                            scenario.name
                        );
                        // And it is the last thing asked for.
                        assert_eq!(action, actions.last().unwrap());
                    }
                }
            }
        }
    }

    #[test]
    fn the_attempt_follows_the_review_while_commands_come_before_it() {
        for (name, state) in command_snapshots() {
            match state.phase {
                Phase::Review { attempt, .. } | Phase::ReadingVerdict { attempt, .. } => {
                    assert_eq!(state.attempt, attempt, "{name}");
                }
                // Commands that come before a review are for an attempt of it.
                Phase::Command(command) => {
                    let pipeline = &state.plan.pipeline;
                    let at = pipeline
                        .iter()
                        .position(|item| *item == PipelineItem::Command(command))
                        .expect("a command that is running is in the pipeline");
                    let next = pipeline[at..]
                        .iter()
                        .find(|item| !matches!(item, PipelineItem::Command(_)));
                    if matches!(next, Some(PipelineItem::Review(_))) {
                        assert!(state.attempt >= 1, "{name}");
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn whatever_is_sent_a_run_with_commands_finishes_at_most_once_and_last() {
        for (name, state) in command_snapshots() {
            for event in every_command_event() {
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
                if state.phase == Phase::Done {
                    assert!(unchanged, "{context}");
                }
            }
        }
    }

    #[test]
    fn events_that_belong_to_another_phase_are_ignored_in_a_run_with_commands() {
        for (name, state) in command_snapshots() {
            for event in every_command_event() {
                if !belongs(state.phase, &event) {
                    assert_ignored(&state, event, &name);
                }
            }
        }
    }

    #[test]
    fn cancel_in_every_phase_of_a_run_with_commands_only_finishes() {
        for (name, state) in command_snapshots() {
            if state.phase == Phase::Done {
                continue;
            }
            let mut run = state.clone();
            let outcome = RunOutcome::Interrupted(InterruptReason::Quit);
            assert_eq!(
                step(&mut run, RunEvent::Cancel(InterruptReason::Quit)),
                [finished(outcome)],
                "{name}"
            );
            assert_eq!(run.author_pane, state.author_pane, "{name}");
            assert_eq!(run.review_pane, state.review_pane, "{name}");
        }
    }

    #[test]
    fn keep_panes_suppresses_every_close_in_a_run_with_commands() {
        for scenario in command_scenarios() {
            let kept = RunPlan {
                keep_panes: true,
                ..scenario.plan.clone()
            };
            let actions = play(kept, &scenario.events);
            assert!(!closes_a_pane(&actions), "{}: {actions:?}", scenario.name);
            assert_eq!(
                actions.last(),
                Some(&finished(scenario.outcome)),
                "{}",
                scenario.name
            );
        }
    }
}
