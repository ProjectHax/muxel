//! Workflows for a browser: the cards of the view, the runs, new ones, and those that
//! a team shares.

use super::super::libraries_ui::{WorkflowConfirm, WorkflowDialog, confirm_workflow};
use super::super::settings_shell::unnamed_or;
use super::super::workflows_host::{SharedRuntime, now_at};
use super::super::workflows_labels::{
    OutcomeTone, elapsed_label, failed_command_label, files_changed_label, outcome_label,
    outcome_tone, schedule_summary, shared_status_label, skip_label, template_description,
    template_label, time_since, trigger_label, workflow_changes_label,
};
use super::super::workflows_settings::preset_usable;
use super::super::workflows_ui::{
    ChangesTarget, HISTORY_SHOWN, OutlineState, WorkflowCard, agent_preset, card_order, chip_state,
    chip_text, failed_command_name, item_agent, pending_skip, pull_request_of, result_line,
    run_note, step_line,
};
use super::super::{MuxelApp, Uuid};
use super::ask::Did;
use super::files::Wanted;
use crate::i18n::t;
use gpui::Context;
use muxel_core::library::{SharedWorkflowStatus, WorkflowContent, content_changes};
use muxel_core::workflow::run::{RunOutcome, RunRecord, StepKind};
use muxel_core::workflow::templates::WorkflowTemplate;
use muxel_core::workflow::{PipelineItem, Workflow};
use muxel_web::{self as web, Ask, Repo, TeamItem, TeamPicks, Told, WorkflowFrom};

/// Tells this content of a team's workflow from any other.
fn version(content: &WorkflowContent) -> String {
    web::version(&serde_json::to_string(content).unwrap_or_default())
}

fn state_of(outline: OutlineState) -> web::StepState {
    match outline {
        OutlineState::Running => web::StepState::Running,
        OutlineState::Waiting => web::StepState::Waiting,
        OutlineState::Failed => web::StepState::Failed,
        OutlineState::ChangesWanted => web::StepState::ChangesWanted,
        OutlineState::Passed => web::StepState::Passed,
        OutlineState::Idle => web::StepState::Idle,
    }
}

fn tone_of(outcome: RunOutcome) -> web::Tone {
    match outcome_tone(outcome) {
        OutcomeTone::Success => web::Tone::Success,
        OutcomeTone::Warning => web::Tone::Warning,
        OutcomeTone::Danger => web::Tone::Danger,
        OutcomeTone::Neutral => web::Tone::Neutral,
    }
}

fn repo_of(changes: ChangesTarget) -> Repo {
    match changes {
        ChangesTarget::Worktree(id) => Repo::Worktree(id),
        ChangesTarget::Project(id) => Repo::Project(id),
    }
}

fn gone() -> String {
    t("That workflow no longer exists").to_string()
}

fn not_shared() -> String {
    t("The team no longer shares it.").to_string()
}

fn changed() -> String {
    t("The workflow has changed. Read it again.").to_string()
}

impl MuxelApp {
    /// What a browser asks about workflows. Gives back what is about something else.
    pub(super) fn web_look_at_workflows(
        &mut self,
        ask: Ask,
        cx: &mut Context<Self>,
    ) -> Result<Result<Wanted, String>, Ask> {
        let told = match ask {
            Ask::Workflows => {
                self.refresh_workflows_view(cx);
                Ok(Told::Workflows(self.web_workflows()))
            }
            Ask::WorkflowRuns { workflow } => {
                self.web_workflow_runs(workflow).map(Told::WorkflowRuns)
            }
            Ask::NewWorkflow { from } => self.web_new_workflow(from).map(|workflow| {
                let workflow = web::NewWorkflow { workflow };
                Told::NewWorkflow(Box::new(workflow))
            }),
            Ask::TeamWorkflow { of } => self
                .web_team_workflow(of)
                .map(|shown| Told::TeamWorkflow(Box::new(shown))),
            other => return Err(other),
        };
        Ok(told.map(|told| Wanted::new(move || Ok(told))))
    }

    fn web_workflows(&self) -> web::Workflows {
        let clock = now_at(&chrono::Local::now()).clock;
        let shared = self.shared_runtimes();
        let cards = self.workflow_cards(&shared, clock).into_iter();
        let (here, elsewhere): (Vec<_>, Vec<_>) = cards.partition(|card| card.here);
        let keys: Vec<_> = here.iter().map(WorkflowCard::order_key).collect();
        let ordered = card_order(&keys).into_iter().map(|at| &here[at]);
        let usable = |preset: &&muxel_core::AgentPreset| preset_usable(&self.presets, preset);
        web::Workflows {
            paused: self.workflows_ui.paused,
            cards: ordered
                .chain(&elsewhere)
                .map(|card| self.web_workflow_card(card, clock.now))
                .collect(),
            templates: WorkflowTemplate::ALL
                .into_iter()
                .map(|template| web::Starter {
                    template,
                    name: template_label(template),
                    text: template_description(template),
                })
                .collect(),
            offers: self.web_team_offers(),
            agents: self
                .presets
                .iter()
                .filter(usable)
                .map(|preset| preset.id)
                .collect(),
            tasks: self.tasks_available(),
        }
    }

    fn web_workflow_card(&self, card: &WorkflowCard, now: u64) -> web::WorkflowCard {
        let workflow = card.workflow;
        let step = |item: PipelineItem| web::WorkflowStep {
            label: chip_text(workflow, item, &self.presets),
            command: matches!(item, PipelineItem::Command(_)),
            missing: item_agent(workflow, item)
                .is_some_and(|agent| agent_preset(&self.presets, agent).is_none()),
            state: state_of(chip_state(item, card.run.as_ref(), card.file)),
        };
        let last = card.last_run();
        let skipped = card.file.and_then(pending_skip);
        let running = card.run.is_some();
        let history = card.file.map_or(0, |file| file.history.len());
        web::WorkflowCard {
            id: workflow.id,
            name: unnamed_or(&workflow.name),
            place: card.place_text(),
            here: card.here,
            on: workflow.enabled,
            schedule: card.schedule_text(now),
            stuck: card.reason.is_some(),
            state: state_of(card.outline),
            steps: workflow.pipeline().into_iter().map(step).collect(),
            running,
            can_run: card.here && self.workflow_engine.is_some() && !running && !card.starting,
            now: card.status_text(now),
            last: last.map(|record| web::LastRun {
                outcome: outcome_label(record.outcome),
                tone: tone_of(record.outcome),
                facts: [time_since(record.finished_at, now)]
                    .into_iter()
                    .chain(record.files_changed.map(files_changed_label))
                    .collect(),
                failed: failed_command_name(workflow, record)
                    .map(|name| failed_command_label(&name)),
                said: result_line(record),
            }),
            skipped: skipped
                .map(|skip| format!("{} · {}", skip_label(skip.reason), time_since(skip.at, now))),
            can_dismiss: card.here && card.can_dismiss(),
            pane: self.workflow_pane(card).filter(|_| card.here),
            changes: self.card_changes(card).filter(|_| card.here).map(repo_of),
            pull_request: last.and_then(pull_request_of).map(String::from),
            runs: if card.here { history } else { 0 },
            team: card.shared.map(|shared| self.web_team_card(shared)),
        }
    }

    fn web_team_card(&self, shared: &SharedRuntime) -> web::TeamCard {
        let (library, item) = (shared.state.library, shared.state.item);
        let status = &shared.status;
        let on = *status == SharedWorkflowStatus::On;
        web::TeamCard {
            of: TeamItem { library, item },
            team: self.shared_team_name(library),
            said: (!on).then(|| shared_status_label(status, &shared.workflow.reviews)),
            off: *status == SharedWorkflowStatus::Off,
            unchanged: self.unchanged_shared_workflow(library, item).is_some(),
            shared: !matches!(
                status,
                SharedWorkflowStatus::Gone | SharedWorkflowStatus::Unavailable
            ),
        }
    }

    fn web_team_offers(&self) -> Vec<web::TeamOffer> {
        let Some(library) = self.settings_team() else {
            return Vec::new();
        };
        let lines = self.team_workflow_lines(library).into_iter();
        lines
            .filter(|line| {
                let known = self.library_hub.shared_workflow(library, line.item);
                known.is_none()
            })
            .map(|line| web::TeamOffer {
                of: TeamItem {
                    library,
                    item: line.item,
                },
                name: unnamed_or(&line.name),
                team: self.shared_team_name(library),
            })
            .collect()
    }

    fn web_workflow_runs(&self, id: Uuid) -> Result<web::WorkflowRuns, String> {
        let shared = self.shared_runtimes();
        let now = now_at(&chrono::Local::now()).clock.now;
        let mut all = self
            .workflows
            .iter()
            .chain(shared.iter().map(|shared| &shared.workflow));
        let workflow = all.find(|one| one.id == id).ok_or_else(gone)?;
        let file = self.workflows_ui.files.get(&id);
        let history = file.map(|file| file.history.as_slice()).unwrap_or_default();
        let newest = history.iter().rev().take(HISTORY_SHOWN);
        Ok(web::WorkflowRuns {
            runs: newest
                .map(|record| self.web_workflow_run(workflow, record, now))
                .collect(),
        })
    }

    fn web_workflow_run(
        &self,
        workflow: &Workflow,
        record: &RunRecord,
        now: u64,
    ) -> web::WorkflowRun {
        let took = record.finished_at.saturating_sub(record.started_at);
        web::WorkflowRun {
            id: record.id,
            outcome: outcome_label(record.outcome),
            tone: tone_of(record.outcome),
            facts: vec![
                time_since(record.finished_at, now),
                elapsed_label(took),
                trigger_label(record.trigger),
            ],
            steps: record
                .steps
                .iter()
                .map(|step| web::RunStep {
                    text: step_line(step),
                    output: (step.kind == StepKind::Command && step.command_end.is_some())
                        .then(|| step.command_output.clone()),
                })
                .collect(),
            note: run_note(record).map(String::from),
            changes: self.record_changes(workflow, record).map(repo_of),
            pull_request: pull_request_of(record).map(String::from),
        }
    }

    fn web_new_workflow(&mut self, from: WorkflowFrom) -> Result<Workflow, String> {
        // Another window may have saved since this one last looked.
        self.reload_workflows_from_config();
        if let WorkflowFrom::Nothing { project } | WorkflowFrom::Template { project, .. } = from
            && self.workspace.project(project).is_none()
        {
            return Err(t("That project is closed").to_string());
        }
        match from {
            WorkflowFrom::Nothing { project } => Ok(self.blank_workflow(project)),
            WorkflowFrom::Template { project, template } => {
                Ok(self.workflow_from_template(template, project))
            }
            WorkflowFrom::Copy { of } => self.copy_of_workflow(of).ok_or_else(gone),
        }
    }

    pub(super) fn web_switch_workflow(
        &mut self,
        id: Uuid,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Did {
        if !self.switch_workflow(id, on, cx) {
            return Err(gone());
        }
        Ok(None)
    }

    fn web_team_workflow(&self, of: TeamItem) -> Result<web::TeamWorkflow, String> {
        let TeamItem { library, item } = of;
        let loaded = self.library_hub.loaded_workflow(library, item);
        let state = self.library_hub.shared_workflow(library, item);
        let runs = |project| self.project_runs_workflows(project);
        let dialog = WorkflowDialog::open(library, loaded.ok_or_else(not_shared)?, state, &runs);
        let changes = dialog.earlier.as_ref();
        let changes = changes.map(|earlier| content_changes(earlier, &dialog.shown));
        Ok(web::TeamWorkflow {
            name: dialog.name,
            team: self.shared_team_name(library),
            version: version(&dialog.shown),
            schedule: schedule_summary(&dialog.shown.schedule),
            content: dialog.shown,
            changes: changes
                .filter(|changes| !changes.is_empty())
                .map(|changes| workflow_changes_label(&changes)),
            project: dialog.project,
            agents: dialog.pins,
            draft_pr: dialog.draft_pr,
            file_task: dialog.file_task,
        })
    }

    /// Switch a team's workflow on with exactly what somebody has read, or without
    /// `picks` as it was before, if nothing of it changed.
    pub(super) fn web_switch_on_team_workflow(
        &mut self,
        of: TeamItem,
        picks: Option<TeamPicks>,
        cx: &mut Context<Self>,
    ) -> Did {
        let TeamItem { library, item } = of;
        let Some(picks) = picks else {
            return match self.switch_shared_workflow_back_on(library, item, cx) {
                true => Ok(None),
                false => Err(changed()),
            };
        };
        // Another window may have saved since this one last looked.
        self.reload_workflows_from_config();
        let workspace = &self.workspace;
        let runs = |pid| {
            let project = workspace.project(pid);
            project.is_some_and(|project| project.remote.is_none())
        };
        let loaded = self.library_hub.loaded_workflow(library, item);
        let state = self.library_hub.shared_workflow(library, item);
        let mut dialog =
            WorkflowDialog::open(library, loaded.ok_or_else(not_shared)?, state, &runs);
        if version(&dialog.shown) != picks.version {
            return Err(changed());
        }
        dialog.project = Some(picks.project);
        dialog.pins = picks.agents;
        dialog.draft_pr = picks.draft_pr;
        dialog.file_task = picks.file_task;
        if let Some(why) = dialog.blocked_by(&self.presets, &runs) {
            return Err(why);
        }
        match confirm_workflow(&mut self.library_hub, &dialog, &self.presets, &runs) {
            WorkflowConfirm::On(run_id) => {
                self.arm_shared_workflow(run_id);
                self.shared_workflow_changed(cx);
                Ok(None)
            }
            WorkflowConfirm::Blocked | WorkflowConfirm::Reshow(_) => Err(changed()),
            WorkflowConfirm::Gone => Err(not_shared()),
        }
    }
}
