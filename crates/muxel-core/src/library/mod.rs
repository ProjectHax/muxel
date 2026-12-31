//! Team libraries: shared snippets, runners and loops read from a git
//! repository's `muxel-library.toml`, and a muxel Cloud team's shared
//! snippets, runners, loops and workflows (workflows come only from muxel
//! Cloud: a git library's parser never fills them).

pub mod config;
pub mod hub;
pub mod menu;
pub mod parse;
pub mod resolve;
pub mod resync;
pub mod sanitize;
pub mod state;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use self::sanitize::sanitize;
use crate::cloud::items::{
    WORKFLOW_ITEM_VERSION, WorkflowCommandItem, WorkflowItem, WorkflowReviewItem, WorkflowStepItem,
};
use crate::workflow::{
    CommandSlot, CommandStep, DEFAULT_STEP_TIMEOUT_MINUTES, MAX_COMMANDS, MAX_REVIEW_STEPS, OnPass,
    WorkflowProblem, WorkflowSchedule,
};
use crate::{LoopSchedule, PostRunAction, launch_value_ok};

// --- Fixed parameters of team libraries ---

/// File read from the root of each library clone.
pub const LIBRARY_FILE: &str = "muxel-library.toml";
/// Seconds between automatic update attempts of one library.
pub const PULL_INTERVAL_SECS: u64 = 300;
/// Time limit of a clone, and of a whole re-sync.
pub const GIT_TIMEOUT_CLONE_SECS: u64 = 120;
pub const GIT_TIMEOUT_PULL_SECS: u64 = 60;
/// Total time limit of the local-changes check before a re-sync.
pub const RESYNC_CHECK_TIMEOUT_SECS: u64 = GIT_TIMEOUT_PULL_SECS;
/// Largest fraction of the window height a drop-down list may take.
pub const MENU_LIST_MAX_FRACTION: f32 = 0.6;
/// Margin, in px, kept between a drop-down and the window edges.
pub const MENU_WINDOW_MARGIN: f32 = 8.0;

// --- Persisted types (stored in `Settings`, never in `workspace.json`) ---

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryConfig {
    /// Name of the clone directory, `LIB_DIR/<id>`.
    pub id: Uuid,
    /// Trimmed repository URL. Immutable once added.
    pub url: String,
    /// Trimmed branch; `""` = the remote's default branch.
    #[serde(default)]
    pub branch: String,
    /// Trimmed display name; `""` = derived from the URL.
    #[serde(default)]
    pub name: String,
    /// Unix seconds of the last successful clone / pull / re-sync.
    #[serde(default)]
    pub last_pull_ok: Option<u64>,
}

/// The watched fields of a shared runner: a change to any of them needs a
/// new confirmation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerContent {
    pub prompt: String,
    /// Sanitized literal preset name; `None` = the toolbar's agent at run time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub auto_mode_presses: u8,
    #[serde(default)]
    pub placement: crate::RunnerPlacement,
    #[serde(default)]
    pub require_input: bool,
}

/// The watched fields of a shared loop: a change to any of them switches the
/// loop off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoopContent {
    pub prompt: String,
    /// Sanitized literal preset name; `None` = the user pins an agent when
    /// turning the loop on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub auto_mode_presses: u8,
    pub schedule: LoopSchedule,
    pub post_run: PostRunAction,
}

/// A switched-on shared loop. It exists if and only if the loop is on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharedLoopState {
    pub library: Uuid,
    pub name: String,
    /// Stable id used in `running_loops`, so runs do not stack.
    pub run_id: Uuid,
    pub project_id: Uuid,
    #[serde(default)]
    pub last_run: Option<u64>,
    pub approved: LoopContent,
    /// The local preset picked in the turn-on dialog of a loop without
    /// `preset`. Not part of the approved content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_preset_id: Option<Uuid>,
}

/// A shared runner the user confirmed, with the content confirmed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharedRunnerConfirmation {
    pub library: Uuid,
    pub name: String,
    pub confirmed: RunnerContent,
}

fn default_step_timeout_minutes() -> u32 {
    DEFAULT_STEP_TIMEOUT_MINUTES
}

/// The agent behind one step of a shared workflow: the watched half of
/// [`WorkflowStepItem`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkflowStepContent {
    /// Sanitized literal preset name. Never empty in content read from a team
    /// item; the local preset it resolves to is chosen on this computer.
    #[serde(default)]
    pub preset: String,
    /// Model to launch with instead of the preset's own; passed
    /// [`launch_value_ok`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort to launch with instead of the preset's own; passed
    /// [`launch_value_ok`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub auto_mode_presses: u8,
}

/// One review step of a shared workflow.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkflowReviewContent {
    /// Identity of the step: what a [`WorkflowPin`] points at, and what survives
    /// a rename or a reorder.
    #[serde(default)]
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub agent: WorkflowStepContent,
    #[serde(default)]
    pub prompt: String,
}

/// The watched fields of a shared workflow: a change to any of them switches
/// it off until the member approves what it now says. What a team copy does
/// not carry (where it runs, whether it opens pull requests, files tasks or
/// chains) is the member's choice, kept in [`SharedWorkflowState`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkflowContent {
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub author: WorkflowStepContent,
    #[serde(default)]
    pub reviews: Vec<WorkflowReviewContent>,
    /// The command steps, as sanitized when read: the text shown to the member
    /// and run on their computer are this same text. Left out of the saved copy
    /// when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandStep>,
    #[serde(default)]
    pub max_fix_rounds: u8,
    #[serde(default)]
    pub schedule: WorkflowSchedule,
    #[serde(default)]
    pub only_when_changed: bool,
    #[serde(default)]
    pub max_runs_per_day: u32,
    /// Defaults to the wire format's default, not 0, which a run would read as
    /// "give up at once".
    #[serde(default = "default_step_timeout_minutes")]
    pub step_timeout_minutes: u32,
    #[serde(default)]
    pub keep_panes: bool,
}

impl Default for WorkflowContent {
    /// The content of a team item with nothing set. Never equal to content read
    /// from a team item, whose author names a preset.
    fn default() -> Self {
        Self {
            prompt: String::new(),
            author: WorkflowStepContent::default(),
            reviews: Vec::new(),
            commands: Vec::new(),
            max_fix_rounds: 0,
            schedule: WorkflowSchedule::default(),
            only_when_changed: false,
            max_runs_per_day: 0,
            step_timeout_minutes: DEFAULT_STEP_TIMEOUT_MINUTES,
            keep_panes: false,
        }
    }
}

impl WorkflowStepContent {
    /// The step's agent, or `None` when the item must be discarded: no preset
    /// name, or a model or effort that [`launch_value_ok`] refuses.
    fn from_item(item: WorkflowStepItem) -> Option<Self> {
        let WorkflowStepItem {
            preset_name,
            model,
            effort,
            auto_mode_presses,
        } = item;
        let preset = sanitize(&preset_name?).trim().to_string();
        if preset.is_empty() {
            return None;
        }
        // Checked as sent, like a personal workflow's `validate` does: a value
        // with a hidden character is refused, not cleaned. What passes holds
        // only `[A-Za-z0-9._:/@+-]`, so `sanitize` changes nothing; it is
        // called so that no string reaches the content unsanitized.
        let launch_value = |value: Option<String>| match value {
            None => Some(None),
            Some(value) if launch_value_ok(&value) => Some(Some(sanitize(&value))),
            Some(_) => None,
        };
        Some(Self {
            preset,
            model: launch_value(model)?,
            effort: launch_value(effort)?,
            // Not clamped: `apply_workflow` takes it as sent too, and
            // `Workflow::validate` is what refuses a value over the limit.
            auto_mode_presses,
        })
    }
}

impl WorkflowReviewContent {
    fn from_item(item: WorkflowReviewItem) -> Option<Self> {
        let WorkflowReviewItem {
            id,
            name,
            agent,
            prompt,
        } = item;
        Some(Self {
            id,
            name: sanitize(&name).trim().to_string(),
            agent: WorkflowStepContent::from_item(agent)?,
            prompt: sanitize(&prompt),
        })
    }
}

/// A team's command step as the member will see and approve it, or `None` when it
/// has nothing to run once sanitized. The name is sanitized and trimmed. The
/// command is sanitized and nothing more, so the text that is shown is the text
/// that runs. Its length, its time limit and where it runs are kept as sent:
/// [`crate::workflow::Workflow::validate`] refuses a value out of range, as it
/// does for a personal workflow.
fn command_from_item(item: WorkflowCommandItem) -> Option<CommandStep> {
    let WorkflowCommandItem {
        id,
        name,
        command,
        before,
        timeout_minutes,
        stop_on_failure,
    } = item;
    let command = sanitize(&command);
    if command.trim().is_empty() {
        return None;
    }
    Some(CommandStep {
        id,
        name: sanitize(&name).trim().to_string(),
        command,
        before,
        timeout_minutes,
        stop_on_failure,
    })
}

impl WorkflowContent {
    /// A team's shared workflow as the member will see and approve it: the
    /// sanitized name and the watched content. `None` discards the item:
    /// written by a newer muxel, no name, a step with no preset name, a model
    /// or effort that fails [`launch_value_ok`], more than [`MAX_REVIEW_STEPS`]
    /// reviews, or a problem with the command steps: more than [`MAX_COMMANDS`],
    /// one with nothing to run once sanitized, two with the same id or one with no
    /// id, or one that runs before a review step the item does not have.
    ///
    /// Every other numeric limit (`max_fix_rounds`, `auto_mode_presses`, the
    /// interval minimums, a time of day) is kept as sent, as `apply_workflow`
    /// keeps it for a personal item: [`crate::workflow::Workflow::validate`] is
    /// what refuses a value out of range, so a team copy and a personal copy of
    /// the same item behave alike.
    ///
    /// Every field of the item is named below, so a field added to the wire
    /// format does not compile until it is decided whether it is watched or
    /// dropped.
    pub fn from_item(item: WorkflowItem) -> Option<(String, WorkflowContent)> {
        let WorkflowItem {
            v,
            name,
            // Dropped: a team copy never says where it runs. The member picks
            // the project when switching it on (`SharedWorkflowState::project_id`),
            // and a copy that carries one is not trusted to.
            project_key: _,
            prompt,
            author,
            reviews,
            commands,
            max_fix_rounds,
            // Dropped: a shared workflow always runs in its own worktree, never
            // in the project folder; a copy that asks otherwise is not trusted to.
            isolation: _,
            schedule,
            only_when_changed,
            max_runs_per_day,
            step_timeout_minutes,
            // Dropped: a team copy never opens pull requests. The member decides
            // when switching it on (`SharedWorkflowState::on_pass`), and a copy
            // that asks for one is not trusted to.
            on_pass: _,
            // Dropped: a team copy never files tasks. The member decides when
            // switching it on (`SharedWorkflowState::task_on_changes`), and a
            // copy that asks for them is not trusted to.
            task_on_changes: _,
            keep_panes,
            // Dropped: a team copy never chains after another workflow, and a
            // copy that does is not trusted to.
            after: _,
        } = item;
        if v > WORKFLOW_ITEM_VERSION
            || reviews.len() > MAX_REVIEW_STEPS
            || commands.len() > MAX_COMMANDS
        {
            return None;
        }
        let name = sanitize(&name).trim().to_string();
        if name.is_empty() {
            return None;
        }
        let author = WorkflowStepContent::from_item(author)?;
        let reviews = reviews
            .into_iter()
            .map(WorkflowReviewContent::from_item)
            .collect::<Option<Vec<_>>>()?;
        // A member's choice of agent for a review is kept by the review's id,
        // so each needs one of its own.
        let mut ids = std::collections::HashSet::new();
        if reviews.iter().any(|r| r.id.is_nil() || !ids.insert(r.id)) {
            return None;
        }
        let commands = commands
            .into_iter()
            .map(command_from_item)
            .collect::<Option<Vec<_>>>()?;
        // A command is told from another, as the workflow changes, by its id, so
        // each needs one of its own. One that runs before a review needs that
        // review to be there.
        let mut command_ids = std::collections::HashSet::new();
        let runs_before_a_missing_review = |command: &CommandStep| match command.before {
            CommandSlot::Review { id } => !ids.contains(&id),
            CommandSlot::Author | CommandSlot::End => false,
        };
        if commands
            .iter()
            .any(|c| c.id.is_nil() || !command_ids.insert(c.id) || runs_before_a_missing_review(c))
        {
            return None;
        }
        Some((
            name,
            WorkflowContent {
                prompt: sanitize(&prompt),
                author,
                reviews,
                commands,
                max_fix_rounds,
                schedule,
                only_when_changed,
                max_runs_per_day,
                step_timeout_minutes,
                keep_panes,
            },
        ))
    }
}

/// Which watched field of a shared workflow differs from what the member
/// approved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowChange {
    Prompt,
    /// The author's agent: preset, model, effort or auto-mode presses.
    Author,
    /// The review steps: their agents, prompts, names, order or count.
    Reviews,
    /// The command steps: what they run, their names, where they run, their
    /// time limits, whether a failure ends the run, their order or count.
    Commands,
    FixRounds,
    Schedule,
    OnlyWhenChanged,
    RunsPerDay,
    StepTimeout,
    KeepPanes,
}

/// What differs between the approved content and the content now, in the order
/// of [`WorkflowChange`], each at most once. Empty exactly when the two are
/// equal.
///
/// Both sides are destructured with every field named, so a field added to
/// [`WorkflowContent`] does not compile until it is compared here.
pub fn content_changes(approved: &WorkflowContent, now: &WorkflowContent) -> Vec<WorkflowChange> {
    let WorkflowContent {
        prompt: old_prompt,
        author: old_author,
        reviews: old_reviews,
        commands: old_commands,
        max_fix_rounds: old_fix_rounds,
        schedule: old_schedule,
        only_when_changed: old_only_when_changed,
        max_runs_per_day: old_runs_per_day,
        step_timeout_minutes: old_step_timeout,
        keep_panes: old_keep_panes,
    } = approved;
    let WorkflowContent {
        prompt: new_prompt,
        author: new_author,
        reviews: new_reviews,
        commands: new_commands,
        max_fix_rounds: new_fix_rounds,
        schedule: new_schedule,
        only_when_changed: new_only_when_changed,
        max_runs_per_day: new_runs_per_day,
        step_timeout_minutes: new_step_timeout,
        keep_panes: new_keep_panes,
    } = now;
    [
        (old_prompt != new_prompt, WorkflowChange::Prompt),
        (old_author != new_author, WorkflowChange::Author),
        (old_reviews != new_reviews, WorkflowChange::Reviews),
        (old_commands != new_commands, WorkflowChange::Commands),
        (old_fix_rounds != new_fix_rounds, WorkflowChange::FixRounds),
        (old_schedule != new_schedule, WorkflowChange::Schedule),
        (
            old_only_when_changed != new_only_when_changed,
            WorkflowChange::OnlyWhenChanged,
        ),
        (
            old_runs_per_day != new_runs_per_day,
            WorkflowChange::RunsPerDay,
        ),
        (
            old_step_timeout != new_step_timeout,
            WorkflowChange::StepTimeout,
        ),
        (old_keep_panes != new_keep_panes, WorkflowChange::KeepPanes),
    ]
    .into_iter()
    .filter_map(|(differs, change)| differs.then_some(change))
    .collect()
}

/// The local agent a member chose for one step of a shared workflow whose named
/// preset does not exist on this computer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkflowPin {
    /// The review step it is for; `None` is the author step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Uuid>,
    pub preset_id: Uuid,
}

/// A shared workflow this member has switched on at least once. Unlike a shared
/// loop's state it outlives being switched off: it is created the first time the
/// workflow is switched on and stays, with `enabled: false`, when the member
/// switches it off or the team changes the content, so the run history, the
/// worktrees kept from earlier runs and the "changed since you approved"
/// comparison survive. Only the member removing it deletes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharedWorkflowState {
    pub library: Uuid,
    /// The team item's id: the identity of a shared workflow, not its name, so
    /// a rename is not a new workflow.
    pub item: Uuid,
    /// The team's current name for it; follows a rename.
    #[serde(default)]
    pub name: String,
    /// The id the run engine and the run-history file use for this workflow on
    /// this computer. Random, made once, kept as long as this state exists.
    #[serde(default = "Uuid::new_v4")]
    pub run_id: Uuid,
    /// The project it runs in, chosen by the member. Nil never runs.
    #[serde(default)]
    pub project_id: Uuid,
    /// Whether the member has it switched on. False after the member switches
    /// it off, or after the team changed the content.
    #[serde(default)]
    pub enabled: bool,
    /// The content the member saw and approved when switching it on.
    #[serde(default)]
    pub approved: WorkflowContent,
    /// Local agents for steps whose named preset does not exist here. Not part
    /// of the approved content.
    #[serde(default)]
    pub pins: Vec<WorkflowPin>,
    /// What happens when every review passes: the member's choice, never the
    /// team's.
    #[serde(default)]
    pub on_pass: OnPass,
    /// File a task when a run ends with changes still requested: the member's
    /// choice, never the team's.
    #[serde(default)]
    pub task_on_changes: bool,
}

// --- Domain types (not persisted) ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LibKind {
    Snippet,
    Runner,
    Loop,
}

/// Identity of a library item: library, table and sanitized name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LibItemKey {
    pub library: Uuid,
    pub kind: LibKind,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibSnippet {
    pub name: String,
    pub text: String,
    pub submit: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LibRunner {
    pub name: String,
    pub content: RunnerContent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LibLoop {
    pub name: String,
    pub content: LoopContent,
}

/// A team's shared workflow, as read from muxel Cloud.
#[derive(Clone, Debug, PartialEq)]
pub struct LibWorkflow {
    /// The team item's id: the identity of a shared workflow, so a rename is
    /// not a new workflow.
    pub id: Uuid,
    pub name: String,
    pub content: WorkflowContent,
}

/// What switching a shared workflow off because of a change did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowSwitchedOff {
    pub name: String,
    /// What differs from what the member approved; never empty.
    pub changes: Vec<WorkflowChange>,
}

/// Where a shared workflow stands on this computer; see
/// [`state::shared_workflow_runtime`] for the order it is decided in.
#[derive(Clone, Debug, PartialEq)]
pub enum SharedWorkflowStatus {
    /// Switched on, approved and able to run.
    On,
    /// The member switched it off, or it was switched off and the content now
    /// equals what they approved.
    Off,
    /// The loaded content differs from what the member approved.
    Changed(Vec<WorkflowChange>),
    /// No longer shared: not in the loaded library.
    Gone,
    /// The library's items are not loaded, or its file is in error.
    Unavailable,
    /// The first step whose agent resolves neither by name nor by pin
    /// (`review: None` is the author).
    NoAgent { review: Option<Uuid> },
    /// The runtime workflow fails [`crate::workflow::Workflow::validate`].
    Invalid(Vec<WorkflowProblem>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedLibrary {
    pub snippets: Vec<LibSnippet>,
    pub runners: Vec<LibRunner>,
    pub loops: Vec<LibLoop>,
    /// Only muxel Cloud teams share workflows: a git library's parser never
    /// fills this.
    pub workflows: Vec<LibWorkflow>,
    pub discarded: usize,
    /// The first discarded item, in report order (see [`parse::parse_library`]).
    pub first_discard: Option<ItemIssue>,
    pub warnings: usize,
    pub first_warning: Option<LibWarning>,
}

/// Why one item (or a whole table key) was discarded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemIssue {
    pub table: LibKind,
    /// 1-based position in its array; `0` for [`IssueKind::TableNotArray`].
    pub position: usize,
    /// The item's name, when it has a usable one; `None` for `TableNotArray`.
    pub name: Option<String>,
    pub problem: IssueKind,
}

/// The problem that discarded an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueKind {
    /// The whole key is not an array of tables (any non-table element included).
    TableNotArray,
    MissingName,
    WrongType {
        field: String,
        expected: &'static str,
    },
    OutOfRange {
        field: String,
    },
    UnknownScheduleKind(String),
    UnknownPostRun(String),
    UnknownPlacement(String),
    DuplicateName,
}

/// A non-fatal finding while reading a library file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibWarning {
    UnknownField {
        table: LibKind,
        position: usize,
        field: String,
    },
    UnknownTable(String),
}

/// Why the library file could not be read at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileError {
    Missing,
    /// There, but not a regular file — a symlink, say, which a repo could point
    /// anywhere on this machine.
    NotAFile,
    NotUtf8,
    Unreadable(String),
    Syntax {
        line: Option<usize>,
        detail: String,
    },
}

/// Why a git operation on a library failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitFailure {
    /// The `git` executable could not be found.
    NotFound,
    /// The operation exceeded its time limit.
    TimedOut { secs: u64 },
    /// git ran and failed.
    Failed { detail: String },
    /// A filesystem operation around git failed.
    Io { detail: String },
    /// The library's clone folder exists but is not a git clone (no `.git`):
    /// not pulled, and not deleted to clone it again.
    NotAClone,
    /// A re-sync could neither move the new clone into place nor move the
    /// previous clone back; the previous clone is left as `leftover`.
    ResyncRestoreFailed {
        replace: String,
        restore: String,
        leftover: String,
    },
}

/// How an item's `preset` resolves against the local presets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetResolution {
    /// The file names no preset. What that means is up to the caller: a
    /// runner uses the toolbar's selection, a loop the agent pinned for it.
    Unnamed,
    Preset(Uuid),
    NotFound(String),
}

/// Why a switched-on shared loop's agent does not resolve when it is about
/// to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopOffReason {
    PresetNotFound(String),
    /// No `preset`, and the pinned preset is no longer in `Settings.presets`.
    PinnedPresetDeleted,
    /// No `preset` and no pinned preset (an older saved state).
    NoAgentPinned,
}

#[cfg(test)]
mod tests {
    use super::{LibraryConfig, LoopContent, SharedLoopState};
    use crate::{LoopSchedule, PostRunAction, Settings};
    use uuid::Uuid;

    /// A `config.toml` as written before team libraries existed.
    const OLD_SETTINGS_TOML: &str = r#"
default_use_tmux = false
theme = "One Dark"
font_size = 15.0

[[snippets]]
name = "Continue"
text = "continue"
submit = true

[[runners]]
name = "Review"
prompt = "Review {{input}}"
"#;

    #[test]
    fn old_settings_without_library_fields_load_with_empty_vectors() {
        let s: Settings = toml::from_str(OLD_SETTINGS_TOML).expect("old config parses");
        assert!(s.libraries.is_empty());
        assert!(s.shared_loops.is_empty());
        assert!(s.shared_runner_confirmations.is_empty());
        assert!(!s.default_use_tmux);
        assert_eq!(s.theme, "One Dark");
        assert_eq!(s.snippets.len(), 1);
        assert_eq!(s.runners.len(), 1);
    }

    #[test]
    fn settings_default_has_no_libraries() {
        let s = Settings::default();
        assert!(s.libraries.is_empty());
        assert!(s.shared_loops.is_empty());
        assert!(s.shared_runner_confirmations.is_empty());
    }

    #[test]
    fn library_config_toml_roundtrip() {
        let cfg = LibraryConfig {
            id: Uuid::from_u128(0x1234),
            url: "https://github.com/acme/team-lib.git".to_string(),
            branch: "team".to_string(),
            name: "Acme".to_string(),
            last_pull_ok: Some(1_700_000_000),
        };
        let text = toml::to_string(&cfg).expect("serialize");
        let back: LibraryConfig = toml::from_str(&text).expect("deserialize");
        assert_eq!(back, cfg);
    }

    #[test]
    fn library_config_optional_fields_default() {
        let text = "id = \"00000000-0000-0000-0000-000000001234\"\nurl = \"file:///r\"\n";
        let cfg: LibraryConfig = toml::from_str(text).expect("deserialize");
        assert_eq!(cfg.url, "file:///r");
        assert_eq!(cfg.branch, "");
        assert_eq!(cfg.name, "");
        assert_eq!(cfg.last_pull_ok, None);
    }

    fn shared_loop(preset: Option<&str>) -> SharedLoopState {
        SharedLoopState {
            library: Uuid::from_u128(1),
            name: "Nightly".to_string(),
            run_id: Uuid::from_u128(2),
            project_id: Uuid::from_u128(3),
            last_run: Some(1000),
            approved: LoopContent {
                prompt: "go".to_string(),
                preset: preset.map(str::to_string),
                auto_mode_presses: 2,
                schedule: LoopSchedule::DailyAt {
                    hour: 9,
                    minute: 30,
                },
                post_run: PostRunAction::Exit,
            },
            pinned_preset_id: None,
        }
    }

    #[test]
    fn pinned_preset_round_trips_and_old_state_loads_without_it() {
        let c = Uuid::from_u128(0xC1);
        let mut pinned = shared_loop(None);
        pinned.pinned_preset_id = Some(c);
        let settings = Settings {
            shared_loops: vec![pinned.clone()],
            ..Default::default()
        };
        let text = toml::to_string(&settings).expect("serialize");
        assert!(
            text.contains("pinned_preset_id = \"00000000-0000-0000-0000-0000000000c1\""),
            "{text}"
        );
        let back: Settings = toml::from_str(&text).expect("reload");
        assert_eq!(back.shared_loops, vec![pinned]);
        assert_eq!(back.shared_loops[0].pinned_preset_id, Some(c));

        let unpinned = shared_loop(None);
        let text = toml::to_string(&unpinned).expect("serialize");
        assert!(!text.contains("pinned_preset_id"), "{text}");
        let back: SharedLoopState = toml::from_str(&text).expect("old state loads");
        assert_eq!(back.pinned_preset_id, None);
        assert_eq!(back, unpinned);
    }

    #[test]
    fn shared_loop_preset_none_and_empty_roundtrip_distinctly() {
        let absent = shared_loop(None);
        let empty = shared_loop(Some(""));

        let absent_text = toml::to_string(&absent).expect("serialize None");
        let empty_text = toml::to_string(&empty).expect("serialize Some(\"\")");
        // `None` is omitted; `Some("")` is written as an explicit empty string.
        assert!(!absent_text.contains("preset"), "{absent_text}");
        assert!(empty_text.contains("preset = \"\""), "{empty_text}");

        let absent_back: SharedLoopState = toml::from_str(&absent_text).expect("reload None");
        let empty_back: SharedLoopState = toml::from_str(&empty_text).expect("reload Some");
        assert_eq!(absent_back.approved.preset, None);
        assert_eq!(empty_back.approved.preset, Some(String::new()));
        assert_eq!(absent_back, absent);
        assert_eq!(empty_back, empty);
        assert_ne!(absent_back, empty_back);
    }
}

#[cfg(test)]
mod workflow_tests {
    use super::{
        SharedWorkflowState, WorkflowChange, WorkflowContent, WorkflowPin, WorkflowReviewContent,
        WorkflowStepContent, content_changes,
    };
    use crate::Settings;
    use crate::cloud::items::{
        WORKFLOW_ITEM_VERSION, WorkflowChainItem, WorkflowCommandItem, WorkflowItem,
        WorkflowReviewItem, WorkflowStepItem,
    };
    use crate::workflow::{
        ChainWhen, CommandSlot, CommandStep, DEFAULT_COMMAND_TIMEOUT_MINUTES,
        DEFAULT_STEP_TIMEOUT_MINUTES, DayMask, Isolation, MAX_COMMANDS, MAX_REVIEW_STEPS, OnPass,
        TimeOfDay, Trigger, WorkflowSchedule,
    };
    use uuid::Uuid;

    const REVIEW_ID: Uuid = Uuid::from_u128(0xB1);

    fn step_item(preset: &str) -> WorkflowStepItem {
        WorkflowStepItem {
            preset_name: Some(preset.to_string()),
            model: Some("opus-4".to_string()),
            effort: Some("high".to_string()),
            auto_mode_presses: 2,
        }
    }

    fn review_item(id: Uuid, preset: &str) -> WorkflowReviewItem {
        WorkflowReviewItem {
            id,
            name: "Second look".to_string(),
            agent: step_item(preset),
            prompt: "Review the diff.".to_string(),
        }
    }

    /// A team item with every field but `commands` set to something other than
    /// its default, the five a team copy does not carry included.
    fn item() -> WorkflowItem {
        WorkflowItem {
            v: WORKFLOW_ITEM_VERSION,
            name: "Nightly".to_string(),
            project_key: Some("example.com/acme/app".to_string()),
            prompt: "Fix the flaky test.".to_string(),
            author: step_item("Claude"),
            reviews: vec![review_item(REVIEW_ID, "Codex")],
            commands: Vec::new(),
            max_fix_rounds: 2,
            isolation: Isolation::InPlace,
            schedule: WorkflowSchedule {
                trigger: Trigger::EveryHours { hours: 2 },
                days: DayMask::WEEKDAYS,
            },
            only_when_changed: true,
            max_runs_per_day: 3,
            step_timeout_minutes: 90,
            on_pass: OnPass::DraftPr,
            task_on_changes: true,
            keep_panes: true,
            after: Some(WorkflowChainItem {
                workflow_id: Uuid::from_u128(0xAF),
                when: ChainWhen::Passed,
            }),
        }
    }

    fn step_content(preset: &str) -> WorkflowStepContent {
        WorkflowStepContent {
            preset: preset.to_string(),
            model: Some("opus-4".to_string()),
            effort: Some("high".to_string()),
            auto_mode_presses: 2,
        }
    }

    /// What `item()` reads as.
    fn content() -> WorkflowContent {
        WorkflowContent {
            prompt: "Fix the flaky test.".to_string(),
            author: step_content("Claude"),
            reviews: vec![WorkflowReviewContent {
                id: REVIEW_ID,
                name: "Second look".to_string(),
                agent: step_content("Codex"),
                prompt: "Review the diff.".to_string(),
            }],
            commands: Vec::new(),
            max_fix_rounds: 2,
            schedule: WorkflowSchedule {
                trigger: Trigger::EveryHours { hours: 2 },
                days: DayMask::WEEKDAYS,
            },
            only_when_changed: true,
            max_runs_per_day: 3,
            step_timeout_minutes: 90,
            keep_panes: true,
        }
    }

    // --- from_item ---

    #[test]
    fn from_item_reads_the_watched_fields() {
        assert_eq!(
            WorkflowContent::from_item(item()),
            Some(("Nightly".to_string(), content()))
        );
    }

    #[test]
    fn from_item_ignores_what_a_team_copy_does_not_carry() {
        let bare = WorkflowItem {
            project_key: None,
            isolation: Isolation::default(),
            on_pass: OnPass::default(),
            task_on_changes: false,
            after: None,
            ..item()
        };
        assert_eq!(
            WorkflowContent::from_item(item()),
            WorkflowContent::from_item(bare)
        );
    }

    #[test]
    fn from_item_discards_an_item_from_a_newer_muxel() {
        let newer = WorkflowItem {
            v: WORKFLOW_ITEM_VERSION + 1,
            ..item()
        };
        assert_eq!(WorkflowContent::from_item(newer), None);
        let older = WorkflowItem { v: 0, ..item() };
        assert!(WorkflowContent::from_item(older).is_some());
    }

    #[test]
    fn from_item_discards_an_item_with_no_name() {
        for name in ["", "   ", "\u{202E}", " \u{7} \n\t "] {
            let nameless = WorkflowItem {
                name: name.to_string(),
                ..item()
            };
            assert_eq!(WorkflowContent::from_item(nameless), None, "{name:?}");
        }
    }

    #[test]
    fn from_item_discards_an_author_with_no_preset_name() {
        for preset in [
            None,
            Some(""),
            Some("  "),
            Some("\u{200B}"),
            Some("\u{202E} "),
        ] {
            let mut bare = item();
            bare.author.preset_name = preset.map(str::to_string);
            assert_eq!(WorkflowContent::from_item(bare), None, "{preset:?}");
        }
    }

    #[test]
    fn from_item_discards_a_review_with_no_preset_name() {
        for preset in [None, Some(""), Some("  "), Some("\u{200B}")] {
            let mut bare = item();
            bare.reviews
                .push(review_item(Uuid::from_u128(0xB2), "Grok"));
            bare.reviews[1].agent.preset_name = preset.map(str::to_string);
            assert_eq!(WorkflowContent::from_item(bare), None, "{preset:?}");
        }
    }

    #[test]
    fn from_item_discards_a_model_or_effort_launch_value_ok_refuses() {
        let long = "a".repeat(65);
        for bad in [
            "",
            " ",
            "-x",
            "a b",
            "a;b",
            "a\u{200B}b",
            "a\nb",
            "$(x)",
            long.as_str(),
        ] {
            for step in 0..3 {
                for effort in [false, true] {
                    let mut bare = item();
                    bare.reviews
                        .push(review_item(Uuid::from_u128(0xB2), "Grok"));
                    let agent = match step {
                        0 => &mut bare.author,
                        n => &mut bare.reviews[n - 1].agent,
                    };
                    if effort {
                        agent.effort = Some(bad.to_string());
                    } else {
                        agent.model = Some(bad.to_string());
                    }
                    assert_eq!(
                        WorkflowContent::from_item(bare),
                        None,
                        "{bad:?} as step {step} effort {effort}"
                    );
                }
            }
        }
        // A model or effort is optional, and the edge of what passes passes.
        let mut plain = item();
        plain.author.model = None;
        plain.author.effort = None;
        plain.reviews[0].agent.model = Some("a".repeat(64));
        plain.reviews[0].agent.effort = Some("claude-3.5:v2/x@y+z_w".to_string());
        let (_, read) = WorkflowContent::from_item(plain).expect("kept");
        assert_eq!(read.author.model, None);
        assert_eq!(read.author.effort, None);
        assert_eq!(read.reviews[0].agent.model, Some("a".repeat(64)));
        assert_eq!(
            read.reviews[0].agent.effort.as_deref(),
            Some("claude-3.5:v2/x@y+z_w")
        );
    }

    #[test]
    fn from_item_discards_more_than_the_most_reviews() {
        let mut full = item();
        full.reviews = (0..MAX_REVIEW_STEPS)
            .map(|n| review_item(Uuid::from_u128(0xB0 + n as u128), "Codex"))
            .collect();
        let (_, read) = WorkflowContent::from_item(full.clone()).expect("the most is kept");
        assert_eq!(read.reviews.len(), MAX_REVIEW_STEPS);
        full.reviews
            .push(review_item(Uuid::from_u128(0xBF), "Codex"));
        assert_eq!(WorkflowContent::from_item(full), None);
    }

    #[test]
    fn from_item_discards_reviews_that_do_not_each_have_an_id_of_their_own() {
        let mut twice = item();
        twice.reviews.push(review_item(REVIEW_ID, "Claude"));
        assert_eq!(WorkflowContent::from_item(twice), None);
        let mut none = item();
        none.reviews[0].id = Uuid::nil();
        assert_eq!(WorkflowContent::from_item(none), None);
        let mut two = item();
        two.reviews
            .push(review_item(Uuid::from_u128(0xC0), "Claude"));
        assert!(WorkflowContent::from_item(two).is_some());
    }

    #[test]
    fn from_item_sanitizes_every_string() {
        let mut dirty = item();
        dirty.name = "\u{1b}[31m  Night\u{202E}ly \u{7}".to_string();
        dirty.prompt = " keep\u{7} this \r\nline\u{202E}\n".to_string();
        dirty.author.preset_name = Some("  Cl\u{200B}aude\u{7} ".to_string());
        dirty.reviews[0].name = "  Se\u{7}cond \u{202E}look ".to_string();
        dirty.reviews[0].agent.preset_name = Some("\tCo\u{200B}dex ".to_string());
        dirty.reviews[0].prompt = "Re\u{1b}view\r\nit".to_string();
        let (name, read) = WorkflowContent::from_item(dirty).expect("kept");
        // Names are trimmed after sanitizing; a prompt is only sanitized.
        assert_eq!(name, "[31m  Nightly");
        assert_eq!(read.prompt, " keep this \nline\n");
        assert_eq!(read.author.preset, "Claude");
        assert_eq!(read.reviews[0].name, "Second look");
        assert_eq!(read.reviews[0].agent.preset, "Codex");
        assert_eq!(read.reviews[0].prompt, "Review\nit");
    }

    #[test]
    fn from_item_keeps_numbers_and_schedule_as_sent() {
        // Out-of-range values are neither clamped nor refused, as for a personal
        // item: `Workflow::validate` refuses what is over the limit.
        let mut wild = item();
        wild.max_fix_rounds = 200;
        wild.author.auto_mode_presses = 250;
        wild.reviews[0].agent.auto_mode_presses = 99;
        wild.max_runs_per_day = u32::MAX;
        wild.step_timeout_minutes = 0;
        wild.schedule = WorkflowSchedule {
            trigger: Trigger::At {
                times: vec![TimeOfDay {
                    hour: 25,
                    minute: 61,
                }],
            },
            days: DayMask(0xFF),
        };
        let (_, read) = WorkflowContent::from_item(wild.clone()).expect("kept");
        assert_eq!(read.max_fix_rounds, 200);
        assert_eq!(read.author.auto_mode_presses, 250);
        assert_eq!(read.reviews[0].agent.auto_mode_presses, 99);
        assert_eq!(read.max_runs_per_day, u32::MAX);
        assert_eq!(read.step_timeout_minutes, 0);
        assert_eq!(read.schedule, wild.schedule);
        wild.schedule.trigger = Trigger::EveryMinutes { minutes: 1 };
        let (_, read) = WorkflowContent::from_item(wild.clone()).expect("kept");
        assert_eq!(read.schedule, wild.schedule);
    }

    #[test]
    fn from_item_of_a_bare_wire_item_reads_the_wire_defaults() {
        let bare: WorkflowItem = serde_json::from_value(serde_json::json!({
            "name": "x",
            "author": { "preset_name": "Claude" }
        }))
        .expect("parses");
        let (name, read) = WorkflowContent::from_item(bare).expect("kept");
        assert_eq!(name, "x");
        assert_eq!(read.step_timeout_minutes, DEFAULT_STEP_TIMEOUT_MINUTES);
        assert_eq!(
            read.author,
            WorkflowStepContent {
                preset: "Claude".to_string(),
                ..WorkflowStepContent::default()
            }
        );
        assert!(read.reviews.is_empty());
    }

    // --- content_changes ---

    #[test]
    fn no_changes_between_equal_content() {
        assert_eq!(content_changes(&content(), &content()), vec![]);
        assert_eq!(
            content_changes(&WorkflowContent::default(), &WorkflowContent::default()),
            vec![]
        );
    }

    type Edit = (WorkflowChange, fn(&mut WorkflowContent));

    /// One edit per variant but `Commands` (see `a_change_to_the_commands_is_reported_alone`),
    /// in the order of the enum.
    const EDITS: [Edit; 9] = [
        (WorkflowChange::Prompt, |c| c.prompt.push('!')),
        (WorkflowChange::Author, |c| {
            c.author.preset = "Grok".to_string()
        }),
        (WorkflowChange::Reviews, |c| c.reviews[0].prompt.push('!')),
        (WorkflowChange::FixRounds, |c| c.max_fix_rounds += 1),
        (WorkflowChange::Schedule, |c| {
            c.schedule.trigger = Trigger::Manual;
        }),
        (WorkflowChange::OnlyWhenChanged, |c| {
            c.only_when_changed = !c.only_when_changed;
        }),
        (WorkflowChange::RunsPerDay, |c| c.max_runs_per_day += 1),
        (WorkflowChange::StepTimeout, |c| c.step_timeout_minutes += 1),
        (WorkflowChange::KeepPanes, |c| c.keep_panes = !c.keep_panes),
    ];

    #[test]
    fn each_watched_field_is_reported_alone() {
        for (change, edit) in EDITS {
            let mut now = content();
            edit(&mut now);
            assert_ne!(now, content(), "{change:?}");
            assert_eq!(content_changes(&content(), &now), vec![change]);
            // The same either way round.
            assert_eq!(content_changes(&now, &content()), vec![change]);
        }
    }

    #[test]
    fn changes_come_in_enum_order_each_once() {
        let mut now = content();
        for (_, edit) in EDITS.iter().rev() {
            edit(&mut now);
        }
        let expected: Vec<_> = EDITS.iter().map(|(change, _)| *change).collect();
        assert_eq!(content_changes(&content(), &now), expected);
        // Two edits to one field are one change.
        let mut now = content();
        now.prompt.push('!');
        now.prompt.push('?');
        assert_eq!(
            content_changes(&content(), &now),
            vec![WorkflowChange::Prompt]
        );
    }

    #[test]
    fn a_change_inside_a_step_is_an_author_or_review_change() {
        let author_edits: [fn(&mut WorkflowStepContent); 4] = [
            |s| s.preset.push('!'),
            |s| s.model = None,
            |s| s.effort = Some("low".to_string()),
            |s| s.auto_mode_presses += 1,
        ];
        for edit in author_edits {
            let mut now = content();
            edit(&mut now.author);
            assert_eq!(
                content_changes(&content(), &now),
                vec![WorkflowChange::Author]
            );
            let mut now = content();
            edit(&mut now.reviews[0].agent);
            assert_eq!(
                content_changes(&content(), &now),
                vec![WorkflowChange::Reviews]
            );
        }
        let review_edits: [fn(&mut WorkflowContent); 4] = [
            |c| c.reviews[0].id = Uuid::from_u128(0xB9),
            |c| c.reviews[0].name.push('!'),
            |c| c.reviews.push(c.reviews[0].clone()),
            |c| c.reviews.clear(),
        ];
        for edit in review_edits {
            let mut now = content();
            edit(&mut now);
            assert_eq!(
                content_changes(&content(), &now),
                vec![WorkflowChange::Reviews]
            );
        }
        // Reordering is a change too.
        let mut two = content();
        let mut other = two.reviews[0].clone();
        other.id = Uuid::from_u128(0xB2);
        two.reviews.push(other);
        let mut swapped = two.clone();
        swapped.reviews.reverse();
        assert_eq!(
            content_changes(&two, &swapped),
            vec![WorkflowChange::Reviews]
        );
    }

    // --- command steps ---

    fn command_item(n: u128, text: &str, before: CommandSlot) -> WorkflowCommandItem {
        WorkflowCommandItem {
            id: Uuid::from_u128(n),
            name: format!("Step {n}"),
            command: text.to_string(),
            before,
            timeout_minutes: 25,
            stop_on_failure: n % 2 == 1,
        }
    }

    /// `item()` with a command in each slot.
    fn item_with_commands() -> WorkflowItem {
        WorkflowItem {
            commands: vec![
                command_item(0xC1, "npm ci", CommandSlot::Author),
                command_item(
                    0xC2,
                    "cargo test\ncargo clippy",
                    CommandSlot::Review { id: REVIEW_ID },
                ),
                command_item(0xC3, "./notify.sh", CommandSlot::End),
            ],
            ..item()
        }
    }

    /// What `item_with_commands()` reads as.
    fn content_with_commands() -> WorkflowContent {
        let step = |n: u128, text: &str, before| CommandStep {
            id: Uuid::from_u128(n),
            name: format!("Step {n}"),
            command: text.to_string(),
            before,
            timeout_minutes: 25,
            stop_on_failure: n % 2 == 1,
        };
        WorkflowContent {
            commands: vec![
                step(0xC1, "npm ci", CommandSlot::Author),
                step(
                    0xC2,
                    "cargo test\ncargo clippy",
                    CommandSlot::Review { id: REVIEW_ID },
                ),
                step(0xC3, "./notify.sh", CommandSlot::End),
            ],
            ..content()
        }
    }

    #[test]
    fn from_item_reads_the_commands_a_member_will_approve() {
        let (_, read) = WorkflowContent::from_item(item_with_commands()).expect("kept");
        assert_eq!(read, content_with_commands());
        // Without commands it is the content it was.
        let (_, plain) = WorkflowContent::from_item(item()).expect("kept");
        assert_eq!(plain, content());
        assert!(plain.commands.is_empty());
    }

    #[test]
    fn from_item_sanitizes_a_command_and_trims_only_its_name() {
        let mut dirty = item_with_commands();
        dirty.commands[0].name = " \u{1b}Install\u{202E} \t".to_string();
        dirty.commands[0].command =
            "  make \u{7}test\u{200B} \r\n\tmake\u{202E} docs \n".to_string();
        let (_, read) = WorkflowContent::from_item(dirty).expect("kept");
        assert_eq!(read.commands[0].name, "Install");
        // The text that is shown is the text that runs: sanitized, never trimmed.
        assert_eq!(read.commands[0].command, "  make test \n\tmake docs \n");
        assert_eq!(read.commands[1], content_with_commands().commands[1]);
    }

    #[test]
    fn from_item_discards_a_command_with_nothing_to_run_once_sanitized() {
        for text in [
            "",
            " ",
            "\n\t \r\n",
            "\u{202E}",
            "\u{7}\u{200B} \u{1b}",
            "\u{85}",
        ] {
            let mut blank = item_with_commands();
            blank.commands[1].command = text.to_string();
            assert_eq!(WorkflowContent::from_item(blank), None, "{text:?}");
        }
        // What is left after sanitizing is what counts, so this is kept.
        let mut kept = item_with_commands();
        kept.commands[1].command = "\u{7}ls\u{200B}".to_string();
        let (_, read) = WorkflowContent::from_item(kept).expect("kept");
        assert_eq!(read.commands[1].command, "ls");
    }

    #[test]
    fn from_item_discards_more_than_the_most_commands() {
        let mut full = item();
        full.commands = (1..=MAX_COMMANDS as u128)
            .map(|n| command_item(n, "make", CommandSlot::End))
            .collect();
        let (_, read) = WorkflowContent::from_item(full.clone()).expect("the most is kept");
        assert_eq!(read.commands.len(), MAX_COMMANDS);
        full.commands
            .push(command_item(0xFF, "make", CommandSlot::End));
        assert_eq!(WorkflowContent::from_item(full), None);
    }

    #[test]
    fn from_item_discards_a_command_that_runs_before_a_review_the_item_does_not_have() {
        for missing in [Uuid::from_u128(0xB9), Uuid::nil()] {
            let mut gone = item_with_commands();
            gone.commands[1].before = CommandSlot::Review { id: missing };
            assert_eq!(WorkflowContent::from_item(gone), None, "{missing}");
        }
        // The item's own reviews are there to run before, each of them.
        let mut two = item_with_commands();
        two.reviews
            .push(review_item(Uuid::from_u128(0xB2), "Claude"));
        two.commands[0].before = CommandSlot::Review {
            id: Uuid::from_u128(0xB2),
        };
        assert!(WorkflowContent::from_item(two).is_some());
        // With no reviews there is none to run before.
        let mut none = item_with_commands();
        none.reviews.clear();
        assert_eq!(WorkflowContent::from_item(none.clone()), None);
        none.commands[1].before = CommandSlot::End;
        assert!(WorkflowContent::from_item(none).is_some());
    }

    #[test]
    fn from_item_discards_commands_that_do_not_each_have_an_id_of_their_own() {
        let mut twice = item_with_commands();
        twice.commands[2].id = twice.commands[0].id;
        assert_eq!(WorkflowContent::from_item(twice), None);
        let mut none = item_with_commands();
        none.commands[1].id = Uuid::nil();
        assert_eq!(WorkflowContent::from_item(none), None);
        // A command may share an id with a review step: they are not compared.
        let mut shared = item_with_commands();
        shared.commands[1].id = REVIEW_ID;
        assert!(WorkflowContent::from_item(shared).is_some());
    }

    #[test]
    fn from_item_keeps_a_command_limit_that_validate_refuses_as_sent() {
        let mut wild = item_with_commands();
        wild.commands[0].command = "x".repeat(10_000);
        wild.commands[1].timeout_minutes = 0;
        wild.commands[2].timeout_minutes = u32::MAX;
        let (_, read) = WorkflowContent::from_item(wild).expect("kept");
        assert_eq!(read.commands[0].command.len(), 10_000);
        assert_eq!(read.commands[1].timeout_minutes, 0);
        assert_eq!(read.commands[2].timeout_minutes, u32::MAX);
        // A command with only the command reads with the wire defaults.
        let bare: WorkflowItem = serde_json::from_value(serde_json::json!({
            "name": "x",
            "author": { "preset_name": "Claude" },
            "commands": [{ "id": "00000000-0000-0000-0000-0000000000c1", "command": "make" }]
        }))
        .expect("parses");
        let (_, read) = WorkflowContent::from_item(bare).expect("kept");
        assert_eq!(
            read.commands[0].timeout_minutes,
            DEFAULT_COMMAND_TIMEOUT_MINUTES
        );
        assert_eq!(read.commands[0].before, CommandSlot::Author);
        assert!(!read.commands[0].stop_on_failure);
    }

    /// A named change to make to the commands of some content.
    type CommandEdit = (&'static str, fn(&mut WorkflowContent));

    #[test]
    fn a_change_to_the_commands_is_reported_alone() {
        let edits: [CommandEdit; 9] = [
            ("text", |c| c.commands[0].command.push_str(" --force")),
            ("name", |c| c.commands[1].name.push('!')),
            ("slot", |c| c.commands[0].before = CommandSlot::End),
            ("slot review", |c| {
                c.commands[1].before = CommandSlot::Review {
                    id: Uuid::from_u128(0xB2),
                }
            }),
            ("time limit", |c| c.commands[2].timeout_minutes += 1),
            ("stop on failure", |c| {
                c.commands[0].stop_on_failure = !c.commands[0].stop_on_failure;
            }),
            ("id", |c| c.commands[1].id = Uuid::from_u128(0xC9)),
            ("one more", |c| c.commands.push(c.commands[0].clone())),
            ("order", |c| c.commands.reverse()),
        ];
        let approved = content_with_commands();
        for (what, edit) in edits {
            let mut now = approved.clone();
            edit(&mut now);
            assert_ne!(now, approved, "{what}");
            assert_eq!(
                content_changes(&approved, &now),
                vec![WorkflowChange::Commands],
                "{what}"
            );
            assert_eq!(
                content_changes(&now, &approved),
                vec![WorkflowChange::Commands],
                "{what}"
            );
        }
        // Gaining the first command, and losing the last.
        assert_eq!(
            content_changes(&content(), &approved),
            vec![WorkflowChange::Commands]
        );
        let mut none = approved.clone();
        none.commands.clear();
        assert_eq!(
            content_changes(&approved, &none),
            vec![WorkflowChange::Commands]
        );
        // They come between the reviews and the fix rounds, each change once.
        let mut now = approved.clone();
        now.keep_panes = !now.keep_panes;
        now.max_fix_rounds += 1;
        now.commands.clear();
        now.reviews[0].prompt.push('!');
        now.prompt.push('!');
        assert_eq!(
            content_changes(&approved, &now),
            vec![
                WorkflowChange::Prompt,
                WorkflowChange::Reviews,
                WorkflowChange::Commands,
                WorkflowChange::FixRounds,
                WorkflowChange::KeepPanes,
            ]
        );
    }

    #[test]
    fn shared_workflows_with_commands_round_trip_through_toml() {
        let mut with = state();
        with.approved = content_with_commands();
        let settings = Settings {
            shared_workflows: vec![with.clone(), state()],
            ..Default::default()
        };
        let text = toml::to_string(&settings).expect("serialize");
        let back: Settings = toml::from_str(&text).expect("reload");
        assert_eq!(back.shared_workflows, settings.shared_workflows, "{text}");
        assert_eq!(back.shared_workflows[0].approved.commands.len(), 3);
        // The approved text reads back exactly, line breaks and all.
        assert_eq!(
            back.shared_workflows[0].approved.commands[1].command,
            "cargo test\ncargo clippy"
        );
        // A workflow with none writes none: the saved copy is what it was.
        let plain = toml::to_string(&Settings {
            shared_workflows: vec![state()],
            ..Default::default()
        })
        .expect("serialize");
        assert!(!plain.contains("commands"), "{plain}");
    }

    #[test]
    fn content_approved_before_commands_existed_loads_with_none() {
        let text = toml::to_string(&Settings {
            shared_workflows: vec![state()],
            ..Default::default()
        })
        .expect("serialize");
        assert!(!text.contains("commands"));
        let back: Settings = toml::from_str(&text).expect("loads");
        assert!(back.shared_workflows[0].approved.commands.is_empty());
        assert_eq!(back.shared_workflows[0].approved, content());
        // So it equals the content of the same team item, which has none.
        let (_, read) = WorkflowContent::from_item(item()).expect("kept");
        assert_eq!(
            content_changes(&back.shared_workflows[0].approved, &read),
            vec![]
        );
    }

    // --- Persistence ---

    fn state() -> SharedWorkflowState {
        SharedWorkflowState {
            library: Uuid::from_u128(0xA1),
            item: Uuid::from_u128(0x11),
            name: "Nightly".to_string(),
            run_id: Uuid::from_u128(0x77),
            project_id: Uuid::from_u128(0x50),
            enabled: true,
            approved: content(),
            pins: vec![
                WorkflowPin {
                    review: None,
                    preset_id: Uuid::from_u128(0xC1),
                },
                WorkflowPin {
                    review: Some(REVIEW_ID),
                    preset_id: Uuid::from_u128(0xC2),
                },
            ],
            on_pass: OnPass::DraftPr,
            task_on_changes: true,
        }
    }

    #[test]
    fn settings_default_has_no_shared_workflows() {
        assert!(Settings::default().shared_workflows.is_empty());
    }

    #[test]
    fn shared_workflows_round_trip_through_toml() {
        let mut bare = state();
        bare.item = Uuid::from_u128(0x12);
        bare.enabled = false;
        bare.approved = WorkflowContent {
            author: WorkflowStepContent {
                preset: "Claude".to_string(),
                ..WorkflowStepContent::default()
            },
            ..WorkflowContent::default()
        };
        bare.pins.clear();
        bare.on_pass = OnPass::Nothing;
        bare.task_on_changes = false;
        let settings = Settings {
            shared_workflows: vec![state(), bare],
            ..Default::default()
        };
        let text = toml::to_string(&settings).expect("serialize");
        let back: Settings = toml::from_str(&text).expect("reload");
        assert_eq!(back.shared_workflows, settings.shared_workflows, "{text}");
        // The author step's pin has no `review` key; the other's has one.
        assert_eq!(back.shared_workflows[0].pins[0].review, None);
        assert_eq!(back.shared_workflows[0].pins[1].review, Some(REVIEW_ID));
    }

    #[test]
    fn a_config_without_shared_workflows_loads() {
        let s: Settings = toml::from_str("theme = \"One Dark\"\n").expect("old config parses");
        assert!(s.shared_workflows.is_empty());
        assert_eq!(s.theme, "One Dark");
    }

    #[test]
    fn a_state_from_an_older_build_loads_with_defaults() {
        let minimal = "library = \"00000000-0000-0000-0000-0000000000a1\"\n\
                       item = \"00000000-0000-0000-0000-000000000011\"\n";
        let a: SharedWorkflowState = toml::from_str(minimal).expect("loads");
        let b: SharedWorkflowState = toml::from_str(minimal).expect("loads");
        assert_eq!(a.name, "");
        assert_eq!(a.project_id, Uuid::nil());
        assert!(!a.enabled);
        assert!(a.pins.is_empty());
        assert_eq!(a.on_pass, OnPass::Nothing);
        assert!(!a.task_on_changes);
        assert_eq!(a.approved, WorkflowContent::default());
        assert_eq!(
            a.approved.step_timeout_minutes,
            DEFAULT_STEP_TIMEOUT_MINUTES
        );
        // A run id it never had is made up, once per load: never the nil id,
        // which every such state would share.
        assert_ne!(a.run_id, Uuid::nil());
        assert_ne!(a.run_id, b.run_id);
        // Content missing every field loads, equal to no content a team item
        // can read as (its author always names a preset).
        let empty: WorkflowContent = toml::from_str("").expect("loads");
        assert_eq!(empty, WorkflowContent::default());
        assert_eq!(empty.author.preset, "");
    }
}
