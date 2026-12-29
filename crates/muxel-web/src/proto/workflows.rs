//! Workflows: their cards, their runs, and those that a team shares.

use super::Repo;
use muxel_core::library::{WorkflowContent, WorkflowPin};
use muxel_core::workflow::Workflow;
use muxel_core::workflow::templates::WorkflowTemplate;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The Workflows view.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Workflows {
    pub paused: bool,
    /// In the order to show them: first what needs somebody.
    pub cards: Vec<WorkflowCard>,
    pub templates: Vec<Starter>,
    /// What a team shares and nobody switched on here yet.
    pub offers: Vec<TeamOffer>,
    /// The presets that a step can run on.
    pub agents: Vec<Uuid>,
    /// Whether a workflow can file tasks.
    pub tasks: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkflowCard {
    pub id: Uuid,
    pub name: String,
    /// The project, and where in it the agents work.
    pub place: String,
    /// Its project is open in this window, which then runs it.
    pub here: bool,
    pub on: bool,
    /// When it runs, and what comes of that next.
    pub schedule: String,
    /// It is switched on and can't run.
    pub stuck: bool,
    pub state: StepState,
    pub steps: Vec<WorkflowStep>,
    pub running: bool,
    /// Can be started by hand now.
    pub can_run: bool,
    /// What goes on with it now.
    pub now: Option<String>,
    pub last: Option<LastRun>,
    /// Why it didn't run when it was due since.
    pub skipped: Option<String>,
    /// The last result can be put away.
    pub can_dismiss: bool,
    /// Where an agent of its run is.
    pub pane: Option<Uuid>,
    /// What its last run changed.
    pub changes: Option<Repo>,
    pub pull_request: Option<String>,
    /// How many runs there are to read about.
    pub runs: usize,
    pub team: Option<TeamCard>,
}

/// How things stand, which gives a card and a step its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum StepState {
    Running,
    /// An agent waits for the user.
    Waiting,
    Failed,
    ChangesWanted,
    Passed,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkflowStep {
    pub label: String,
    /// A command, and not an agent.
    pub command: bool,
    /// Its agent isn't on this computer.
    pub missing: bool,
    pub state: StepState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Tone {
    Success,
    Warning,
    Danger,
    Neutral,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LastRun {
    pub outcome: String,
    pub tone: Tone,
    /// When it was, and how many files it changed.
    pub facts: Vec<String>,
    /// The command that ended it.
    pub failed: Option<String>,
    /// What the agent said of it, or what there is to do.
    pub said: Option<String>,
}

/// The newest runs of a workflow, the latest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkflowRuns {
    pub runs: Vec<WorkflowRun>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkflowRun {
    pub id: Uuid,
    pub outcome: String,
    pub tone: Tone,
    /// When it was, how long it took and what started it.
    pub facts: Vec<String>,
    pub steps: Vec<RunStep>,
    pub note: Option<String>,
    pub changes: Option<Repo>,
    pub pull_request: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RunStep {
    pub text: String,
    /// What a command printed.
    pub output: Option<String>,
}

/// A workflow to start from.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Starter {
    pub template: WorkflowTemplate,
    pub name: String,
    pub text: String,
}

/// What a new workflow is made from. It isn't saved yet then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum WorkflowFrom {
    Nothing {
        project: Uuid,
    },
    Template {
        project: Uuid,
        template: WorkflowTemplate,
    },
    Copy {
        of: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NewWorkflow {
    pub workflow: Workflow,
}

/// Which workflow of a team.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TeamItem {
    pub library: Uuid,
    pub item: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TeamOffer {
    pub of: TeamItem,
    pub name: String,
    pub team: String,
}

/// What the card of a team's workflow has besides.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TeamCard {
    pub of: TeamItem,
    pub team: String,
    /// Why it isn't on.
    pub said: Option<String>,
    /// That is only because somebody here switched it off.
    pub off: bool,
    /// It can go on again as it was, with nothing new to read.
    pub unchanged: bool,
    /// The team still shares it, so there is something to read.
    pub shared: bool,
}

/// All of a team's workflow, to read before it is switched on.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TeamWorkflow {
    pub name: String,
    pub team: String,
    pub content: WorkflowContent,
    /// Tells this content from any other.
    pub version: String,
    pub schedule: String,
    /// What is different from what was switched on before.
    pub changes: Option<String>,
    /// What was picked for it before.
    pub project: Option<Uuid>,
    pub agents: Vec<WorkflowPin>,
    pub draft_pr: bool,
    pub file_task: bool,
}

/// What whoever switches a team's workflow on decides.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TeamPicks {
    /// The [`TeamWorkflow::version`] that was read.
    pub version: String,
    pub project: Uuid,
    /// For the steps whose agent isn't on this computer.
    pub agents: Vec<WorkflowPin>,
    pub draft_pr: bool,
    pub file_task: bool,
}
