//! The app's side of workflows: the [`Host`] the workflow engine acts through,
//! and the calls the app's timers and its workspace and quit paths make into the
//! engine.
//!
//! The engine lives inside [`MuxelApp`], so it is taken out for the length of
//! each call ([`MuxelApp::with_workflow_engine`]) and the host borrows the app
//! beside it. Work that must not block the UI thread (git, `gh`) runs on the
//! background executor, and what it finds is queued in `workflow_inbox`. Results
//! are applied only from [`MuxelApp::observe_workflows`], once a second, where
//! there is a window to act in.
//!
//! A step's pane is started as a `muxel ctl new --prompt` task is, so its first
//! prompt goes in through the same verified startup path, and never into a
//! shell. It opens without taking focus, and without tmux. The one other thing
//! a run types is its fix instruction, which has a sender of its own
//! (`send_fix`) that refuses anything but an idle agent whose composer is
//! showing and empty; none of it goes through the `muxel ctl` typing path.

use super::control_api::{ControlTurn, SUBMIT_DELAY_MS, catch_up};
use super::pending_input::PendingKind;
use super::workflows_labels::start_refusal_label;
use super::*;
use crate::editor::{DiskStamp, disk_stamp};
use crate::workflow_command::{self, CommandJob, CommandResult};
use crate::workflow_engine::{
    ChangeSummary, Delivery, Engine, Host, Notice, Now, PaneSample, PrepareJob, ProjectFacts,
    PublishJob, RunWorkspace, StartRefusal, StepSpawn, Ticket, VerdictJob,
};
use crate::workflow_git::{self, RunBase};
use muxel_cloud::store::TaskHome;
use muxel_core::cloud::tasks::Task;
use muxel_core::control::{AgentState, StartupBlockerKind, StartupFailure, StartupTurnState};
use muxel_core::library::{SharedWorkflowState, SharedWorkflowStatus};
use muxel_core::workflow::run::{
    DeliveryFailure, InterruptReason, PublishStage, RunOutcome, RunWorktree, SkipReason,
};
use muxel_core::workflow::step::{DeliveryFact, PaneFact};
use muxel_core::workflow::verdict::{Verdict, verdict_from_reply, verdict_from_report};
use muxel_core::workflow::{Isolation, LocalClock, Workflow};
use muxel_terminal::InputBox;
use std::sync::atomic::AtomicBool;

/// How long making a run's worktree may take, in seconds.
const WORKTREE_SECS: u64 = 120;
/// How long reading a commit, or readying an in-place run, may take.
const HEAD_SECS: u64 = 30;
/// How long counting what a run changed may take.
const CHANGES_SECS: u64 = 60;
/// How long committing, or pushing, may take.
const COMMIT_SECS: u64 = 300;
const PUSH_SECS: u64 = 300;
/// How long checking that `gh` is signed in may take.
const GH_SECS: u64 = 30;
/// How long opening the pull request may take.
const PULL_REQUEST_SECS: u64 = 120;
/// The most of a review's report file that is read, in bytes.
const REPORT_MAX_BYTES: u64 = 1 << 20;

/// Where this window's workflow lists stand against `config.toml`'s: the user's
/// own workflows, and the team workflows the member has switched on
/// (`LibraryHub::shared_workflows`, saved as `shared_workflows`). Each window is
/// its own process with its own copy of both, so one that has not looked at the
/// file lately would write an old list over what another saved.
#[derive(Default)]
pub(super) struct WorkflowSync {
    /// The file's stamp when this window last read its workflows or wrote them.
    stamp: Option<DiskStamp>,
    /// The workflows the file held then. A window whose list differs from them
    /// holds a change that is not saved yet (a save failed, or workflows a pull
    /// brought in are waiting for theirs), and takes nothing from the file over it.
    known: Vec<Workflow>,
    /// The file's `shared_workflows` as this window last read or wrote them: what
    /// `known` is to the own list. A hub whose list differs from them holds a
    /// change of its own that is not saved, and the rule is the same for both
    /// lists together: this window takes neither from the file over it.
    known_shared: Vec<SharedWorkflowState>,
    /// The list changed since the Workflows view last read it. This is set where
    /// there is no context to refresh the view with, and acted on by the next
    /// tick of `observe_workflows`.
    view_stale: bool,
    /// Workflows this window's lists had and an adopted one does not: another
    /// window or device deleted them, or removed a team workflow's state. The next
    /// tick of `observe_workflows` stops a run of each and removes its run file,
    /// as deleting one here does.
    gone: Vec<Uuid>,
    /// The stamp of the last copy of the file that `reload_workflows_from_config`
    /// looked at, whatever it made of it. Only `observe_workflows` consults it, so
    /// that a file this window will not take (unreadable, or unmarked and not put
    /// right) is not looked at again every second. A later write has a stamp of
    /// its own and is looked at.
    looked: Option<DiskStamp>,
    /// This window started from a `config.toml` that lacked the mark, so its lists
    /// may be missing workflows, or team workflows, that another window still
    /// holds. Such a window does not write its lists over an unmarked file (see
    /// `reload_workflows_from_config`). It stops being unsure once it has taken
    /// the lists of a marked copy of the file, or has saved its own with the
    /// mark.
    unsure: bool,
}

impl WorkflowSync {
    /// A window that has just loaded `config.toml`, with these workflows and team
    /// workflows in it. `unsure`: the file lacked the mark.
    pub(super) fn loaded(
        workflows: &[Workflow],
        shared: &[SharedWorkflowState],
        unsure: bool,
    ) -> Self {
        Self {
            known: workflows.to_vec(),
            known_shared: shared.to_vec(),
            unsure,
            ..Self::default()
        }
    }

    /// This window has just written `workflows` and `shared` into `config.toml`,
    /// with the mark when `marked`. It does not read its own write back.
    pub(super) fn saved(
        &mut self,
        workflows: &[Workflow],
        shared: &[SharedWorkflowState],
        marked: bool,
    ) {
        self.known = workflows.to_vec();
        self.known_shared = shared.to_vec();
        self.stamp = config_stamp();
        self.unsure &= !marked;
    }

    /// This window has just written `shared` into `config.toml` along with the
    /// library state. It did not read the user's own workflows there, so the
    /// stamp is not taken, and the next tick looks at the file once (see
    /// `reload_workflows_from_config`).
    pub(super) fn library_saved(&mut self, shared: &[SharedWorkflowState]) {
        self.known_shared = shared.to_vec();
    }

    /// This window has just read a marked `config.toml`, and it held `workflows`
    /// and `shared`.
    pub(super) fn read(&mut self, workflows: &[Workflow], shared: &[SharedWorkflowState]) {
        self.known_shared = shared.to_vec();
        self.read_workflows(workflows);
    }

    /// As [`Self::read`], for a caller that took in the workflows alone: a pull's
    /// merge takes the file's synced fields, which the team workflows are not.
    /// They are left as this window last knew them, so that it still holds what
    /// it has not read, and the next tick reads them.
    pub(super) fn read_workflows(&mut self, workflows: &[Workflow]) {
        self.known = workflows.to_vec();
        self.unsure = false;
    }

    /// Whether `config.toml` has been written since this window last read, wrote
    /// or looked at it: one stat.
    fn config_moved(&self) -> bool {
        let now = config_stamp();
        now != self.stamp && now != self.looked
    }
}

/// A team's shared workflow as this window runs and shows it: the member's state
/// of it, the workflow built from what they approved, and where it stands.
#[derive(Clone)]
pub(super) struct SharedRuntime {
    pub state: SharedWorkflowState,
    /// Always built from the approved content, with `state.run_id` as its id and
    /// its project's name when that project is open here. `enabled` only while
    /// `status` is `On`.
    pub workflow: Workflow,
    pub status: SharedWorkflowStatus,
}

/// The lists of workflows the engine is handed, by what each is for. Each is the
/// user's own workflows followed by some of the shared ones, so that a call into
/// the engine can never start a shared workflow the member has not approved: the
/// engine's `requested_decision` does not look at whether a workflow is enabled,
/// and starts whatever its list names.
pub(super) struct WorkflowLists {
    /// Own, then the shared ones whose status is `On`. For what starts without a
    /// person: the timer, a head check that comes back, a request that was queued.
    /// A shared workflow that was switched off, or changed, between a due slot and
    /// the answer to its head check is therefore not started by it.
    pub unattended: Vec<Workflow>,
    /// Own, then the shared ones whose status is `On` or `Off`. For a run a person
    /// starts by hand: an `Off` one runs what the member approved, and is still
    /// what the team shares.
    pub startable: Vec<Workflow>,
    /// Own, then every shared one, whatever its status. For what only looks a
    /// workflow up to settle or show it, such as recovering a run that was in
    /// flight when muxel died.
    pub all: Vec<Workflow>,
}

/// `config.toml`'s modification stamp, which is cheap to ask for.
fn config_stamp() -> Option<DiskStamp> {
    muxel_store::settings_path().and_then(|path| disk_stamp(&path))
}

/// The moment `secs` seconds from now. Called when a job starts, not when it is
/// queued, so waiting for a thread does not use up its time.
fn within(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs)
}

/// An error with its causes, for a run's detail.
fn text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

/// What background workflow work found, waiting for the next tick.
pub(super) enum WorkflowResult {
    /// For the engine as it is.
    Delivery { ticket: Ticket, delivery: Delivery },
    /// A run's worktree was made, or could not be. The workspace registers it
    /// first.
    Worktree(MadeWorktree),
    /// The answer to a head check.
    Head {
        workflow: Uuid,
        token: Uuid,
        head: Result<String, String>,
    },
}

impl WorkflowResult {
    /// Preparation completed, but the observer has not started the next step.
    pub(super) fn prepared_run(&self) -> Option<Ticket> {
        match self {
            Self::Delivery {
                ticket,
                delivery: Delivery::Prepared(Ok(_)),
            }
            | Self::Worktree(MadeWorktree {
                ticket,
                made: Ok(_),
                ..
            }) => Some(*ticket),
            _ => None,
        }
    }
}

/// The outcome of making a run's worktree, with what registering it needs.
pub(super) struct MadeWorktree {
    ticket: Ticket,
    project: Uuid,
    /// The project's folder.
    root: PathBuf,
    /// The workflow's name, which labels the worktree.
    name: String,
    path: PathBuf,
    branch: String,
    made: Result<RunBase, String>,
}

/// The time as the engine reads it, from one local moment.
pub(super) fn now_at<Tz: chrono::TimeZone>(at: &chrono::DateTime<Tz>) -> Now {
    use chrono::{Datelike, Timelike};
    Now {
        clock: LocalClock {
            now: u64::try_from(at.timestamp()).unwrap_or(0),
            tod: at.time().num_seconds_from_midnight(),
            weekday: u8::try_from(at.weekday().num_days_from_monday()).unwrap_or(0),
        },
        ms: at.timestamp_millis(),
    }
}

/// Run `job` on the background executor and queue its result for the next tick.
fn spawn_job(cx: &mut Context<MuxelApp>, job: impl FnOnce() -> WorkflowResult + Send + 'static) {
    let work = cx.background_executor().spawn(async move { job() });
    cx.spawn(async move |this, cx| {
        let result = work.await;
        let _ = this.update(cx, |app, cx| {
            app.workflow_inbox.push(result);
            cx.notify();
        });
    })
    .detach();
}

/// Remove a worktree no run will use, and its branch, in the background. Best
/// effort: a failure is logged.
fn remove_made_worktree(cx: &mut Context<MuxelApp>, root: PathBuf, path: PathBuf, branch: String) {
    cx.background_executor()
        .spawn(async move {
            if let Err(left) = integrations::remove_worktree(&root, &path) {
                log::warn!(
                    "could not remove the unused workflow worktree {}: {}",
                    path.display(),
                    left.error
                );
            }
            integrations::delete_branch(&root, &branch);
        })
        .detach();
}

/// Make the worktree for a run.
fn make_worktree(root: &Path, path: &Path, branch: &str) -> Result<RunBase, String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    workflow_git::create_run_worktree(root, path, branch, within(WORKTREE_SECS)).map_err(text)
}

/// Ready the project's own folder for an in-place run.
fn prepare_in_place(root: PathBuf) -> Result<RunWorkspace, String> {
    let deadline = within(HEAD_SECS);
    let base_sha = workflow_git::head_sha(&root, deadline).map_err(text)?;
    workflow_git::exclude_reports(&root, deadline).map_err(text)?;
    Ok(RunWorkspace {
        dir: root,
        base_sha,
        worktree: None,
    })
}

/// What a run changed in its folder.
fn count_changes(dir: &Path, base_sha: &str) -> Result<ChangeSummary, String> {
    let deadline = within(CHANGES_SECS);
    let delta = workflow_git::worktree_delta(dir, base_sha, deadline).map_err(text)?;
    let files = workflow_git::changed_files(dir, base_sha, deadline).map_err(text)?;
    Ok(ChangeSummary {
        commits: delta.commits,
        dirty: delta.dirty,
        files,
    })
}

/// One stage of publishing. `Ok(Some(url))` is the pull request's address.
fn publish_stage(stage: PublishStage, job: &PublishJob) -> Result<Option<String>, String> {
    match stage {
        PublishStage::Commit => {
            workflow_git::commit_all(&job.dir, &job.message, within(COMMIT_SECS)).map_err(text)?;
            Ok(None)
        }
        PublishStage::Push => {
            // Without `gh` the branch could never become a pull request, so
            // it is not pushed.
            workflow_git::gh_ready(&job.dir, within(GH_SECS)).map_err(text)?;
            workflow_git::push_branch(&job.dir, &job.branch, within(PUSH_SECS)).map_err(text)?;
            Ok(None)
        }
        PublishStage::PullRequest => workflow_git::create_draft_pr(
            &job.dir,
            &job.branch,
            &job.title,
            &job.body,
            within(PULL_REQUEST_SECS),
        )
        .map(Some)
        .map_err(text),
    }
}

/// What the person is told about a [`Notice`].
struct WorkflowAlert {
    title: String,
    body: String,
    kind: NotifKind,
    /// A person should look now: the chime rings for it.
    attention: bool,
    /// The pane a click on the desktop notification goes to.
    focus: Option<Uuid>,
}

/// How a notice reads. `None` for a run that ended without anything to say.
fn alert_for(notice: &Notice) -> Option<WorkflowAlert> {
    match notice {
        Notice::Blocked { name, pane, .. } => Some(WorkflowAlert {
            title: tf(
                "Workflow “{name}” is waiting on you",
                &[("name", name.as_str())],
            ),
            body: t("An agent in its run asked a question.").to_string(),
            kind: NotifKind::Blocked,
            attention: true,
            focus: Some(*pane),
        }),
        Notice::Backlog { name, .. } => Some(WorkflowAlert {
            title: tf(
                "Workflow “{name}” could not start",
                &[("name", name.as_str())],
            ),
            body: start_refusal_label(&StartRefusal::Skip(SkipReason::Backlog)),
            kind: NotifKind::Error,
            attention: false,
            focus: None,
        }),
        Notice::Finished {
            name,
            outcome,
            summary,
            pr_url,
            publish_failed,
            pane,
            ..
        } => {
            let name = [("name", name.as_str())];
            let (title, body, kind, attention) = match outcome {
                RunOutcome::Passed => {
                    let body = match pr_url {
                        Some(url) => url.clone(),
                        None if *publish_failed => t(
                            "The pull request could not be opened. The changes are still in the run's worktree.",
                        )
                        .to_string(),
                        None => summary.clone(),
                    };
                    (
                        tf("Workflow “{name}” passed review", &name),
                        body,
                        NotifKind::Success,
                        *publish_failed,
                    )
                }
                RunOutcome::ChangesRequested => (
                    tf("Workflow “{name}”: changes requested", &name),
                    summary.clone(),
                    NotifKind::Blocked,
                    true,
                ),
                RunOutcome::Unreviewed => (
                    tf("Workflow “{name}” finished", &name),
                    t("It made changes and has no review step.").to_string(),
                    NotifKind::Success,
                    false,
                ),
                RunOutcome::NeedsAttention(_) => {
                    let body = if summary.is_empty() {
                        t("Its run stopped part-way.").to_string()
                    } else {
                        summary.clone()
                    };
                    (
                        tf("Workflow “{name}” needs you", &name),
                        body,
                        NotifKind::Blocked,
                        true,
                    )
                }
                RunOutcome::Failed(_) => (
                    tf("Workflow “{name}” could not start", &name),
                    summary.clone(),
                    NotifKind::Error,
                    true,
                ),
                // The engine never reports these.
                RunOutcome::NoChanges | RunOutcome::Interrupted(_) => return None,
            };
            Some(WorkflowAlert {
                title,
                body,
                kind,
                attention,
                focus: *pane,
            })
        }
    }
}

/// The instance a step's pane runs, built as `ctl new --prompt` builds one: the
/// run's first prompt is the pane's startup task, typed by the startup path that
/// verifies the agent's prompt protocol, and the pane may never fall back to a
/// shell. No tmux session either, so a run leaves none behind.
fn step_instance(spawn: &StepSpawn) -> Instance {
    let preset = &spawn.preset;
    let mut instance = Runner {
        id: Uuid::new_v4(),
        name: preset.name.clone(),
        preset_id: Some(preset.id),
        auto_mode_presses: spawn.auto_mode_presses,
        prompt: "{{input}}".into(),
        placement: muxel_core::RunnerPlacement::default(),
        require_input: false,
    }
    .build_instance(spawn.project, preset, &spawn.prompt);
    instance.control_prompt = true;
    // Trailing whitespace is trimmed, as for every runner task: a pasted newline
    // would be an extra Enter without bracketed paste.
    instance.system_prompt = Some(spawn.prompt.trim_end().to_string());
    instance.instruction_injection = Some(preset.injection.clone());
    instance.control_created = true;
    instance.custom_name = Some(spawn.pane_name.clone());
    instance.use_tmux = false;
    instance.tmux_session = None;
    instance.tmux_socket = None;
    instance
}

/// Put a step's pane into `layout` without selecting it. A reviewer joins the
/// tab group of the pane it reviews (`beside`). When there is none, or it is no
/// longer in the layout (closed, or popped out), the pane goes after the last
/// leaf, as a loop's does. `false` when it fits nowhere, with `layout` as it was.
fn place_step(layout: &mut Option<PaneNode>, beside: Option<Uuid>, iid: Uuid) -> bool {
    if let Some(beside) = beside
        && muxel_core::control::place_new_pane(layout, Some(beside), iid, None, true)
    {
        return true;
    }
    let Some(root) = layout.as_ref() else {
        *layout = Some(PaneNode::leaf(iid));
        return true;
    };
    match root.last_instance() {
        Some(last) => split(layout, last, SplitDirection::Horizontal, iid),
        None => false,
    }
}

/// What the engine is told about a step's first prompt, from its startup task.
/// `None` is a pane with no startup task: one that never had it, or whose task
/// a later prompt typed through `muxel ctl` replaced. Either way the run cannot
/// vouch for the prompt, so it is cancelled.
fn delivery_fact(
    state: Option<StartupTurnState>,
    blocker: Option<StartupBlockerKind>,
) -> DeliveryFact {
    match state {
        None | Some(StartupTurnState::Cancelled) => {
            DeliveryFact::Failed(DeliveryFailure::Cancelled)
        }
        Some(StartupTurnState::Pending | StartupTurnState::AwaitingAcceptance(_)) => {
            DeliveryFact::Pending
        }
        Some(StartupTurnState::Submitted(at_ms)) => DeliveryFact::Submitted { at_ms },
        Some(StartupTurnState::Failed(reason)) => DeliveryFact::Failed(match (blocker, reason) {
            (Some(StartupBlockerKind::FolderTrust), _) => DeliveryFailure::FolderTrust,
            (Some(StartupBlockerKind::CodexUpdate), _) => DeliveryFailure::AgentUpdate,
            (Some(StartupBlockerKind::Login), _) => DeliveryFailure::Login,
            (None, StartupFailure::NotReady) => DeliveryFailure::NotReady,
            (None, StartupFailure::NotAccepted | StartupFailure::ArgumentUnconfirmed) => {
                DeliveryFailure::NotAccepted
            }
            (None, StartupFailure::WriteFailed) => DeliveryFailure::WriteFailed,
            (None, StartupFailure::UnsupportedProvider) => DeliveryFailure::UnsupportedProvider,
        }),
    }
}

/// Why a fix instruction may not be typed into a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FixRefusal {
    /// It is no agent's prompt, or not one a fix can go into.
    Never,
    /// The agent is working, or its input box isn't empty for sure.
    Busy,
    /// The person has to answer the agent first, as far as its screen shows.
    Asking,
}

/// Why a fix instruction may not be typed into a pane now, if it may not. A
/// shell, a launch that fell back to one, an agent with no verified prompt
/// protocol and text that is not one line are never typed into. An agent that
/// is working, or has text in its composer (a person's draft, as far as the run
/// can tell) is busy: the run does not interrupt it. One that is asking the
/// person something, or whose prompt is hidden, holds the fix back until they have
/// answered. That takes an agent whose input box muxel `reads_box`: in another, a
/// key that answered would read as a draft for good.
fn fix_send_refusal(
    state: Option<AgentState>,
    drafting: bool,
    prompt_hidden: bool,
    reads_box: bool,
    fallback_shell: bool,
    verified_agent: bool,
    single_line: bool,
) -> Option<FixRefusal> {
    if fallback_shell || !verified_agent || !single_line {
        return Some(FixRefusal::Never);
    }
    let idle = matches!(state, Some(AgentState::Idle | AgentState::Done));
    let asking = state == Some(AgentState::Blocked) || (idle && prompt_hidden);
    if asking && reads_box {
        Some(FixRefusal::Asking)
    } else {
        (!idle || drafting).then_some(FixRefusal::Busy)
    }
}

/// A review's report file: its text when it is a plain file with something in
/// it, read up to [`REPORT_MAX_BYTES`]. A link is not followed, so an agent
/// cannot have muxel read some other file as its report, and a pipe is not
/// opened, which would hold the reading thread for good.
fn read_report(path: &Path) -> Option<String> {
    use std::io::Read;
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(REPORT_MAX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

/// Write a report where there is none or only a blank one, in its folder made if
/// need be. Never through a link: muxel would be writing where the agent may not.
fn write_report(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(found) if !found.is_file() => {
            return Err(std::io::Error::other(
                "the report's path is not a plain file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    std::fs::write(path, text)
}

/// What a review decided, and the report to keep. The report file the reviewer
/// wrote is read when there is one with something in it; its verdict is what its
/// first line says, and a report that says none is [`Verdict::Missing`] whatever
/// the reply says. With no report, a verdict in the reply is written out as the
/// report, verdict line first, so the author can be pointed at the file and a
/// later reader finds the verdict where it expects it. A reply with no clear
/// verdict, or a file that cannot be written, is [`Verdict::Missing`]: the run
/// then needs a person, and never passes on a guess.
fn resolve_verdict(path: &Path, reply: Option<String>) -> (Verdict, String) {
    if let Some(text) = read_report(path) {
        return (verdict_from_report(&text), text);
    }
    let Some(reply) = reply else {
        return (Verdict::Missing, String::new());
    };
    let verdict = verdict_from_reply(&reply);
    let line = match verdict {
        Verdict::Pass => "VERDICT: PASS",
        Verdict::Changes => "VERDICT: CHANGES",
        Verdict::Missing => return (Verdict::Missing, reply),
    };
    let text = format!("{line}\n\n{}\n", reply.trim());
    match write_report(path, &text) {
        Ok(()) => (verdict, text),
        Err(error) => {
            log::warn!(
                "could not write the review report {}: {error}",
                path.display()
            );
            (Verdict::Missing, reply)
        }
    }
}

/// The app, the window and the context, lent to the engine for one call.
pub(super) struct AppHost<'a, 'b> {
    app: &'a mut MuxelApp,
    /// What starting a pane needs. `None` where the caller has no window to give,
    /// as when the app is quitting.
    window: Option<&'a mut Window>,
    cx: &'a mut Context<'b, MuxelApp>,
}

impl AppHost<'_, '_> {
    /// Run `job` in the background and queue what it returns.
    fn queue(&mut self, job: impl FnOnce() -> WorkflowResult + Send + 'static) {
        spawn_job(self.cx, job);
    }

    /// Queue a result that is already known.
    fn deliver_later(&mut self, ticket: Ticket, delivery: Delivery) {
        self.app
            .workflow_inbox
            .push(WorkflowResult::Delivery { ticket, delivery });
        self.cx.notify();
    }

    /// Hand the engine one queued result.
    fn apply(&mut self, engine: &mut Engine, workflows: &[Workflow], result: WorkflowResult) {
        match result {
            WorkflowResult::Delivery { ticket, delivery } => {
                // A stage of publishing may have committed.
                let published = matches!(delivery, Delivery::Published(_));
                let run = engine.active(ticket.workflow).filter(|_| published);
                let worktree = run.and_then(|run| run.worktree());
                let writes = worktree.map(|worktree| worktree.path.clone());
                self.app.worktree_writes.extend(writes);
                engine.deliver(self, ticket, delivery);
                if published {
                    self.app.request_changes(self.cx);
                }
            }
            WorkflowResult::Head {
                workflow,
                token,
                head,
            } => engine.head_checked(self, workflows, workflow, token, head),
            WorkflowResult::Worktree(made) => {
                let (ticket, delivery) = self.register_worktree(made);
                engine.deliver(self, ticket, delivery);
                self.app.request_changes(self.cx);
            }
        }
    }

    /// The session a fix instruction may be typed into, or why it may not be.
    fn fix_target(&self, pane: Uuid, text: &str) -> Result<Arc<TerminalSession>, FixRefusal> {
        let cx: &App = &*self.cx;
        let nothing_to_type_into = FixRefusal::Never;
        if self.app.is_closing(pane) {
            return Err(nothing_to_type_into);
        }
        let instance = self
            .app
            .workspace
            .instance(pane)
            .ok_or(nothing_to_type_into)?;
        let view = self
            .app
            .terminal_view(pane)
            .ok_or(nothing_to_type_into)?
            .read(cx);
        let (reads_box, input_box) = (view.checks_sends(), view.input_box());
        // A run types without being asked, so only a box that is empty for sure will do.
        let drafting = match reads_box {
            true => input_box != Some(InputBox::Empty),
            false => view.runtime_snapshot().draft_latched,
        };
        match fix_send_refusal(
            self.app.control_state(instance, cx),
            drafting,
            input_box.is_none(),
            reads_box,
            view.launch_error().is_some(),
            muxel_core::has_verified_startup(instance.program.as_deref()),
            !text.contains(['\n', '\r']),
        ) {
            Some(refusal) => Err(refusal),
            None => Ok(view.session().clone()),
        }
    }

    /// Add a run's new worktree to the workspace, and say what the run now has.
    /// A worktree made for a project the workspace no longer has is removed.
    fn register_worktree(&mut self, made: MadeWorktree) -> (Ticket, Delivery) {
        let MadeWorktree {
            ticket,
            project,
            root,
            name,
            path,
            branch,
            made,
        } = made;
        let base = match made {
            Ok(base) => base,
            Err(error) => return (ticket, Delivery::Prepared(Err(error))),
        };
        if self.app.workspace.project(project).is_none() {
            remove_made_worktree(self.cx, root, path, branch);
            let error = "the project is no longer open".to_string();
            return (ticket, Delivery::Prepared(Err(error)));
        }
        let id = Uuid::new_v4();
        let name = if name.trim().is_empty() {
            muxel_core::worktree::random_name()
        } else {
            name
        };
        let color = self.app.workspace.next_worktree_color(project);
        self.app.workspace.add_worktree(Worktree {
            id,
            project_id: project,
            name,
            path: path.clone(),
            branch: branch.clone(),
            color,
            detached: false,
            base: Some(base.made_from),
        });
        self.app.persist();
        self.cx.notify();
        let workspace = RunWorkspace {
            dir: path.clone(),
            base_sha: base.sha,
            worktree: Some(RunWorktree { id, path, branch }),
        };
        (ticket, Delivery::Prepared(Ok(workspace)))
    }
}

impl Host for AppHost<'_, '_> {
    fn now(&self) -> Now {
        now_at(&chrono::Local::now())
    }

    fn project(&self, id: Uuid) -> Option<ProjectFacts> {
        self.app.workspace.project(id).map(|project| ProjectFacts {
            root: project.root_path.clone(),
            local: project.remote.is_none(),
        })
    }

    fn presets(&self) -> Vec<AgentPreset> {
        self.app.presets.clone()
    }

    fn worktree_exists(&self, id: Uuid) -> bool {
        self.app.workspace.worktree(id).is_some()
    }

    fn check_head(&mut self, workflow: Uuid, token: Uuid, dir: PathBuf) {
        self.queue(move || WorkflowResult::Head {
            workflow,
            token,
            head: workflow_git::head_sha(&dir, within(HEAD_SECS)).map_err(text),
        });
    }

    fn prepare(&mut self, ticket: Ticket, job: PrepareJob) {
        let PrepareJob {
            project,
            root,
            isolation,
            run,
            name,
        } = job;
        match isolation {
            Isolation::InPlace => self.queue(move || WorkflowResult::Delivery {
                ticket,
                delivery: Delivery::Prepared(prepare_in_place(root)),
            }),
            Isolation::Worktree => {
                let project_name = self
                    .app
                    .workspace
                    .project(project)
                    .map(|project| project.name.clone());
                let base = muxel_store::data_dir().map(|dir| dir.join("worktrees"));
                let (Some(project_name), Some(base)) = (project_name, base) else {
                    let error = "there is nowhere to make the worktree".to_string();
                    self.deliver_later(ticket, Delivery::Prepared(Err(error)));
                    return;
                };
                let path = muxel_core::worktree::worktree_path(&base, &project_name, run);
                let branch = muxel_core::worktree::branch_name(run);
                self.queue(move || {
                    let made = make_worktree(&root, &path, &branch);
                    WorkflowResult::Worktree(MadeWorktree {
                        ticket,
                        project,
                        root,
                        name,
                        path,
                        branch,
                        made,
                    })
                });
            }
        }
    }

    fn check_changes(&mut self, ticket: Ticket, dir: PathBuf, base_sha: String) {
        self.queue(move || WorkflowResult::Delivery {
            ticket,
            delivery: Delivery::Changes(count_changes(&dir, &base_sha)),
        });
    }

    fn read_verdict(&mut self, ticket: Ticket, job: VerdictJob) {
        let VerdictJob {
            dir,
            rel_path,
            pane,
        } = job;
        // What the pane shows is only on this thread; reading it and the report
        // are not.
        let source = self.app.reply_source(pane, &*self.cx);
        let path = dir.join(rel_path);
        self.queue(move || {
            let reply = source
                .and_then(|source| source.last_reply(muxel_core::ReadAloudScope::FinalMessage));
            let (verdict, report) = resolve_verdict(&path, reply);
            WorkflowResult::Delivery {
                ticket,
                delivery: Delivery::Verdict { verdict, report },
            }
        });
    }

    /// Type the fix instruction into the author's pane: pasted now, submitted
    /// [`SUBMIT_DELAY_MS`] later, as `ctl send` does but with guards of its own
    /// (see [`fix_send_refusal`]). It takes no focus.
    fn send_fix(&mut self, ticket: Ticket, pane: Uuid, text: String) {
        let session = match self.fix_target(pane, &text) {
            Ok(session) => session,
            Err(refusal) => {
                let delivery = match refusal {
                    FixRefusal::Never => Delivery::FixSent(Err(DeliveryFailure::WriteFailed)),
                    FixRefusal::Busy => Delivery::FixNotTyped { asking: false },
                    FixRefusal::Asking => Delivery::FixNotTyped { asking: true },
                };
                self.deliver_later(ticket, delivery);
                return;
            }
        };
        let Ok(pending) = self
            .app
            .pending_inputs
            .begin(PendingKind::WorkflowFix(ticket), Some(pane))
        else {
            self.deliver_later(ticket, Delivery::FixSent(Err(DeliveryFailure::Cancelled)));
            return;
        };
        if session.try_paste(&text).is_err() {
            let failure = DeliveryFailure::WriteFailed;
            self.deliver_later(ticket, Delivery::FixSent(Err(failure)));
            return;
        }
        let pasted = session.prompt_input_rev();
        let launch = session.id;
        self.cx
            .spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(SUBMIT_DELAY_MS))
                    .await;
                let ready = |view: &TerminalView| !view.checks_sends() || view.takes_enter(&text);
                catch_up(&this, pane, &session, ready, cx).await;
                let _ = this.update(cx, |app, cx| {
                    let sent = if pending.interrupted() {
                        Err(DeliveryFailure::Cancelled)
                    } else if session.prompt_input_rev() != pasted {
                        Err(DeliveryFailure::Busy)
                    } else {
                        app.submit_fix(pane, launch, &text, cx)
                    };
                    app.workflow_inbox.push(WorkflowResult::Delivery {
                        ticket,
                        delivery: Delivery::FixSent(sent),
                    });
                    cx.notify();
                });
            })
            .detach();
    }

    fn publish(&mut self, ticket: Ticket, stage: PublishStage, job: PublishJob) {
        if matches!(stage, PublishStage::Commit | PublishStage::Push)
            && let Some(why) = self.app.worktree_write_error(job.worktree)
        {
            return self.deliver_later(ticket, Delivery::Published(Err(why)));
        }
        self.queue(move || WorkflowResult::Delivery {
            ticket,
            delivery: Delivery::Published(publish_stage(stage, &job)),
        });
    }

    /// Run the command on a thread of its own, not one of the background
    /// executor's, which a suite that runs for an hour would take from everything
    /// else (as `skills_spawn` does for its jobs): the thread sends its result to
    /// a channel, and a task awaits that and queues it. `cancel` and the
    /// command's time limit bound the thread.
    fn run_command(
        &mut self,
        ticket: Ticket,
        command: usize,
        job: CommandJob,
        cancel: Arc<AtomicBool>,
    ) {
        let result = workflow_command::spawn_command(job, cancel);
        self.cx
            .spawn(async move |this, cx| {
                let CommandResult { end, output } = result
                    .recv()
                    .await
                    .unwrap_or_else(|_| CommandResult::lost());
                let _ = this.update(cx, |app, cx| {
                    app.workflow_inbox.push(WorkflowResult::Delivery {
                        ticket,
                        delivery: Delivery::Command {
                            command,
                            end,
                            output,
                        },
                    });
                    cx.notify();
                });
            })
            .detach();
    }

    /// Open a step's pane in the background: in the run's worktree (which must
    /// still be there), beside the pane it reviews, with no focus, no change of
    /// project and no tmux.
    fn spawn_step(&mut self, spawn: StepSpawn) -> Result<Uuid, String> {
        let Some(window) = self.window.as_deref_mut() else {
            return Err("there is no window to open the pane in".into());
        };
        let pid = spawn.project;
        if self.app.workspace.project(pid).is_none() {
            return Err("the project is no longer open".into());
        }
        let mut instance = step_instance(&spawn);
        let iid = instance.id;
        match &spawn.worktree {
            Some(worktree) => {
                if self.app.worktrees_going.contains(&worktree.id) {
                    return Err("the run's worktree is being deleted".into());
                }
                let choice = WorktreeChoice::Resume(worktree.id);
                self.app.apply_worktree_choice(&mut instance, choice);
                // Never the project's folder in its place.
                if instance.worktree_id != Some(worktree.id) {
                    return Err("the run's worktree is gone".into());
                }
            }
            None => {
                self.app
                    .apply_worktree_choice(&mut instance, WorktreeChoice::None);
                instance.launch_dir = Some(spawn.dir.clone());
            }
        }
        let placed = self
            .app
            .workspace
            .project_mut(pid)
            .is_some_and(|project| place_step(&mut project.layout, spawn.beside, iid));
        if !placed {
            return Err("the pane fits nowhere in the project's layout".into());
        }
        // The pending task is in place before the terminal can claim it, in this
        // one UI turn, as `ctl new --prompt` does.
        self.app.workspace.add_instance(instance);
        self.app
            .control_turns
            .insert(iid, ControlTurn::step(spawn.prompt.trim_end().to_string()));
        self.app.spawn_terminal_deferred(
            iid,
            muxel_core::TerminalLaunchReason::NewPane,
            window,
            self.cx,
        );
        self.app.persist();
        self.cx.notify();
        if self.app.workspace.instance(iid).is_none() {
            self.app.control_turns.remove(&iid);
            return Err("the pane did not open".into());
        }
        Ok(iid)
    }

    fn sample(&self, pane: Uuid) -> PaneSample {
        let cx: &App = &*self.cx;
        let app = &*self.app;
        let Some(instance) = app
            .workspace
            .instance(pane)
            .filter(|_| !app.is_closing(pane))
        else {
            return PaneSample {
                pane: PaneFact::Gone,
                delivery: DeliveryFact::Pending,
                state: None,
                work_started_at: None,
                completed_at: None,
                blocked_at: None,
            };
        };
        let (launch, binding) = app.terminal_view(pane).map_or((Uuid::nil(), 0), |view| {
            let session = view.read(cx).session();
            (session.id, session.binding_revision())
        });
        let turn = app.control_turns.get(&pane);
        PaneSample {
            pane: PaneFact::Present { launch, binding },
            delivery: delivery_fact(
                turn.and_then(ControlTurn::startup_state),
                turn.and_then(ControlTurn::startup_blocker),
            ),
            state: app.control_state(instance, cx),
            work_started_at: instance.activity.work_started_at,
            completed_at: instance.activity.completed_at,
            blocked_at: instance.activity.blocked_at,
        }
    }

    fn input_rev(&self, pane: Uuid) -> Option<u64> {
        let view = self.app.terminal_view(pane)?;
        Some(view.read(self.cx).session().prompt_input_rev())
    }

    fn background_work(&self, pane: Uuid) -> bool {
        self.app.terminal_view(pane).is_some_and(|view| {
            let view = view.read(self.cx);
            !view.exited() && view.runtime_snapshot().has_background_work()
        })
    }

    fn holds_draft(&self, pane: Uuid) -> bool {
        let view = self.app.terminal_view(pane).map(|view| view.read(self.cx));
        view.filter(|view| !view.exited())
            .is_some_and(|view| match view.input_box() {
                Some(input_box) => input_box != InputBox::Empty,
                None => view.runtime_snapshot().draft_latched,
            })
    }

    /// Close a step's pane. Its worktree stays, whoever else is using it: the
    /// run decides what becomes of that.
    fn close_pane(&mut self, pane: Uuid) {
        if self.app.workspace.instance(pane).is_none() {
            return;
        }
        let preserving = std::mem::replace(&mut self.app.preserve_close_worktrees, true);
        // Saves the workspace and redraws, as for any close.
        self.app
            .close_finished_pane(pane, "workflow step", true, self.cx);
        self.app.preserve_close_worktrees = preserving;
    }

    fn release_worktree(&mut self, worktree: &RunWorktree) {
        // Kept, with no panes of its own: the sidebar lists it as a kept
        // worktree, and closing its panes later does not ask what to do with it.
        if let Some(kept) = self.app.workspace.worktree_mut(worktree.id) {
            kept.detached = true;
            self.app.persist();
            self.cx.notify();
        }
    }

    fn discard_worktree(&mut self, worktree: &RunWorktree, owned: [Option<Uuid>; 2]) -> bool {
        let panes = self.app.workspace.instances_using(worktree.id);
        // A clean branch grants the run no right to close somebody else's
        // tab, including one with no terminal or draft to inspect.
        panes
            .into_iter()
            .all(|pane| owned.contains(&Some(pane)) && !self.keep_pane(pane))
            && self.app.discard_run_worktree(worktree.id, self.cx)
    }

    fn create_task(&mut self, project: Uuid, title: String, body: String) -> Option<Uuid> {
        if !self.app.tasks_available() {
            return None;
        }
        let now_ms = u64::try_from(self.now().ms).unwrap_or(0);
        let mut task = Task::new(title, self.app.cloud_me(), now_ms);
        task.body = body;
        task.project_key = self.app.project_key_for(project);
        let id = task.id;
        self.app.write_task(TaskHome::Personal, task, self.cx);
        Some(id)
    }

    fn notify(&mut self, notice: Notice) {
        self.app.alert_workflow(notice);
        self.cx.notify();
    }
}

impl MuxelApp {
    #[cfg(all(test, windows))]
    pub(super) fn spawn_workflow_step_for_test(
        &mut self,
        spawn: StepSpawn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Uuid, String> {
        self.with_workflow_host(Some(window), cx, |_, host, _| host.spawn_step(spawn))
            .expect("workflow store is initialized")
    }

    /// Press Enter on a fix instruction pasted [`SUBMIT_DELAY_MS`] ago, when the
    /// pane is still the launch it was pasted into. Returns the unix millisecond
    /// the Enter was written.
    fn submit_fix(
        &self,
        pane: Uuid,
        launch: Uuid,
        text: &str,
        cx: &App,
    ) -> Result<i64, DeliveryFailure> {
        let failed = DeliveryFailure::WriteFailed;
        if self.is_closing(pane) {
            return Err(failed);
        }
        let view = self.terminal_view(pane).ok_or(failed)?.read(cx);
        let session = view.session();
        if session.id != launch || view.exited() {
            return Err(failed);
        }
        // A question that came up since would take the Enter.
        if self.control_enter_guard(pane, text, false, cx).is_err() {
            return Err(DeliveryFailure::Busy);
        }
        session.mark_prompt_submitted();
        let at_ms = chrono::Utc::now().timestamp_millis();
        session.try_write_input(b"\r").map_err(|_| failed)?;
        Ok(at_ms)
    }

    /// Run `work` with the workflow engine and a host for it. The engine is out
    /// of the app while `work` runs, so a call that comes back in finds none and
    /// gets `None`, as does one on an app with no engine.
    pub(super) fn with_workflow_engine<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut Engine, &mut AppHost<'_, '_>, &WorkflowLists) -> R,
    ) -> Option<R> {
        if self.restart_in_progress() {
            return None;
        }
        self.with_workflow_host(Some(window), cx, work)
    }

    /// Remove worktree `wid`, in which a run saw no change. It looked only at what
    /// is checked out there, and the author can have committed to the run's branch
    /// and then left it, or worked in a submodule. So git isn't forced. If git doesn't
    /// remove it or can't tell what is in it, or if work would be left on no branch, it
    /// stays, the feed says so, and this is `false`.
    pub(super) fn discard_run_worktree(&mut self, wid: Uuid, cx: &mut Context<Self>) -> bool {
        let Some(made) = self.worktree_for_write(wid, cx) else {
            return self.workspace.worktree(wid).is_none();
        };
        let root = self.workspace.project(made.project_id);
        let root = root.map(|p| p.root_path.clone()).unwrap_or_default();
        let (branch, base) = (Some(made.branch.as_str()), made.base.as_deref());
        let work = integrations::work_only_there(&root, &made.path, branch, base);
        if let Ok(work) = &work
            && work.is_none()
        {
            // With submodules it stays, and so does what somebody opened in it.
            if !work.submodules {
                self.close_worktree_panes(wid, true, cx);
                // An answer waiting on these panes has nothing left to act on.
                self.take_deferred_worktree_dispose(made.project_id, wid);
            }
            self.remove_landed_worktree_unasked(&made, work.submodules, cx);
            // Git refuses a locked one.
            return self.workspace.worktree(wid).is_none();
        }
        self.note_worktree_kept(&made.name, &root, work);
        false
    }

    /// [`Self::with_workflow_engine`] for a caller that may have no window.
    fn with_workflow_host<R>(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut Engine, &mut AppHost<'_, '_>, &WorkflowLists) -> R,
    ) -> Option<R> {
        let mut engine = self.workflow_engine.take()?;
        let lists = self.workflow_lists();
        let result = work(
            &mut engine,
            &mut AppHost {
                app: self,
                window,
                cx,
            },
            &lists,
        );
        self.workflow_engine = Some(engine);
        Some(result)
    }

    /// The scheduler's turn, about every 30 seconds.
    pub(super) fn tick_workflows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_workspace.is_none() {
            return;
        }
        self.with_workflow_engine(window, cx, |engine, host, lists| {
            engine.tick(host, &lists.unattended);
        });
    }

    /// Apply what background work found, answer requests other windows queued,
    /// and look at the panes the runs are watching. Called once a second, so with
    /// nothing queued and no run in flight it only reads the store's stamp.
    pub(super) fn observe_workflows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Keep the inbox, config changes and pending requests for the next
        // observer tick if the replacement fails. Quit handles them on success.
        if self.current_workspace.is_none() || self.restart_in_progress() {
            return;
        }
        let Some(engine) = self.workflow_engine.as_ref() else {
            return;
        };
        let stamp_moved = engine.store().stamp() != self.workflow_stamp;
        let running = engine.running().next().is_some();
        // A muxel that does not know workflows saves `config.toml` without ever
        // moving the store's stamp: its file is looked at when its own stamp moves.
        let config_moved = self.workflow_sync.config_moved();
        // Another window saved a workflow: take it in before anything answers a
        // request that may name it.
        if stamp_moved || config_moved {
            self.reload_workflows_from_config();
        }
        if config_moved && !self.settings_replaced() {
            self.put_settings_back();
        }
        let view_stale = std::mem::take(&mut self.workflow_sync.view_stale);
        let gone = std::mem::take(&mut self.workflow_sync.gone);
        if self.workflow_inbox.is_empty()
            && !stamp_moved
            && !running
            && !view_stale
            && gone.is_empty()
        {
            return;
        }
        self.with_workflow_engine(window, cx, |engine, host, lists| {
            // What another window or device deleted: a run of it here carries on
            // with its own copy, and its run file is left behind, unless this
            // does what deleting it here does. Not one that came back since.
            for id in gone {
                if lists.all.iter().any(|w| w.id == id) {
                    continue;
                }
                engine.stop(host, id, InterruptReason::Stopped);
                engine.store().remove_runs(id);
                engine.forget_file(id);
            }
            for result in std::mem::take(&mut host.app.workflow_inbox) {
                host.apply(engine, &lists.unattended, result);
            }
            let stamp = engine.store().stamp();
            if stamp != host.app.workflow_stamp {
                host.app.workflow_stamp = stamp;
                engine.answer_requests(host, &lists.unattended);
            }
            engine.observe(host);
        });
        // The Workflows view, and the count on its hotbar button, follow what the
        // runs and the other windows wrote.
        if stamp_moved || running || view_stale {
            self.refresh_workflows_view(cx);
        }
        if view_stale {
            // The list in Settings, and the palette, follow it too.
            cx.notify();
        }
        // Its elapsed times advance while a run is in flight.
        if running && self.main_view == hotbar::MainView::Workflows {
            cx.notify();
        }
    }

    /// Take `workflows` as this window's list: from `config.toml` as another
    /// window saved it, or from what a sync merged. Returns whether the list
    /// changed; when it did not, nothing else does.
    ///
    /// Settings' editor follows the list. A workflow open there that is gone is
    /// closed, as deleting it does. One that is still saved keeps its draft, which
    /// may be mid-edit, except that its switch follows the saved one when that
    /// changed, as `set_workflow_enabled` has it. The Workflows view and the
    /// hotbar's count are read again at the next tick of `observe_workflows`,
    /// which also stops a run of a workflow that is gone and removes its run file.
    pub(super) fn adopt_workflows(&mut self, workflows: Vec<Workflow>) -> bool {
        if self.workflows == workflows {
            return false;
        }
        let before = std::mem::replace(&mut self.workflows, workflows);
        // Only what this window had and the new list lacks: not every run file.
        self.workflow_sync.gone.extend(
            before
                .iter()
                .filter(|old| !self.workflows.iter().any(|w| w.id == old.id))
                .map(|old| old.id),
        );
        let ui = &mut self.settings_ui;
        if let Some(id) = ui.selected_workflow {
            match self.workflows.iter().find(|w| w.id == id) {
                None => {
                    ui.selected_workflow = None;
                    ui.wf_draft = None;
                    ui.wf_step = 0;
                    ui.wf_error = None;
                }
                Some(saved) => {
                    let was = before.iter().find(|w| w.id == id).map(|w| w.enabled);
                    if let Some(draft) = ui.wf_draft.as_mut()
                        && draft.id == id
                        && was != Some(saved.enabled)
                    {
                        draft.enabled = saved.enabled;
                    }
                }
            }
        }
        self.workflow_sync.view_stale = true;
        true
    }

    /// Read the workflows and the team workflows in `config.toml` again, and adopt
    /// them, when another window has written the file since this one last read or
    /// wrote them. Returns whether either list changed.
    ///
    /// Nothing is adopted while this window holds a change the file lacks, to
    /// either list (see [`WorkflowSync`]), nor from a file that is missing, blank,
    /// cannot be parsed or was last written by a muxel that does not know
    /// workflows ([`muxel_core::Settings::workflows_saved`]), which drops both
    /// lists and says nothing of what another window deleted: those change
    /// nothing, and are looked at again when the file changes or the next save
    /// comes.
    ///
    /// A file of that last kind is put right instead, by a window that is sure of
    /// its lists: it writes them and the mark into the file as it is now
    /// (`persist_workflows`), whether or not they have changes of its own that
    /// are not saved. The order of the checks: the file's stamp; whether it
    /// parses; whether it is marked, and if not, whether to put it right; only
    /// then whether this window's lists are unsaved, and the adoption.
    pub(super) fn reload_workflows_from_config(&mut self) -> bool {
        let Some(path) = muxel_store::settings_path() else {
            return false;
        };
        // Taken before the read, so a write that lands during it is seen next time.
        let stamp = disk_stamp(&path);
        if stamp == self.workflow_sync.stamp {
            return false;
        }
        self.workflow_sync.looked = stamp;
        let Ok(Some(disk)) = libraries_ui::load_for_background_save(&path) else {
            return false;
        };
        if !disk.workflows_saved {
            // A muxel that does not know workflows saved the file and dropped them,
            // and the team workflows with them. A window that holds the real lists,
            // and has claimed the mark, puts them back, unsaved changes of its own
            // included; one that started from such a file may hold less than the
            // real lists, and leaves it alone.
            if !self.workflow_sync.unsure && self.settings.workflows_saved {
                self.persist_workflows();
            }
            return false;
        }
        // Another window's defaults don't say that the workflows were deleted, and
        // a window on defaults starts again to get those that are back.
        if disk.defaults_since != self.settings.defaults_since {
            return false;
        }
        // A change of this window's own that is not saved yet, to either list, is
        // not replaced by the file's lists. The file stays unread, and is looked at
        // again when this window has saved.
        if self.workflows != self.workflow_sync.known
            || self.library_hub.shared_workflows != self.workflow_sync.known_shared
        {
            return false;
        }
        self.workflow_sync.stamp = stamp;
        self.workflow_sync
            .read(&disk.workflows, &disk.shared_workflows);
        // Both are taken, whichever changed.
        let own = self.adopt_workflows(disk.workflows);
        let shared = self.adopt_shared_workflows(disk.shared_workflows);
        // A window that started without them has the real lists now. Unmarked, its
        // next save would have another window put older ones back.
        self.settings.workflows_saved = true;
        own || shared
    }

    /// Take `states` as the team workflows the member has switched on, as
    /// `adopt_workflows` takes the user's own list: they are another window's, as
    /// it saved them. Returns whether the list changed.
    ///
    /// A state that was here and is not in `states` was removed by another window.
    /// Its `run_id` is queued in `gone`, so that the next tick of
    /// `observe_workflows` stops a run of it and removes its run file, as removing
    /// it here does. The Workflows view and Settings are read again at that tick.
    ///
    /// Nothing is reconciled against what the team shares now: a state whose
    /// content no longer matches what the member approved has the status
    /// `Changed` (`shared_workflow_runtime`) and cannot start, wherever it came
    /// from, so a state the other window saved before its own sync caught up is
    /// as safe to adopt as one this window saved.
    fn adopt_shared_workflows(&mut self, states: Vec<SharedWorkflowState>) -> bool {
        if self.library_hub.shared_workflows == states {
            return false;
        }
        let before = std::mem::replace(&mut self.library_hub.shared_workflows, states);
        let now = &self.library_hub.shared_workflows;
        self.workflow_sync.gone.extend(
            before
                .iter()
                .filter(|old| !now.iter().any(|state| state.run_id == old.run_id))
                .map(|old| old.run_id),
        );
        self.workflow_sync.view_stale = true;
        true
    }

    /// Settle what a crash left behind in this workspace's runs. Called once a
    /// workspace has loaded.
    pub(super) fn recover_workflows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_workflow_engine(window, cx, |engine, host, lists| {
            engine.recover(host, &lists.all);
        });
    }

    /// Stop every run, as the app is quitting or leaving the workspace the runs
    /// belong to, and forget the results still on their way. A worktree made for
    /// a run that never got it is removed.
    pub(super) fn interrupt_workflows(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        for result in std::mem::take(&mut self.workflow_inbox) {
            if let WorkflowResult::Worktree(MadeWorktree {
                root,
                path,
                branch,
                made: Ok(_),
                ..
            }) = result
            {
                remove_made_worktree(cx, root, path, branch);
            }
        }
        self.with_workflow_host(window, cx, |engine, host, _| {
            engine.interrupt_all(host, InterruptReason::Quit);
        });
    }

    /// Tell the person about a run: the feed always, the chime and the desktop
    /// notification as their settings allow.
    fn alert_workflow(&mut self, notice: Notice) {
        let Some(alert) = alert_for(&notice) else {
            return;
        };
        let WorkflowAlert {
            title,
            body,
            kind,
            attention,
            focus,
        } = alert;
        self.add_event(kind, title.clone(), body.clone());
        let chime = attention && self.settings.workflow_sound;
        if chime {
            self.ring_alert(AlertSound::Blocked);
        }
        let notes = self.settings.workflow_notify;
        let note = notes.then(|| muxel_web::Note {
            title: title.clone(),
            text: body.clone(),
            pane: focus,
        });
        self.tell_browsers(note, chime.then_some(AlertSound::Blocked));
        if notes {
            notify_with(title, body, focus, chime);
        }
    }
}

// --- A team's shared workflows ------------------------------------------------

impl MuxelApp {
    /// Every shared workflow the member has a state for, as this window runs and
    /// shows it (`LibraryHub::shared_workflow_runtimes`), with each workflow's
    /// project name filled in when its project is open here.
    pub(super) fn shared_runtimes(&self) -> Vec<SharedRuntime> {
        self.library_hub
            .shared_workflow_runtimes(&self.presets)
            .into_iter()
            .map(|(state, mut workflow, status)| {
                if let Some(project) = self.workspace.project(workflow.project_id) {
                    workflow.project_name = project.name.clone();
                }
                SharedRuntime {
                    state,
                    workflow,
                    status,
                }
            })
            .collect()
    }

    /// The lists the engine is handed ([`WorkflowLists`]), as things stand now.
    pub(super) fn workflow_lists(&self) -> WorkflowLists {
        let shared = self.shared_runtimes();
        let with = |keep: fn(&SharedWorkflowStatus) -> bool| -> Vec<Workflow> {
            self.workflows
                .iter()
                .cloned()
                .chain(
                    shared
                        .iter()
                        .filter(|shared| keep(&shared.status))
                        .map(|shared| shared.workflow.clone()),
                )
                .collect()
        };
        WorkflowLists {
            unattended: with(|status| *status == SharedWorkflowStatus::On),
            startable: with(|status| {
                matches!(status, SharedWorkflowStatus::On | SharedWorkflowStatus::Off)
            }),
            all: with(|_| true),
        }
    }

    /// Whether `id` is the id a shared workflow runs under on this computer. What
    /// edits the user's own workflows by id must do nothing for one.
    pub(super) fn is_shared_run_id(&self, id: Uuid) -> bool {
        self.library_hub
            .shared_workflows
            .iter()
            .any(|state| state.run_id == id)
    }

    /// The team's name for display: the loaded library's, else the signed-in
    /// account's view of the team, else the workspace's binding, else "Team".
    pub(super) fn shared_team_name(&self, library: Uuid) -> String {
        self.library_hub
            .config(library)
            .map(|config| config.name.clone())
            .or_else(|| {
                self.cloud
                    .teams
                    .iter()
                    .find(|team| team.id == library)
                    .map(|team| team.name.clone())
            })
            .or_else(|| {
                self.workspace
                    .cloud
                    .as_ref()
                    .filter(|binding| binding.team_id == library)
                    .map(|binding| binding.team_name.clone())
            })
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| t("Team").to_string())
    }

    /// Whether `project` is open here and local, which a workflow can run in.
    pub(super) fn project_runs_workflows(&self, project: Uuid) -> bool {
        self.workspace
            .project(project)
            .is_some_and(|project| project.remote.is_none())
    }

    /// Save a change to a shared workflow's state at once, and show it. Only the
    /// workflow fields of `config.toml` are written (`persist_workflows`), and
    /// whoever made the change reloaded them first, so that it was made to the
    /// newest list.
    pub(super) fn shared_workflow_changed(&mut self, cx: &mut Context<Self>) {
        self.persist_workflows();
        self.refresh_workflows_view(cx);
        cx.notify();
    }

    /// Start the schedule of the shared workflow that runs as `run_id` from now,
    /// as switching one of the user's own workflows on does: the scheduler arms a
    /// switched-on workflow that is not armed at its next turn, so that the slots
    /// that came due while it was off never fire. The scheduler does not see a
    /// shared workflow while it is not switched on, and an old arming from before
    /// it was switched off or changed would stay, so the run file is armed here,
    /// where the switch-on is. A run in flight keeps the engine's copy of the
    /// file, which is written over this one.
    pub(super) fn arm_shared_workflow(&mut self, run_id: Uuid) {
        let Some(engine) = self.workflow_engine.as_mut() else {
            return;
        };
        let mut file = engine.store().load_runs(run_id);
        file.arm(now_at(&chrono::Local::now()).clock.now);
        if let Err(error) = engine.store().save_runs(&file) {
            log::warn!("could not arm the shared workflow {run_id}: {error:#}");
        }
        engine.forget_file(run_id);
    }

    /// A card's, or Settings' switch for a shared workflow.
    pub(super) fn switch_shared_workflow(
        &mut self,
        library: Uuid,
        item: Uuid,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        if on {
            self.switch_on_shared_workflow(library, item, cx);
        } else {
            self.switch_off_shared_workflow(library, item, cx);
        }
    }

    /// Always allowed. A run in flight is left to finish.
    pub(super) fn switch_off_shared_workflow(
        &mut self,
        library: Uuid,
        item: Uuid,
        cx: &mut Context<Self>,
    ) {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        if self.library_hub.switch_off_workflow(library, item) {
            self.shared_workflow_changed(cx);
        }
    }

    /// Switch a shared workflow on. One the member switched off, whose content is
    /// still what they approved, goes back on with its project, agents and choices
    /// as they were, with no dialog: nothing changed. In any other case the dialog
    /// shows them what the team shares now.
    pub(super) fn switch_on_shared_workflow(
        &mut self,
        library: Uuid,
        item: Uuid,
        cx: &mut Context<Self>,
    ) {
        if !self.switch_shared_workflow_back_on(library, item, cx) {
            self.open_workflow_switch_on(library, item, cx);
        }
    }

    /// The state of a shared workflow that is only switched off, and would run as it
    /// did before: nothing of it is new to the member.
    pub(super) fn unchanged_shared_workflow(
        &self,
        library: Uuid,
        item: Uuid,
    ) -> Option<SharedWorkflowState> {
        let shared = self
            .shared_runtimes()
            .into_iter()
            .find(|shared| shared.state.library == library && shared.state.item == item)
            .filter(|shared| {
                shared.status == SharedWorkflowStatus::Off
                    && self.project_runs_workflows(shared.state.project_id)
            })?;
        // What switching it on would make of it, judged as the dialog judges it.
        let mut again = shared.state.clone();
        again.enabled = true;
        let (_, status) = muxel_core::library::state::shared_workflow_runtime(
            &again,
            self.library_hub.loaded_workflow(library, item),
            true,
            &self.presets,
        );
        (status == SharedWorkflowStatus::On).then_some(shared.state)
    }

    /// Switch such a workflow on again. Returns whether it is one.
    pub(super) fn switch_shared_workflow_back_on(
        &mut self,
        library: Uuid,
        item: Uuid,
        cx: &mut Context<Self>,
    ) -> bool {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let Some(state) = self.unchanged_shared_workflow(library, item) else {
            return false;
        };
        let switched = self.library_hub.switch_on_workflow(
            library,
            item,
            &state.approved,
            state.project_id,
            state.pins,
            state.on_pass,
            state.task_on_changes,
        );
        let Ok(run_id) = switched else {
            return false;
        };
        self.arm_shared_workflow(run_id);
        self.shared_workflow_changed(cx);
        true
    }

    /// Ask before removing a shared workflow's state.
    pub(super) fn request_remove_shared_workflow(
        &mut self,
        library: Uuid,
        item: Uuid,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .library_hub
            .shared_workflow(library, item)
            .map(|state| state.name.clone())
        else {
            return;
        };
        self.request_confirm(
            t("Remove workflow?"),
            tf(
                "“{name}” will be taken off this list and its run history deleted. The team still shares it, and you can switch it on again later.",
                &[("name", &name)],
            ),
            t("Remove"),
            ConfirmAction::RemoveSharedWorkflow { library, item },
            cx,
        );
    }

    /// Remove a shared workflow's state and its run history, as deleting a workflow
    /// does. Refused while a run of it is in flight.
    pub(super) fn remove_shared_workflow_confirmed(
        &mut self,
        library: Uuid,
        item: Uuid,
        cx: &mut Context<Self>,
    ) {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let Some((run_id, name)) = self
            .library_hub
            .shared_workflow(library, item)
            .map(|state| (state.run_id, state.name.clone()))
        else {
            return;
        };
        if self
            .workflow_engine
            .as_ref()
            .is_some_and(|engine| engine.is_running(run_id))
        {
            self.add_event(
                NotifKind::Error,
                tf("Could not remove {name}", &[("name", &name)]),
                t("This workflow has a run in progress. Stop the run, then remove it.").to_string(),
            );
            cx.notify();
            return;
        }
        if self
            .library_hub
            .remove_shared_workflow(library, item)
            .is_none()
        {
            return;
        }
        if let Some(engine) = self.workflow_engine.as_mut() {
            engine.store().remove_runs(run_id);
            engine.forget_file(run_id);
        }
        self.close_workflow_dialog_of(library, item);
        self.shared_workflow_changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{alert_for, now_at};
    use crate::app::NotifKind;
    use crate::workflow_engine::Notice;
    use chrono::{TimeZone, Utc};
    use muxel_core::Uuid;
    use muxel_core::workflow::run::{
        Attention, FailReason, InterruptReason, RunOutcome, StepKind, TurnEnd,
    };

    const WORKFLOW: Uuid = Uuid::from_u128(1);
    const PANE: Uuid = Uuid::from_u128(2);
    const NAME: &str = "Nightly sweep";

    fn finished(
        outcome: RunOutcome,
        summary: &str,
        pr_url: Option<&str>,
        publish_failed: bool,
    ) -> Notice {
        Notice::Finished {
            workflow: WORKFLOW,
            name: NAME.to_string(),
            outcome,
            summary: summary.to_string(),
            pr_url: pr_url.map(str::to_string),
            publish_failed,
            pane: Some(PANE),
        }
    }

    #[test]
    fn the_clock_counts_weekdays_from_monday_and_seconds_from_midnight() {
        // 30 November 2026 is a Monday, and 6 December the Sunday after it.
        let monday = Utc.with_ymd_and_hms(2026, 11, 30, 0, 0, 1).unwrap();
        let now = now_at(&monday);
        assert_eq!(now.clock.weekday, 0);
        assert_eq!(now.clock.tod, 1);
        assert_eq!(i64::try_from(now.clock.now), Ok(monday.timestamp()));
        assert_eq!(now.ms, monday.timestamp() * 1_000);

        let sunday = Utc.with_ymd_and_hms(2026, 12, 6, 23, 59, 59).unwrap();
        let now = now_at(&sunday);
        assert_eq!(now.clock.weekday, 6);
        assert_eq!(now.clock.tod, 86_399);
    }

    #[test]
    fn the_clock_keeps_the_milliseconds() {
        let moment = Utc.timestamp_millis_opt(1_700_000_000_250).unwrap();
        let now = now_at(&moment);
        assert_eq!(now.ms, 1_700_000_000_250);
        assert_eq!(i64::try_from(now.clock.now), Ok(1_700_000_000));
    }

    #[test]
    fn a_blocked_step_wants_the_person_and_points_at_its_pane() {
        let alert = alert_for(&Notice::Blocked {
            workflow: WORKFLOW,
            name: NAME.to_string(),
            kind: StepKind::Author,
            pane: PANE,
        })
        .expect("a blocked step is reported");
        assert!(alert.title.contains(NAME));
        assert!(!alert.body.is_empty());
        assert_eq!(alert.kind, NotifKind::Blocked);
        assert!(alert.attention);
        assert_eq!(alert.focus, Some(PANE));
    }

    #[test]
    fn a_passed_run_is_good_news_unless_publishing_failed() {
        let url = "https://example.invalid/pull/1";
        let opened = alert_for(&finished(
            RunOutcome::Passed,
            "Looks good.",
            Some(url),
            false,
        ))
        .expect("reported");
        assert!(opened.title.contains(NAME));
        assert_eq!(opened.body, url);
        assert_eq!(opened.kind, NotifKind::Success);
        assert!(!opened.attention);
        assert_eq!(opened.focus, Some(PANE));

        let local =
            alert_for(&finished(RunOutcome::Passed, "Looks good.", None, false)).expect("reported");
        assert_eq!(local.body, "Looks good.");
        assert_eq!(local.kind, NotifKind::Success);
        assert!(!local.attention);

        let unpublished =
            alert_for(&finished(RunOutcome::Passed, "Looks good.", None, true)).expect("reported");
        assert!(!unpublished.body.is_empty());
        assert_ne!(unpublished.body, "Looks good.");
        assert_eq!(unpublished.kind, NotifKind::Success);
        assert!(unpublished.attention);
    }

    #[test]
    fn requested_changes_and_a_stopped_run_want_the_person() {
        let changes = alert_for(&finished(
            RunOutcome::ChangesRequested,
            "src/lib.rs:3 leaks it.",
            None,
            false,
        ))
        .expect("reported");
        assert!(changes.title.contains(NAME));
        assert_eq!(changes.body, "src/lib.rs:3 leaks it.");
        assert_eq!(changes.kind, NotifKind::Blocked);
        assert!(changes.attention);

        let stopped = RunOutcome::NeedsAttention(Attention::Step {
            kind: StepKind::Author,
            end: TurnEnd::Settled,
        });
        let with_summary =
            alert_for(&finished(stopped, "Half done.", None, false)).expect("reported");
        assert!(with_summary.title.contains(NAME));
        assert_eq!(with_summary.body, "Half done.");
        assert_eq!(with_summary.kind, NotifKind::Blocked);
        assert!(with_summary.attention);

        let without = alert_for(&finished(stopped, "", None, false)).expect("reported");
        assert!(!without.body.is_empty());
        assert_eq!(without.kind, NotifKind::Blocked);
        assert!(without.attention);
    }

    #[test]
    fn unreviewed_changes_are_news_and_a_failure_is_an_error() {
        let unreviewed =
            alert_for(&finished(RunOutcome::Unreviewed, "", None, false)).expect("reported");
        assert!(unreviewed.title.contains(NAME));
        assert!(!unreviewed.body.is_empty());
        assert_eq!(unreviewed.kind, NotifKind::Success);
        assert!(!unreviewed.attention);

        let failed = alert_for(&finished(
            RunOutcome::Failed(FailReason::Prepare),
            "",
            None,
            false,
        ))
        .expect("reported");
        assert!(failed.title.contains(NAME));
        assert_eq!(failed.kind, NotifKind::Error);
        assert!(failed.attention);
    }

    #[test]
    fn a_full_backlog_says_which_workflow_and_what_to_do() {
        let alert = alert_for(&Notice::Backlog {
            workflow: WORKFLOW,
            name: NAME.to_string(),
        })
        .expect("reported");
        assert!(alert.title.contains(NAME));
        assert!(alert.body.contains("then discard some"));
    }

    #[test]
    fn a_run_that_changed_nothing_or_was_cut_short_says_nothing() {
        for outcome in [
            RunOutcome::NoChanges,
            RunOutcome::Interrupted(InterruptReason::Stopped),
            RunOutcome::Interrupted(InterruptReason::Quit),
            RunOutcome::Interrupted(InterruptReason::Crashed),
        ] {
            assert!(alert_for(&finished(outcome, "", None, false)).is_none());
        }
    }
}

#[cfg(test)]
mod pane_tests {
    use super::{
        FixRefusal, REPORT_MAX_BYTES, delivery_fact, fix_send_refusal, place_step, resolve_verdict,
        step_instance,
    };
    use crate::workflow_engine::{StepSpawn, Ticket};
    use muxel_core::control::{
        AgentState, NewOptions, StartupBlockerKind, StartupFailure, StartupTurnState,
    };
    use muxel_core::workflow::run::{DeliveryFailure, StepKind};
    use muxel_core::workflow::step::DeliveryFact;
    use muxel_core::workflow::verdict::Verdict;
    use muxel_core::{AgentPreset, InjectionMode, Instance, PaneNode, Project, Uuid};
    use std::path::{Path, PathBuf};

    /// A folder under the system's temporary one, removed when it goes.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("muxel-workflow-host-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn report(&self) -> PathBuf {
            self.0
                .join(".muxel")
                .join("workflows")
                .join("run")
                .join("review-1-1.md")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn spawn_of(preset: AgentPreset, prompt: &str) -> StepSpawn {
        StepSpawn {
            ticket: Ticket {
                workflow: Uuid::from_u128(1),
                run: Uuid::from_u128(2),
            },
            kind: StepKind::Author,
            project: Uuid::from_u128(3),
            preset,
            pane_name: "Nightly sweep".into(),
            prompt: prompt.into(),
            auto_mode_presses: 2,
            dir: std::env::temp_dir(),
            worktree: None,
            beside: None,
        }
    }

    #[test]
    fn a_step_pane_is_built_as_a_control_task_pane() {
        let mut preset = AgentPreset::claude();
        preset.model = Some("opus".into());
        preset.model_flag = Some("--model".into());
        preset.args = vec!["--verbose".into()];
        let spawn = spawn_of(preset.clone(), "Fix the flaky test.\n\n  \n");
        let instance = step_instance(&spawn);

        assert!(instance.control_prompt);
        assert!(instance.control_created);
        assert!(instance.is_runner);
        assert_eq!(
            instance.system_prompt.as_deref(),
            Some("Fix the flaky test.")
        );
        assert_eq!(instance.injection, InjectionMode::TypeIn);
        assert_eq!(
            instance.instruction_injection,
            Some(preset.injection.clone())
        );
        assert_eq!(instance.custom_name.as_deref(), Some("Nightly sweep"));
        assert_eq!(instance.auto_mode_presses, 2);
        assert_eq!(instance.project_id, spawn.project);
        assert_eq!(instance.preset_id, Some(preset.id));
        // Left to the worktree choice and the spawn, which know where it runs.
        assert_eq!(instance.launch_dir, None);
        assert_eq!(instance.worktree_id, None);
        assert!(!instance.use_worktree);

        // Never tmux, so a run leaves no session behind.
        assert!(!instance.use_tmux);
        assert_eq!(instance.tmux_session, None);
        assert_eq!(instance.tmux_socket, None);

        // The program and arguments are the preset's, as every pane gets them.
        let plain = Instance::from_preset(spawn.project, &preset);
        assert_eq!(instance.program, plain.program);
        assert_eq!(instance.args, plain.args);
        assert!(!instance.literal_argv);
        assert_eq!(instance.args[..2], ["--model", "opus"]);
        assert_ne!(instance.id, plain.id);
    }

    #[test]
    fn a_step_pane_matches_what_ctl_new_with_a_prompt_builds() {
        let preset = AgentPreset::claude();
        let project = Project::new("webapp", std::env::temp_dir());
        let prompt = "Review the change.";
        let mut spawn = spawn_of(preset.clone(), prompt);
        spawn.project = project.id;
        spawn.auto_mode_presses = 0;
        let ours = step_instance(&spawn);
        let ctl = NewOptions {
            preset: Some(preset.name.clone()),
            prompt: Some(prompt.into()),
            name: Some(spawn.pane_name.clone()),
            ..NewOptions::default()
        }
        .instance(&project, &[preset], 0)
        .unwrap();

        // Everything but the ids and the folder, which the caller sets.
        let [mut ours, mut ctl] =
            [ours, ctl].map(|instance| serde_json::to_value(instance).unwrap());
        for value in [&mut ours, &mut ctl] {
            let fields = value.as_object_mut().unwrap();
            fields.remove("id");
            fields.remove("launch_dir");
        }
        assert_eq!(ours, ctl);
    }

    #[test]
    fn a_step_prompt_keeps_its_inner_lines_and_loses_only_trailing_space() {
        let spawn = spawn_of(AgentPreset::claude(), "First.\n\nSecond.  \n");
        assert_eq!(
            step_instance(&spawn).system_prompt.as_deref(),
            Some("First.\n\nSecond.")
        );
    }

    #[test]
    fn a_startup_task_is_judged_by_where_it_stands() {
        use DeliveryFact::{Failed, Pending, Submitted};
        let none = None;
        for blocker in [
            none,
            Some(StartupBlockerKind::FolderTrust),
            Some(StartupBlockerKind::CodexUpdate),
            Some(StartupBlockerKind::Login),
        ] {
            // A blocker means nothing before the task has failed.
            assert_eq!(
                delivery_fact(Some(StartupTurnState::Pending), blocker),
                Pending
            );
            assert_eq!(
                delivery_fact(Some(StartupTurnState::AwaitingAcceptance(5)), blocker),
                Pending
            );
            assert_eq!(
                delivery_fact(Some(StartupTurnState::Submitted(1_234)), blocker),
                Submitted { at_ms: 1_234 }
            );
            assert_eq!(
                delivery_fact(Some(StartupTurnState::Cancelled), blocker),
                Failed(DeliveryFailure::Cancelled)
            );
            // No task at all is no promise that the prompt was typed.
            assert_eq!(
                delivery_fact(None, blocker),
                Failed(DeliveryFailure::Cancelled)
            );
        }
    }

    #[test]
    fn a_failed_startup_task_says_why_and_a_blocker_says_it_first() {
        use DeliveryFact::Failed;
        let failed =
            |reason, blocker| delivery_fact(Some(StartupTurnState::Failed(reason)), blocker);
        for (reason, expected) in [
            (StartupFailure::NotReady, DeliveryFailure::NotReady),
            (StartupFailure::NotAccepted, DeliveryFailure::NotAccepted),
            (
                StartupFailure::ArgumentUnconfirmed,
                DeliveryFailure::NotAccepted,
            ),
            (StartupFailure::WriteFailed, DeliveryFailure::WriteFailed),
            (
                StartupFailure::UnsupportedProvider,
                DeliveryFailure::UnsupportedProvider,
            ),
        ] {
            assert_eq!(failed(reason, None), Failed(expected), "{reason:?}");
            for (blocker, blocked) in [
                (
                    StartupBlockerKind::FolderTrust,
                    DeliveryFailure::FolderTrust,
                ),
                (
                    StartupBlockerKind::CodexUpdate,
                    DeliveryFailure::AgentUpdate,
                ),
                (StartupBlockerKind::Login, DeliveryFailure::Login),
            ] {
                assert_eq!(
                    failed(reason, Some(blocker)),
                    Failed(blocked),
                    "{reason:?} {blocker:?}"
                );
            }
        }
    }

    const EVERY_STATE: [Option<AgentState>; 9] = [
        None,
        Some(AgentState::Working),
        Some(AgentState::Idle),
        Some(AgentState::Blocked),
        Some(AgentState::Done),
        Some(AgentState::Exited),
        Some(AgentState::Starting),
        Some(AgentState::NotRunning),
        Some(AgentState::Failed),
    ];

    #[test]
    fn a_fix_goes_only_to_an_idle_agent_with_an_empty_composer() {
        for state in EVERY_STATE {
            let idle = matches!(state, Some(AgentState::Idle | AgentState::Done));
            let blocked = state == Some(AgentState::Blocked);
            for (draft, hidden) in [(false, false), (true, false), (false, true), (true, true)] {
                let expected = if blocked || (idle && hidden) {
                    Some(FixRefusal::Asking)
                } else if idle && !draft {
                    None
                } else {
                    Some(FixRefusal::Busy)
                };
                assert_eq!(
                    fix_send_refusal(state, draft, hidden, true, false, true, true),
                    expected,
                    "{state:?}, draft: {draft}, prompt hidden: {hidden}"
                );
            }
            // Where muxel can't read the box, it doesn't wait for an answer.
            let expected = (!idle).then_some(FixRefusal::Busy);
            assert_eq!(
                fix_send_refusal(state, false, false, false, false, true, true),
                expected,
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_fix_is_never_typed_into_a_shell_an_unverified_agent_or_several_lines() {
        for state in EVERY_STATE {
            for busy in [false, true] {
                // These outrank everything the pane shows.
                for (fallback_shell, verified, single_line) in [
                    (true, true, true),
                    (false, false, true),
                    (false, true, false),
                    (true, false, false),
                ] {
                    assert_eq!(
                        fix_send_refusal(
                            state,
                            busy,
                            busy,
                            true,
                            fallback_shell,
                            verified,
                            single_line
                        ),
                        Some(FixRefusal::Never),
                        "{state:?}, shell: {fallback_shell}, verified: {verified}, one line: {single_line}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_report_file_decides_the_verdict_and_is_kept_as_written() {
        for (text, verdict) in [
            ("VERDICT: PASS\nLooks good.\n", Verdict::Pass),
            ("VERDICT: CHANGES\n1. src/a.rs:3 leaks.\n", Verdict::Changes),
            ("**Verdict:** pass", Verdict::Pass),
            // No verdict on the first line is none, whatever follows.
            ("Looks good.\nVERDICT: PASS\n", Verdict::Missing),
            ("VERDICT: MAYBE\n", Verdict::Missing),
        ] {
            let scratch = Scratch::new();
            put(&scratch.report(), text);
            // What the reviewer said in its reply does not outvote its file.
            let reply = Some("All fine.\nVERDICT: PASS".to_string());
            assert_eq!(
                resolve_verdict(&scratch.report(), reply),
                (verdict, text.to_string()),
                "{text:?}"
            );
            assert_eq!(std::fs::read_to_string(scratch.report()).unwrap(), text);
        }
    }

    #[test]
    fn a_blank_report_falls_back_to_the_reply_and_is_filled_in() {
        let scratch = Scratch::new();
        put(&scratch.report(), " \n\t\n");
        let reply = "Two problems.\nVERDICT: CHANGES".to_string();
        let (verdict, report) = resolve_verdict(&scratch.report(), Some(reply.clone()));
        assert_eq!(verdict, Verdict::Changes);
        assert_eq!(report, format!("VERDICT: CHANGES\n\n{reply}\n"));
        assert_eq!(std::fs::read_to_string(scratch.report()).unwrap(), report);

        // With no reply to go on, a blank report is no verdict and stays blank.
        let scratch = Scratch::new();
        put(&scratch.report(), "\n");
        assert_eq!(
            resolve_verdict(&scratch.report(), None),
            (Verdict::Missing, String::new())
        );
        assert_eq!(std::fs::read_to_string(scratch.report()).unwrap(), "\n");
    }

    #[test]
    fn a_reply_with_a_verdict_is_written_out_with_the_verdict_first() {
        for (reply, line, verdict) in [
            (
                "Nothing to fix.\nVERDICT: PASS",
                "VERDICT: PASS",
                Verdict::Pass,
            ),
            (
                "Found one.\n**Verdict:** changes requested.\n",
                "VERDICT: CHANGES",
                Verdict::Changes,
            ),
        ] {
            let scratch = Scratch::new();
            // Its folder is made as needed.
            assert!(!scratch.report().parent().unwrap().exists());
            let (found, report) = resolve_verdict(&scratch.report(), Some(reply.to_string()));
            assert_eq!(found, verdict, "{reply:?}");
            assert!(report.starts_with(&format!("{line}\n\n")), "{report:?}");
            assert!(report.contains(reply.trim()), "{report:?}");
            assert_eq!(std::fs::read_to_string(scratch.report()).unwrap(), report);
            // What a later reader of the file makes of it.
            assert_eq!(
                muxel_core::workflow::verdict::verdict_from_report(&report),
                verdict
            );
        }
    }

    #[test]
    fn a_reply_without_a_clear_verdict_writes_nothing() {
        for reply in [
            "I looked around.",
            "",
            "VERDICT: PASS\nVERDICT: CHANGES",
            "VERDICT: FAIL",
        ] {
            let scratch = Scratch::new();
            assert_eq!(
                resolve_verdict(&scratch.report(), Some(reply.to_string())),
                (Verdict::Missing, reply.to_string()),
                "{reply:?}"
            );
            assert!(!scratch.report().exists(), "{reply:?}");
            assert!(!scratch.report().parent().unwrap().exists(), "{reply:?}");
        }
    }

    #[test]
    fn with_neither_a_report_nor_a_reply_there_is_no_verdict() {
        let scratch = Scratch::new();
        assert_eq!(
            resolve_verdict(&scratch.report(), None),
            (Verdict::Missing, String::new())
        );
        assert!(!scratch.report().exists());
    }

    #[test]
    fn a_report_over_the_limit_is_read_only_up_to_it() {
        let scratch = Scratch::new();
        let limit = usize::try_from(REPORT_MAX_BYTES).unwrap();
        let mut text = String::from("VERDICT: CHANGES\n");
        text.push_str(&"x".repeat(limit + 4_096 - text.len()));
        put(&scratch.report(), &text);
        let (verdict, report) = resolve_verdict(&scratch.report(), None);
        assert_eq!(verdict, Verdict::Changes);
        assert_eq!(report.len(), limit);
        assert!(text.starts_with(&report));
        // The file itself is untouched.
        assert_eq!(
            std::fs::metadata(scratch.report()).unwrap().len() as usize,
            text.len()
        );

        // A cut through a multi-byte character costs only that character.
        let mut text = String::from("VERDICT: PASS\n");
        text.push_str(&"é".repeat(limit));
        put(&scratch.report(), &text);
        let (verdict, report) = resolve_verdict(&scratch.report(), None);
        assert_eq!(verdict, Verdict::Pass);
        assert!(report.starts_with("VERDICT: PASS\n"));
        assert!(report.len() <= limit + 2);
    }

    #[test]
    fn a_report_that_is_a_folder_is_no_report_and_is_never_overwritten() {
        let scratch = Scratch::new();
        std::fs::create_dir_all(scratch.report()).unwrap();
        let reply = "VERDICT: PASS".to_string();
        assert_eq!(
            resolve_verdict(&scratch.report(), Some(reply.clone())),
            (Verdict::Missing, reply)
        );
        assert!(scratch.report().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_report_that_is_a_link_is_neither_read_nor_written_through() {
        let scratch = Scratch::new();
        let elsewhere = scratch.0.join("elsewhere.txt");
        put(&elsewhere, "VERDICT: PASS\nnot a report\n");
        put(&scratch.0.join("keep.txt"), "");
        std::fs::create_dir_all(scratch.report().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, scratch.report()).unwrap();

        // Not read: what it points at is not the reviewer's verdict.
        assert_eq!(
            resolve_verdict(&scratch.report(), None),
            (Verdict::Missing, String::new())
        );
        // Not written through: the file it points at stays as it was.
        let reply = "VERDICT: CHANGES".to_string();
        assert_eq!(
            resolve_verdict(&scratch.report(), Some(reply.clone())),
            (Verdict::Missing, reply)
        );
        assert_eq!(
            std::fs::read_to_string(&elsewhere).unwrap(),
            "VERDICT: PASS\nnot a report\n"
        );
    }

    #[test]
    fn a_reviewer_joins_its_authors_tab_group_without_becoming_the_active_tab() {
        let (author, reviewer) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let mut layout = Some(PaneNode::leaf(author));
        assert!(place_step(&mut layout, Some(author), reviewer));
        let layout = layout.unwrap();
        let (tabs, active) = layout.tabs().expect("one group");
        assert_eq!(tabs, [author, reviewer]);
        assert_eq!(tabs[active], author);
    }

    #[test]
    fn a_pane_with_nowhere_to_join_goes_after_the_last_leaf() {
        let (first, last, step) = (
            Uuid::from_u128(10),
            Uuid::from_u128(11),
            Uuid::from_u128(12),
        );
        let seeded = || {
            let mut layout = Some(PaneNode::leaf(first));
            assert!(muxel_core::split(
                &mut layout,
                first,
                muxel_core::SplitDirection::Horizontal,
                last
            ));
            layout
        };
        // An author has no pane to join; a reviewer's author may be gone.
        for beside in [None, Some(Uuid::from_u128(99))] {
            let mut layout = seeded();
            assert!(place_step(&mut layout, beside, step), "{beside:?}");
            let layout = layout.unwrap();
            assert_eq!(layout.last_instance(), Some(step));
            for old in [first, last] {
                let group = layout.leaf_containing(old).unwrap();
                assert_eq!(group.tabs().unwrap().0, [old], "{beside:?}");
            }
        }
    }

    #[test]
    fn a_step_pane_seeds_an_empty_project_and_never_replaces_a_layout() {
        let step = Uuid::from_u128(12);
        for beside in [None, Some(Uuid::from_u128(99))] {
            let mut layout = None;
            assert!(place_step(&mut layout, beside, step));
            assert_eq!(layout.unwrap().tabs().unwrap().0, [step]);
        }
    }
}
