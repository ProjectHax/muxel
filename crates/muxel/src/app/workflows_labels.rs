//! The words a person reads about a workflow: one sentence per problem
//! `muxel_core::workflow` can find, a one-line summary of a schedule, the names
//! of the steps and of the weekdays, and how a run is going or went (its phase,
//! its outcome and what to do about it, how long ago it was).
//!
//! The pure core returns enums; every phrase here is a string literal given
//! straight to the `t` or `tf` translation call, so the translation extractor
//! sees it.

use super::reminders_ui::relative_due;
use crate::i18n::{t, tf, tn};
use crate::workflow_engine::StartRefusal;
use gpui::SharedString;
use muxel_core::library::{SharedWorkflowStatus, WorkflowChange};
use muxel_core::workflow::command::CommandEnd;
use muxel_core::workflow::run::{
    Attention, DeliveryFailure, FailReason, InterruptReason, LostReason, Phase, PublishStage,
    RunOutcome, RunTrigger, SkipReason, StepKind, TurnEnd,
};
use muxel_core::workflow::templates::WorkflowTemplate;
use muxel_core::workflow::verdict::Verdict;
use muxel_core::workflow::{
    CommandSlot, DayMask, MAX_AUTO_MODE_PRESSES, MAX_COMMAND_CHARS, MAX_COMMAND_TIMEOUT_MINUTES,
    MAX_COMMANDS, MAX_FIX_ROUNDS, MAX_REVIEW_STEPS, MIN_INTERVAL_MINUTES, PresetProblem,
    ReviewStep, StepRef, Trigger, WorkflowProblem, WorkflowSchedule,
};
use muxel_core::{LaunchParam, OverrideError};
use uuid::Uuid;

/// The first problem's sentence, or `None` when there is none.
pub(super) fn first_problem_label(problems: &[WorkflowProblem]) -> Option<String> {
    problems.first().map(workflow_problem_label)
}

/// What a step is called in the list of steps: `Author`, `Review 1`, …
pub(super) fn step_label(step: StepRef) -> String {
    match step {
        StepRef::Author => t("Author").to_string(),
        StepRef::Review(index) => tf("Review {n}", &[("n", &(index + 1).to_string())]),
    }
}

/// How a problem names a step at the start of its sentence.
fn step_subject(step: StepRef) -> String {
    match step {
        StepRef::Author => t("The author").to_string(),
        StepRef::Review(index) => tf("Review step {n}", &[("n", &(index + 1).to_string())]),
    }
}

/// What a command is called where it is told from the other commands: `Command 1`,
/// `Command 2`, … The number is the one the problems of a workflow say.
pub(super) fn command_label(index: usize) -> String {
    tf("Command {n}", &[("n", &(index + 1).to_string())])
}

/// Where a command runs, in a few words: `reviews` are the ids and names of the
/// workflow's review steps, in order. A review is named as its name says, or,
/// with none, `Review 1`.
pub(super) fn command_slot_label<'a>(
    slot: CommandSlot,
    reviews: impl IntoIterator<Item = (Uuid, &'a str)>,
) -> String {
    match slot {
        CommandSlot::Author => t("Before the author").to_string(),
        CommandSlot::End => t("At the end of the run").to_string(),
        CommandSlot::Review { id } => {
            let found = reviews
                .into_iter()
                .enumerate()
                .find(|(_, (review, _))| *review == id);
            match found {
                Some((index, (_, name))) => {
                    let name = name.trim();
                    let step = if name.is_empty() {
                        step_label(StepRef::Review(index))
                    } else {
                        name.to_string()
                    };
                    tf("Before {step}", &[("step", &step)])
                }
                None => t("Before a review that is gone").to_string(),
            }
        }
    }
}

/// `Mon` to `Sun` for `index` 0 to 6 (0 is Monday). Anything higher reads as
/// Sunday, the last day.
pub(super) fn weekday_short(index: u8) -> SharedString {
    match index {
        0 => t("Mon"),
        1 => t("Tue"),
        2 => t("Wed"),
        3 => t("Thu"),
        4 => t("Fri"),
        5 => t("Sat"),
        _ => t("Sun"),
    }
}

/// One clear sentence for a problem: what is wrong and what to do about it.
pub(super) fn workflow_problem_label(problem: &WorkflowProblem) -> String {
    match problem {
        WorkflowProblem::NoName => t("The workflow has no name. Give it one.").to_string(),
        WorkflowProblem::NoProject => {
            t("No project is chosen. Pick the project the workflow works on.").to_string()
        }
        WorkflowProblem::NoPrompt => {
            t("The author has no prompt. Write what it should do.").to_string()
        }
        WorkflowProblem::ReviewNoPrompt(index) => tf(
            "Review step {n} has no prompt. Write what the reviewer should check.",
            &[("n", &(index + 1).to_string())],
        ),
        WorkflowProblem::TooManyReviews => tf(
            "A workflow can have at most {max} review steps. Remove some.",
            &[("max", &MAX_REVIEW_STEPS.to_string())],
        ),
        WorkflowProblem::Preset { step, problem } => preset_problem_label(*step, *problem),
        WorkflowProblem::Override { step, error } => override_error_label(*step, *error),
        WorkflowProblem::TooManyPresses(step) => tf(
            "{step} presses Shift+Tab too many times. Use {max} or fewer.",
            &[
                ("step", &step_subject(*step)),
                ("max", &MAX_AUTO_MODE_PRESSES.to_string()),
            ],
        ),
        WorkflowProblem::TooManyFixRounds => tf(
            "A run can have at most {max} fix rounds. Lower the number.",
            &[("max", &MAX_FIX_ROUNDS.to_string())],
        ),
        WorkflowProblem::NoTimes => {
            t("No time of day is set. Add at least one, or choose another repeat.").to_string()
        }
        WorkflowProblem::BadTime => {
            t("A time of day is not a real time. Remove it and add it again as HH:MM.").to_string()
        }
        WorkflowProblem::IntervalTooShort => tf(
            "The repeat interval is too short. Use at least {min} minutes.",
            &[("min", &MIN_INTERVAL_MINUTES.to_string())],
        ),
        WorkflowProblem::ChainSelf => {
            t("A workflow cannot run after itself. Pick another workflow, or none.").to_string()
        }
        WorkflowProblem::ChainMissing => {
            t("The workflow this one runs after is gone. Pick another workflow, or none.")
                .to_string()
        }
        WorkflowProblem::ChainCycle => t(
            "These workflows would run after each other in a circle. Pick a different workflow, or none.",
        )
        .to_string(),
        WorkflowProblem::DraftPrNeedsWorktree => t(
            "A draft pull request needs its own worktree. Run in a new worktree, or leave the changes.",
        )
        .to_string(),
        WorkflowProblem::DraftPrNeedsReview => t(
            "A draft pull request opens when every review passes. Add a review step, or leave the changes.",
        )
        .to_string(),
        WorkflowProblem::TooManyCommands => tf(
            "A workflow can have at most {max} commands. Remove some.",
            &[("max", &MAX_COMMANDS.to_string())],
        ),
        WorkflowProblem::CommandBlank(index) => tf(
            "Command {n} has nothing to run. Write the command, or remove it.",
            &[("n", &(index + 1).to_string())],
        ),
        WorkflowProblem::CommandTooLong(index) => tf(
            "Command {n} is too long. Keep it to {max} characters, or put the script in a file in the project and run that.",
            &[
                ("n", &(index + 1).to_string()),
                ("max", &MAX_COMMAND_CHARS.to_string()),
            ],
        ),
        WorkflowProblem::CommandTimeout(index) => tf(
            "Command {n} has a time limit that is not allowed. Use 1 to {max} minutes.",
            &[
                ("n", &(index + 1).to_string()),
                ("max", &MAX_COMMAND_TIMEOUT_MINUTES.to_string()),
            ],
        ),
        WorkflowProblem::CommandNoReview(index) => tf(
            "Command {n} runs before a review step that is gone. Pick another place for it, or remove it.",
            &[("n", &(index + 1).to_string())],
        ),
    }
}

fn preset_problem_label(step: StepRef, problem: PresetProblem) -> String {
    let subject = step_subject(step);
    let args = [("step", subject.as_str())];
    match problem {
        PresetProblem::Unset => tf("{step} has no agent. Pick one.", &args),
        PresetProblem::Missing => tf(
            "{step} uses an agent that is not on this computer. Pick another.",
            &args,
        ),
        PresetProblem::NotTerminal => tf(
            "{step} uses a browser, not an agent. Pick an agent that runs in a terminal.",
            &args,
        ),
        PresetProblem::NoProgram => tf(
            "{step} uses the default shell, not an agent. Pick an agent such as Claude or Codex.",
            &args,
        ),
        PresetProblem::Unverified => tf(
            "{step} uses an agent a workflow cannot run. Pick a Claude, Codex, Grok or Antigravity agent.",
            &args,
        ),
    }
}

fn override_error_label(step: StepRef, error: OverrideError) -> String {
    let (OverrideError::BadValue(param)
    | OverrideError::NoProgram(param)
    | OverrideError::NoFlag(param)) = error;
    let what = match param {
        LaunchParam::Model => t("model"),
        LaunchParam::Effort => t("effort"),
    };
    let subject = step_subject(step);
    let args = [("step", subject.as_str()), ("what", &*what)];
    match error {
        OverrideError::BadValue(_) => tf(
            "{step}: the {what} is not valid. Use letters, digits and . _ : / @ + - only, up to 64 characters, or leave it empty.",
            &args,
        ),
        OverrideError::NoProgram(_) => tf(
            "{step}: this agent has no program to pass a {what} to. Pick another agent, or leave the {what} empty.",
            &args,
        ),
        OverrideError::NoFlag(_) => tf(
            "{step}: this agent has no {what} option set, so a {what} cannot be passed. Leave it empty, or set the option in Settings → Agents.",
            &args,
        ),
    }
}

/// A one-line summary of a schedule: `Manual`, `Every 30 min`, `Every 2 h` or
/// `At 02:00, 14:00`, with the days appended when it is not every day
/// (`… on weekdays`, `… on Mon, Wed`). A manual schedule has no days to say.
pub(super) fn schedule_summary(schedule: &WorkflowSchedule) -> String {
    let when = match &schedule.trigger {
        Trigger::Manual => return t("Manual").to_string(),
        Trigger::EveryMinutes { minutes } => tf("Every {n} min", &[("n", &minutes.to_string())]),
        Trigger::EveryHours { hours } => tf("Every {n} h", &[("n", &hours.to_string())]),
        Trigger::At { times } if times.is_empty() => t("At no time yet").to_string(),
        Trigger::At { times } => {
            let times: Vec<String> = times
                .iter()
                .map(|time| format!("{:02}:{:02}", time.hour, time.minute))
                .collect();
            tf("At {times}", &[("times", &times.join(", "))])
        }
    };
    if schedule.days.is_every_day() {
        return when;
    }
    tf(
        "{when} on {days}",
        &[("when", &when), ("days", &days_label(schedule.days))],
    )
}

/// The days of a mask that is not every day, for the end of a sentence.
fn days_label(days: DayMask) -> String {
    match days.0 & 0b0111_1111 {
        0b0001_1111 => t("weekdays").to_string(),
        0b0110_0000 => t("weekends").to_string(),
        bits => (0..7u8)
            .filter(|day| bits & (1 << day) != 0)
            .map(|day| weekday_short(day).to_string())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

// --- Runs ----------------------------------------------------------------------

/// How the colour of an outcome's tag is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutcomeTone {
    Success,
    Warning,
    Danger,
    Neutral,
}

/// How a run ended, in a few words, for its tag.
pub(super) fn outcome_label(outcome: RunOutcome) -> String {
    match outcome {
        RunOutcome::Passed => t("Passed").to_string(),
        RunOutcome::ChangesRequested => t("Changes requested").to_string(),
        RunOutcome::Unreviewed => t("Finished, not reviewed").to_string(),
        RunOutcome::NoChanges => t("No changes").to_string(),
        RunOutcome::NeedsAttention(_) => t("Needs you").to_string(),
        RunOutcome::Failed(FailReason::Command(_)) => t("Command failed").to_string(),
        RunOutcome::Failed(_) => t("Could not start").to_string(),
        RunOutcome::Interrupted(InterruptReason::Stopped) => t("Stopped").to_string(),
        RunOutcome::Interrupted(InterruptReason::Quit | InterruptReason::Crashed) => {
            t("Interrupted").to_string()
        }
    }
}

/// The colour family of an outcome's tag.
pub(super) fn outcome_tone(outcome: RunOutcome) -> OutcomeTone {
    match outcome {
        RunOutcome::Passed => OutcomeTone::Success,
        RunOutcome::ChangesRequested | RunOutcome::NeedsAttention(_) => OutcomeTone::Warning,
        RunOutcome::Failed(_) => OutcomeTone::Danger,
        RunOutcome::Unreviewed | RunOutcome::NoChanges | RunOutcome::Interrupted(_) => {
            OutcomeTone::Neutral
        }
    }
}

/// One plain sentence on what happened to a run that needs a person, and what to
/// do about it. `None` for every outcome that is not a `NeedsAttention` or a
/// `Failed`: those say what happened in the run's own summary.
pub(super) fn attention_detail(outcome: RunOutcome) -> Option<String> {
    match outcome {
        RunOutcome::NeedsAttention(attention) => Some(attention_sentence(attention)),
        RunOutcome::Failed(reason) => Some(failure_sentence(reason)),
        RunOutcome::Passed
        | RunOutcome::ChangesRequested
        | RunOutcome::Unreviewed
        | RunOutcome::NoChanges
        | RunOutcome::Interrupted(_) => None,
    }
}

fn attention_sentence(attention: Attention) -> String {
    match attention {
        Attention::Step { end, .. } => turn_end_sentence(end),
        Attention::VerdictMissing { .. } => {
            t("The reviewer gave no verdict. Read its pane, then run the workflow again.")
                .to_string()
        }
        Attention::ChangeCheckFailed => t(
            "Git could not say whether the agent changed anything. Check the project folder, then run the workflow again.",
        )
        .to_string(),
        Attention::FixNotSent => t(
            "The fix instruction could not be sent, because the author's pane was busy or held unsent text. Clear that pane, then run the workflow again.",
        )
        .to_string(),
    }
}

fn failure_sentence(reason: FailReason) -> String {
    match reason {
        FailReason::Prepare => t(
            "The worktree could not be made. Check that the project is a git repository with at least one commit, then run the workflow again.",
        )
        .to_string(),
        FailReason::Spawn(_) => t(
            "The agent's pane could not be opened. Check the agent's settings, then run the workflow again.",
        )
        .to_string(),
        FailReason::Command(_) => t(
            "A command that stops the workflow when it fails did fail. Read its output in the run's steps and look over the run's folder, then run the workflow again.",
        )
        .to_string(),
    }
}

/// What a turn that did not end well means for the person.
fn turn_end_sentence(end: TurnEnd) -> String {
    match end {
        TurnEnd::Settled => t(
            "The agent finished, but the run could not carry on from there. Read its pane, then run the workflow again.",
        )
        .to_string(),
        TurnEnd::NotDelivered(failure) => delivery_sentence(failure),
        TurnEnd::TimedOut => t(
            "The step ran past its time limit. Read the agent's pane, raise the limit in the workflow's settings if it needs longer, then run the workflow again.",
        )
        .to_string(),
        TurnEnd::Lost(LostReason::Closed) => t(
            "The agent's pane was closed before the step finished. Leave a run's panes open, then run the workflow again.",
        )
        .to_string(),
        TurnEnd::Lost(LostReason::Relaunched) => {
            t("The agent's pane was relaunched during the run. Run the workflow again.").to_string()
        }
        TurnEnd::Lost(LostReason::ConversationSwitched) => t(
            "The agent switched to another conversation, so the run lost track of it. Run the workflow again.",
        )
        .to_string(),
        TurnEnd::Lost(LostReason::NeverStarted) => t(
            "The agent never started the step. Open its pane to see why, then run the workflow again.",
        )
        .to_string(),
        TurnEnd::Exited => t(
            "The agent exited before the step finished. Read its pane to see why, then run the workflow again.",
        )
        .to_string(),
    }
}

fn delivery_sentence(failure: DeliveryFailure) -> String {
    match failure {
        DeliveryFailure::NotReady => t(
            "The agent never showed it was ready for input, so the prompt was not sent. Open its pane to see why, then run the workflow again.",
        )
        .to_string(),
        DeliveryFailure::NotAccepted => t(
            "The agent did not accept the prompt. Open its pane to see why, then run the workflow again.",
        )
        .to_string(),
        DeliveryFailure::WriteFailed => {
            t("The prompt could not be typed into the agent's pane. Run the workflow again.")
                .to_string()
        }
        DeliveryFailure::UnsupportedProvider => t(
            "This agent has no verified way to take a prompt from a workflow. Pick a Claude, Codex, Grok or Antigravity agent for the step.",
        )
        .to_string(),
        DeliveryFailure::Cancelled => {
            t("The step was cancelled before its prompt went in. Run the workflow again.")
                .to_string()
        }
        DeliveryFailure::FolderTrust => t(
            "The agent asked whether to trust this folder. Open that agent once in this project, trust the folder, then run the workflow again.",
        )
        .to_string(),
        DeliveryFailure::AgentUpdate => t(
            "The agent wanted to update itself first. Open that agent once, let it update, then run the workflow again.",
        )
        .to_string(),
        DeliveryFailure::Login => t(
            "The agent asked you to log in. Open that agent once, log in, then run the workflow again.",
        )
        .to_string(),
        DeliveryFailure::Busy => t(
            "The agent was busy, so the instruction was not typed. Wait until it is idle, then run the workflow again.",
        )
        .to_string(),
    }
}

/// How a step's turn ended, in a few words.
pub(super) fn turn_end_label(end: TurnEnd) -> String {
    match end {
        TurnEnd::Settled => t("Finished").to_string(),
        TurnEnd::NotDelivered(_) => t("Prompt not delivered").to_string(),
        TurnEnd::TimedOut => t("Timed out").to_string(),
        TurnEnd::Lost(LostReason::Closed) => t("Pane closed").to_string(),
        TurnEnd::Lost(LostReason::Relaunched) => t("Pane relaunched").to_string(),
        TurnEnd::Lost(LostReason::ConversationSwitched) => t("Switched conversation").to_string(),
        TurnEnd::Lost(LostReason::NeverStarted) => t("Never started").to_string(),
        TurnEnd::Exited => t("Exited").to_string(),
    }
}

/// How a command step ended, in a few words. An exit with code 0 is plain
/// `exit 0`; everything else says in words what went wrong.
pub(super) fn command_end_label(end: CommandEnd) -> String {
    match end {
        CommandEnd::Exited(0) => t("exit 0").to_string(),
        CommandEnd::Exited(code) => tf(
            "Failed with exit code {code}",
            &[("code", &code.to_string())],
        ),
        CommandEnd::TimedOut => t("Timed out").to_string(),
        CommandEnd::NotStarted => t("Could not start").to_string(),
        CommandEnd::Killed => t("Stopped").to_string(),
    }
}

/// Which command a run that a command ended is said to have been ended by.
pub(super) fn failed_command_label(name: &str) -> String {
    tf("Stopped by command “{name}”", &[("name", name)])
}

/// What a review decided.
pub(super) fn verdict_label(verdict: Verdict) -> String {
    match verdict {
        Verdict::Pass => t("Pass").to_string(),
        Verdict::Changes => t("Changes requested").to_string(),
        Verdict::Missing => t("No verdict").to_string(),
    }
}

/// What a step of a run is called in its list of steps.
pub(super) fn step_kind_label(kind: StepKind) -> String {
    match kind {
        StepKind::Author => t("Author").to_string(),
        StepKind::Review { step, .. } => tf("Review {n}", &[("n", &(step + 1).to_string())]),
        StepKind::Fix { round } => tf("Fix round {n}", &[("n", &round.to_string())]),
        StepKind::Command => t("Command").to_string(),
    }
}

/// Where a run in flight is up to.
pub(super) fn phase_label(phase: Phase) -> String {
    match phase {
        Phase::Preparing => t("Preparing").to_string(),
        Phase::Author => t("Author working").to_string(),
        Phase::CheckingChanges | Phase::CheckingFailedCommand(_) => {
            t("Checking changes").to_string()
        }
        Phase::Review { step, .. } => tf("Review {n}", &[("n", &(step + 1).to_string())]),
        Phase::ReadingVerdict { step, .. } => {
            tf("Reading review {n}", &[("n", &(step + 1).to_string())])
        }
        Phase::Fixing { round, .. } => tf("Fixing (round {n})", &[("n", &round.to_string())]),
        Phase::Command(_) => t("Running a command").to_string(),
        Phase::Publishing(PublishStage::Commit) => t("Committing").to_string(),
        Phase::Publishing(PublishStage::Push) => t("Pushing").to_string(),
        Phase::Publishing(PublishStage::PullRequest) => t("Opening pull request").to_string(),
        Phase::Done => t("Wrapping up").to_string(),
    }
}

/// What started a run.
pub(super) fn trigger_label(trigger: RunTrigger) -> String {
    match trigger {
        RunTrigger::Schedule => t("Scheduled").to_string(),
        RunTrigger::Chain => t("After another workflow").to_string(),
        RunTrigger::Manual => t("Started by hand").to_string(),
        RunTrigger::Control => t("From the command line").to_string(),
    }
}

/// Why a due run did not start.
pub(super) fn skip_label(reason: SkipReason) -> String {
    match reason {
        SkipReason::Paused => t("Skipped: paused").to_string(),
        SkipReason::DailyLimit => t("Skipped: daily limit reached").to_string(),
        SkipReason::Backlog => t("Skipped: too many kept worktrees").to_string(),
        SkipReason::Unchanged => t("Skipped: project unchanged").to_string(),
        SkipReason::Running => t("Skipped: already running").to_string(),
        SkipReason::Busy => t("Skipped: another workflow is using the project").to_string(),
    }
}

/// Why pressing Run now did not start a run, in a sentence.
pub(super) fn start_refusal_label(refusal: &StartRefusal) -> String {
    match refusal {
        StartRefusal::ProjectNotOpen => {
            t("The workflow's project is not open in this window.").to_string()
        }
        StartRefusal::RemoteProject => t("A workflow cannot run on a remote project.").to_string(),
        StartRefusal::CannotRun(problems) => first_problem_label(problems).unwrap_or_else(|| {
            t("The workflow cannot run until its problems are fixed.").to_string()
        }),
        StartRefusal::Skip(SkipReason::Running) => {
            t("This workflow already has a run in progress.").to_string()
        }
        StartRefusal::Skip(SkipReason::Paused) => {
            t("All workflows are paused. Resume them first.").to_string()
        }
        StartRefusal::Skip(SkipReason::DailyLimit) => {
            t("This workflow has used its runs for today.").to_string()
        }
        StartRefusal::Skip(SkipReason::Backlog) => {
            t("Too many worktrees from earlier runs are still kept. Merge what you need from them, then discard some.").to_string()
        }
        StartRefusal::Skip(SkipReason::Unchanged) => {
            t("The project has not changed since the last run.").to_string()
        }
        StartRefusal::Skip(SkipReason::Busy) => {
            t("Another workflow is running in place on this project.").to_string()
        }
    }
}

// --- Starter templates -----------------------------------------------------------

/// What a starter template is called, which is also the name its workflow starts
/// with.
pub(super) fn template_label(template: WorkflowTemplate) -> String {
    match template {
        WorkflowTemplate::NightlyTestFixer => t("Nightly test fixer").to_string(),
        WorkflowTemplate::DependencyUpdate => t("Dependency update").to_string(),
        WorkflowTemplate::DocsDriftCheck => t("Docs drift check").to_string(),
        WorkflowTemplate::SecuritySweep => t("Security sweep").to_string(),
    }
}

/// One sentence on what a starter template does and when it runs.
pub(super) fn template_description(template: WorkflowTemplate) -> String {
    match template {
        WorkflowTemplate::NightlyTestFixer => {
            t("Runs the tests every night and fixes what fails.").to_string()
        }
        WorkflowTemplate::DependencyUpdate => {
            t("Updates the project's dependencies every Monday and checks that it still builds and passes.")
                .to_string()
        }
        WorkflowTemplate::DocsDriftCheck => {
            t("Fixes documentation that no longer matches the code, every weekday.").to_string()
        }
        WorkflowTemplate::SecuritySweep => {
            t("Looks for security problems every Sunday and fixes the clear ones.").to_string()
        }
    }
}

// --- Team workflows ---------------------------------------------------------------

/// One watched part of a team's workflow, as the end of "its … changed".
pub(super) fn workflow_change_label(change: WorkflowChange) -> String {
    match change {
        WorkflowChange::Prompt => t("prompt").to_string(),
        WorkflowChange::Author => t("author agent").to_string(),
        WorkflowChange::Reviews => t("review steps").to_string(),
        WorkflowChange::Commands => t("commands").to_string(),
        WorkflowChange::FixRounds => t("fix rounds").to_string(),
        WorkflowChange::Schedule => t("schedule").to_string(),
        WorkflowChange::OnlyWhenChanged => t("“only when the project changed” setting").to_string(),
        WorkflowChange::RunsPerDay => t("daily limit").to_string(),
        WorkflowChange::StepTimeout => t("step time limit").to_string(),
        WorkflowChange::KeepPanes => t("setting for keeping panes open").to_string(),
    }
}

/// The parts of a team's workflow that changed, in one list: `prompt, schedule`.
pub(super) fn workflow_changes_label(changes: &[WorkflowChange]) -> String {
    changes
        .iter()
        .map(|change| workflow_change_label(*change))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Where a team's workflow stands on this computer, in a sentence. `reviews` are
/// the steps of the workflow it is the status of, which say which review has no
/// agent.
pub(super) fn shared_status_label(status: &SharedWorkflowStatus, reviews: &[ReviewStep]) -> String {
    match status {
        SharedWorkflowStatus::On => t("Switched on").to_string(),
        SharedWorkflowStatus::Off => t("Switched off").to_string(),
        SharedWorkflowStatus::Changed(changes) if changes.is_empty() => {
            t("Changed by the team. Review it to switch it on again.").to_string()
        }
        SharedWorkflowStatus::Changed(changes) => tf(
            "Changed by the team: its {changes} changed. Review it to switch it on again.",
            &[("changes", &workflow_changes_label(changes))],
        ),
        SharedWorkflowStatus::Gone => t("No longer shared by the team").to_string(),
        SharedWorkflowStatus::Unavailable => {
            t("The team's workflows are not loaded here").to_string()
        }
        SharedWorkflowStatus::NoAgent { review } => {
            let step = match review {
                None => Some(StepRef::Author),
                Some(id) => reviews
                    .iter()
                    .position(|review| review.id == *id)
                    .map(StepRef::Review),
            };
            match step {
                Some(step) => tf(
                    "{step} has no agent on this computer. Pick one when you review it.",
                    &[("step", &step_label(step))],
                ),
                None => t("A step has no agent on this computer. Pick one when you review it.")
                    .to_string(),
            }
        }
        SharedWorkflowStatus::Invalid(problems) => {
            first_problem_label(problems).unwrap_or_else(|| {
                t("The workflow cannot run until its problems are fixed.").to_string()
            })
        }
    }
}

// --- Times -----------------------------------------------------------------------

/// How long ago `at` was, as of `now`, both in unix seconds: `just now`,
/// `5 min ago`, `6 h ago`, `3 d ago`. A time in the future reads as just now.
pub(super) fn time_since(at: u64, now: u64) -> String {
    let secs = now.saturating_sub(at);
    if secs < 90 {
        t("just now").to_string()
    } else if secs < 3_600 {
        tf("{n} min ago", &[("n", &(secs / 60).to_string())])
    } else if secs < 86_400 {
        tf("{n} h ago", &[("n", &(secs / 3_600).to_string())])
    } else {
        tf("{n} d ago", &[("n", &(secs / 86_400).to_string())])
    }
}

/// How long until `at`, as of `now`, both in unix seconds: `in 5 min`, `in 5 h`,
/// `in 3 d`, or `due now` when it has come.
pub(super) fn time_until(at: u64, now: u64) -> String {
    let seconds = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    relative_due(seconds(at), seconds(now))
}

/// A length of time as a clock: `04:07`, or `1:15:03` from an hour on.
pub(super) fn elapsed_label(secs: u64) -> String {
    let (hours, minutes, seconds) = (secs / 3_600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// How many files a run changed.
pub(super) fn files_changed_label(count: u32) -> String {
    tn(
        "{n} file changed",
        "{n} files changed",
        count as usize,
        &[("n", &count.to_string())],
    )
}

/// The history row's text: how many runs there are.
pub(super) fn history_label(count: usize) -> String {
    tn(
        "History · {count} run",
        "History · {count} runs",
        count,
        &[("count", &count.to_string())],
    )
}

#[cfg(test)]
mod tests {
    use super::{
        first_problem_label, schedule_summary, step_label, weekday_short, workflow_problem_label,
    };
    use muxel_core::workflow::{
        DayMask, PresetProblem, StepRef, TimeOfDay, Trigger, WorkflowProblem, WorkflowSchedule,
    };
    use muxel_core::{LaunchParam, OverrideError};

    /// One of every problem, with each step and each kind of preset problem.
    /// The match makes a new variant a compile error here, so it gets a case.
    fn every_problem() -> Vec<WorkflowProblem> {
        let steps = [StepRef::Author, StepRef::Review(0), StepRef::Review(1)];
        let mut all = vec![
            WorkflowProblem::NoName,
            WorkflowProblem::NoProject,
            WorkflowProblem::NoPrompt,
            WorkflowProblem::ReviewNoPrompt(1),
            WorkflowProblem::TooManyReviews,
            WorkflowProblem::TooManyFixRounds,
            WorkflowProblem::NoTimes,
            WorkflowProblem::BadTime,
            WorkflowProblem::IntervalTooShort,
            WorkflowProblem::ChainSelf,
            WorkflowProblem::ChainMissing,
            WorkflowProblem::ChainCycle,
            WorkflowProblem::DraftPrNeedsWorktree,
            WorkflowProblem::DraftPrNeedsReview,
            WorkflowProblem::TooManyCommands,
            WorkflowProblem::CommandBlank(1),
            WorkflowProblem::CommandTooLong(1),
            WorkflowProblem::CommandTimeout(1),
            WorkflowProblem::CommandNoReview(1),
        ];
        for step in steps {
            all.push(WorkflowProblem::TooManyPresses(step));
            for problem in [
                PresetProblem::Unset,
                PresetProblem::Missing,
                PresetProblem::NotTerminal,
                PresetProblem::NoProgram,
                PresetProblem::Unverified,
            ] {
                all.push(WorkflowProblem::Preset { step, problem });
            }
            for param in [LaunchParam::Model, LaunchParam::Effort] {
                for error in [
                    OverrideError::BadValue(param),
                    OverrideError::NoProgram(param),
                    OverrideError::NoFlag(param),
                ] {
                    all.push(WorkflowProblem::Override { step, error });
                }
            }
        }
        for problem in &all {
            match problem {
                WorkflowProblem::NoName
                | WorkflowProblem::NoProject
                | WorkflowProblem::NoPrompt
                | WorkflowProblem::ReviewNoPrompt(_)
                | WorkflowProblem::TooManyReviews
                | WorkflowProblem::Preset { .. }
                | WorkflowProblem::Override { .. }
                | WorkflowProblem::TooManyPresses(_)
                | WorkflowProblem::TooManyFixRounds
                | WorkflowProblem::NoTimes
                | WorkflowProblem::BadTime
                | WorkflowProblem::IntervalTooShort
                | WorkflowProblem::ChainSelf
                | WorkflowProblem::ChainMissing
                | WorkflowProblem::ChainCycle
                | WorkflowProblem::DraftPrNeedsWorktree
                | WorkflowProblem::DraftPrNeedsReview
                | WorkflowProblem::TooManyCommands
                | WorkflowProblem::CommandBlank(_)
                | WorkflowProblem::CommandTooLong(_)
                | WorkflowProblem::CommandTimeout(_)
                | WorkflowProblem::CommandNoReview(_) => {}
            }
        }
        all
    }

    fn at(times: &[(u8, u8)], days: DayMask) -> WorkflowSchedule {
        WorkflowSchedule {
            trigger: Trigger::At {
                times: times
                    .iter()
                    .map(|(hour, minute)| TimeOfDay {
                        hour: *hour,
                        minute: *minute,
                    })
                    .collect(),
            },
            days,
        }
    }

    #[test]
    fn every_problem_has_a_sentence() {
        for problem in every_problem() {
            let label = workflow_problem_label(&problem);
            assert!(!label.trim().is_empty(), "{problem:?}");
            assert!(
                !label.contains('{'),
                "{problem:?} left a placeholder: {label}"
            );
        }
    }

    #[test]
    fn a_step_problem_names_its_step() {
        let author = workflow_problem_label(&WorkflowProblem::Preset {
            step: StepRef::Author,
            problem: PresetProblem::Unset,
        });
        let second = workflow_problem_label(&WorkflowProblem::Preset {
            step: StepRef::Review(1),
            problem: PresetProblem::Unset,
        });
        assert_ne!(author, second);
        // Reviews are counted from 1 for a person.
        assert!(second.contains('2'), "{second}");
        assert!(workflow_problem_label(&WorkflowProblem::ReviewNoPrompt(1)).contains('2'));
    }

    #[test]
    fn the_first_problem_is_the_first_in_the_list() {
        assert_eq!(first_problem_label(&[]), None);
        let problems = [WorkflowProblem::NoName, WorkflowProblem::NoPrompt];
        assert_eq!(
            first_problem_label(&problems),
            Some(workflow_problem_label(&WorkflowProblem::NoName))
        );
    }

    #[test]
    fn every_kind_of_schedule_has_a_summary() {
        let every = DayMask::EVERY_DAY;
        let schedules = [
            WorkflowSchedule::default(),
            WorkflowSchedule {
                trigger: Trigger::EveryMinutes { minutes: 30 },
                days: every,
            },
            WorkflowSchedule {
                trigger: Trigger::EveryHours { hours: 2 },
                days: DayMask::WEEKDAYS,
            },
            at(&[(2, 0), (14, 0)], every),
            at(&[], every),
            at(&[(9, 30)], DayMask(0b0000_0101)),
            at(&[(9, 30)], DayMask(0b0110_0000)),
        ];
        for schedule in &schedules {
            let summary = schedule_summary(schedule);
            assert!(!summary.trim().is_empty(), "{schedule:?}");
            assert!(!summary.contains('{'), "{schedule:?}: {summary}");
        }
    }

    #[test]
    fn a_summary_carries_the_numbers_times_and_days() {
        let every = DayMask::EVERY_DAY;
        let minutes = WorkflowSchedule {
            trigger: Trigger::EveryMinutes { minutes: 45 },
            days: every,
        };
        assert!(schedule_summary(&minutes).contains("45"));
        let hours = WorkflowSchedule {
            trigger: Trigger::EveryHours { hours: 6 },
            days: every,
        };
        assert!(schedule_summary(&hours).contains('6'));
        let times = schedule_summary(&at(&[(2, 0), (14, 5)], every));
        assert!(
            times.contains("02:00") && times.contains("14:05"),
            "{times}"
        );
        // Every day says nothing of days; anything else does, and differently.
        let all = schedule_summary(&at(&[(9, 0)], every));
        let weekdays = schedule_summary(&at(&[(9, 0)], DayMask::WEEKDAYS));
        let mon_wed = schedule_summary(&at(&[(9, 0)], DayMask(0b0000_0101)));
        assert!(weekdays.len() > all.len() && mon_wed.len() > all.len());
        assert_ne!(weekdays, mon_wed);
        assert!(mon_wed.contains(&*weekday_short(0)));
        assert!(mon_wed.contains(&*weekday_short(2)));
        assert!(!mon_wed.contains(&*weekday_short(1)));
        // All seven bits is every day however it is stored.
        assert_eq!(schedule_summary(&at(&[(9, 0)], DayMask(0x7f))), all);
        // A manual schedule has no days to say.
        let manual = WorkflowSchedule {
            trigger: Trigger::Manual,
            days: DayMask::WEEKDAYS,
        };
        assert_eq!(
            schedule_summary(&manual),
            schedule_summary(&WorkflowSchedule::default())
        );
    }

    #[test]
    fn weekdays_and_steps_are_named() {
        let names: Vec<String> = (0..7).map(|day| weekday_short(day).to_string()).collect();
        assert!(names.iter().all(|name| !name.is_empty()));
        for (index, name) in names.iter().enumerate() {
            assert!(!names[..index].contains(name), "{name} repeats");
        }
        assert_ne!(step_label(StepRef::Author), step_label(StepRef::Review(0)));
        assert_ne!(
            step_label(StepRef::Review(0)),
            step_label(StepRef::Review(1))
        );
        assert!(step_label(StepRef::Review(0)).contains('1'));
    }
}

#[cfg(test)]
mod run_tests {
    use super::{
        OutcomeTone, attention_detail, command_end_label, command_label, command_slot_label,
        elapsed_label, failed_command_label, files_changed_label, history_label, outcome_label,
        outcome_tone, phase_label, skip_label, start_refusal_label, step_kind_label, time_since,
        time_until, trigger_label, turn_end_label, verdict_label,
    };
    use crate::workflow_engine::StartRefusal;
    use muxel_core::workflow::CommandSlot;
    use muxel_core::workflow::command::CommandEnd;
    use muxel_core::workflow::run::{
        Attention, DeliveryFailure, FailReason, InterruptReason, LostReason, Phase, PublishStage,
        RunOutcome, RunTrigger, SkipReason, StepKind, TurnEnd,
    };
    use muxel_core::workflow::verdict::Verdict;
    use muxel_core::workflow::{PresetProblem, StepRef, WorkflowProblem};
    use std::collections::HashSet;
    use uuid::Uuid;

    const DELIVERY: [DeliveryFailure; 9] = [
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

    const LOST: [LostReason; 4] = [
        LostReason::Closed,
        LostReason::Relaunched,
        LostReason::ConversationSwitched,
        LostReason::NeverStarted,
    ];

    const KINDS: [StepKind; 4] = [
        StepKind::Author,
        StepKind::Review {
            step: 0,
            attempt: 1,
        },
        StepKind::Review {
            step: 2,
            attempt: 2,
        },
        StepKind::Fix { round: 1 },
    ];

    /// Every way a turn can end.
    fn turn_ends() -> Vec<TurnEnd> {
        let mut all = vec![TurnEnd::Settled, TurnEnd::TimedOut, TurnEnd::Exited];
        all.extend(DELIVERY.map(TurnEnd::NotDelivered));
        all.extend(LOST.map(TurnEnd::Lost));
        all
    }

    /// Every outcome, the data-bearing ones with each of their values.
    fn outcomes() -> Vec<RunOutcome> {
        let mut all = vec![
            RunOutcome::Passed,
            RunOutcome::ChangesRequested,
            RunOutcome::Unreviewed,
            RunOutcome::NoChanges,
            RunOutcome::Interrupted(InterruptReason::Stopped),
            RunOutcome::Interrupted(InterruptReason::Quit),
            RunOutcome::Interrupted(InterruptReason::Crashed),
            RunOutcome::Failed(FailReason::Prepare),
            RunOutcome::NeedsAttention(Attention::VerdictMissing { step: 0 }),
            RunOutcome::NeedsAttention(Attention::ChangeCheckFailed),
            RunOutcome::NeedsAttention(Attention::FixNotSent),
        ];
        for kind in KINDS {
            all.push(RunOutcome::Failed(FailReason::Spawn(kind)));
            for end in turn_ends() {
                all.push(RunOutcome::NeedsAttention(Attention::Step { kind, end }));
            }
        }
        all
    }

    fn phases() -> Vec<Phase> {
        vec![
            Phase::Preparing,
            Phase::Author,
            Phase::CheckingChanges,
            Phase::Review {
                step: 0,
                attempt: 1,
            },
            Phase::ReadingVerdict {
                step: 1,
                attempt: 1,
            },
            Phase::Fixing { step: 0, round: 2 },
            Phase::Publishing(PublishStage::Commit),
            Phase::Publishing(PublishStage::Push),
            Phase::Publishing(PublishStage::PullRequest),
            Phase::Done,
        ]
    }

    fn assert_text(text: &str, what: &str) {
        assert!(!text.trim().is_empty(), "{what} is empty");
        assert!(!text.contains('{'), "{what} left a placeholder: {text}");
    }

    #[test]
    fn command_steps_have_words_for_their_step_phase_and_failure() {
        assert_text(&step_kind_label(StepKind::Command), "a command step");
        let outcome = RunOutcome::Failed(FailReason::Command(1));
        assert_text(&outcome_label(outcome), "a failed command's outcome");
        assert_text(
            &attention_detail(outcome).expect("a sentence"),
            "a failed command's sentence",
        );
        // A person is told what is going on while a command runs, and while git
        // is asked what a failed one left behind: the same words as the author's
        // own check.
        assert_text(&phase_label(Phase::Command(0)), "a command running");
        assert_eq!(
            phase_label(Phase::CheckingFailedCommand(0)),
            phase_label(Phase::CheckingChanges)
        );
        assert_ne!(phase_label(Phase::Command(0)), phase_label(Phase::Author));
    }

    #[test]
    fn each_way_a_command_ends_is_said_in_words_and_exit_0_plainly() {
        assert_eq!(command_end_label(CommandEnd::Exited(0)), "exit 0");
        let said: Vec<String> = [
            CommandEnd::Exited(0),
            CommandEnd::Exited(1),
            CommandEnd::Exited(101),
            CommandEnd::Exited(-1),
            CommandEnd::TimedOut,
            CommandEnd::NotStarted,
            CommandEnd::Killed,
        ]
        .into_iter()
        .map(command_end_label)
        .collect();
        for (index, text) in said.iter().enumerate() {
            assert_text(text, "a command's end");
            assert!(!said[..index].contains(text), "{text} is said twice");
        }
        // The code is in the words for any other.
        assert!(said[1].contains('1') && said[2].contains("101") && said[3].contains("-1"));
        assert!(said[1..4].iter().all(|text| !text.contains("exit 0")));
        // And what is the matter, otherwise.
        assert!(said[4].to_lowercase().contains("timed out"), "{}", said[4]);
        assert!(said[5].to_lowercase().contains("start"), "{}", said[5]);
        assert!(said[6].to_lowercase().contains("stop"), "{}", said[6]);
    }

    #[test]
    fn a_command_is_named_by_its_number_and_where_it_runs_by_a_phrase() {
        assert_eq!(command_label(0), "Command 1");
        assert_eq!(command_label(3), "Command 4");
        let look = Uuid::from_u128(0xA1);
        let check = Uuid::from_u128(0xA2);
        let reviews = [(look, "  Look "), (check, "")];
        let says = |slot| command_slot_label(slot, reviews);
        assert_eq!(says(CommandSlot::Author), "Before the author");
        assert_eq!(says(CommandSlot::End), "At the end of the run");
        // A review is named by its name, else by its number.
        assert_eq!(says(CommandSlot::Review { id: look }), "Before Look");
        assert_eq!(says(CommandSlot::Review { id: check }), "Before Review 2");
        // One that is not there is said not to be.
        let gone = says(CommandSlot::Review {
            id: Uuid::from_u128(9),
        });
        assert_text(&gone, "a review that is gone");
        assert!(gone.contains("gone"), "{gone}");
        assert_eq!(
            failed_command_label("cargo test"),
            "Stopped by command “cargo test”"
        );
    }

    #[test]
    fn every_outcome_has_a_label_and_a_tone() {
        for outcome in outcomes() {
            assert_text(&outcome_label(outcome), &format!("{outcome:?}"));
            let tone = outcome_tone(outcome);
            if outcome == RunOutcome::Passed {
                assert_eq!(tone, OutcomeTone::Success);
            }
            if matches!(outcome, RunOutcome::Failed(_)) {
                assert_eq!(tone, OutcomeTone::Danger);
            }
        }
        // The tags a person tells apart at a glance are told apart in words too.
        let labels: HashSet<String> = [
            RunOutcome::Passed,
            RunOutcome::ChangesRequested,
            RunOutcome::Unreviewed,
            RunOutcome::NoChanges,
            RunOutcome::NeedsAttention(Attention::FixNotSent),
            RunOutcome::Failed(FailReason::Prepare),
            RunOutcome::Interrupted(InterruptReason::Stopped),
            RunOutcome::Interrupted(InterruptReason::Quit),
        ]
        .into_iter()
        .map(outcome_label)
        .collect();
        assert_eq!(labels.len(), 8);
        // A quit and a crash are both just an interruption to the person.
        assert_eq!(
            outcome_label(RunOutcome::Interrupted(InterruptReason::Quit)),
            outcome_label(RunOutcome::Interrupted(InterruptReason::Crashed))
        );
    }

    #[test]
    fn a_run_that_needs_a_person_says_what_to_do() {
        for outcome in outcomes() {
            let detail = attention_detail(outcome);
            if matches!(
                outcome,
                RunOutcome::NeedsAttention(_) | RunOutcome::Failed(_)
            ) {
                let detail = detail.unwrap_or_else(|| panic!("{outcome:?} has no explanation"));
                assert_text(&detail, &format!("{outcome:?}"));
            } else {
                assert_eq!(detail, None, "{outcome:?}");
            }
        }
    }

    #[test]
    fn each_way_a_prompt_fails_or_a_pane_is_lost_reads_differently() {
        let sentence = |end| {
            attention_detail(RunOutcome::NeedsAttention(Attention::Step {
                kind: StepKind::Author,
                end,
            }))
            .expect("a step that ended badly is explained")
        };
        let delivery: HashSet<String> = DELIVERY
            .into_iter()
            .map(|failure| sentence(TurnEnd::NotDelivered(failure)))
            .collect();
        assert_eq!(delivery.len(), DELIVERY.len());
        let lost: HashSet<String> = LOST
            .into_iter()
            .map(|reason| sentence(TurnEnd::Lost(reason)))
            .collect();
        assert_eq!(lost.len(), LOST.len());
        let others: HashSet<String> = [TurnEnd::Settled, TurnEnd::TimedOut, TurnEnd::Exited]
            .into_iter()
            .map(sentence)
            .collect();
        assert_eq!(others.len(), 3);
        assert!(delivery.is_disjoint(&lost) && delivery.is_disjoint(&others));
    }

    #[test]
    fn every_turn_end_and_verdict_has_a_label() {
        for end in turn_ends() {
            assert_text(&turn_end_label(end), &format!("{end:?}"));
        }
        for verdict in [Verdict::Pass, Verdict::Changes, Verdict::Missing] {
            assert_text(&verdict_label(verdict), &format!("{verdict:?}"));
        }
        let verdicts: HashSet<String> = [Verdict::Pass, Verdict::Changes, Verdict::Missing]
            .into_iter()
            .map(verdict_label)
            .collect();
        assert_eq!(verdicts.len(), 3);
    }

    #[test]
    fn steps_and_phases_are_named_and_counted_from_one() {
        for kind in KINDS {
            assert_text(&step_kind_label(kind), &format!("{kind:?}"));
        }
        assert!(step_kind_label(KINDS[2]).contains('3'));
        assert!(step_kind_label(KINDS[3]).contains('1'));
        for phase in phases() {
            assert_text(&phase_label(phase), &format!("{phase:?}"));
        }
        let all: HashSet<String> = phases().into_iter().map(phase_label).collect();
        assert_eq!(all.len(), phases().len());
        assert!(
            phase_label(Phase::Review {
                step: 1,
                attempt: 1
            })
            .contains('2')
        );
        assert!(phase_label(Phase::Fixing { step: 0, round: 2 }).contains('2'));
        // A review reads the same as its step does in a list of steps.
        assert_eq!(
            phase_label(Phase::Review {
                step: 0,
                attempt: 1
            }),
            super::step_label(StepRef::Review(0))
        );
    }

    #[test]
    fn triggers_and_skips_are_worded() {
        let triggers = [
            RunTrigger::Schedule,
            RunTrigger::Chain,
            RunTrigger::Manual,
            RunTrigger::Control,
        ];
        let words: HashSet<String> = triggers.into_iter().map(trigger_label).collect();
        assert_eq!(words.len(), triggers.len());
        words.iter().for_each(|word| assert_text(word, "a trigger"));
        let skips = [
            SkipReason::Paused,
            SkipReason::DailyLimit,
            SkipReason::Backlog,
            SkipReason::Unchanged,
            SkipReason::Running,
            SkipReason::Busy,
        ];
        let words: HashSet<String> = skips.into_iter().map(skip_label).collect();
        assert_eq!(words.len(), skips.len());
        words.iter().for_each(|word| assert_text(word, "a skip"));
    }

    #[test]
    fn every_refusal_to_start_is_explained() {
        let mut refusals = vec![
            StartRefusal::ProjectNotOpen,
            StartRefusal::RemoteProject,
            StartRefusal::CannotRun(Vec::new()),
            StartRefusal::CannotRun(vec![WorkflowProblem::NoPrompt]),
        ];
        for reason in [
            SkipReason::Paused,
            SkipReason::DailyLimit,
            SkipReason::Backlog,
            SkipReason::Unchanged,
            SkipReason::Running,
            SkipReason::Busy,
        ] {
            refusals.push(StartRefusal::Skip(reason));
        }
        for refusal in &refusals {
            assert_text(&start_refusal_label(refusal), &format!("{refusal:?}"));
        }
        // A workflow that cannot run says what to fix, not just that it cannot.
        let problem = WorkflowProblem::Preset {
            step: StepRef::Author,
            problem: PresetProblem::Unset,
        };
        assert_eq!(
            start_refusal_label(&StartRefusal::CannotRun(vec![problem.clone()])),
            super::workflow_problem_label(&problem)
        );
    }

    #[test]
    fn a_time_in_the_past_reads_as_how_long_ago() {
        let now = 1_000_000;
        let ago = |secs: u64| time_since(now - secs, now);
        assert_eq!(ago(0), ago(89));
        let words: HashSet<String> = [0, 90, 3_599, 3_600, 86_399, 86_400, 5 * 86_400]
            .into_iter()
            .map(ago)
            .collect();
        // Every one of them reads differently: now, minutes, hours, days.
        assert_eq!(words.len(), 7);
        assert!(ago(5 * 60).contains('5'));
        assert!(ago(6 * 3_600).contains('6'));
        assert!(ago(3 * 86_400).contains('3'));
        // A clock a little ahead of the file's reads as now, not as a huge age.
        assert_eq!(time_since(now + 30, now), ago(0));
    }

    #[test]
    fn a_time_ahead_reads_as_how_long_until() {
        let now = 1_000_000;
        assert!(time_until(now + 5 * 3_600, now).contains('5'));
        assert!(time_until(now + 40 * 60, now).contains("40"));
        assert!(time_until(now + 3 * 86_400, now).contains('3'));
        assert_ne!(time_until(now, now), time_until(now + 3_600, now));
        assert_text(&time_until(now - 10, now), "a time that has come");
    }

    #[test]
    fn elapsed_time_reads_as_a_clock() {
        assert_eq!(elapsed_label(0), "00:00");
        assert_eq!(elapsed_label(7), "00:07");
        assert_eq!(elapsed_label(247), "04:07");
        assert_eq!(elapsed_label(59 * 60 + 59), "59:59");
        assert_eq!(elapsed_label(3_600), "1:00:00");
        assert_eq!(elapsed_label(3_600 + 15 * 60 + 3), "1:15:03");
    }

    #[test]
    fn counts_agree_with_their_number() {
        for count in [0, 1, 2, 12] {
            assert!(files_changed_label(count).contains(&count.to_string()));
            assert!(history_label(count as usize).contains(&count.to_string()));
        }
        assert_ne!(files_changed_label(1), files_changed_label(2));
        assert_ne!(history_label(1), history_label(2));
    }
}

#[cfg(test)]
mod template_tests {
    use super::{template_description, template_label};
    use muxel_core::workflow::templates::WorkflowTemplate;

    #[test]
    fn every_template_has_a_label_and_a_description() {
        let mut labels = Vec::new();
        for template in WorkflowTemplate::ALL {
            let label = template_label(template);
            assert!(!label.trim().is_empty(), "{template:?} has no label");
            assert!(
                !template_description(template).trim().is_empty(),
                "{template:?} has no description"
            );
            // Each is told apart from the others by its label.
            assert!(!labels.contains(&label), "{label} names two templates");
            labels.push(label);
        }
    }
}

#[cfg(test)]
mod shared_tests {
    use super::{shared_status_label, workflow_change_label, workflow_changes_label};
    use muxel_core::library::{SharedWorkflowStatus, WorkflowChange};
    use muxel_core::workflow::{ReviewStep, StepAgent, WorkflowProblem};
    use uuid::Uuid;

    /// One of every kind of change. The match makes a new one a compile error here.
    fn every_change() -> Vec<WorkflowChange> {
        let all = vec![
            WorkflowChange::Prompt,
            WorkflowChange::Author,
            WorkflowChange::Reviews,
            WorkflowChange::Commands,
            WorkflowChange::FixRounds,
            WorkflowChange::Schedule,
            WorkflowChange::OnlyWhenChanged,
            WorkflowChange::RunsPerDay,
            WorkflowChange::StepTimeout,
            WorkflowChange::KeepPanes,
        ];
        for change in &all {
            match change {
                WorkflowChange::Prompt
                | WorkflowChange::Author
                | WorkflowChange::Reviews
                | WorkflowChange::Commands
                | WorkflowChange::FixRounds
                | WorkflowChange::Schedule
                | WorkflowChange::OnlyWhenChanged
                | WorkflowChange::RunsPerDay
                | WorkflowChange::StepTimeout
                | WorkflowChange::KeepPanes => {}
            }
        }
        all
    }

    #[test]
    fn each_change_has_a_label_of_its_own_and_they_join_with_commas() {
        let mut labels = Vec::new();
        for change in every_change() {
            let label = workflow_change_label(change);
            assert!(!label.trim().is_empty(), "{change:?} has no label");
            assert!(!labels.contains(&label), "{label} names two changes");
            labels.push(label);
        }
        assert_eq!(
            workflow_changes_label(&[WorkflowChange::Prompt, WorkflowChange::Schedule]),
            "prompt, schedule"
        );
        assert_eq!(workflow_changes_label(&[]), "");
    }

    #[test]
    fn each_status_says_where_the_workflow_stands() {
        let review = ReviewStep {
            id: Uuid::from_u128(5),
            name: "Look".into(),
            agent: StepAgent::default(),
            prompt: String::new(),
        };
        let reviews = std::slice::from_ref(&review);
        let say = |status: SharedWorkflowStatus| shared_status_label(&status, reviews);
        let said = [
            say(SharedWorkflowStatus::On),
            say(SharedWorkflowStatus::Off),
            say(SharedWorkflowStatus::Changed(vec![WorkflowChange::Prompt])),
            say(SharedWorkflowStatus::Gone),
            say(SharedWorkflowStatus::Unavailable),
            say(SharedWorkflowStatus::NoAgent { review: None }),
            say(SharedWorkflowStatus::Invalid(vec![
                WorkflowProblem::NoPrompt,
            ])),
        ];
        for (index, line) in said.iter().enumerate() {
            assert!(!line.trim().is_empty());
            assert!(!said[..index].contains(line), "{line} is said twice");
        }
        // What changed is named, and so is the step with no agent.
        assert!(said[2].contains("prompt"));
        assert!(said[5].contains("Author"));
        assert!(
            say(SharedWorkflowStatus::NoAgent {
                review: Some(review.id)
            })
            .contains("Review 1")
        );
        // The first problem, as the editor says it.
        assert_eq!(
            said[6],
            super::workflow_problem_label(&WorkflowProblem::NoPrompt)
        );
        // A step that is not there still gets a sentence.
        assert!(
            !say(SharedWorkflowStatus::NoAgent {
                review: Some(Uuid::from_u128(9))
            })
            .is_empty()
        );
    }
}
