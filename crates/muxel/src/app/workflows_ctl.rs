//! The app's side of `muxel ctl workflow`: answering from the saved workflows,
//! the engine's run files and the request queue.
//!
//! Nothing here starts or stops a run itself. `run` and `stop` queue a request
//! for the window that owns the workflow, as any window does, and the app's
//! once-a-second tick (`observe_workflows`) answers it. What is decided without
//! the app (resolving a name, the shape of each reply) is in
//! `muxel_core::workflow::ctl`.

use super::workflows_host::now_at;
use super::*;
use muxel_core::control::{self as ctl, Command, CreationPolicy, ErrorCode};
use muxel_core::library::SharedWorkflowState;
use muxel_core::workflow::ctl::{
    EntryView, WorkflowRef, list_entry, refusal_reason, resolve_workflow, status_value,
};
use muxel_core::workflow::run::{
    Gates, Phase, RunRequest, RunTrigger, SkipReason, WorkflowRunFile, requested_decision,
};
use muxel_core::workflow::{LocalClock, Workflow};
use serde_json::{Value, json};

/// How many finished runs `status` shows when it is not told.
const DEFAULT_RUNS: usize = 5;

fn unavailable() -> ctl::Error {
    "workflows are unavailable: muxel has no data folder".into()
}

/// A refusal with a stable `reason` a script can act on.
fn refused(reason: &str, message: impl Into<String>) -> ctl::Error {
    ctl::Error::from(message.into()).with_reason(reason)
}

/// Why a run was refused, in a sentence.
fn refusal_message(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::Running => "that workflow already has a run in progress",
        SkipReason::Paused => "all workflows are paused: resume them first",
        SkipReason::DailyLimit => "that workflow has already used its runs for today",
        SkipReason::Backlog => {
            "too many worktrees from earlier runs of that workflow are still kept: merge what you need from them, then discard some"
        }
        SkipReason::Busy => "another workflow is running in place on that project",
        SkipReason::Unchanged => "the project has not changed since that workflow's last run",
    }
}

/// What `list` and `status` read about one workflow before building its JSON.
struct Facts {
    file: WorkflowRunFile,
    project: String,
    here: bool,
    can_run: bool,
    running: Option<Phase>,
    awaiting_head: bool,
    paused: bool,
    next_run: Option<u64>,
}

impl Facts {
    fn view(&self) -> EntryView<'_> {
        EntryView {
            project: &self.project,
            here: self.here,
            can_run: self.can_run,
            running: self.running,
            awaiting_head: self.awaiting_head,
            paused: self.paused,
            next_run: self.next_run,
        }
    }
}

/// Read `config.toml` at `path` and write it back with only its `workflows` and
/// `shared_workflows` (the team workflows the member has switched on) replaced,
/// and marked as written by a muxel that knows them
/// ([`muxel_core::Settings::workflows_saved`]) when this window does (`known`;
/// see `claim_workflows_mark`, which holds it back until the sync has been asked
/// to look first). `base` stands in for a missing file; one that cannot be read,
/// parsed or is blank is an error and is left as it is, as is one this window
/// never `loaded` ([`muxel_store::save_settings_over`]).
pub(super) fn save_workflow_fields_to(
    path: &Path,
    base: impl FnOnce() -> muxel_core::Settings,
    workflows: &[Workflow],
    shared: &[SharedWorkflowState],
    known: bool,
    loaded: bool,
) -> anyhow::Result<()> {
    let mut settings = libraries_ui::load_for_background_save(path)?.unwrap_or_else(base);
    settings.workflows = workflows.to_vec();
    settings.shared_workflows = shared.to_vec();
    settings.workflows_saved |= known;
    muxel_store::save_settings_over(path, &settings, loaded)?;
    Ok(())
}

impl MuxelApp {
    /// Answer a `muxel ctl workflow …` command.
    pub(super) fn control_workflow(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Result<Value, ctl::Error> {
        if self.workflow_engine.is_none() {
            return Err(unavailable());
        }
        let clock = now_at(&chrono::Local::now()).clock;
        match command {
            Command::WorkflowList => self.workflow_list(clock),
            Command::WorkflowStatus { workflow, runs } => {
                self.workflow_status(&workflow, runs.unwrap_or(DEFAULT_RUNS), clock)
            }
            Command::WorkflowRun { workflow } => self.workflow_run(&workflow, clock),
            Command::WorkflowStop { workflow } => self.workflow_stop(&workflow),
            Command::WorkflowEnable { workflow, enabled } => {
                let reply = self.workflow_enable(&workflow, enabled, clock);
                cx.notify();
                reply
            }
            Command::WorkflowPause { paused } => {
                if !paused {
                    self.workflow_needs_allow()?;
                }
                let engine = self.workflow_engine.as_mut().ok_or_else(unavailable)?;
                engine.set_paused(paused);
                cx.notify();
                Ok(json!({ "paused": paused }))
            }
            other => Err(format!("not a workflow command: {other:?}").into()),
        }
    }

    /// Save a change to the saved workflows, or to the team workflows the member
    /// has switched on. Only the `workflows` and `shared_workflows` fields are
    /// merged into `config.toml` as it is on disk now, so one window's stale copy
    /// of the rest of the settings never overwrites another's. A failure is
    /// reported as [`Self::persist_library_state`]'s is, and a success does not
    /// clear an earlier settings save error, since this process's other changes
    /// are unsaved.
    pub(super) fn persist_workflows(&mut self) {
        let saved = super::settings_file()
            .and_then(|path| {
                let loaded = self.loaded_for_save(&path);
                save_workflow_fields_to(
                    &path,
                    || libraries_ui::settings_for_save(self.settings_base(), &self.library_hub),
                    &self.workflows,
                    &self.library_hub.shared_workflows,
                    self.settings.workflows_saved,
                    loaded,
                )
            })
            .map_err(|e| self.settings_not_saved(e));
        match saved {
            // Its own write: not to be read back as another window's.
            Ok(()) => {
                self.settings_saved(None);
                self.workflow_sync.saved(
                    &self.workflows,
                    &self.library_hub.shared_workflows,
                    self.settings.workflows_saved,
                );
            }
            Err(e) => {
                self.cloud.unsaved = true;
                log::warn!("failed to save workflows: {e}");
                self.report_save_error(SaveTarget::Settings, format!("{e:#}"));
            }
        }
        // What a workflow's card says, and the count on the hotbar, depend on its
        // definition too: moving the stamp has the next tick look again.
        if let Some(engine) = self.workflow_engine.as_ref() {
            engine.store().bump_stamp();
        }
    }

    /// The name of the workflow's project: the open project's, else the one the
    /// workflow stored.
    fn workflow_project_name<'a>(&'a self, workflow: &'a Workflow) -> &'a str {
        self.workspace
            .project(workflow.project_id)
            .map_or(workflow.project_name.as_str(), |project| {
                project.name.as_str()
            })
    }

    /// The saved workflow a typed reference names.
    fn find_workflow(&self, query: &str) -> Result<Workflow, ctl::Error> {
        let refs: Vec<WorkflowRef> = self
            .workflows
            .iter()
            .map(|workflow| WorkflowRef {
                id: workflow.id,
                name: &workflow.name,
                project: self.workflow_project_name(workflow),
            })
            .collect();
        let id = resolve_workflow(query, &refs)?;
        self.workflows
            .iter()
            .find(|workflow| workflow.id == id)
            .cloned()
            .ok_or_else(|| "that workflow is no longer saved".into())
    }

    /// `run`, `enable` and `resume` set work going, so they need outside terminal
    /// creation set to Allow. There is no approval card for them under Ask.
    fn workflow_needs_allow(&self) -> Result<(), ctl::Error> {
        match self.settings.control_allow_new {
            CreationPolicy::Allow => Ok(()),
            // The same code as any refused creation, with a message of its own:
            // the stock one offers Ask, which is not enough here.
            CreationPolicy::Off => Err(ctl::Error::new(
                ErrorCode::CreationDisabled,
                "outside terminal creation is Off: choose Allow in Settings > Outside control > Outside terminal creation",
            )),
            CreationPolicy::Ask => Err(refused(
                "needs_allow",
                "outside terminal creation is Ask and this command has no approval card: choose Allow in Settings > Outside control > Outside terminal creation",
            )),
        }
    }

    /// What `list` and `status` say about `workflow`. A workflow whose project is
    /// not open here is read fresh from disk, as another window may be running it.
    fn workflow_facts(
        &mut self,
        workflow: &Workflow,
        clock: LocalClock,
    ) -> Result<Facts, ctl::Error> {
        let project = self.workspace.project(workflow.project_id);
        let here = project.is_some();
        let local = project.is_some_and(|project| project.remote.is_none());
        let project = self.workflow_project_name(workflow).to_string();
        let can_run = here && local && workflow.validate(&self.presets, &self.workflows).is_empty();
        let engine = self.workflow_engine.as_mut().ok_or_else(unavailable)?;
        if !here {
            engine.forget_file(workflow.id);
        }
        let file = engine.run_file(workflow.id).clone();
        let next_run = if workflow.enabled && here {
            workflow.schedule.next_fire(file.anchor(), clock)
        } else {
            None
        };
        Ok(Facts {
            file,
            project,
            here,
            can_run,
            running: engine.active(workflow.id).map(|run| run.phase()),
            awaiting_head: engine.awaiting_head(workflow.id),
            paused: engine.paused(),
            next_run,
        })
    }

    fn workflow_list(&mut self, clock: LocalClock) -> Result<Value, ctl::Error> {
        let workflows = self.workflows.clone();
        let mut entries = Vec::with_capacity(workflows.len());
        for workflow in &workflows {
            let facts = self.workflow_facts(workflow, clock)?;
            entries.push(list_entry(workflow, &facts.file, &facts.view()));
        }
        let paused = self.workflow_engine.as_ref().is_some_and(|e| e.paused());
        Ok(json!({ "paused": paused, "workflows": entries }))
    }

    fn workflow_status(
        &mut self,
        query: &str,
        runs: usize,
        clock: LocalClock,
    ) -> Result<Value, ctl::Error> {
        let workflow = self.find_workflow(query)?;
        let facts = self.workflow_facts(&workflow, clock)?;
        let preset_name = |id: Option<Uuid>| {
            let id = id?;
            let preset = self.presets.iter().find(|preset| preset.id == id)?;
            Some(preset.name.clone())
        };
        let status = status_value(&workflow, &facts.file, &facts.view(), &preset_name, runs);
        Ok(json!({ "workflow": status }))
    }

    /// The reply to a request that was queued: who it is about, and how to follow it.
    fn workflow_queued(workflow: &Workflow) -> Value {
        let id = ctl::short_id(workflow.id);
        json!({
            "queued": true,
            "workflow": { "id": id, "uuid": workflow.id, "name": workflow.name },
            "next": format!("muxel ctl workflow status {id}"),
        })
    }

    /// Queue a run. The app's next tick starts it, in the window that has the
    /// workflow's project open, so what could refuse it there is checked here.
    fn workflow_run(&mut self, query: &str, clock: LocalClock) -> Result<Value, ctl::Error> {
        let workflow = self.find_workflow(query)?;
        self.workflow_needs_allow()?;
        let project = self.workspace.project(workflow.project_id).ok_or_else(|| {
            refused(
                "project_not_open",
                "that workflow's project is not open in this muxel window",
            )
        })?;
        if project.remote.is_some() {
            return Err(refused(
                "remote_project",
                "workflows cannot run on a remote project",
            ));
        }
        let problems = workflow.validate(&self.presets, &self.workflows);
        if !problems.is_empty() {
            return Err(refused(
                "cannot_run",
                format!("that workflow cannot run until its problems are fixed: {problems:?}"),
            ));
        }
        let engine = self.workflow_engine.as_mut().ok_or_else(unavailable)?;
        let gates = Gates {
            paused: engine.paused(),
            running: engine.is_running(workflow.id) || engine.awaiting_head(workflow.id),
            project_busy: false,
        };
        let file = engine.run_file(workflow.id);
        requested_decision(&workflow, file, clock, gates, RunTrigger::Control)
            .map_err(|reason| refused(refusal_reason(reason), refusal_message(reason)))?;
        let request = RunRequest::Run {
            workflow: workflow.id,
            trigger: RunTrigger::Control,
        };
        engine
            .store()
            .enqueue_request(&request)
            .map_err(|e| ctl::Error::from(format!("could not queue the run: {e:#}")))?;
        Ok(Self::workflow_queued(&workflow))
    }

    /// Queue a stop of the run in flight.
    fn workflow_stop(&mut self, query: &str) -> Result<Value, ctl::Error> {
        let workflow = self.find_workflow(query)?;
        let engine = self.workflow_engine.as_mut().ok_or_else(unavailable)?;
        if !engine.is_running(workflow.id) {
            return Err(refused(
                "not_running",
                "that workflow has no run in progress in this muxel window",
            ));
        }
        engine
            .store()
            .enqueue_request(&RunRequest::Stop {
                workflow: workflow.id,
            })
            .map_err(|e| ctl::Error::from(format!("could not queue the stop: {e:#}")))?;
        Ok(Self::workflow_queued(&workflow))
    }

    /// Switch a workflow's schedule on or off, and say how it stands now.
    fn workflow_enable(
        &mut self,
        query: &str,
        enabled: bool,
        clock: LocalClock,
    ) -> Result<Value, ctl::Error> {
        let id = self.find_workflow(query)?.id;
        if enabled {
            self.workflow_needs_allow()?;
        }
        if !self.set_workflow_enabled(id, enabled) {
            return Err("that workflow is no longer saved".into());
        }
        let workflow = self
            .workflows
            .iter()
            .find(|workflow| workflow.id == id)
            .cloned()
            .ok_or("that workflow is no longer saved")?;
        let facts = self.workflow_facts(&workflow, clock)?;
        Ok(list_entry(&workflow, &facts.file, &facts.view()))
    }
}
