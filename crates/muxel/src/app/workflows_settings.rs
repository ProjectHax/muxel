//! Settings → Workflows: the saved workflows in a list, and the editor of the
//! selected one.
//!
//! The editor works on a draft: the whole [`Workflow`] being edited lives in
//! `SettingsUi::wf_draft`, keyed by the workflow's id, never by its place in the
//! list (a Cloud merge can reorder the list under an open editor). Everything
//! that is not typed text (switches, choices, steppers, day cells, time chips)
//! reads and writes the draft directly. Typed text lives in a fixed set of
//! inputs: the pipeline's steps are edited one at a time through the step
//! inputs, which `flush_workflow_step` writes into the draft before the step
//! changes, a step is added, removed or moved, and the draft is saved. The step
//! list shows the pipeline in the order a run does it (agent steps and command
//! steps), and `SettingsUi::wf_step` is the index of the row shown in it.

use super::settings_kit::{Click, Form, Group, Row, Seg, add_button, title_button};
use super::settings_shell::unnamed_or;
use super::workflows_host::SharedRuntime;
use super::workflows_labels::{
    command_label, command_slot_label, first_problem_label, schedule_summary, shared_status_label,
    step_label, template_label, weekday_short, workflow_problem_label,
};
use super::workflows_ui::EditorPlace;
use super::*;
use muxel_core::cloud::items::Collection;
use muxel_core::cloud::roles::Permission;
use muxel_core::library::SharedWorkflowStatus;
use muxel_core::workflow::templates::WorkflowTemplate;
use muxel_core::workflow::{
    ChainTrigger, ChainWhen, CommandSlot, CommandStep, DEFAULT_COMMAND_TIMEOUT_MINUTES, DayMask,
    Isolation, MAX_AUTO_MODE_PRESSES, MAX_COMMAND_TIMEOUT_MINUTES, MAX_COMMANDS, MAX_FIX_ROUNDS,
    MAX_REVIEW_STEPS, OnPass, PipelineItem, PresetProblem, ReviewStep, StepAgent, StepRef,
    TimeOfDay, Trigger, Workflow, WorkflowProblem, chain_cycle, step_preset,
};

/// The seven weekday bits of a [`DayMask`].
const WEEK: u8 = 0b0111_1111;
/// The fewest and most minutes a step may be given, and the stepper's stride.
const STEP_LIMIT_MIN: u32 = 1;
const STEP_LIMIT_MAX: u32 = 720;
const STEP_LIMIT_BY: u32 = 5;

/// How often a workflow repeats, as the editor offers it. A [`Trigger`] with
/// the numbers and times taken out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Repeat {
    Manual,
    Minutes,
    Hours,
    At,
}

impl Repeat {
    fn of(trigger: &Trigger) -> Self {
        match trigger {
            Trigger::Manual => Self::Manual,
            Trigger::EveryMinutes { .. } => Self::Minutes,
            Trigger::EveryHours { .. } => Self::Hours,
            Trigger::At { .. } => Self::At,
        }
    }

    /// What picking this repeat starts from: every 30 minutes, every hour, or
    /// at 09:00. The person changes the number or the times from there.
    fn starting_trigger(self) -> Trigger {
        match self {
            Self::Manual => Trigger::Manual,
            Self::Minutes => Trigger::EveryMinutes { minutes: 30 },
            Self::Hours => Trigger::EveryHours { hours: 1 },
            Self::At => Trigger::At {
                times: vec![TimeOfDay { hour: 9, minute: 0 }],
            },
        }
    }
}

/// One row of the team's workflows in Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TeamWorkflowLine {
    /// The team's item id.
    pub item: Uuid,
    pub name: String,
    /// Where it stands: its status, or that it is not switched on.
    pub said: String,
    pub action: TeamWorkflowAction,
}

/// The one thing a row offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TeamWorkflowAction {
    /// "Switch on…": opens the dialog that shows all of it.
    SwitchOn,
    /// "Switch off", for one that is on.
    SwitchOff,
    /// One the team no longer shares, or that is not loaded: nothing to press.
    Nothing,
}

// --- Pure rules of the editor -------------------------------------------------

/// A time typed as `HH:MM`, 24-hour: an hour of one or two digits, a minute of
/// two, the hour 0 to 23 and the minute 0 to 59.
fn parse_time_of_day(text: &str) -> Option<TimeOfDay> {
    let (hour, minute) = text.trim().split_once(':')?;
    let digits = |part: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    if !digits(hour, 1..=2) || !digits(minute, 2..=2) {
        return None;
    }
    let time = TimeOfDay {
        hour: hour.parse().ok()?,
        minute: minute.parse().ok()?,
    };
    time.is_valid().then_some(time)
}

/// `times` with `time` added: sorted, and without a time twice.
fn with_time(times: &[TimeOfDay], time: TimeOfDay) -> Vec<TimeOfDay> {
    let mut times = times.to_vec();
    times.push(time);
    times.sort_unstable();
    times.dedup();
    times
}

/// `days` with one weekday (0 = Monday) clicked. "Every day" is stored as no
/// day set, so clicking a day of it leaves that one day out. At least one day
/// stays on, and all seven are stored as every day.
fn toggle_day(days: DayMask, day: u8) -> DayMask {
    let turn_on = !days.allows(day);
    let base = if days.is_every_day() {
        DayMask(WEEK)
    } else {
        days
    };
    let toggled = base.with(day, turn_on);
    if toggled.0 & WEEK == 0 {
        days
    } else if toggled.is_every_day() {
        DayMask::EVERY_DAY
    } else {
        toggled
    }
}

/// Whether `days` is exactly Monday to Friday.
fn is_weekdays(days: DayMask) -> bool {
    days.0 & WEEK == DayMask::WEEKDAYS.0
}

/// The other workflows `draft` may run after: every one whose own chain does not
/// lead back to `draft`. A link is tried on a copy of just the ids and links, so
/// the draft's saved link is never read.
fn chain_offered(draft: &Workflow, all: &[Workflow]) -> Vec<Uuid> {
    let link = |id: Uuid, after: Option<ChainTrigger>| {
        let mut stub = Workflow::new(String::new(), Uuid::nil());
        stub.id = id;
        stub.after = after;
        stub
    };
    let others = || all.iter().filter(|workflow| workflow.id != draft.id);
    let mut links: Vec<Workflow> = others()
        .map(|workflow| link(workflow.id, workflow.after.clone()))
        .collect();
    links.push(link(draft.id, None));
    let own = links.len() - 1;
    others()
        .map(|workflow| workflow.id)
        .filter(|target| {
            links[own].after = Some(ChainTrigger {
                workflow_id: *target,
                when: ChainWhen::default(),
            });
            !chain_cycle(&links, draft.id)
        })
        .collect()
}

/// Swap review `index` with the one above or below it. The review's new index,
/// or `None` when there is nowhere to move it.
fn move_review(reviews: &mut [ReviewStep], index: usize, down: bool) -> Option<usize> {
    let to = if down {
        index.checked_add(1)?
    } else {
        index.checked_sub(1)?
    };
    if index >= reviews.len() || to >= reviews.len() {
        return None;
    }
    reviews.swap(index, to);
    Some(to)
}

/// The agent of step `step` of the pipeline: 0 is the author, n is review n-1.
fn step_agent(draft: &Workflow, step: usize) -> Option<&StepAgent> {
    match step.checked_sub(1) {
        None => Some(&draft.author),
        Some(index) => draft.reviews.get(index).map(|review| &review.agent),
    }
}

fn step_agent_mut(draft: &mut Workflow, step: usize) -> Option<&mut StepAgent> {
    match step.checked_sub(1) {
        None => Some(&mut draft.author),
        Some(index) => draft.reviews.get_mut(index).map(|review| &mut review.agent),
    }
}

/// A time limit one stride up or down, kept between the least and `max` minutes.
fn limit_after(current: u32, up: bool, max: u32) -> u32 {
    let next = if up {
        current.saturating_add(STEP_LIMIT_BY)
    } else {
        current.saturating_sub(STEP_LIMIT_BY)
    };
    next.clamp(STEP_LIMIT_MIN, max)
}

/// A step time limit one stride up or down, kept in range.
fn step_limit_after(current: u32, up: bool) -> u32 {
    limit_after(current, up, STEP_LIMIT_MAX)
}

/// A command's time limit one stride up or down, kept in range.
fn command_limit_after(current: u32, up: bool) -> u32 {
    limit_after(current, up, MAX_COMMAND_TIMEOUT_MINUTES)
}

// --- Command steps in the step list --------------------------------------------

/// The rows of the step list, in the order a run does them: the pipeline, then,
/// so that they can still be seen, moved and removed, any command that runs
/// before a review step that is gone (which the pipeline leaves out).
fn editor_rows(draft: &Workflow) -> Vec<PipelineItem> {
    let mut rows = draft.pipeline();
    let left_out: Vec<PipelineItem> = (0..draft.commands.len())
        .map(PipelineItem::Command)
        .filter(|item| !rows.contains(item))
        .collect();
    rows.extend(left_out);
    rows
}

/// A row of the step list by what it is, not where it is: it stays the same row
/// when steps come and go around it. A command step's place in the list changes
/// with where it runs, and a review step's with the commands before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowKey {
    Author,
    Review(Uuid),
    Command(Uuid),
}

fn row_key(draft: &Workflow, item: PipelineItem) -> Option<RowKey> {
    match item {
        PipelineItem::Author => Some(RowKey::Author),
        PipelineItem::Review(index) => draft
            .reviews
            .get(index)
            .map(|review| RowKey::Review(review.id)),
        PipelineItem::Command(index) => draft
            .commands
            .get(index)
            .map(|command| RowKey::Command(command.id)),
    }
}

/// The row `key` is on now.
fn row_of(draft: &Workflow, key: RowKey) -> Option<usize> {
    editor_rows(draft)
        .into_iter()
        .position(|item| row_key(draft, item) == Some(key))
}

/// The row above row `row` of the step list, by what it is.
fn row_above(draft: &Workflow, row: usize) -> Option<RowKey> {
    row_key(draft, item_at(draft, row.checked_sub(1)?)?)
}

/// What row `row` of the step list is, `None` past its last row.
fn item_at(draft: &Workflow, row: usize) -> Option<PipelineItem> {
    editor_rows(draft).get(row).copied()
}

/// `row`, or the last row of the list when there is none that far down.
fn clamped_row(draft: &Workflow, row: usize) -> usize {
    row.min(editor_rows(draft).len().saturating_sub(1))
}

/// The index of the agent step `item` is, as [`step_agent`] counts them: 0 is the
/// author, n is review n-1. A command step has no agent.
fn agent_step_of(item: PipelineItem) -> Option<usize> {
    match item {
        PipelineItem::Author => Some(0),
        PipelineItem::Review(index) => Some(index + 1),
        PipelineItem::Command(_) => None,
    }
}

/// Whether a command that runs at `slot` runs at a place this workflow has.
fn slot_exists(draft: &Workflow, slot: CommandSlot) -> bool {
    match slot {
        CommandSlot::Author | CommandSlot::End => true,
        CommandSlot::Review { id } => draft.reviews.iter().any(|review| review.id == id),
    }
}

/// Put a new command, with nothing written in it yet and the default time limit,
/// in `draft`. It runs before the agent step `at`, last among the commands before
/// it, or, when `at` is a command, where that one runs and right after it. The new
/// command's id, or `None` when the workflow has all the commands it can have.
fn add_command(draft: &mut Workflow, at: PipelineItem) -> Option<Uuid> {
    if draft.commands.len() >= MAX_COMMANDS {
        return None;
    }
    let end = draft.commands.len();
    let (before, index) = match at {
        PipelineItem::Author => (CommandSlot::Author, end),
        PipelineItem::Review(review) => match draft.reviews.get(review) {
            Some(review) => (CommandSlot::Review { id: review.id }, end),
            None => (CommandSlot::End, end),
        },
        PipelineItem::Command(command) => match draft.commands.get(command) {
            Some(shown) if slot_exists(draft, shown.before) => (shown.before, command + 1),
            _ => (CommandSlot::End, end),
        },
    };
    let command = CommandStep {
        id: Uuid::new_v4(),
        name: String::new(),
        command: String::new(),
        before,
        timeout_minutes: DEFAULT_COMMAND_TIMEOUT_MINUTES,
        stop_on_failure: false,
    };
    let id = command.id;
    draft.commands.insert(index, command);
    Some(id)
}

/// The command `index` would swap places with: the next one (or, for `down`
/// false, the one before) that runs at the same place.
fn command_neighbor(commands: &[CommandStep], index: usize, down: bool) -> Option<usize> {
    let slot = commands.get(index)?.before;
    let same = |other: &usize| commands[*other].before == slot;
    if down {
        (index + 1..commands.len()).find(same)
    } else {
        (0..index).rev().find(same)
    }
}

/// Swap command `index` with the one above or below it among those that run at
/// the same place. The command's new index, or `None` when there is nowhere to
/// move it.
fn move_command(commands: &mut [CommandStep], index: usize, down: bool) -> Option<usize> {
    let to = command_neighbor(commands, index, down)?;
    commands.swap(index, to);
    Some(to)
}

/// Change command `id` of `draft`, when it is still there.
fn edit_command(draft: &mut Workflow, id: Uuid, change: impl FnOnce(&mut CommandStep)) {
    if let Some(command) = draft.commands.iter_mut().find(|command| command.id == id) {
        change(command);
    }
}

/// Make command `id` run at `slot`, last among the commands there.
fn set_command_slot(draft: &mut Workflow, id: Uuid, slot: CommandSlot) {
    if let Some(index) = draft.commands.iter().position(|command| command.id == id) {
        let mut command = draft.commands.remove(index);
        command.before = slot;
        draft.commands.push(command);
    }
}

/// Remove review `index`. The commands that ran before it run before the next
/// review step instead, or at the end of the run when it was the last, ahead of
/// the commands already there, as they ran ahead of everything after the review.
fn remove_review(draft: &mut Workflow, index: usize) {
    let removed = draft.reviews.remove(index);
    // Another review with the same id still holds its commands.
    if draft.reviews.iter().any(|review| review.id == removed.id) {
        return;
    }
    let next = match draft.reviews.get(index) {
        Some(review) => CommandSlot::Review { id: review.id },
        None => CommandSlot::End,
    };
    let (moved, mut kept): (Vec<CommandStep>, Vec<CommandStep>) =
        std::mem::take(&mut draft.commands)
            .into_iter()
            .partition(|command| command.before == CommandSlot::Review { id: removed.id });
    let at = kept
        .iter()
        .position(|command| command.before == next)
        .unwrap_or(kept.len());
    kept.splice(
        at..at,
        moved.into_iter().map(|command| CommandStep {
            before: next,
            ..command
        }),
    );
    draft.commands = kept;
}

/// Whether a workflow step can run on this preset.
pub(super) fn preset_usable(presets: &[AgentPreset], preset: &AgentPreset) -> bool {
    let agent = StepAgent {
        preset_id: Some(preset.id),
        ..StepAgent::default()
    };
    step_preset(&agent, presets).is_ok()
}

/// The agent a new review step starts on: the first usable one that is not
/// `avoid`, else `avoid` itself when that is usable, else none.
fn default_review_preset(presets: &[AgentPreset], avoid: Option<Uuid>) -> Option<Uuid> {
    let mut usable = presets
        .iter()
        .filter(|preset| preset_usable(presets, preset))
        .map(|preset| preset.id);
    let first = usable.next()?;
    Some(
        std::iter::once(first)
            .chain(usable)
            .find(|id| Some(*id) != avoid)
            .unwrap_or(first),
    )
}

/// A click that changes the draft.
fn draft_click(cx: &Context<MuxelApp>, change: impl Fn(&mut Workflow) + 'static) -> Click {
    Box::new(cx.listener(move |this, _e: &ClickEvent, _window, cx| {
        this.edit_workflow(cx, |draft| change(draft))
    }))
}

impl MuxelApp {
    // ===== Editor state =====

    /// Open workflow `id` in the editor: a draft of what was last saved, with
    /// the first step shown.
    pub(super) fn open_workflow_editor(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workflow) = self.workflows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let (name, interval) = (
            workflow.name.clone(),
            match &workflow.schedule.trigger {
                Trigger::EveryMinutes { minutes } => minutes.to_string(),
                Trigger::EveryHours { hours } => hours.to_string(),
                Trigger::Manual | Trigger::At { .. } => String::new(),
            },
        );
        // The view's editor is for one workflow: another one opened here, in
        // Settings, replaces its draft, and the view goes back to the cards.
        if self.workflows_ui.editing != Some(id) {
            self.workflows_ui.editing = None;
        }
        let author_row = row_of(&workflow, RowKey::Author).unwrap_or(0);
        let ui = &mut self.settings_ui;
        ui.selected_workflow = Some(id);
        ui.wf_draft = Some(workflow);
        ui.wf_step = author_row;
        ui.wf_error = None;
        ui.wf_name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        ui.wf_interval
            .update(cx, |input, cx| input.set_value(interval, window, cx));
        ui.wf_time
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.load_workflow_step(window, cx);
    }

    /// Open Settings → Workflows with workflow `id` selected for editing.
    pub(super) fn open_workflow_settings(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.show_settings {
            self.toggle_settings(window, cx);
        }
        self.set_section(SettingsSection::Workflows, cx);
        self.open_workflow_editor(id, window, cx);
    }

    /// Change the draft, and redraw.
    pub(super) fn edit_workflow(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Workflow),
    ) {
        if let Some(draft) = self.settings_ui.wf_draft.as_mut() {
            change(draft);
        }
        cx.notify();
    }

    /// Show the selected step's text in the step inputs.
    fn load_workflow_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.settings_ui.wf_draft.as_ref() else {
            return;
        };
        let step = clamped_row(draft, self.settings_ui.wf_step);
        let item = item_at(draft, step);
        // A command's line goes in the prompt input, as a step's prompt does.
        let (prompt, name) = match item {
            Some(PipelineItem::Command(index)) => draft
                .commands
                .get(index)
                .map(|command| (command.command.clone(), command.name.clone()))
                .unwrap_or_default(),
            Some(PipelineItem::Review(index)) => draft
                .reviews
                .get(index)
                .map(|review| (review.prompt.clone(), review.name.clone()))
                .unwrap_or_default(),
            Some(PipelineItem::Author) | None => (draft.prompt.clone(), String::new()),
        };
        let agent = item
            .and_then(agent_step_of)
            .and_then(|agent| step_agent(draft, agent))
            .cloned()
            .unwrap_or_default();
        self.settings_ui.wf_step = step;
        let ui = &self.settings_ui;
        ui.wf_prompt
            .update(cx, |input, cx| input.set_value(prompt, window, cx));
        ui.wf_step_name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        ui.wf_model.update(cx, |input, cx| {
            input.set_value(agent.model.unwrap_or_default(), window, cx)
        });
        ui.wf_effort.update(cx, |input, cx| {
            input.set_value(agent.effort.unwrap_or_default(), window, cx)
        });
        self.refresh_workflow_placeholders(window, cx);
        cx.notify();
    }

    /// Show the selected step's preset's own model and effort as what an empty
    /// field means, and say what the prompt is for (what a command's line is, for
    /// a command, and what its name falls back to).
    fn refresh_workflow_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &self.settings_ui;
        let Some(draft) = ui.wf_draft.as_ref() else {
            return;
        };
        let item = item_at(draft, ui.wf_step);
        let preset = item
            .and_then(agent_step_of)
            .and_then(|agent| step_agent(draft, agent))
            .and_then(|agent| agent.preset_id)
            .and_then(|id| self.presets.iter().find(|preset| preset.id == id));
        let own = |value: Option<&String>, none: SharedString| -> SharedString {
            value
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .map_or(none, |value| SharedString::from(value.to_string()))
        };
        let model = own(
            preset.and_then(|preset| preset.model.as_ref()),
            t("Model (optional)"),
        );
        let effort = own(
            preset.and_then(|preset| preset.effort.as_ref()),
            t("Effort (optional)"),
        );
        let (prompt, name) = match item {
            Some(PipelineItem::Command(_)) => (
                t("What to run, for example: cargo test"),
                t("First line of the command"),
            ),
            Some(PipelineItem::Review(_)) => {
                (t("What the reviewer should check"), t("Name (optional)"))
            }
            Some(PipelineItem::Author) | None => {
                (t("What the agent should do each run"), t("Name (optional)"))
            }
        };
        ui.wf_step_name
            .update(cx, |input, cx| input.set_placeholder(name, window, cx));
        ui.wf_model
            .update(cx, |input, cx| input.set_placeholder(model, window, cx));
        ui.wf_effort
            .update(cx, |input, cx| input.set_placeholder(effort, window, cx));
        ui.wf_prompt
            .update(cx, |input, cx| input.set_placeholder(prompt, window, cx));
    }

    /// Write the step inputs into the draft. Before the step shown changes, and
    /// before a save.
    pub(super) fn flush_workflow_step(&mut self, cx: &mut Context<Self>) {
        let ui = &self.settings_ui;
        let step = ui.wf_step;
        let prompt = ui.wf_prompt.read(cx).value().to_string();
        let name = ui.wf_step_name.read(cx).value().trim().to_string();
        let optional = |input: &Entity<InputState>| {
            let value = input.read(cx).value();
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_string())
        };
        let (model, effort) = (optional(&ui.wf_model), optional(&ui.wf_effort));
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let item = item_at(draft, step);
        match item {
            Some(PipelineItem::Author) => draft.prompt = prompt,
            Some(PipelineItem::Review(index)) => {
                if let Some(review) = draft.reviews.get_mut(index) {
                    review.prompt = prompt;
                    review.name = name;
                }
            }
            Some(PipelineItem::Command(index)) => {
                if let Some(command) = draft.commands.get_mut(index) {
                    command.command = prompt;
                    command.name = name;
                }
            }
            None => {}
        }
        if let Some(agent) = item
            .and_then(agent_step_of)
            .and_then(|agent| step_agent_mut(draft, agent))
        {
            agent.model = model;
            agent.effort = effort;
        }
    }

    /// Show row `step` of the step list: the pipeline in the order a run does it.
    pub(super) fn select_workflow_step(
        &mut self,
        step: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_workflow_step(cx);
        self.settings_ui.wf_step = step;
        self.load_workflow_step(window, cx);
    }

    pub(super) fn add_review_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_workflow_step(cx);
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        if draft.reviews.len() >= MAX_REVIEW_STEPS {
            return;
        }
        let id = Uuid::new_v4();
        draft.reviews.push(ReviewStep {
            id,
            name: String::new(),
            agent: StepAgent {
                preset_id: default_review_preset(&self.presets, draft.author.preset_id),
                ..StepAgent::default()
            },
            prompt: String::new(),
        });
        // The new review is shown, wherever the commands before it put it.
        self.settings_ui.wf_step = row_of(draft, RowKey::Review(id)).unwrap_or(0);
        self.load_workflow_step(window, cx);
    }

    pub(super) fn remove_review_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_workflow_step(cx);
        let step = self.settings_ui.wf_step;
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let Some(PipelineItem::Review(index)) = item_at(draft, step) else {
            return;
        };
        let above = row_above(draft, step);
        remove_review(draft, index);
        // The step above it is shown, and what ran before it runs before the next.
        self.settings_ui.wf_step = above.and_then(|key| row_of(draft, key)).unwrap_or(0);
        self.load_workflow_step(window, cx);
    }

    pub(super) fn move_review_step(&mut self, down: bool, cx: &mut Context<Self>) {
        self.flush_workflow_step(cx);
        let step = self.settings_ui.wf_step;
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let Some(PipelineItem::Review(index)) = item_at(draft, step) else {
            return;
        };
        let key = row_key(draft, PipelineItem::Review(index));
        if move_review(&mut draft.reviews, index, down).is_some() {
            // The same review stays shown, in its new place.
            self.settings_ui.wf_step = key.and_then(|key| row_of(draft, key)).unwrap_or(step);
        }
        cx.notify();
    }

    /// Add a command that runs before the agent step shown, or where the command
    /// shown runs, and show it.
    pub(super) fn add_command_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_workflow_step(cx);
        let step = self.settings_ui.wf_step;
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let at = item_at(draft, step).unwrap_or(PipelineItem::Author);
        let Some(id) = add_command(draft, at) else {
            return;
        };
        self.settings_ui.wf_step = row_of(draft, RowKey::Command(id)).unwrap_or(0);
        self.load_workflow_step(window, cx);
    }

    /// Remove the command shown, and show the step above it.
    pub(super) fn remove_command_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_workflow_step(cx);
        let step = self.settings_ui.wf_step;
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let Some(PipelineItem::Command(index)) = item_at(draft, step) else {
            return;
        };
        let above = row_above(draft, step);
        draft.commands.remove(index);
        self.settings_ui.wf_step = above.and_then(|key| row_of(draft, key)).unwrap_or(0);
        self.load_workflow_step(window, cx);
    }

    /// Move the command shown above or below its neighbour among the commands
    /// that run at the same place, and keep showing it.
    pub(super) fn move_command_step(&mut self, down: bool, cx: &mut Context<Self>) {
        self.flush_workflow_step(cx);
        let step = self.settings_ui.wf_step;
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let Some(PipelineItem::Command(index)) = item_at(draft, step) else {
            return;
        };
        let key = row_key(draft, PipelineItem::Command(index));
        if move_command(&mut draft.commands, index, down).is_some() {
            self.settings_ui.wf_step = key.and_then(|key| row_of(draft, key)).unwrap_or(step);
        }
        cx.notify();
    }

    /// Make command `id` run at `slot`, and keep showing the row shown, which is
    /// the command's when it is the one that moved.
    pub(super) fn set_command_slot_of(
        &mut self,
        id: Uuid,
        slot: CommandSlot,
        cx: &mut Context<Self>,
    ) {
        let step = self.settings_ui.wf_step;
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        let key = item_at(draft, step).and_then(|item| row_key(draft, item));
        set_command_slot(draft, id, slot);
        self.settings_ui.wf_step = key.and_then(|key| row_of(draft, key)).unwrap_or(step);
        cx.notify();
    }

    fn set_workflow_step_agent(
        &mut self,
        preset: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = self.settings_ui.wf_step;
        self.edit_workflow(cx, |draft| {
            let agent = item_at(draft, step).and_then(agent_step_of);
            if let Some(agent) = agent.and_then(|agent| step_agent_mut(draft, agent)) {
                agent.preset_id = Some(preset);
                agent.preset_name = None;
            }
        });
        self.refresh_workflow_placeholders(window, cx);
    }

    fn adjust_workflow_presses(&mut self, delta: i8, cx: &mut Context<Self>) {
        let step = self.settings_ui.wf_step;
        self.edit_workflow(cx, |draft| {
            let agent = item_at(draft, step).and_then(agent_step_of);
            if let Some(agent) = agent.and_then(|agent| step_agent_mut(draft, agent)) {
                let presses = i16::from(agent.auto_mode_presses) + i16::from(delta);
                agent.auto_mode_presses = presses.clamp(0, i16::from(MAX_AUTO_MODE_PRESSES)) as u8;
            }
        });
    }

    pub(super) fn set_workflow_repeat(
        &mut self,
        repeat: Repeat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.settings_ui.wf_draft.as_mut() else {
            return;
        };
        if Repeat::of(&draft.schedule.trigger) == repeat {
            return;
        }
        let trigger = repeat.starting_trigger();
        let interval = match &trigger {
            Trigger::EveryMinutes { minutes } => minutes.to_string(),
            Trigger::EveryHours { hours } => hours.to_string(),
            Trigger::Manual | Trigger::At { .. } => String::new(),
        };
        draft.schedule.trigger = trigger;
        let ui = &self.settings_ui;
        ui.wf_interval
            .update(cx, |input, cx| input.set_value(interval, window, cx));
        ui.wf_time
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Add the time typed in the time field to the draft's list of times.
    /// `false`, with the error shown, when it is not a time of day.
    fn add_workflow_time(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let typed = self.settings_ui.wf_time.read(cx).value().to_string();
        let Some(time) = parse_time_of_day(&typed) else {
            self.settings_ui.wf_error =
                Some(t("Enter a time as HH:MM, from 00:00 to 23:59.").to_string());
            cx.notify();
            return false;
        };
        self.settings_ui.wf_error = None;
        self.edit_workflow(cx, |draft| {
            if let Trigger::At { times } = &mut draft.schedule.trigger {
                *times = with_time(times, time);
            }
        });
        self.settings_ui
            .wf_time
            .update(cx, |input, cx| input.set_value("", window, cx));
        true
    }

    fn remove_workflow_time(&mut self, index: usize, cx: &mut Context<Self>) {
        self.edit_workflow(cx, |draft| {
            if let Trigger::At { times } = &mut draft.schedule.trigger
                && index < times.len()
            {
                times.remove(index);
            }
        });
    }

    // ===== Save, add, duplicate, delete =====

    /// Say why a save or delete did not happen, from the top of the editor.
    fn refuse_workflow_edit(&mut self, message: String, cx: &mut Context<Self>) {
        self.settings_ui.wf_error = Some(message);
        self.settings_scroll.set_offset(point(px(0.0), px(0.0)));
        self.workflows_ui
            .editor_scroll
            .set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }

    /// Whether the open editor holds changes that are not saved: the draft, with
    /// what is typed in its fields written in (the step's, as Save does first),
    /// against the saved workflow.
    pub(super) fn workflow_has_unsaved_changes(&mut self, cx: &mut Context<Self>) -> bool {
        self.flush_workflow_step(cx);
        let ui = &self.settings_ui;
        let (Some(id), Some(draft)) = (ui.selected_workflow, ui.wf_draft.as_ref()) else {
            return false;
        };
        let Some(saved) = self.workflows.iter().find(|w| w.id == id) else {
            return false;
        };
        let mut typed = draft.clone();
        typed.name = ui.wf_name.read(cx).value().to_string();
        let interval = ui
            .wf_interval
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(0);
        match &mut typed.schedule.trigger {
            Trigger::EveryMinutes { minutes } => *minutes = interval,
            Trigger::EveryHours { hours } => *hours = interval,
            Trigger::Manual | Trigger::At { .. } => {}
        }
        // A time typed and not yet added is a change too: Save would add it.
        let adding_time = matches!(typed.schedule.trigger, Trigger::At { .. })
            && !ui.wf_time.read(cx).value().trim().is_empty();
        adding_time || typed != *saved
    }

    /// Save the draft. Anything wrong with it keeps the editor open with the
    /// first problem shown, and saves nothing.
    pub(super) fn save_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let Some(id) = self.settings_ui.selected_workflow else {
            return;
        };
        if self
            .settings_ui
            .wf_draft
            .as_ref()
            .is_none_or(|d| d.id != id)
        {
            return;
        }
        self.flush_workflow_step(cx);
        // A time typed and not yet added is not lost.
        let adding_time = self
            .settings_ui
            .wf_draft
            .as_ref()
            .is_some_and(|draft| matches!(draft.schedule.trigger, Trigger::At { .. }))
            && !self.settings_ui.wf_time.read(cx).value().trim().is_empty();
        if adding_time && !self.add_workflow_time(window, cx) {
            let message = self.settings_ui.wf_error.clone().unwrap_or_default();
            self.refuse_workflow_edit(message, cx);
            return;
        }
        let name = self.settings_ui.wf_name.read(cx).value().trim().to_string();
        let interval = self
            .settings_ui
            .wf_interval
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(0);
        let Some(mut draft) = self.settings_ui.wf_draft.clone() else {
            return;
        };
        draft.name = name;
        match &mut draft.schedule.trigger {
            Trigger::EveryMinutes { minutes } => *minutes = interval,
            Trigger::EveryHours { hours } => *hours = interval,
            Trigger::Manual | Trigger::At { .. } => {}
        }
        let problems = draft.validate(&self.presets, &self.workflows);
        if let Some(message) = first_problem_label(&problems) {
            self.settings_ui.wf_draft = Some(draft);
            self.refuse_workflow_edit(message, cx);
            return;
        }
        if let Some(project) = self.workspace.project(draft.project_id) {
            draft.project_name = project.name.clone();
            // The key is only kept while the project cannot be found here.
            draft.project_key = None;
        }
        // Likewise each step's preset name: validation has just found them all.
        draft.author.preset_name = None;
        for review in &mut draft.reviews {
            review.agent.preset_name = None;
        }
        let Some(saved) = self.workflows.iter_mut().find(|w| w.id == id) else {
            self.settings_ui.wf_draft = Some(draft);
            self.refuse_workflow_edit(
                t("This workflow is no longer saved. Select another one.").to_string(),
                cx,
            );
            return;
        };
        *saved = draft.clone();
        self.settings_ui.wf_draft = Some(draft);
        self.settings_ui.wf_error = None;
        self.persist_workflows();
        cx.notify();
    }

    /// The agent a new workflow starts on: the toolbar's, when it can run a
    /// workflow step, else the first agent in the saved order that can. `None`
    /// when no agent can.
    fn new_workflow_agent(&self) -> Option<Uuid> {
        let usable = |preset: &AgentPreset| preset_usable(&self.presets, preset);
        self.presets
            .get(self.current_preset)
            .filter(|preset| usable(preset))
            .or_else(|| self.presets.iter().find(|preset| usable(preset)))
            .map(|preset| preset.id)
    }

    /// The project a new workflow goes on: the active one. With none, the feed
    /// says to open one.
    fn project_for_new_workflow(&mut self, cx: &mut Context<Self>) -> Option<Uuid> {
        let pid = self.workspace.active_project;
        if pid.is_none() {
            self.add_event(
                NotifKind::Error,
                t("Can't add a workflow").to_string(),
                t("Open a project first — a workflow runs in a specific project.").to_string(),
            );
            cx.notify();
        }
        pid
    }

    /// A new workflow on the active project, switched off, with
    /// [`Self::new_workflow_agent`] as its author.
    pub(super) fn add_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let Some(pid) = self.project_for_new_workflow(cx) else {
            return;
        };
        let mut workflow = Workflow::new(t("New workflow").to_string(), pid);
        if let Some(project) = self.workspace.project(pid) {
            workflow.project_name = project.name.clone();
        }
        workflow.author.preset_id = self.new_workflow_agent();
        let id = workflow.id;
        self.workflows.push(workflow);
        self.persist_workflows();
        self.open_workflow_editor(id, window, cx);
    }

    /// A new workflow from `template` on the active project, switched off, with
    /// the new workflow's agent as its author and its one reviewer. Nothing is
    /// opened: the caller shows its editor. `None` with no project to put it on.
    pub(super) fn new_workflow_from_template(
        &mut self,
        template: WorkflowTemplate,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let pid = self.project_for_new_workflow(cx)?;
        let preset = self.new_workflow_agent();
        let mut workflow = template.build(template_label(template), pid, preset);
        // The template names its review in English.
        for review in &mut workflow.reviews {
            review.name = t("Review").to_string();
        }
        if let Some(project) = self.workspace.project(pid) {
            workflow.project_name = project.name.clone();
        }
        let id = workflow.id;
        self.workflows.push(workflow);
        self.persist_workflows();
        Some(id)
    }

    /// A new workflow from `template`, with Settings open on it.
    pub(super) fn add_workflow_from_template(
        &mut self,
        template: WorkflowTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.new_workflow_from_template(template, cx) {
            self.open_workflow_settings(id, window, cx);
        }
    }

    /// Switch a saved workflow's schedule on or off, from outside its editor (a
    /// card's switch, `muxel ctl`), and save. An editor open on it follows, so
    /// its Save does not put the old value back. Returns whether it was found.
    pub(super) fn set_workflow_enabled(&mut self, id: Uuid, enabled: bool) -> bool {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let Some(saved) = self.workflows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        saved.enabled = enabled;
        if let Some(draft) = self.settings_ui.wf_draft.as_mut()
            && draft.id == id
        {
            draft.enabled = enabled;
        }
        self.persist_workflows();
        true
    }

    /// Copy a saved workflow, switched off, to just below it.
    pub(super) fn duplicate_workflow(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        let Some(index) = self.workflows.iter().position(|w| w.id == id) else {
            return;
        };
        let mut copy = self.workflows[index].clone();
        copy.id = Uuid::new_v4();
        copy.name = tf("{name} (copy)", &[("name", &copy.name)]);
        copy.enabled = false;
        // The copy's reviews are new steps, and its commands run before them.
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
        let copy_id = copy.id;
        self.workflows.insert(index + 1, copy);
        self.persist_workflows();
        // An editor in the view shows the copy, as Settings' does.
        let in_view = self.workflows_ui.editing == Some(id);
        self.open_workflow_editor(copy_id, window, cx);
        if in_view {
            self.workflows_ui.editing = Some(copy_id);
        }
    }

    /// Delete a workflow and its run file. Refused while it has a run in flight.
    pub(super) fn delete_workflow(&mut self, id: Uuid, cx: &mut Context<Self>) {
        // A team's shared workflow is removed from its card, not deleted here.
        if self.is_shared_run_id(id) {
            return;
        }
        // Another window may have saved since this one last looked: edit its list.
        self.reload_workflows_from_config();
        if self
            .workflow_engine
            .as_ref()
            .is_some_and(|engine| engine.is_running(id))
        {
            self.refuse_workflow_edit(
                t("This workflow has a run in progress. Stop the run, then delete it.").to_string(),
                cx,
            );
            return;
        }
        let Some(index) = self.workflows.iter().position(|w| w.id == id) else {
            return;
        };
        self.workflows.remove(index);
        // Nothing can run after a workflow that is gone.
        for other in &mut self.workflows {
            if other
                .after
                .as_ref()
                .is_some_and(|after| after.workflow_id == id)
            {
                other.after = None;
            }
        }
        if let Some(draft) = self.settings_ui.wf_draft.as_mut()
            && draft
                .after
                .as_ref()
                .is_some_and(|after| after.workflow_id == id)
        {
            draft.after = None;
        }
        if self.settings_ui.selected_workflow == Some(id) {
            let ui = &mut self.settings_ui;
            ui.selected_workflow = None;
            ui.wf_draft = None;
            ui.wf_step = 0;
            ui.wf_error = None;
        }
        if let Some(engine) = self.workflow_engine.as_mut() {
            engine.store().remove_runs(id);
            engine.forget_file(id);
        }
        self.persist_workflows();
        cx.notify();
    }

    // ===== The page =====

    /// The name of the workflow's project: the open project's, else the one
    /// the workflow stored.
    fn workflow_project_label(&self, workflow: &Workflow) -> String {
        self.workspace
            .project(workflow.project_id)
            .map_or_else(|| workflow.project_name.clone(), |p| p.name.clone())
    }

    pub(super) fn render_settings_workflows(
        &self,
        form: &Form,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = form.pal;
        let items = self
            .workflows
            .iter()
            .map(|workflow| {
                let id = workflow.id;
                let selected = self.settings_ui.selected_workflow == Some(id);
                let program = workflow
                    .author
                    .preset_id
                    .and_then(|id| self.presets.iter().find(|p| p.id == id))
                    .and_then(|p| p.program.clone());
                let mut item = self.list_item(
                    format!("workflow-row-{id}"),
                    agent_icon(
                        program.as_deref(),
                        form.rem * 0.9375,
                        form.item_fg(selected, !workflow.enabled),
                    )
                    .into_any_element(),
                    &workflow.name,
                    selected,
                    cx.listener(move |this, _e, window, cx| {
                        this.open_workflow_editor(id, window, cx)
                    }),
                );
                item.dim = !workflow.enabled;
                item.sub = Some(
                    format!(
                        "{} · {}",
                        unnamed_or(&self.workflow_project_label(workflow)),
                        schedule_summary(&workflow.schedule)
                    )
                    .into(),
                );
                item.trailing = (!workflow.enabled).then(|| {
                    div()
                        .text_xs()
                        .text_color(if selected {
                            form.item_fg(true, false)
                        } else {
                            pal.dim
                        })
                        .child(t("off"))
                        .into_any_element()
                });
                item
            })
            .collect();
        let detail = form.detail();
        let ui = &self.settings_ui;
        let editor = match (ui.selected_workflow, ui.wf_draft.as_ref()) {
            (Some(id), Some(draft))
                if draft.id == id && self.workflows.iter().any(|w| w.id == id) =>
            {
                self.render_workflow_editor(draft, &detail, cx)
            }
            _ => v_flex()
                .w(detail.w)
                .child(detail.empty(t("Select a workflow to edit, or add one.")))
                .child(self.workflow_templates_card(
                    &detail,
                    "wf-settings-template",
                    EditorPlace::Settings,
                    self.workspace.active_project.is_none(),
                    cx,
                ))
                .into_any_element(),
        };
        let list = form.master_detail(
            items,
            Some(
                add_button("add-workflow", t("New workflow"))
                    .on_click(cx.listener(|this, _e, window, cx| this.add_workflow(window, cx))),
            ),
            None,
            editor,
        );
        match self.render_settings_team_workflows(form, cx) {
            Some(team) => v_flex()
                .w(form.w)
                .gap(form.rem * 1.375)
                .child(list)
                .child(team)
                .into_any_element(),
            None => list.into_any_element(),
        }
    }

    /// The team whose workflows this window offers: the one its workspace works for,
    /// when this user may read its settings (see `sync_team_library`).
    pub(super) fn settings_team(&self) -> Option<Uuid> {
        self.bound_team()
            .filter(|team| team.grants().has(Permission::SettingsRead))
            .map(|team| team.id)
    }

    /// The rows of the team's workflows in Settings: one for each the team shares,
    /// in the team's order, then one for each the member has a state of that it no
    /// longer shares or whose library is not loaded.
    pub(super) fn team_workflow_lines(&self, library: Uuid) -> Vec<TeamWorkflowLine> {
        let team = self
            .library_hub
            .items(library)
            .map(|items| items.workflows.as_slice())
            .unwrap_or_default();
        let states: Vec<_> = self
            .shared_runtimes()
            .into_iter()
            .filter(|shared| shared.state.library == library)
            .collect();
        let said =
            |shared: &SharedRuntime| shared_status_label(&shared.status, &shared.workflow.reviews);
        let mut lines: Vec<TeamWorkflowLine> = team
            .iter()
            .map(|workflow| {
                let state = states
                    .iter()
                    .find(|shared| shared.state.item == workflow.id);
                TeamWorkflowLine {
                    item: workflow.id,
                    name: workflow.name.clone(),
                    said: state.map_or_else(|| t("Not switched on").to_string(), said),
                    action: match state {
                        Some(shared) if shared.status == SharedWorkflowStatus::On => {
                            TeamWorkflowAction::SwitchOff
                        }
                        _ => TeamWorkflowAction::SwitchOn,
                    },
                }
            })
            .collect();
        lines.extend(
            states
                .iter()
                .filter(|shared| !team.iter().any(|workflow| workflow.id == shared.state.item))
                .map(|shared| TeamWorkflowLine {
                    item: shared.state.item,
                    name: shared.state.name.clone(),
                    said: said(shared),
                    action: TeamWorkflowAction::Nothing,
                }),
        );
        lines
    }

    /// The window's team's workflows, below the user's own: one row each with
    /// where it stands, and the one thing to do about it. Rows only: a team's
    /// workflow has no editor, and the member sees all of it in the dialog that
    /// switches it on. `None` when the team shares none and the member has no
    /// state of one.
    fn render_settings_team_workflows(&self, form: &Form, cx: &mut Context<Self>) -> Option<Div> {
        let library = self.settings_team()?;
        let lines = self.team_workflow_lines(library);
        if lines.is_empty() {
            return None;
        }
        let rows = lines
            .into_iter()
            .map(|line| {
                let item = line.item;
                let key = item.simple();
                let control = match line.action {
                    TeamWorkflowAction::SwitchOff => {
                        Button::new(SharedString::from(format!("wf-team-off-{key}")))
                            .outline()
                            .small()
                            .label(t("Switch off"))
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                this.switch_off_shared_workflow(library, item, cx)
                            }))
                            .into_any_element()
                    }
                    TeamWorkflowAction::SwitchOn => {
                        Button::new(SharedString::from(format!("wf-team-on-{key}")))
                            .outline()
                            .small()
                            .label(t("Switch on…"))
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                this.open_workflow_switch_on(library, item, cx)
                            }))
                            .into_any_element()
                    }
                    TeamWorkflowAction::Nothing => div().into_any_element(),
                };
                Row::new(unnamed_or(&line.name), control).desc(line.said)
            })
            .collect();
        Some(
            form.group(Group::new(self.shared_team_name(library), rows), &[])
                .debug_selector(|| "workflow team section".to_string()),
        )
    }

    pub(super) fn render_workflow_editor(
        &self,
        draft: &Workflow,
        form: &Form,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = draft.id;
        let name = self
            .workflows
            .iter()
            .find(|w| w.id == id)
            .map(|w| unnamed_or(&w.name))
            .unwrap_or_default();
        let actions =
            vec![
                title_button("workflow-duplicate", t("Duplicate"))
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.duplicate_workflow(id, window, cx)
                    }))
                    .into_any_element(),
                self.delete_action(
                    "del-workflow",
                    t("Delete workflow?"),
                    tf(
                        "The “{name}” workflow and its run history will be deleted.",
                        &[("name", &name)],
                    ),
                    ConfirmAction::DeleteWorkflow(id),
                    cx,
                ),
            ];
        // "Share with team" first, as the other editors have it. What it shares
        // is the saved workflow, not this draft.
        let share = self.share_actions(Collection::Workflows, id, cx);
        let sharing = !share.is_empty();
        let actions: Vec<AnyElement> = share.into_iter().chain(actions).collect();
        let mut editor = v_flex()
            .w(form.w)
            .gap(form.rem)
            .child(form.editor_title(None, name, actions));
        if sharing {
            editor = editor.child(
                form.note(t(
                    "The team's copy has the prompt, agents, schedule and limits. Each member picks the project, and whether to open pull requests or file tasks, when switching it on.",
                ))
                .debug_selector(|| "workflow share note".to_string()),
            );
        }
        if let Some(error) = &self.settings_ui.wf_error {
            editor = editor.child(form.status(error.clone(), form.pal.danger));
        }
        editor
            .child(self.workflow_general(draft, form, cx))
            .child(self.workflow_steps(draft, form, cx))
            .child(self.workflow_review(draft, form, cx))
            .child(self.workflow_schedule(draft, form, cx))
            .child(self.workflow_each_run(draft, form, cx))
            .into_any_element()
    }

    fn workflow_general(&self, draft: &Workflow, form: &Form, cx: &mut Context<Self>) -> Div {
        let mut projects = Vec::new();
        // A project that is not on this computer is shown as the choice it is.
        if !draft.project_id.is_nil()
            && !self
                .workspace
                .projects
                .iter()
                .any(|p| p.id == draft.project_id)
        {
            projects
                .push(Seg::new(unnamed_or(&draft.project_name), true, |_, _, _| {}).disabled(true));
        }
        projects.extend(self.workspace.projects.iter().map(|project| {
            let pid = project.id;
            Seg::new(
                unnamed_or(&project.name),
                draft.project_id == pid,
                draft_click(cx, move |draft| draft.project_id = pid),
            )
        }));
        form.group(
            Group::new(
                t("General"),
                vec![
                    Row::new(t("Name"), form.input(&self.settings_ui.wf_name)),
                    Row::narrow(
                        t("Enabled on this computer"),
                        form.switch(
                            "workflow-enabled",
                            draft.enabled,
                            true,
                            cx.listener(|this, on: &bool, _w, cx| {
                                let on = *on;
                                this.edit_workflow(cx, move |draft| draft.enabled = on)
                            }),
                        ),
                    )
                    .desc(t(
                        "Runs on its schedule only while muxel is open, in the window that has the project.",
                    )),
                    form.choice_row(t("Project"), "workflow-project", projects),
                ],
            ),
            &[],
        )
    }

    /// What an agent that cannot be used is shown as.
    fn unusable_agent_label(&self, agent: &StepAgent, problem: PresetProblem) -> String {
        match problem {
            PresetProblem::Unset => t("No agent chosen").to_string(),
            PresetProblem::Missing => match agent.preset_name.as_deref().map(str::trim) {
                Some(name) if !name.is_empty() => {
                    tf("{name} (not on this computer)", &[("name", name)])
                }
                _ => t("Agent not on this computer").to_string(),
            },
            PresetProblem::NotTerminal | PresetProblem::NoProgram | PresetProblem::Unverified => {
                let name = agent
                    .preset_id
                    .and_then(|id| self.presets.iter().find(|preset| preset.id == id))
                    .map(|preset| unnamed_or(&preset.name))
                    .unwrap_or_default();
                tf("{name} (cannot run a workflow)", &[("name", &name)])
            }
        }
    }

    /// An agent as a row of the steps list says it: its name, and the model
    /// it will use.
    fn step_agent_line(&self, agent: &StepAgent) -> String {
        match step_preset(agent, &self.presets) {
            Ok(preset) => {
                let model = agent
                    .model
                    .as_ref()
                    .or(preset.model.as_ref())
                    .map(|model| model.trim())
                    .filter(|model| !model.is_empty());
                match model {
                    Some(model) => format!("{} · {model}", unnamed_or(&preset.name)),
                    None => unnamed_or(&preset.name),
                }
            }
            Err(problem) => self.unusable_agent_label(agent, problem),
        }
    }

    /// The steps of the pipeline as a list, and the fields of the one shown.
    fn workflow_steps(&self, draft: &Workflow, form: &Form, cx: &mut Context<Self>) -> Div {
        let ui = &self.settings_ui;
        let pal = form.pal;
        let rows = editor_rows(draft);
        let shown = clamped_row(draft, ui.wf_step);
        let shown_item = rows[shown];
        let row_w = form.w - px(2.0);

        let mut list = form.card().overflow_hidden();
        for (ix, item) in rows.iter().enumerate() {
            let selected = ix == shown;
            let fg = form.item_fg(selected, false);
            let (lead, lines) = match *item {
                PipelineItem::Command(index) => {
                    let Some(command) = draft.commands.get(index) else {
                        continue;
                    };
                    let name = command.display_name();
                    let name = if name.is_empty() {
                        t("New command").to_string()
                    } else {
                        name
                    };
                    let reviews = draft
                        .reviews
                        .iter()
                        .map(|review| (review.id, review.name.as_str()));
                    (
                        div().w(form.rem * 5.0).flex_none().child(
                            Icon::new(IconName::SquareTerminal)
                                .small()
                                .text_color(if selected { fg } else { pal.dim }),
                        ),
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(div().text_sm().truncate().child(name))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(if selected { fg } else { pal.dim })
                                    .child(command_slot_label(command.before, reviews)),
                            ),
                    )
                }
                PipelineItem::Author | PipelineItem::Review(_) => {
                    let (step, agent) = match *item {
                        PipelineItem::Review(index) => match draft.reviews.get(index) {
                            Some(review) => (StepRef::Review(index), &review.agent),
                            None => continue,
                        },
                        _ => (StepRef::Author, &draft.author),
                    };
                    let review_name = match step {
                        StepRef::Author => String::new(),
                        StepRef::Review(index) => draft
                            .reviews
                            .get(index)
                            .map(|review| review.name.trim().to_string())
                            .unwrap_or_default(),
                    };
                    (
                        div()
                            .w(form.rem * 5.0)
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(step_label(step)),
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .children(
                                (!review_name.is_empty())
                                    .then(|| div().text_sm().truncate().child(review_name)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(if selected { fg } else { pal.dim })
                                    .child(self.step_agent_line(agent)),
                            ),
                    )
                }
            };
            let mut row = div()
                .id(SharedString::from(format!("workflow-step-{ix}")))
                .w(row_w)
                .px(form.rem * 0.875)
                .py(form.rem * 0.5)
                .flex()
                .items_center()
                .gap_3()
                .cursor_pointer()
                .text_color(fg)
                .on_click(cx.listener(move |this, _e, window, cx| {
                    this.select_workflow_step(ix, window, cx)
                }))
                .child(lead)
                .child(lines);
            row = if selected {
                row.bg(pal.nav_selected)
            } else {
                let hover = pal.track.opacity(0.6);
                row.hover(move |style| style.bg(hover))
            };
            if ix > 0 {
                row = row.border_t_1().border_color(pal.divider);
            }
            list = list.child(row);
        }

        let mut buttons = div()
            .w(row_w)
            .px(form.rem * 0.875)
            .py(form.rem * 0.625)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(pal.divider);
        // Move and remove act on the review or the command shown.
        let command = matches!(shown_item, PipelineItem::Command(_));
        let moves = match shown_item {
            PipelineItem::Author => None,
            PipelineItem::Review(review) => Some((review > 0, review + 1 < draft.reviews.len())),
            PipelineItem::Command(index) => Some((
                command_neighbor(&draft.commands, index, false).is_some(),
                command_neighbor(&draft.commands, index, true).is_some(),
            )),
        };
        if let Some((can_up, can_down)) = moves {
            buttons = buttons
                .child(
                    Button::new("workflow-step-up")
                        .outline()
                        .small()
                        .label(t("Move up"))
                        .disabled(!can_up)
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            if command {
                                this.move_command_step(false, cx)
                            } else {
                                this.move_review_step(false, cx)
                            }
                        })),
                )
                .child(
                    Button::new("workflow-step-down")
                        .outline()
                        .small()
                        .label(t("Move down"))
                        .disabled(!can_down)
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            if command {
                                this.move_command_step(true, cx)
                            } else {
                                this.move_review_step(true, cx)
                            }
                        })),
                )
                .child(
                    Button::new("workflow-step-remove")
                        .outline()
                        .small()
                        .label(t("Remove"))
                        .on_click(cx.listener(move |this, _e, window, cx| {
                            if command {
                                this.remove_command_step(window, cx)
                            } else {
                                this.remove_review_step(window, cx)
                            }
                        })),
                );
        }
        buttons = buttons.child(
            Button::new("workflow-step-add")
                .outline()
                .small()
                .icon(IconName::Plus)
                .label(t("Add review step"))
                .disabled(draft.reviews.len() >= MAX_REVIEW_STEPS)
                .on_click(cx.listener(|this, _e, window, cx| this.add_review_step(window, cx))),
        );
        // At the most commands, the button says why it is off.
        let add_command = Button::new("workflow-command-add")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(t("Add command"));
        buttons = buttons.child(if draft.commands.len() >= MAX_COMMANDS {
            add_command
                .disabled(true)
                .tooltip(workflow_problem_label(&WorkflowProblem::TooManyCommands))
        } else {
            add_command
                .on_click(cx.listener(|this, _e, window, cx| this.add_command_step(window, cx)))
        });
        let list = list.child(buttons);

        // The fields of the step shown.
        let fields = match shown_item {
            PipelineItem::Command(index) => self.workflow_command_fields(draft, index, form, cx),
            PipelineItem::Author | PipelineItem::Review(_) => {
                self.workflow_agent_fields(draft, shown_item, form, cx)
            }
        };
        v_flex()
            .w(form.w)
            .gap(form.rem)
            .child(
                v_flex()
                    .w(form.w)
                    .gap_2()
                    .child(form.heading(t("Steps")))
                    .child(list),
            )
            .child(fields)
    }

    /// The fields of the author or review step shown: its name (a review's), its
    /// agent and how it is launched, and its prompt.
    fn workflow_agent_fields(
        &self,
        draft: &Workflow,
        item: PipelineItem,
        form: &Form,
        cx: &mut Context<Self>,
    ) -> Div {
        let ui = &self.settings_ui;
        let step = match item {
            PipelineItem::Review(index) => StepRef::Review(index),
            PipelineItem::Author | PipelineItem::Command(_) => StepRef::Author,
        };
        let agent = agent_step_of(item)
            .and_then(|agent| step_agent(draft, agent))
            .cloned()
            .unwrap_or_default();
        let mut agents = Vec::new();
        if let Err(problem) = step_preset(&agent, &self.presets) {
            agents.push(
                Seg::new(
                    self.unusable_agent_label(&agent, problem),
                    true,
                    |_, _, _| {},
                )
                .disabled(true),
            );
        }
        for preset in self
            .presets
            .iter()
            .filter(|preset| preset_usable(&self.presets, preset))
        {
            let id = preset.id;
            agents.push(self.preset_seg(
                preset,
                agent.preset_id == Some(id),
                cx.listener(move |this, _e, window, cx| {
                    this.set_workflow_step_agent(id, window, cx)
                }),
            ));
        }
        let mut who = Vec::new();
        if matches!(step, StepRef::Review(_)) {
            who.push(Row::new(t("Name"), form.input(&ui.wf_step_name)));
        }
        who.push(form.choice_row(t("Agent"), "workflow-agent", agents));
        let mut prompt = Row::stacked(t("Prompt"), form.text_area(&ui.wf_prompt, 6.0));
        if matches!(step, StepRef::Review(_)) {
            prompt = prompt.desc(t(
                "What the reviewer should check. muxel adds how the verdict is reported.",
            ));
        }
        let how = vec![
            Row::new(t("Model"), form.input(&ui.wf_model)),
            Row::new(t("Effort"), form.input(&ui.wf_effort)),
            self.presses_row(
                form,
                "workflow-presses",
                agent.auto_mode_presses,
                cx.listener(|this, _e, _w, cx| this.adjust_workflow_presses(-1, cx)),
                cx.listener(|this, _e, _w, cx| this.adjust_workflow_presses(1, cx)),
            ),
            prompt,
        ];
        v_flex()
            .w(form.w)
            .gap(form.rem)
            .child(form.group(Group::new(step_label(step), who), &[]))
            .child(form.note(t(
                "A workflow step can use a Claude, Codex, Grok or Antigravity agent.",
            )))
            .child(form.group(Group::new("", how), &[]))
    }

    /// The fields of the command step `index` shown: its name and command line (the
    /// step inputs), where it runs, its time limit and whether a failure ends the
    /// run.
    fn workflow_command_fields(
        &self,
        draft: &Workflow,
        index: usize,
        form: &Form,
        cx: &mut Context<Self>,
    ) -> Div {
        let ui = &self.settings_ui;
        let Some(command) = draft.commands.get(index) else {
            return div();
        };
        let id = command.id;
        let reviews = || {
            draft
                .reviews
                .iter()
                .map(|review| (review.id, review.name.as_str()))
        };
        let mut runs = Vec::new();
        // A command whose review is gone shows that, until a place is picked for it.
        if !slot_exists(draft, command.before) {
            let gone = command_slot_label(command.before, reviews());
            runs.push(Seg::new(gone, true, |_, _, _| {}).disabled(true));
        }
        let slots = std::iter::once(CommandSlot::Author)
            .chain(
                draft
                    .reviews
                    .iter()
                    .map(|review| CommandSlot::Review { id: review.id }),
            )
            .chain(std::iter::once(CommandSlot::End));
        for slot in slots {
            runs.push(Seg::new(
                command_slot_label(slot, reviews()),
                command.before == slot,
                cx.listener(move |this, _e, _w, cx| this.set_command_slot_of(id, slot, cx)),
            ));
        }
        let limit = command.timeout_minutes;
        let edit_limit = |up: bool| {
            draft_click(cx, move |draft| {
                edit_command(draft, id, |command| {
                    command.timeout_minutes = command_limit_after(command.timeout_minutes, up)
                })
            })
        };
        let rows = vec![
            Row::new(t("Name"), form.input(&ui.wf_step_name)),
            Row::stacked(t("Command"), form.text_area(&ui.wf_prompt, 4.0)).desc(t(
                "Runs without a terminal in the run's folder, in your login shell on macOS and Linux and in cmd.exe on Windows (first line only). What it prints goes to the next step: to the next command's input, or into the next agent's prompt.",
            )),
            form.choice_row(t("Runs"), "workflow-command-slot", runs),
            Row::new(
                t("Time limit (minutes)"),
                form.stepper(
                    "workflow-command-limit",
                    limit.to_string(),
                    (limit > STEP_LIMIT_MIN).then(|| edit_limit(false)),
                    (limit < MAX_COMMAND_TIMEOUT_MINUTES).then(|| edit_limit(true)),
                ),
            ),
            Row::narrow(
                t("Stop the run if it fails"),
                form.switch(
                    "workflow-command-stop",
                    command.stop_on_failure,
                    true,
                    cx.listener(move |this, on: &bool, _w, cx| {
                        let on = *on;
                        this.edit_workflow(cx, move |draft| {
                            edit_command(draft, id, |command| command.stop_on_failure = on)
                        })
                    }),
                ),
            )
            .desc(t(
                "Off: the run goes on and the next step is told how the command ended.",
            )),
        ];
        form.group(Group::new(command_label(index), rows), &[])
    }

    fn workflow_review(&self, draft: &Workflow, form: &Form, cx: &mut Context<Self>) -> Div {
        let rounds = draft.max_fix_rounds;
        let limit = draft.step_timeout_minutes;
        form.group(
            Group::new(
                t("Review"),
                vec![
                    Row::new(
                        t("Fix rounds"),
                        form.stepper(
                            "workflow-fix-rounds",
                            rounds.to_string(),
                            (rounds > 0).then(|| {
                                draft_click(cx, |draft| {
                                    draft.max_fix_rounds = draft.max_fix_rounds.saturating_sub(1)
                                })
                            }),
                            (rounds < MAX_FIX_ROUNDS).then(|| {
                                draft_click(cx, |draft| {
                                    draft.max_fix_rounds =
                                        (draft.max_fix_rounds + 1).min(MAX_FIX_ROUNDS)
                                })
                            }),
                        ),
                    )
                    .desc(t(
                        "How many times a run may send the author back to fix what a review found.",
                    )),
                    Row::new(
                        t("Step time limit (minutes)"),
                        form.stepper(
                            "workflow-step-limit",
                            limit.to_string(),
                            (limit > STEP_LIMIT_MIN).then(|| {
                                draft_click(cx, |draft| {
                                    draft.step_timeout_minutes =
                                        step_limit_after(draft.step_timeout_minutes, false)
                                })
                            }),
                            (limit < STEP_LIMIT_MAX).then(|| {
                                draft_click(cx, |draft| {
                                    draft.step_timeout_minutes =
                                        step_limit_after(draft.step_timeout_minutes, true)
                                })
                            }),
                        ),
                    ),
                ],
            ),
            &[],
        )
    }

    fn workflow_schedule(&self, draft: &Workflow, form: &Form, cx: &mut Context<Self>) -> Div {
        let ui = &self.settings_ui;
        let pal = form.pal;
        let repeat = Repeat::of(&draft.schedule.trigger);
        let repeats = [
            (Repeat::Manual, t("Manual")),
            (Repeat::Minutes, t("Every N minutes")),
            (Repeat::Hours, t("Every N hours")),
            (Repeat::At, t("At times")),
        ]
        .into_iter()
        .map(|(kind, label)| {
            Seg::new(
                label,
                repeat == kind,
                cx.listener(move |this, _e, window, cx| this.set_workflow_repeat(kind, window, cx)),
            )
        })
        .collect();
        let dim = |text: SharedString| div().text_sm().text_color(pal.dim).child(text);
        let mut rows = vec![form.choice_row(t("Repeat"), "workflow-repeat", repeats)];

        match &draft.schedule.trigger {
            Trigger::Manual => {}
            Trigger::EveryMinutes { .. } | Trigger::EveryHours { .. } => rows.push(Row::new(
                t("Every"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(form.input_w(&ui.wf_interval, form.rem * 5.0))
                    .child(dim(if repeat == Repeat::Minutes {
                        t("minutes")
                    } else {
                        t("hours")
                    })),
            )),
            Trigger::At { times } => {
                let mut chips = div().flex().flex_wrap().items_center().gap_1();
                for (ix, time) in times.iter().enumerate() {
                    chips = chips.child(
                        div()
                            .id(SharedString::from(format!("workflow-time-{ix}")))
                            .h(form.rem * 1.75)
                            .pl(form.rem * 0.625)
                            .pr(form.rem * 0.25)
                            .flex()
                            .items_center()
                            .gap_1()
                            .rounded(form.radius)
                            .bg(pal.track)
                            .border_1()
                            .border_color(pal.card_border)
                            .text_xs()
                            .text_color(pal.text)
                            .child(format!("{:02}:{:02}", time.hour, time.minute))
                            .child(
                                Button::new(SharedString::from(format!("workflow-time-del-{ix}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .tooltip(t("Remove"))
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.remove_workflow_time(ix, cx)
                                    })),
                            ),
                    );
                }
                if times.is_empty() {
                    chips = chips.child(dim(t("No times yet.")));
                }
                rows.push(
                    Row::stacked(
                        t("Times"),
                        v_flex().gap_2().child(chips).child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(form.input_w(&ui.wf_time, form.rem * 6.0))
                                .child(
                                    Button::new("workflow-time-add")
                                        .outline()
                                        .small()
                                        .label(t("Add"))
                                        .on_click(cx.listener(|this, _e, window, cx| {
                                            this.add_workflow_time(window, cx);
                                        })),
                                ),
                        ),
                    )
                    .desc(t("Local time, 24-hour, as HH:MM.")),
                );
            }
        }

        if repeat != Repeat::Manual {
            let days = draft.schedule.days;
            let cells = (0..7u8)
                .map(|day| {
                    Seg::new(
                        weekday_short(day),
                        days.allows(day),
                        draft_click(cx, move |draft| {
                            draft.schedule.days = toggle_day(draft.schedule.days, day)
                        }),
                    )
                })
                .collect();
            let shortcuts = vec![
                Seg::new(
                    t("Every day"),
                    days.is_every_day(),
                    draft_click(cx, |draft| draft.schedule.days = DayMask::EVERY_DAY),
                ),
                Seg::new(
                    t("Weekdays"),
                    is_weekdays(days),
                    draft_click(cx, |draft| draft.schedule.days = DayMask::WEEKDAYS),
                ),
            ];
            rows.push(Row::stacked(
                t("Days"),
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(form.segmented("workflow-days", cells))
                    .child(form.segmented("workflow-days-quick", shortcuts)),
            ));
        }

        rows.push(
            Row::narrow(
                t("Only when the project changed"),
                form.switch(
                    "workflow-only-changed",
                    draft.only_when_changed,
                    true,
                    cx.listener(|this, on: &bool, _w, cx| {
                        let on = *on;
                        this.edit_workflow(cx, move |draft| draft.only_when_changed = on)
                    }),
                ),
            )
            .desc(t(
                "Skip a run when the project's latest commit has not changed since the last run.",
            )),
        );

        let runs = draft.max_runs_per_day;
        rows.push(
            Row::new(
                t("Runs per day"),
                form.stepper(
                    "workflow-runs-per-day",
                    runs.to_string(),
                    (runs > 0).then(|| {
                        draft_click(cx, |draft| {
                            draft.max_runs_per_day = draft.max_runs_per_day.saturating_sub(1)
                        })
                    }),
                    Some(draft_click(cx, |draft| {
                        draft.max_runs_per_day = draft.max_runs_per_day.saturating_add(1)
                    })),
                ),
            )
            .desc(t("0 means no limit.")),
        );

        // Also run after another workflow.
        let offered = chain_offered(draft, &self.workflows);
        let current = draft.after.as_ref().map(|after| after.workflow_id);
        let mut after = vec![Seg::new(
            t("None"),
            current.is_none(),
            draft_click(cx, |draft| draft.after = None),
        )];
        if current.is_some_and(|id| !self.workflows.iter().any(|w| w.id == id)) {
            after.push(Seg::new(t("(deleted workflow)"), true, |_, _, _| {}).disabled(true));
        }
        for other in self.workflows.iter().filter(|w| w.id != draft.id) {
            let other_id = other.id;
            after.push(
                Seg::new(
                    unnamed_or(&other.name),
                    current == Some(other_id),
                    draft_click(cx, move |draft| {
                        let when = draft.after.as_ref().map(|a| a.when).unwrap_or_default();
                        draft.after = Some(ChainTrigger {
                            workflow_id: other_id,
                            when,
                        });
                    }),
                )
                .disabled(!offered.contains(&other_id) && current != Some(other_id)),
            );
        }
        rows.push(form.choice_row(t("Also run after"), "workflow-after", after));
        if let Some(chain) = &draft.after {
            let when_seg = |label: SharedString, when: ChainWhen| {
                Seg::new(
                    label,
                    chain.when == when,
                    draft_click(cx, move |draft| {
                        if let Some(after) = draft.after.as_mut() {
                            after.when = when;
                        }
                    }),
                )
            };
            rows.push(form.choice_row(
                t("Run when it"),
                "workflow-after-when",
                vec![
                    when_seg(t("finishes"), ChainWhen::Finished),
                    when_seg(t("passes review"), ChainWhen::Passed),
                ],
            ));
        }

        form.group(Group::new(t("Schedule"), rows), &[])
    }

    fn workflow_each_run(&self, draft: &Workflow, form: &Form, cx: &mut Context<Self>) -> Div {
        let isolation = [
            (Isolation::Worktree, t("New worktree")),
            (Isolation::InPlace, t("Project folder")),
        ]
        .into_iter()
        .map(|(kind, label)| {
            Seg::new(
                label,
                draft.isolation == kind,
                draft_click(cx, move |draft| draft.isolation = kind),
            )
        })
        .collect();

        // A pull request is opened from the run's own worktree, after a review.
        let can_open_pr = draft.isolation == Isolation::Worktree && !draft.reviews.is_empty();
        let on_pass = vec![
            Seg::new(
                t("Leave the changes"),
                draft.on_pass == OnPass::Nothing,
                draft_click(cx, |draft| draft.on_pass = OnPass::Nothing),
            ),
            Seg::new(
                t("Open a draft pull request"),
                draft.on_pass == OnPass::DraftPr,
                draft_click(cx, |draft| draft.on_pass = OnPass::DraftPr),
            )
            .disabled(!can_open_pr),
        ];

        // Tasks are a muxel Cloud feature. Turning the switch off always works.
        let tasks = self.tasks_available();
        let task_on = draft.task_on_changes;
        let rows = vec![
            form.choice_row(t("Run in"), "workflow-isolation", isolation),
            form.choice_row(t("When every review passes"), "workflow-on-pass", on_pass)
                .warn((!can_open_pr).then(|| {
                    t("A draft pull request needs a new worktree and at least one review step.")
                })),
            Row::narrow(
                t("File a task when a review still wants changes"),
                form.switch(
                    "workflow-task",
                    task_on,
                    tasks || task_on,
                    cx.listener(|this, on: &bool, _w, cx| {
                        let on = *on;
                        this.edit_workflow(cx, move |draft| draft.task_on_changes = on)
                    }),
                ),
            )
            .warn((!tasks).then(|| t("Tasks need muxel Cloud, with sync on your plan."))),
            Row::narrow(
                t("Keep the run's panes open"),
                form.switch(
                    "workflow-keep-panes",
                    draft.keep_panes,
                    true,
                    cx.listener(|this, on: &bool, _w, cx| {
                        let on = *on;
                        this.edit_workflow(cx, move |draft| draft.keep_panes = on)
                    }),
                ),
            ),
        ];
        form.group(Group::new(t("Each run"), rows), &[])
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Repeat, RowKey, add_command, agent_step_of, chain_offered, clamped_row,
        command_limit_after, command_neighbor, default_review_preset, edit_command, editor_rows,
        is_weekdays, item_at, move_command, move_review, parse_time_of_day, preset_usable,
        remove_review, row_above, row_key, row_of, set_command_slot, step_agent, step_agent_mut,
        step_limit_after, toggle_day, with_time,
    };
    use muxel_core::AgentPreset;
    use muxel_core::workflow::{
        ChainTrigger, ChainWhen, CommandSlot, CommandStep, DEFAULT_COMMAND_TIMEOUT_MINUTES,
        DayMask, MAX_COMMAND_TIMEOUT_MINUTES, MAX_COMMANDS, PipelineItem, ReviewStep, StepAgent,
        TimeOfDay, Trigger, Workflow,
    };
    use uuid::Uuid;

    fn time(hour: u8, minute: u8) -> TimeOfDay {
        TimeOfDay { hour, minute }
    }

    fn workflow(name: &str) -> Workflow {
        Workflow::new(name, Uuid::new_v4())
    }

    /// `workflow` runs after `target`.
    fn after(workflow: &mut Workflow, target: &Workflow) {
        workflow.after = Some(ChainTrigger {
            workflow_id: target.id,
            when: ChainWhen::Finished,
        });
    }

    fn review(name: &str) -> ReviewStep {
        ReviewStep {
            id: Uuid::new_v4(),
            name: name.into(),
            agent: StepAgent::default(),
            prompt: String::new(),
        }
    }

    // --- Time of day ---

    #[test]
    fn a_time_is_hh_mm_in_range() {
        assert_eq!(parse_time_of_day("09:30"), Some(time(9, 30)));
        assert_eq!(parse_time_of_day("00:00"), Some(time(0, 0)));
        assert_eq!(parse_time_of_day("23:59"), Some(time(23, 59)));
        assert_eq!(parse_time_of_day("  14:05 "), Some(time(14, 5)));
        // An hour without its leading zero is still the hour.
        assert_eq!(parse_time_of_day("9:30"), Some(time(9, 30)));
    }

    #[test]
    fn anything_else_is_not_a_time() {
        for text in [
            "",
            ":",
            "9",
            "0930",
            "24:00",
            "12:60",
            "99:99",
            "12:5",
            "12:345",
            "123:45",
            "-1:30",
            "+9:30",
            "9:+5",
            "ab:cd",
            "12:3x",
            "12.30",
            "12 :30",
            "１２:３０",
            "12:30:00",
        ] {
            assert_eq!(parse_time_of_day(text), None, "{text:?}");
        }
    }

    #[test]
    fn times_are_kept_sorted_and_once() {
        let times = with_time(&[time(14, 0), time(2, 0)], time(9, 30));
        assert_eq!(times, [time(2, 0), time(9, 30), time(14, 0)]);
        // The same time again changes nothing.
        assert_eq!(with_time(&times, time(9, 30)), times);
        // The first time goes in an empty list.
        assert_eq!(with_time(&[], time(0, 0)), [time(0, 0)]);
        // Sorted by hour, then minute.
        assert_eq!(
            with_time(&[time(9, 45)], time(9, 5)),
            [time(9, 5), time(9, 45)]
        );
    }

    // --- Days ---

    #[test]
    fn clicking_a_day_of_every_day_leaves_that_day_out() {
        let tuesday_out = toggle_day(DayMask::EVERY_DAY, 1);
        assert!(!tuesday_out.allows(1));
        assert!(
            (0..7)
                .filter(|day| *day != 1)
                .all(|day| tuesday_out.allows(day))
        );
        // Clicking it again puts it back, and seven days are every day.
        assert_eq!(toggle_day(tuesday_out, 1), DayMask::EVERY_DAY);
    }

    #[test]
    fn days_are_toggled_one_at_a_time() {
        let monday = toggle_day(toggle_day(DayMask::WEEKDAYS, 1), 2);
        assert!(monday.allows(0) && !monday.allows(1) && !monday.allows(2));
        assert!(monday.allows(3) && monday.allows(4) && !monday.allows(5));
        assert!(toggle_day(DayMask::WEEKDAYS, 5).allows(5));
        assert!(toggle_day(DayMask::WEEKDAYS, 5).allows(0));
        // Saturday and Sunday on top of the weekdays is every day.
        assert_eq!(
            toggle_day(toggle_day(DayMask::WEEKDAYS, 5), 6),
            DayMask::EVERY_DAY
        );
    }

    #[test]
    fn the_last_day_cannot_be_turned_off() {
        let only_monday = DayMask(0b0000_0001);
        assert_eq!(toggle_day(only_monday, 0), only_monday);
        assert!(toggle_day(only_monday, 3).allows(3));
        assert!(toggle_day(only_monday, 3).allows(0));
    }

    #[test]
    fn the_shortcuts_are_every_day_and_weekdays() {
        assert!(is_weekdays(DayMask::WEEKDAYS));
        assert!(!is_weekdays(DayMask::EVERY_DAY));
        assert!(!is_weekdays(DayMask(0b0011_1111)));
        assert!(!is_weekdays(DayMask(0b0000_1111)));
        // A bit past Sunday is no day.
        assert!(is_weekdays(DayMask(0b1001_1111)));
        assert!(DayMask::EVERY_DAY.is_every_day());
        assert!(!DayMask::WEEKDAYS.is_every_day());
    }

    // --- Chain ---

    #[test]
    fn a_workflow_is_offered_every_other_one_that_does_not_lead_back() {
        let a = workflow("A");
        let mut b = workflow("B");
        let mut c = workflow("C");
        let d = workflow("D");
        after(&mut b, &a);
        after(&mut c, &b);
        let all = vec![a.clone(), b.clone(), c.clone(), d.clone()];

        // A is at the head of A <- B <- C: it cannot run after either of them.
        assert_eq!(chain_offered(&a, &all), [d.id]);
        // B can follow A or D, not C, which follows B.
        assert_eq!(chain_offered(&b, &all), [a.id, d.id]);
        assert_eq!(chain_offered(&c, &all), [a.id, b.id, d.id]);
        // D is free to follow any.
        assert_eq!(chain_offered(&d, &all), [a.id, b.id, c.id]);
        // Never itself, and nothing to offer alone.
        assert!(!chain_offered(&a, &all).contains(&a.id));
        assert!(chain_offered(&a, std::slice::from_ref(&a)).is_empty());
    }

    #[test]
    fn another_workflows_saved_link_decides_and_the_drafts_own_does_not() {
        let mut a = workflow("A");
        let b = workflow("B");
        let c = workflow("C");
        // Saved: A runs after B.
        after(&mut a, &b);
        let all = vec![a.clone(), b.clone(), c.clone()];
        // B may not run after A, whose saved link leads back to it.
        assert_eq!(chain_offered(&b, &all), [c.id]);
        // A's draft is offered every other workflow: each choice replaces the
        // link it has saved, so being chained after B now does not matter.
        assert_eq!(chain_offered(&a, &all), [b.id, c.id]);
        let mut cleared = a.clone();
        cleared.after = None;
        assert_eq!(chain_offered(&cleared, &all), [b.id, c.id]);
    }

    // --- Review steps and their agents ---

    #[test]
    fn a_review_moves_one_place_and_stops_at_the_ends() {
        let mut reviews = vec![review("a"), review("b"), review("c")];
        assert_eq!(move_review(&mut reviews, 0, false), None);
        assert_eq!(move_review(&mut reviews, 2, true), None);
        assert_eq!(move_review(&mut reviews, 5, true), None);
        assert_eq!(move_review(&mut reviews, 0, true), Some(1));
        let names: Vec<_> = reviews.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["b", "a", "c"]);
        assert_eq!(move_review(&mut reviews, 2, false), Some(1));
        let names: Vec<_> = reviews.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["b", "c", "a"]);
    }

    #[test]
    fn step_zero_is_the_author_and_step_n_is_review_n_minus_one() {
        let mut workflow = workflow("W");
        workflow.reviews = vec![review("a"), review("b")];
        let author = Uuid::new_v4();
        workflow.author.preset_id = Some(author);
        assert_eq!(
            step_agent(&workflow, 0).and_then(|a| a.preset_id),
            Some(author)
        );
        let second = Uuid::new_v4();
        step_agent_mut(&mut workflow, 2).unwrap().preset_id = Some(second);
        assert_eq!(workflow.reviews[1].agent.preset_id, Some(second));
        assert_eq!(workflow.reviews[0].agent.preset_id, None);
        assert!(step_agent(&workflow, 3).is_none());
        assert!(step_agent_mut(&mut workflow, 9).is_none());
    }

    #[test]
    fn a_new_review_starts_on_another_usable_agent() {
        let claude = AgentPreset::claude();
        let codex = AgentPreset::codex();
        let shell = AgentPreset::shell();
        let presets = vec![shell.clone(), claude.clone(), codex.clone()];
        assert!(preset_usable(&presets, &claude) && preset_usable(&presets, &codex));
        assert!(!preset_usable(&presets, &shell));
        // Not the author's agent, and never the shell.
        assert_eq!(
            default_review_preset(&presets, Some(claude.id)),
            Some(codex.id)
        );
        assert_eq!(
            default_review_preset(&presets, Some(codex.id)),
            Some(claude.id)
        );
        assert_eq!(default_review_preset(&presets, None), Some(claude.id));
        // With only the author's agent to use, it reviews itself.
        let alone = vec![shell, claude.clone()];
        assert_eq!(
            default_review_preset(&alone, Some(claude.id)),
            Some(claude.id)
        );
        // Nothing usable, nothing chosen.
        assert_eq!(default_review_preset(&[AgentPreset::shell()], None), None);
    }

    #[test]
    fn the_step_time_limit_moves_by_a_stride_inside_its_range() {
        assert_eq!(step_limit_after(60, true), 65);
        assert_eq!(step_limit_after(60, false), 55);
        assert_eq!(step_limit_after(3, false), 1);
        assert_eq!(step_limit_after(1, false), 1);
        assert_eq!(step_limit_after(718, true), 720);
        assert_eq!(step_limit_after(720, true), 720);
        // A value from outside the range is brought into it.
        assert_eq!(step_limit_after(5000, true), 720);
        assert_eq!(step_limit_after(0, true), 5);
    }

    #[test]
    fn each_repeat_starts_from_a_trigger_of_its_own_kind() {
        for repeat in [Repeat::Manual, Repeat::Minutes, Repeat::Hours, Repeat::At] {
            assert_eq!(Repeat::of(&repeat.starting_trigger()), repeat);
        }
        assert!(matches!(
            Repeat::At.starting_trigger(),
            Trigger::At { times } if times == [time(9, 0)]
        ));
    }

    // --- Command steps in the step list ---

    /// A workflow with reviews `Look` (id 0xA1) and `Check` (id 0xA2), and a command
    /// at each place: `end`, `author`, `look`, and `gone`, which runs before a
    /// review the workflow does not have.
    fn with_commands() -> Workflow {
        let mut workflow = workflow("W");
        workflow.reviews = vec![review("Look"), review("Check")];
        workflow.reviews[0].id = Uuid::from_u128(0xA1);
        workflow.reviews[1].id = Uuid::from_u128(0xA2);
        let command = |name: &str, before| CommandStep {
            id: Uuid::new_v4(),
            name: name.into(),
            command: format!("run {name}"),
            before,
            timeout_minutes: DEFAULT_COMMAND_TIMEOUT_MINUTES,
            stop_on_failure: false,
        };
        workflow.commands = vec![
            command("end", CommandSlot::End),
            command("author", CommandSlot::Author),
            command(
                "look",
                CommandSlot::Review {
                    id: Uuid::from_u128(0xA1),
                },
            ),
            command(
                "gone",
                CommandSlot::Review {
                    id: Uuid::from_u128(0x99),
                },
            ),
        ];
        workflow
    }

    /// Where command `id` runs.
    fn slot_of(workflow: &Workflow, id: Uuid) -> CommandSlot {
        workflow
            .commands
            .iter()
            .find(|command| command.id == id)
            .unwrap()
            .before
    }

    /// The names of the commands, in the order of the rows that show them.
    fn command_rows(workflow: &Workflow) -> Vec<String> {
        editor_rows(workflow)
            .into_iter()
            .filter_map(|item| match item {
                PipelineItem::Command(index) => Some(workflow.commands[index].name.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_rows_are_the_pipeline_and_then_the_commands_it_leaves_out() {
        let workflow = with_commands();
        assert_eq!(
            editor_rows(&workflow),
            [
                PipelineItem::Command(1),
                PipelineItem::Author,
                PipelineItem::Command(2),
                PipelineItem::Review(0),
                PipelineItem::Review(1),
                PipelineItem::Command(0),
                // A command whose review is gone is still a row.
                PipelineItem::Command(3),
            ]
        );
        // With no command it is the author and the reviews, as it always was.
        let plain = {
            let mut plain = workflow.clone();
            plain.commands.clear();
            plain
        };
        assert_eq!(
            editor_rows(&plain),
            [
                PipelineItem::Author,
                PipelineItem::Review(0),
                PipelineItem::Review(1)
            ]
        );
        assert_eq!(item_at(&plain, 2), Some(PipelineItem::Review(1)));
        assert_eq!(item_at(&plain, 3), None);
        // A row past the end is the last one, for what shows the row.
        assert_eq!(clamped_row(&plain, 9), 2);
        assert_eq!(clamped_row(&plain, 1), 1);
    }

    #[test]
    fn the_agent_a_row_has_is_counted_from_the_author() {
        assert_eq!(agent_step_of(PipelineItem::Author), Some(0));
        assert_eq!(agent_step_of(PipelineItem::Review(0)), Some(1));
        assert_eq!(agent_step_of(PipelineItem::Review(3)), Some(4));
        assert_eq!(agent_step_of(PipelineItem::Command(0)), None);
    }

    #[test]
    fn a_row_is_found_again_by_what_it_is_after_the_rows_move() {
        let mut workflow = with_commands();
        let look = workflow.commands[2].id;
        let key = RowKey::Command(look);
        assert_eq!(row_of(&workflow, key), Some(2));
        assert_eq!(
            row_key(&workflow, PipelineItem::Command(2)),
            Some(RowKey::Command(look))
        );
        // The author, and the reviews with the commands before them, move.
        set_command_slot(&mut workflow, look, CommandSlot::Author);
        assert_eq!(row_of(&workflow, key), Some(1));
        assert_eq!(row_of(&workflow, RowKey::Author), Some(2));
        assert_eq!(
            row_of(&workflow, RowKey::Review(Uuid::from_u128(0xA2))),
            Some(4)
        );
        assert_eq!(row_of(&workflow, RowKey::Command(Uuid::new_v4())), None);
        assert_eq!(row_key(&workflow, PipelineItem::Command(9)), None);
        assert_eq!(row_key(&workflow, PipelineItem::Review(9)), None);
        // The row above is named by what it is.
        assert_eq!(row_above(&workflow, 0), None);
        assert_eq!(row_above(&workflow, 2), Some(key));
        assert_eq!(row_above(&workflow, 99), None);
    }

    #[test]
    fn a_new_command_runs_before_the_agent_step_shown() {
        let mut workflow = with_commands();
        let (author, look) = (workflow.commands[1].id, workflow.commands[2].id);

        // Before the author: last of the commands there, so right before it.
        let first = add_command(&mut workflow, PipelineItem::Author).unwrap();
        let added = workflow.commands.last().unwrap();
        assert_eq!(added.id, first);
        assert_eq!(added.before, CommandSlot::Author);
        assert_eq!(added.timeout_minutes, DEFAULT_COMMAND_TIMEOUT_MINUTES);
        assert!(added.name.is_empty() && added.command.is_empty() && !added.stop_on_failure);
        assert_eq!(
            command_rows(&workflow),
            ["author", "", "look", "end", "gone"]
        );

        // Before the second review.
        let second = add_command(&mut workflow, PipelineItem::Review(1)).unwrap();
        assert_eq!(
            workflow.commands.last().unwrap().before,
            CommandSlot::Review {
                id: Uuid::from_u128(0xA2)
            }
        );
        assert_ne!(first, second);

        // Where the command shown runs, and right after it.
        let third = add_command(&mut workflow, PipelineItem::Command(1)).unwrap();
        let rows = editor_rows(&workflow);
        let place = |id| {
            rows.iter()
                .position(|item| row_key(&workflow, *item) == Some(RowKey::Command(id)))
                .unwrap()
        };
        assert_eq!(place(third), place(author) + 1);
        assert_eq!(
            place(third) + 1,
            place(first),
            "ahead of the one that was last"
        );
        assert_eq!(slot_of(&workflow, third), CommandSlot::Author);
        // After a command of a review, in that review's place.
        let at_look = workflow.commands.iter().position(|c| c.id == look).unwrap();
        let fourth = add_command(&mut workflow, PipelineItem::Command(at_look)).unwrap();
        assert_eq!(slot_of(&workflow, fourth), slot_of(&workflow, look));

        // After one whose review is gone it goes to the end, where it can be seen.
        let gone = workflow
            .commands
            .iter()
            .position(|c| c.name == "gone")
            .unwrap();
        let fifth = add_command(&mut workflow, PipelineItem::Command(gone)).unwrap();
        assert_eq!(slot_of(&workflow, fifth), CommandSlot::End);
        // And with a review that is not there, or a command that is not.
        let sixth = add_command(&mut workflow, PipelineItem::Review(9)).unwrap();
        assert_eq!(slot_of(&workflow, sixth), CommandSlot::End);
    }

    #[test]
    fn a_workflow_has_no_more_commands_than_the_limit() {
        let mut workflow = workflow("W");
        for _ in 0..MAX_COMMANDS {
            assert!(add_command(&mut workflow, PipelineItem::Author).is_some());
        }
        let before = workflow.commands.clone();
        assert_eq!(add_command(&mut workflow, PipelineItem::Author), None);
        assert_eq!(add_command(&mut workflow, PipelineItem::Command(0)), None);
        assert_eq!(workflow.commands, before);
    }

    #[test]
    fn a_command_moves_among_those_that_run_at_the_same_place() {
        let mut workflow = workflow("W");
        for (name, before) in [
            ("a1", CommandSlot::Author),
            ("e1", CommandSlot::End),
            ("a2", CommandSlot::Author),
            ("e2", CommandSlot::End),
            ("a3", CommandSlot::Author),
        ] {
            let id = add_command(&mut workflow, PipelineItem::Author).unwrap();
            let command = workflow.commands.iter_mut().find(|c| c.id == id).unwrap();
            command.name = name.into();
            command.before = before;
        }
        assert_eq!(command_rows(&workflow), ["a1", "a2", "a3", "e1", "e2"]);

        // a2 is the second at the author: it swaps with a3 below and a1 above,
        // past the end commands between them in the list.
        assert_eq!(command_neighbor(&workflow.commands, 2, true), Some(4));
        assert_eq!(command_neighbor(&workflow.commands, 2, false), Some(0));
        assert_eq!(move_command(&mut workflow.commands, 2, true), Some(4));
        assert_eq!(command_rows(&workflow), ["a1", "a3", "a2", "e1", "e2"]);
        assert_eq!(move_command(&mut workflow.commands, 4, false), Some(2));
        assert_eq!(command_rows(&workflow), ["a1", "a2", "a3", "e1", "e2"]);

        // Nowhere to go at either end of a place, or past the list.
        assert_eq!(move_command(&mut workflow.commands, 0, false), None);
        assert_eq!(move_command(&mut workflow.commands, 4, true), None);
        assert_eq!(move_command(&mut workflow.commands, 7, true), None);
        // The one command of a place never moves.
        let mut lone = Workflow::new("Lone", Uuid::new_v4());
        lone.reviews = vec![review("R")];
        let id = add_command(&mut lone, PipelineItem::Review(0)).unwrap();
        let index = lone.commands.iter().position(|c| c.id == id).unwrap();
        assert_eq!(move_command(&mut lone.commands, index, true), None);
        assert_eq!(move_command(&mut lone.commands, index, false), None);
    }

    #[test]
    fn a_command_moved_to_another_place_is_last_there() {
        let mut workflow = with_commands();
        let author = workflow.commands[1].id;
        let end = workflow.commands[0].id;
        set_command_slot(&mut workflow, author, CommandSlot::End);
        assert_eq!(command_rows(&workflow), ["look", "end", "author", "gone"]);
        set_command_slot(&mut workflow, end, CommandSlot::Author);
        assert_eq!(command_rows(&workflow), ["end", "look", "author", "gone"]);
        // A command that is not there changes nothing.
        let before = workflow.commands.clone();
        set_command_slot(&mut workflow, Uuid::new_v4(), CommandSlot::End);
        assert_eq!(workflow.commands, before);
    }

    #[test]
    fn removing_a_review_moves_its_commands_to_the_next_review_or_the_end() {
        let at = |id: u128| CommandSlot::Review {
            id: Uuid::from_u128(id),
        };
        let build = || {
            let mut workflow = workflow("W");
            workflow.reviews = vec![review("one"), review("two"), review("three")];
            for (n, review) in workflow.reviews.iter_mut().enumerate() {
                review.id = Uuid::from_u128(0xA1 + n as u128);
            }
            let slots = [
                ("end", CommandSlot::End),
                ("two-b", at(0xA2)),
                ("one-a", at(0xA1)),
                ("three", at(0xA3)),
                ("one-b", at(0xA1)),
            ];
            for (name, before) in slots {
                let id = add_command(&mut workflow, PipelineItem::Author).unwrap();
                let command = workflow.commands.iter_mut().find(|c| c.id == id).unwrap();
                command.name = name.into();
                command.before = before;
            }
            workflow
        };
        let slot_of = |workflow: &Workflow, name: &str| {
            workflow
                .commands
                .iter()
                .find(|command| command.name == name)
                .unwrap()
                .before
        };

        // The first review: its commands go to the second, ahead of that one's own
        // as they ran ahead of everything after the first review.
        let mut workflow = build();
        remove_review(&mut workflow, 0);
        assert_eq!(workflow.reviews.len(), 2);
        assert_eq!(slot_of(&workflow, "one-a"), at(0xA2));
        assert_eq!(slot_of(&workflow, "one-b"), at(0xA2));
        assert_eq!(slot_of(&workflow, "two-b"), at(0xA2));
        assert_eq!(
            command_rows(&workflow),
            ["one-a", "one-b", "two-b", "three", "end"]
        );
        // The author, the two reviews left and the five commands.
        assert_eq!(editor_rows(&workflow).len(), 1 + 2 + 5);

        // The middle one.
        let mut workflow = build();
        remove_review(&mut workflow, 1);
        assert_eq!(slot_of(&workflow, "two-b"), at(0xA3));
        assert_eq!(slot_of(&workflow, "one-a"), at(0xA1));
        assert_eq!(
            command_rows(&workflow),
            ["one-a", "one-b", "two-b", "three", "end"]
        );

        // The last one: its commands go to the end of the run, ahead of what is there.
        let mut workflow = build();
        remove_review(&mut workflow, 2);
        assert_eq!(slot_of(&workflow, "three"), CommandSlot::End);
        assert_eq!(
            command_rows(&workflow),
            ["one-a", "one-b", "two-b", "three", "end"]
        );
        // And the only review.
        let mut one = workflow_with_one_review();
        remove_review(&mut one, 0);
        assert!(one.commands.iter().all(|c| c.before == CommandSlot::End));
        assert!(one.reviews.is_empty());

        // Every command still has a place that exists, whichever review went.
        for index in 0..3 {
            let mut workflow = build();
            remove_review(&mut workflow, index);
            assert_eq!(workflow.commands.len(), 5);
            assert!(
                workflow
                    .commands
                    .iter()
                    .all(|command| match command.before {
                        CommandSlot::Review { id } => workflow.reviews.iter().any(|r| r.id == id),
                        _ => true,
                    }),
                "review {index}"
            );
            assert_eq!(
                editor_rows(&workflow).len(),
                1 + workflow.reviews.len() + 5,
                "every command is still in the pipeline"
            );
        }
    }

    /// One review, with a command before it and one at the end.
    fn workflow_with_one_review() -> Workflow {
        let mut workflow = workflow("W");
        workflow.reviews = vec![review("only")];
        for before in [
            CommandSlot::Review {
                id: workflow.reviews[0].id,
            },
            CommandSlot::End,
        ] {
            let id = add_command(&mut workflow, PipelineItem::Author).unwrap();
            workflow
                .commands
                .iter_mut()
                .find(|c| c.id == id)
                .unwrap()
                .before = before;
        }
        workflow
    }

    #[test]
    fn removing_one_of_two_reviews_with_one_id_leaves_the_commands_with_the_other() {
        let mut workflow = workflow_with_one_review();
        let mut twin = workflow.reviews[0].clone();
        twin.name = "twin".into();
        workflow.reviews.push(twin);
        let before = workflow.commands.clone();
        remove_review(&mut workflow, 1);
        assert_eq!(workflow.commands, before);
    }

    #[test]
    fn a_command_time_limit_moves_by_a_stride_from_one_to_the_most() {
        assert_eq!(command_limit_after(10, true), 15);
        assert_eq!(command_limit_after(10, false), 5);
        assert_eq!(command_limit_after(5, false), 1);
        assert_eq!(command_limit_after(1, false), 1);
        assert_eq!(command_limit_after(1, true), 6);
        assert_eq!(command_limit_after(118, true), MAX_COMMAND_TIMEOUT_MINUTES);
        assert_eq!(
            command_limit_after(MAX_COMMAND_TIMEOUT_MINUTES, true),
            MAX_COMMAND_TIMEOUT_MINUTES
        );
        // A value from outside the range is brought into it.
        assert_eq!(
            command_limit_after(5000, false),
            MAX_COMMAND_TIMEOUT_MINUTES
        );
        assert_eq!(command_limit_after(0, true), 5);
        // The step limit's own range is untouched by it.
        assert_eq!(step_limit_after(718, true), 720);
    }

    #[test]
    fn a_command_is_edited_by_its_id_and_only_when_it_is_there() {
        let mut workflow = with_commands();
        let id = workflow.commands[1].id;
        edit_command(&mut workflow, id, |command| {
            command.timeout_minutes = command_limit_after(command.timeout_minutes, true);
            command.stop_on_failure = true;
        });
        assert_eq!(workflow.commands[1].timeout_minutes, 15);
        assert!(workflow.commands[1].stop_on_failure);
        let before = workflow.commands.clone();
        edit_command(&mut workflow, Uuid::new_v4(), |command| {
            command.stop_on_failure = true
        });
        assert_eq!(workflow.commands, before);
    }
}
