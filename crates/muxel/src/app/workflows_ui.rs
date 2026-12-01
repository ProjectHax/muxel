//! The hotbar's Workflows view: a card for each saved workflow with its schedule
//! and what comes next, its steps and agents, the run in progress, the last
//! result and the runs before it, and the buttons that act on them.
//!
//! Render reads `&self`, but the engine loads run files through `&mut self`, so
//! the view draws from `WorkflowsUi::files`: a copy of every saved workflow's run
//! file, refreshed by [`MuxelApp::refresh_workflows_view`] when the view opens,
//! after each action here and from the once-a-second observer while a run is in
//! flight or the store changed. The same refresh counts the workflows that need a
//! person, for the count on the hotbar button, so it stays right with the view
//! closed.
//!
//! The cards sit in a scrolling area, which gives its children no definite width,
//! so every card is sized absolutely: one fixed width, less only in a window too
//! narrow for it. A workflow's editor opens in this view in place of the cards
//! (see [`WorkflowsUi::editing`]); its draft is the one Settings → Workflows edits.

use super::settings_kit::{Form, Group, Row};
use super::settings_shell::unnamed_or;
use super::workflows_host::{SharedRuntime, now_at};
use super::workflows_labels::{
    OutcomeTone, attention_detail, elapsed_label, files_changed_label, first_problem_label,
    history_label, outcome_label, outcome_tone, phase_label, schedule_summary, shared_status_label,
    skip_label, start_refusal_label, step_kind_label, template_description, template_label,
    time_since, time_until, trigger_label, turn_end_label, verdict_label,
};
use super::*;
use crate::workflow_engine::ActiveRun;
use gpui_component::tooltip::Tooltip;
use muxel_core::library::SharedWorkflowStatus;
use muxel_core::workflow::run::{
    InterruptReason, Phase, RunOutcome, RunRecord, RunSnapshot, RunTrigger, RunWorktree,
    SkipRecord, WorkflowRunFile, needs_attention,
};
use muxel_core::workflow::templates::WorkflowTemplate;
use muxel_core::workflow::{Isolation, StepRef, Trigger, Workflow};

/// How wide a card is drawn, in rems.
const CARD_REM: f32 = 28.0;
/// The widest the editor's sections are drawn, in rems, and the narrowest, in
/// pixels: how `MuxelApp::form` caps the Settings page.
const EDITOR_MAX_REM: f32 = 54.0;
const EDITOR_MIN_WIDTH: f32 = 280.0;
/// How many runs a card's history lists.
const HISTORY_SHOWN: usize = 8;
/// How wide the menu of starter templates is, in pixels.
const TEMPLATE_MENU_WIDTH: f32 = 340.0;
/// A run in another window whose heartbeat is older than this has probably lost
/// its window. The running window writes one every 30 seconds.
const STALE_HEARTBEAT_SECS: u64 = 120;

/// What the Workflows view shows and has open. Runtime-only.
#[derive(Default)]
pub(super) struct WorkflowsUi {
    /// A copy of each saved workflow's run file, for drawing.
    pub files: HashMap<Uuid, WorkflowRunFile>,
    /// All workflows are paused.
    pub paused: bool,
    /// How many of this window's workflows need a person: the count on the
    /// hotbar button.
    pub attention: usize,
    /// The workflows whose history is open.
    pub history_open: HashSet<Uuid>,
    /// The one run (workflow, run) of a history that shows its steps.
    pub run_open: Option<(Uuid, Uuid)>,
    /// The workflow showing "Stop this run?".
    pub confirm_stop: Option<Uuid>,
    /// The workflow whose editor the view shows in place of the cards. The draft
    /// itself is `settings_ui.wf_draft`, shared with Settings; this says only that
    /// the view shows it, so choosing a workflow in Settings does not open it here.
    /// Read through [`MuxelApp::workflows_editing`], which ignores it once the
    /// draft is no longer this workflow's.
    pub editing: Option<Uuid>,
    /// How far the editor page is scrolled.
    pub editor_scroll: ScrollHandle,
}

/// Where a new workflow's editor opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditorPlace {
    /// In the Workflows view, in place of the cards.
    View,
    /// In Settings → Workflows.
    Settings,
}

// --- Pure rules ------------------------------------------------------------------

/// The width of every card: `card`, or all of `usable` when that is less, in whole
/// pixels so that a row of them can never come out a hair too wide and wrap its
/// last card. The cards wrap onto the next row as they fill this one.
pub(super) fn fixed_card_width(usable: f32, card: f32) -> f32 {
    card.min(usable).floor().max(0.0)
}

/// The width of the editor's sections: the view's `usable` width, capped as
/// Settings caps its page so that a label stays near its control, and never under
/// the narrowest a section reads at.
pub(super) fn editor_width(usable: f32, rem: f32) -> f32 {
    usable.min(rem * EDITOR_MAX_REM).max(EDITOR_MIN_WIDTH)
}

/// What a workflow's schedule line says after its summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Upcoming {
    /// A manual schedule has nothing coming: the summary says it all.
    Manual,
    /// Switched off on this computer.
    Off,
    /// Switched on, and all workflows are paused.
    Paused,
    /// Switched on, and it cannot run until something is fixed.
    CannotRun,
    /// Switched on, and next due at this unix second.
    At(u64),
    /// Switched on, with no time yet: it is armed at the scheduler's next turn.
    Waiting,
}

/// What comes next for a workflow. A switched-on workflow that cannot run says so
/// before anything else, as that is what it needs from a person.
pub(super) fn upcoming(
    enabled: bool,
    manual: bool,
    can_run: bool,
    paused: bool,
    next_fire: Option<u64>,
) -> Upcoming {
    if enabled && !can_run {
        Upcoming::CannotRun
    } else if manual {
        Upcoming::Manual
    } else if !enabled {
        Upcoming::Off
    } else if paused {
        Upcoming::Paused
    } else {
        next_fire.map_or(Upcoming::Waiting, Upcoming::At)
    }
}

/// What decides where a card goes among the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OrderKey {
    pub attention: bool,
    pub running: bool,
    pub enabled: bool,
    /// When it is next due, for a switched-on workflow that has a time.
    pub next: Option<u64>,
}

/// The order to show cards in, as indices into `keys`: those that need a person,
/// then those running, then those switched on (the soonest due first), then those
/// switched off. Cards that rank alike keep their saved order.
pub(super) fn card_order(keys: &[OrderKey]) -> Vec<usize> {
    let rank = |key: &OrderKey| match (key.attention, key.running, key.enabled) {
        (true, _, _) => 0,
        (false, true, _) => 1,
        (false, false, true) => 2,
        (false, false, false) => 3,
    };
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&index| {
        let key = &keys[index];
        let due = if rank(key) == 2 {
            key.next.unwrap_or(u64::MAX)
        } else {
            0
        };
        (rank(key), due)
    });
    order
}

/// The step of the pipeline a phase is working on, if it is working on one.
pub(super) fn running_step(phase: Phase) -> Option<StepRef> {
    match phase {
        Phase::Author | Phase::Fixing { .. } => Some(StepRef::Author),
        Phase::Review { step, .. } | Phase::ReadingVerdict { step, .. } => {
            Some(StepRef::Review(step))
        }
        Phase::Preparing | Phase::CheckingChanges | Phase::Publishing(_) | Phase::Done => None,
    }
}

/// Whether the last run wants a person and has not been dismissed.
pub(super) fn last_run_needs_attention(file: &WorkflowRunFile) -> bool {
    file.last_run()
        .is_some_and(|record| record.outcome.wants_attention() && file.dismissed != Some(record.id))
}

/// The last time a due run was skipped, when that is newer than the last run.
pub(super) fn pending_skip(file: &WorkflowRunFile) -> Option<&SkipRecord> {
    let skip = file.last_skip.as_ref()?;
    match file.last_run() {
        Some(record) if record.finished_at >= skip.at => None,
        _ => Some(skip),
    }
}

/// Whether a run seen only through another window's snapshot has gone quiet.
pub(super) fn snapshot_is_stale(heartbeat_at: u64, now: u64) -> bool {
    now.saturating_sub(heartbeat_at) > STALE_HEARTBEAT_SECS
}

/// An agent as a step names it: its preset's name, then `· model` when the step
/// launches it with one.
pub(super) fn agent_text(name: &str, model: Option<&str>) -> String {
    match model.map(str::trim) {
        Some(model) if !model.is_empty() => format!("{name} · {model}"),
        _ => name.to_string(),
    }
}

/// Whether `url` is one a browser should be sent to.
pub(super) fn is_web_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

// --- What a card is drawn from ---------------------------------------------------

/// A run in flight, as a card shows it.
#[derive(Clone)]
struct RunView {
    phase: Phase,
    started_at: u64,
    /// The last heartbeat, for a run seen only in another window's file.
    heartbeat_at: u64,
    /// The watched step waits on a person.
    blocked: bool,
    watched: Option<Uuid>,
    author: Option<Uuid>,
    worktree: Option<RunWorktree>,
}

impl RunView {
    /// A run this window is driving.
    fn of_active(run: &ActiveRun) -> Self {
        Self {
            phase: run.phase(),
            started_at: run.started_at(),
            heartbeat_at: 0,
            blocked: run.blocked(),
            watched: run.watched_pane(),
            author: run.author_pane(),
            worktree: run.worktree().cloned(),
        }
    }

    /// A run another window is driving, as its file last said.
    fn of_snapshot(snapshot: &RunSnapshot) -> Self {
        Self {
            phase: snapshot.phase,
            started_at: snapshot.started_at,
            heartbeat_at: snapshot.heartbeat_at,
            blocked: false,
            watched: None,
            author: None,
            worktree: snapshot.worktree.clone(),
        }
    }
}

/// Everything one card is drawn from, gathered once per frame.
struct WorkflowCard<'a> {
    workflow: &'a Workflow,
    /// A team's shared workflow, with the member's state of it and where it stands.
    shared: Option<&'a SharedRuntime>,
    file: Option<&'a WorkflowRunFile>,
    /// Its project is open in this window, which then owns its runs.
    here: bool,
    project: String,
    run: Option<RunView>,
    /// A due run waits for the project's head commit.
    starting: bool,
    attention: bool,
    next: Upcoming,
    /// Why it cannot run, when `next` is [`Upcoming::CannotRun`].
    reason: Option<String>,
}

impl WorkflowCard<'_> {
    fn order_key(&self) -> OrderKey {
        OrderKey {
            attention: self.attention,
            running: self.run.is_some(),
            enabled: self.workflow.enabled,
            next: match self.next {
                Upcoming::At(at) => Some(at),
                _ => None,
            },
        }
    }
}

/// What View changes opens.
#[derive(Clone, Copy)]
enum ChangesTarget {
    Worktree(Uuid),
    Project(Uuid),
}

// --- Data ------------------------------------------------------------------------

impl MuxelApp {
    /// Whether `workflow` could start a run in this window: its project is open
    /// here and local, and it has nothing to fix.
    fn workflow_runnable(&self, workflow: &Workflow) -> bool {
        self.workspace
            .project(workflow.project_id)
            .is_some_and(|project| project.remote.is_none())
            && workflow.validate(&self.presets, &self.workflows).is_empty()
    }

    /// Read every saved workflow's run file again for the view, and count the
    /// workflows of this window that need a person. A workflow whose project is
    /// not open here is read afresh from disk, as another window runs it. With no
    /// workflow saved there is nothing to read. The workflows are the user's own
    /// and the team's shared ones the member has a state of.
    pub(super) fn refresh_workflows_view(&mut self, cx: &mut Context<Self>) {
        // An editor whose workflow is gone, or whose draft Settings has replaced,
        // is closed for good, so that choosing that workflow again in Settings does
        // not bring it back here.
        if self.workflows_ui.editing.is_some() && self.workflows_editing().is_none() {
            self.workflows_ui.editing = None;
            cx.notify();
        }
        let shared = self.shared_runtimes();
        if (self.workflows.is_empty() && shared.is_empty()) || self.workflow_engine.is_none() {
            let ui = &mut self.workflows_ui;
            let changed = !ui.files.is_empty() || ui.attention != 0;
            ui.files.clear();
            ui.attention = 0;
            ui.confirm_stop = None;
            if changed {
                cx.notify();
            }
            return;
        }
        let showing = self.main_view == hotbar::MainView::Workflows;
        let listed: Vec<&Workflow> = self
            .workflows
            .iter()
            .chain(shared.iter().map(|shared| &shared.workflow))
            .collect();
        // Whether each workflow's project is open here, and whether it can run.
        let facts: Vec<(bool, bool)> = listed
            .iter()
            .map(|workflow| {
                let here = self.workspace.project(workflow.project_id).is_some();
                (here, here && self.workflow_runnable(workflow))
            })
            .collect();
        let Some(engine) = self.workflow_engine.as_mut() else {
            return;
        };
        let mut files = HashMap::with_capacity(listed.len());
        let mut attention = 0;
        let mut changed = false;
        for (workflow, (here, can_run)) in listed.into_iter().zip(facts) {
            if !here {
                engine.forget_file(workflow.id);
            }
            let blocked = engine.active(workflow.id).is_some_and(|run| run.blocked());
            let file = engine.run_file(workflow.id);
            if here && needs_attention(workflow, Some(file), can_run, blocked) {
                attention += 1;
            }
            // A file that has not changed keeps the copy the view already has.
            let copy = match self.workflows_ui.files.remove(&workflow.id) {
                Some(old) if old == *file => old,
                _ => {
                    changed = true;
                    file.clone()
                }
            };
            files.insert(workflow.id, copy);
        }
        // What is left was a workflow that is no longer saved.
        changed |= !self.workflows_ui.files.is_empty();
        let paused = engine.paused();
        let ui = &mut self.workflows_ui;
        if ui.confirm_stop.is_some_and(|id| !engine.is_running(id)) {
            ui.confirm_stop = None;
        }
        let moved = ui.attention != attention || ui.paused != paused;
        ui.files = files;
        ui.attention = attention;
        ui.paused = paused;
        if moved || (changed && showing) {
            cx.notify();
        }
    }

    // --- Actions --------------------------------------------------------------

    /// Pause or resume every workflow, for every window.
    pub(super) fn set_workflows_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if let Some(engine) = self.workflow_engine.as_mut() {
            engine.set_paused(paused);
        }
        self.refresh_workflows_view(cx);
        cx.notify();
    }

    /// Start a run of workflow `id` by hand. A refusal is said in the feed. A
    /// team's shared workflow starts only while it is switched on, or switched
    /// off with what the member approved still what the team shares: any other
    /// status is the reason it is refused.
    pub(super) fn run_workflow_now(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lists = self.workflow_lists();
        let Some(workflow) = lists.startable.iter().find(|w| w.id == id).cloned() else {
            if let Some(shared) = self
                .shared_runtimes()
                .into_iter()
                .find(|s| s.workflow.id == id)
            {
                self.add_event(
                    NotifKind::Error,
                    tf(
                        "Could not start {name}",
                        &[("name", &unnamed_or(&shared.workflow.name))],
                    ),
                    shared_status_label(&shared.status, &shared.workflow.reviews),
                );
                cx.notify();
            }
            return;
        };
        let started = self.with_workflow_engine(window, cx, |engine, host, lists| {
            engine.start(
                host,
                &workflow,
                &lists.startable,
                RunTrigger::Manual,
                engine.paused(),
            )
        });
        if let Some(Err(refusal)) = started {
            self.add_event(
                NotifKind::Error,
                tf(
                    "Could not start {name}",
                    &[("name", &unnamed_or(&workflow.name))],
                ),
                start_refusal_label(&refusal),
            );
        }
        self.refresh_workflows_view(cx);
        cx.notify();
    }

    /// Cut workflow `id`'s run short.
    fn stop_workflow_run(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.workflows_ui.confirm_stop = None;
        self.with_workflow_engine(window, cx, |engine, host, _| {
            engine.stop(host, id, InterruptReason::Stopped);
        });
        self.refresh_workflows_view(cx);
        cx.notify();
    }

    /// Say that a person has seen workflow `id`'s last run.
    fn dismiss_workflow_result(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if let Some(engine) = self.workflow_engine.as_mut() {
            engine.dismiss(id);
        }
        self.refresh_workflows_view(cx);
        cx.notify();
    }

    /// Add a workflow on the active project, and open its editor in the view.
    /// While Settings is open it is in front of the view, so the editor opens
    /// there instead, where the person is.
    pub(super) fn add_workflow_and_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.workflows.len();
        self.add_workflow(window, cx);
        if self.workflows.len() > before
            && let Some(id) = self.workflows.last().map(|workflow| workflow.id)
        {
            if self.show_settings {
                self.open_workflow_settings(id, window, cx);
            } else {
                self.show_workflow_editor(id, window, cx);
            }
        }
        self.refresh_workflows_view(cx);
    }

    /// Add a workflow from `template` on the active project, and open its editor
    /// where `place` says.
    pub(super) fn use_workflow_template(
        &mut self,
        template: WorkflowTemplate,
        place: EditorPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workflow_template_menu = None;
        match place {
            EditorPlace::Settings => self.add_workflow_from_template(template, window, cx),
            EditorPlace::View => {
                if let Some(id) = self.new_workflow_from_template(template, cx) {
                    self.edit_workflow_in_view(id, window, cx);
                }
            }
        }
        self.refresh_workflows_view(cx);
    }

    /// Switch workflow `id`'s schedule on or off. Only the user's own: a team's
    /// shared workflow has its own switch (`switch_shared_workflow`).
    fn switch_workflow(&mut self, id: Uuid, on: bool, cx: &mut Context<Self>) {
        self.set_workflow_enabled(id, on);
        self.refresh_workflows_view(cx);
        cx.notify();
    }

    fn open_changes(&mut self, target: ChangesTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            ChangesTarget::Worktree(id) => self.open_worktree_diff(id, window, cx),
            ChangesTarget::Project(id) => self.open_project_diff(id, window, cx),
        }
    }

    fn toggle_workflow_history(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let ui = &mut self.workflows_ui;
        if !ui.history_open.remove(&id) {
            ui.history_open.insert(id);
        } else if ui.run_open.is_some_and(|(workflow, _)| workflow == id) {
            ui.run_open = None;
        }
        cx.notify();
    }

    fn toggle_workflow_run_open(&mut self, workflow: Uuid, run: Uuid, cx: &mut Context<Self>) {
        let ui = &mut self.workflows_ui;
        ui.run_open = if ui.run_open == Some((workflow, run)) {
            None
        } else {
            Some((workflow, run))
        };
        cx.notify();
    }

    // --- The editor ------------------------------------------------------------

    /// The draft the view's editor shows, when it shows one: the workflow it was
    /// asked to open, while it is still saved and the draft in Settings' editor is
    /// still its own. Anything else, such as another window deleting it, puts the
    /// view back on the cards.
    pub(super) fn workflows_editing(&self) -> Option<&Workflow> {
        let id = self.workflows_ui.editing?;
        let ui = &self.settings_ui;
        ui.wf_draft.as_ref().filter(|draft| {
            draft.id == id
                && ui.selected_workflow == Some(id)
                && self.workflows.iter().any(|workflow| workflow.id == id)
        })
    }

    /// Show the editor that is open on workflow `id` in the view, and bring the
    /// view to the front.
    pub(super) fn show_workflow_editor(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workflows_ui.editing = Some(id);
        self.workflows_ui
            .editor_scroll
            .set_offset(point(px(0.0), px(0.0)));
        if self.main_view != hotbar::MainView::Workflows {
            self.set_main_view(hotbar::MainView::Workflows, window, cx);
        }
        cx.notify();
    }

    /// Open workflow `id`, as last saved, in the view's editor.
    pub(super) fn edit_workflow_in_view(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workflows.iter().any(|workflow| workflow.id == id) {
            self.open_workflow_editor(id, window, cx);
            self.show_workflow_editor(id, window, cx);
        }
    }

    /// Save the draft. With a problem the editor stays open, showing it, as in
    /// Settings; saved, the view goes back to the cards.
    pub(super) fn save_workflow_in_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflows_editing().is_none() {
            return;
        }
        self.save_workflow(window, cx);
        // A save that did not happen says why in `wf_error`.
        if self.settings_ui.wf_error.is_none() {
            self.workflows_ui.editing = None;
            self.refresh_workflows_view(cx);
        }
        cx.notify();
    }

    /// Back to the cards, asking first when the draft has changes that are not
    /// saved.
    pub(super) fn back_from_workflow_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.workflows_editing().map(|draft| draft.id) else {
            return;
        };
        if !self.workflow_has_unsaved_changes(cx) {
            self.close_workflow_editor(id, window, cx);
            return;
        }
        let name = self
            .workflows
            .iter()
            .find(|workflow| workflow.id == id)
            .map(|workflow| unnamed_or(&workflow.name))
            .unwrap_or_default();
        self.request_confirm(
            t("Discard changes?"),
            tf(
                "Your changes to “{name}” have not been saved.",
                &[("name", &name)],
            ),
            t("Discard"),
            ConfirmAction::DiscardWorkflowEdits(id),
            cx,
        );
    }

    /// Throw the draft away, back to what is saved, and show the cards.
    pub(super) fn close_workflow_editor(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workflows_editing().is_some_and(|draft| draft.id == id) {
            self.open_workflow_editor(id, window, cx);
            self.workflows_ui.editing = None;
            cx.notify();
        }
    }

    /// The page that shows a workflow's editor in place of the cards: a way back
    /// at the top, the editor's sections as Settings draws them in a scrolling
    /// area, and Save and Cancel pinned below. `usable` is the width between the
    /// page's paddings.
    fn render_workflow_editor_page(
        &self,
        draft: &Workflow,
        usable: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (border, background) = (theme.border, theme.background);
        let rem = window.rem_size();
        // The editor's text fields belong to the window Settings last drew them
        // in. While Settings is open in a window of its own they stay there;
        // otherwise they come to this window, as they do when Settings docks.
        let here = window.window_handle();
        if self.settings_ui_window != Some(here.window_id()) && self.settings_window.is_none() {
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                Self::update_in_window(&this, here, cx, |this, window, cx| {
                    if this.settings_ui_window != Some(here.window_id()) {
                        this.rebind_settings_ui(window, cx);
                    }
                });
            });
        }
        let id = draft.id;
        let form = Form::standalone(px(editor_width(f32::from(usable), f32::from(rem))), rem, cx);
        let back = h_flex()
            .flex_none()
            .px(rem)
            .py_2()
            .border_b_1()
            .border_color(border)
            .child(
                Button::new("wf-editor-back")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronLeft)
                    .label(t("Workflows"))
                    .on_click(cx.listener(|this, _e, window, cx| {
                        this.back_from_workflow_editor(window, cx)
                    })),
            );
        let body = div()
            .id("workflow-editor")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.workflows_ui.editor_scroll)
            .px(rem)
            .py(rem * 0.75)
            // As Settings does: the scroll area gives its children no definite
            // width, so the sections sit in a block of an absolute one.
            .child(
                div()
                    .w(form.w)
                    .debug_selector(|| "workflow editor sections".to_string())
                    .child(self.render_workflow_editor(draft, &form, cx)),
            );
        let footer = h_flex()
            .flex_none()
            .px(rem)
            .py_2()
            .border_t_1()
            .border_color(border)
            .debug_selector(|| "workflow editor footer".to_string())
            .child(
                h_flex()
                    .w(form.w)
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("wf-editor-cancel")
                            .ghost()
                            .label(t("Cancel"))
                            .on_click(cx.listener(move |this, _e, window, cx| {
                                this.close_workflow_editor(id, window, cx)
                            })),
                    )
                    .child(
                        Button::new("wf-editor-save")
                            .primary()
                            .label(t("Save workflow"))
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.save_workflow_in_view(window, cx)
                            })),
                    ),
            );
        v_flex()
            .size_full()
            .min_w_0()
            .bg(background)
            .child(back)
            .child(body)
            .child(footer)
            .into_any_element()
    }

    // --- What a card says -----------------------------------------------------

    /// The width the main area has when a hotbar view fills it: the window, less
    /// the project sidebar when that shows. An estimate of what the layout gives,
    /// as the columns have to be fixed before anything is measured.
    fn main_area_width(&self, window: &Window) -> Pixels {
        let shadow = gpui_component::window_paddings(window);
        let viewport = window.viewport_size().width;
        let full = viewport - shadow.left - shadow.right;
        if self.sidebar_hidden_for(None, window) {
            return full;
        }
        let half = (f32::from(viewport) * 0.5).max(440.0);
        let sidebar = self
            .workspace
            .sidebar_width
            .unwrap_or(232.0)
            .clamp(160.0, half);
        full - px(sidebar)
    }

    /// A card's facts, for every saved workflow in saved order, then for each
    /// shared workflow the member has a state of.
    fn workflow_cards<'a>(
        &'a self,
        shared: &'a [SharedRuntime],
        clock: muxel_core::workflow::LocalClock,
    ) -> Vec<WorkflowCard<'a>> {
        let engine = self.workflow_engine.as_ref();
        let paused = self.workflows_ui.paused;
        self.workflows
            .iter()
            .map(|workflow| (workflow, None))
            .chain(shared.iter().map(|shared| (&shared.workflow, Some(shared))))
            .map(|(workflow, shared)| {
                let project = self.workspace.project(workflow.project_id);
                let here = project.is_some();
                let file = self.workflows_ui.files.get(&workflow.id);
                let can_run = here && self.workflow_runnable(workflow);
                let run = if here {
                    engine
                        .and_then(|engine| engine.active(workflow.id))
                        .map(RunView::of_active)
                } else {
                    file.and_then(|file| file.in_flight.as_ref())
                        .map(RunView::of_snapshot)
                };
                let blocked = run.as_ref().is_some_and(|run| run.blocked);
                let attention = here && needs_attention(workflow, file, can_run, blocked);
                let next = if here {
                    let next_fire = file
                        .filter(|_| workflow.enabled)
                        .and_then(|file| workflow.schedule.next_fire(file.anchor(), clock));
                    upcoming(
                        workflow.enabled,
                        workflow.schedule.trigger == Trigger::Manual,
                        can_run,
                        paused,
                        next_fire,
                    )
                } else {
                    Upcoming::Waiting
                };
                let reason = (next == Upcoming::CannotRun).then(|| {
                    first_problem_label(&workflow.validate(&self.presets, &self.workflows))
                        .unwrap_or_else(|| t("its project is remote").to_string())
                });
                WorkflowCard {
                    workflow,
                    shared,
                    file,
                    here,
                    project: project.map_or_else(
                        || workflow.project_name.clone(),
                        |project| project.name.clone(),
                    ),
                    run,
                    starting: here && engine.is_some_and(|e| e.awaiting_head(workflow.id)),
                    attention,
                    next,
                    reason,
                }
            })
            .collect()
    }

    /// The pane Open pane goes to: the run's own pane while it runs, or one the
    /// workspace still has in the worktree the last run worked in.
    fn workflow_pane(&self, card: &WorkflowCard) -> Option<Uuid> {
        if let Some(run) = &card.run {
            return run
                .watched
                .or(run.author)
                .filter(|pane| self.workspace.instance(*pane).is_some());
        }
        let record = card.file?.last_run()?;
        let worktree = record.worktree.as_ref().filter(|_| !record.worktree_gone)?;
        self.workspace.worktree(worktree.id)?;
        self.workspace
            .instances_using(worktree.id)
            .into_iter()
            .next()
    }

    /// What View changes opens for a run that worked in `worktree` (`None` for
    /// in place), when the workspace still has what it would show.
    fn changes_target(
        &self,
        workflow: &Workflow,
        worktree: Option<&RunWorktree>,
        in_place: bool,
    ) -> Option<ChangesTarget> {
        match worktree {
            Some(worktree) => self
                .workspace
                .worktree(worktree.id)
                .map(|_| ChangesTarget::Worktree(worktree.id)),
            None => (in_place
                && workflow.isolation == Isolation::InPlace
                && self
                    .workspace
                    .project(workflow.project_id)
                    .is_some_and(|project| project.remote.is_none()))
            .then_some(ChangesTarget::Project(workflow.project_id)),
        }
    }

    /// What View changes opens for the run in flight, or else the last one.
    fn card_changes(&self, card: &WorkflowCard) -> Option<ChangesTarget> {
        if let Some(run) = &card.run {
            return self.changes_target(card.workflow, run.worktree.as_ref(), true);
        }
        self.record_changes(card.workflow, card.file?.last_run()?)
    }

    /// What View changes opens for a finished run.
    fn record_changes(&self, workflow: &Workflow, record: &RunRecord) -> Option<ChangesTarget> {
        let worktree = record.worktree.as_ref().filter(|_| !record.worktree_gone);
        // A run that never got as far as working has no changes to look at.
        let worked = !matches!(record.outcome, RunOutcome::Failed(_));
        self.changes_target(workflow, worktree, worked)
    }

    // --- The view --------------------------------------------------------------

    pub(super) fn render_workflows_view(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, background) = (theme.muted_foreground, theme.border, theme.background);
        let rem = window.rem_size();
        let clock = now_at(&chrono::Local::now()).clock;
        let now = clock.now;

        let gap = rem * 0.75;
        // The padding either side of the cards, and a little over for the edge.
        let usable = (self.main_area_width(window) - rem * 2.0 - px(6.0)).max(rem * 12.0);
        if let Some(draft) = self.workflows_editing() {
            return self.render_workflow_editor_page(draft, usable, window, cx);
        }
        // Every card is as wide as any other, and wraps onto the next row when the
        // row is full. A window too narrow for one gets a narrower card.
        let width = px(fixed_card_width(
            f32::from(usable),
            f32::from(rem * CARD_REM),
        ));
        let form = Form::standalone(width, rem, cx);

        let mut here_cards = Vec::new();
        let mut other_cards = Vec::new();
        let shared = self.shared_runtimes();
        let any = !self.workflows.is_empty() || !shared.is_empty();
        for card in self.workflow_cards(&shared, clock) {
            if card.here {
                here_cards.push(card);
            } else {
                other_cards.push(card);
            }
        }
        let keys: Vec<OrderKey> = here_cards.iter().map(WorkflowCard::order_key).collect();

        let no_project = self.workspace.active_project.is_none();
        let engine_ready = self.workflow_engine.is_some();
        let paused = self.workflows_ui.paused;
        let mut body = div()
            .id("workflows-view")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(rem)
            .py(rem * 0.75)
            .flex()
            .flex_col()
            .gap_4();
        if !any {
            let templates = Form::standalone(usable.min(rem * 34.0), rem, cx);
            body = body.child(
                v_flex()
                    .w(usable)
                    .min_h(rem * 18.0)
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(
                        div()
                            .max_w(rem * 30.0)
                            .text_center()
                            .text_sm()
                            .text_color(muted)
                            .child(t(
                                "A workflow runs an agent on a project on a schedule, then has a second agent check its work.",
                            )),
                    )
                    .child(self.workflow_templates_card(
                        &templates,
                        "wf-template",
                        EditorPlace::View,
                        no_project,
                        cx,
                    ))
                    .child(self.new_workflow_button(no_project, cx)),
            );
        } else {
            let mut grid = div().w(usable).flex().flex_wrap().gap(gap);
            for index in card_order(&keys) {
                grid = grid.child(self.workflow_card(&here_cards[index], &form, now, cx));
            }
            body = body.child(grid);
            if !other_cards.is_empty() {
                let mut other = div().w(usable).flex().flex_wrap().gap(gap);
                for card in &other_cards {
                    other = other.child(self.workflow_card(card, &form, now, cx));
                }
                body = body
                    .child(
                        div()
                            .w(usable)
                            .pb_1()
                            .border_b_1()
                            .border_color(border)
                            .text_sm()
                            .text_color(muted)
                            .child(t("In other workspaces")),
                    )
                    .child(other);
            }
        }

        let mut header = div()
            .flex()
            .items_center()
            .gap_2()
            .px(rem)
            .py_2()
            .border_b_1()
            .border_color(border)
            .child(Icon::empty().path("icons/workflow.svg").text_color(muted))
            .child(div().text_base().font_semibold().child(t("Workflows")));
        if any {
            let on = here_cards.iter().filter(|c| c.workflow.enabled).count();
            let running = here_cards.iter().filter(|c| c.run.is_some()).count();
            let need = here_cards.iter().filter(|c| c.attention).count();
            header = header
                .child(div().flex_1().text_xs().text_color(muted).child(tf(
                    "{on} on · {running} running · {need} need you",
                    &[
                        ("on", &on.to_string()),
                        ("running", &running.to_string()),
                        ("need", &need.to_string()),
                    ],
                )))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().child(t("Pause all")))
                        .child(form.switch(
                            "wf-pause-all",
                            paused,
                            engine_ready,
                            cx.listener(|this, on: &bool, _w, cx| {
                                this.set_workflows_paused(*on, cx)
                            }),
                        )),
                )
                .child(self.template_menu_button(no_project, cx))
                .child(self.new_workflow_button(no_project, cx));
        } else {
            header = header.child(div().flex_1());
        }

        let mut view = v_flex().size_full().min_w_0().bg(background).child(header);
        if paused && any {
            view = view.child(self.paused_strip(rem, cx));
        }
        view.child(body).into_any_element()
    }

    /// The strip under the header that says every workflow is paused.
    fn paused_strip(&self, rem: Pixels, cx: &mut Context<Self>) -> Div {
        let warning = cx.theme().warning;
        h_flex()
            .items_center()
            .gap_2()
            .px(rem)
            .py_1()
            .border_b_1()
            .border_color(warning)
            .bg(warning.opacity(0.12))
            .child(div().flex_1().text_sm().text_color(warning).child(t(
                "All workflows are paused. Nothing starts on its own until you resume.",
            )))
            .child(
                Button::new("wf-resume")
                    .xsmall()
                    .label(t("Resume"))
                    .on_click(cx.listener(|this, _e, _w, cx| this.set_workflows_paused(false, cx))),
            )
    }

    /// The primary button that adds a workflow and opens it in the view.
    fn new_workflow_button(&self, no_project: bool, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("wf-new")
            .primary()
            .small()
            .icon(IconName::Plus)
            .label(t("New workflow"))
            .disabled(no_project)
            .on_click(cx.listener(|this, _e, window, cx| {
                this.add_workflow_and_edit(window, cx);
            }));
        if no_project {
            button.tooltip(t("Open a project first")).into_any_element()
        } else {
            button.into_any_element()
        }
    }

    /// The button that opens the menu of starter templates.
    fn template_menu_button(&self, no_project: bool, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("wf-from-template")
            .outline()
            .small()
            .label(t("From template"))
            .disabled(no_project)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _w, cx| {
                    this.workflow_template_menu = Some(e.position);
                    cx.notify();
                }),
            );
        if no_project {
            button.tooltip(t("Open a project first")).into_any_element()
        } else {
            button.into_any_element()
        }
    }

    /// The starter templates as a card of rows, each with a Use button that adds
    /// its workflow and opens its editor where `place` says. `id` tells this
    /// card's buttons from another card's. With `no_project` the buttons are off:
    /// there is nowhere to add a workflow.
    pub(super) fn workflow_templates_card(
        &self,
        form: &Form,
        id: &'static str,
        place: EditorPlace,
        no_project: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let rows = WorkflowTemplate::ALL
            .into_iter()
            .enumerate()
            .map(|(index, template)| {
                let button = Button::new(SharedString::from(format!("{id}-{index}")))
                    .outline()
                    .small()
                    .label(t("Use"))
                    .disabled(no_project)
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.use_workflow_template(template, place, window, cx)
                    }));
                let button = if no_project {
                    button.tooltip(t("Open a project first"))
                } else {
                    button
                };
                Row::new(template_label(template), button).desc(template_description(template))
            })
            .collect();
        form.group(Group::new(t("Start from a template"), rows), &[])
            .debug_selector(|| id.to_string())
    }

    /// The menu of starter templates, under the header's From template button:
    /// built like the toolbar's Loops menu.
    pub(super) fn render_workflow_template_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pos) = self.workflow_template_menu else {
            return div().into_any_element();
        };
        let mut list = v_flex().gap_px().w_full();
        for (index, template) in WorkflowTemplate::ALL.into_iter().enumerate() {
            list = list.child(
                v_flex()
                    .id(SharedString::from(format!("wf-template-item-{index}")))
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().accent))
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.use_workflow_template(template, EditorPlace::View, window, cx)
                    }))
                    .child(div().text_sm().child(template_label(template)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(template_description(template)),
                    ),
            );
        }
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| {
                    this.workflow_template_menu = None;
                    cx.notify();
                }),
            )
            .child(
                self.toolbar_menu_popup(
                    pos,
                    TEMPLATE_MENU_WIDTH,
                    t("Start from a template").into_any_element(),
                    list.id("workflow-template-menu-list")
                        .debug_selector(|| "workflow template menu".to_string()),
                    None,
                    window,
                    cx,
                ),
            )
            .into_any_element()
    }

    /// One workflow's card.
    fn workflow_card(
        &self,
        card: &WorkflowCard,
        form: &Form,
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = form.pal;
        let rem = form.rem;
        let workflow = card.workflow;
        let id = workflow.id;
        let key = id.simple();
        let inner = form.w - rem * 1.5 - px(2.0);
        let blocked = card.run.as_ref().is_some_and(|run| run.blocked);

        let dot = if blocked || card.attention {
            pal.warning
        } else if card.run.is_some() {
            pal.accent
        } else if workflow.enabled {
            pal.success
        } else {
            pal.dim
        };
        let mut title = h_flex()
            .w(inner)
            .gap_2()
            .items_center()
            .child(div().size(px(8.0)).flex_none().rounded_full().bg(dot))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold()
                    .child(unnamed_or(&workflow.name)),
            );
        if let Some(shared) = card.shared {
            // A shared workflow's switch is its own, and is there wherever its
            // project is: the card is the only place it can be reviewed.
            let (library, item) = (shared.state.library, shared.state.item);
            title = title.child(form.switch(
                SharedString::from(format!("wf-on-{key}")),
                shared.status == SharedWorkflowStatus::On,
                true,
                cx.listener(move |this, on: &bool, _w, cx| {
                    this.switch_shared_workflow(library, item, *on, cx)
                }),
            ));
        } else if card.here {
            title = title.child(form.switch(
                SharedString::from(format!("wf-on-{key}")),
                workflow.enabled,
                true,
                cx.listener(move |this, on: &bool, _w, cx| this.switch_workflow(id, *on, cx)),
            ));
        }

        let mode = match workflow.isolation {
            Isolation::Worktree => t("worktree"),
            Isolation::InPlace => t("in place"),
        };
        let place_text = format!("{} · {mode}", card.project);
        let place = match card.shared {
            None => div()
                .w(inner)
                .truncate()
                .text_xs()
                .text_color(pal.dim)
                .child(place_text),
            // A team's workflow names its team, in a chip before the place.
            Some(shared) => h_flex()
                .w(inner)
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .max_w(inner * 0.5)
                        .truncate()
                        .px_2()
                        .py(px(1.0))
                        .rounded(form.radius)
                        .border_1()
                        .border_color(pal.card_border)
                        .text_xs()
                        .child(self.shared_team_name(shared.state.library))
                        .debug_selector(|| format!("workflow team chip {key}")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(pal.dim)
                        .child(place_text),
                ),
        };

        let summary = schedule_summary(&workflow.schedule);
        let (schedule_text, schedule_color) = match card.next {
            Upcoming::Manual | Upcoming::Waiting => (summary, pal.dim),
            Upcoming::Off => (
                format!("{summary} · {}", t("off on this computer")),
                pal.dim,
            ),
            Upcoming::Paused => (format!("{summary} · {}", t("paused")), pal.dim),
            Upcoming::CannotRun => (
                format!("{summary} · {}", card.reason.as_deref().unwrap_or_default()),
                pal.warning,
            ),
            Upcoming::At(at) => (
                format!(
                    "{summary} · {}",
                    tf("next run {when}", &[("when", &time_until(at, now))])
                ),
                pal.dim,
            ),
        };
        let schedule = div()
            .w(inner)
            .text_xs()
            .text_color(schedule_color)
            .child(schedule_text);

        let mut shell = form
            .card()
            .debug_selector(|| format!("workflow card {key}"))
            .p(rem * 0.75)
            .gap_2()
            .text_color(pal.text)
            .border_color(if card.run.is_some() {
                pal.accent
            } else if card.attention {
                pal.warning
            } else {
                pal.card_border
            })
            .child(title)
            .child(place)
            .child(schedule)
            .children(
                card.shared
                    .and_then(|shared| self.shared_status_line(shared, form, inner)),
            )
            .child(self.pipeline_chips(card, form, inner));
        shell = shell.child(self.card_status(card, form, inner, now));
        shell = shell.children(self.card_actions(card, inner, cx));
        if let Some(file) = card
            .file
            .filter(|file| card.here && !file.history.is_empty())
        {
            shell = shell.child(self.card_history(card, file, form, inner, now, cx));
        }
        if !card.here {
            shell = shell.child(
                div()
                    .w(inner)
                    .text_xs()
                    .text_color(pal.dim)
                    .child(t("Runs in the window that has this project open.")),
            );
        }
        if card.here {
            shell.into_any_element()
        } else {
            shell.opacity(0.6).into_any_element()
        }
    }

    /// The steps as chips joined by arrows: each preset's name, and its model when
    /// the step sets one.
    fn pipeline_chips(&self, card: &WorkflowCard, form: &Form, inner: Pixels) -> Div {
        let pal = form.pal;
        let running = card.run.as_ref().and_then(|run| running_step(run.phase));
        let mut chips = h_flex().w(inner).flex_wrap().items_center().gap_1();
        for (index, (step, agent)) in card.workflow.steps().enumerate() {
            if index > 0 {
                chips = chips.child(div().text_xs().text_color(pal.dim).child("→"));
            }
            let working = running == Some(step);
            let preset = agent
                .preset_id
                .and_then(|id| self.presets.iter().find(|preset| preset.id == id));
            let text = match preset {
                Some(preset) => agent_text(&preset.name, agent.model.as_deref()),
                None => t("Missing agent").to_string(),
            };
            chips = chips.child(
                h_flex()
                    .max_w(inner)
                    .gap_1()
                    .items_center()
                    .px_2()
                    .py(px(1.0))
                    .rounded(form.radius)
                    .border_1()
                    .border_color(if preset.is_none() {
                        pal.danger
                    } else if working {
                        pal.accent
                    } else {
                        pal.card_border
                    })
                    .text_xs()
                    .children(working.then(|| Spinner::new().xsmall()))
                    .child(div().min_w_0().truncate().child(text)),
            );
        }
        chips
    }

    /// The run in flight, or else the last result.
    fn card_status(&self, card: &WorkflowCard, form: &Form, inner: Pixels, now: u64) -> AnyElement {
        let pal = form.pal;
        if !card.here {
            // Another window's run, as its file last said.
            return match &card.run {
                Some(run) => {
                    let state = if snapshot_is_stale(run.heartbeat_at, now) {
                        t("Was running; its window may have closed")
                    } else {
                        t("Running in another window")
                    };
                    v_flex()
                        .w(inner)
                        .gap_1()
                        .child(
                            div()
                                .w(inner)
                                .text_xs()
                                .text_color(pal.warning)
                                .child(format!("{state} · {}", phase_label(run.phase))),
                        )
                        .child(self.last_result(card, form, inner, now))
                        .into_any_element()
                }
                None => self.last_result(card, form, inner, now),
            };
        }
        match (&card.run, card.starting) {
            (Some(run), _) => {
                let lead: AnyElement = if run.blocked {
                    div()
                        .font_semibold()
                        .text_color(pal.warning)
                        .child(t("Waiting on you"))
                        .into_any_element()
                } else {
                    Spinner::new().small().into_any_element()
                };
                h_flex()
                    .w(inner)
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(lead)
                    .child(div().text_color(pal.dim).child(format!(
                        "{} · {}",
                        phase_label(run.phase),
                        elapsed_label(now.saturating_sub(run.started_at))
                    )))
                    .into_any_element()
            }
            (None, true) => h_flex()
                .w(inner)
                .gap_2()
                .items_center()
                .text_xs()
                .child(Spinner::new().small())
                .child(
                    div()
                        .text_color(pal.dim)
                        .child(phase_label(Phase::Preparing)),
                )
                .into_any_element(),
            (None, false) => self.last_result(card, form, inner, now),
        }
    }

    /// The last finished run: how it ended, when, what it changed, and a line on
    /// it. Then the due run that was skipped since, if one was.
    fn last_result(&self, card: &WorkflowCard, form: &Form, inner: Pixels, now: u64) -> AnyElement {
        let pal = form.pal;
        let mut result = v_flex().w(inner).gap_1();
        match card.file.and_then(|file| file.last_run()) {
            None => {
                result = result.child(div().text_xs().text_color(pal.dim).child(t("Never run")));
            }
            Some(record) => {
                let mut facts = h_flex()
                    .w(inner)
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(pal.dim)
                    .child(outcome_tag(record.outcome))
                    .child(time_since(record.finished_at, now));
                if let Some(files) = record.files_changed {
                    facts = facts.child(files_changed_label(files));
                }
                result = result.child(facts);
                let line = if record.summary.trim().is_empty() {
                    attention_detail(record.outcome).unwrap_or_default()
                } else {
                    record.summary.clone()
                };
                if !line.trim().is_empty() {
                    let line = SharedString::from(line);
                    let tip = line.clone();
                    let text = div()
                        .id(SharedString::from(format!(
                            "wf-summary-{}",
                            card.workflow.id.simple()
                        )))
                        .w(inner)
                        .text_xs();
                    // What to do about a run that needs a person is read in
                    // full; any other summary keeps to one line.
                    let text = if record.outcome.wants_attention() {
                        text
                    } else {
                        text.truncate()
                    };
                    result = result
                        .child(text.child(line).tooltip(move |window, cx| {
                            Tooltip::new(tip.clone()).build(window, cx)
                        }));
                }
            }
        }
        if let Some(skip) = card.file.and_then(pending_skip) {
            result = result.child(div().w(inner).text_xs().text_color(pal.dim).child(format!(
                "{} · {}",
                skip_label(skip.reason),
                time_since(skip.at, now)
            )));
        }
        result.into_any_element()
    }

    /// The buttons that apply to a card.
    fn card_actions(
        &self,
        card: &WorkflowCard,
        inner: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let id = card.workflow.id;
        let key = id.simple();
        let button = |what: &str| {
            Button::new(SharedString::from(format!("wf-{what}-{key}")))
                .xsmall()
                .ghost()
        };
        let mut actions = h_flex().w(inner).flex_wrap().items_center().gap_1();
        let last_pr = card
            .file
            .and_then(|file| file.last_run())
            .and_then(|record| record.pr_url.clone())
            .filter(|url| is_web_url(url));
        if !card.here {
            // Another window's workflow can only be read from here. A shared one
            // can still be reviewed and removed: this is the only place it is.
            let any = last_pr.is_some() || card.shared.is_some();
            if let Some(url) = last_pr {
                actions = actions.child(self.open_pr_button(button("pr"), url));
            }
            return any.then(|| self.shared_card_actions(card, actions, cx));
        }
        let running = card.run.is_some();
        if self.workflow_engine.is_some() && !running && !card.starting {
            actions = actions.child(
                Button::new(SharedString::from(format!("wf-run-{key}")))
                    .xsmall()
                    .primary()
                    .label(t("Run now"))
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.run_workflow_now(id, window, cx)
                    })),
            );
        }
        if running && self.workflows_ui.confirm_stop == Some(id) {
            actions = actions
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t("Stop this run?")),
                )
                .child(
                    Button::new(SharedString::from(format!("wf-stop-yes-{key}")))
                        .xsmall()
                        .danger()
                        .label(t("Stop it"))
                        .on_click(cx.listener(move |this, _e, window, cx| {
                            this.stop_workflow_run(id, window, cx)
                        })),
                )
                .child(
                    button("stop-no")
                        .label(t("Keep running"))
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.workflows_ui.confirm_stop = None;
                            cx.notify();
                        })),
                );
        } else if running {
            actions = actions.child(button("stop").label(t("Stop")).on_click(cx.listener(
                move |this, _e, _w, cx| {
                    this.workflows_ui.confirm_stop = Some(id);
                    cx.notify();
                },
            )));
        }
        if let Some(pane) = self.workflow_pane(card) {
            actions = actions.child(button("pane").label(t("Open pane")).on_click(cx.listener(
                move |this, _e, window, cx| this.focus_resource(pane, OpenFocus::Focus, window, cx),
            )));
        }
        if let Some(target) = self.card_changes(card) {
            actions = actions.child(button("changes").label(t("View changes")).on_click(
                cx.listener(move |this, _e, window, cx| this.open_changes(target, window, cx)),
            ));
        }
        if let Some(url) = last_pr {
            actions = actions.child(self.open_pr_button(button("pr"), url));
        }
        if card.file.is_some_and(last_run_needs_attention) {
            actions = actions.child(button("dismiss").label(t("Dismiss")).on_click(
                cx.listener(move |this, _e, _w, cx| this.dismiss_workflow_result(id, cx)),
            ));
        }
        if card.shared.is_some() {
            return Some(self.shared_card_actions(card, actions, cx));
        }
        Some(actions.child(button("edit").label(t("Edit")).on_click(
            cx.listener(move |this, _e, window, cx| this.edit_workflow_in_view(id, window, cx)),
        )))
    }

    /// A shared workflow's own actions, in place of Edit: Review…, which shows the
    /// dialog (not for one the team no longer shares or whose library is not
    /// loaded: there is nothing to show), and Remove….
    fn shared_card_actions(
        &self,
        card: &WorkflowCard,
        mut actions: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(shared) = card.shared else {
            return actions;
        };
        let key = card.workflow.id.simple();
        let (library, item) = (shared.state.library, shared.state.item);
        let button = |what: &str| {
            Button::new(SharedString::from(format!("wf-{what}-{key}")))
                .xsmall()
                .ghost()
        };
        if !matches!(
            shared.status,
            SharedWorkflowStatus::Gone | SharedWorkflowStatus::Unavailable
        ) {
            actions = actions.child(button("review").label(t("Review…")).on_click(cx.listener(
                move |this, _e, _w, cx| this.open_workflow_switch_on(library, item, cx),
            )));
        }
        actions.child(button("remove").label(t("Remove…")).on_click(cx.listener(
            move |this, _e, _w, cx| this.request_remove_shared_workflow(library, item, cx),
        )))
    }

    /// Why a shared workflow is not switched on, in a line of its own on its card.
    fn shared_status_line(
        &self,
        shared: &SharedRuntime,
        form: &Form,
        inner: Pixels,
    ) -> Option<Div> {
        if shared.status == SharedWorkflowStatus::On {
            return None;
        }
        let pal = form.pal;
        let color = if shared.status == SharedWorkflowStatus::Off {
            pal.dim
        } else {
            pal.warning
        };
        Some(
            div()
                .w(inner)
                .text_xs()
                .text_color(color)
                .child(shared_status_label(
                    &shared.status,
                    &shared.workflow.reviews,
                )),
        )
    }

    /// An Open PR button for `url`.
    fn open_pr_button(&self, button: Button, url: String) -> AnyElement {
        button
            .label(t("Open PR"))
            .on_click(move |_e, _w, cx| cx.open_url(&url))
            .into_any_element()
    }

    /// The history toggle, and under it the newest runs when it is open.
    fn card_history(
        &self,
        card: &WorkflowCard,
        file: &WorkflowRunFile,
        form: &Form,
        inner: Pixels,
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = form.pal;
        let id = card.workflow.id;
        let open = self.workflows_ui.history_open.contains(&id);
        let mut history = v_flex().w(inner).gap_1().child(
            h_flex()
                .id(SharedString::from(format!("wf-history-{}", id.simple())))
                .w(inner)
                .gap_1()
                .items_center()
                .pt_1()
                .border_t_1()
                .border_color(pal.divider)
                .text_xs()
                .text_color(pal.dim)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _e, _w, cx| this.toggle_workflow_history(id, cx)))
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .small()
                    .text_color(pal.dim),
                )
                .child(history_label(file.history.len())),
        );
        if open {
            for record in file.history.iter().rev().take(HISTORY_SHOWN) {
                history = history.child(self.history_row(card, record, form, inner, now, cx));
            }
        }
        history.into_any_element()
    }

    /// One finished run in a history: a line, and its steps when it is opened.
    fn history_row(
        &self,
        card: &WorkflowCard,
        record: &RunRecord,
        form: &Form,
        inner: Pixels,
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = form.pal;
        let (wid, rid) = (card.workflow.id, record.id);
        let open = self.workflows_ui.run_open == Some((wid, rid));
        let mut row =
            v_flex().w(inner).gap_1().child(
                h_flex()
                    .id(SharedString::from(format!(
                        "wf-run-row-{}-{}",
                        wid.simple(),
                        rid.simple()
                    )))
                    .w(inner)
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(pal.dim)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.toggle_workflow_run_open(wid, rid, cx)
                    }))
                    .child(outcome_tag(record.outcome))
                    .child(time_since(record.finished_at, now))
                    .child(elapsed_label(
                        record.finished_at.saturating_sub(record.started_at),
                    ))
                    .child(trigger_label(record.trigger)),
            );
        if !open {
            return row.into_any_element();
        }
        let mut detail = v_flex()
            .w(inner)
            .pl_2()
            .gap_1()
            .text_xs()
            .text_color(pal.dim);
        for step in &record.steps {
            let mut line = format!(
                "{} · {}",
                step_kind_label(step.kind),
                agent_text(&step.preset_name, step.model.as_deref()),
            );
            line.push_str(" · ");
            line.push_str(&match step.end {
                Some(end) => turn_end_label(end),
                None => t("Did not finish").to_string(),
            });
            if let Some(verdict) = step.verdict {
                line.push_str(" · ");
                line.push_str(&verdict_label(verdict));
            }
            detail = detail.child(div().w(inner).child(line));
        }
        if let Some(text) = record
            .detail
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            detail = detail.child(div().w(inner).text_color(pal.text).child(text.to_string()));
        }
        let mut links = h_flex().w(inner).flex_wrap().gap_1();
        if let Some(target) = self.record_changes(card.workflow, record) {
            links = links.child(
                Button::new(SharedString::from(format!(
                    "wf-run-changes-{}-{}",
                    wid.simple(),
                    rid.simple()
                )))
                .xsmall()
                .ghost()
                .label(t("View changes"))
                .on_click(
                    cx.listener(move |this, _e, window, cx| this.open_changes(target, window, cx)),
                ),
            );
        }
        if let Some(url) = record.pr_url.clone().filter(|url| is_web_url(url)) {
            let button = Button::new(SharedString::from(format!(
                "wf-run-pr-{}-{}",
                wid.simple(),
                rid.simple()
            )))
            .xsmall()
            .ghost();
            links = links.child(self.open_pr_button(button, url));
        }
        row = row.child(detail.child(links));
        row.into_any_element()
    }
}

/// A run's outcome as a coloured tag.
fn outcome_tag(outcome: RunOutcome) -> Tag {
    let label = outcome_label(outcome);
    match outcome_tone(outcome) {
        OutcomeTone::Success => Tag::success().small().child(label),
        OutcomeTone::Warning => Tag::warning().small().child(label),
        OutcomeTone::Danger => Tag::danger().small().child(label),
        OutcomeTone::Neutral => Tag::new().small().child(label),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OrderKey, Upcoming, agent_text, card_order, editor_width, fixed_card_width, is_web_url,
        last_run_needs_attention, pending_skip, running_step, snapshot_is_stale, upcoming,
    };
    use muxel_core::workflow::StepRef;
    use muxel_core::workflow::run::{
        Attention, FailReason, Phase, PublishStage, RunOutcome, RunRecord, SkipReason, SkipRecord,
        WorkflowRunFile,
    };
    use uuid::Uuid;

    #[test]
    fn a_card_is_one_width_however_wide_the_view_is() {
        // Wider than a card, and exactly a card: the card's own width.
        assert_eq!(fixed_card_width(2_000.0, 448.0), 448.0);
        assert_eq!(fixed_card_width(449.0, 448.0), 448.0);
        assert_eq!(fixed_card_width(448.0, 448.0), 448.0);
        // Whole pixels, so a row of cards cannot come out a hair too wide.
        assert_eq!(fixed_card_width(2_000.0, 392.7), 392.0);
        // Narrower than a card: all that there is, and nothing sticks out.
        assert_eq!(fixed_card_width(300.0, 448.0), 300.0);
        assert_eq!(fixed_card_width(300.9, 448.0), 300.0);
        // Nothing to draw in, however it is said.
        assert_eq!(fixed_card_width(0.0, 448.0), 0.0);
        assert_eq!(fixed_card_width(-20.0, 448.0), 0.0);
    }

    #[test]
    fn the_editor_is_as_wide_as_the_view_up_to_the_settings_cap() {
        // Narrower than the cap: the view's width.
        assert_eq!(editor_width(600.0, 16.0), 600.0);
        // Wider: capped at 54 rems, as the Settings page is.
        assert_eq!(editor_width(2_000.0, 16.0), 864.0);
        assert_eq!(editor_width(2_000.0, 14.0), 756.0);
        // Never under 280, even in a window too narrow for that.
        assert_eq!(editor_width(200.0, 16.0), 280.0);
        assert_eq!(editor_width(0.0, 16.0), 280.0);
    }

    fn key(attention: bool, running: bool, enabled: bool, next: Option<u64>) -> OrderKey {
        OrderKey {
            attention,
            running,
            enabled,
            next,
        }
    }

    #[test]
    fn cards_go_attention_then_running_then_soonest_then_off() {
        let keys = [
            key(false, false, false, None),    // 0: off
            key(false, false, true, Some(50)), // 1: on, later
            key(false, true, true, Some(10)),  // 2: running
            key(true, false, true, None),      // 3: needs a person
            key(false, false, true, Some(20)), // 4: on, sooner
            key(false, false, true, None),     // 5: on, no time yet
            key(true, true, true, None),       // 6: needs a person and running
            key(false, false, false, None),    // 7: off, after 0
        ];
        // The two that need a person keep their saved order, and so do the two off.
        assert_eq!(card_order(&keys), [3, 6, 2, 4, 1, 5, 0, 7]);
        assert_eq!(card_order(&[]), Vec::<usize>::new());
    }

    #[test]
    fn what_comes_next_for_a_card() {
        let at = |enabled, manual, can_run, paused, next| {
            upcoming(enabled, manual, can_run, paused, next)
        };
        // Switched off, whatever else is true of it.
        assert_eq!(at(false, false, true, false, Some(5)), Upcoming::Off);
        assert_eq!(at(false, false, false, true, None), Upcoming::Off);
        // Switched on and unable to run beats being paused or manual.
        assert_eq!(at(true, false, false, false, None), Upcoming::CannotRun);
        assert_eq!(at(true, false, false, true, Some(5)), Upcoming::CannotRun);
        assert_eq!(at(true, true, false, false, None), Upcoming::CannotRun);
        // A manual schedule has nothing coming, off or on.
        assert_eq!(at(true, true, true, false, None), Upcoming::Manual);
        assert_eq!(at(false, true, true, false, None), Upcoming::Manual);
        assert_eq!(at(true, true, true, true, None), Upcoming::Manual);
        // Paused holds back a schedule that is on.
        assert_eq!(at(true, false, true, true, Some(5)), Upcoming::Paused);
        // Otherwise the time, or none yet.
        assert_eq!(at(true, false, true, false, Some(5)), Upcoming::At(5));
        assert_eq!(at(true, false, true, false, None), Upcoming::Waiting);
    }

    #[test]
    fn the_step_a_phase_works_on() {
        let author = Some(StepRef::Author);
        assert_eq!(running_step(Phase::Author), author);
        assert_eq!(running_step(Phase::Fixing { step: 1, round: 1 }), author);
        let review = |step| Some(StepRef::Review(step));
        assert_eq!(
            running_step(Phase::Review {
                step: 2,
                attempt: 1
            }),
            review(2)
        );
        assert_eq!(
            running_step(Phase::ReadingVerdict {
                step: 0,
                attempt: 2
            }),
            review(0)
        );
        for phase in [
            Phase::Preparing,
            Phase::CheckingChanges,
            Phase::Publishing(PublishStage::Push),
            Phase::Done,
        ] {
            assert_eq!(running_step(phase), None, "{phase:?}");
        }
    }

    fn record(n: u128, finished_at: u64, outcome: RunOutcome) -> RunRecord {
        serde_json::from_value(serde_json::json!({
            "id": Uuid::from_u128(n),
            "finished_at": finished_at,
            "outcome": serde_json::to_value(outcome).unwrap(),
        }))
        .unwrap()
    }

    #[test]
    fn a_last_run_needs_attention_until_it_is_dismissed() {
        let mut file = WorkflowRunFile::new(Uuid::from_u128(1));
        assert!(!last_run_needs_attention(&file));
        file.push_record(record(7, 100, RunOutcome::Passed));
        assert!(!last_run_needs_attention(&file));
        file.push_record(record(8, 200, RunOutcome::Failed(FailReason::Prepare)));
        assert!(last_run_needs_attention(&file));
        file.dismissed = Some(Uuid::from_u128(7));
        assert!(
            last_run_needs_attention(&file),
            "an older run was dismissed"
        );
        file.dismissed = Some(Uuid::from_u128(8));
        assert!(!last_run_needs_attention(&file));
        // A newer run that needs a person brings it back.
        file.push_record(record(
            9,
            300,
            RunOutcome::NeedsAttention(Attention::ChangeCheckFailed),
        ));
        assert!(last_run_needs_attention(&file));
    }

    #[test]
    fn a_skip_shows_only_while_it_is_newer_than_the_last_run() {
        let mut file = WorkflowRunFile::new(Uuid::from_u128(1));
        assert!(pending_skip(&file).is_none());
        file.last_skip = Some(SkipRecord {
            at: 100,
            reason: SkipReason::Paused,
        });
        assert_eq!(
            pending_skip(&file).map(|skip| skip.reason),
            Some(SkipReason::Paused),
            "a skip with no run before it"
        );
        file.push_record(record(1, 50, RunOutcome::Passed));
        assert!(pending_skip(&file).is_some());
        file.push_record(record(2, 100, RunOutcome::Passed));
        assert!(pending_skip(&file).is_none());
    }

    #[test]
    fn a_snapshot_goes_stale_after_two_minutes_without_a_heartbeat() {
        assert!(!snapshot_is_stale(1_000, 1_000));
        assert!(!snapshot_is_stale(1_000, 1_120));
        assert!(snapshot_is_stale(1_000, 1_121));
        // A heartbeat from the future is not stale.
        assert!(!snapshot_is_stale(2_000, 1_000));
    }

    #[test]
    fn an_agent_names_its_model_only_when_the_step_sets_one() {
        assert_eq!(agent_text("Claude", None), "Claude");
        assert_eq!(agent_text("Claude", Some("")), "Claude");
        assert_eq!(agent_text("Claude", Some("  ")), "Claude");
        assert_eq!(agent_text("Claude", Some("opus")), "Claude · opus");
    }

    #[test]
    fn only_web_links_are_opened() {
        assert!(is_web_url("https://example.invalid/pull/1"));
        assert!(is_web_url("http://example.invalid/pull/1"));
        assert!(!is_web_url("file:///etc/passwd"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url(""));
    }
}
