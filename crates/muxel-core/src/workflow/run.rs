//! What one computer remembers about a workflow's runs: the run history, the run
//! in flight, and the bookkeeping that decides whether the next one fires.
//!
//! This is saved as JSON in a per-workflow data file, never in settings, so it
//! never syncs. Times are unix seconds. The decisions here are pure: the app
//! reads the clock and the gates, and acts on the answer.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::command::CommandEnd;
use super::verdict::Verdict;
use super::{ChainWhen, Isolation, LocalClock, SECONDS_PER_DAY, Workflow};

/// The most finished runs kept in a run file.
pub const HISTORY_CAP: usize = 50;
/// The most kept worktrees a workflow may have before it stops starting runs.
pub const MAX_KEPT_WORKTREES: usize = 5;
/// The run file layout version this build writes.
pub const RUN_FILE_VERSION: u32 = 1;

fn default_run_file_version() -> u32 {
    RUN_FILE_VERSION
}

/// What started a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTrigger {
    /// The workflow's schedule came due.
    Schedule,
    /// Another workflow's run ended.
    Chain,
    /// Someone pressed Run in the app.
    #[default]
    Manual,
    /// `muxel ctl` asked for it.
    Control,
}

/// What one window, or `muxel ctl`, asks of the window that owns a workflow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunRequest {
    /// Start a run of the workflow.
    Run {
        #[serde(default)]
        workflow: Uuid,
        #[serde(default)]
        trigger: RunTrigger,
    },
    /// Stop the workflow's run in flight.
    Stop {
        #[serde(default)]
        workflow: Uuid,
    },
}

impl RunRequest {
    /// The workflow the request is about.
    pub fn workflow(&self) -> Uuid {
        match self {
            RunRequest::Run { workflow, .. } | RunRequest::Stop { workflow } => *workflow,
        }
    }
}

/// One turn of a run: who is asked what.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// The author works on the prompt.
    #[default]
    Author,
    /// A review step looks at the changes. `step` is its index in the workflow's
    /// reviews; `attempt` counts from 1.
    Review {
        #[serde(default)]
        step: usize,
        #[serde(default)]
        attempt: u8,
    },
    /// The author is sent back to fix what a review found. `round` counts from 1.
    Fix {
        #[serde(default)]
        round: u8,
    },
    /// A command step ran. The record says which, and how it ended.
    Command,
}

/// Why a prompt never reached the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryFailure {
    /// The agent never showed it was ready for input.
    NotReady,
    /// The agent did not take the text.
    NotAccepted,
    /// Typing into the pane failed.
    WriteFailed,
    /// This agent has no verified way to take a prompt.
    UnsupportedProvider,
    /// The step was cancelled before the prompt went in.
    Cancelled,
    /// The agent asked whether to trust the folder.
    FolderTrust,
    /// The agent wanted to update itself first.
    AgentUpdate,
    /// The agent wanted a login.
    Login,
    /// A fix instruction could not be typed because the pane was working or held a draft.
    Busy,
}

/// Why a run lost track of a step's pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LostReason {
    /// The pane was closed.
    Closed,
    /// The pane was relaunched.
    Relaunched,
    /// The agent switched to a different conversation.
    ConversationSwitched,
    /// The pane never began the step.
    NeverStarted,
}

/// How a step's turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnd {
    /// The agent finished and went quiet.
    Settled,
    /// The prompt never reached the agent.
    NotDelivered(DeliveryFailure),
    /// The step ran past its time limit.
    TimedOut,
    /// The run lost track of the pane.
    Lost(LostReason),
    /// The agent's process exited.
    Exited,
}

/// A step of publishing a passed run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishStage {
    /// Committing the changes.
    Commit,
    /// Pushing the branch.
    Push,
    /// Opening the draft pull request.
    PullRequest,
}

/// Where a run in flight is up to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Making the worktree.
    #[default]
    Preparing,
    /// The author is working.
    Author,
    /// Checking whether the author changed anything.
    CheckingChanges,
    /// Checking whether the run's folder holds anything, after the command step at
    /// this index of the workflow's commands failed and, being set to, ended the
    /// run. It is not [`Phase::CheckingChanges`]: that one is the author's.
    CheckingFailedCommand(usize),
    /// A review step is working.
    Review {
        #[serde(default)]
        step: usize,
        #[serde(default)]
        attempt: u8,
    },
    /// Reading a review step's verdict.
    ReadingVerdict {
        #[serde(default)]
        step: usize,
        #[serde(default)]
        attempt: u8,
    },
    /// The author is fixing what review step `step` found.
    Fixing {
        #[serde(default)]
        step: usize,
        #[serde(default)]
        round: u8,
    },
    /// The command step at this index of the workflow's commands is running.
    Command(usize),
    /// Publishing a passed run.
    Publishing(PublishStage),
    /// Wrapping up.
    Done,
}

/// Why a run stopped for a person to look at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    /// A step's turn did not end well.
    Step {
        #[serde(default)]
        kind: StepKind,
        end: TurnEnd,
    },
    /// A review step ended without a readable verdict.
    VerdictMissing {
        #[serde(default)]
        step: usize,
    },
    /// Git could not say whether anything changed.
    ChangeCheckFailed,
    /// A fix instruction could not be sent to the author.
    FixNotSent,
}

/// Why a run could not start its work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    /// The worktree could not be made.
    Prepare,
    /// This step's pane could not be started.
    Spawn(StepKind),
    /// The command step at this index of the workflow's commands failed, and it
    /// ends the run when it does.
    Command(usize),
}

/// What cut a run short.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    /// Someone stopped it.
    Stopped,
    /// muxel was quit.
    Quit,
    /// muxel died or lost power, found on the next launch.
    Crashed,
}

/// How a finished run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// Every review passed.
    Passed,
    /// A review still asked for changes after the fix rounds.
    ChangesRequested,
    /// There were changes and no review steps.
    Unreviewed,
    /// The author changed nothing.
    NoChanges,
    /// The run stopped for a person to look at it.
    NeedsAttention(Attention),
    /// The run could not start its work.
    Failed(FailReason),
    /// The run was cut short.
    Interrupted(InterruptReason),
}

impl Default for RunOutcome {
    /// A run record with no outcome is one that never got to write it.
    fn default() -> Self {
        RunOutcome::Interrupted(InterruptReason::Crashed)
    }
}

impl RunOutcome {
    /// Whether a workflow chained after this run's workflow may start.
    pub fn chain_finished(self) -> bool {
        matches!(
            self,
            RunOutcome::Passed
                | RunOutcome::ChangesRequested
                | RunOutcome::Unreviewed
                | RunOutcome::NoChanges
        )
    }

    /// Whether a person should look at this run.
    pub fn wants_attention(self) -> bool {
        matches!(
            self,
            RunOutcome::ChangesRequested | RunOutcome::NeedsAttention(_) | RunOutcome::Failed(_)
        )
    }
}

/// Why a due run did not start, or was refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// All workflows are paused.
    #[default]
    Paused,
    /// The workflow has used its runs for the day.
    DailyLimit,
    /// Too many worktrees from earlier runs are still kept.
    Backlog,
    /// The project has not changed since the last run.
    Unchanged,
    /// The workflow already has a run in flight.
    Running,
    /// Another workflow is running in place on the same project.
    Busy,
}

/// The worktree a run worked in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunWorktree {
    /// The worktree's id in the workspace.
    #[serde(default)]
    pub id: Uuid,
    /// Where it is on disk.
    #[serde(default)]
    pub path: PathBuf,
    /// The branch it has checked out.
    #[serde(default)]
    pub branch: String,
}

/// One step of a run and how it went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRecord {
    /// Which turn this was.
    #[serde(default)]
    pub kind: StepKind,
    /// The name of the preset that ran it.
    #[serde(default)]
    pub preset_name: String,
    /// The model it was launched with instead of the preset's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// When the step began.
    #[serde(default)]
    pub started_at: u64,
    /// When it ended. `None` while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    /// How its turn ended. `None` while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<TurnEnd>,
    /// What a review step decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// What a command step is called ([`super::CommandStep::display_name`]).
    /// Empty for every other step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command_name: String,
    /// How a command step ended. `None` while it runs, and for every other step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_end: Option<CommandEnd>,
    /// The last of a command step's output ([`super::command::command_excerpt`]).
    /// Empty for every other step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command_output: String,
}

/// A finished run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Identity of the run.
    #[serde(default)]
    pub id: Uuid,
    /// What started it.
    #[serde(default)]
    pub trigger: RunTrigger,
    /// When it began.
    #[serde(default)]
    pub started_at: u64,
    /// When it ended.
    #[serde(default)]
    pub finished_at: u64,
    /// How it ended.
    #[serde(default)]
    pub outcome: RunOutcome,
    /// The commit the run started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// The worktree it worked in. `None` for an in-place run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<RunWorktree>,
    /// The worktree has been merged or discarded since.
    #[serde(default)]
    pub worktree_gone: bool,
    /// Commits the run left after its base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits: Option<u32>,
    /// Files the run changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_changed: Option<u32>,
    /// Fix rounds the run spent.
    #[serde(default)]
    pub fix_rounds: u8,
    /// Each step, in the order they ran.
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    /// One line on how it went.
    #[serde(default)]
    pub summary: String,
    /// More on why it ended as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The draft pull request it opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Why publishing failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_error: Option<String>,
    /// The task filed for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
}

/// A run in flight, saved so a crash can be told from a clean finish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSnapshot {
    /// Identity of the run.
    #[serde(default)]
    pub run_id: Uuid,
    /// What started it.
    #[serde(default)]
    pub trigger: RunTrigger,
    /// When it began.
    #[serde(default)]
    pub started_at: u64,
    /// The last time the running app said it was still going.
    #[serde(default)]
    pub heartbeat_at: u64,
    /// Where it is up to.
    #[serde(default)]
    pub phase: Phase,
    /// The commit the run started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// The worktree it works in. `None` for an in-place run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<RunWorktree>,
    /// The instance ids of its panes.
    #[serde(default)]
    pub panes: Vec<Uuid>,
    /// The steps so far.
    #[serde(default)]
    pub steps: Vec<StepRecord>,
}

/// How many runs a workflow started on one local day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayCount {
    /// The local day, from [`WorkflowRunFile::local_day`].
    #[serde(default)]
    pub day: u64,
    /// Runs started that day.
    #[serde(default)]
    pub runs: u32,
}

/// The last time a due run did not start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipRecord {
    /// When it was skipped.
    #[serde(default)]
    pub at: u64,
    /// Why.
    #[serde(default)]
    pub reason: SkipReason,
}

/// Everything one computer remembers about one workflow's runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunFile {
    /// The file layout version.
    #[serde(default = "default_run_file_version")]
    pub version: u32,
    /// The workflow this is about.
    #[serde(default)]
    pub workflow_id: Uuid,
    /// When the workflow was last switched on here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_at: Option<u64>,
    /// When a run was last decided on, started or skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired: Option<u64>,
    /// The project's head commit when the last run started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_base_sha: Option<String>,
    /// The upstream run that last started or was skipped for a chain trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_chain_run: Option<Uuid>,
    /// Today's run count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<DayCount>,
    /// The last due run that did not start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_skip: Option<SkipRecord>,
    /// The feed has said that too many kept worktrees hold this workflow back.
    #[serde(default)]
    pub backlog_told: bool,
    /// The run in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<RunSnapshot>,
    /// Finished runs, oldest first.
    #[serde(default)]
    pub history: Vec<RunRecord>,
    /// The run whose result a person has dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed: Option<Uuid>,
}

impl WorkflowRunFile {
    /// A file with no runs and a workflow that has never been armed.
    pub fn new(workflow_id: Uuid) -> Self {
        Self {
            version: RUN_FILE_VERSION,
            workflow_id,
            armed_at: None,
            last_fired: None,
            last_base_sha: None,
            last_chain_run: None,
            day: None,
            last_skip: None,
            backlog_told: false,
            in_flight: None,
            history: Vec::new(),
            dismissed: None,
        }
    }

    /// The time a schedule counts from: the later of the last fire and the last
    /// arming, `None` only when both are. Arming a workflow again therefore
    /// restarts its schedule from that moment instead of firing for slots missed
    /// while it was off.
    pub fn anchor(&self) -> Option<u64> {
        // `None` orders before every `Some`.
        self.last_fired.max(self.armed_at)
    }

    /// Record that the workflow was switched on at `now`.
    pub fn arm(&mut self, now: u64) {
        self.armed_at = Some(now);
    }

    /// The most recent finished run.
    pub fn last_run(&self) -> Option<&RunRecord> {
        self.history.last()
    }

    /// Add a finished run, dropping the oldest beyond [`HISTORY_CAP`].
    pub fn push_record(&mut self, record: RunRecord) {
        self.history.push(record);
        let extra = self.history.len().saturating_sub(HISTORY_CAP);
        self.history.drain(..extra);
    }

    /// The number of the local day the clock is in: its local midnight rounded to
    /// the nearest UTC midnight, so a daylight-saving shift of an hour doesn't
    /// split a day.
    pub fn local_day(clock: LocalClock) -> u64 {
        let midnight = clock.now.saturating_sub(u64::from(clock.tod));
        midnight.saturating_add(SECONDS_PER_DAY / 2) / SECONDS_PER_DAY
    }

    /// Runs started on the clock's local day.
    pub fn runs_today(&self, clock: LocalClock) -> u32 {
        match &self.day {
            Some(count) if count.day == Self::local_day(clock) => count.runs,
            _ => 0,
        }
    }

    /// Record that a run was decided on, before anything asynchronous happens, so
    /// the next tick cannot fire it again. `chain_run` is the upstream run that
    /// triggered it, if any.
    pub fn note_fire(&mut self, clock: LocalClock, chain_run: Option<Uuid>) {
        self.last_fired = Some(clock.now);
        if chain_run.is_some() {
            self.last_chain_run = chain_run;
        }
    }

    /// Record that a due run was skipped: [`Self::note_fire`], and why.
    pub fn note_skip(&mut self, clock: LocalClock, reason: SkipReason, chain_run: Option<Uuid>) {
        self.note_fire(clock, chain_run);
        self.last_skip = Some(SkipRecord {
            at: clock.now,
            reason,
        });
    }

    /// Record that a run started: one more today, the commit it started from, and
    /// no skip to show or to have told about any more.
    pub fn note_run(&mut self, clock: LocalClock, base_sha: Option<String>) {
        self.day = Some(DayCount {
            day: Self::local_day(clock),
            runs: self.runs_today(clock).saturating_add(1),
        });
        if base_sha.is_some() {
            self.last_base_sha = base_sha;
        }
        self.last_skip = None;
        self.backlog_told = false;
    }

    /// Runs whose worktree still exists.
    pub fn kept_worktrees(&self) -> usize {
        self.history
            .iter()
            .filter(|record| record.worktree.is_some() && !record.worktree_gone)
            .count()
    }
}

/// The conditions outside a workflow's own file that decide whether it may run.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gates {
    /// All workflows are paused.
    pub paused: bool,
    /// This workflow has a run in flight.
    pub running: bool,
    /// Another workflow's in-place run is in flight on the same project.
    pub project_busy: bool,
}

/// What a scheduler tick does about a workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FireDecision {
    /// Nothing is due, or it has to wait.
    Idle,
    /// A run is due and will not start, for `reason`. `chain_run` is the upstream
    /// run to mark consumed.
    Skip {
        reason: SkipReason,
        chain_run: Option<Uuid>,
    },
    /// Start a run. `chain_run` is the upstream run that triggered it.
    Fire {
        trigger: RunTrigger,
        chain_run: Option<Uuid>,
    },
}

/// The upstream run that should start `workflow` now, if there is one. `upstream`
/// is the run file of the workflow `workflow.after` follows, which the caller
/// looks up. The run counts when it is not the one already acted on, finished
/// after the workflow was armed and ended the way the link asks for.
pub fn chain_due(
    workflow: &Workflow,
    file: &WorkflowRunFile,
    upstream: Option<&WorkflowRunFile>,
) -> Option<Uuid> {
    let after = workflow.after.as_ref()?;
    let record = upstream?.last_run()?;
    let armed_at = file.armed_at?;
    if file.last_chain_run == Some(record.id) || record.finished_at < armed_at {
        return None;
    }
    let matches = match after.when {
        ChainWhen::Finished => record.outcome.chain_finished(),
        ChainWhen::Passed => record.outcome == RunOutcome::Passed,
    };
    matches.then_some(record.id)
}

/// What a scheduler tick does about `workflow`. A due run that the gates or limits
/// refuse is a [`FireDecision::Skip`], so the caller can note it and not try again
/// until the next slot.
pub fn scheduled_decision(
    workflow: &Workflow,
    file: &WorkflowRunFile,
    upstream: Option<&WorkflowRunFile>,
    clock: LocalClock,
    gates: Gates,
) -> FireDecision {
    if !workflow.enabled || gates.running {
        return FireDecision::Idle;
    }
    let (trigger, chain_run) = if let Some(run) = chain_due(workflow, file, upstream) {
        (RunTrigger::Chain, Some(run))
    } else if workflow.schedule.is_due(file.anchor(), clock) {
        (RunTrigger::Schedule, None)
    } else {
        return FireDecision::Idle;
    };
    let skip = |reason| FireDecision::Skip { reason, chain_run };
    if gates.paused {
        return skip(SkipReason::Paused);
    }
    if daily_limit_reached(workflow, file, clock) {
        return skip(SkipReason::DailyLimit);
    }
    if backlog_full(workflow, file) {
        return skip(SkipReason::Backlog);
    }
    if workflow.isolation == Isolation::InPlace && gates.project_busy {
        // Still due: it fires once the project is free.
        return FireDecision::Idle;
    }
    FireDecision::Fire { trigger, chain_run }
}

/// Whether a run someone asked for may start. `Manual` is a press of Run in the
/// app and ignores a pause and the daily limit; `Control` is `muxel ctl` and
/// respects both. It does not look at whether the workflow is enabled.
pub fn requested_decision(
    workflow: &Workflow,
    file: &WorkflowRunFile,
    clock: LocalClock,
    gates: Gates,
    trigger: RunTrigger,
) -> Result<(), SkipReason> {
    if gates.running {
        return Err(SkipReason::Running);
    }
    if workflow.isolation == Isolation::InPlace && gates.project_busy {
        return Err(SkipReason::Busy);
    }
    if backlog_full(workflow, file) {
        return Err(SkipReason::Backlog);
    }
    if trigger == RunTrigger::Control {
        if gates.paused {
            return Err(SkipReason::Paused);
        }
        if daily_limit_reached(workflow, file, clock) {
            return Err(SkipReason::DailyLimit);
        }
    }
    Ok(())
}

/// Whether the workflow has used up its runs for the day.
fn daily_limit_reached(workflow: &Workflow, file: &WorkflowRunFile, clock: LocalClock) -> bool {
    workflow.max_runs_per_day > 0 && file.runs_today(clock) >= workflow.max_runs_per_day
}

/// Whether a worktree workflow has too many worktrees left over from earlier runs.
fn backlog_full(workflow: &Workflow, file: &WorkflowRunFile) -> bool {
    workflow.isolation == Isolation::Worktree && file.kept_worktrees() >= MAX_KEPT_WORKTREES
}

/// Whether the project has stayed at `head` since the last run started.
pub fn unchanged_since_last_run(file: &WorkflowRunFile, head: &str) -> bool {
    file.last_base_sha.as_deref() == Some(head)
}

/// Whether a workflow's card should ask for a person: it is `blocked_now`, it is
/// switched on but `can_run` is false, or its last run wants attention and has
/// not been dismissed.
pub fn needs_attention(
    workflow: &Workflow,
    file: Option<&WorkflowRunFile>,
    can_run: bool,
    blocked_now: bool,
) -> bool {
    if blocked_now || (workflow.enabled && !can_run) {
        return true;
    }
    let Some(file) = file else {
        return false;
    };
    file.last_run()
        .is_some_and(|record| record.outcome.wants_attention() && file.dismissed != Some(record.id))
}

#[cfg(test)]
mod tests {
    use serde::{Serialize, de::DeserializeOwned};
    use std::fmt::Debug;
    use std::path::PathBuf;
    use uuid::Uuid;

    use super::CommandEnd;
    use super::{
        Attention, DayCount, DeliveryFailure, FailReason, FireDecision, Gates, HISTORY_CAP,
        InterruptReason, LostReason, MAX_KEPT_WORKTREES, Phase, PublishStage, RUN_FILE_VERSION,
        RunOutcome, RunRecord, RunRequest, RunSnapshot, RunTrigger, RunWorktree, SkipReason,
        SkipRecord, StepKind, StepRecord, TurnEnd, WorkflowRunFile, chain_due, needs_attention,
        requested_decision, scheduled_decision, unchanged_since_last_run,
    };
    use crate::workflow::verdict::Verdict;
    use crate::workflow::{
        ChainTrigger, ChainWhen, DayMask, Isolation, LocalClock, TimeOfDay, Trigger, Workflow,
        WorkflowSchedule,
    };

    const DAY: u64 = 86_400;
    /// Local midnight at the start of a Friday (day 20,000 of the Unix epoch).
    const FRIDAY: u64 = 20_000 * DAY;

    /// The clock `day` days after that Friday at `hour:minute`.
    fn clock(day: u64, hour: u32, minute: u32) -> LocalClock {
        let tod = hour * 3600 + minute * 60;
        LocalClock {
            now: FRIDAY + day * DAY + u64::from(tod),
            tod,
            weekday: ((4 + day) % 7) as u8,
        }
    }

    /// The unix second `day` days after that Friday at `hour:minute`.
    fn unix(day: u64, hour: u32, minute: u32) -> u64 {
        clock(day, hour, minute).now
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn step(kind: StepKind, end: Option<TurnEnd>, verdict: Option<Verdict>) -> StepRecord {
        StepRecord {
            kind,
            preset_name: "Claude".to_string(),
            model: Some("opus".to_string()),
            started_at: 100,
            finished_at: end.map(|_| 160),
            end,
            verdict,
            command_name: String::new(),
            command_end: None,
            command_output: String::new(),
        }
    }

    fn worktree() -> RunWorktree {
        RunWorktree {
            id: id(77),
            path: PathBuf::from("/tmp/wt/nightly"),
            branch: "workflow/nightly".to_string(),
        }
    }

    fn record(n: u128, finished_at: u64, outcome: RunOutcome) -> RunRecord {
        RunRecord {
            id: id(n),
            trigger: RunTrigger::Schedule,
            started_at: finished_at.saturating_sub(60),
            finished_at,
            outcome,
            base_sha: None,
            worktree: None,
            worktree_gone: false,
            commits: None,
            files_changed: None,
            fix_rounds: 0,
            steps: Vec::new(),
            summary: String::new(),
            detail: None,
            pr_url: None,
            publish_error: None,
            task_id: None,
        }
    }

    fn kept(n: u128) -> RunRecord {
        RunRecord {
            worktree: Some(worktree()),
            ..record(n, 1_000, RunOutcome::Passed)
        }
    }

    /// Every outcome, with the data-bearing ones at one value each.
    fn outcomes() -> [RunOutcome; 7] {
        [
            RunOutcome::Passed,
            RunOutcome::ChangesRequested,
            RunOutcome::Unreviewed,
            RunOutcome::NoChanges,
            RunOutcome::NeedsAttention(Attention::ChangeCheckFailed),
            RunOutcome::Failed(FailReason::Prepare),
            RunOutcome::Interrupted(InterruptReason::Stopped),
        ]
    }

    // --- outcomes ---

    #[test]
    fn chain_finished_outcomes() {
        for outcome in outcomes() {
            let expected = matches!(
                outcome,
                RunOutcome::Passed
                    | RunOutcome::ChangesRequested
                    | RunOutcome::Unreviewed
                    | RunOutcome::NoChanges
            );
            assert_eq!(outcome.chain_finished(), expected, "{outcome:?}");
        }
    }

    #[test]
    fn outcomes_that_want_attention() {
        for outcome in outcomes() {
            let expected = matches!(
                outcome,
                RunOutcome::ChangesRequested
                    | RunOutcome::NeedsAttention(_)
                    | RunOutcome::Failed(_)
            );
            assert_eq!(outcome.wants_attention(), expected, "{outcome:?}");
        }
        // Every Attention, FailReason and InterruptReason counts the same way.
        assert!(
            RunOutcome::NeedsAttention(Attention::Step {
                kind: StepKind::Author,
                end: TurnEnd::TimedOut
            })
            .wants_attention()
        );
        assert!(
            RunOutcome::Failed(FailReason::Spawn(StepKind::Fix { round: 1 })).wants_attention()
        );
        for reason in [
            InterruptReason::Stopped,
            InterruptReason::Quit,
            InterruptReason::Crashed,
        ] {
            assert!(!RunOutcome::Interrupted(reason).wants_attention());
            assert!(!RunOutcome::Interrupted(reason).chain_finished());
        }
    }

    #[test]
    fn enum_defaults() {
        assert_eq!(RunTrigger::default(), RunTrigger::Manual);
        assert_eq!(StepKind::default(), StepKind::Author);
        assert_eq!(Phase::default(), Phase::Preparing);
        assert_eq!(SkipReason::default(), SkipReason::Paused);
        assert_eq!(
            RunOutcome::default(),
            RunOutcome::Interrupted(InterruptReason::Crashed)
        );
    }

    // --- anchor and arming ---

    #[test]
    fn the_anchor_is_the_later_of_last_fired_and_armed_at() {
        let anchor = |last_fired, armed_at| {
            let mut file = WorkflowRunFile::new(id(1));
            file.last_fired = last_fired;
            file.armed_at = armed_at;
            file.anchor()
        };
        assert_eq!(anchor(None, None), None);
        assert_eq!(anchor(Some(5), None), Some(5));
        assert_eq!(anchor(None, Some(7)), Some(7));
        assert_eq!(anchor(Some(10), Some(7)), Some(10));
        assert_eq!(anchor(Some(7), Some(10)), Some(10));
        assert_eq!(anchor(Some(7), Some(7)), Some(7));
    }

    #[test]
    fn arming_sets_armed_at_only() {
        let mut file = WorkflowRunFile::new(id(1));
        let before = file.clone();
        file.arm(123);
        assert_eq!(file.armed_at, Some(123));
        assert_eq!(
            file,
            WorkflowRunFile {
                armed_at: Some(123),
                ..before
            }
        );
        file.arm(456);
        assert_eq!(file.armed_at, Some(456));
    }

    #[test]
    fn arming_again_restarts_the_schedule_from_then() {
        let schedule = WorkflowSchedule {
            trigger: Trigger::At {
                times: vec![
                    TimeOfDay { hour: 9, minute: 0 },
                    TimeOfDay {
                        hour: 17,
                        minute: 0,
                    },
                ],
            },
            days: DayMask::EVERY_DAY,
        };
        // It last fired days ago, then was switched off.
        let mut file = WorkflowRunFile::new(id(1));
        file.last_fired = Some(unix(0, 9, 0));
        file.arm(unix(0, 8, 0));
        assert_eq!(file.anchor(), Some(unix(0, 9, 0)));
        // Switched back on at 10:00 three days later.
        let mut rearmed = file.clone();
        assert!(schedule.is_due(rearmed.anchor(), clock(3, 12, 0)));
        rearmed.arm(unix(3, 10, 0));
        assert_eq!(rearmed.anchor(), Some(unix(3, 10, 0)));
        // Today's 09:00 slot is behind it and does not fire ...
        assert!(!schedule.is_due(rearmed.anchor(), clock(3, 10, 0)));
        assert!(!schedule.is_due(rearmed.anchor(), clock(3, 12, 0)));
        assert!(!schedule.is_due(rearmed.anchor(), clock(3, 16, 59)));
        // ... but the 17:00 slot does.
        assert!(schedule.is_due(rearmed.anchor(), clock(3, 17, 0)));
        // Arming before the last fire changes nothing.
        file.arm(unix(0, 5, 0));
        assert_eq!(file.anchor(), Some(unix(0, 9, 0)));
    }

    // --- history ---

    #[test]
    fn last_run_is_the_newest_record() {
        let mut file = WorkflowRunFile::new(id(1));
        assert!(file.last_run().is_none());
        file.push_record(record(1, 100, RunOutcome::Passed));
        file.push_record(record(2, 200, RunOutcome::NoChanges));
        assert_eq!(file.last_run().map(|run| run.id), Some(id(2)));
    }

    #[test]
    fn history_is_capped_and_keeps_the_newest() {
        let mut file = WorkflowRunFile::new(id(1));
        for n in 0..HISTORY_CAP as u128 {
            file.push_record(record(n, n as u64, RunOutcome::Passed));
        }
        assert_eq!(file.history.len(), HISTORY_CAP);
        assert_eq!(file.history[0].id, id(0));
        for n in HISTORY_CAP as u128..HISTORY_CAP as u128 + 3 {
            file.push_record(record(n, n as u64, RunOutcome::Passed));
        }
        assert_eq!(file.history.len(), HISTORY_CAP);
        assert_eq!(file.history[0].id, id(3));
        assert_eq!(
            file.history[HISTORY_CAP - 1].id,
            id(HISTORY_CAP as u128 + 2)
        );
        assert_eq!(
            file.last_run().map(|run| run.id),
            Some(id(HISTORY_CAP as u128 + 2))
        );
        // Oldest first throughout.
        assert!(
            file.history
                .windows(2)
                .all(|pair| pair[0].finished_at < pair[1].finished_at)
        );
    }

    #[test]
    fn kept_worktrees_counts_records_whose_worktree_is_still_there() {
        let mut file = WorkflowRunFile::new(id(1));
        assert_eq!(file.kept_worktrees(), 0);
        file.push_record(kept(1));
        file.push_record(kept(2));
        // A worktree that was merged or discarded.
        file.push_record(RunRecord {
            worktree_gone: true,
            ..kept(3)
        });
        // An in-place run has none.
        file.push_record(record(4, 1_000, RunOutcome::Passed));
        assert_eq!(file.kept_worktrees(), 2);
    }

    // --- days ---

    #[test]
    fn local_day_numbers_days_from_local_midnight() {
        assert_eq!(WorkflowRunFile::local_day(clock(0, 0, 0)), 20_000);
        assert_eq!(WorkflowRunFile::local_day(clock(0, 12, 0)), 20_000);
        assert_eq!(WorkflowRunFile::local_day(clock(0, 23, 59)), 20_000);
        assert_eq!(WorkflowRunFile::local_day(clock(1, 0, 0)), 20_001);
        assert_eq!(WorkflowRunFile::local_day(clock(30, 8, 0)), 20_030);
        // A clock before its own midnight saturates instead of wrapping.
        let early = LocalClock {
            now: 10,
            tod: 3_600,
            weekday: 0,
        };
        assert_eq!(WorkflowRunFile::local_day(early), 0);
        let last = LocalClock {
            now: u64::MAX,
            tod: 0,
            weekday: 0,
        };
        assert_eq!(WorkflowRunFile::local_day(last), u64::MAX / DAY);
    }

    #[test]
    fn runs_today_rolls_over_on_a_new_day() {
        let mut file = WorkflowRunFile::new(id(1));
        assert_eq!(file.runs_today(clock(0, 9, 0)), 0);
        file.note_run(clock(0, 9, 0), None);
        file.note_run(clock(0, 23, 0), None);
        assert_eq!(file.runs_today(clock(0, 23, 30)), 2);
        assert_eq!(file.runs_today(clock(1, 0, 0)), 0);
        file.note_run(clock(1, 0, 5), None);
        assert_eq!(file.runs_today(clock(1, 9, 0)), 1);
        // Only the latest day is kept.
        assert_eq!(file.runs_today(clock(0, 9, 0)), 0);
        assert_eq!(
            file.day,
            Some(DayCount {
                day: 20_001,
                runs: 1
            })
        );
    }

    #[test]
    fn a_daylight_saving_shift_of_an_hour_does_not_split_a_day() {
        // Zones whose local midnight falls at different times of the UTC day.
        for offset in [0, 5 * 3_600, 8 * 3_600, 19 * 3_600] {
            let midnight = FRIDAY + offset;
            // The clock `tod` seconds after local midnight, read an hour off.
            let at = |tod: u32, shift: i64| LocalClock {
                now: (midnight + u64::from(tod))
                    .checked_add_signed(shift)
                    .unwrap(),
                tod,
                weekday: 4,
            };
            let mut file = WorkflowRunFile::new(id(1));
            // A run at 01:00, before the clocks change at 02:00 ...
            file.note_run(at(3_600, 0), None);
            // ... and the same local day read an hour earlier or later after it.
            for shift in [-3_600, 3_600] {
                for tod in [4 * 3_600, 23 * 3_600] {
                    assert_eq!(
                        file.runs_today(at(tod, shift)),
                        1,
                        "offset {offset} shift {shift} tod {tod}"
                    );
                }
            }
            // The next day is still a new one.
            let tomorrow = LocalClock {
                now: midnight + DAY + 60,
                tod: 60,
                weekday: 5,
            };
            assert_eq!(file.runs_today(tomorrow), 0, "offset {offset}");
        }
    }

    // --- notes ---

    /// A file with something set in every field, so a note that touches more than
    /// it should shows.
    fn busy_file() -> WorkflowRunFile {
        let mut file = WorkflowRunFile::new(id(1));
        file.armed_at = Some(10);
        file.last_fired = Some(20);
        file.last_base_sha = Some("abc123".to_string());
        file.last_chain_run = Some(id(500));
        file.day = Some(DayCount {
            day: 20_000,
            runs: 2,
        });
        file.last_skip = Some(SkipRecord {
            at: 30,
            reason: SkipReason::Backlog,
        });
        file.backlog_told = true;
        file.dismissed = Some(id(600));
        file.history.push(record(1, 40, RunOutcome::Passed));
        file
    }

    #[test]
    fn note_fire_sets_last_fired_and_the_chain_run() {
        let now = clock(1, 9, 0);
        let mut file = busy_file();
        file.note_fire(now, None);
        let mut expected = busy_file();
        expected.last_fired = Some(now.now);
        assert_eq!(file, expected);

        file.note_fire(clock(1, 9, 1), Some(id(501)));
        expected.last_fired = Some(clock(1, 9, 1).now);
        expected.last_chain_run = Some(id(501));
        assert_eq!(file, expected);
    }

    #[test]
    fn note_skip_is_note_fire_and_a_skip_record() {
        let now = clock(1, 9, 0);
        let mut file = busy_file();
        file.note_skip(now, SkipReason::DailyLimit, None);
        let mut expected = busy_file();
        expected.last_fired = Some(now.now);
        expected.last_skip = Some(SkipRecord {
            at: now.now,
            reason: SkipReason::DailyLimit,
        });
        assert_eq!(file, expected);

        let later = clock(1, 10, 0);
        file.note_skip(later, SkipReason::Paused, Some(id(502)));
        expected.last_fired = Some(later.now);
        expected.last_chain_run = Some(id(502));
        expected.last_skip = Some(SkipRecord {
            at: later.now,
            reason: SkipReason::Paused,
        });
        assert_eq!(file, expected);
    }

    #[test]
    fn note_run_counts_the_run_and_clears_the_skip() {
        // A new day starts a new count.
        let now = clock(1, 9, 0);
        let mut file = busy_file();
        file.note_run(now, Some("def456".to_string()));
        let mut expected = busy_file();
        expected.day = Some(DayCount {
            day: 20_001,
            runs: 1,
        });
        expected.last_base_sha = Some("def456".to_string());
        expected.last_skip = None;
        expected.backlog_told = false;
        assert_eq!(file, expected);

        // The same day adds one, and no sha leaves the old one.
        file.note_run(clock(1, 12, 0), None);
        expected.day = Some(DayCount {
            day: 20_001,
            runs: 2,
        });
        assert_eq!(file, expected);

        // Nothing else changed: not the fire time, chain run or history.
        assert_eq!(file.last_fired, Some(20));
        assert_eq!(file.last_chain_run, Some(id(500)));
        assert_eq!(file.history.len(), 1);
    }

    // --- chain_due ---

    fn chained(when: ChainWhen) -> Workflow {
        let mut workflow = Workflow::new("Follower", id(9));
        workflow.after = Some(ChainTrigger {
            workflow_id: id(2),
            when,
        });
        workflow
    }

    fn upstream_with(record: RunRecord) -> WorkflowRunFile {
        let mut file = WorkflowRunFile::new(id(2));
        file.push_record(record);
        file
    }

    fn armed_at(at: u64) -> WorkflowRunFile {
        let mut file = WorkflowRunFile::new(id(1));
        file.arm(at);
        file
    }

    #[test]
    fn chain_due_needs_an_after_trigger() {
        let workflow = Workflow::new("Alone", id(9));
        let upstream = upstream_with(record(7, 200, RunOutcome::Passed));
        assert_eq!(chain_due(&workflow, &armed_at(100), Some(&upstream)), None);
    }

    #[test]
    fn chain_due_needs_an_upstream_run() {
        let workflow = chained(ChainWhen::Finished);
        assert_eq!(chain_due(&workflow, &armed_at(100), None), None);
        let empty = WorkflowRunFile::new(id(2));
        assert_eq!(chain_due(&workflow, &armed_at(100), Some(&empty)), None);
    }

    #[test]
    fn chain_due_names_the_upstream_run_once() {
        let workflow = chained(ChainWhen::Finished);
        let upstream = upstream_with(record(7, 200, RunOutcome::Passed));
        let mut file = armed_at(100);
        assert_eq!(chain_due(&workflow, &file, Some(&upstream)), Some(id(7)));
        // Once acted on, it is not due again ...
        file.note_fire(clock(0, 9, 0), Some(id(7)));
        assert_eq!(chain_due(&workflow, &file, Some(&upstream)), None);
        // ... until the upstream finishes another run.
        let mut next = upstream.clone();
        next.push_record(record(8, 300, RunOutcome::NoChanges));
        assert_eq!(chain_due(&workflow, &file, Some(&next)), Some(id(8)));
    }

    #[test]
    fn chain_due_ignores_runs_that_finished_before_arming() {
        let workflow = chained(ChainWhen::Finished);
        let upstream = upstream_with(record(7, 200, RunOutcome::Passed));
        assert_eq!(chain_due(&workflow, &armed_at(201), Some(&upstream)), None);
        // At the same second counts.
        assert_eq!(
            chain_due(&workflow, &armed_at(200), Some(&upstream)),
            Some(id(7))
        );
        assert_eq!(
            chain_due(&workflow, &armed_at(199), Some(&upstream)),
            Some(id(7))
        );
    }

    #[test]
    fn chain_due_never_fires_when_unarmed() {
        let workflow = chained(ChainWhen::Finished);
        let upstream = upstream_with(record(7, 200, RunOutcome::Passed));
        let unarmed = WorkflowRunFile::new(id(1));
        assert_eq!(chain_due(&workflow, &unarmed, Some(&upstream)), None);
        // Having fired is not being armed.
        let mut fired = WorkflowRunFile::new(id(1));
        fired.last_fired = Some(50);
        assert_eq!(chain_due(&workflow, &fired, Some(&upstream)), None);
    }

    #[test]
    fn chain_due_matches_the_outcome_the_link_asks_for() {
        for outcome in outcomes() {
            let upstream = upstream_with(record(7, 200, outcome));
            let file = armed_at(100);
            let finished = chain_due(&chained(ChainWhen::Finished), &file, Some(&upstream));
            let passed = chain_due(&chained(ChainWhen::Passed), &file, Some(&upstream));
            let expect = |yes: bool| yes.then_some(id(7));
            assert_eq!(finished, expect(outcome.chain_finished()), "{outcome:?}");
            assert_eq!(passed, expect(outcome == RunOutcome::Passed), "{outcome:?}");
        }
        // Spelled out for the cases that matter.
        let finished = chained(ChainWhen::Finished);
        let passed = chained(ChainWhen::Passed);
        let file = armed_at(100);
        let run = |outcome| upstream_with(record(7, 200, outcome));
        assert!(chain_due(&finished, &file, Some(&run(RunOutcome::ChangesRequested))).is_some());
        assert!(chain_due(&passed, &file, Some(&run(RunOutcome::ChangesRequested))).is_none());
        assert!(chain_due(&finished, &file, Some(&run(RunOutcome::Unreviewed))).is_some());
        assert!(chain_due(&passed, &file, Some(&run(RunOutcome::Unreviewed))).is_none());
        let failed = RunOutcome::Failed(FailReason::Prepare);
        assert!(chain_due(&finished, &file, Some(&run(failed))).is_none());
        let stopped = RunOutcome::Interrupted(InterruptReason::Quit);
        assert!(chain_due(&finished, &file, Some(&run(stopped))).is_none());
    }

    // --- scheduled_decision ---

    /// Nine o'clock every day.
    fn daily_at_nine() -> WorkflowSchedule {
        WorkflowSchedule {
            trigger: Trigger::At {
                times: vec![TimeOfDay { hour: 9, minute: 0 }],
            },
            days: DayMask::EVERY_DAY,
        }
    }

    /// An enabled worktree workflow at 09:00 every day.
    fn scheduled() -> Workflow {
        let mut workflow = Workflow::new("Nightly", id(9));
        workflow.enabled = true;
        workflow.schedule = daily_at_nine();
        workflow
    }

    /// Armed at 08:00 on day 0, so 09:00 on day 0 is due.
    fn armed_file() -> WorkflowRunFile {
        armed_at(unix(0, 8, 0))
    }

    /// Ten o'clock on day 0, an hour after the schedule's slot.
    fn due() -> LocalClock {
        clock(0, 10, 0)
    }

    fn decide(workflow: &Workflow, file: &WorkflowRunFile, gates: Gates) -> FireDecision {
        scheduled_decision(workflow, file, None, due(), gates)
    }

    fn fire_by_schedule() -> FireDecision {
        FireDecision::Fire {
            trigger: RunTrigger::Schedule,
            chain_run: None,
        }
    }

    fn skip(reason: SkipReason) -> FireDecision {
        FireDecision::Skip {
            reason,
            chain_run: None,
        }
    }

    #[test]
    fn a_due_schedule_fires() {
        assert_eq!(
            decide(&scheduled(), &armed_file(), Gates::default()),
            fire_by_schedule()
        );
        // Once decided on, the next tick is idle.
        let mut file = armed_file();
        file.note_fire(due(), None);
        assert_eq!(
            decide(&scheduled(), &file, Gates::default()),
            FireDecision::Idle
        );
    }

    #[test]
    fn step_1_a_disabled_or_running_workflow_is_idle() {
        let mut off = scheduled();
        off.enabled = false;
        assert_eq!(
            decide(&off, &armed_file(), Gates::default()),
            FireDecision::Idle
        );
        // Not even a skip, whatever the gates say.
        let all = Gates {
            paused: true,
            running: true,
            project_busy: true,
        };
        assert_eq!(decide(&off, &armed_file(), all), FireDecision::Idle);
        let running = Gates {
            running: true,
            ..Gates::default()
        };
        assert_eq!(
            decide(&scheduled(), &armed_file(), running),
            FireDecision::Idle
        );
        assert_eq!(decide(&scheduled(), &armed_file(), all), FireDecision::Idle);
    }

    #[test]
    fn step_2_nothing_due_is_idle() {
        let workflow = scheduled();
        let file = armed_file();
        let early = clock(0, 8, 30);
        let gates = Gates {
            paused: true,
            ..Gates::default()
        };
        assert_eq!(
            scheduled_decision(&workflow, &file, None, early, gates),
            FireDecision::Idle
        );
        // Unarmed, a manual trigger and a day the mask refuses are never due.
        assert_eq!(
            decide(&workflow, &WorkflowRunFile::new(id(1)), gates),
            FireDecision::Idle
        );
        let mut manual = scheduled();
        manual.schedule = WorkflowSchedule::default();
        assert_eq!(decide(&manual, &armed_file(), gates), FireDecision::Idle);
        let mut weekend = scheduled();
        weekend.schedule.days = DayMask(0b0110_0000);
        assert_eq!(decide(&weekend, &armed_file(), gates), FireDecision::Idle);
    }

    #[test]
    fn step_2_a_due_chain_trigger_fires_as_a_chain() {
        let mut workflow = chained(ChainWhen::Finished);
        workflow.enabled = true;
        let upstream = upstream_with(record(7, unix(0, 9, 30), RunOutcome::NoChanges));
        let file = armed_file();
        // The schedule is manual, so only the chain can fire it.
        let decision =
            scheduled_decision(&workflow, &file, Some(&upstream), due(), Gates::default());
        assert_eq!(
            decision,
            FireDecision::Fire {
                trigger: RunTrigger::Chain,
                chain_run: Some(id(7))
            }
        );
        // With the schedule due as well, the chain is the reason.
        workflow.schedule = daily_at_nine();
        let decision =
            scheduled_decision(&workflow, &file, Some(&upstream), due(), Gates::default());
        assert_eq!(
            decision,
            FireDecision::Fire {
                trigger: RunTrigger::Chain,
                chain_run: Some(id(7))
            }
        );
        // With the chain already used, the schedule fires by itself.
        let mut used = armed_file();
        used.last_chain_run = Some(id(7));
        let decision =
            scheduled_decision(&workflow, &used, Some(&upstream), due(), Gates::default());
        assert_eq!(decision, fire_by_schedule());
        // A disabled follower is not started by its chain either.
        workflow.enabled = false;
        let decision =
            scheduled_decision(&workflow, &file, Some(&upstream), due(), Gates::default());
        assert_eq!(decision, FireDecision::Idle);
    }

    #[test]
    fn step_3_paused_skips() {
        let paused = Gates {
            paused: true,
            ..Gates::default()
        };
        assert_eq!(
            decide(&scheduled(), &armed_file(), paused),
            skip(SkipReason::Paused)
        );
        // A paused chain trigger is a skip that names the run to consume.
        let mut workflow = chained(ChainWhen::Finished);
        workflow.enabled = true;
        let upstream = upstream_with(record(7, unix(0, 9, 30), RunOutcome::Passed));
        let decision = scheduled_decision(&workflow, &armed_file(), Some(&upstream), due(), paused);
        assert_eq!(
            decision,
            FireDecision::Skip {
                reason: SkipReason::Paused,
                chain_run: Some(id(7))
            }
        );
        // Pause comes before every limit.
        let mut capped = scheduled();
        capped.max_runs_per_day = 1;
        let mut file = armed_file();
        file.note_run(due(), None);
        assert_eq!(decide(&capped, &file, paused), skip(SkipReason::Paused));
    }

    #[test]
    fn step_4_the_daily_limit_skips() {
        let mut workflow = scheduled();
        workflow.max_runs_per_day = 2;
        let mut file = armed_file();
        file.note_run(due(), None);
        assert_eq!(
            decide(&workflow, &file, Gates::default()),
            fire_by_schedule()
        );
        file.note_run(due(), None);
        assert_eq!(
            decide(&workflow, &file, Gates::default()),
            skip(SkipReason::DailyLimit)
        );
        // Zero is no limit.
        workflow.max_runs_per_day = 0;
        assert_eq!(
            decide(&workflow, &file, Gates::default()),
            fire_by_schedule()
        );
        // A new day starts the count again.
        workflow.max_runs_per_day = 2;
        let tomorrow = scheduled_decision(&workflow, &file, None, clock(1, 9, 0), Gates::default());
        assert_eq!(tomorrow, fire_by_schedule());
        // A chain trigger over the limit is a skip carrying the run.
        let mut follower = chained(ChainWhen::Finished);
        follower.enabled = true;
        follower.max_runs_per_day = 1;
        let upstream = upstream_with(record(7, unix(0, 9, 30), RunOutcome::Passed));
        let mut used_up = armed_file();
        used_up.note_run(due(), None);
        let decision = scheduled_decision(
            &follower,
            &used_up,
            Some(&upstream),
            due(),
            Gates::default(),
        );
        assert_eq!(
            decision,
            FireDecision::Skip {
                reason: SkipReason::DailyLimit,
                chain_run: Some(id(7))
            }
        );
        // The limit comes before the backlog.
        let mut both = armed_file();
        both.note_run(due(), None);
        for n in 0..MAX_KEPT_WORKTREES as u128 {
            both.push_record(kept(n));
        }
        workflow.max_runs_per_day = 1;
        assert_eq!(
            decide(&workflow, &both, Gates::default()),
            skip(SkipReason::DailyLimit)
        );
    }

    #[test]
    fn step_5_a_backlog_of_worktrees_skips() {
        let workflow = scheduled();
        let mut file = armed_file();
        for n in 0..MAX_KEPT_WORKTREES as u128 - 1 {
            file.push_record(kept(n));
        }
        assert_eq!(
            decide(&workflow, &file, Gates::default()),
            fire_by_schedule()
        );
        file.push_record(kept(99));
        assert_eq!(
            decide(&workflow, &file, Gates::default()),
            skip(SkipReason::Backlog)
        );
        // Discarding one clears the way.
        file.history[0].worktree_gone = true;
        assert_eq!(
            decide(&workflow, &file, Gates::default()),
            fire_by_schedule()
        );
        // In place has no worktrees to pile up.
        file.history[0].worktree_gone = false;
        let mut in_place = scheduled();
        in_place.isolation = Isolation::InPlace;
        assert_eq!(
            decide(&in_place, &file, Gates::default()),
            fire_by_schedule()
        );
    }

    #[test]
    fn step_6_an_in_place_run_waits_for_a_busy_project() {
        let busy = Gates {
            project_busy: true,
            ..Gates::default()
        };
        let mut in_place = scheduled();
        in_place.isolation = Isolation::InPlace;
        let mut file = armed_file();
        assert_eq!(decide(&in_place, &file, busy), FireDecision::Idle);
        // Idle, not a skip: it is still due once the project is free.
        assert_eq!(
            decide(&in_place, &file, Gates::default()),
            fire_by_schedule()
        );
        // A worktree run does not mind.
        assert_eq!(decide(&scheduled(), &file, busy), fire_by_schedule());
        // The earlier steps win over waiting.
        let paused_and_busy = Gates {
            paused: true,
            project_busy: true,
            running: false,
        };
        assert_eq!(
            decide(&in_place, &file, paused_and_busy),
            skip(SkipReason::Paused)
        );
        in_place.max_runs_per_day = 1;
        file.note_run(due(), None);
        assert_eq!(decide(&in_place, &file, busy), skip(SkipReason::DailyLimit));
    }

    #[test]
    fn step_6_a_busy_chained_in_place_run_stays_due() {
        let mut follower = chained(ChainWhen::Passed);
        follower.enabled = true;
        follower.isolation = Isolation::InPlace;
        let upstream = upstream_with(record(7, unix(0, 9, 30), RunOutcome::Passed));
        let mut file = armed_file();
        let busy = Gates {
            project_busy: true,
            ..Gates::default()
        };
        let waiting = scheduled_decision(&follower, &file, Some(&upstream), due(), busy);
        assert_eq!(waiting, FireDecision::Idle);
        let free = scheduled_decision(&follower, &file, Some(&upstream), due(), Gates::default());
        assert_eq!(
            free,
            FireDecision::Fire {
                trigger: RunTrigger::Chain,
                chain_run: Some(id(7))
            }
        );
        // Once fired, it is consumed.
        file.note_fire(due(), Some(id(7)));
        let after = scheduled_decision(&follower, &file, Some(&upstream), due(), Gates::default());
        assert_eq!(after, FireDecision::Idle);
    }

    // --- requested_decision ---

    #[test]
    fn a_requested_run_is_refused_in_order() {
        let now = due();
        let ask = |workflow: &Workflow, file: &WorkflowRunFile, gates, trigger| {
            requested_decision(workflow, file, now, gates, trigger)
        };
        let mut workflow = scheduled();
        workflow.max_runs_per_day = 1;
        let mut file = armed_file();
        for n in 0..MAX_KEPT_WORKTREES as u128 {
            file.push_record(kept(n));
        }
        file.note_run(now, None);
        let everything = Gates {
            paused: true,
            running: true,
            project_busy: true,
        };
        for trigger in [RunTrigger::Manual, RunTrigger::Control] {
            assert_eq!(
                ask(&workflow, &file, everything, trigger),
                Err(SkipReason::Running)
            );
        }
        // Not running: a worktree workflow is not held up by a busy project.
        let not_running = Gates {
            running: false,
            ..everything
        };
        for trigger in [RunTrigger::Manual, RunTrigger::Control] {
            assert_eq!(
                ask(&workflow, &file, not_running, trigger),
                Err(SkipReason::Backlog)
            );
        }
        workflow.isolation = Isolation::InPlace;
        assert_eq!(
            ask(&workflow, &file, not_running, RunTrigger::Manual),
            Err(SkipReason::Busy)
        );
        // In place has no backlog; Control then meets the pause, then the limit.
        let no_busy = Gates {
            project_busy: false,
            ..not_running
        };
        assert_eq!(ask(&workflow, &file, no_busy, RunTrigger::Manual), Ok(()));
        assert_eq!(
            ask(&workflow, &file, no_busy, RunTrigger::Control),
            Err(SkipReason::Paused)
        );
        let unpaused = Gates {
            paused: false,
            ..no_busy
        };
        assert_eq!(
            ask(&workflow, &file, unpaused, RunTrigger::Control),
            Err(SkipReason::DailyLimit)
        );
        assert_eq!(ask(&workflow, &file, unpaused, RunTrigger::Manual), Ok(()));
    }

    #[test]
    fn manual_ignores_a_pause_and_the_daily_limit_but_control_does_not() {
        let now = due();
        let mut workflow = scheduled();
        workflow.max_runs_per_day = 1;
        let mut file = armed_file();
        file.note_run(now, None);
        let paused = Gates {
            paused: true,
            ..Gates::default()
        };
        assert_eq!(
            requested_decision(&workflow, &file, now, paused, RunTrigger::Manual),
            Ok(())
        );
        assert_eq!(
            requested_decision(&workflow, &file, now, paused, RunTrigger::Control),
            Err(SkipReason::Paused)
        );
        assert_eq!(
            requested_decision(&workflow, &file, now, Gates::default(), RunTrigger::Manual),
            Ok(())
        );
        assert_eq!(
            requested_decision(&workflow, &file, now, Gates::default(), RunTrigger::Control),
            Err(SkipReason::DailyLimit)
        );
    }

    #[test]
    fn a_requested_run_does_not_need_the_workflow_enabled() {
        let mut workflow = scheduled();
        workflow.enabled = false;
        let file = WorkflowRunFile::new(id(1));
        for trigger in [RunTrigger::Manual, RunTrigger::Control] {
            assert_eq!(
                requested_decision(&workflow, &file, due(), Gates::default(), trigger),
                Ok(())
            );
        }
        // Even a worktree backlog of four is fine.
        let mut four = WorkflowRunFile::new(id(1));
        for n in 0..MAX_KEPT_WORKTREES as u128 - 1 {
            four.push_record(kept(n));
        }
        assert_eq!(
            requested_decision(
                &workflow,
                &four,
                due(),
                Gates::default(),
                RunTrigger::Manual
            ),
            Ok(())
        );
    }

    // --- unchanged_since_last_run ---

    #[test]
    fn unchanged_compares_the_head_with_the_last_base() {
        let mut file = WorkflowRunFile::new(id(1));
        assert!(!unchanged_since_last_run(&file, "abc123"));
        file.last_base_sha = Some("abc123".to_string());
        assert!(unchanged_since_last_run(&file, "abc123"));
        assert!(!unchanged_since_last_run(&file, "def456"));
        assert!(!unchanged_since_last_run(&file, ""));
    }

    // --- needs_attention ---

    #[test]
    fn needs_attention_when_blocked_now() {
        let mut workflow = scheduled();
        assert!(needs_attention(&workflow, None, true, true));
        workflow.enabled = false;
        assert!(needs_attention(&workflow, None, true, true));
        assert!(!needs_attention(&workflow, None, true, false));
    }

    #[test]
    fn needs_attention_when_enabled_and_unable_to_run() {
        let mut workflow = scheduled();
        assert!(needs_attention(&workflow, None, false, false));
        assert!(!needs_attention(&workflow, None, true, false));
        // Off and unable to run is not worth a badge.
        workflow.enabled = false;
        assert!(!needs_attention(&workflow, None, false, false));
    }

    #[test]
    fn needs_attention_when_the_last_run_wants_it() {
        let workflow = scheduled();
        for outcome in outcomes() {
            let mut file = WorkflowRunFile::new(id(1));
            file.push_record(record(7, 200, outcome));
            assert_eq!(
                needs_attention(&workflow, Some(&file), true, false),
                outcome.wants_attention(),
                "{outcome:?}"
            );
        }
        // Without a file, or a run, there is nothing to look at.
        assert!(!needs_attention(&workflow, None, true, false));
        let empty = WorkflowRunFile::new(id(1));
        assert!(!needs_attention(&workflow, Some(&empty), true, false));
    }

    #[test]
    fn dismissing_a_run_quiets_it_until_the_next_one() {
        let workflow = scheduled();
        let mut file = WorkflowRunFile::new(id(1));
        file.push_record(record(7, 200, RunOutcome::ChangesRequested));
        assert!(needs_attention(&workflow, Some(&file), true, false));
        file.dismissed = Some(id(7));
        assert!(!needs_attention(&workflow, Some(&file), true, false));
        // A newer run that wants attention is a different run.
        file.push_record(record(8, 300, RunOutcome::Failed(FailReason::Prepare)));
        assert!(needs_attention(&workflow, Some(&file), true, false));
        // Dismissing does not hide a block that is happening now.
        file.dismissed = Some(id(8));
        assert!(!needs_attention(&workflow, Some(&file), true, false));
        assert!(needs_attention(&workflow, Some(&file), true, true));
        assert!(needs_attention(&workflow, Some(&file), false, false));
    }

    // --- serde ---

    fn round_trips<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: T) {
        let json = json(&value);
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(back, value, "{json}");
    }

    fn json<T: Serialize>(value: &T) -> String {
        serde_json::to_string(value).unwrap()
    }

    const ALL_DELIVERY_FAILURES: [DeliveryFailure; 9] = [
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
    const ALL_LOST_REASONS: [LostReason; 4] = [
        LostReason::Closed,
        LostReason::Relaunched,
        LostReason::ConversationSwitched,
        LostReason::NeverStarted,
    ];
    const ALL_STEP_KINDS: [StepKind; 3] = [
        StepKind::Author,
        StepKind::Review {
            step: 2,
            attempt: 3,
        },
        StepKind::Fix { round: 2 },
    ];

    fn all_turn_ends() -> Vec<TurnEnd> {
        let mut ends = vec![TurnEnd::Settled, TurnEnd::TimedOut, TurnEnd::Exited];
        ends.extend(ALL_DELIVERY_FAILURES.map(TurnEnd::NotDelivered));
        ends.extend(ALL_LOST_REASONS.map(TurnEnd::Lost));
        ends
    }

    fn all_phases() -> Vec<Phase> {
        let mut phases = vec![
            Phase::Preparing,
            Phase::Author,
            Phase::CheckingChanges,
            Phase::Review {
                step: 1,
                attempt: 2,
            },
            Phase::ReadingVerdict {
                step: 1,
                attempt: 2,
            },
            Phase::Fixing { step: 1, round: 2 },
            Phase::Done,
        ];
        phases.extend(
            [
                PublishStage::Commit,
                PublishStage::Push,
                PublishStage::PullRequest,
            ]
            .map(Phase::Publishing),
        );
        phases
    }

    fn all_attentions() -> Vec<Attention> {
        let mut attentions = vec![
            Attention::VerdictMissing { step: 1 },
            Attention::ChangeCheckFailed,
            Attention::FixNotSent,
        ];
        for kind in ALL_STEP_KINDS {
            for end in all_turn_ends() {
                attentions.push(Attention::Step { kind, end });
            }
        }
        attentions
    }

    #[test]
    fn every_enum_round_trips_through_json() {
        for trigger in [
            RunTrigger::Schedule,
            RunTrigger::Chain,
            RunTrigger::Manual,
            RunTrigger::Control,
        ] {
            round_trips(trigger);
        }
        for kind in ALL_STEP_KINDS {
            round_trips(kind);
            round_trips(FailReason::Spawn(kind));
            round_trips(RunOutcome::Failed(FailReason::Spawn(kind)));
        }
        round_trips(FailReason::Prepare);
        for end in all_turn_ends() {
            round_trips(end);
        }
        for phase in all_phases() {
            round_trips(phase);
        }
        for attention in all_attentions() {
            round_trips(attention);
            round_trips(RunOutcome::NeedsAttention(attention));
        }
        for reason in [
            InterruptReason::Stopped,
            InterruptReason::Quit,
            InterruptReason::Crashed,
        ] {
            round_trips(RunOutcome::Interrupted(reason));
        }
        for outcome in outcomes() {
            round_trips(outcome);
        }
        for reason in [
            SkipReason::Paused,
            SkipReason::DailyLimit,
            SkipReason::Backlog,
            SkipReason::Unchanged,
            SkipReason::Running,
            SkipReason::Busy,
        ] {
            round_trips(reason);
        }
    }

    #[test]
    fn enums_are_written_in_snake_case() {
        assert_eq!(json(&StepKind::Author), r#""author""#);
        assert_eq!(
            json(&StepKind::Review {
                step: 0,
                attempt: 1
            }),
            r#"{"review":{"step":0,"attempt":1}}"#
        );
        assert_eq!(
            json(&RunOutcome::NeedsAttention(Attention::Step {
                kind: StepKind::Fix { round: 1 },
                end: TurnEnd::NotDelivered(DeliveryFailure::FolderTrust),
            })),
            r#"{"needs_attention":{"step":{"kind":{"fix":{"round":1}},"end":{"not_delivered":"folder_trust"}}}}"#
        );
        assert_eq!(json(&Phase::CheckingChanges), r#""checking_changes""#);
        assert_eq!(json(&RunTrigger::Control), r#""control""#);
    }

    fn full_file() -> WorkflowRunFile {
        let author = step(StepKind::Author, Some(TurnEnd::Settled), None);
        let changes = step(
            StepKind::Review {
                step: 0,
                attempt: 1,
            },
            Some(TurnEnd::Settled),
            Some(Verdict::Changes),
        );
        let fix = step(StepKind::Fix { round: 1 }, Some(TurnEnd::Settled), None);
        let pass = step(
            StepKind::Review {
                step: 0,
                attempt: 2,
            },
            Some(TurnEnd::Settled),
            Some(Verdict::Pass),
        );
        let first = RunRecord {
            id: id(10),
            trigger: RunTrigger::Chain,
            started_at: 1_000,
            finished_at: 1_900,
            outcome: RunOutcome::Passed,
            base_sha: Some("abc123".to_string()),
            worktree: Some(worktree()),
            worktree_gone: true,
            commits: Some(2),
            files_changed: Some(5),
            fix_rounds: 1,
            steps: vec![author.clone(), changes, fix, pass],
            summary: "Fixed 2 tests.".to_string(),
            detail: Some("The suite passed after one fix round.".to_string()),
            pr_url: Some("https://example.com/repo/pull/12".to_string()),
            publish_error: Some("push rejected".to_string()),
            task_id: Some(id(11)),
        };
        let second = RunRecord {
            id: id(12),
            trigger: RunTrigger::Control,
            started_at: 2_000,
            finished_at: 2_100,
            outcome: RunOutcome::NeedsAttention(Attention::Step {
                kind: StepKind::Review {
                    step: 1,
                    attempt: 1,
                },
                end: TurnEnd::NotDelivered(DeliveryFailure::Busy),
            }),
            steps: vec![
                step(
                    StepKind::Author,
                    Some(TurnEnd::Lost(LostReason::Relaunched)),
                    None,
                ),
                StepRecord {
                    model: None,
                    ..step(
                        StepKind::Review {
                            step: 1,
                            attempt: 1,
                        },
                        Some(TurnEnd::NotDelivered(DeliveryFailure::Busy)),
                        Some(Verdict::Missing),
                    )
                },
            ],
            ..record(12, 2_100, RunOutcome::NoChanges)
        };
        let mut file = WorkflowRunFile::new(id(1));
        file.armed_at = Some(500);
        file.last_fired = Some(2_000);
        file.last_base_sha = Some("def456".to_string());
        file.last_chain_run = Some(id(3));
        file.day = Some(DayCount {
            day: 20_000,
            runs: 2,
        });
        file.last_skip = Some(SkipRecord {
            at: 2_050,
            reason: SkipReason::Unchanged,
        });
        file.in_flight = Some(RunSnapshot {
            run_id: id(13),
            trigger: RunTrigger::Schedule,
            started_at: 3_000,
            heartbeat_at: 3_060,
            phase: Phase::Fixing { step: 0, round: 1 },
            base_sha: Some("def456".to_string()),
            worktree: Some(worktree()),
            panes: vec![id(20), id(21)],
            steps: vec![author, step(StepKind::Fix { round: 1 }, None, None)],
        });
        file.dismissed = Some(id(10));
        file.history = vec![first, second];
        file
    }

    #[test]
    fn a_full_run_file_round_trips_through_json() {
        let file = full_file();
        let json = serde_json::to_string(&file).unwrap();
        let back: WorkflowRunFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, file);
        let pretty = serde_json::to_string_pretty(&file).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkflowRunFile>(&pretty).unwrap(),
            file
        );
        // A run that was cut short keeps its outcome's data too.
        let mut other = full_file();
        other.history[0].outcome = RunOutcome::Failed(FailReason::Spawn(StepKind::Review {
            step: 2,
            attempt: 1,
        }));
        other.history[1].outcome = RunOutcome::Interrupted(InterruptReason::Quit);
        other.in_flight.as_mut().unwrap().phase = Phase::Publishing(PublishStage::PullRequest);
        let json = serde_json::to_string(&other).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkflowRunFile>(&json).unwrap(),
            other
        );
    }

    #[test]
    fn an_empty_object_loads_as_a_default_file() {
        let file: WorkflowRunFile = serde_json::from_str("{}").unwrap();
        assert_eq!(file.version, 1);
        assert_eq!(file.version, RUN_FILE_VERSION);
        assert_eq!(file, WorkflowRunFile::new(Uuid::nil()));
        assert!(file.workflow_id.is_nil());
        assert!(file.history.is_empty() && file.in_flight.is_none());
        assert_eq!(file.anchor(), None);
        // A file that only knows its workflow loads too.
        let named: WorkflowRunFile =
            serde_json::from_str(&format!(r#"{{"workflow_id":"{}"}}"#, id(1))).unwrap();
        assert_eq!(named, WorkflowRunFile::new(id(1)));
        // And a record that only knows its id.
        let thin: RunRecord = serde_json::from_str(&format!(r#"{{"id":"{}"}}"#, id(4))).unwrap();
        assert_eq!(thin.id, id(4));
        assert_eq!(thin.trigger, RunTrigger::Manual);
        assert_eq!(
            thin.outcome,
            RunOutcome::Interrupted(InterruptReason::Crashed)
        );
        assert!(thin.steps.is_empty() && thin.worktree.is_none() && !thin.worktree_gone);
    }

    #[test]
    fn unset_options_are_not_written() {
        let value = serde_json::to_value(WorkflowRunFile::new(id(1))).unwrap();
        let object = value.as_object().unwrap();
        for key in [
            "armed_at",
            "last_fired",
            "last_base_sha",
            "last_chain_run",
            "day",
            "last_skip",
            "in_flight",
            "dismissed",
        ] {
            assert!(!object.contains_key(key), "{key}");
        }
        assert_eq!(object["version"], 1);
        assert_eq!(object["history"], serde_json::json!([]));
        let run = serde_json::to_value(record(1, 100, RunOutcome::Passed)).unwrap();
        let run = run.as_object().unwrap();
        for key in [
            "base_sha",
            "worktree",
            "commits",
            "files_changed",
            "detail",
            "pr_url",
            "publish_error",
            "task_id",
        ] {
            assert!(!run.contains_key(key), "{key}");
        }
        assert_eq!(run["outcome"], "passed");
        let started = serde_json::to_value(step(StepKind::Author, None, None)).unwrap();
        let started = started.as_object().unwrap();
        for key in ["finished_at", "end", "verdict"] {
            assert!(!started.contains_key(key), "{key}");
        }
    }

    #[test]
    fn run_requests_round_trip_through_json() {
        let run = RunRequest::Run {
            workflow: id(1),
            trigger: RunTrigger::Control,
        };
        let stop = RunRequest::Stop { workflow: id(2) };
        round_trips(run.clone());
        round_trips(stop.clone());
        // Each is tagged by its kind.
        let value = serde_json::to_value(&run).unwrap();
        assert_eq!(value["kind"], "run");
        assert_eq!(value["trigger"], "control");
        let value = serde_json::to_value(&stop).unwrap();
        assert_eq!(value["kind"], "stop");
        assert!(value.get("trigger").is_none());
        // A request that only says what it is loads, with the defaults.
        let bare: RunRequest = serde_json::from_str(r#"{"kind":"run"}"#).unwrap();
        assert_eq!(
            bare,
            RunRequest::Run {
                workflow: Uuid::nil(),
                trigger: RunTrigger::Manual
            }
        );
        // The workflow is the one each names.
        assert_eq!(run.workflow(), id(1));
        assert_eq!(stop.workflow(), id(2));
    }

    // --- command steps ---

    /// The record of a command step that ended as `end`.
    fn command_step(name: &str, end: Option<CommandEnd>, output: &str) -> StepRecord {
        StepRecord {
            kind: StepKind::Command,
            preset_name: String::new(),
            model: None,
            started_at: 100,
            finished_at: end.map(|_| 130),
            end: None,
            verdict: None,
            command_name: name.to_string(),
            command_end: end,
            command_output: output.to_string(),
        }
    }

    #[test]
    fn a_command_step_round_trips_with_its_name_end_and_output() {
        for end in [
            None,
            Some(CommandEnd::Exited(0)),
            Some(CommandEnd::Exited(101)),
            Some(CommandEnd::TimedOut),
            Some(CommandEnd::NotStarted),
            Some(CommandEnd::Killed),
        ] {
            round_trips(command_step(
                "cargo test",
                end,
                "1 failed\nerror: test failed",
            ));
        }
        let record = command_step("cargo test", Some(CommandEnd::Exited(101)), "1 failed");
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["kind"], "command");
        assert_eq!(value["command_name"], "cargo test");
        assert_eq!(value["command_end"], serde_json::json!({"exited": 101}));
        assert_eq!(value["command_output"], "1 failed");
        // A run holding one reads back whole.
        let mut file = full_file();
        file.history[0].steps.insert(1, record.clone());
        file.in_flight
            .as_mut()
            .unwrap()
            .steps
            .push(command_step("", None, ""));
        let back: WorkflowRunFile =
            serde_json::from_str(&serde_json::to_string(&file).unwrap()).unwrap();
        assert_eq!(back, file);
        assert_eq!(back.history[0].steps[1], record);
    }

    #[test]
    fn the_record_of_an_agent_step_is_what_it_was() {
        let value =
            serde_json::to_value(step(StepKind::Author, Some(TurnEnd::Settled), None)).unwrap();
        let object = value.as_object().unwrap();
        for key in ["command_name", "command_end", "command_output"] {
            assert!(!object.contains_key(key), "{key}");
        }
        // A command step that has not ended has no end to write either.
        let running = serde_json::to_value(command_step("make", None, "")).unwrap();
        assert!(!running.as_object().unwrap().contains_key("command_end"));
        assert!(!running.as_object().unwrap().contains_key("command_output"));
        assert_eq!(running["command_name"], "make");
    }

    #[test]
    fn a_run_file_written_before_command_steps_loads() {
        let json = r#"{
            "version": 1,
            "workflow_id": "00000000-0000-0000-0000-000000000001",
            "history": [{
                "id": "00000000-0000-0000-0000-00000000000a",
                "outcome": "passed",
                "steps": [
                    {"kind": "author", "preset_name": "Claude", "started_at": 5,
                     "finished_at": 9, "end": "settled"},
                    {"kind": {"review": {"step": 0, "attempt": 1}}, "preset_name": "Codex",
                     "started_at": 9, "finished_at": 12, "end": "settled", "verdict": "pass"}
                ]
            }],
            "in_flight": {
                "run_id": "00000000-0000-0000-0000-00000000000b",
                "phase": {"review": {"step": 0, "attempt": 1}},
                "steps": [{"kind": "author", "preset_name": "Claude", "started_at": 5}]
            }
        }"#;
        let file: WorkflowRunFile = serde_json::from_str(json).unwrap();
        let steps = &file.history[0].steps;
        assert_eq!(steps.len(), 2);
        for record in steps.iter().chain(&file.in_flight.as_ref().unwrap().steps) {
            assert!(record.command_name.is_empty());
            assert_eq!(record.command_end, None);
            assert!(record.command_output.is_empty());
        }
        assert_eq!(steps[0].end, Some(TurnEnd::Settled));
        assert_eq!(steps[1].verdict, Some(Verdict::Pass));
    }

    #[test]
    fn the_command_step_kind_phase_and_failure_are_written_in_snake_case() {
        assert_eq!(json(&StepKind::Command), r#""command""#);
        assert_eq!(json(&Phase::Command(3)), r#"{"command":3}"#);
        assert_eq!(
            json(&Phase::CheckingFailedCommand(3)),
            r#"{"checking_failed_command":3}"#
        );
        assert_eq!(json(&FailReason::Command(2)), r#"{"command":2}"#);
        assert_eq!(
            json(&RunOutcome::Failed(FailReason::Command(2))),
            r#"{"failed":{"command":2}}"#
        );
        for kind in [StepKind::Command, StepKind::Author] {
            round_trips(kind);
            round_trips(Attention::Step {
                kind,
                end: TurnEnd::Exited,
            });
        }
        round_trips(Phase::Command(0));
        round_trips(Phase::Command(9));
        round_trips(Phase::CheckingFailedCommand(0));
        round_trips(Phase::CheckingFailedCommand(9));
        round_trips(FailReason::Command(4));
        round_trips(RunOutcome::Failed(FailReason::Command(4)));
        // The phase a run is saved in while a command runs reads back.
        let mut file = full_file();
        file.in_flight.as_mut().unwrap().phase = Phase::Command(1);
        round_trips(file.clone());
        file.in_flight.as_mut().unwrap().phase = Phase::CheckingFailedCommand(1);
        round_trips(file);
    }

    #[test]
    fn a_run_that_a_command_failed_wants_attention_and_stops_a_chain() {
        let outcome = RunOutcome::Failed(FailReason::Command(0));
        assert!(outcome.wants_attention());
        assert!(!outcome.chain_finished());
        let workflow = scheduled();
        let mut file = WorkflowRunFile::new(id(1));
        file.push_record(record(7, 200, outcome));
        assert!(needs_attention(&workflow, Some(&file), true, false));
        // A chain that follows a run that finished does not follow this one.
        let upstream = upstream_with(record(7, 200, outcome));
        assert_eq!(
            chain_due(
                &chained(ChainWhen::Finished),
                &armed_at(100),
                Some(&upstream)
            ),
            None
        );
    }
}
