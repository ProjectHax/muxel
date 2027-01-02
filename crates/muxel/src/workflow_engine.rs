//! The engine that carries one workflow run from "someone asked for it" to its
//! [`RunRecord`].
//!
//! The engine owns the bookkeeping: which runs are in flight, each run's
//! [`RunState`], the step being watched, the step records and the run file. The
//! reducer in `muxel-core` decides what happens next; the engine performs the
//! actions it returns by calling the [`Host`], and feeds what comes back to the
//! reducer as events. Everything the engine does to the world goes through the
//! host, so this module knows nothing of the UI and a fake host can drive a
//! whole run.
//!
//! A command step is asked of the host like the other work that must not block:
//! the engine hands it a job and a cancel flag, and its result comes back through
//! [`Engine::deliver`]. The engine cleans a command's output once, gives it to the
//! next command as standard input, and puts it in an agent's prompt only through
//! `command_feed`. A run that ends while a command runs sets its flag.
//!
//! [`Engine::tick`] is the scheduling half: about every 30 seconds it answers
//! queued requests from other windows and `muxel ctl`, fires the workflows whose
//! schedule or chain link has come due, and keeps the run files honest.
//! [`Engine::recover`] settles what a crash left behind when a workspace opens.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use muxel_core::control::AgentState;
use muxel_core::workflow::command::{
    CommandEnd, clean_output, command_excerpt, command_feed, command_stdin,
};
use muxel_core::workflow::prompts::{self, ReviewContext};
use muxel_core::workflow::reducer::{self, RunAction, RunEvent, RunPlan, RunState};
use muxel_core::workflow::run::{
    DeliveryFailure, FireDecision, Gates, InterruptReason, Phase, PublishStage, RunOutcome,
    RunRecord, RunRequest, RunSnapshot, RunTrigger, RunWorktree, SkipReason, StepKind, StepRecord,
    TurnEnd, WorkflowRunFile, requested_decision, scheduled_decision, unchanged_since_last_run,
};
use muxel_core::workflow::step::{
    DeliveryFact, PaneFact, StepProgress, StepSample, StepWatch, step_progress,
};
use muxel_core::workflow::verdict::{Verdict, report_summary};
use muxel_core::workflow::{
    Isolation, LocalClock, PipelineItem, StepAgent, Workflow, WorkflowProblem, command_feeding,
    step_preset,
};
use muxel_core::{AgentPreset, Uuid};
use muxel_store::workflows::WorkflowStore;

use crate::workflow_command::CommandJob;

/// The longest stretch one [`Engine::observe`] adds to a step's elapsed time, in
/// milliseconds. A computer that slept for an hour adds this much, not an hour.
const MAX_OBSERVE_GAP_MS: i64 = 5_000;
/// How many characters of a review report one summary line keeps.
const SUMMARY_CHARS: usize = 200;
/// How many characters of a review report a task's description keeps.
const TASK_REPORT_CHARS: usize = 8_000;
/// How old a queued request may get before [`Engine::tick`] drops it unhandled.
/// How long a head check may go unanswered before the run starts without it.
pub(crate) const HEAD_CHECK_MAX_AGE_SECS: u64 = 120;

pub(crate) const REQUEST_MAX_AGE: Duration = Duration::from_secs(120);

/// Names one run of one workflow, so a result that arrives late can be told from
/// one the run is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Ticket {
    pub workflow: Uuid,
    pub run: Uuid,
}

/// The time, as the host reads it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Now {
    /// Unix seconds, with the local time of day and weekday.
    pub clock: LocalClock,
    /// Unix milliseconds.
    pub ms: i64,
}

/// What the host knows about a workflow's project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectFacts {
    /// The project's folder.
    pub root: PathBuf,
    /// False for an SSH-remote project.
    pub local: bool,
}

/// Where a run's agents work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunWorkspace {
    /// The folder the agents work in.
    pub dir: PathBuf,
    /// The commit the run started from.
    pub base_sha: String,
    /// The worktree made for the run. `None` for an in-place run.
    pub worktree: Option<RunWorktree>,
}

/// What the author left behind, counted by git.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChangeSummary {
    /// Commits after the base.
    pub commits: u32,
    /// Staged, unstaged and untracked entries.
    pub dirty: u32,
    /// Files changed in all.
    pub files: u32,
}

/// Make the place a run works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrepareJob {
    pub project: Uuid,
    /// The project's folder.
    pub root: PathBuf,
    pub isolation: Isolation,
    pub run: Uuid,
    /// The workflow's name, for the worktree's label.
    pub name: String,
}

/// Start a step's pane and give it its prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StepSpawn {
    pub ticket: Ticket,
    pub kind: StepKind,
    pub project: Uuid,
    /// The step's preset, with its model and effort override applied.
    pub preset: AgentPreset,
    pub pane_name: String,
    pub prompt: String,
    /// Shift+Tab presses to send once the agent has started.
    pub auto_mode_presses: u8,
    /// The folder the pane works in.
    pub dir: PathBuf,
    pub worktree: Option<RunWorktree>,
    /// The pane to open this one next to.
    pub beside: Option<Uuid>,
}

/// Read the report a review step wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerdictJob {
    pub dir: PathBuf,
    /// The report's path under `dir`.
    pub rel_path: String,
    /// The review's pane, for its reply when there is no report file.
    pub pane: Uuid,
}

/// One stage of publishing a passed run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PublishJob {
    pub worktree: Uuid,
    pub dir: PathBuf,
    pub branch: String,
    /// The commit message.
    pub message: String,
    /// The pull request's title.
    pub title: String,
    /// The pull request's description.
    pub body: String,
}

/// What the host sees of a step's pane at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PaneSample {
    pub pane: PaneFact,
    pub delivery: DeliveryFact,
    pub state: Option<AgentState>,
    pub work_started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub blocked_at: Option<i64>,
}

/// The result of asynchronous host work, handed to [`Engine::deliver`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Prepared(Result<RunWorkspace, String>),
    Changes(Result<ChangeSummary, String>),
    Verdict {
        verdict: Verdict,
        report: String,
    },
    /// `Ok` is the unix millisecond the fix instruction was submitted.
    FixSent(Result<i64, DeliveryFailure>),
    /// The fix instruction was not typed. With `asking`, the author's pane waits
    /// for the person's answer, or doesn't show its input box. Without, it is
    /// working or its composer may hold a draft.
    FixNotTyped {
        asking: bool,
    },
    /// `Ok(Some(url))` from the pull-request stage, `Ok(None)` from the others.
    Published(Result<Option<String>, String>),
    /// Command step `command` of the workflow is over: how, and what it wrote,
    /// raw.
    Command {
        command: usize,
        end: CommandEnd,
        output: Vec<u8>,
    },
}

/// Something the person should hear about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// A step is waiting on a permission or a choice.
    Blocked {
        workflow: Uuid,
        name: String,
        kind: StepKind,
        pane: Uuid,
    },
    /// A run is over.
    Finished {
        workflow: Uuid,
        name: String,
        outcome: RunOutcome,
        /// The last review's one-line summary, or empty when no review ran.
        summary: String,
        pr_url: Option<String>,
        /// Publishing a passed run failed; the verdict stands.
        publish_failed: bool,
        /// A pane the run left open for the person to look at.
        pane: Option<Uuid>,
    },
    /// Too many kept worktrees hold a workflow back until somebody frees a place.
    Backlog { workflow: Uuid, name: String },
}

/// Why [`Engine::start`] did not start a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartRefusal {
    ProjectNotOpen,
    RemoteProject,
    CannotRun(Vec<WorkflowProblem>),
    Skip(SkipReason),
}

/// Everything the engine does to the world.
pub(crate) trait Host {
    fn now(&self) -> Now;
    /// The project, when it is in this window's workspace. Whether another
    /// workflow's in-place run is in flight on it is the engine's own knowledge,
    /// so the host is not asked.
    fn project(&self, id: Uuid) -> Option<ProjectFacts>;
    fn presets(&self) -> Vec<AgentPreset>;
    /// Whether the workspace still has the worktree.
    fn worktree_exists(&self, id: Uuid) -> bool;

    // Asynchronous: the host does the work and later calls `Engine::deliver`, or
    // `Engine::head_checked`.
    /// Read the HEAD commit of the project folder `dir`, for `workflow`'s
    /// "only when changed" check named by `token`.
    fn check_head(&mut self, workflow: Uuid, token: Uuid, dir: PathBuf);
    fn prepare(&mut self, ticket: Ticket, job: PrepareJob);
    fn check_changes(&mut self, ticket: Ticket, dir: PathBuf, base_sha: String);
    fn read_verdict(&mut self, ticket: Ticket, job: VerdictJob);
    fn send_fix(&mut self, ticket: Ticket, pane: Uuid, text: String);
    fn publish(&mut self, ticket: Ticket, stage: PublishStage, job: PublishJob);
    /// Run command step `command` of the run's workflow, as `job` says, and
    /// deliver [`Delivery::Command`] when it is over, however it ends. Setting
    /// `cancel` is the engine telling the host the run no longer wants the command:
    /// it is to be killed, and its delivery will be dropped.
    fn run_command(
        &mut self,
        ticket: Ticket,
        command: usize,
        job: CommandJob,
        cancel: Arc<AtomicBool>,
    );

    // Immediate.
    /// Start a step's pane. `Ok` is the new pane's id.
    fn spawn_step(&mut self, spawn: StepSpawn) -> Result<Uuid, String>;
    fn sample(&self, pane: Uuid) -> PaneSample;
    /// Goes up with every key or paste into the pane. `None` without a terminal.
    fn input_rev(&self, pane: Uuid) -> Option<u64>;
    /// Whether something typed or pasted into the pane wasn't sent, or may not have been.
    fn holds_draft(&self, pane: Uuid) -> bool;
    fn background_work(&self, pane: Uuid) -> bool;
    fn keep_pane(&self, pane: Uuid) -> bool {
        self.background_work(pane) || self.holds_draft(pane)
    }
    fn close_pane(&mut self, pane: Uuid);
    /// The run is done with the worktree; keep it for the person.
    fn release_worktree(&mut self, worktree: &RunWorktree);
    /// The run saw nothing in the worktree; remove it and its panes. `false` when it
    /// holds work after all, or that can't be told, or one of its panes
    /// [needs to stay open](Self::keep_pane).
    fn discard_worktree(&mut self, worktree: &RunWorktree, owned: [Option<Uuid>; 2]) -> bool;
    fn create_task(&mut self, project: Uuid, title: String, body: String) -> Option<Uuid>;
    fn notify(&mut self, notice: Notice);
}

/// What the engine borrows to act on one run: the host, the store, and the
/// workflow's run file.
struct Io<'a> {
    host: &'a mut dyn Host,
    store: &'a WorkflowStore,
    file: &'a mut WorkflowRunFile,
}

/// Save a run file, and say whether that worked. A failure is logged and the run goes on.
fn save(store: &WorkflowStore, file: &WorkflowRunFile) -> bool {
    let saved = store.save_runs(file);
    if let Err(error) = &saved {
        log::warn!(
            "could not save the run file of workflow {}: {error:#}",
            file.workflow_id
        );
    }
    saved.is_ok()
}

/// The step being watched, and what the engine has seen of it.
struct Watching {
    pane: Uuid,
    kind: StepKind,
    watch: StepWatch,
    /// How long the step has run, counted by the engine from its observations.
    elapsed_ms: i64,
    /// When the step was last observed, in unix milliseconds.
    last_observed_ms: Option<i64>,
    /// The delivery fact to use instead of the host's. A fix step sets it: the
    /// host's fact for the author's pane describes the first prompt.
    delivery: Option<DeliveryFact>,
    /// A blocked notice has been sent for this step.
    notified: bool,
}

impl Watching {
    fn new(pane: Uuid, kind: StepKind, timeout_secs: u64, delivery: Option<DeliveryFact>) -> Self {
        Self {
            pane,
            kind,
            watch: StepWatch::new(timeout_secs),
            elapsed_ms: 0,
            last_observed_ms: None,
            delivery,
            notified: false,
        }
    }

    /// Count the time since the last observation, up to [`MAX_OBSERVE_GAP_MS`].
    /// The first observation counts nothing.
    fn tick(&mut self, now_ms: i64) {
        if let Some(previous) = self.last_observed_ms {
            self.elapsed_ms += now_ms.saturating_sub(previous).clamp(0, MAX_OBSERVE_GAP_MS);
        }
        self.last_observed_ms = Some(now_ms);
    }
}

/// A fix instruction the author hasn't got yet.
struct PendingFix {
    text: String,
    /// The host held it back, and wasn't asked again since.
    held: bool,
}

/// What a command step printed and how it ended, kept for the item it feeds.
struct CommandOutcome {
    end: CommandEnd,
    /// Cleaned once ([`clean_output`]), when it came in.
    output: String,
}

/// How a step is to be started.
struct Launch {
    kind: StepKind,
    agent: StepAgent,
    pane_name: String,
    prompt: String,
    beside: Option<Uuid>,
}

/// A run in flight.
pub(crate) struct ActiveRun {
    /// The workflow as it was when the run started: a run never sees later edits.
    workflow: Workflow,
    /// The project's folder.
    root: PathBuf,
    run: Uuid,
    trigger: RunTrigger,
    /// Unix seconds.
    started_at: u64,
    state: RunState,
    workspace: Option<RunWorkspace>,
    steps: Vec<StepRecord>,
    watching: Option<Watching>,
    /// While git looks, keep the author's clock and whether work was still
    /// running when we asked. A task can finish before the answer gets here.
    checking_author: Option<(Watching, bool)>,
    fix: Option<PendingFix>,
    /// The latest reviewer's pane, and its [`Host::input_rev`] at its verdict.
    reviewed: Option<(Uuid, Option<u64>)>,
    /// The cancel flag of the command step that is running, if one is.
    running_command: Option<Arc<AtomicBool>>,
    /// What each command step last printed, by its index in the workflow's
    /// commands. A command that runs again, as a review's does after a fix round,
    /// replaces its entry.
    command_results: HashMap<usize, CommandOutcome>,
    blocked: bool,
    changes: Option<ChangeSummary>,
    /// One line from each review step's latest report, in the order they were
    /// read: the step's index, and the line.
    summaries: Vec<(usize, String)>,
    detail: Option<String>,
    pr_url: Option<String>,
    publish_error: Option<String>,
    task_id: Option<Uuid>,
    worktree_gone: bool,
    /// Panes the run closed.
    closed: Vec<Uuid>,
    /// The run's record has been written.
    finished: bool,
}

impl ActiveRun {
    fn new(
        workflow: Workflow,
        root: PathBuf,
        run: Uuid,
        trigger: RunTrigger,
        started_at: u64,
    ) -> Self {
        let state = RunState::new(RunPlan::of(&workflow));
        Self {
            workflow,
            root,
            run,
            trigger,
            started_at,
            state,
            workspace: None,
            steps: Vec::new(),
            watching: None,
            checking_author: None,
            fix: None,
            reviewed: None,
            running_command: None,
            command_results: HashMap::new(),
            blocked: false,
            changes: None,
            summaries: Vec::new(),
            detail: None,
            pr_url: None,
            publish_error: None,
            task_id: None,
            worktree_gone: false,
            closed: Vec::new(),
            finished: false,
        }
    }

    pub fn run_id(&self) -> Uuid {
        self.run
    }

    // For tests: nothing else asks.
    #[cfg(test)]
    pub fn trigger(&self) -> RunTrigger {
        self.trigger
    }

    /// When the run began, in unix seconds.
    pub fn started_at(&self) -> u64 {
        self.started_at
    }

    pub fn phase(&self) -> Phase {
        self.state.phase
    }

    /// The watched step is waiting on a person.
    pub fn blocked(&self) -> bool {
        self.blocked
    }

    /// The pane of the step being watched, if one is.
    pub fn watched_pane(&self) -> Option<Uuid> {
        self.watching.as_ref().map(|watching| watching.pane)
    }

    /// The steps so far.
    // For tests: nothing else asks.
    #[cfg(test)]
    pub fn steps(&self) -> &[StepRecord] {
        &self.steps
    }

    pub fn author_pane(&self) -> Option<Uuid> {
        self.state.author_pane
    }

    /// The pane of the review that is running or was last read, while the run
    /// still holds it.
    pub fn review_pane(&self) -> Option<Uuid> {
        self.state.review_pane
    }

    /// The workflow as it was when the run started.
    pub fn workflow(&self) -> &Workflow {
        &self.workflow
    }

    pub fn worktree(&self) -> Option<&RunWorktree> {
        self.workspace
            .as_ref()
            .and_then(|workspace| workspace.worktree.as_ref())
    }

    fn ticket(&self) -> Ticket {
        Ticket {
            workflow: self.workflow.id,
            run: self.run,
        }
    }

    /// Move the run on by one event, perform what the reducer asks for, and
    /// save where the run is up to. Events that performing an action produces
    /// are applied afterwards, in order.
    fn apply(&mut self, io: &mut Io<'_>, event: RunEvent) {
        let mut events = VecDeque::from([event]);
        while let Some(event) = events.pop_front() {
            let actions = reducer::step(&mut self.state, event);
            let mut produced = Vec::new();
            for action in actions {
                produced.extend(self.perform(io, action));
            }
            self.checkpoint(io);
            events.extend(produced);
        }
    }

    /// Write the run's snapshot into its file. A finished run has already
    /// cleared it.
    fn checkpoint(&mut self, io: &mut Io<'_>) {
        if self.finished {
            return;
        }
        io.file.in_flight = Some(RunSnapshot {
            run_id: self.run,
            trigger: self.trigger,
            started_at: self.started_at,
            heartbeat_at: io.host.now().clock.now,
            phase: self.state.phase,
            base_sha: self
                .workspace
                .as_ref()
                .map(|workspace| workspace.base_sha.clone()),
            worktree: self.worktree().cloned(),
            panes: self
                .state
                .author_pane
                .into_iter()
                .chain(self.state.review_pane)
                .collect(),
            steps: self.steps.clone(),
        });
        save(io.store, io.file);
    }

    /// Do one thing the reducer asked for. `Some` is an event it produced.
    fn perform(&mut self, io: &mut Io<'_>, action: RunAction) -> Option<RunEvent> {
        match action {
            RunAction::Prepare => {
                let job = PrepareJob {
                    project: self.workflow.project_id,
                    root: self.root.clone(),
                    isolation: self.workflow.isolation,
                    run: self.run,
                    name: self.workflow.name.clone(),
                };
                io.host.prepare(self.ticket(), job);
                None
            }
            RunAction::SpawnAuthor => {
                let feed = self.feed_before(PipelineItem::Author);
                let launch = Launch {
                    kind: StepKind::Author,
                    agent: self.workflow.author.clone(),
                    pane_name: self.workflow.name.clone(),
                    prompt: prompts::author_prompt(&self.workflow, feed.as_deref()),
                    beside: None,
                };
                Some(self.spawn(io, launch))
            }
            RunAction::SpawnReviewer { step, attempt } => {
                Some(self.spawn_reviewer(io, step, attempt))
            }
            RunAction::RunCommand { command } => self.run_command(io, command),
            RunAction::CheckChanges => {
                let Some(workspace) = self.workspace.clone() else {
                    return Some(self.lacks("workspace", RunEvent::ChangesChecked(None)));
                };
                io.host
                    .check_changes(self.ticket(), workspace.dir, workspace.base_sha);
                None
            }
            RunAction::ReadVerdict { step, attempt } => {
                let (Some(workspace), Some(pane)) =
                    (self.workspace.as_ref(), self.state.review_pane)
                else {
                    return Some(self.lacks(
                        "workspace or review pane",
                        RunEvent::VerdictRead(Verdict::Missing),
                    ));
                };
                let job = VerdictJob {
                    dir: workspace.dir.clone(),
                    rel_path: prompts::report_rel_path(self.run, step, attempt),
                    pane,
                };
                io.host.read_verdict(self.ticket(), job);
                None
            }
            RunAction::SendFix {
                step,
                attempt,
                round,
            } => {
                let Some(pane) = self.state.author_pane else {
                    return Some(self.lacks("author pane", RunEvent::FixSent(false)));
                };
                let text = prompts::fix_prompt(
                    &prompts::report_rel_path(self.run, step, attempt),
                    round,
                    self.state.plan.max_fix_rounds,
                );
                let started_at = io.host.now().clock.now;
                self.steps.push(self.fix_record(round, started_at));
                self.fix = Some(PendingFix {
                    text: text.clone(),
                    held: false,
                });
                io.host.send_fix(self.ticket(), pane, text);
                None
            }
            RunAction::Publish(stage) => {
                let Some(workspace) = self.workspace.as_ref() else {
                    return Some(self.lacks("workspace", RunEvent::Published(false)));
                };
                let Some(worktree) = workspace.worktree.as_ref() else {
                    return Some(self.lacks("worktree", RunEvent::Published(false)));
                };
                // A report that is only its verdict line has no summary.
                let summaries: Vec<String> = self
                    .summaries
                    .iter()
                    .map(|(_, summary)| summary.clone())
                    .filter(|summary| !summary.is_empty())
                    .collect();
                let job = PublishJob {
                    worktree: worktree.id,
                    dir: workspace.dir.clone(),
                    branch: worktree.branch.clone(),
                    message: prompts::commit_message(&self.workflow.name),
                    title: prompts::pr_title(&self.workflow.name),
                    body: prompts::pr_body(&self.workflow.prompt, &summaries),
                };
                io.host.publish(self.ticket(), stage, job);
                None
            }
            RunAction::CreateTask { step, attempt } => {
                let report = io
                    .store
                    .load_report(self.run, step, attempt)
                    .unwrap_or_default();
                let body = prompts::task_body(
                    self.worktree().map(|worktree| worktree.branch.as_str()),
                    &report,
                    TASK_REPORT_CHARS,
                );
                self.task_id = io.host.create_task(
                    self.workflow.project_id,
                    prompts::task_title(&self.workflow.name),
                    body,
                );
                None
            }
            RunAction::ReleaseWorktree => {
                if let Some(worktree) = self.worktree() {
                    io.host.release_worktree(worktree);
                }
                None
            }
            RunAction::DiscardWorktree => {
                if let Some(worktree) = self.worktree().cloned() {
                    self.worktree_gone = !self.author_busy(io.host)
                        && io
                            .host
                            .discard_worktree(&worktree, [self.author_pane(), self.review_pane()]);
                    if !self.worktree_gone {
                        // Keep the worktree and close only a free author pane.
                        io.host.release_worktree(&worktree);
                        if let Some(pane) = self.state.author_pane {
                            self.close_pane(io, pane);
                        }
                    }
                }
                None
            }
            RunAction::ClosePane(pane) => {
                self.close_pane(io, pane);
                None
            }
            RunAction::Finish(outcome) => {
                self.finish(io, outcome);
                None
            }
        }
    }

    /// A shell can disappear from the listing as the author wakes up to
    /// read its output. Check again at cleanup, after git or review.
    fn author_busy(&self, host: &dyn Host) -> bool {
        self.author_pane().is_some_and(|pane| {
            matches!(
                host.sample(pane).state,
                Some(AgentState::Working | AgentState::Blocked)
            )
        })
    }

    /// The pane may still hold work, or somebody may have gone on with the
    /// reviewer after its verdict while a fix waited.
    fn close_pane(&mut self, io: &mut Io<'_>, pane: Uuid) {
        if self.author_pane() == Some(pane) && self.author_busy(io.host) {
            return;
        }
        let went_on = self.reviewed.is_some_and(|(reviewer, input_rev)| {
            reviewer == pane && io.host.input_rev(pane) != input_rev
        });
        if !went_on && !io.host.keep_pane(pane) {
            io.host.close_pane(pane);
            self.closed.push(pane);
        }
    }

    /// Something the run should hold at this point is missing, which the
    /// reducer's ordering rules out. The run says so in its detail and goes on
    /// with `failure`.
    fn lacks(&mut self, what: &str, failure: RunEvent) -> RunEvent {
        self.detail = Some(format!("the run has no {what}"));
        failure
    }

    fn spawn_reviewer(&mut self, io: &mut Io<'_>, step: usize, attempt: u8) -> RunEvent {
        let kind = StepKind::Review { step, attempt };
        let Some(review) = self.workflow.reviews.get(step).cloned() else {
            return self.lacks("such review step", RunEvent::SpawnFailed { kind });
        };
        let Some(base_sha) = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.base_sha.clone())
        else {
            return self.lacks("workspace", RunEvent::SpawnFailed { kind });
        };
        let pane_name = if review.name.trim().is_empty() {
            format!("{} review", self.workflow.name)
        } else {
            format!("{}: {}", self.workflow.name, review.name)
        };
        let feed = self.feed_before(PipelineItem::Review(step));
        let prompt = prompts::review_prompt(
            &review.prompt,
            &ReviewContext {
                task: &self.workflow.prompt,
                base_sha: Some(&base_sha),
                report_path: &prompts::report_rel_path(self.run, step, attempt),
                attempt,
                feed: feed.as_deref(),
            },
        );
        let launch = Launch {
            kind,
            agent: review.agent,
            pane_name,
            prompt,
            beside: self.state.author_pane,
        };
        self.spawn(io, launch)
    }

    /// What the command right before `item` printed, as the block its prompt
    /// carries. The one place a command's output is put in front of an agent.
    /// `None` when no command is right before it.
    fn feed_before(&self, item: PipelineItem) -> Option<String> {
        let command = command_feeding(&self.state.plan.pipeline, item)?;
        let name = self.workflow.commands.get(command)?.display_name();
        let result = self.command_results.get(&command)?;
        Some(command_feed(&name, &result.end, &result.output))
    }

    /// Start command step `command`: give it a record, and have the host run it
    /// with what the command right before it printed on its standard input. `Some`
    /// is the event for a run that cannot do it.
    fn run_command(&mut self, io: &mut Io<'_>, command: usize) -> Option<RunEvent> {
        let failed = RunEvent::CommandDone {
            command,
            failed: true,
        };
        let Some(step) = self.workflow.commands.get(command) else {
            return Some(self.lacks("such command step", failed));
        };
        let Some(workspace) = self.workspace.as_ref() else {
            return Some(self.lacks("workspace", failed));
        };
        let name = step.display_name();
        let mut env = vec![
            (
                "MUXEL_WORKFLOW_NAME".to_string(),
                self.workflow.name.clone(),
            ),
            ("MUXEL_WORKFLOW_RUN_ID".to_string(), self.run.to_string()),
        ];
        if !workspace.base_sha.is_empty() {
            env.push((
                "MUXEL_WORKFLOW_BASE_SHA".to_string(),
                workspace.base_sha.clone(),
            ));
        }
        let job = CommandJob {
            dir: workspace.dir.clone(),
            command: step.command.clone(),
            stdin: command_feeding(&self.state.plan.pipeline, PipelineItem::Command(command))
                .and_then(|feeder| self.command_results.get(&feeder))
                .map(|result| command_stdin(&result.output)),
            timeout: Duration::from_secs(u64::from(step.timeout_minutes) * 60),
            env,
        };
        self.steps.push(StepRecord {
            kind: StepKind::Command,
            preset_name: String::new(),
            model: None,
            started_at: io.host.now().clock.now,
            finished_at: None,
            end: None,
            verdict: None,
            command_name: name,
            command_end: None,
            command_output: String::new(),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        self.running_command = Some(Arc::clone(&cancel));
        io.host.run_command(self.ticket(), command, job, cancel);
        None
    }

    /// The running command step is over, however it ended: end its record, keep
    /// what it printed for the item it feeds, and say how it went.
    fn command_done(
        &mut self,
        io: &mut Io<'_>,
        command: usize,
        end: CommandEnd,
        output: &[u8],
    ) -> RunEvent {
        self.running_command = None;
        let output = clean_output(output);
        let at = io.host.now().clock.now;
        self.end_command_record(end, command_excerpt(&output), at);
        self.command_results
            .insert(command, CommandOutcome { end, output });
        RunEvent::CommandDone {
            command,
            failed: end.failed(),
        }
    }

    /// End the record of the command step that is running.
    fn end_command_record(&mut self, end: CommandEnd, excerpt: String, at: u64) {
        if let Some(record) = self
            .steps
            .iter_mut()
            .rev()
            .find(|record| record.kind == StepKind::Command && record.command_end.is_none())
        {
            record.finished_at = Some(at);
            record.command_end = Some(end);
            record.command_output = excerpt;
        }
    }

    /// The run is over. A command step that is still running is not wanted any
    /// more: its flag has the host kill it, and its record says it was stopped.
    /// What the host delivers when it has, comes to a run that is gone.
    fn stop_command(&mut self, io: &mut Io<'_>) {
        let Some(cancel) = self.running_command.take() else {
            return;
        };
        cancel.store(true, Ordering::SeqCst);
        let at = io.host.now().clock.now;
        self.end_command_record(CommandEnd::Killed, String::new(), at);
    }

    /// Start a step's pane. On success the step gets a record and a watch; the
    /// returned event says how it went.
    fn spawn(&mut self, io: &mut Io<'_>, launch: Launch) -> RunEvent {
        let Launch {
            kind,
            agent,
            pane_name,
            prompt,
            beside,
        } = launch;
        let failed = RunEvent::SpawnFailed { kind };
        let Some(workspace) = self.workspace.clone() else {
            return self.lacks("workspace", failed);
        };
        let preset = match launch_preset(kind, &agent, &io.host.presets()) {
            Ok(preset) => preset,
            Err(text) => {
                self.detail = Some(text);
                return failed;
            }
        };
        let preset_name = preset.name.clone();
        let spawn = StepSpawn {
            ticket: self.ticket(),
            kind,
            project: self.workflow.project_id,
            preset,
            pane_name,
            prompt,
            auto_mode_presses: agent.auto_mode_presses,
            dir: workspace.dir,
            worktree: workspace.worktree,
            beside,
        };
        match io.host.spawn_step(spawn) {
            Ok(pane) => {
                self.steps.push(StepRecord {
                    kind,
                    preset_name,
                    model: agent.model,
                    started_at: io.host.now().clock.now,
                    finished_at: None,
                    end: None,
                    verdict: None,
                    command_name: String::new(),
                    command_end: None,
                    command_output: String::new(),
                });
                self.watching = Some(Watching::new(pane, kind, self.timeout_secs(), None));
                RunEvent::Spawned { kind, pane }
            }
            Err(text) => {
                self.detail = Some(text);
                failed
            }
        }
    }

    /// How long a step may run before the run stops waiting for it.
    fn timeout_secs(&self) -> u64 {
        u64::from(self.workflow.step_timeout_minutes) * 60
    }

    /// The record of a fix step: the author's, run again.
    fn fix_record(&self, round: u8, started_at: u64) -> StepRecord {
        let author = self
            .steps
            .iter()
            .find(|record| record.kind == StepKind::Author);
        StepRecord {
            kind: StepKind::Fix { round },
            preset_name: author
                .map(|record| record.preset_name.clone())
                .unwrap_or_default(),
            model: author.and_then(|record| record.model.clone()),
            started_at,
            finished_at: None,
            end: None,
            verdict: None,
            command_name: String::new(),
            command_end: None,
            command_output: String::new(),
        }
    }

    /// End the record of the step that is running as `kind`.
    fn finish_step(&mut self, kind: StepKind, end: TurnEnd, at: u64) {
        if let Some(record) = self
            .steps
            .iter_mut()
            .rev()
            .find(|record| record.kind == kind && record.end.is_none())
        {
            record.finished_at = Some(at);
            record.end = Some(end);
        }
    }

    /// The pane a person would look at first once the run is over: the
    /// review's, else the author's, whichever the run left open.
    fn open_pane(&self) -> Option<Uuid> {
        [self.state.review_pane, self.state.author_pane]
            .into_iter()
            .flatten()
            .find(|pane| !self.closed.contains(pane))
    }

    /// Write the run's record, clear its snapshot and tell the person. A command
    /// step that is still running is stopped first. The engine drops the run once
    /// the call returns, so by the time the host hears of it the run is no longer
    /// in flight.
    fn finish(&mut self, io: &mut Io<'_>, outcome: RunOutcome) {
        self.stop_command(io);
        let summary = self
            .summaries
            .last()
            .map(|(_, summary)| summary.clone())
            .unwrap_or_default();
        io.file.push_record(RunRecord {
            id: self.run,
            trigger: self.trigger,
            started_at: self.started_at,
            finished_at: io.host.now().clock.now,
            outcome,
            base_sha: self
                .workspace
                .as_ref()
                .map(|workspace| workspace.base_sha.clone()),
            worktree: self.worktree().cloned(),
            worktree_gone: self.worktree_gone,
            commits: self.changes.map(|changes| changes.commits),
            files_changed: self.changes.map(|changes| changes.files),
            fix_rounds: self.state.fix_rounds,
            steps: self.steps.clone(),
            summary: summary.clone(),
            detail: self.detail.clone(),
            pr_url: self.pr_url.clone(),
            publish_error: self.publish_error.clone(),
            task_id: self.task_id,
        });
        io.file.in_flight = None;
        save(io.store, io.file);
        self.finished = true;
        if matches!(outcome, RunOutcome::NoChanges | RunOutcome::Interrupted(_)) {
            return;
        }
        // A run that stopped before any review has no summary: say why it
        // stopped instead.
        let summary = match (&self.detail, outcome) {
            (Some(detail), RunOutcome::Failed(_) | RunOutcome::NeedsAttention(_))
                if summary.is_empty() =>
            {
                detail.clone()
            }
            _ => summary,
        };
        io.host.notify(Notice::Finished {
            workflow: self.workflow.id,
            name: self.workflow.name.clone(),
            outcome,
            summary,
            pr_url: self.pr_url.clone(),
            publish_failed: self.publish_error.is_some(),
            pane: self.open_pane(),
        });
    }

    /// Take in the result of asynchronous host work. A result the run is not
    /// waiting for, such as one reported twice, changes nothing.
    fn deliver(&mut self, io: &mut Io<'_>, delivery: Delivery) {
        let event = match (self.state.phase, delivery) {
            (Phase::Preparing, Delivery::Prepared(Ok(workspace))) => {
                let worktree = workspace.worktree.is_some();
                // What "only when changed" compares the project with next time.
                io.file.last_base_sha = Some(workspace.base_sha.clone());
                self.workspace = Some(workspace);
                RunEvent::Prepared { worktree }
            }
            (Phase::Preparing, Delivery::Prepared(Err(text))) => {
                self.detail = Some(text);
                RunEvent::PrepareFailed
            }
            // The author's check, and the one after a command that ends the run
            // when it fails: git is asked the same question and answers the same.
            (
                Phase::CheckingChanges | Phase::CheckingFailedCommand(_),
                Delivery::Changes(Ok(summary)),
            ) => {
                let changed = summary.commits > 0 || summary.dirty > 0;
                if let Some((mut author, busy)) = self.checking_author.take()
                    && !changed
                    && (busy || io.host.background_work(author.pane))
                {
                    // A clean result can predate the task's output. Wait for
                    // another settled sample before asking git again. Time
                    // spent in git counts like any other gap between samples.
                    author.watch.wait_again();
                    self.watching = Some(author);
                    if let Some(step) = self.steps.last_mut() {
                        step.end = None;
                        step.finished_at = None;
                    }
                    RunEvent::AuthorStillWorking
                } else {
                    self.changes = Some(summary);
                    RunEvent::ChangesChecked(Some(changed))
                }
            }
            (
                Phase::CheckingChanges | Phase::CheckingFailedCommand(_),
                Delivery::Changes(Err(text)),
            ) => {
                self.detail = Some(text);
                RunEvent::ChangesChecked(None)
            }
            (Phase::ReadingVerdict { step, attempt }, Delivery::Verdict { verdict, report }) => {
                self.verdict_read(io, step, attempt, verdict, &report);
                RunEvent::VerdictRead(verdict)
            }
            (Phase::Fixing { round, .. }, Delivery::FixSent(result)) if !self.state.fix_sent => {
                self.fix_sent(io, round, result)
            }
            (Phase::Fixing { round, .. }, Delivery::FixNotTyped { asking })
                if !self.state.fix_sent =>
            {
                // An answer sets the agent to work, and its keys can read as a
                // draft: neither ends a run that waited for it.
                if asking || self.watching.is_some() {
                    self.hold_fix(io, round, asking);
                    return;
                }
                self.fix_sent(io, round, Err(DeliveryFailure::Busy))
            }
            (Phase::Publishing(_), Delivery::Published(Ok(url))) => {
                if let Some(url) = url {
                    self.pr_url = Some(url);
                }
                RunEvent::Published(true)
            }
            (Phase::Publishing(_), Delivery::Published(Err(text))) => {
                self.publish_error = Some(text);
                RunEvent::Published(false)
            }
            // Only the command the run waits for.
            (
                Phase::Command(running),
                Delivery::Command {
                    command,
                    end,
                    output,
                },
            ) if command == running => self.command_done(io, command, end, &output),
            _ => return,
        };
        self.apply(io, event);
    }

    /// Keep a review's report and what it decided.
    fn verdict_read(
        &mut self,
        io: &mut Io<'_>,
        step: usize,
        attempt: u8,
        verdict: Verdict,
        report: &str,
    ) {
        if let Err(error) = io.store.save_report(self.run, step, attempt, report) {
            log::warn!(
                "could not keep the review report of workflow run {}: {error:#}",
                self.run
            );
        }
        let reviewer = self.state.review_pane;
        self.reviewed = reviewer.map(|pane| (pane, io.host.input_rev(pane)));
        let kind = StepKind::Review { step, attempt };
        if let Some(record) = self
            .steps
            .iter_mut()
            .rev()
            .find(|record| record.kind == kind)
        {
            record.verdict = Some(verdict);
        }
        self.summaries.retain(|(reviewed, _)| *reviewed != step);
        self.summaries
            .push((step, report_summary(report, SUMMARY_CHARS)));
    }

    /// The fix instruction reached the author, or did not. When it did, the
    /// author's second turn is watched, and only evidence of work after the
    /// instruction counts. The time it waited for a person is part of the step's.
    fn fix_sent(
        &mut self,
        io: &mut Io<'_>,
        round: u8,
        result: Result<i64, DeliveryFailure>,
    ) -> RunEvent {
        self.fix = None;
        let waited = self.watching.take();
        self.blocked = false;
        match result {
            Ok(at_ms) => {
                let Some(pane) = self.state.author_pane else {
                    return self.lacks("author pane", RunEvent::FixSent(false));
                };
                let mut watching = Watching::new(
                    pane,
                    StepKind::Fix { round },
                    self.timeout_secs(),
                    Some(DeliveryFact::Submitted { at_ms }),
                );
                if let Some(waited) = waited {
                    watching.elapsed_ms = waited.elapsed_ms;
                    watching.last_observed_ms = waited.last_observed_ms;
                }
                self.watching = Some(watching);
                RunEvent::FixSent(true)
            }
            Err(failure) => {
                self.detail = Some(format!(
                    "the fix instruction was not delivered ({failure:?})"
                ));
                let at = io.host.now().clock.now;
                self.finish_step(StepKind::Fix { round }, TurnEnd::NotDelivered(failure), at);
                RunEvent::FixSent(false)
            }
        }
    }

    /// Keep a fix instruction until the person has dealt with what is up in the
    /// author's pane. [`Self::observe`] tries it again. They're told once, and not at
    /// the first try: an agent can hide its input box for a moment while it draws.
    fn hold_fix(&mut self, io: &mut Io<'_>, round: u8, asking: bool) {
        let timeout_secs = self.timeout_secs();
        let (Some(pane), Some(fix)) = (self.state.author_pane, self.fix.as_mut()) else {
            return;
        };
        fix.held = true;
        self.blocked = asking;
        let kind = StepKind::Fix { round };
        let tried_before = self.watching.is_some();
        let watching = self.watching.get_or_insert_with(|| {
            Watching::new(pane, kind, timeout_secs, Some(DeliveryFact::Pending))
        });
        if asking && tried_before && !std::mem::replace(&mut watching.notified, true) {
            io.host.notify(Notice::Blocked {
                workflow: self.workflow.id,
                name: self.workflow.name.clone(),
                kind,
                pane,
            });
        }
    }

    /// Look at the watched step's pane once.
    fn observe(&mut self, io: &mut Io<'_>) {
        // It may be on its way in.
        if self.fix.as_ref().is_some_and(|fix| !fix.held) {
            return;
        }
        let Some(watching) = self.watching.as_mut() else {
            return;
        };
        let now = io.host.now();
        let fact = io.host.sample(watching.pane);
        watching.tick(now.ms);
        let sample = StepSample {
            now_ms: now.ms,
            elapsed_secs: u64::try_from(watching.elapsed_ms / 1_000).unwrap_or(0),
            pane: fact.pane,
            delivery: watching.delivery.unwrap_or(fact.delivery),
            state: fact.state,
            work_started_at: fact.work_started_at,
            completed_at: fact.completed_at,
            blocked_at: fact.blocked_at,
        };
        let (pane, kind) = (watching.pane, watching.kind);
        let progress = step_progress(&mut watching.watch, &sample);
        if let (Some(fix), StepKind::Fix { round }) = (self.fix.as_mut(), kind) {
            if let StepProgress::Ended(end) = progress {
                let failure = match end {
                    TurnEnd::TimedOut => DeliveryFailure::Busy,
                    _ => DeliveryFailure::WriteFailed,
                };
                let event = self.fix_sent(io, round, Err(failure));
                self.apply(io, event);
            } else {
                fix.held = false;
                let text = fix.text.clone();
                io.host.send_fix(self.ticket(), pane, text);
            }
            return;
        }
        match progress {
            StepProgress::Waiting => self.blocked = false,
            StepProgress::Blocked => {
                self.blocked = true;
                if !std::mem::replace(&mut watching.notified, true) {
                    io.host.notify(Notice::Blocked {
                        workflow: self.workflow.id,
                        name: self.workflow.name.clone(),
                        kind,
                        pane,
                    });
                }
            }
            StepProgress::Ended(end) => {
                self.blocked = false;
                let finished = self.watching.take();
                if kind == StepKind::Author && end == TurnEnd::Settled {
                    self.checking_author =
                        finished.map(|watch| (watch, io.host.background_work(pane)));
                }
                self.finish_step(kind, end, now.clock.now);
                self.apply(io, RunEvent::TurnEnded { pane, end });
            }
        }
    }
}

/// The preset a step launches with: the step's own, with its model and effort
/// override applied. The text says why it cannot be had.
fn launch_preset(
    kind: StepKind,
    agent: &StepAgent,
    presets: &[AgentPreset],
) -> Result<AgentPreset, String> {
    let step = match kind {
        StepKind::Author => "author".to_string(),
        StepKind::Review { step, .. } => format!("review step {}", step + 1),
        StepKind::Fix { round } => format!("fix round {round}"),
        // A command is not an agent: nothing launches a preset for one.
        StepKind::Command => "command".to_string(),
    };
    let preset = step_preset(agent, presets)
        .map_err(|problem| format!("{step}: its agent preset cannot run ({problem:?})"))?;
    preset
        .with_launch_overrides(agent.model.as_deref(), agent.effort.as_deref())
        .map_err(|error| format!("{step}: its model or effort override was refused ({error:?})"))
}

/// A due run that waits for the host to read the project's HEAD commit.
struct PendingHead {
    /// Names the check, so an answer to an older one is told from this one's.
    token: Uuid,
    /// What started the run, once the check lets it start.
    trigger: RunTrigger,
    /// When the host was asked, in unix seconds.
    asked_at: u64,
}

/// Whether another workflow's in-place run is in flight on `workflow`'s project.
fn project_busy(active: &BTreeMap<Uuid, ActiveRun>, workflow: &Workflow) -> bool {
    active.values().any(|run| {
        run.workflow.id != workflow.id
            && run.workflow.project_id == workflow.project_id
            && run.workflow.isolation == Isolation::InPlace
    })
}

/// Runs workflows, one at a time per workflow.
pub(crate) struct Engine {
    store: WorkflowStore,
    /// Run files loaded so far, by workflow.
    files: HashMap<Uuid, WorkflowRunFile>,
    /// The runs in flight, by workflow.
    active: BTreeMap<Uuid, ActiveRun>,
    /// The head checks awaited, by workflow.
    heads: HashMap<Uuid, PendingHead>,
    /// Whether all workflows were paused when the pause flag was last read.
    paused: bool,
}

impl Engine {
    pub fn new(store: WorkflowStore) -> Self {
        Self {
            store,
            files: HashMap::new(),
            active: BTreeMap::new(),
            heads: HashMap::new(),
            paused: false,
        }
    }

    pub fn store(&self) -> &WorkflowStore {
        &self.store
    }

    /// A workflow's run file, loaded from the store on first use.
    pub fn run_file(&mut self, workflow: Uuid) -> &WorkflowRunFile {
        let store = &self.store;
        self.files
            .entry(workflow)
            .or_insert_with(|| store.load_runs(workflow))
    }

    /// Drop a workflow's cached run file so the next use reads it again, unless
    /// a run is in flight for it.
    pub fn forget_file(&mut self, workflow: Uuid) {
        if !self.active.contains_key(&workflow) {
            self.files.remove(&workflow);
        }
    }

    pub fn active(&self, workflow: Uuid) -> Option<&ActiveRun> {
        self.active.get(&workflow)
    }

    pub fn is_running(&self, workflow: Uuid) -> bool {
        self.active.contains_key(&workflow)
    }

    pub fn running(&self) -> impl Iterator<Item = (Uuid, &ActiveRun)> {
        self.active.iter().map(|(id, run)| (*id, run))
    }

    /// Whether `pane` is the author's or the review's pane of a run in flight.
    pub fn owns_pane(&self, pane: Uuid) -> bool {
        self.active
            .values()
            .any(|run| run.author_pane() == Some(pane) || run.review_pane() == Some(pane))
    }

    /// Whether all workflows are paused, as of the last [`Engine::tick`],
    /// [`Engine::recover`] or [`Engine::set_paused`].
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Pause or resume all workflows, for every window. A failure to write the
    /// flag is logged.
    pub fn set_paused(&mut self, paused: bool) {
        if let Err(error) = self.store.set_paused(paused) {
            log::warn!("could not save whether workflows are paused: {error:#}");
        }
        self.paused = paused;
    }

    /// Whether a due run of the workflow waits for the project's HEAD commit.
    pub fn awaiting_head(&self, workflow: Uuid) -> bool {
        self.heads.contains_key(&workflow)
    }

    /// Start a run of `workflow`. `all` is the saved list, for validating its
    /// chain link; `paused` is whether all workflows are paused. Returns the new
    /// run's id.
    pub fn start(
        &mut self,
        host: &mut dyn Host,
        workflow: &Workflow,
        all: &[Workflow],
        trigger: RunTrigger,
        paused: bool,
    ) -> Result<Uuid, StartRefusal> {
        let project = host
            .project(workflow.project_id)
            .ok_or(StartRefusal::ProjectNotOpen)?;
        if !project.local {
            return Err(StartRefusal::RemoteProject);
        }
        let problems = workflow.validate(&host.presets(), all);
        if !problems.is_empty() {
            return Err(StartRefusal::CannotRun(problems));
        }
        let Engine {
            store,
            files,
            active,
            heads,
            ..
        } = self;
        let store: &WorkflowStore = store;
        let file = files
            .entry(workflow.id)
            .or_insert_with(|| store.load_runs(workflow.id));
        let gates = Gates {
            paused,
            // A run that is waiting for the head check is as good as started.
            running: active.contains_key(&workflow.id) || heads.contains_key(&workflow.id),
            project_busy: project_busy(active, workflow),
        };
        let now = host.now();
        requested_decision(workflow, file, now.clock, gates, trigger)
            .map_err(StartRefusal::Skip)?;

        let run_id = Uuid::new_v4();
        file.note_fire(now.clock, None);
        file.note_run(now.clock, None);
        let mut run = ActiveRun::new(
            workflow.clone(),
            project.root,
            run_id,
            trigger,
            now.clock.now,
        );
        run.apply(&mut Io { host, store, file }, RunEvent::Start);
        if !run.finished {
            active.insert(workflow.id, run);
        }
        Ok(run_id)
    }

    /// Hand the engine the result of work it asked the host for. A result for a
    /// workflow with no run in flight, or for another run, is ignored, except
    /// that a worktree made for a run that has since ended (stopped while it was
    /// being made) is removed: nothing ever ran in it.
    pub fn deliver(&mut self, host: &mut dyn Host, ticket: Ticket, delivery: Delivery) {
        if self
            .active
            .get(&ticket.workflow)
            .is_none_or(|run| run.run != ticket.run)
        {
            if let Delivery::Prepared(Ok(RunWorkspace {
                worktree: Some(worktree),
                ..
            })) = delivery
                && !host.discard_worktree(&worktree, [None; 2])
            {
                host.release_worktree(&worktree);
            }
            return;
        }
        self.drive(host, ticket.workflow, |run, io| run.deliver(io, delivery));
    }

    /// Look at every run that is watching a pane. Called about once a second.
    pub fn observe(&mut self, host: &mut dyn Host) {
        let watching: Vec<Uuid> = self
            .active
            .iter()
            .filter(|(_, run)| run.watching.is_some())
            .map(|(id, _)| *id)
            .collect();
        for workflow in watching {
            self.drive(&mut *host, workflow, |run, io| run.observe(io));
        }
    }

    /// Record a fix whose Enter was withheld, even if Quit ends the run
    /// before the delivery timer wakes.
    pub fn note_cancelled_fix(&mut self, ticket: Ticket, now: u64) {
        if let Some(run) = self.active.get_mut(&ticket.workflow)
            && run.run == ticket.run
            && let Phase::Fixing { round, .. } = run.state.phase
            && !run.state.fix_sent
        {
            run.finish_step(
                StepKind::Fix { round },
                TurnEnd::NotDelivered(DeliveryFailure::Cancelled),
                now,
            );
        }
    }

    /// Cut a workflow's run short. Returns whether there was one.
    pub fn stop(&mut self, host: &mut dyn Host, workflow: Uuid, reason: InterruptReason) -> bool {
        if !self.active.contains_key(&workflow) {
            return false;
        }
        self.drive(host, workflow, |run, io| {
            run.apply(io, RunEvent::Cancel(reason));
        });
        true
    }

    /// Record that a person has seen the workflow's last run.
    pub fn dismiss(&mut self, workflow: Uuid) {
        let Engine { store, files, .. } = self;
        let store: &WorkflowStore = store;
        let file = files
            .entry(workflow)
            .or_insert_with(|| store.load_runs(workflow));
        if let Some(last) = file.last_run().map(|record| record.id) {
            file.dismissed = Some(last);
            save(store, file);
        }
    }

    /// Settle what a crash left behind. Called once when a workspace opens. A
    /// workflow of this workspace whose run file still shows a run in flight, one
    /// this engine is not driving, gets a record saying the run was interrupted
    /// by a crash, as of the snapshot's last heartbeat. No pane is touched:
    /// whatever the app restored stays.
    pub fn recover(&mut self, host: &mut dyn Host, workflows: &[Workflow]) {
        // Files cached while another workspace was open may be out of date.
        self.files
            .retain(|id, _| self.active.contains_key(id) || self.heads.contains_key(id));
        self.paused = self.store.paused();
        for workflow in workflows {
            if host.project(workflow.project_id).is_none() {
                continue;
            }
            let driven = self.active.get(&workflow.id).map(|run| run.run);
            self.with_file(workflow.id, |store, file| {
                let Some(snapshot) = file
                    .in_flight
                    .take_if(|snapshot| Some(snapshot.run_id) != driven)
                else {
                    return;
                };
                file.push_record(RunRecord {
                    id: snapshot.run_id,
                    trigger: snapshot.trigger,
                    started_at: snapshot.started_at,
                    finished_at: snapshot.heartbeat_at,
                    outcome: RunOutcome::Interrupted(InterruptReason::Crashed),
                    base_sha: snapshot.base_sha,
                    worktree: snapshot.worktree,
                    worktree_gone: false,
                    commits: None,
                    files_changed: None,
                    fix_rounds: 0,
                    steps: snapshot.steps,
                    summary: String::new(),
                    detail: None,
                    pr_url: None,
                    publish_error: None,
                    task_id: None,
                });
                save(store, file);
            });
        }
    }

    /// Stop every run in flight, and forget every head check that is awaited.
    pub fn interrupt_all(&mut self, host: &mut dyn Host, reason: InterruptReason) {
        self.heads.clear();
        let running: Vec<Uuid> = self.active.keys().copied().collect();
        for workflow in running {
            self.stop(&mut *host, workflow, reason);
        }
    }

    /// The scheduler's turn. Called about every 30 seconds with the saved
    /// workflows. It reads files other windows may have written, keeps the
    /// heartbeat of the runs in flight, answers queued requests, notes the
    /// worktrees that are gone, and fires the workflows of this workspace that
    /// have come due.
    pub fn tick(&mut self, host: &mut dyn Host, workflows: &[Workflow]) {
        let now = host.now();
        // A file with no run behind it may have been written by another window.
        self.files
            .retain(|id, _| self.active.contains_key(id) || self.heads.contains_key(id));
        self.paused = self.store.paused();
        self.beat(now.clock.now);
        self.expire_head_checks(host, workflows, now.clock.now);
        self.answer_requests(host, workflows);
        self.note_gone_worktrees(host, workflows);
        for workflow in workflows {
            if host.project(workflow.project_id).is_some() {
                self.schedule(host, workflows, workflow, now);
            }
        }
    }

    /// The answer to a head check the host was asked for. An answer to a check
    /// that is no longer awaited is ignored. A project that has not changed since
    /// the last run skips the slot; anything else starts the run, a failed check
    /// included, since a check that fails must not silently cancel a run.
    pub fn head_checked(
        &mut self,
        host: &mut dyn Host,
        workflows: &[Workflow],
        workflow: Uuid,
        token: Uuid,
        head: Result<String, String>,
    ) {
        let Some(trigger) = self
            .heads
            .get(&workflow)
            .filter(|pending| pending.token == token)
            .map(|pending| pending.trigger)
        else {
            return;
        };
        self.heads.remove(&workflow);
        let Some(workflow) = workflows.iter().find(|saved| saved.id == workflow) else {
            return;
        };
        match &head {
            Ok(head) => {
                if unchanged_since_last_run(self.run_file(workflow.id), head) {
                    let clock = host.now().clock;
                    self.skip(host, workflow, clock, SkipReason::Unchanged, None);
                    return;
                }
            }
            Err(error) => log::info!(
                "could not read the head commit for workflow {}, so it runs anyway: {error}",
                workflow.id
            ),
        }
        self.start_due(host, workflows, workflow, trigger);
    }

    /// Start a run whose slot has already been used. A refusal that is a skip
    /// (the project became busy, say) is recorded, so the card can say why the
    /// slot produced no run.
    fn start_due(
        &mut self,
        host: &mut dyn Host,
        workflows: &[Workflow],
        workflow: &Workflow,
        trigger: RunTrigger,
    ) {
        let Err(refusal) = self.start(&mut *host, workflow, workflows, trigger, self.paused) else {
            return;
        };
        log::info!("workflow {} did not start: {refusal:?}", workflow.id);
        if let StartRefusal::Skip(reason) = refusal {
            let clock = host.now().clock;
            self.skip(host, workflow, clock, reason, None);
        }
    }

    /// Record that a due run did not start, by the `clock` that says it was due: a later
    /// one can be past midnight, and use up the slot there. Too many kept worktrees are told
    /// about, once until a run starts: they skip every run until somebody does something. If
    /// that can't be saved, it's as if it hadn't happened, also for what saves the file next:
    /// the next tick comes to the same slot and tells it.
    fn skip(
        &mut self,
        host: &mut dyn Host,
        workflow: &Workflow,
        clock: LocalClock,
        reason: SkipReason,
        chain_run: Option<Uuid>,
    ) {
        let tell = self.with_file(workflow.id, |store, file| {
            let before = file.clone();
            let tell = reason == SkipReason::Backlog && !file.backlog_told;
            file.note_skip(clock, reason, chain_run);
            file.backlog_told |= tell;
            let saved = save(store, file);
            if tell && !saved {
                *file = before;
            }
            tell && saved
        });
        if tell {
            host.notify(Notice::Backlog {
                workflow: workflow.id,
                name: workflow.name.clone(),
            });
        }
    }

    /// Give up waiting for head checks the host never answered. A check that
    /// fails must not silently cancel a run, so each is treated as failed.
    fn expire_head_checks(&mut self, host: &mut dyn Host, workflows: &[Workflow], now: u64) {
        let expired: Vec<(Uuid, Uuid)> = self
            .heads
            .iter()
            .filter(|(_, pending)| now.saturating_sub(pending.asked_at) >= HEAD_CHECK_MAX_AGE_SECS)
            .map(|(workflow, pending)| (*workflow, pending.token))
            .collect();
        for (workflow, token) in expired {
            let unanswered = Err("the head check was never answered".to_string());
            self.head_checked(&mut *host, workflows, workflow, token, unanswered);
        }
    }

    /// Run `work` on a workflow's cached run file, loading it if need be.
    fn with_file<R>(
        &mut self,
        workflow: Uuid,
        work: impl FnOnce(&WorkflowStore, &mut WorkflowRunFile) -> R,
    ) -> R {
        let Engine { store, files, .. } = self;
        let store: &WorkflowStore = store;
        let file = files
            .entry(workflow)
            .or_insert_with(|| store.load_runs(workflow));
        work(store, file)
    }

    /// Tell every window that the runs in flight are still going.
    fn beat(&mut self, now: u64) {
        let Engine {
            store,
            files,
            active,
            ..
        } = self;
        for id in active.keys() {
            let Some(file) = files.get_mut(id) else {
                continue;
            };
            let Some(snapshot) = file.in_flight.as_mut() else {
                continue;
            };
            snapshot.heartbeat_at = now;
            save(store, file);
        }
    }

    /// Handle the requests other windows and `muxel ctl` have queued, oldest
    /// first. A request for a workflow that is not saved here, or whose project
    /// is not open here, is left for the window that owns it. [`Self::tick`]
    /// does this; the host may also call it when the store's stamp moves, so a
    /// request is not left waiting for the next tick.
    pub fn answer_requests(&mut self, host: &mut dyn Host, workflows: &[Workflow]) {
        self.store.drop_stale_requests(REQUEST_MAX_AGE);
        for (path, request) in self.store.pending_requests() {
            let Some(workflow) = workflows
                .iter()
                .find(|saved| saved.id == request.workflow())
            else {
                continue;
            };
            if host.project(workflow.project_id).is_none() {
                continue;
            }
            match request {
                RunRequest::Run { trigger, .. } => {
                    if let Err(refusal) =
                        self.start(&mut *host, workflow, workflows, trigger, self.paused)
                    {
                        log::info!(
                            "a request to run workflow {} was refused: {refusal:?}",
                            workflow.id
                        );
                    }
                }
                RunRequest::Stop { .. } => {
                    self.stop(&mut *host, workflow.id, InterruptReason::Stopped);
                }
            }
            self.store.remove_request(&path);
        }
    }

    /// A check of other panes can finish after the run has written its
    /// record, or after `tick` evicted the workflow file from `self.files`.
    /// Mark the worktree gone only once git actually removed it.
    pub fn worktree_removed(&mut self, wid: Uuid, workflow_ids: &[Uuid]) {
        let mut ids: Vec<Uuid> = self.files.keys().copied().collect();
        for &id in workflow_ids {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        for id in ids {
            self.with_file(id, |store, file| {
                let mut changed = false;
                for record in &mut file.history {
                    if !record.worktree_gone
                        && record.worktree.as_ref().is_some_and(|w| w.id == wid)
                    {
                        record.worktree_gone = true;
                        changed = true;
                    }
                }
                if changed {
                    save(store, file);
                }
            });
        }
    }

    /// Mark the runs whose worktree the workspace no longer has.
    fn note_gone_worktrees(&mut self, host: &mut dyn Host, workflows: &[Workflow]) {
        for workflow in workflows {
            if host.project(workflow.project_id).is_none() {
                continue;
            }
            self.with_file(workflow.id, |store, file| {
                let mut changed = false;
                for record in &mut file.history {
                    let Some(worktree) = &record.worktree else {
                        continue;
                    };
                    if !record.worktree_gone && !host.worktree_exists(worktree.id) {
                        record.worktree_gone = true;
                        changed = true;
                    }
                }
                if changed {
                    save(store, file);
                }
            });
        }
    }

    /// Arm or disarm one workflow of this workspace, and fire it if it is due.
    fn schedule(
        &mut self,
        host: &mut dyn Host,
        workflows: &[Workflow],
        workflow: &Workflow,
        now: Now,
    ) {
        let id = workflow.id;
        let clock = now.clock;
        // Switching on arms the schedule from this moment, and switching off
        // forgets it, so slots missed while it was off never fire.
        self.with_file(id, |store, file| {
            if workflow.enabled && file.armed_at.is_none() {
                file.arm(clock.now);
                save(store, file);
            } else if !workflow.enabled && file.armed_at.is_some() {
                file.armed_at = None;
                save(store, file);
            }
        });
        let file = self.run_file(id).clone();
        let upstream = workflow
            .after
            .as_ref()
            .map(|after| self.run_file(after.workflow_id).clone());
        let gates = Gates {
            paused: self.paused,
            running: self.active.contains_key(&id) || self.heads.contains_key(&id),
            project_busy: project_busy(&self.active, workflow),
        };
        match scheduled_decision(workflow, &file, upstream.as_ref(), clock, gates) {
            FireDecision::Idle => {}
            FireDecision::Skip { reason, chain_run } => {
                self.skip(host, workflow, clock, reason, chain_run);
            }
            FireDecision::Fire { trigger, chain_run } => {
                // The slot is used whatever happens next.
                self.with_file(id, |store, file| {
                    file.note_fire(clock, chain_run);
                    save(store, file);
                });
                self.fire(host, workflows, workflow, trigger);
            }
        }
    }

    /// Start a due run, or ask for the project's HEAD first when the workflow
    /// only runs when the project has changed. A workflow that cannot run is left
    /// for its card to explain.
    fn fire(
        &mut self,
        host: &mut dyn Host,
        workflows: &[Workflow],
        workflow: &Workflow,
        trigger: RunTrigger,
    ) {
        let Some(project) = host.project(workflow.project_id) else {
            return;
        };
        if !project.local {
            log::info!("workflow {} is due but its project is remote", workflow.id);
            return;
        }
        let problems = workflow.validate(&host.presets(), workflows);
        if !problems.is_empty() {
            log::info!(
                "workflow {} is due but cannot run: {problems:?}",
                workflow.id
            );
            return;
        }
        if workflow.only_when_changed {
            let token = Uuid::new_v4();
            self.heads.insert(
                workflow.id,
                PendingHead {
                    token,
                    trigger,
                    asked_at: host.now().clock.now,
                },
            );
            host.check_head(workflow.id, token, project.root);
        } else {
            self.start_due(host, workflows, workflow, trigger);
        }
    }

    /// Run `work` on a workflow's run. The run is out of the map while it works
    /// and goes back only if it is still in flight afterwards.
    fn drive(
        &mut self,
        host: &mut dyn Host,
        workflow: Uuid,
        work: impl FnOnce(&mut ActiveRun, &mut Io<'_>),
    ) {
        let Engine {
            store,
            files,
            active,
            ..
        } = self;
        let store: &WorkflowStore = store;
        let Some(mut run) = active.remove(&workflow) else {
            return;
        };
        let file = files
            .entry(workflow)
            .or_insert_with(|| store.load_runs(workflow));
        work(&mut run, &mut Io { host, store, file });
        if !run.finished {
            active.insert(workflow, run);
        }
    }
}

#[cfg(all(test, windows))]
pub(crate) use tests::workflow_waiting_for_fix_verdict;

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
    use std::path::PathBuf;

    use muxel_core::workflow::command::{
        COMMAND_FEED_MAX_CHARS, COMMAND_RECORD_MAX_CHARS, COMMAND_STDIN_MAX_CHARS,
    };
    use muxel_core::workflow::run::{Attention, FailReason, MAX_KEPT_WORKTREES, SkipRecord};
    use muxel_core::workflow::{
        ChainTrigger, ChainWhen, CommandSlot, CommandStep, DayMask, OnPass, PresetProblem,
        ReviewStep, StepRef, TimeOfDay, Trigger, WorkflowSchedule,
    };

    use super::*;

    /// The fake clock starts here, in unix seconds and in milliseconds.
    const T0: u64 = 1_700_000_000;
    const T0_MS: i64 = 1_700_000_000_000;
    /// A day, counted from the Unix epoch, that is a Monday.
    const MONDAY: u64 = 19_996;
    const PROJECT: Uuid = Uuid::from_u128(0xA);
    const TASK: Uuid = Uuid::from_u128(0x7A5C);
    const PROMPT: &str = "Fix the flaky test in tests/net.rs.";
    const REVIEW_PROMPT: &str = "Review the changes for bugs.";
    const BASE: &str = "0123abc";
    const BRANCH: &str = "workflow/nightly";
    const PASS: &str = "VERDICT: PASS\nNo problems found.\n";
    const CHANGES: &str = "VERDICT: CHANGES\nsrc/net.rs:10 leaks the socket.\n";

    fn root() -> PathBuf {
        PathBuf::from("/projects/app")
    }

    /// The pane the `n`th successful spawn gets, counting from 1.
    fn pane(n: u128) -> Uuid {
        Uuid::from_u128(0x1000 + n)
    }

    fn now_at(ms: i64) -> Now {
        let secs = (ms / 1_000) as u64;
        Now {
            clock: LocalClock {
                now: secs,
                tod: (secs % 86_400) as u32,
                weekday: ((secs / 86_400 + 3) % 7) as u8,
            },
            ms,
        }
    }

    fn worktree() -> RunWorktree {
        RunWorktree {
            id: Uuid::from_u128(0x77),
            path: PathBuf::from("/worktrees/nightly"),
            branch: BRANCH.to_string(),
        }
    }

    fn workspace(with_worktree: bool) -> RunWorkspace {
        RunWorkspace {
            dir: if with_worktree {
                worktree().path
            } else {
                root()
            },
            base_sha: BASE.to_string(),
            worktree: with_worktree.then(worktree),
        }
    }

    // --- samples of a pane ---

    fn present(pane: Uuid) -> PaneFact {
        PaneFact::Present {
            launch: pane,
            binding: 1,
        }
    }

    /// The agent is working on the prompt submitted at `at_ms`.
    fn working(pane: Uuid, at_ms: i64) -> PaneSample {
        PaneSample {
            pane: present(pane),
            delivery: DeliveryFact::Submitted { at_ms },
            state: Some(AgentState::Working),
            work_started_at: Some(at_ms),
            completed_at: None,
            blocked_at: None,
        }
    }

    /// The agent asked a question after the prompt submitted at `at_ms`.
    fn asking(pane: Uuid, at_ms: i64) -> PaneSample {
        PaneSample {
            state: Some(AgentState::Blocked),
            blocked_at: Some(at_ms + 10),
            ..working(pane, at_ms)
        }
    }

    /// The agent is idle, with its last sign of work at `evidence_ms`.
    fn quiet(pane: Uuid, at_ms: i64, evidence_ms: i64) -> PaneSample {
        PaneSample {
            state: Some(AgentState::Idle),
            work_started_at: Some(evidence_ms),
            completed_at: Some(evidence_ms),
            ..working(pane, at_ms)
        }
    }

    // --- the fake host ---

    /// Every call the engine makes that does something, in order.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        Prepare(Ticket, PrepareJob),
        CheckChanges(Ticket, PathBuf, String),
        ReadVerdict(Ticket, VerdictJob),
        SendFix(Ticket, Uuid, String),
        Publish(Ticket, PublishStage, PublishJob),
        RunCommand(Ticket, usize, CommandJob),
        Spawn(Box<StepSpawn>),
        ClosePane(Uuid),
        ReleaseWorktree(RunWorktree),
        DiscardWorktree(RunWorktree),
        CreateTask(Uuid, String, String),
        CheckHead(Uuid, Uuid, PathBuf),
        Notify(Notice),
    }

    struct FakeHost {
        now_ms: i64,
        projects: HashMap<Uuid, ProjectFacts>,
        presets: Vec<AgentPreset>,
        /// Results for the next spawns. With none left a spawn succeeds, with the
        /// next pane in `pane(1)`, `pane(2)`, ….
        spawns: VecDeque<Result<Uuid, String>>,
        spawned: u128,
        samples: HashMap<Uuid, PaneSample>,
        /// How often somebody typed into a pane.
        typed: HashMap<Uuid, u64>,
        /// The panes with something typed and not sent.
        drafts: HashSet<Uuid>,
        background: HashSet<Uuid>,
        task: Option<Uuid>,
        /// The worktrees the workspace still has.
        worktrees: HashSet<Uuid>,
        /// The host finds work in a worktree the run saw no change in.
        holds_work: bool,
        calls: Vec<Call>,
        /// The cancel flag of each command the host was asked to run, in order.
        cancels: Vec<Arc<AtomicBool>>,
        /// The panes sampled, in order. Looking at a pane changes nothing, so
        /// these are not in `calls`.
        sampled: RefCell<Vec<Uuid>>,
        /// How long passes from one look at the clock to the next, and the looks so far.
        per_look_ms: i64,
        looks: Cell<i64>,
    }

    impl FakeHost {
        fn new() -> Self {
            Self {
                now_ms: T0_MS,
                projects: HashMap::new(),
                presets: Vec::new(),
                spawns: VecDeque::new(),
                spawned: 0,
                samples: HashMap::new(),
                typed: HashMap::new(),
                drafts: HashSet::new(),
                background: HashSet::new(),
                task: Some(TASK),
                worktrees: HashSet::new(),
                holds_work: false,
                calls: Vec::new(),
                cancels: Vec::new(),
                sampled: RefCell::new(Vec::new()),
                per_look_ms: 0,
                looks: Cell::new(0),
            }
        }

        fn advance(&mut self, ms: i64) {
            self.now_ms += ms;
        }

        /// Set the clock to `hour:minute`, `day` days after a Monday. The fake
        /// local time is UTC.
        fn set_time(&mut self, day: u64, hour: u32, minute: u32) {
            let secs = (MONDAY + day) * 86_400 + u64::from(hour) * 3_600 + u64::from(minute) * 60;
            self.now_ms = secs as i64 * 1_000;
        }

        fn notices(&self) -> Vec<Notice> {
            self.calls
                .iter()
                .filter_map(|call| match call {
                    Call::Notify(notice) => Some(notice.clone()),
                    _ => None,
                })
                .collect()
        }

        fn spawns_made(&self) -> Vec<&StepSpawn> {
            self.calls
                .iter()
                .filter_map(|call| match call {
                    Call::Spawn(spawn) => Some(&**spawn),
                    _ => None,
                })
                .collect()
        }

        fn closed(&self) -> bool {
            self.calls
                .iter()
                .any(|call| matches!(call, Call::ClosePane(_)))
        }

        /// The commands the host was asked to run, in order: the command's index
        /// and its job.
        fn commands_run(&self) -> Vec<(usize, &CommandJob)> {
            self.calls
                .iter()
                .filter_map(|call| match call {
                    Call::RunCommand(_, command, job) => Some((*command, job)),
                    _ => None,
                })
                .collect()
        }

        /// Whether the `n`th command the host was asked to run (from 0) was told
        /// to stop.
        fn cancelled(&self, n: usize) -> bool {
            self.cancels[n].load(Ordering::SeqCst)
        }
    }

    impl Host for FakeHost {
        fn now(&self) -> Now {
            let looks = self.looks.replace(self.looks.get() + 1);
            now_at(self.now_ms + looks * self.per_look_ms)
        }

        fn project(&self, id: Uuid) -> Option<ProjectFacts> {
            self.projects.get(&id).cloned()
        }

        fn presets(&self) -> Vec<AgentPreset> {
            self.presets.clone()
        }

        fn worktree_exists(&self, id: Uuid) -> bool {
            self.worktrees.contains(&id)
        }

        fn check_head(&mut self, workflow: Uuid, token: Uuid, dir: PathBuf) {
            self.calls.push(Call::CheckHead(workflow, token, dir));
        }

        fn prepare(&mut self, ticket: Ticket, job: PrepareJob) {
            self.calls.push(Call::Prepare(ticket, job));
        }

        fn check_changes(&mut self, ticket: Ticket, dir: PathBuf, base_sha: String) {
            self.calls.push(Call::CheckChanges(ticket, dir, base_sha));
        }

        fn read_verdict(&mut self, ticket: Ticket, job: VerdictJob) {
            self.calls.push(Call::ReadVerdict(ticket, job));
        }

        fn send_fix(&mut self, ticket: Ticket, pane: Uuid, text: String) {
            self.calls.push(Call::SendFix(ticket, pane, text));
        }

        fn publish(&mut self, ticket: Ticket, stage: PublishStage, job: PublishJob) {
            self.calls.push(Call::Publish(ticket, stage, job));
        }

        fn run_command(
            &mut self,
            ticket: Ticket,
            command: usize,
            job: CommandJob,
            cancel: Arc<AtomicBool>,
        ) {
            self.calls.push(Call::RunCommand(ticket, command, job));
            self.cancels.push(cancel);
        }

        fn spawn_step(&mut self, spawn: StepSpawn) -> Result<Uuid, String> {
            self.calls.push(Call::Spawn(Box::new(spawn)));
            match self.spawns.pop_front() {
                Some(result) => result,
                None => {
                    self.spawned += 1;
                    Ok(pane(self.spawned))
                }
            }
        }

        fn sample(&self, pane: Uuid) -> PaneSample {
            self.sampled.borrow_mut().push(pane);
            self.samples.get(&pane).copied().unwrap_or(PaneSample {
                pane: PaneFact::Gone,
                delivery: DeliveryFact::Pending,
                state: None,
                work_started_at: None,
                completed_at: None,
                blocked_at: None,
            })
        }

        fn input_rev(&self, pane: Uuid) -> Option<u64> {
            Some(self.typed.get(&pane).copied().unwrap_or(0))
        }

        fn holds_draft(&self, pane: Uuid) -> bool {
            self.drafts.contains(&pane)
        }

        fn background_work(&self, pane: Uuid) -> bool {
            self.background.contains(&pane)
        }

        fn close_pane(&mut self, pane: Uuid) {
            self.calls.push(Call::ClosePane(pane));
        }

        fn release_worktree(&mut self, worktree: &RunWorktree) {
            self.calls.push(Call::ReleaseWorktree(worktree.clone()));
        }

        fn discard_worktree(&mut self, worktree: &RunWorktree, _owned: [Option<Uuid>; 2]) -> bool {
            self.calls.push(Call::DiscardWorktree(worktree.clone()));
            !self.holds_work
        }

        fn create_task(&mut self, project: Uuid, title: String, body: String) -> Option<Uuid> {
            self.calls.push(Call::CreateTask(project, title, body));
            self.task
        }

        fn notify(&mut self, notice: Notice) {
            self.calls.push(Call::Notify(notice));
        }
    }

    // --- the rig ---

    /// A folder under the system's temp dir, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("muxel-workflow-engine-{}", Uuid::new_v4())))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ticket_of(engine: &Engine, workflow: Uuid) -> Ticket {
        Ticket {
            workflow,
            run: engine
                .active(workflow)
                .expect("a run is in flight")
                .run_id(),
        }
    }

    /// Sample the pane once a second, as an idle agent that has worked on its
    /// prompt, until the run stops watching it.
    fn settle(engine: &mut Engine, host: &mut FakeHost, workflow: Uuid, pane: Uuid) {
        let at_ms = host.now_ms;
        host.samples.insert(pane, quiet(pane, at_ms, at_ms + 1));
        for _ in 0..10 {
            host.advance(1_000);
            engine.observe(&mut *host);
            if engine
                .active(workflow)
                .is_none_or(|run| run.watched_pane() != Some(pane))
            {
                return;
            }
        }
        panic!("the pane never settled");
    }

    /// Drive the real engine to a pending review verdict without running agents
    /// or git. The app fixture delivers the verdict through its own host.
    #[cfg(windows)]
    pub(crate) fn workflow_waiting_for_fix_verdict(
        store: WorkflowStore,
        author: Uuid,
    ) -> (Engine, Ticket, Delivery) {
        let mut rig = Rig::new(1);
        let review = pane(2);
        rig.engine = Engine::new(store);
        rig.workflow.max_fix_rounds = 1;
        rig.host.spawns.extend([Ok(author), Ok(review)]);
        rig.start();
        rig.prepared();
        rig.settle(author);
        rig.changes_found();
        rig.settle(review);
        let ticket = rig.ticket();
        assert!(matches!(rig.host.calls.last(), Some(Call::ReadVerdict(..))));
        (
            rig.engine,
            ticket,
            Delivery::Verdict {
                verdict: Verdict::Changes,
                report: CHANGES.into(),
            },
        )
    }

    /// One workflow on one project, an engine over a fresh store, and a fake host.
    /// `others` are the other saved workflows.
    struct Rig {
        dir: TempDir,
        engine: Engine,
        host: FakeHost,
        workflow: Workflow,
        others: Vec<Workflow>,
        claude: AgentPreset,
        codex: AgentPreset,
    }

    impl Rig {
        /// A workflow "Nightly" whose author is Claude and whose `reviews` review
        /// steps are Codex.
        fn new(reviews: usize) -> Self {
            let dir = TempDir::new();
            let claude = AgentPreset::claude();
            let codex = AgentPreset::codex();
            let mut workflow = Workflow::new("Nightly", PROJECT);
            workflow.prompt = PROMPT.to_string();
            workflow.author = StepAgent {
                preset_id: Some(claude.id),
                auto_mode_presses: 2,
                ..StepAgent::default()
            };
            workflow.reviews = (0..reviews)
                .map(|index| ReviewStep {
                    id: Uuid::from_u128(0x500 + index as u128),
                    name: if index == 0 {
                        "Security".to_string()
                    } else {
                        format!("Review {}", index + 1)
                    },
                    agent: StepAgent {
                        preset_id: Some(codex.id),
                        ..StepAgent::default()
                    },
                    prompt: REVIEW_PROMPT.to_string(),
                })
                .collect();
            let mut host = FakeHost::new();
            host.presets = vec![claude.clone(), codex.clone()];
            host.projects.insert(
                PROJECT,
                ProjectFacts {
                    root: root(),
                    local: true,
                },
            );
            Self {
                engine: Engine::new(WorkflowStore::at(dir.0.clone())),
                dir,
                host,
                workflow,
                others: Vec::new(),
                claude,
                codex,
            }
        }

        /// Every saved workflow: the main one, then the others.
        fn all(&self) -> Vec<Workflow> {
            std::iter::once(self.workflow.clone())
                .chain(self.others.iter().cloned())
                .collect()
        }

        /// Save another workflow: a copy of the main one with a name of its own.
        /// Change it through [`Rig::other`].
        fn add_workflow(&mut self, name: &str) -> Uuid {
            let mut workflow = self.workflow.clone();
            workflow.id = Uuid::from_u128(0xB00 + self.others.len() as u128);
            workflow.name = name.to_string();
            let id = workflow.id;
            self.others.push(workflow);
            id
        }

        fn other(&mut self, id: Uuid) -> &mut Workflow {
            self.others
                .iter_mut()
                .find(|workflow| workflow.id == id)
                .expect("a saved workflow")
        }

        fn tick(&mut self) {
            let all = self.all();
            self.engine.tick(&mut self.host, &all);
        }

        fn recover(&mut self) {
            let all = self.all();
            self.engine.recover(&mut self.host, &all);
        }

        /// Another window's handle on the same files.
        fn second_store(&self) -> WorkflowStore {
            WorkflowStore::at(self.dir.0.clone())
        }

        /// Change a workflow's run file as another window would.
        fn edit_file(&self, id: Uuid, edit: impl FnOnce(&mut WorkflowRunFile)) {
            let store = self.second_store();
            let mut file = store.load_runs(id);
            edit(&mut file);
            store.save_runs(&file).expect("saved");
        }

        /// Leave as many worktrees of earlier runs as hold the workflow back.
        fn fill_backlog(&mut self) {
            self.host.worktrees.insert(worktree().id);
            self.edit_file(self.id(), |file| {
                for n in 0..MAX_KEPT_WORKTREES {
                    let mut record = blank_record(Uuid::from_u128(n as u128 + 1));
                    record.worktree = Some(worktree());
                    file.push_record(record);
                }
            });
        }

        /// The unix second on the fake clock.
        fn now_secs(&self) -> u64 {
            self.host.now().clock.now
        }

        /// How many runs of `workflow` were asked to prepare.
        fn prepares(&self, workflow: Uuid) -> usize {
            self.host
                .calls
                .iter()
                .filter(
                    |call| matches!(call, Call::Prepare(ticket, _) if ticket.workflow == workflow),
                )
                .count()
        }

        /// The token of the first head check the host was asked for.
        fn head_token(&self) -> Uuid {
            self.host
                .calls
                .iter()
                .find_map(|call| match call {
                    Call::CheckHead(_, token, _) => Some(*token),
                    _ => None,
                })
                .expect("a head check")
        }

        /// Answer the head check of `workflow`.
        fn head_checked(&mut self, workflow: Uuid, token: Uuid, head: Result<&str, &str>) {
            let all = self.all();
            self.engine.head_checked(
                &mut self.host,
                &all,
                workflow,
                token,
                head.map(str::to_string).map_err(str::to_string),
            );
        }

        fn id(&self) -> Uuid {
            self.workflow.id
        }

        fn try_start(&mut self, trigger: RunTrigger, paused: bool) -> Result<Uuid, StartRefusal> {
            let all = self.all();
            self.engine
                .start(&mut self.host, &self.workflow, &all, trigger, paused)
        }

        fn start(&mut self) -> Uuid {
            self.try_start(RunTrigger::Manual, false)
                .expect("the run starts")
        }

        fn ticket(&self) -> Ticket {
            ticket_of(&self.engine, self.id())
        }

        fn run(&self) -> &ActiveRun {
            self.engine.active(self.id()).expect("a run is in flight")
        }

        fn deliver(&mut self, delivery: Delivery) {
            let ticket = self.ticket();
            self.engine.deliver(&mut self.host, ticket, delivery);
        }

        fn prepared(&mut self) {
            let with_worktree = self.workflow.isolation == Isolation::Worktree;
            self.deliver(Delivery::Prepared(Ok(workspace(with_worktree))));
        }

        fn changes_found(&mut self) {
            self.deliver(Delivery::Changes(Ok(ChangeSummary {
                commits: 1,
                dirty: 2,
                files: 3,
            })));
        }

        fn verdict(&mut self, verdict: Verdict, report: &str) {
            self.deliver(Delivery::Verdict {
                verdict,
                report: report.to_string(),
            });
        }

        /// Command `command` is over: it ended as `end` and wrote `output`.
        fn command_done(&mut self, command: usize, end: CommandEnd, output: &str) {
            self.deliver(Delivery::Command {
                command,
                end,
                output: output.as_bytes().to_vec(),
            });
        }

        fn observe(&mut self) {
            self.engine.observe(&mut self.host);
        }

        /// Sample the pane once a second until the run stops watching it.
        fn settle(&mut self, pane: Uuid) {
            let id = self.id();
            settle(&mut self.engine, &mut self.host, id, pane);
        }

        fn stop(&mut self) -> bool {
            let id = self.id();
            self.engine
                .stop(&mut self.host, id, InterruptReason::Stopped)
        }

        /// Start, prepare in a worktree, settle the author (`pane(1)`) and find
        /// changes: the first reviewer (`pane(2)`) is running.
        fn reach_review(&mut self) -> Uuid {
            let run = self.start();
            self.prepared();
            self.settle(pane(1));
            self.changes_found();
            run
        }

        /// The workflow's run file as another process would read it.
        fn stored(&self) -> WorkflowRunFile {
            self.stored_of(self.id())
        }

        fn stored_of(&self, id: Uuid) -> WorkflowRunFile {
            self.second_store().load_runs(id)
        }

        /// The newest finished run in the stored file.
        fn record(&self) -> RunRecord {
            self.stored()
                .history
                .last()
                .cloned()
                .expect("a finished run")
        }

        fn finished(&self, outcome: RunOutcome, summary: &str, pane: Option<Uuid>) -> Call {
            Call::Notify(Notice::Finished {
                workflow: self.id(),
                name: "Nightly".to_string(),
                outcome,
                summary: summary.to_string(),
                pr_url: None,
                publish_failed: false,
                pane,
            })
        }
    }

    /// A run record with every field at its default.
    fn blank_record(id: Uuid) -> RunRecord {
        let mut record: RunRecord = serde_json::from_str("{}").expect("an empty record");
        record.id = id;
        record
    }

    /// Nothing happened: no host call, no run, nothing saved.
    fn assert_untouched(rig: &mut Rig) {
        let id = rig.id();
        assert!(rig.host.calls.is_empty(), "{:?}", rig.host.calls);
        assert!(!rig.engine.is_running(id));
        assert_eq!(rig.engine.run_file(id).last_fired, None);
        assert_eq!(rig.stored(), WorkflowRunFile::new(id));
    }

    // --- start refusals ---

    #[test]
    fn a_project_that_is_not_open_is_refused() {
        let mut rig = Rig::new(1);
        rig.host.projects.clear();
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::ProjectNotOpen)
        );
        assert_untouched(&mut rig);
    }

    #[test]
    fn a_remote_project_is_refused() {
        let mut rig = Rig::new(1);
        rig.host.projects.insert(
            PROJECT,
            ProjectFacts {
                root: root(),
                local: false,
            },
        );
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::RemoteProject)
        );
        assert_untouched(&mut rig);
    }

    #[test]
    fn every_validation_problem_comes_back() {
        let mut rig = Rig::new(1);
        rig.workflow.prompt = "  ".to_string();
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::CannotRun(vec![WorkflowProblem::NoPrompt]))
        );
        assert_untouched(&mut rig);

        // The review's preset is not on this computer.
        let codex = rig.codex.id;
        rig.host.presets.retain(|preset| preset.id != codex);
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::CannotRun(vec![
                WorkflowProblem::NoPrompt,
                WorkflowProblem::Preset {
                    step: StepRef::Review(0),
                    problem: PresetProblem::Missing,
                },
            ]))
        );
        rig.workflow.prompt = PROMPT.to_string();
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::CannotRun(vec![WorkflowProblem::Preset {
                step: StepRef::Review(0),
                problem: PresetProblem::Missing,
            }]))
        );
        assert_untouched(&mut rig);
    }

    #[test]
    fn a_workflow_already_running_is_refused() {
        let mut rig = Rig::new(1);
        rig.start();
        let calls = rig.host.calls.len();
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::Skip(SkipReason::Running))
        );
        assert_eq!(rig.host.calls.len(), calls);
        let id = rig.id();
        assert_eq!(
            rig.engine.run_file(id).day.as_ref().map(|d| d.runs),
            Some(1)
        );
    }

    #[test]
    fn an_in_place_run_waits_for_a_busy_project() {
        let mut rig = Rig::new(1);
        rig.workflow.isolation = Isolation::InPlace;
        rig.start();
        let mut other = rig.workflow.clone();
        other.id = Uuid::from_u128(0xB0);
        other.name = "Docs".to_string();
        let all = [rig.workflow.clone(), other.clone()];

        assert_eq!(
            rig.engine
                .start(&mut rig.host, &other, &all, RunTrigger::Manual, false),
            Err(StartRefusal::Skip(SkipReason::Busy))
        );
        assert!(!rig.engine.is_running(other.id));

        // A run in a worktree of its own, or on another project, is not held up.
        let mut worktree_run = other.clone();
        worktree_run.isolation = Isolation::Worktree;
        assert!(
            rig.engine
                .start(
                    &mut rig.host,
                    &worktree_run,
                    &all,
                    RunTrigger::Manual,
                    false
                )
                .is_ok()
        );
        let mut elsewhere = other;
        elsewhere.id = Uuid::from_u128(0xB1);
        elsewhere.project_id = Uuid::from_u128(0xC);
        rig.host.projects.insert(
            elsewhere.project_id,
            ProjectFacts {
                root: PathBuf::from("/projects/other"),
                local: true,
            },
        );
        assert!(
            rig.engine
                .start(&mut rig.host, &elsewhere, &all, RunTrigger::Manual, false)
                .is_ok()
        );
    }

    #[test]
    fn a_full_backlog_is_refused() {
        let mut rig = Rig::new(1);
        let mut file = WorkflowRunFile::new(rig.id());
        for n in 0..MAX_KEPT_WORKTREES {
            let mut record = blank_record(Uuid::from_u128(n as u128 + 1));
            record.worktree = Some(worktree());
            file.push_record(record);
        }
        rig.engine.store().save_runs(&file).expect("saved");
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::Skip(SkipReason::Backlog))
        );
        assert!(rig.host.calls.is_empty());
        assert!(!rig.engine.is_running(rig.id()));
    }

    #[test]
    fn a_manual_start_ignores_the_pause_and_a_control_start_does_not() {
        let mut rig = Rig::new(1);
        assert_eq!(
            rig.try_start(RunTrigger::Control, true),
            Err(StartRefusal::Skip(SkipReason::Paused))
        );
        assert_untouched(&mut rig);
        assert!(rig.try_start(RunTrigger::Manual, true).is_ok());

        // The scheduler's own checks come first; the engine passes these on.
        for trigger in [RunTrigger::Schedule, RunTrigger::Chain] {
            assert!(Rig::new(1).try_start(trigger, true).is_ok(), "{trigger:?}");
        }
    }

    #[test]
    fn a_manual_start_ignores_the_daily_limit_and_a_control_start_does_not() {
        let at_the_limit = || {
            let mut rig = Rig::new(1);
            rig.workflow.max_runs_per_day = 1;
            let mut file = WorkflowRunFile::new(rig.id());
            file.note_run(rig.host.now().clock, None);
            rig.engine.store().save_runs(&file).expect("saved");
            rig
        };
        let mut rig = at_the_limit();
        assert_eq!(
            rig.try_start(RunTrigger::Control, false),
            Err(StartRefusal::Skip(SkipReason::DailyLimit))
        );
        assert!(rig.host.calls.is_empty());

        let mut rig = at_the_limit();
        assert!(rig.try_start(RunTrigger::Manual, false).is_ok());
        let clock = rig.host.now().clock;
        let id = rig.id();
        assert_eq!(rig.engine.run_file(id).runs_today(clock), 2);
    }

    #[test]
    fn starting_records_the_fire_and_the_run() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        let file = rig.stored();
        assert_eq!(file.last_fired, Some(T0));
        assert_eq!(file.runs_today(rig.host.now().clock), 1);
        assert_eq!(file.last_skip, None);
        assert_eq!(file.in_flight.map(|snapshot| snapshot.run_id), Some(run));
        assert!(rig.engine.is_running(rig.id()));
        assert_eq!(rig.run().run_id(), run);
        assert_eq!(rig.run().trigger(), RunTrigger::Manual);
        assert_eq!(rig.run().started_at(), T0);
        assert_eq!(rig.run().phase(), Phase::Preparing);
    }

    // --- whole runs ---

    #[test]
    fn a_full_pass_with_one_review_step() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        let ticket = Ticket {
            workflow: rig.id(),
            run,
        };
        rig.prepared();
        rig.settle(pane(1));
        rig.changes_found();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);

        let wt = worktree();
        let review_prompt = prompts::review_prompt(
            REVIEW_PROMPT,
            &ReviewContext {
                task: PROMPT,
                base_sha: Some(BASE),
                report_path: &prompts::report_rel_path(run, 0, 1),
                attempt: 1,
                feed: None,
            },
        );
        assert_eq!(
            rig.host.calls,
            vec![
                Call::Prepare(
                    ticket,
                    PrepareJob {
                        project: PROJECT,
                        root: root(),
                        isolation: Isolation::Worktree,
                        run,
                        name: "Nightly".to_string(),
                    }
                ),
                Call::Spawn(Box::new(StepSpawn {
                    ticket,
                    kind: StepKind::Author,
                    project: PROJECT,
                    preset: rig.claude.clone(),
                    pane_name: "Nightly".to_string(),
                    prompt: PROMPT.to_string(),
                    auto_mode_presses: 2,
                    dir: wt.path.clone(),
                    worktree: Some(wt.clone()),
                    beside: None,
                })),
                Call::CheckChanges(ticket, wt.path.clone(), BASE.to_string()),
                Call::Spawn(Box::new(StepSpawn {
                    ticket,
                    kind: StepKind::Review {
                        step: 0,
                        attempt: 1
                    },
                    project: PROJECT,
                    preset: rig.codex.clone(),
                    pane_name: "Nightly: Security".to_string(),
                    prompt: review_prompt,
                    auto_mode_presses: 0,
                    dir: wt.path.clone(),
                    worktree: Some(wt.clone()),
                    beside: Some(pane(1)),
                })),
                Call::ReadVerdict(
                    ticket,
                    VerdictJob {
                        dir: wt.path.clone(),
                        rel_path: prompts::report_rel_path(run, 0, 1),
                        pane: pane(2),
                    }
                ),
                Call::ClosePane(pane(2)),
                Call::ReleaseWorktree(wt.clone()),
                Call::ClosePane(pane(1)),
                rig.finished(RunOutcome::Passed, "No problems found.", None),
            ]
        );

        // The prompts, as the agents see them.
        let spawns = rig.host.spawns_made();
        assert_eq!(spawns[0].prompt, PROMPT);
        assert!(spawns[1].prompt.starts_with(REVIEW_PROMPT));
        assert!(
            spawns[1]
                .prompt
                .contains(&prompts::report_rel_path(run, 0, 1))
        );
        assert!(spawns[1].prompt.contains(BASE));
        assert!(spawns[1].prompt.contains(PROMPT));

        assert!(!rig.engine.is_running(rig.id()));
        assert_eq!(
            rig.record(),
            RunRecord {
                id: run,
                trigger: RunTrigger::Manual,
                started_at: T0,
                finished_at: T0 + 12,
                outcome: RunOutcome::Passed,
                base_sha: Some(BASE.to_string()),
                worktree: Some(wt),
                worktree_gone: false,
                commits: Some(1),
                files_changed: Some(3),
                fix_rounds: 0,
                steps: vec![
                    StepRecord {
                        kind: StepKind::Author,
                        preset_name: "Claude".to_string(),
                        model: None,
                        started_at: T0,
                        finished_at: Some(T0 + 6),
                        end: Some(TurnEnd::Settled),
                        verdict: None,
                        command_name: String::new(),
                        command_end: None,
                        command_output: String::new(),
                    },
                    StepRecord {
                        kind: StepKind::Review {
                            step: 0,
                            attempt: 1
                        },
                        preset_name: "Codex".to_string(),
                        model: None,
                        started_at: T0 + 6,
                        finished_at: Some(T0 + 12),
                        end: Some(TurnEnd::Settled),
                        verdict: Some(Verdict::Pass),
                        command_name: String::new(),
                        command_end: None,
                        command_output: String::new(),
                    },
                ],
                summary: "No problems found.".to_string(),
                detail: None,
                pr_url: None,
                publish_error: None,
                task_id: None,
            }
        );
        let stored = rig.stored();
        assert_eq!(stored.in_flight, None);
        assert_eq!(stored.history.len(), 1);
        assert_eq!(
            rig.engine.store().load_report(run, 0, 1).as_deref(),
            Some(PASS)
        );
    }

    #[test]
    fn the_model_override_reaches_the_spawn() {
        let mut rig = Rig::new(1);
        rig.workflow.author.model = Some("opus".to_string());
        rig.workflow.author.effort = Some("high".to_string());
        rig.workflow.reviews[0].agent.model = Some("gpt-5".to_string());
        rig.reach_review();

        let spawns = rig.host.spawns_made();
        assert_eq!(
            spawns[0].preset,
            rig.claude
                .with_launch_overrides(Some("opus"), Some("high"))
                .unwrap()
        );
        assert_eq!(spawns[0].preset.model.as_deref(), Some("opus"));
        assert_eq!(spawns[0].preset.effort.as_deref(), Some("high"));
        assert_eq!(
            spawns[1].preset,
            rig.codex
                .with_launch_overrides(Some("gpt-5"), None)
                .unwrap()
        );
        let steps = rig.run().steps();
        assert_eq!(steps[0].model.as_deref(), Some("opus"));
        assert_eq!(steps[1].model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn a_preset_deleted_before_the_reviewer_spawns_fails_the_spawn() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        rig.prepared();
        rig.settle(pane(1));
        let codex = rig.codex.id;
        rig.host.presets.retain(|preset| preset.id != codex);
        rig.changes_found();

        // No pane was started, and the run says why: in its record and, having
        // no review to summarise, in its notice.
        assert_eq!(rig.host.spawns_made().len(), 1);
        let record = rig.record();
        assert_eq!(record.id, run);
        let detail = record.detail.expect("a detail");
        assert!(detail.contains("review step 1"), "{detail}");
        assert_eq!(
            rig.host.notices(),
            vec![Notice::Finished {
                workflow: rig.id(),
                name: "Nightly".to_string(),
                outcome: RunOutcome::Failed(FailReason::Spawn(StepKind::Review {
                    step: 0,
                    attempt: 1
                })),
                summary: detail,
                pr_url: None,
                publish_failed: false,
                pane: Some(pane(1)),
            }]
        );
        assert!(!rig.host.closed());
    }

    #[test]
    fn background_work_can_wake_the_author_before_cleanup() {
        let author = pane(1);
        for awake in [working, asking] {
            let mut rig = Rig::new(1);
            rig.host.background.insert(author);
            rig.reach_review();
            rig.settle(pane(2));

            // The shell disappears just as the author starts its follow-up.
            rig.host.background.clear();
            rig.host
                .samples
                .insert(author, awake(author, rig.host.now_ms));
            rig.verdict(Verdict::Pass, PASS);
            assert_eq!(rig.record().outcome, RunOutcome::Passed);
            assert!(!rig.host.calls.contains(&Call::ClosePane(author)));
            assert!(rig.host.calls.contains(&Call::ClosePane(pane(2))));
        }

        // A follow-up can also start while git is checking an empty tree.
        let mut rig = Rig::new(1);
        rig.start();
        rig.prepared();
        rig.settle(author);
        rig.host
            .samples
            .insert(author, working(author, rig.host.now_ms));
        rig.deliver(Delivery::Changes(Ok(ChangeSummary {
            commits: 0,
            dirty: 0,
            files: 0,
        })));
        assert!(!rig.host.calls.contains(&Call::DiscardWorktree(worktree())));
        assert!(rig.host.calls.contains(&Call::ReleaseWorktree(worktree())));
        assert!(!rig.host.closed());
    }

    #[test]
    fn background_work_delays_only_an_empty_result() {
        for initially_empty in [false, true] {
            let mut rig = Rig::new(1);
            rig.start();
            rig.prepared();
            rig.host.background.insert(pane(1));
            rig.settle(pane(1));
            assert!(matches!(
                rig.host.calls.last(),
                Some(Call::CheckChanges(..))
            ));
            if initially_empty {
                rig.deliver(Delivery::Changes(Ok(ChangeSummary {
                    commits: 0,
                    dirty: 0,
                    files: 0,
                })));
                assert_eq!(rig.run().watched_pane(), Some(pane(1)));
                assert!(!rig.host.closed());
                rig.settle(pane(1));
                assert_eq!(
                    rig.host
                        .calls
                        .iter()
                        .filter(|c| matches!(c, Call::CheckChanges(..)))
                        .count(),
                    2
                );
            }
            // The command wrote a file but left a server running.
            rig.changes_found();
            assert_eq!(rig.run().watched_pane(), Some(pane(2)));
            rig.settle(pane(2));
            rig.verdict(Verdict::Pass, PASS);
            assert_eq!(rig.record().outcome, RunOutcome::Passed);
            assert!(!rig.host.calls.contains(&Call::ClosePane(pane(1))));
            assert!(rig.host.calls.contains(&Call::ClosePane(pane(2))));
        }
    }

    #[test]
    fn background_work_ending_during_the_check_needs_a_fresh_result() {
        let mut rig = Rig::new(1);
        rig.start();
        rig.prepared();
        rig.host.background.insert(pane(1));
        rig.settle(pane(1));
        rig.host.background.clear();
        let empty = ChangeSummary {
            commits: 0,
            dirty: 0,
            files: 0,
        };
        rig.deliver(Delivery::Changes(Ok(empty)));
        assert_eq!(rig.run().watched_pane(), Some(pane(1)));
        assert!(!rig.host.calls.contains(&Call::DiscardWorktree(worktree())));
        rig.settle(pane(1));
        rig.deliver(Delivery::Changes(Ok(empty)));
        assert_eq!(rig.record().outcome, RunOutcome::NoChanges);
        assert!(rig.record().worktree_gone);
    }

    #[test]
    fn background_work_rechecks_share_the_authors_time_limit() {
        let mut rig = Rig::new(1);
        rig.workflow.step_timeout_minutes = 1;
        rig.start();
        rig.prepared();
        rig.host.background.insert(pane(1));
        let at_ms = rig.host.now_ms;
        rig.host
            .samples
            .insert(pane(1), quiet(pane(1), at_ms, at_ms + 1));
        for _ in 0..=60 {
            rig.host.advance(1_000);
            rig.observe();
            if !rig.engine.is_running(rig.id()) {
                break;
            }
            if rig.run().phase() == Phase::CheckingChanges {
                rig.deliver(Delivery::Changes(Ok(ChangeSummary {
                    commits: 0,
                    dirty: 0,
                    files: 0,
                })));
            }
        }
        let record = rig.record();
        assert_eq!(record.steps[0].finished_at, Some(T0 + 61));
        assert_eq!(record.steps[0].end, Some(TurnEnd::TimedOut));
        assert!(!record.worktree_gone);
        assert!(!rig.host.closed());
    }

    #[test]
    fn no_changes_discards_the_worktree() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        rig.prepared();
        rig.settle(pane(1));
        rig.deliver(Delivery::Changes(Ok(ChangeSummary {
            commits: 0,
            dirty: 0,
            files: 0,
        })));

        assert_eq!(
            rig.host.calls[3..].to_vec(),
            vec![Call::DiscardWorktree(worktree())]
        );
        assert!(rig.host.notices().is_empty());
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(record.outcome, RunOutcome::NoChanges);
        assert!(record.worktree_gone);
        assert_eq!(record.worktree, Some(worktree()));
        assert_eq!(record.commits, Some(0));
        assert_eq!(record.files_changed, Some(0));
        assert_eq!(record.steps.len(), 1);
        assert!(!rig.engine.is_running(rig.id()));
    }

    /// The author committed to the run's branch and left it, so nothing showed.
    #[test]
    fn no_changes_keeps_a_worktree_the_host_finds_work_in() {
        let mut rig = Rig::new(1);
        rig.start();
        rig.prepared();
        rig.settle(pane(1));
        rig.host.holds_work = true;
        rig.deliver(Delivery::Changes(Ok(ChangeSummary {
            commits: 0,
            dirty: 0,
            files: 0,
        })));
        assert_eq!(
            rig.host.calls[3..].to_vec(),
            vec![
                Call::DiscardWorktree(worktree()),
                Call::ReleaseWorktree(worktree()),
                Call::ClosePane(pane(1)),
            ]
        );
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::NoChanges);
        assert!(!record.worktree_gone, "it counts among the kept ones");
    }

    #[test]
    fn changes_with_no_review_steps_are_unreviewed() {
        let mut rig = Rig::new(0);
        rig.start();
        rig.prepared();
        rig.settle(pane(1));
        rig.changes_found();

        assert_eq!(
            rig.host.calls[3..].to_vec(),
            vec![
                Call::ReleaseWorktree(worktree()),
                Call::ClosePane(pane(1)),
                rig.finished(RunOutcome::Unreviewed, "", None),
            ]
        );
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Unreviewed);
        assert_eq!(record.summary, "");
        assert_eq!(record.steps.len(), 1);
        assert!(!record.worktree_gone);
    }

    #[test]
    fn changes_requested_then_a_fix_then_a_pass() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 2;
        let run = rig.reach_review();
        let ticket = Ticket {
            workflow: rig.id(),
            run,
        };
        let author = pane(1);
        rig.settle(pane(2));

        // The author is told to read the first review's report.
        let before = rig.host.calls.len();
        rig.verdict(Verdict::Changes, CHANGES);
        let fix = prompts::fix_prompt(&prompts::report_rel_path(run, 0, 1), 1, 2);
        assert!(fix.contains("review-1-1.md"));
        assert_eq!(
            rig.host.calls[before..].to_vec(),
            vec![Call::SendFix(ticket, author, fix)]
        );
        assert_eq!(rig.run().phase(), Phase::Fixing { step: 0, round: 1 });
        assert_eq!(rig.run().watched_pane(), None);

        // Once it is sent the review's pane goes and the author's turn is watched.
        let fix_at = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(fix_at)));
        assert_eq!(rig.host.calls.last(), Some(&Call::ClosePane(pane(2))));
        assert_eq!(rig.run().watched_pane(), Some(author));

        // The host still says the first prompt was submitted at T0, and the
        // agent worked on it. That is not the fix.
        rig.host
            .samples
            .insert(author, quiet(author, T0_MS, fix_at - 1));
        for _ in 0..20 {
            rig.host.advance(1_000);
            rig.observe();
        }
        assert_eq!(rig.run().watched_pane(), Some(author));
        assert_eq!(rig.run().phase(), Phase::Fixing { step: 0, round: 1 });

        // Work after the instruction settles it, and the review runs again.
        rig.settle(author);
        assert_eq!(
            rig.run().phase(),
            Phase::Review {
                step: 0,
                attempt: 2
            }
        );
        let spawns = rig.host.spawns_made();
        let second = spawns.last().expect("a second review");
        assert_eq!(
            second.kind,
            StepKind::Review {
                step: 0,
                attempt: 2
            }
        );
        assert_eq!(second.beside, Some(author));
        assert!(second.prompt.contains("review round 2"));
        assert!(second.prompt.contains(&prompts::report_rel_path(run, 0, 2)));

        rig.settle(pane(3));
        rig.verdict(Verdict::Pass, "VERDICT: PASS\nFixed.\n");
        assert_eq!(
            rig.host.calls[rig.host.calls.len() - 4..].to_vec(),
            vec![
                Call::ClosePane(pane(3)),
                Call::ReleaseWorktree(worktree()),
                Call::ClosePane(author),
                rig.finished(RunOutcome::Passed, "Fixed.", None),
            ]
        );

        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Passed);
        assert_eq!(record.fix_rounds, 1);
        let kinds: Vec<StepKind> = record.steps.iter().map(|step| step.kind).collect();
        assert_eq!(
            kinds,
            vec![
                StepKind::Author,
                StepKind::Review {
                    step: 0,
                    attempt: 1
                },
                StepKind::Fix { round: 1 },
                StepKind::Review {
                    step: 0,
                    attempt: 2
                },
            ]
        );
        assert!(
            record
                .steps
                .iter()
                .all(|step| step.end == Some(TurnEnd::Settled))
        );
        assert_eq!(record.steps[1].verdict, Some(Verdict::Changes));
        assert_eq!(record.steps[3].verdict, Some(Verdict::Pass));
        assert_eq!(record.steps[2].preset_name, "Claude");
        assert_eq!(record.steps[2].started_at, T0 + 12);
        assert_eq!(record.steps[2].finished_at, Some(T0 + 12 + 20 + 6));
        assert_eq!(record.summary, "Fixed.");
        assert_eq!(
            rig.engine.store().load_report(run, 0, 1).as_deref(),
            Some(CHANGES)
        );
    }

    #[test]
    fn a_result_reported_twice_is_used_once() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.start();
        rig.prepared();
        // The workspace again, with another base: the run keeps the first.
        rig.deliver(Delivery::Prepared(Ok(RunWorkspace {
            base_sha: "ffff".to_string(),
            ..workspace(true)
        })));
        assert_eq!(rig.host.spawns_made().len(), 1);
        rig.settle(pane(1));
        assert_eq!(
            rig.host.calls.last(),
            Some(&Call::CheckChanges(
                rig.ticket(),
                worktree().path,
                BASE.to_string()
            ))
        );
        rig.changes_found();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);

        // The fix is reported as sent twice, ten seconds apart.
        let first = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(first)));
        let calls = rig.host.calls.len();
        rig.host.advance(10_000);
        let second = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(second)));
        assert_eq!(rig.host.calls.len(), calls);

        // Work between the two still counts: the second report was ignored.
        rig.host
            .samples
            .insert(pane(1), quiet(pane(1), T0_MS, first + 1));
        for _ in 0..6 {
            rig.host.advance(1_000);
            rig.observe();
        }
        assert_eq!(
            rig.run().phase(),
            Phase::Review {
                step: 0,
                attempt: 2
            }
        );
    }

    #[test]
    fn a_run_that_keeps_its_panes_points_at_the_author() {
        let mut rig = Rig::new(1);
        rig.workflow.keep_panes = true;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);

        assert!(!rig.host.closed());
        assert_eq!(
            rig.host.calls.last(),
            Some(&rig.finished(RunOutcome::Passed, "No problems found.", Some(pane(1))))
        );
    }

    #[test]
    fn the_spent_fix_budget_files_a_task() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.workflow.task_on_changes = true;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        let fix_at = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(fix_at)));
        rig.settle(pane(1));
        rig.settle(pane(3));
        let second = "VERDICT: CHANGES\nsrc/net.rs:12 still leaks it.\n";
        rig.verdict(Verdict::Changes, second);

        let body = prompts::task_body(Some(BRANCH), second, 8_000);
        assert!(body.contains("still leaks it"));
        assert!(body.contains(BRANCH));
        assert!(!body.contains("src/net.rs:10"));
        assert_eq!(
            rig.host.calls[rig.host.calls.len() - 5..].to_vec(),
            vec![
                Call::ReleaseWorktree(worktree()),
                Call::ClosePane(pane(1)),
                Call::ClosePane(pane(3)),
                Call::CreateTask(
                    PROJECT,
                    "Nightly: review requested changes".to_string(),
                    body
                ),
                rig.finished(
                    RunOutcome::ChangesRequested,
                    "src/net.rs:12 still leaks it.",
                    None
                ),
            ]
        );
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::ChangesRequested);
        assert_eq!(record.task_id, Some(TASK));
        assert_eq!(record.fix_rounds, 1);
    }

    #[test]
    fn a_missing_verdict_needs_attention_and_closes_nothing() {
        let mut rig = Rig::new(1);
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Missing, "I could not decide.");

        assert!(!rig.host.closed());
        assert_eq!(
            rig.host.notices(),
            vec![Notice::Finished {
                workflow: rig.id(),
                name: "Nightly".to_string(),
                outcome: RunOutcome::NeedsAttention(Attention::VerdictMissing { step: 0 }),
                summary: "I could not decide.".to_string(),
                pr_url: None,
                publish_failed: false,
                pane: Some(pane(2)),
            }]
        );
        let record = rig.record();
        assert_eq!(
            record.outcome,
            RunOutcome::NeedsAttention(Attention::VerdictMissing { step: 0 })
        );
        assert_eq!(record.steps[1].verdict, Some(Verdict::Missing));
    }

    #[test]
    fn a_fix_that_cannot_be_sent_needs_attention() {
        for refusal in [
            Delivery::FixSent(Err(DeliveryFailure::Busy)),
            Delivery::FixNotTyped { asking: false },
        ] {
            refused_fix_needs_attention(refusal);
        }
    }

    fn refused_fix_needs_attention(refusal: Delivery) {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        rig.deliver(refusal);

        assert!(!rig.host.closed());
        assert_eq!(
            rig.host.notices(),
            vec![Notice::Finished {
                workflow: rig.id(),
                name: "Nightly".to_string(),
                outcome: RunOutcome::NeedsAttention(Attention::FixNotSent),
                summary: "src/net.rs:10 leaks the socket.".to_string(),
                pr_url: None,
                publish_failed: false,
                pane: Some(pane(2)),
            }]
        );
        let record = rig.record();
        assert_eq!(
            record.outcome,
            RunOutcome::NeedsAttention(Attention::FixNotSent)
        );
        assert!(record.detail.expect("a detail").contains("Busy"));
        let fix = &record.steps[2];
        assert_eq!(fix.kind, StepKind::Fix { round: 1 });
        assert_eq!(fix.end, Some(TurnEnd::NotDelivered(DeliveryFailure::Busy)));
        assert!(fix.finished_at.is_some());
        assert_eq!(record.fix_rounds, 1);
    }

    /// A menu is up in the author's pane, where Enter would pick from it.
    #[test]
    fn a_fix_waits_for_the_person_and_goes_in_once_they_have_answered() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        let author = pane(1);
        let kind = StepKind::Fix { round: 1 };
        let tries = |rig: &Rig| {
            let sent = |call: &&Call| matches!(call, Call::SendFix(_, to, _) if *to == author);
            let calls = rig.host.calls.iter();
            calls.filter(sent).cloned().collect::<Vec<_>>()
        };
        // Asked twice, then working on the answer.
        for (tried, asking) in [(1, true), (2, true), (3, false)] {
            assert_eq!(tries(&rig).len(), tried);
            rig.deliver(Delivery::FixNotTyped { asking });
            assert_eq!(rig.host.notices().len(), usize::from(tried > 1));
            assert_eq!(rig.run().blocked(), asking);
            assert_eq!(rig.run().watched_pane(), Some(author));
            rig.host.advance(1_000);
            rig.observe();
        }
        // The last try is on its way in, and isn't made twice.
        rig.host.advance(1_000);
        rig.observe();
        let tried = tries(&rig);
        assert_eq!(tried.len(), 4);
        assert!(tried.iter().all(|call| *call == tried[0]));
        let told = Notice::Blocked {
            workflow: rig.id(),
            name: "Nightly".to_string(),
            kind,
            pane: author,
        };
        assert_eq!(rig.host.notices(), vec![told]);

        let fix_at = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(fix_at)));
        assert!(!rig.run().blocked());
        rig.settle(author);
        assert_eq!(
            rig.run().phase(),
            Phase::Review {
                step: 0,
                attempt: 2
            }
        );
        assert_eq!(tries(&rig).len(), 4);
    }

    /// Nobody answers, or the author's pane is closed.
    #[test]
    fn a_fix_that_waits_too_long_or_loses_its_pane_needs_attention() {
        for closed in [false, true] {
            let mut rig = Rig::new(1);
            rig.workflow.max_fix_rounds = 1;
            rig.workflow.step_timeout_minutes = 1;
            rig.reach_review();
            rig.settle(pane(2));
            rig.verdict(Verdict::Changes, CHANGES);
            if closed {
                rig.host.samples.remove(&pane(1));
            }
            let mut waited = 0;
            while rig.engine.active(rig.id()).is_some() {
                assert!(waited <= 61, "still waiting");
                rig.deliver(Delivery::FixNotTyped { asking: true });
                rig.host.advance(1_000);
                rig.observe();
                waited += 1;
            }
            let record = rig.record();
            assert_eq!(
                record.outcome,
                RunOutcome::NeedsAttention(Attention::FixNotSent)
            );
            let failure = if closed {
                DeliveryFailure::WriteFailed
            } else {
                assert!(waited >= 60, "gave up after {waited} s");
                DeliveryFailure::Busy
            };
            assert_eq!(record.steps[2].end, Some(TurnEnd::NotDelivered(failure)));
        }
    }

    /// Somebody goes on in the reviewer's pane while the fix waits for an answer in the
    /// author's. It isn't closed with what they typed in it.
    #[test]
    fn a_reviewer_somebody_typed_into_stays_open() {
        for typed in [None, Some("before the verdict"), Some("after the verdict")] {
            let mut rig = Rig::new(1);
            rig.workflow.max_fix_rounds = 1;
            rig.reach_review();
            if typed == Some("before the verdict") {
                rig.host.typed.insert(pane(2), 1);
            }
            rig.settle(pane(2));
            rig.verdict(Verdict::Changes, CHANGES);
            rig.deliver(Delivery::FixNotTyped { asking: true });
            if typed == Some("after the verdict") {
                rig.host.typed.insert(pane(2), 1);
            }
            rig.host.advance(1_000);
            rig.observe();
            let fix_at = rig.host.now_ms;
            rig.deliver(Delivery::FixSent(Ok(fix_at)));
            assert_eq!(rig.run().watched_pane(), Some(pane(1)));
            let closed = rig.host.calls.contains(&Call::ClosePane(pane(2)));
            assert_eq!(closed, typed != Some("after the verdict"), "{typed:?}");
        }
    }

    /// Somebody typed into the author's pane, or the reviewer's before its verdict, and
    /// hasn't sent it.
    #[test]
    fn a_pane_with_a_draft_in_it_stays_open() {
        for draft in [pane(1), pane(2)] {
            let mut rig = Rig::new(1);
            rig.reach_review();
            rig.host.drafts.insert(draft);
            rig.settle(pane(2));
            rig.verdict(Verdict::Pass, "VERDICT: PASS\nGood.\n");
            assert_eq!(rig.record().outcome, RunOutcome::Passed);
            for step in [pane(1), pane(2)] {
                let closed = rig.host.calls.contains(&Call::ClosePane(step));
                assert_eq!(closed, step != draft, "{step}, draft in {draft}");
            }
        }
        // A run that changed nothing, and whose worktree stays.
        let mut rig = Rig::new(1);
        rig.start();
        rig.prepared();
        rig.settle(pane(1));
        rig.host.drafts.insert(pane(1));
        rig.host.holds_work = true;
        rig.deliver(Delivery::Changes(Ok(ChangeSummary {
            commits: 0,
            dirty: 0,
            files: 0,
        })));
        assert_eq!(rig.record().outcome, RunOutcome::NoChanges);
        assert!(!rig.host.closed());
    }

    #[test]
    fn a_fix_has_one_time_limit_for_waiting_and_working() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.workflow.step_timeout_minutes = 1;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        for _ in 0..50 {
            rig.deliver(Delivery::FixNotTyped { asking: true });
            rig.host.advance(1_000);
            rig.observe();
        }
        let fix_at = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(fix_at)));
        let mut worked = 0;
        while rig.engine.active(rig.id()).is_some() {
            assert!(worked <= 11, "a second minute");
            rig.host.advance(1_000);
            let now = rig.host.now_ms;
            rig.host.samples.insert(pane(1), working(pane(1), now));
            rig.observe();
            worked += 1;
        }
        assert!(worked >= 9, "gave up after {worked} s");
        assert_eq!(rig.record().steps[2].end, Some(TurnEnd::TimedOut));
    }

    #[test]
    fn a_cancelled_fix_is_recorded_once_whether_or_not_the_engine_already_quit() {
        for quit in [true, false] {
            let mut rig = Rig::new(1);
            rig.workflow.max_fix_rounds = 1;
            rig.reach_review();
            rig.settle(pane(2));
            rig.verdict(Verdict::Changes, CHANGES);
            let ticket = rig.ticket();
            let cancelled_at = rig.now_secs();
            rig.engine.note_cancelled_fix(ticket, cancelled_at);

            let interrupted = quit.then(|| {
                rig.engine
                    .interrupt_all(&mut rig.host, InterruptReason::Quit);
                rig.record()
            });
            rig.host.advance(1_000);
            let cancelled = Delivery::FixSent(Err(DeliveryFailure::Cancelled));
            rig.engine.deliver(&mut rig.host, ticket, cancelled.clone());
            let record = rig.record();
            if let Some(interrupted) = interrupted {
                assert_eq!(record, interrupted);
                assert_eq!(
                    record.outcome,
                    RunOutcome::Interrupted(InterruptReason::Quit)
                );
            } else {
                assert_eq!(
                    record.outcome,
                    RunOutcome::NeedsAttention(Attention::FixNotSent)
                );
            }
            let mut fixes = record
                .steps
                .iter()
                .filter(|step| matches!(step.kind, StepKind::Fix { .. }));
            let fix = fixes.next().expect("the cancelled fix was recorded");
            assert!(
                fixes.next().is_none(),
                "the cancelled fix was recorded twice"
            );
            assert_eq!(fix.kind, StepKind::Fix { round: 1 });
            assert_eq!(fix.finished_at, Some(cancelled_at));
            assert_eq!(
                fix.end,
                Some(TurnEnd::NotDelivered(DeliveryFailure::Cancelled))
            );

            rig.engine.deliver(&mut rig.host, ticket, cancelled);
            assert_eq!(rig.stored_of(rig.id()).history.as_slice(), [record]);
        }
    }

    #[test]
    fn a_passed_run_is_committed_pushed_and_opened_as_a_draft() {
        let mut rig = Rig::new(1);
        rig.workflow.on_pass = OnPass::DraftPr;
        let run = rig.reach_review();
        let ticket = Ticket {
            workflow: rig.id(),
            run,
        };
        rig.settle(pane(2));
        let before = rig.host.calls.len();
        rig.verdict(Verdict::Pass, PASS);

        let job = PublishJob {
            worktree: worktree().id,
            dir: worktree().path,
            branch: BRANCH.to_string(),
            message: "Nightly: workflow run".to_string(),
            title: "Nightly".to_string(),
            body: prompts::pr_body(PROMPT, &["No problems found.".to_string()]),
        };
        assert_eq!(
            rig.host.calls[before..].to_vec(),
            vec![
                Call::ClosePane(pane(2)),
                Call::Publish(ticket, PublishStage::Commit, job.clone()),
            ]
        );
        assert_eq!(rig.run().phase(), Phase::Publishing(PublishStage::Commit));

        let before = rig.host.calls.len();
        rig.deliver(Delivery::Published(Ok(None)));
        assert_eq!(
            rig.host.calls[before..].to_vec(),
            vec![Call::Publish(ticket, PublishStage::Push, job.clone())]
        );
        rig.deliver(Delivery::Published(Ok(None)));
        assert_eq!(
            rig.host.calls.last(),
            Some(&Call::Publish(
                ticket,
                PublishStage::PullRequest,
                job.clone()
            ))
        );
        let url = "https://example.com/pull/7".to_string();
        rig.deliver(Delivery::Published(Ok(Some(url.clone()))));

        assert_eq!(
            rig.host.calls[rig.host.calls.len() - 3..].to_vec(),
            vec![
                Call::ReleaseWorktree(worktree()),
                Call::ClosePane(pane(1)),
                Call::Notify(Notice::Finished {
                    workflow: rig.id(),
                    name: "Nightly".to_string(),
                    outcome: RunOutcome::Passed,
                    summary: "No problems found.".to_string(),
                    pr_url: Some(url.clone()),
                    publish_failed: false,
                    pane: None,
                }),
            ]
        );
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Passed);
        assert_eq!(record.pr_url, Some(url));
        assert_eq!(record.publish_error, None);
    }

    #[test]
    fn a_failed_push_still_passes_and_says_so() {
        let mut rig = Rig::new(1);
        rig.workflow.on_pass = OnPass::DraftPr;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);
        rig.deliver(Delivery::Published(Ok(None)));
        assert_eq!(rig.run().phase(), Phase::Publishing(PublishStage::Push));
        rig.deliver(Delivery::Published(
            Err("the remote refused it".to_string()),
        ));

        assert_eq!(
            rig.host.notices(),
            vec![Notice::Finished {
                workflow: rig.id(),
                name: "Nightly".to_string(),
                outcome: RunOutcome::Passed,
                summary: "No problems found.".to_string(),
                pr_url: None,
                publish_failed: true,
                pane: None,
            }]
        );
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Passed);
        assert_eq!(
            record.publish_error.as_deref(),
            Some("the remote refused it")
        );
        assert_eq!(record.pr_url, None);
    }

    #[test]
    fn a_failed_prepare_fails_the_run() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        rig.deliver(Delivery::Prepared(Err("no space left".to_string())));

        assert_eq!(rig.host.calls.len(), 2);
        assert_eq!(
            rig.host.calls[1],
            // With no review to summarise, the notice says why the run stopped.
            rig.finished(
                RunOutcome::Failed(FailReason::Prepare),
                "no space left",
                None
            )
        );
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(record.outcome, RunOutcome::Failed(FailReason::Prepare));
        assert_eq!(record.detail.as_deref(), Some("no space left"));
        assert_eq!(record.base_sha, None);
        assert_eq!(record.worktree, None);
        assert_eq!(record.commits, None);
        assert!(record.steps.is_empty());
    }

    // --- commands ---

    fn command_before(before: CommandSlot, stop_on_failure: bool) -> CommandStep {
        CommandStep {
            id: Uuid::new_v4(),
            name: "Install".to_string(),
            command: "make".to_string(),
            before,
            timeout_minutes: 10,
            stop_on_failure,
        }
    }

    /// A command step called `name` that runs `line` before `before`.
    fn step(name: &str, line: &str, before: CommandSlot) -> CommandStep {
        CommandStep {
            name: name.to_string(),
            command: line.to_string(),
            ..command_before(before, false)
        }
    }

    /// The slot of review step `index`, whose id `Rig::new` gives.
    fn before_review(index: usize) -> CommandSlot {
        CommandSlot::Review {
            id: Uuid::from_u128(0x500 + index as u128),
        }
    }

    const OK: CommandEnd = CommandEnd::Exited(0);

    /// The calls that hold `needle`, which a command printed, anywhere in them.
    fn holding<'a>(rig: &'a Rig, needle: &str) -> Vec<&'a Call> {
        rig.host
            .calls
            .iter()
            .filter(|call| format!("{call:?}").contains(needle))
            .collect()
    }

    #[test]
    fn a_command_before_the_author_runs_first_and_its_output_reaches_the_authors_prompt() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![step("Install", "npm ci", CommandSlot::Author)];
        let run = rig.start();
        rig.prepared();

        // The run waits for it: no pane yet, and what it was asked for is exact.
        let ticket = rig.ticket();
        assert_eq!(rig.run().phase(), Phase::Command(0));
        assert!(rig.host.spawns_made().is_empty());
        assert_eq!(
            rig.host.calls.last(),
            Some(&Call::RunCommand(
                ticket,
                0,
                CommandJob {
                    dir: worktree().path,
                    command: "npm ci".to_string(),
                    stdin: None,
                    timeout: Duration::from_secs(600),
                    env: vec![
                        ("MUXEL_WORKFLOW_NAME".to_string(), "Nightly".to_string()),
                        ("MUXEL_WORKFLOW_RUN_ID".to_string(), run.to_string()),
                        ("MUXEL_WORKFLOW_BASE_SHA".to_string(), BASE.to_string()),
                    ],
                }
            ))
        );

        rig.command_done(0, OK, "added 3 packages\n");
        assert_eq!(rig.run().phase(), Phase::Author);
        let feed = command_feed("Install", &OK, "added 3 packages\n");
        let spawns = rig.host.spawns_made();
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].kind, StepKind::Author);
        assert_eq!(spawns[0].prompt, format!("{PROMPT}\n\n{feed}"));
        assert!(spawns[0].prompt.contains("it exited with code 0"));
        assert!(spawns[0].prompt.contains("added 3 packages"));
    }

    #[test]
    fn a_command_runs_where_the_run_works_and_for_as_long_as_it_says() {
        let mut rig = Rig::new(1);
        rig.workflow.isolation = Isolation::InPlace;
        rig.workflow.commands = vec![
            CommandStep {
                timeout_minutes: 3,
                ..step("Quick", "true", CommandSlot::Author)
            },
            CommandStep {
                timeout_minutes: 120,
                ..step("Slow", "true", CommandSlot::Author)
            },
        ];
        rig.start();
        rig.prepared();
        rig.command_done(0, OK, "");
        let jobs = rig.host.commands_run();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].1.timeout, Duration::from_secs(180));
        assert_eq!(jobs[1].1.timeout, Duration::from_secs(7_200));
        // In place, the project's own folder.
        assert_eq!(jobs[0].1.dir, root());
        assert_eq!(jobs[1].1.dir, root());
    }

    #[test]
    fn two_commands_in_a_row_the_second_reads_the_first_and_the_agent_only_the_second() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step("Generate", "make gen", CommandSlot::Author),
            step("Check", "make check", CommandSlot::Author),
        ];
        rig.start();
        rig.prepared();
        // The first has nothing to read.
        assert_eq!(rig.host.commands_run().len(), 1);
        assert_eq!(rig.host.commands_run()[0].1.stdin, None);

        rig.command_done(0, OK, "\u{1b}[32mgenerated\u{1b}[0m 12 files\r\n");
        let jobs = rig.host.commands_run();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].0, 1);
        assert_eq!(jobs[1].1.command, "make check");
        // What the first printed, cleaned, with its end of line.
        assert_eq!(jobs[1].1.stdin.as_deref(), Some("generated 12 files\n"));
        assert_eq!(rig.run().phase(), Phase::Command(1));
        assert!(rig.host.spawns_made().is_empty());

        rig.command_done(1, OK, "2 checks passed\n");
        let prompt = &rig.host.spawns_made()[0].prompt;
        assert!(prompt.contains("\"Check\""), "{prompt}");
        assert!(prompt.contains("2 checks passed"));
        assert!(!prompt.contains("Generate"));
        assert!(!prompt.contains("generated"));
        assert_eq!(rig.host.commands_run().len(), 2);
    }

    #[test]
    fn a_failed_command_is_still_read_by_the_next_one() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step("Lint", "make lint", CommandSlot::Author),
            step("Report", "make report", CommandSlot::Author),
        ];
        rig.start();
        rig.prepared();
        rig.command_done(0, CommandEnd::Exited(1), "3 warnings\n");
        let jobs = rig.host.commands_run();
        assert_eq!(jobs[1].1.stdin.as_deref(), Some("3 warnings\n"));
    }

    #[test]
    fn a_command_that_follows_an_agent_reads_nothing_and_an_agent_after_one_is_fed_by_it_alone() {
        let mut rig = Rig::new(2);
        rig.workflow.commands = vec![
            step("Early", "make early", CommandSlot::Author),
            step("Between", "make between", before_review(1)),
        ];
        rig.start();
        rig.prepared();
        rig.command_done(0, OK, "SECRET-EARLY\n");
        rig.settle(pane(1));
        rig.changes_found();
        // The first review follows the author: no command feeds it.
        let spawns = rig.host.spawns_made();
        assert!(!spawns[1].prompt.contains("SECRET"));
        assert!(!spawns[1].prompt.contains("command output"));
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);
        // The command before the second review follows a review, so reads nothing.
        let jobs = rig.host.commands_run();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].1.stdin, None);
        rig.command_done(1, OK, "SECRET-BETWEEN\n");
        let spawns = rig.host.spawns_made();
        assert_eq!(spawns.len(), 3);
        assert!(spawns[2].prompt.contains("SECRET-BETWEEN"));
        assert!(!spawns[2].prompt.contains("SECRET-EARLY"));
        // Only the author, which came after the early command, held its output.
        assert_eq!(holding(&rig, "SECRET-EARLY").len(), 1);
        assert_eq!(holding(&rig, "SECRET-BETWEEN").len(), 1);
    }

    #[test]
    fn a_reviews_command_runs_again_after_a_fix_and_the_second_review_reads_its_new_output() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.workflow.commands = vec![step("Tests", "cargo test", before_review(0))];
        rig.start();
        rig.prepared();
        // None before the author: it is told only what the workflow says.
        assert!(rig.host.commands_run().is_empty());
        rig.settle(pane(1));
        rig.changes_found();
        assert_eq!(rig.run().phase(), Phase::Command(0));
        assert_eq!(rig.host.commands_run().len(), 1);
        assert!(rig.host.spawns_made().len() == 1);

        rig.command_done(0, CommandEnd::Exited(101), "SECRET-ONE 1 failed\n");
        let spawns = rig.host.spawns_made();
        assert_eq!(spawns.len(), 2);
        assert_eq!(spawns[0].prompt, PROMPT);
        assert_eq!(
            spawns[1].kind,
            StepKind::Review {
                step: 0,
                attempt: 1
            }
        );
        assert!(spawns[1].prompt.contains("it exited with code 101"));
        assert!(spawns[1].prompt.contains("SECRET-ONE 1 failed"));

        // The reviewer asks for changes, and the author makes them.
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        let fix_at = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(fix_at)));
        rig.settle(pane(1));

        // The command runs again before the review does, and the review waits.
        assert_eq!(rig.run().phase(), Phase::Command(0));
        assert_eq!(rig.host.commands_run().len(), 2);
        assert_eq!(rig.host.commands_run()[1].0, 0);
        assert_eq!(rig.host.spawns_made().len(), 2);

        rig.command_done(0, OK, "SECRET-TWO all passed\n");
        let spawns = rig.host.spawns_made();
        assert_eq!(spawns.len(), 3);
        assert_eq!(
            spawns[2].kind,
            StepKind::Review {
                step: 0,
                attempt: 2
            }
        );
        assert!(spawns[2].prompt.contains("it exited with code 0"));
        assert!(spawns[2].prompt.contains("SECRET-TWO all passed"));
        assert!(!spawns[2].prompt.contains("SECRET-ONE"));

        // Nothing but a prompt holds an output, and the fix instruction is not one.
        let holders = holding(&rig, "SECRET-ONE");
        assert!(matches!(holders[..], [Call::Spawn(_)]), "{holders:?}");
        let holders = holding(&rig, "SECRET-TWO");
        assert!(matches!(holders[..], [Call::Spawn(_)]), "{holders:?}");

        rig.settle(pane(3));
        rig.verdict(Verdict::Pass, PASS);
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Passed);
        let kinds: Vec<StepKind> = record.steps.iter().map(|step| step.kind).collect();
        assert_eq!(
            kinds,
            vec![
                StepKind::Author,
                StepKind::Command,
                StepKind::Review {
                    step: 0,
                    attempt: 1
                },
                StepKind::Fix { round: 1 },
                StepKind::Command,
                StepKind::Review {
                    step: 0,
                    attempt: 2
                },
            ]
        );
        assert_eq!(record.steps[1].command_end, Some(CommandEnd::Exited(101)));
        assert_eq!(record.steps[4].command_end, Some(OK));
        assert_eq!(record.steps[4].command_output, "SECRET-TWO all passed");
        assert!(!rig.host.cancelled(0) && !rig.host.cancelled(1));
    }

    #[test]
    fn end_commands_run_after_the_last_pass_and_before_anything_is_published() {
        let mut rig = Rig::new(1);
        rig.workflow.on_pass = OnPass::DraftPr;
        rig.workflow.commands = vec![
            step("Docs", "make docs", CommandSlot::End),
            step("Tell", "./tell.sh", CommandSlot::End),
        ];
        rig.reach_review();
        rig.settle(pane(2));
        // The review is the last thing before them: no command reads its output.
        assert!(rig.host.commands_run().is_empty());
        rig.verdict(Verdict::Pass, PASS);

        assert_eq!(rig.run().phase(), Phase::Command(0));
        assert_eq!(rig.host.commands_run().len(), 1);
        assert_eq!(rig.host.commands_run()[0].1.stdin, None);
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::Publish(..)))
        );
        rig.command_done(0, OK, "docs built\n");
        // The second reads the first's output.
        assert_eq!(
            rig.host.commands_run()[1].1.stdin.as_deref(),
            Some("docs built\n")
        );
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::Publish(..)))
        );
        rig.command_done(1, OK, "");

        assert_eq!(rig.run().phase(), Phase::Publishing(PublishStage::Commit));
        let calls = &rig.host.calls;
        let second = calls
            .iter()
            .position(|call| matches!(call, Call::RunCommand(_, 1, _)))
            .expect("a command");
        let publish = calls
            .iter()
            .position(|call| matches!(call, Call::Publish(..)))
            .expect("publishing");
        assert!(second < publish);
        // No agent was handed their output.
        assert_eq!(rig.host.spawns_made().len(), 2);
        assert!(holding(&rig, "docs built").len() == 1);
    }

    #[test]
    fn a_command_that_fails_without_stopping_the_run_still_feeds_the_next_item() {
        for (end, said) in [
            (CommandEnd::Exited(2), "it exited with code 2"),
            (CommandEnd::TimedOut, "it timed out"),
            (CommandEnd::NotStarted, "it could not be started"),
            (CommandEnd::Killed, "it was stopped before it finished"),
        ] {
            let mut rig = Rig::new(1);
            rig.workflow.commands = vec![step("Build", "make", CommandSlot::Author)];
            rig.start();
            rig.prepared();
            rig.command_done(0, end, "partial output\n");

            // The run went on, and the author was told how it went.
            assert_eq!(rig.run().phase(), Phase::Author, "{end:?}");
            let prompt = &rig.host.spawns_made()[0].prompt;
            assert!(prompt.contains(said), "{end:?}: {prompt}");
            assert!(prompt.contains("partial output"), "{end:?}");

            rig.settle(pane(1));
            rig.changes_found();
            rig.settle(pane(2));
            rig.verdict(Verdict::Pass, PASS);
            let record = rig.record();
            assert_eq!(record.outcome, RunOutcome::Passed, "{end:?}");
            assert_eq!(record.steps[0].command_end, Some(end));
        }
    }

    #[test]
    fn a_command_that_stops_the_run_does_so_only_when_it_fails() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![command_before(CommandSlot::Author, true)];
        rig.start();
        rig.prepared();
        rig.command_done(0, OK, "fine\n");
        // It passed: the run goes on to the author, with nothing asked of git.
        assert_eq!(rig.run().phase(), Phase::Author);
        assert!(!matches!(
            rig.host.calls.last(),
            Some(Call::CheckChanges(..))
        ));
        assert_eq!(rig.host.spawns_made().len(), 1);
    }

    #[test]
    fn a_reviews_command_that_stops_the_run_leaves_the_changed_worktree_and_the_panes() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![CommandStep {
            stop_on_failure: true,
            ..step("Tests", "cargo test", before_review(0))
        }];
        rig.start();
        rig.prepared();
        rig.settle(pane(1));
        rig.changes_found();
        rig.command_done(0, CommandEnd::TimedOut, "still running\n");
        assert_eq!(rig.run().phase(), Phase::CheckingFailedCommand(0));
        assert!(matches!(
            rig.host.calls.last(),
            Some(Call::CheckChanges(..))
        ));

        // The author changed things, which is why a review was due.
        rig.deliver(found(1, 2, 3));
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Failed(FailReason::Command(0)));
        assert!(!record.worktree_gone);
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::DiscardWorktree(_) | Call::ClosePane(_)))
        );
        // No review was started, and the command had ended: nothing to stop.
        assert_eq!(rig.host.spawns_made().len(), 1);
        assert!(!rig.host.cancelled(0));
        assert_eq!(record.steps.len(), 2);
        assert_eq!(record.steps[1].command_end, Some(CommandEnd::TimedOut));
    }

    #[test]
    fn stopping_the_run_while_a_command_runs_kills_it_and_a_late_result_changes_nothing() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![step("Install", "npm ci", CommandSlot::Author)];
        let run = rig.start();
        rig.prepared();
        let ticket = rig.ticket();
        assert!(!rig.host.cancelled(0));

        rig.host.advance(4_000);
        assert!(rig.stop());
        assert!(rig.host.cancelled(0));
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(
            record.outcome,
            RunOutcome::Interrupted(InterruptReason::Stopped)
        );
        // The record of the command says what became of it.
        assert_eq!(record.steps.len(), 1);
        assert_eq!(record.steps[0].kind, StepKind::Command);
        assert_eq!(record.steps[0].command_end, Some(CommandEnd::Killed));
        assert_eq!(record.steps[0].finished_at, Some(T0 + 4));
        assert_eq!(record.steps[0].command_output, "");

        // What the killed command wrote, late, finds no run.
        let calls = rig.host.calls.len();
        let stored = rig.stored();
        rig.engine.deliver(
            &mut rig.host,
            ticket,
            Delivery::Command {
                command: 0,
                end: CommandEnd::Killed,
                output: b"late".to_vec(),
            },
        );
        assert_eq!(rig.host.calls.len(), calls);
        assert_eq!(rig.stored(), stored);
        assert!(rig.host.spawns_made().is_empty());
        assert!(!rig.engine.is_running(rig.id()));
    }

    #[test]
    fn quitting_kills_a_running_command_too() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![step("Install", "npm ci", CommandSlot::Author)];
        rig.start();
        rig.prepared();
        rig.engine
            .interrupt_all(&mut rig.host, InterruptReason::Quit);
        assert!(rig.host.cancelled(0));
        assert_eq!(
            rig.record().outcome,
            RunOutcome::Interrupted(InterruptReason::Quit)
        );
    }

    #[test]
    fn stopping_cancels_the_command_that_runs_and_not_the_ones_that_ended() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step("Early", "make early", CommandSlot::Author),
            step("Tests", "cargo test", before_review(0)),
        ];
        rig.start();
        rig.prepared();
        rig.command_done(0, OK, "");
        rig.settle(pane(1));
        rig.changes_found();
        assert_eq!(rig.run().phase(), Phase::Command(1));
        assert!(rig.stop());
        assert!(!rig.host.cancelled(0));
        assert!(rig.host.cancelled(1));
        let record = rig.record();
        assert_eq!(record.steps[0].command_end, Some(OK));
        assert_eq!(record.steps[1].kind, StepKind::Author);
        assert_eq!(record.steps[2].kind, StepKind::Command);
        assert_eq!(record.steps[2].command_end, Some(CommandEnd::Killed));
    }

    #[test]
    fn a_run_that_ends_by_itself_cancels_no_command() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step("Early", "make early", CommandSlot::Author),
            step("Late", "make late", CommandSlot::End),
        ];
        rig.start();
        rig.prepared();
        rig.command_done(0, OK, "");
        rig.settle(pane(1));
        rig.changes_found();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);
        rig.command_done(1, OK, "");
        assert_eq!(rig.record().outcome, RunOutcome::Passed);
        assert_eq!(rig.host.cancels.len(), 2);
        assert!(!rig.host.cancelled(0) && !rig.host.cancelled(1));

        // Nor does one that ends the run when it fails: it had ended.
        let (mut rig, _) = rig_checking_a_failed_command();
        rig.deliver(found(0, 0, 0));
        assert!(!rig.host.cancelled(0));
    }

    #[test]
    fn a_result_for_another_command_or_run_or_time_changes_nothing() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step("One", "make one", CommandSlot::Author),
            step("Two", "make two", CommandSlot::Author),
        ];
        let id = rig.id();
        rig.start();
        let result = |command: usize| Delivery::Command {
            command,
            end: OK,
            output: b"text".to_vec(),
        };
        // Before the run has a place to work.
        rig.deliver(result(0));
        assert_eq!(rig.run().phase(), Phase::Preparing);
        rig.prepared();
        let calls = rig.host.calls.len();
        let stored = rig.stored();

        // Another command; another run; no run.
        rig.deliver(result(1));
        rig.deliver(result(7));
        let run = rig.run().run_id();
        for ticket in [
            Ticket {
                workflow: id,
                run: Uuid::from_u128(0xDEAD),
            },
            Ticket {
                workflow: Uuid::from_u128(0xBEEF),
                run,
            },
        ] {
            rig.engine.deliver(&mut rig.host, ticket, result(0));
        }
        assert_eq!(rig.run().phase(), Phase::Command(0));
        assert_eq!(rig.host.calls.len(), calls);
        assert_eq!(rig.stored(), stored);
        assert!(!rig.host.cancelled(0));

        // The right one, once: a second report of it is for a command that is no
        // longer the one running.
        rig.command_done(0, OK, "one\n");
        assert_eq!(rig.run().phase(), Phase::Command(1));
        let calls = rig.host.calls.len();
        rig.deliver(result(0));
        assert_eq!(rig.run().phase(), Phase::Command(1));
        assert_eq!(rig.host.calls.len(), calls);
        assert_eq!(rig.run().steps()[0].command_output, "one");
        rig.command_done(1, OK, "two\n");
        let calls = rig.host.calls.len();
        rig.deliver(result(1));
        assert_eq!(rig.host.calls.len(), calls);
    }

    #[test]
    fn the_phase_and_the_step_of_a_running_command_are_saved() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![step("", "  \n npm ci\nnpm test", CommandSlot::Author)];
        rig.start();
        rig.prepared();
        let snapshot = rig.stored().in_flight.expect("a run in flight");
        assert_eq!(snapshot.phase, Phase::Command(0));
        assert_eq!(snapshot.steps.len(), 1);
        let record = &snapshot.steps[0];
        assert_eq!(record.kind, StepKind::Command);
        assert_eq!(record.command_name, "npm ci");
        assert_eq!(record.started_at, T0);
        assert_eq!((record.finished_at, record.command_end), (None, None));
        assert_eq!(snapshot.panes, Vec::<Uuid>::new());

        // A crash now leaves that, and the next launch settles it as it does any
        // phase: an engine that knows no run, over the same files.
        rig.engine = Engine::new(rig.second_store());
        rig.recover();
        let stored = rig.stored();
        assert_eq!(stored.in_flight, None);
        assert_eq!(
            stored.history[0].outcome,
            RunOutcome::Interrupted(InterruptReason::Crashed)
        );
        assert_eq!(stored.history[0].steps[0].command_end, None);
    }

    #[test]
    fn the_records_of_a_finished_run_say_what_each_command_did() {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step(
                "",
                "\n  npm ci --ignore-scripts\nnpm test",
                CommandSlot::Author,
            ),
            step("Docs", "make docs", CommandSlot::End),
        ];
        rig.start();
        rig.prepared();
        rig.host.advance(7_000);
        rig.command_done(0, OK, "up to date\n\n\n");
        rig.settle(pane(1));
        rig.changes_found();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);
        let started = rig.now_secs();
        rig.host.advance(3_000);
        rig.command_done(
            1,
            CommandEnd::Exited(4),
            "\u{1b}[31mwarning\u{1b}[0m\nbroken\n",
        );

        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Passed);
        let kinds: Vec<StepKind> = record.steps.iter().map(|step| step.kind).collect();
        assert_eq!(
            kinds,
            vec![
                StepKind::Command,
                StepKind::Author,
                StepKind::Review {
                    step: 0,
                    attempt: 1
                },
                StepKind::Command
            ]
        );
        assert_eq!(
            record.steps[0],
            StepRecord {
                kind: StepKind::Command,
                preset_name: String::new(),
                model: None,
                started_at: T0,
                finished_at: Some(T0 + 7),
                end: None,
                verdict: None,
                command_name: "npm ci --ignore-scripts".to_string(),
                command_end: Some(OK),
                command_output: "up to date".to_string(),
            }
        );
        assert_eq!(
            record.steps[3],
            StepRecord {
                kind: StepKind::Command,
                preset_name: String::new(),
                model: None,
                started_at: started,
                finished_at: Some(started + 3),
                end: None,
                verdict: None,
                command_name: "Docs".to_string(),
                command_end: Some(CommandEnd::Exited(4)),
                command_output: "warning\nbroken".to_string(),
            }
        );
    }

    #[test]
    fn a_huge_output_is_fed_cut_to_its_end_and_cleaned() {
        let mut raw = b"\x1b]0;evil title\x07\x1b[201~".to_vec();
        raw.extend(vec![b'x'; 3 << 20]);
        raw.extend(b"\nthe end \x1b[31mred\x1b[0m\0\x1b[201~ done\n");

        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![
            step("Big", "make big", CommandSlot::Author),
            step("Next", "make next", CommandSlot::Author),
        ];
        rig.start();
        rig.prepared();
        rig.deliver(Delivery::Command {
            command: 0,
            end: OK,
            output: raw.clone(),
        });
        // The next command reads the end of it, cleaned.
        let stdin = rig.host.commands_run()[1].1.stdin.clone().expect("input");
        assert_eq!(stdin.chars().count(), COMMAND_STDIN_MAX_CHARS);
        assert!(stdin.ends_with("\nthe end red done\n"));
        assert!(!stdin.contains(['\u{1b}', '\0']));

        // The author is fed the end of the output of the one before it.
        rig.deliver(Delivery::Command {
            command: 1,
            end: OK,
            output: raw,
        });
        let prompt = rig.host.spawns_made()[0].prompt.clone();
        assert!(prompt.starts_with(PROMPT));
        assert!(!prompt.contains(['\u{1b}', '\0', '\u{7}']), "{prompt:?}");
        assert!(!prompt.contains("evil title"));
        assert!(prompt.contains("the end red done\n"));
        assert!(prompt.contains("were left out."));
        assert!(
            prompt.chars().count() < PROMPT.len() + COMMAND_FEED_MAX_CHARS + 400,
            "{}",
            prompt.chars().count()
        );

        // And the record keeps a few lines of it.
        let excerpt = &rig.run().steps()[1].command_output;
        assert_eq!(excerpt.chars().count(), COMMAND_RECORD_MAX_CHARS);
        assert!(excerpt.ends_with("the end red done"));
        assert!(!excerpt.contains('\u{1b}'));
    }

    #[test]
    fn a_workflow_without_commands_never_asks_for_one() {
        let mut rig = Rig::new(1);
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);
        assert!(rig.host.commands_run().is_empty());
        assert!(rig.host.cancels.is_empty());
        let record = rig.record();
        assert!(
            record
                .steps
                .iter()
                .all(|step| step.kind != StepKind::Command && step.command_name.is_empty())
        );
        // The prompts are the workflow's own.
        assert_eq!(rig.host.spawns_made()[0].prompt, PROMPT);
        assert!(!rig.host.spawns_made()[1].prompt.contains("command output"));
    }

    /// A rig whose only command stops the run when it fails, brought to where git
    /// is being asked what the folder holds: the command failed.
    fn rig_checking_a_failed_command() -> (Rig, Uuid) {
        let mut rig = Rig::new(1);
        rig.workflow.commands = vec![command_before(CommandSlot::Author, true)];
        let run = rig.start();
        rig.prepared();
        rig.command_done(0, CommandEnd::Exited(2), "no such file\n");
        (rig, run)
    }

    fn found(commits: u32, dirty: u32, files: u32) -> Delivery {
        Delivery::Changes(Ok(ChangeSummary {
            commits,
            dirty,
            files,
        }))
    }

    #[test]
    fn a_command_that_stops_the_run_has_git_asked_what_the_folder_holds() {
        let (rig, _) = rig_checking_a_failed_command();
        assert_eq!(rig.run().phase(), Phase::CheckingFailedCommand(0));
        assert!(matches!(
            rig.host.calls.last(),
            Some(Call::CheckChanges(..))
        ));
        // Nothing was started or touched while it waits, and the phase is saved.
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::Spawn(_) | Call::DiscardWorktree(_)))
        );
        assert_eq!(
            rig.stored().in_flight.map(|run| run.phase),
            Some(Phase::CheckingFailedCommand(0))
        );
    }

    #[test]
    fn the_answer_about_a_failed_commands_folder_reaches_the_run_like_the_authors() {
        // Nothing changed: the worktree goes, as for a run with no changes, and the
        // run is still a failed one.
        let (mut rig, run) = rig_checking_a_failed_command();
        rig.deliver(found(0, 0, 0));
        assert!(rig.host.calls.contains(&Call::DiscardWorktree(worktree())));
        assert!(!rig.engine.is_running(rig.id()));
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(record.outcome, RunOutcome::Failed(FailReason::Command(0)));
        assert!(record.worktree_gone);
        assert_eq!(record.worktree, Some(worktree()));
        assert_eq!(record.commits, Some(0));
        // Only the command that failed ran.
        assert_eq!(record.steps.len(), 1);
        assert_eq!(record.steps[0].kind, StepKind::Command);
        assert_eq!(record.steps[0].command_end, Some(CommandEnd::Exited(2)));

        // Something changed: the worktree is kept for a person.
        let (mut rig, _) = rig_checking_a_failed_command();
        rig.deliver(found(0, 2, 2));
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Failed(FailReason::Command(0)));
        assert!(!record.worktree_gone);
        assert_eq!(record.worktree, Some(worktree()));
        assert_eq!(record.files_changed, Some(2));
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::Spawn(_) | Call::DiscardWorktree(_)))
        );

        // A commit counts as a change as well.
        let (mut rig, _) = rig_checking_a_failed_command();
        rig.deliver(found(1, 0, 1));
        assert!(!rig.record().worktree_gone);

        // Git could not say: in doubt, nothing is discarded.
        let (mut rig, _) = rig_checking_a_failed_command();
        rig.deliver(Delivery::Changes(Err("bad object".to_string())));
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Failed(FailReason::Command(0)));
        assert!(!record.worktree_gone);
        assert_eq!(record.detail.as_deref(), Some("bad object"));
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::DiscardWorktree(_)))
        );
    }

    #[test]
    fn an_answer_reported_twice_is_used_once() {
        let (mut rig, _) = rig_checking_a_failed_command();
        let ticket = rig.ticket();
        rig.deliver(found(0, 0, 0));
        let calls = rig.host.calls.len();
        let outcome = rig.record().outcome;
        rig.engine.deliver(&mut rig.host, ticket, found(0, 2, 2));
        assert_eq!(rig.host.calls.len(), calls);
        assert_eq!(rig.record().outcome, outcome);
        assert!(rig.record().worktree_gone);
    }

    #[test]
    fn stopping_while_git_is_asked_about_a_failed_command_interrupts_the_run() {
        let (mut rig, run) = rig_checking_a_failed_command();
        let ticket = rig.ticket();
        let calls = rig.host.calls.len();
        assert!(rig.stop());
        assert_eq!(rig.host.calls.len(), calls);
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(
            record.outcome,
            RunOutcome::Interrupted(InterruptReason::Stopped)
        );
        assert!(!record.worktree_gone);
        // The answer, late, finds no run.
        rig.engine.deliver(&mut rig.host, ticket, found(0, 0, 0));
        assert_eq!(rig.host.calls.len(), calls);
        assert!(!rig.record().worktree_gone);
    }

    #[test]
    fn a_failed_command_that_stops_an_in_place_run_has_no_worktree_to_discard() {
        let (mut rig, _) = {
            let mut rig = Rig::new(1);
            rig.workflow.isolation = Isolation::InPlace;
            rig.workflow.commands = vec![command_before(CommandSlot::Author, true)];
            let run = rig.start();
            rig.prepared();
            rig.command_done(0, CommandEnd::Exited(1), "");
            (rig, run)
        };
        rig.deliver(found(0, 0, 0));
        let record = rig.record();
        assert_eq!(record.outcome, RunOutcome::Failed(FailReason::Command(0)));
        assert_eq!(record.worktree, None);
        assert!(
            !rig.host
                .calls
                .iter()
                .any(|call| matches!(call, Call::DiscardWorktree(_) | Call::ClosePane(_)))
        );
    }

    #[test]
    fn a_failed_author_spawn_discards_the_worktree() {
        let mut rig = Rig::new(1);
        rig.host
            .spawns
            .push_back(Err("claude is not installed".to_string()));
        rig.start();
        rig.prepared();

        assert_eq!(rig.host.calls.len(), 4);
        assert_eq!(rig.host.calls[2], Call::DiscardWorktree(worktree()));
        assert_eq!(
            rig.host.calls[3],
            rig.finished(
                RunOutcome::Failed(FailReason::Spawn(StepKind::Author)),
                "claude is not installed",
                None
            )
        );
        let record = rig.record();
        assert_eq!(
            record.outcome,
            RunOutcome::Failed(FailReason::Spawn(StepKind::Author))
        );
        assert_eq!(record.detail.as_deref(), Some("claude is not installed"));
        assert!(record.worktree_gone);
        assert!(record.steps.is_empty());
    }

    #[test]
    fn a_failed_change_check_needs_attention() {
        let mut rig = Rig::new(1);
        rig.start();
        rig.prepared();
        rig.settle(pane(1));
        rig.deliver(Delivery::Changes(Err("bad object".to_string())));

        assert!(!rig.host.closed());
        assert_eq!(
            rig.host.calls.last(),
            Some(&rig.finished(
                RunOutcome::NeedsAttention(Attention::ChangeCheckFailed),
                "bad object",
                Some(pane(1))
            ))
        );
        let record = rig.record();
        assert_eq!(record.detail.as_deref(), Some("bad object"));
        assert_eq!(record.commits, None);
        assert_eq!(record.files_changed, None);
    }

    // --- watching a step ---

    #[test]
    fn a_blocked_step_is_announced_once() {
        let mut rig = Rig::new(1);
        rig.start();
        rig.prepared();
        let author = pane(1);
        let at_ms = rig.host.now_ms;
        let id = rig.id();
        let blocked = |kind, pane| Notice::Blocked {
            workflow: id,
            name: "Nightly".to_string(),
            kind,
            pane,
        };

        rig.host.samples.insert(author, asking(author, at_ms));
        for _ in 0..5 {
            rig.host.advance(1_000);
            rig.observe();
        }
        assert!(rig.run().blocked());
        assert_eq!(rig.host.notices(), vec![blocked(StepKind::Author, author)]);

        // Answered, then asking again in the same step.
        rig.host.samples.insert(author, working(author, at_ms));
        rig.host.advance(1_000);
        rig.observe();
        assert!(!rig.run().blocked());
        rig.host.samples.insert(author, asking(author, at_ms));
        rig.host.advance(1_000);
        rig.observe();
        assert!(rig.run().blocked());
        assert_eq!(rig.host.notices().len(), 1);

        // A later step is announced again.
        rig.settle(author);
        assert!(!rig.run().blocked());
        rig.changes_found();
        let reviewer = pane(2);
        let at_ms = rig.host.now_ms;
        rig.host.samples.insert(reviewer, asking(reviewer, at_ms));
        rig.host.advance(1_000);
        rig.observe();
        rig.host.advance(1_000);
        rig.observe();
        assert_eq!(
            rig.host.notices(),
            vec![
                blocked(StepKind::Author, author),
                blocked(
                    StepKind::Review {
                        step: 0,
                        attempt: 1
                    },
                    reviewer
                ),
            ]
        );
    }

    #[test]
    fn a_step_times_out_on_the_time_it_was_watched() {
        let mut rig = Rig::new(1);
        rig.workflow.step_timeout_minutes = 1;
        rig.start();
        rig.prepared();
        let author = pane(1);
        let at_ms = rig.host.now_ms;
        rig.host.samples.insert(author, working(author, at_ms));

        // The first sample counts nothing, the next 59 a second each.
        rig.observe();
        for second in 1..60 {
            rig.host.advance(1_000);
            rig.observe();
            assert_eq!(rig.run().watched_pane(), Some(author), "second {second}");
        }
        rig.host.advance(1_000);
        rig.observe();
        assert!(!rig.engine.is_running(rig.id()));
        let record = rig.record();
        assert_eq!(
            record.outcome,
            RunOutcome::NeedsAttention(Attention::Step {
                kind: StepKind::Author,
                end: TurnEnd::TimedOut
            })
        );
        assert_eq!(record.steps[0].end, Some(TurnEnd::TimedOut));
        assert_eq!(record.steps[0].finished_at, Some(T0 + 60));
        assert!(!rig.host.closed());
    }

    #[test]
    fn a_long_gap_between_samples_adds_only_five_seconds() {
        let mut rig = Rig::new(1);
        rig.workflow.step_timeout_minutes = 1;
        rig.start();
        rig.prepared();
        let author = pane(1);
        let at_ms = rig.host.now_ms;
        rig.host.samples.insert(author, working(author, at_ms));

        rig.observe();
        // The computer slept for an hour.
        rig.host.advance(3_600_000);
        rig.observe();
        assert_eq!(rig.run().watched_pane(), Some(author));
        // Five seconds are counted, so 54 more seconds leave it one short.
        for second in 1..55 {
            rig.host.advance(1_000);
            rig.observe();
            assert_eq!(rig.run().watched_pane(), Some(author), "second {second}");
        }
        rig.host.advance(1_000);
        rig.observe();
        assert!(!rig.engine.is_running(rig.id()));
        assert_eq!(
            rig.record().outcome,
            RunOutcome::NeedsAttention(Attention::Step {
                kind: StepKind::Author,
                end: TurnEnd::TimedOut
            })
        );
    }

    #[test]
    fn a_run_waiting_on_a_job_is_not_sampled() {
        let mut rig = Rig::new(1);
        rig.start();
        for _ in 0..3 {
            rig.host.advance(1_000);
            rig.observe();
        }
        assert!(rig.host.sampled.borrow().is_empty());
        assert_eq!(rig.host.calls.len(), 1);

        // Nor while its verdict is being read.
        rig.prepared();
        rig.settle(pane(1));
        rig.changes_found();
        rig.settle(pane(2));
        assert_eq!(
            rig.run().phase(),
            Phase::ReadingVerdict {
                step: 0,
                attempt: 1
            }
        );
        rig.host.sampled.borrow_mut().clear();
        let calls = rig.host.calls.len();
        for _ in 0..3 {
            rig.host.advance(1_000);
            rig.observe();
        }
        assert!(rig.host.sampled.borrow().is_empty());
        assert_eq!(rig.host.calls.len(), calls);
    }

    // --- stopping and late results ---

    #[test]
    fn stopping_records_an_interrupted_run_and_touches_nothing() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        rig.prepared();
        let calls = rig.host.calls.len();

        assert!(rig.stop());
        assert_eq!(rig.host.calls.len(), calls);
        assert!(!rig.engine.is_running(rig.id()));
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(
            record.outcome,
            RunOutcome::Interrupted(InterruptReason::Stopped)
        );
        assert_eq!(record.steps.len(), 1);
        assert_eq!(record.steps[0].end, None);
        assert_eq!(rig.stored().in_flight, None);
        assert!(!rig.stop());
    }

    #[test]
    fn a_result_for_another_run_changes_nothing() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        let id = rig.id();
        let calls = rig.host.calls.len();
        let stored = rig.stored();
        // In place: there is no worktree for a late result to leave behind.
        let workspace = Delivery::Prepared(Ok(workspace(false)));

        // An old run of this workflow, and a workflow with no run.
        for ticket in [
            Ticket {
                workflow: id,
                run: Uuid::from_u128(0xDEAD),
            },
            Ticket {
                workflow: Uuid::from_u128(0xBEEF),
                run,
            },
        ] {
            rig.engine.deliver(&mut rig.host, ticket, workspace.clone());
            assert_eq!(rig.run().phase(), Phase::Preparing);
            assert_eq!(rig.host.calls.len(), calls);
            assert_eq!(rig.stored(), stored);
        }

        // A result for something the run is not waiting on is no use either.
        rig.changes_found();
        rig.deliver(Delivery::FixSent(Ok(T0_MS)));
        assert_eq!(rig.run().phase(), Phase::Preparing);
        assert_eq!(rig.host.calls.len(), calls);
        assert_eq!(rig.stored(), stored);

        // And a result that arrives once the run is over.
        let ticket = rig.ticket();
        assert!(rig.stop());
        let calls = rig.host.calls.len();
        let stored = rig.stored();
        rig.engine.deliver(&mut rig.host, ticket, workspace);
        assert_eq!(rig.host.calls.len(), calls);
        assert_eq!(rig.stored(), stored);
        assert!(!rig.engine.is_running(id));
    }

    #[test]
    fn a_worktree_made_for_a_stopped_run_is_removed() {
        let mut rig = Rig::new(1);
        rig.start();
        let ticket = rig.ticket();
        // Stopped while the host was still making its worktree.
        assert!(rig.stop());
        let calls = rig.host.calls.len();
        rig.engine.deliver(
            &mut rig.host,
            ticket,
            Delivery::Prepared(Ok(workspace(true))),
        );
        // Nothing ran in it, so it goes; the run stays over.
        assert_eq!(rig.host.calls[calls..], [Call::DiscardWorktree(worktree())]);
        assert!(!rig.engine.is_running(rig.id()));
        // A failed prepare for a run that is over leaves nothing to remove.
        let calls = rig.host.calls.len();
        rig.engine.deliver(
            &mut rig.host,
            ticket,
            Delivery::Prepared(Err("no git".to_string())),
        );
        assert_eq!(rig.host.calls.len(), calls);
    }

    #[test]
    fn preparing_records_the_commit_the_run_started_from() {
        let mut rig = Rig::new(1);
        rig.start();
        assert_eq!(rig.stored().last_base_sha, None);
        rig.prepared();
        assert_eq!(rig.stored().last_base_sha.as_deref(), Some(BASE));
    }

    #[test]
    fn a_review_with_no_summary_adds_no_line_to_the_pull_request() {
        let mut rig = Rig::new(1);
        rig.workflow.on_pass = OnPass::DraftPr;
        rig.reach_review();
        rig.settle(pane(2));
        // Only the verdict line: there is nothing to summarise.
        rig.verdict(Verdict::Pass, "VERDICT: PASS\n");
        let body = rig
            .host
            .calls
            .iter()
            .find_map(|call| match call {
                Call::Publish(_, PublishStage::Commit, job) => Some(job.body.clone()),
                _ => None,
            })
            .expect("the commit stage was asked for");
        assert_eq!(body, prompts::pr_body(PROMPT, &[]));
    }

    // --- what is saved ---

    #[test]
    fn the_snapshot_follows_the_run() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(snapshot.run_id, run);
        assert_eq!(snapshot.trigger, RunTrigger::Manual);
        assert_eq!(snapshot.started_at, T0);
        assert_eq!(snapshot.heartbeat_at, T0);
        assert_eq!(snapshot.phase, Phase::Preparing);
        assert_eq!(snapshot.base_sha, None);
        assert_eq!(snapshot.worktree, None);
        assert!(snapshot.panes.is_empty());
        assert!(snapshot.steps.is_empty());

        rig.prepared();
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(snapshot.phase, Phase::Author);
        assert_eq!(snapshot.base_sha.as_deref(), Some(BASE));
        assert_eq!(snapshot.worktree, Some(worktree()));
        assert_eq!(snapshot.panes, vec![pane(1)]);
        assert_eq!(snapshot.steps.len(), 1);
        assert_eq!(snapshot.steps[0].end, None);

        rig.settle(pane(1));
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(snapshot.phase, Phase::CheckingChanges);
        assert_eq!(snapshot.heartbeat_at, T0 + 6);
        assert_eq!(snapshot.panes, vec![pane(1)]);
        assert_eq!(snapshot.steps[0].end, Some(TurnEnd::Settled));

        rig.changes_found();
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(
            snapshot.phase,
            Phase::Review {
                step: 0,
                attempt: 1
            }
        );
        assert_eq!(snapshot.panes, vec![pane(1), pane(2)]);
        assert_eq!(snapshot.steps.len(), 2);

        rig.settle(pane(2));
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(
            snapshot.phase,
            Phase::ReadingVerdict {
                step: 0,
                attempt: 1
            }
        );
        assert_eq!(snapshot.steps[1].end, Some(TurnEnd::Settled));

        rig.verdict(Verdict::Pass, PASS);
        let stored = rig.stored();
        assert_eq!(stored.in_flight, None);
        assert_eq!(stored.history.len(), 1);
    }

    #[test]
    fn the_snapshot_drops_a_review_pane_once_the_fix_is_sent() {
        let mut rig = Rig::new(1);
        rig.workflow.max_fix_rounds = 1;
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(snapshot.phase, Phase::Fixing { step: 0, round: 1 });
        assert_eq!(snapshot.panes, vec![pane(1), pane(2)]);
        assert_eq!(snapshot.steps[2].kind, StepKind::Fix { round: 1 });

        let now = rig.host.now_ms;
        rig.deliver(Delivery::FixSent(Ok(now)));
        let snapshot = rig.stored().in_flight.expect("in flight");
        assert_eq!(snapshot.panes, vec![pane(1)]);
    }

    #[test]
    fn dismissing_records_the_last_run_and_a_file_is_kept_while_it_runs() {
        let mut rig = Rig::new(0);
        let id = rig.id();
        let run = rig.start();
        let dir = rig.dir.0.clone();
        let behind_its_back = move |armed_at| {
            let store = WorkflowStore::at(dir.clone());
            let mut file = store.load_runs(id);
            file.armed_at = Some(armed_at);
            store.save_runs(&file).expect("saved");
        };

        // Another process changes the file; the engine keeps its own copy while
        // a run is in flight.
        behind_its_back(42);
        rig.engine.forget_file(id);
        assert_eq!(rig.engine.run_file(id).armed_at, None);

        rig.prepared();
        rig.settle(pane(1));
        rig.changes_found();
        assert!(!rig.engine.is_running(id));
        assert_eq!(rig.record().id, run);

        // Now it can be dropped and read again.
        behind_its_back(43);
        rig.engine.forget_file(id);
        assert_eq!(rig.engine.run_file(id).armed_at, Some(43));

        assert_eq!(rig.stored().dismissed, None);
        rig.engine.dismiss(id);
        assert_eq!(rig.stored().dismissed, Some(run));
        assert_eq!(rig.engine.run_file(id).dismissed, Some(run));

        // A workflow that never ran has nothing to dismiss and nothing is saved.
        let never = Uuid::from_u128(0x99);
        rig.engine.dismiss(never);
        assert_eq!(
            rig.engine.store().load_runs(never),
            WorkflowRunFile::new(never)
        );
        assert!(!rig.engine.store().run_file_path(never).exists());
    }

    // --- two runs at once ---

    #[test]
    fn two_workflows_do_not_see_each_others_events() {
        let mut rig = Rig::new(1);
        let a = rig.id();
        let mut other = rig.workflow.clone();
        other.id = Uuid::from_u128(0xB);
        other.name = "Docs".to_string();
        other.reviews.clear();
        let b = other.id;
        let all = [rig.workflow.clone(), other.clone()];

        let run_a = rig.start();
        let run_b = rig
            .engine
            .start(&mut rig.host, &other, &all, RunTrigger::Manual, false)
            .expect("the second run starts");
        let running: BTreeSet<Uuid> = rig.engine.running().map(|(id, _)| id).collect();
        assert_eq!(running, BTreeSet::from([a, b]));

        // Only A's job is done.
        rig.prepared();
        assert_eq!(rig.run().phase(), Phase::Author);
        assert_eq!(rig.engine.active(b).unwrap().phase(), Phase::Preparing);
        assert_eq!(rig.run().author_pane(), Some(pane(1)));

        // A's ticket with B's run is no ticket at all.
        let calls = rig.host.calls.len();
        let crossed = Ticket {
            workflow: a,
            run: run_b,
        };
        rig.engine.deliver(
            &mut rig.host,
            crossed,
            Delivery::Prepared(Ok(workspace(false))),
        );
        assert_eq!(rig.host.calls.len(), calls);

        let ticket_b = ticket_of(&rig.engine, b);
        assert_eq!(ticket_b.run, run_b);
        rig.engine.deliver(
            &mut rig.host,
            ticket_b,
            Delivery::Prepared(Ok(workspace(true))),
        );
        let author_b = rig.engine.active(b).unwrap().author_pane().expect("a pane");
        assert_eq!(author_b, pane(2));

        // B runs to its end while A is still at work.
        let at_ms = rig.host.now_ms;
        rig.host.samples.insert(pane(1), working(pane(1), at_ms));
        settle(&mut rig.engine, &mut rig.host, b, author_b);
        rig.engine.deliver(
            &mut rig.host,
            ticket_b,
            Delivery::Changes(Ok(ChangeSummary {
                commits: 1,
                dirty: 0,
                files: 1,
            })),
        );
        assert!(!rig.engine.is_running(b));
        assert!(rig.engine.is_running(a));
        assert_eq!(rig.run().phase(), Phase::Author);
        let store = rig.engine.store();
        assert_eq!(store.load_runs(b).history.len(), 1);
        assert_eq!(store.load_runs(b).in_flight, None);
        assert_eq!(store.load_runs(a).history.len(), 0);
        assert_eq!(
            store.load_runs(a).in_flight.map(|snapshot| snapshot.run_id),
            Some(run_a)
        );

        // Then A finishes, with its own review.
        rig.settle(pane(1));
        rig.changes_found();
        rig.settle(pane(3));
        rig.verdict(Verdict::Pass, PASS);
        assert!(!rig.engine.is_running(a));
        let store = rig.engine.store();
        assert_eq!(store.load_runs(a).history.len(), 1);
        assert_eq!(store.load_runs(a).history[0].outcome, RunOutcome::Passed);
        assert_eq!(store.load_runs(b).history.len(), 1);
        assert_eq!(
            store.load_runs(b).history[0].outcome,
            RunOutcome::Unreviewed
        );
        let finished: Vec<Uuid> = rig
            .host
            .notices()
            .into_iter()
            .filter_map(|notice| match notice {
                Notice::Finished { workflow, .. } => Some(workflow),
                Notice::Blocked { .. } | Notice::Backlog { .. } => None,
            })
            .collect();
        assert_eq!(finished, vec![b, a]);
    }

    // --- scheduling ---

    fn ten_minutes() -> WorkflowSchedule {
        WorkflowSchedule {
            trigger: Trigger::EveryMinutes { minutes: 10 },
            days: DayMask::EVERY_DAY,
        }
    }

    /// The main workflow, switched on to run every ten minutes, with the clock at
    /// 09:00 and its file saying it was armed twenty minutes earlier: it is due.
    fn due_rig() -> Rig {
        let mut rig = Rig::new(1);
        rig.workflow.enabled = true;
        rig.workflow.schedule = ten_minutes();
        rig.host.set_time(0, 9, 0);
        let id = rig.id();
        let armed = rig.now_secs() - 1_200;
        rig.edit_file(id, |file| file.arm(armed));
        rig
    }

    /// Like [`due_rig`], and the workflow only runs when the project has changed.
    /// Its last run started from `last_head`.
    fn changed_rig(last_head: Option<&str>) -> Rig {
        let mut rig = due_rig();
        rig.workflow.only_when_changed = true;
        let id = rig.id();
        let last_head = last_head.map(str::to_string);
        rig.edit_file(id, |file| file.last_base_sha = last_head);
        rig
    }

    /// Take the workflow's run, which has no review step, from its start to its end.
    fn finish_unreviewed(rig: &mut Rig, workflow: Uuid) {
        let ticket = ticket_of(&rig.engine, workflow);
        let prepared = Delivery::Prepared(Ok(workspace(true)));
        rig.engine.deliver(&mut rig.host, ticket, prepared);
        let author = rig
            .engine
            .active(workflow)
            .and_then(ActiveRun::author_pane)
            .expect("an author");
        settle(&mut rig.engine, &mut rig.host, workflow, author);
        let changes = Delivery::Changes(Ok(ChangeSummary {
            commits: 1,
            dirty: 0,
            files: 1,
        }));
        rig.engine.deliver(&mut rig.host, ticket, changes);
    }

    #[test]
    fn an_enabled_workflow_is_armed_on_its_first_tick_and_fires_one_interval_later() {
        let mut rig = Rig::new(1);
        rig.workflow.enabled = true;
        rig.workflow.schedule = ten_minutes();
        let id = rig.id();
        rig.host.set_time(0, 9, 0);
        let armed = rig.now_secs();
        rig.tick();
        assert_eq!(rig.stored().armed_at, Some(armed));
        assert!(rig.host.calls.is_empty());

        rig.host.set_time(0, 9, 9);
        rig.tick();
        assert!(rig.host.calls.is_empty());
        assert!(!rig.engine.is_running(id));

        rig.host.set_time(0, 9, 10);
        rig.tick();
        assert!(rig.engine.is_running(id));
        assert_eq!(rig.run().trigger(), RunTrigger::Schedule);
        assert_eq!(rig.stored().last_fired, Some(armed + 600));
        assert_eq!(rig.stored().last_skip, None);
    }

    #[test]
    fn a_disabled_workflow_is_not_armed_and_loses_an_earlier_arming() {
        let mut rig = Rig::new(1);
        rig.workflow.schedule = ten_minutes();
        let id = rig.id();
        rig.edit_file(id, |file| file.arm(5));
        rig.host.set_time(0, 9, 0);
        rig.tick();
        assert_eq!(rig.stored().armed_at, None);

        // Switched back on, it is armed at that tick, and stays armed.
        rig.workflow.enabled = true;
        rig.host.set_time(0, 9, 1);
        let armed = rig.now_secs();
        rig.tick();
        assert_eq!(rig.stored().armed_at, Some(armed));
        rig.host.set_time(0, 9, 2);
        rig.tick();
        assert_eq!(rig.stored().armed_at, Some(armed));

        // Switched off again, the arming goes.
        rig.workflow.enabled = false;
        rig.tick();
        assert_eq!(rig.stored().armed_at, None);
        assert!(rig.host.calls.is_empty());
    }

    #[test]
    fn a_time_of_day_schedule_fires_for_a_slot_after_the_arming_only() {
        let mut rig = Rig::new(1);
        rig.workflow.enabled = true;
        rig.workflow.schedule = WorkflowSchedule {
            trigger: Trigger::At {
                times: vec![
                    TimeOfDay { hour: 9, minute: 0 },
                    TimeOfDay {
                        hour: 13,
                        minute: 0,
                    },
                ],
            },
            days: DayMask::EVERY_DAY,
        };
        let id = rig.id();
        // Armed at 10:00: the 09:00 slot is behind it.
        rig.host.set_time(0, 10, 0);
        rig.tick();
        for (hour, minute) in [(10, 5), (12, 59)] {
            rig.host.set_time(0, hour, minute);
            rig.tick();
            assert!(!rig.engine.is_running(id), "{hour}:{minute}");
        }
        rig.host.set_time(0, 13, 0);
        rig.tick();
        assert!(rig.engine.is_running(id));
        assert_eq!(rig.run().trigger(), RunTrigger::Schedule);
    }

    #[test]
    fn a_workflow_whose_project_is_not_open_here_is_left_alone() {
        let mut rig = due_rig();
        let idle = rig.add_workflow("Idle");
        rig.other(idle).enabled = false;
        rig.edit_file(idle, |file| file.arm(5));
        rig.host.projects.clear();
        // A decision would show up as a skip.
        rig.engine.set_paused(true);
        let (before, idle_before) = (rig.stored(), rig.stored_of(idle));

        rig.tick();
        rig.tick();
        assert_eq!(rig.stored(), before);
        assert_eq!(rig.stored_of(idle), idle_before);
        assert!(rig.host.calls.is_empty());
        assert!(!rig.engine.is_running(rig.id()));
    }

    // --- pause, limits and skips ---

    #[test]
    fn a_due_slot_while_paused_is_skipped_and_used() {
        let mut rig = due_rig();
        let id = rig.id();
        let now = rig.now_secs();
        rig.engine.set_paused(true);
        rig.tick();
        let file = rig.stored();
        assert_eq!(
            file.last_skip,
            Some(SkipRecord {
                at: now,
                reason: SkipReason::Paused
            })
        );
        assert_eq!(file.last_fired, Some(now));
        assert!(rig.host.calls.is_empty());

        // Resumed before the next slot: the one that was used does not start.
        rig.engine.set_paused(false);
        rig.host.set_time(0, 9, 5);
        rig.tick();
        assert!(!rig.engine.is_running(id));
        assert!(rig.host.calls.is_empty());

        // The next slot is decided as usual.
        rig.host.set_time(0, 9, 10);
        rig.tick();
        assert!(rig.engine.is_running(id));
        assert_eq!(rig.stored().last_skip, None);
    }

    #[test]
    fn the_pause_is_written_through_the_store() {
        let mut rig = Rig::new(1);
        let other = rig.second_store();
        assert!(!rig.engine.paused());
        rig.engine.set_paused(true);
        assert!(rig.engine.paused());
        assert!(other.paused());
        rig.engine.set_paused(false);
        assert!(!rig.engine.paused());
        assert!(!other.paused());
    }

    #[test]
    fn a_pause_set_by_another_window_is_seen_on_the_next_tick() {
        let mut rig = Rig::new(1);
        let other = rig.second_store();
        other.set_paused(true).expect("paused");
        assert!(!rig.engine.paused());
        rig.tick();
        assert!(rig.engine.paused());
        other.set_paused(false).expect("resumed");
        rig.tick();
        assert!(!rig.engine.paused());
    }

    #[test]
    fn a_pause_set_before_the_workspace_opens_is_read_by_recover() {
        let mut rig = Rig::new(1);
        rig.second_store().set_paused(true).expect("paused");
        rig.recover();
        assert!(rig.engine.paused());
    }

    #[test]
    fn the_daily_limit_skips_the_slot() {
        let mut rig = due_rig();
        rig.workflow.max_runs_per_day = 1;
        let id = rig.id();
        let now = rig.now_secs();
        let clock = rig.host.now().clock;
        rig.edit_file(id, |file| file.note_run(clock, None));
        rig.tick();
        let file = rig.stored();
        assert_eq!(
            file.last_skip,
            Some(SkipRecord {
                at: now,
                reason: SkipReason::DailyLimit
            })
        );
        assert_eq!(file.last_fired, Some(now));
        assert!(rig.host.calls.is_empty());
        assert!(!rig.engine.is_running(id));
    }

    #[test]
    fn a_full_backlog_skips_the_slot() {
        let mut rig = due_rig();
        let id = rig.id();
        let now = rig.now_secs();
        rig.host.worktrees.insert(worktree().id);
        rig.edit_file(id, |file| {
            for n in 0..MAX_KEPT_WORKTREES {
                let mut record = blank_record(Uuid::from_u128(n as u128 + 1));
                record.worktree = Some(worktree());
                file.push_record(record);
            }
        });
        rig.tick();
        let file = rig.stored();
        assert_eq!(
            file.last_skip,
            Some(SkipRecord {
                at: now,
                reason: SkipReason::Backlog
            })
        );
        assert_eq!(file.last_fired, Some(now));
        let told = Notice::Backlog {
            workflow: id,
            name: rig.workflow.name.clone(),
        };
        assert_eq!(rig.host.calls, vec![Call::Notify(told)]);
    }

    #[test]
    fn a_full_backlog_is_told_once_until_a_run_starts() {
        let mut rig = due_rig();
        // The reason the slot at that minute was skipped for, and how often it was told.
        let slot = |rig: &mut Rig, minute| {
            rig.host.set_time(0, 9, minute);
            rig.tick();
            let told = |notice: &Notice| matches!(notice, Notice::Backlog { .. });
            let told = rig.host.notices().into_iter().filter(told).count();
            (rig.stored().last_skip.map(|skip| skip.reason), told)
        };
        let backlog = Some(SkipReason::Backlog);
        rig.fill_backlog();
        assert_eq!(slot(&mut rig, 0), (backlog, 1));
        assert_eq!(slot(&mut rig, 10), (backlog, 1));
        // Another reason in between isn't a run.
        rig.engine.set_paused(true);
        assert_eq!(slot(&mut rig, 20), (Some(SkipReason::Paused), 1));
        rig.engine.set_paused(false);
        assert_eq!(slot(&mut rig, 30), (backlog, 1));

        rig.host.worktrees.clear();
        assert_eq!(slot(&mut rig, 40), (None, 1));
        assert!(rig.stop(), "a run had started");
        rig.fill_backlog();
        assert_eq!(slot(&mut rig, 50), (backlog, 2));
    }

    /// Another program can hold the run file, or the disk can be full. Then each tick finds
    /// the old file and skips the same slot again.
    #[cfg(windows)]
    #[test]
    fn a_full_backlog_is_told_once_it_is_saved() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;

        let mut rig = due_rig();
        rig.fill_backlog();
        let file = rig.engine.store().run_file_path(rig.id());
        let mut held = std::fs::OpenOptions::new();
        let held = held
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(file)
            .unwrap();
        for _ in 0..2 {
            rig.tick();
            assert_eq!(rig.stored().last_skip, None, "the file isn't held");
            assert!(
                rig.host.notices().is_empty(),
                "it would come with every tick"
            );
        }
        drop(held);
        // What somebody does in between saves the file as the engine has it.
        rig.engine.dismiss(rig.id());
        assert!(rig.stored().dismissed.is_some());
        for _ in 0..2 {
            rig.tick();
            assert_eq!(rig.host.notices().len(), 1);
        }
    }

    /// The tick looks at the clock just before midnight. Any later look is after it.
    #[test]
    fn a_slot_skipped_just_before_midnight_leaves_the_one_at_midnight() {
        let mut rig = due_rig();
        let id = rig.id();
        rig.workflow.max_runs_per_day = 1;
        let at = |hour| TimeOfDay { hour, minute: 0 };
        rig.workflow.schedule.trigger = Trigger::At {
            times: vec![at(0), at(23)],
        };
        let clock = rig.host.now().clock;
        rig.edit_file(id, |file| file.note_run(clock, None));
        rig.host.set_time(0, 23, 59);
        rig.host.looks.set(0);
        rig.host.per_look_ms = 60_000;
        rig.tick();
        let skipped = rig.stored().last_skip.map(|skip| skip.reason);
        assert_eq!(skipped, Some(SkipReason::DailyLimit));

        rig.host.per_look_ms = 0;
        rig.host.set_time(1, 0, 1);
        rig.tick();
        assert!(rig.engine.is_running(id), "it used up the slot at midnight");
    }

    #[test]
    fn an_in_place_workflow_stays_due_while_its_project_is_busy() {
        let mut rig = Rig::new(1);
        rig.workflow.isolation = Isolation::InPlace;
        let docs = rig.add_workflow("Docs");
        {
            let workflow = rig.other(docs);
            workflow.enabled = true;
            workflow.schedule = ten_minutes();
        }
        rig.host.set_time(0, 9, 0);
        let armed = rig.now_secs() - 1_200;
        rig.edit_file(docs, |file| file.arm(armed));
        // Nightly is running in place on the same project.
        rig.start();
        let before = rig.stored_of(docs);

        rig.tick();
        assert!(!rig.engine.is_running(docs));
        assert_eq!(rig.stored_of(docs), before);

        // The first tick after it ends starts Docs, which was never skipped.
        assert!(rig.stop());
        rig.tick();
        assert!(rig.engine.is_running(docs));
        assert_eq!(
            rig.engine.active(docs).map(ActiveRun::trigger),
            Some(RunTrigger::Schedule)
        );
    }

    #[test]
    fn a_due_run_refused_after_its_head_check_records_why() {
        // Docs runs in place and only when the project changed.
        let mut rig = Rig::new(1);
        rig.workflow.isolation = Isolation::InPlace;
        let docs = rig.add_workflow("Docs");
        {
            let workflow = rig.other(docs);
            workflow.enabled = true;
            workflow.schedule = ten_minutes();
            workflow.isolation = Isolation::InPlace;
            workflow.only_when_changed = true;
        }
        rig.host.set_time(0, 9, 0);
        let armed = rig.now_secs() - 1_200;
        rig.edit_file(docs, |file| file.arm(armed));
        rig.tick();
        assert!(rig.engine.awaiting_head(docs));
        let token = rig.head_token();

        // While the head is being read, Nightly starts in place on the project.
        rig.start();
        let now = rig.now_secs();
        rig.head_checked(docs, token, Ok("bbb"));
        assert!(!rig.engine.is_running(docs));
        assert!(!rig.engine.awaiting_head(docs));
        assert_eq!(
            rig.stored_of(docs).last_skip,
            Some(SkipRecord {
                at: now,
                reason: SkipReason::Busy
            })
        );
    }

    #[test]
    fn a_due_workflow_that_cannot_run_uses_its_slot() {
        // It only runs on change, so a head check would be the first thing asked.
        let mut rig = changed_rig(None);
        let id = rig.id();
        let now = rig.now_secs();
        let codex = rig.codex.id;
        rig.host.presets.retain(|preset| preset.id != codex);
        rig.tick();
        assert!(rig.host.calls.is_empty());
        assert!(!rig.engine.awaiting_head(id));
        assert!(!rig.engine.is_running(id));
        assert_eq!(rig.stored().last_fired, Some(now));

        // With the preset back, the next slot is decided as usual.
        rig.host.presets.push(rig.codex.clone());
        rig.host.set_time(0, 9, 5);
        rig.tick();
        assert!(rig.host.calls.is_empty());
        rig.host.set_time(0, 9, 10);
        rig.tick();
        assert!(rig.engine.awaiting_head(id));
    }

    #[test]
    fn a_due_workflow_on_a_remote_project_uses_its_slot() {
        let mut rig = due_rig();
        let now = rig.now_secs();
        rig.host.projects.insert(
            PROJECT,
            ProjectFacts {
                root: root(),
                local: false,
            },
        );
        rig.tick();
        assert!(rig.host.calls.is_empty());
        assert!(!rig.engine.is_running(rig.id()));
        assert_eq!(rig.stored().last_fired, Some(now));
    }

    // --- chains ---

    /// Nightly (the main workflow) and Docs, which runs after it per `when` and
    /// has no review step. Both are saved, and a first tick at 09:00 arms Docs.
    fn chained(when: ChainWhen) -> (Rig, Uuid) {
        let mut rig = Rig::new(1);
        let nightly = rig.id();
        let docs = rig.add_workflow("Docs");
        {
            let workflow = rig.other(docs);
            workflow.enabled = true;
            workflow.reviews.clear();
            workflow.after = Some(ChainTrigger {
                workflow_id: nightly,
                when,
            });
        }
        rig.host.set_time(0, 9, 0);
        rig.tick();
        assert_eq!(rig.stored_of(docs).armed_at, Some(rig.now_secs()));
        (rig, docs)
    }

    #[test]
    fn a_chained_workflow_starts_once_when_its_upstream_passes() {
        let (mut rig, docs) = chained(ChainWhen::Finished);
        rig.host.set_time(0, 9, 5);
        let nightly = rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);
        assert_eq!(rig.record().outcome, RunOutcome::Passed);

        rig.host.advance(1_000);
        rig.tick();
        assert!(rig.engine.is_running(docs));
        assert_eq!(
            rig.engine.active(docs).map(ActiveRun::trigger),
            Some(RunTrigger::Chain)
        );
        assert_eq!(rig.stored_of(docs).last_chain_run, Some(nightly));

        // Not again while it runs, nor once it is over.
        rig.tick();
        assert_eq!(rig.prepares(docs), 1);
        finish_unreviewed(&mut rig, docs);
        assert!(!rig.engine.is_running(docs));
        rig.host.advance(60_000);
        rig.tick();
        assert_eq!(rig.prepares(docs), 1);
        assert!(!rig.engine.is_running(docs));
    }

    #[test]
    fn a_workflow_chained_on_a_pass_does_not_follow_a_request_for_changes() {
        let (mut rig, docs) = chained(ChainWhen::Passed);
        rig.host.set_time(0, 9, 5);
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Changes, CHANGES);
        assert_eq!(rig.record().outcome, RunOutcome::ChangesRequested);

        rig.host.advance(1_000);
        rig.tick();
        rig.tick();
        assert!(!rig.engine.is_running(docs));
        assert_eq!(rig.prepares(docs), 0);
        assert_eq!(rig.stored_of(docs).last_skip, None);
        assert_eq!(rig.stored_of(docs).last_chain_run, None);
    }

    #[test]
    fn a_run_that_ended_before_the_chained_workflow_was_armed_does_not_start_it() {
        let mut rig = Rig::new(1);
        let nightly = rig.id();
        let docs = rig.add_workflow("Docs");
        {
            let workflow = rig.other(docs);
            workflow.enabled = true;
            workflow.reviews.clear();
            workflow.after = Some(ChainTrigger {
                workflow_id: nightly,
                when: ChainWhen::Finished,
            });
        }
        rig.host.set_time(0, 9, 0);
        rig.reach_review();
        rig.settle(pane(2));
        rig.verdict(Verdict::Pass, PASS);

        // Docs is armed a minute later.
        rig.host.advance(60_000);
        rig.tick();
        rig.tick();
        assert!(rig.stored_of(docs).armed_at.is_some());
        assert!(!rig.engine.is_running(docs));
        assert_eq!(rig.prepares(docs), 0);
    }

    #[test]
    fn an_upstream_file_written_by_another_window_is_seen_on_the_next_tick() {
        let mut rig = Rig::new(1);
        let nightly = rig.id();
        let docs = rig.add_workflow("Docs");
        {
            let workflow = rig.other(docs);
            workflow.enabled = true;
            workflow.reviews.clear();
            workflow.after = Some(ChainTrigger {
                workflow_id: nightly,
                when: ChainWhen::Finished,
            });
        }
        // Nightly's project is open in another window, not here.
        rig.workflow.project_id = Uuid::from_u128(0xD);
        rig.host.set_time(0, 9, 0);
        rig.tick();
        assert!(rig.stored_of(docs).armed_at.is_some());
        assert!(!rig.engine.is_running(docs));

        // The other window runs Nightly to its end.
        let mut record = blank_record(Uuid::from_u128(0xA1));
        record.outcome = RunOutcome::Passed;
        record.finished_at = rig.now_secs() + 60;
        rig.edit_file(nightly, |file| file.push_record(record));
        rig.host.set_time(0, 9, 2);
        rig.tick();
        assert!(rig.engine.is_running(docs));
        assert_eq!(
            rig.stored_of(docs).last_chain_run,
            Some(Uuid::from_u128(0xA1))
        );
    }

    // --- only when changed ---

    #[test]
    fn a_workflow_that_only_runs_on_change_asks_for_the_head_first() {
        let mut rig = changed_rig(Some("aaa"));
        let id = rig.id();
        let now = rig.now_secs();
        rig.tick();
        let token = rig.head_token();
        assert_eq!(rig.host.calls, vec![Call::CheckHead(id, token, root())]);
        assert!(rig.engine.awaiting_head(id));
        assert!(!rig.engine.is_running(id));
        assert_eq!(rig.stored().last_fired, Some(now));

        // Later ticks ask nothing more while it waits.
        rig.tick();
        rig.host.advance(60_000);
        rig.tick();
        assert_eq!(rig.host.calls.len(), 1);
        assert!(rig.engine.awaiting_head(id));
    }

    #[test]
    fn a_head_check_that_is_never_answered_starts_the_run() {
        let mut rig = changed_rig(Some("aaa"));
        let id = rig.id();
        rig.tick();
        let token = rig.head_token();
        rig.host
            .advance(HEAD_CHECK_MAX_AGE_SECS as i64 * 1_000 - 1_000);
        rig.tick();
        assert!(rig.engine.awaiting_head(id));
        assert_eq!(rig.prepares(id), 0);

        rig.host.advance(1_000);
        rig.tick();
        assert!(!rig.engine.awaiting_head(id));
        assert_eq!(rig.prepares(id), 1);
        assert_eq!(rig.run().trigger(), RunTrigger::Schedule);
        // The answer, when it does come, is for a check nobody waits on.
        let calls = rig.host.calls.len();
        rig.head_checked(id, token, Ok("aaa"));
        assert_eq!(rig.host.calls.len(), calls);
        assert!(rig.engine.is_running(id));
    }

    #[test]
    fn panes_of_a_run_in_flight_are_the_engines() {
        let mut rig = Rig::new(1);
        rig.reach_review();
        assert!(rig.engine.owns_pane(pane(1)));
        assert!(rig.engine.owns_pane(pane(2)));
        assert_eq!(rig.run().review_pane(), Some(pane(2)));
        assert_eq!(rig.run().workflow().name, "Nightly");
        assert!(!rig.engine.owns_pane(pane(3)));
        assert!(rig.stop());
        assert!(!rig.engine.owns_pane(pane(1)));
    }

    #[test]
    fn a_head_that_has_not_moved_skips_the_run() {
        let mut rig = changed_rig(Some("aaa"));
        let id = rig.id();
        let now = rig.now_secs();
        rig.tick();
        let token = rig.head_token();
        rig.head_checked(id, token, Ok("aaa"));

        assert!(!rig.engine.awaiting_head(id));
        assert!(!rig.engine.is_running(id));
        assert_eq!(rig.host.calls.len(), 1);
        assert_eq!(
            rig.stored().last_skip,
            Some(SkipRecord {
                at: now,
                reason: SkipReason::Unchanged
            })
        );
        // The slot stays used.
        rig.host.set_time(0, 9, 5);
        rig.tick();
        assert_eq!(rig.host.calls.len(), 1);
    }

    #[test]
    fn a_head_that_moved_starts_the_run() {
        let mut rig = changed_rig(Some("aaa"));
        let id = rig.id();
        rig.tick();
        let token = rig.head_token();
        rig.head_checked(id, token, Ok("bbb"));

        assert!(!rig.engine.awaiting_head(id));
        assert!(rig.engine.is_running(id));
        assert_eq!(rig.run().trigger(), RunTrigger::Schedule);
        assert_eq!(rig.prepares(id), 1);
        assert_eq!(rig.stored().last_skip, None);
    }

    #[test]
    fn a_failed_head_check_starts_the_run() {
        let mut rig = changed_rig(Some("aaa"));
        let id = rig.id();
        rig.tick();
        let token = rig.head_token();
        rig.head_checked(id, token, Err("git could not run"));
        assert!(rig.engine.is_running(id));
        assert_eq!(rig.run().trigger(), RunTrigger::Schedule);
    }

    #[test]
    fn a_first_run_has_no_head_to_compare_with() {
        let mut rig = changed_rig(None);
        let id = rig.id();
        rig.tick();
        let token = rig.head_token();
        rig.head_checked(id, token, Ok("aaa"));
        assert!(rig.engine.is_running(id));
    }

    #[test]
    fn an_answer_that_is_not_awaited_is_ignored() {
        let mut rig = changed_rig(Some("aaa"));
        let id = rig.id();
        rig.tick();
        let token = rig.head_token();

        rig.head_checked(id, Uuid::new_v4(), Ok("bbb"));
        rig.head_checked(Uuid::from_u128(0x99), token, Ok("bbb"));
        assert!(rig.engine.awaiting_head(id));
        assert!(!rig.engine.is_running(id));
        assert_eq!(rig.host.calls.len(), 1);

        // The right answer still counts, once.
        rig.head_checked(id, token, Ok("bbb"));
        assert!(rig.engine.is_running(id));
        rig.head_checked(id, token, Ok("ccc"));
        assert_eq!(rig.prepares(id), 1);
    }

    #[test]
    fn a_manual_start_during_the_head_check_is_refused() {
        let mut rig = changed_rig(Some("aaa"));
        rig.tick();
        assert_eq!(
            rig.try_start(RunTrigger::Manual, false),
            Err(StartRefusal::Skip(SkipReason::Running))
        );
        assert_eq!(rig.host.calls.len(), 1);
    }

    // --- requests ---

    fn run_request(workflow: Uuid, trigger: RunTrigger) -> RunRequest {
        RunRequest::Run { workflow, trigger }
    }

    #[test]
    fn a_queued_run_request_starts_the_workflow_and_is_removed() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let store = rig.engine.store();
        store
            .enqueue_request(&run_request(id, RunTrigger::Control))
            .expect("queued");
        rig.tick();
        assert!(rig.engine.is_running(id));
        assert_eq!(rig.run().trigger(), RunTrigger::Control);
        assert!(rig.engine.store().pending_requests().is_empty());
    }

    #[test]
    fn a_refused_request_is_removed_too() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let run = rig.start();
        rig.engine
            .store()
            .enqueue_request(&run_request(id, RunTrigger::Manual))
            .expect("queued");
        rig.tick();
        assert!(rig.engine.store().pending_requests().is_empty());
        assert_eq!(rig.prepares(id), 1);
        assert_eq!(rig.run().run_id(), run);
    }

    #[test]
    fn a_stop_request_stops_the_run() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let run = rig.start();
        rig.engine
            .store()
            .enqueue_request(&RunRequest::Stop { workflow: id })
            .expect("queued");
        rig.tick();
        assert!(!rig.engine.is_running(id));
        assert!(rig.engine.store().pending_requests().is_empty());
        let record = rig.record();
        assert_eq!(record.id, run);
        assert_eq!(
            record.outcome,
            RunOutcome::Interrupted(InterruptReason::Stopped)
        );
    }

    #[test]
    fn requests_are_answered_oldest_first() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let store = rig.engine.store();
        store
            .enqueue_request(&run_request(id, RunTrigger::Control))
            .expect("queued");
        std::thread::sleep(Duration::from_millis(2));
        store
            .enqueue_request(&RunRequest::Stop { workflow: id })
            .expect("queued");
        rig.tick();
        // It started, then it was stopped.
        assert_eq!(rig.prepares(id), 1);
        assert!(!rig.engine.is_running(id));
        assert_eq!(
            rig.record().outcome,
            RunOutcome::Interrupted(InterruptReason::Stopped)
        );
    }

    #[test]
    fn requests_for_other_windows_are_left_in_place() {
        let mut rig = Rig::new(1);
        let away = rig.add_workflow("Away");
        rig.other(away).project_id = Uuid::from_u128(0xD);
        let unknown = Uuid::from_u128(0xFFFF);
        for workflow in [away, unknown] {
            rig.engine
                .store()
                .enqueue_request(&run_request(workflow, RunTrigger::Control))
                .expect("queued");
        }
        rig.tick();
        let left: BTreeSet<Uuid> = rig
            .engine
            .store()
            .pending_requests()
            .iter()
            .map(|(_, request)| request.workflow())
            .collect();
        assert_eq!(left, BTreeSet::from([away, unknown]));
        assert!(rig.host.calls.is_empty());
    }

    #[test]
    fn a_stale_request_is_dropped_unhandled() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let dir = rig.engine.store().root().join("requests");
        std::fs::create_dir_all(&dir).expect("a folder");
        let old = dir.join(format!("{:032}-{}.json", 1u128, Uuid::new_v4().simple()));
        let body = serde_json::to_vec(&run_request(id, RunTrigger::Control)).expect("json");
        std::fs::write(&old, body).expect("a request");

        rig.tick();
        assert!(!old.exists());
        assert!(!rig.engine.is_running(id));
        assert!(rig.host.calls.is_empty());

        // A fresh one is not dropped.
        rig.engine
            .store()
            .enqueue_request(&run_request(id, RunTrigger::Control))
            .expect("queued");
        rig.tick();
        assert!(rig.engine.is_running(id));
    }

    // --- upkeep ---

    #[test]
    fn a_tick_moves_the_heartbeat_of_a_run_in_flight() {
        let mut rig = Rig::new(1);
        rig.host.set_time(0, 9, 0);
        let started = rig.now_secs();
        rig.start();
        let heartbeat = |rig: &Rig| rig.stored().in_flight.expect("in flight").heartbeat_at;
        assert_eq!(heartbeat(&rig), started);
        rig.host.advance(30_000);
        rig.tick();
        assert_eq!(heartbeat(&rig), started + 30);
        rig.host.advance(30_000);
        rig.tick();
        assert_eq!(heartbeat(&rig), started + 60);
    }

    #[test]
    fn a_worktree_that_is_gone_is_marked_and_saved_once() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let worktree_of = |n: u128| RunWorktree {
            id: Uuid::from_u128(0x70 + n),
            path: PathBuf::from(format!("/worktrees/{n}")),
            branch: format!("workflow/{n}"),
        };
        rig.host.worktrees.insert(worktree_of(1).id);
        rig.edit_file(id, |file| {
            // Kept, lost, never had one, and lost long ago.
            for (n, worktree, gone) in [
                (1, Some(worktree_of(1)), false),
                (2, Some(worktree_of(2)), false),
                (3, None, false),
                (4, Some(worktree_of(4)), true),
            ] {
                let mut record = blank_record(Uuid::from_u128(n));
                record.worktree = worktree;
                record.worktree_gone = gone;
                file.push_record(record);
            }
        });
        let stamp = rig.second_store().stamp();
        rig.tick();
        let gone: Vec<bool> = rig
            .stored()
            .history
            .iter()
            .map(|record| record.worktree_gone)
            .collect();
        assert_eq!(gone, vec![false, true, false, true]);
        let saved = rig.second_store().stamp();
        assert_ne!(saved, stamp);

        // Nothing left to mark, so nothing is saved.
        rig.tick();
        assert_eq!(rig.second_store().stamp(), saved);
    }

    #[test]
    fn a_tick_rereads_a_file_with_no_run_and_keeps_one_that_has_a_run() {
        let mut rig = Rig::new(1);
        let running = rig.id();
        let idle = Uuid::from_u128(0x1D1E);
        rig.start();
        assert_eq!(rig.engine.run_file(idle).armed_at, None);
        rig.edit_file(running, |file| file.arm(77));
        rig.edit_file(idle, |file| file.arm(78));
        assert_eq!(rig.engine.run_file(idle).armed_at, None);

        rig.tick();
        assert_eq!(rig.engine.run_file(idle).armed_at, Some(78));
        assert_eq!(rig.engine.run_file(running).armed_at, None);
    }

    // --- recovery and quitting ---

    fn crashed_snapshot() -> RunSnapshot {
        RunSnapshot {
            run_id: Uuid::from_u128(0x51),
            trigger: RunTrigger::Schedule,
            started_at: 1_000,
            heartbeat_at: 1_090,
            phase: Phase::Author,
            base_sha: Some(BASE.to_string()),
            worktree: Some(worktree()),
            panes: vec![pane(1)],
            steps: vec![StepRecord {
                kind: StepKind::Author,
                preset_name: "Claude".to_string(),
                model: Some("opus".to_string()),
                started_at: 1_000,
                finished_at: None,
                end: None,
                verdict: None,
                command_name: String::new(),
                command_end: None,
                command_output: String::new(),
            }],
        }
    }

    #[test]
    fn recovering_reads_the_run_file_fresh() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        // Cached while nothing was in flight.
        assert_eq!(rig.engine.run_file(id).in_flight, None);
        // Another process leaves a run behind, as a crash would.
        rig.edit_file(id, |file| file.in_flight = Some(crashed_snapshot()));
        rig.recover();
        let stored = rig.stored();
        assert_eq!(stored.in_flight, None);
        assert_eq!(
            stored.history.last().map(|record| record.outcome),
            Some(RunOutcome::Interrupted(InterruptReason::Crashed))
        );
    }

    #[test]
    fn recovering_records_a_crashed_run_and_touches_no_pane() {
        let mut rig = Rig::new(1);
        let id = rig.id();
        let away = rig.add_workflow("Away");
        rig.other(away).project_id = Uuid::from_u128(0xD);
        rig.edit_file(id, |file| file.in_flight = Some(crashed_snapshot()));
        rig.edit_file(away, |file| file.in_flight = Some(crashed_snapshot()));

        rig.recover();
        let snapshot = crashed_snapshot();
        let file = rig.stored();
        assert_eq!(file.in_flight, None);
        assert_eq!(
            file.history,
            vec![RunRecord {
                id: snapshot.run_id,
                trigger: RunTrigger::Schedule,
                started_at: 1_000,
                finished_at: 1_090,
                outcome: RunOutcome::Interrupted(InterruptReason::Crashed),
                base_sha: Some(BASE.to_string()),
                worktree: Some(worktree()),
                worktree_gone: false,
                commits: None,
                files_changed: None,
                fix_rounds: 0,
                steps: snapshot.steps.clone(),
                summary: String::new(),
                detail: None,
                pr_url: None,
                publish_error: None,
                task_id: None,
            }]
        );
        assert!(rig.host.calls.is_empty());

        // Once is enough.
        rig.recover();
        assert_eq!(rig.stored().history.len(), 1);

        // A workflow of another window's workspace is not ours to settle.
        assert_eq!(rig.stored_of(away).in_flight, Some(snapshot));
        assert!(rig.stored_of(away).history.is_empty());
    }

    #[test]
    fn recovering_leaves_a_run_this_engine_is_driving() {
        let mut rig = Rig::new(1);
        let run = rig.start();
        rig.recover();
        assert!(rig.engine.is_running(rig.id()));
        assert!(rig.stored().history.is_empty());
        assert_eq!(
            rig.stored().in_flight.map(|snapshot| snapshot.run_id),
            Some(run)
        );
    }

    #[test]
    fn interrupting_everything_records_each_run_and_forgets_the_head_checks() {
        let mut rig = Rig::new(1);
        let nightly = rig.id();
        let docs = rig.add_workflow("Docs");
        let sync = rig.add_workflow("Sync");
        {
            let workflow = rig.other(sync);
            workflow.enabled = true;
            workflow.schedule = ten_minutes();
            workflow.only_when_changed = true;
        }
        rig.host.set_time(0, 9, 0);
        let armed = rig.now_secs() - 1_200;
        rig.edit_file(sync, |file| file.arm(armed));

        let nightly_run = rig.start();
        rig.prepared();
        let workflow = rig.other(docs).clone();
        let all = rig.all();
        let docs_run = rig
            .engine
            .start(&mut rig.host, &workflow, &all, RunTrigger::Manual, false)
            .expect("the second run starts");
        rig.tick();
        let token = rig.head_token();
        assert!(rig.engine.awaiting_head(sync));

        let calls = rig.host.calls.len();
        rig.engine
            .interrupt_all(&mut rig.host, InterruptReason::Quit);
        // No pane is closed, no worktree touched, no one told.
        assert_eq!(rig.host.calls.len(), calls);
        for (workflow, run) in [(nightly, nightly_run), (docs, docs_run)] {
            assert!(!rig.engine.is_running(workflow));
            let file = rig.stored_of(workflow);
            assert_eq!(file.in_flight, None);
            assert_eq!(file.history.len(), 1);
            assert_eq!(file.history[0].id, run);
            assert_eq!(
                file.history[0].outcome,
                RunOutcome::Interrupted(InterruptReason::Quit)
            );
        }

        // The head check is forgotten, so its answer starts nothing.
        assert!(!rig.engine.awaiting_head(sync));
        rig.head_checked(sync, token, Ok("new"));
        assert!(!rig.engine.is_running(sync));
        assert_eq!(rig.host.calls.len(), calls);
    }
}
