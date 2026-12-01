//! `muxel ctl workflow`: finding a workflow from what someone typed, and the
//! JSON that `list` and `status` answer with.
//!
//! Pure, like the rest of this module: the app gathers what it knows into an
//! [`EntryView`] and sends back what these functions build. Times that are unix
//! seconds in the data are reported in milliseconds, as the rest of `ctl` does.

use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::run::{Phase, RunRecord, SkipReason, StepRecord, WorkflowRunFile};
use super::{CommandStep, PipelineItem, StepAgent, Workflow};
use crate::control::{Error, id_like, id_matches, short_id};

/// A saved workflow as a typed reference is matched against it.
#[derive(Clone, Copy, Debug)]
pub struct WorkflowRef<'a> {
    pub id: Uuid,
    pub name: &'a str,
    /// The name of the workflow's project.
    pub project: &'a str,
}

/// Whether two names are the same ignoring ASCII case and surrounding spaces.
fn same_text(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Whether `query` reads `project/name` for this workflow. Either part may hold
/// a slash itself, so every slash is tried as the divide.
fn in_project(workflow: &WorkflowRef, query: &str) -> bool {
    query.match_indices('/').any(|(at, _)| {
        same_text(&query[..at], workflow.project) && same_text(&query[at + 1..], workflow.name)
    })
}

fn ambiguous(query: &str, hits: &[&WorkflowRef]) -> String {
    let list: Vec<String> = hits
        .iter()
        .map(|w| format!("{} ({} in {})", short_id(w.id), w.name, w.project))
        .collect();
    format!(
        "'{query}' matches more than one workflow: {} — use an id",
        list.join(", ")
    )
}

/// Resolve a workflow reference: a unique id prefix of at least four hex digits,
/// else a name, else `project/name`. Names and projects match ignoring ASCII
/// case and surrounding spaces. A prefix that several ids share is an
/// ambiguity only when no name matches it.
pub fn resolve_workflow(query: &str, all: &[WorkflowRef]) -> Result<Uuid, Error> {
    let query = query.trim();
    let digits = query.chars().filter(char::is_ascii_hexdigit).count();
    let by_id: Vec<&WorkflowRef> = if id_like(query) && digits >= 4 {
        all.iter().filter(|w| id_matches(w.id, query)).collect()
    } else {
        Vec::new()
    };
    if let [one] = by_id.as_slice() {
        return Ok(one.id);
    }
    let by_name: Vec<&WorkflowRef> = all.iter().filter(|w| same_text(w.name, query)).collect();
    let hits = if !by_name.is_empty() {
        by_name
    } else if by_id.len() > 1 {
        by_id
    } else {
        all.iter().filter(|w| in_project(w, query)).collect()
    };
    match hits.as_slice() {
        [one] => Ok(one.id),
        [] => Err(format!(
            "no workflow matches '{query}' — run `muxel ctl workflow list` to list them"
        )
        .into()),
        many => Err(ambiguous(query, many).into()),
    }
}

/// What the app knows about a workflow beyond its definition and run file.
#[derive(Clone, Copy, Debug)]
pub struct EntryView<'a> {
    /// The project's name: the open project's, else the one the workflow stored.
    pub project: &'a str,
    /// The project is open in the muxel that answered.
    pub here: bool,
    /// It could start a run now: here, local, and nothing to fix.
    pub can_run: bool,
    /// Where its run in flight is up to, when it has one.
    pub running: Option<Phase>,
    /// A due run is waiting for the project's head commit.
    pub awaiting_head: bool,
    /// All workflows are paused.
    pub paused: bool,
    /// When the schedule fires next, in unix seconds.
    pub next_run: Option<u64>,
}

/// Unix seconds as the milliseconds `ctl` reports.
fn ms(seconds: u64) -> u64 {
    seconds.saturating_mul(1000)
}

/// `value` as JSON. A value that cannot be serialized (a path that is not
/// text) reads as null rather than failing the whole reply.
fn value_of<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// `value[key]` turned from unix seconds into milliseconds, where it is a number.
fn seconds_to_ms(value: &mut Value, key: &str) {
    if let Some(seconds) = value.get(key).and_then(Value::as_u64) {
        value[key] = json!(ms(seconds));
    }
}

/// Steps as JSON, as [`StepRecord`] serializes them, with their times in milliseconds.
fn steps_value(steps: &[StepRecord]) -> Vec<Value> {
    steps
        .iter()
        .map(|step| {
            let mut value = value_of(step);
            seconds_to_ms(&mut value, "started_at");
            seconds_to_ms(&mut value, "finished_at");
            value
        })
        .collect()
}

/// A finished run as JSON, as [`RunRecord`] serializes it, with its times and its
/// steps' in milliseconds.
fn record_value(record: &RunRecord) -> Value {
    let mut value = value_of(record);
    seconds_to_ms(&mut value, "started_at");
    seconds_to_ms(&mut value, "finished_at");
    value["steps"] = json!(steps_value(&record.steps));
    value
}

/// A workflow's entry in `list`, and the start of its `status`.
pub fn list_entry(workflow: &Workflow, file: &WorkflowRunFile, view: &EntryView) -> Value {
    let state = if view.running.is_some() {
        "running"
    } else if view.awaiting_head {
        "starting"
    } else if workflow.enabled && view.paused {
        "paused"
    } else if !workflow.enabled {
        "off"
    } else if !view.can_run {
        "cannot_run"
    } else {
        "idle"
    };
    let last = file.last_run().map(|record| {
        json!({
            "run_id": record.id,
            "outcome": value_of(&record.outcome),
            "finished": ms(record.finished_at),
            "summary": record.summary,
        })
    });
    json!({
        "id": short_id(workflow.id),
        "uuid": workflow.id,
        "name": workflow.name,
        "project": view.project,
        "project_id": short_id(workflow.project_id),
        "here": view.here,
        "enabled": workflow.enabled,
        "can_run": view.can_run,
        "state": state,
        "phase": view.running.as_ref().map(value_of),
        "next_run": view.next_run.map(ms),
        "last": last,
    })
}

/// One step's agent: its preset by name (the name the workflow kept when the
/// preset is not on this computer), model and effort.
fn agent_value(agent: &StepAgent, preset_name: &dyn Fn(Option<Uuid>) -> Option<String>) -> Value {
    json!({
        "preset": preset_name(agent.preset_id).or_else(|| agent.preset_name.clone()),
        "model": agent.model,
        "effort": agent.effort,
    })
}

/// One command step of a workflow's `status`: its `id` and `uuid`, its `name` (as
/// the app shows it), where it runs (`before`: `author`, `end`, or
/// `{"review": n}` for the review step at index `n` of `reviews`; null when the
/// workflow has no such review), its time limit, whether a failure ends the run,
/// and the `command` line itself. `index` is the command's place in the workflow's
/// commands and `pipeline` is [`Workflow::pipeline`].
fn command_value(command: &CommandStep, pipeline: &[PipelineItem], index: usize) -> Value {
    let before = pipeline
        .iter()
        .position(|item| *item == PipelineItem::Command(index))
        .map(|at| {
            match pipeline[at..]
                .iter()
                .find(|item| !matches!(item, PipelineItem::Command(_)))
            {
                Some(PipelineItem::Author) => json!("author"),
                Some(PipelineItem::Review(step)) => json!({ "review": step }),
                _ => json!("end"),
            }
        })
        .unwrap_or(Value::Null);
    json!({
        "id": short_id(command.id),
        "uuid": command.id,
        "name": command.display_name(),
        "before": before,
        "timeout_minutes": command.timeout_minutes,
        "stop_on_failure": command.stop_on_failure,
        "command": command.command,
    })
}

/// A workflow's `status`: its [`list_entry`] and its steps, commands, settings,
/// run in flight and its newest `runs` finished runs, newest first. `preset_name`
/// names a preset from its id.
pub fn status_value(
    workflow: &Workflow,
    file: &WorkflowRunFile,
    view: &EntryView,
    preset_name: &dyn Fn(Option<Uuid>) -> Option<String>,
    runs: usize,
) -> Value {
    let mut value = list_entry(workflow, file, view);
    value["author"] = agent_value(&workflow.author, preset_name);
    value["reviews"] = json!(
        workflow
            .reviews
            .iter()
            .map(|review| {
                let mut step = agent_value(&review.agent, preset_name);
                step["name"] = json!(review.name);
                step
            })
            .collect::<Vec<_>>()
    );
    let pipeline = workflow.pipeline();
    value["commands"] = json!(
        workflow
            .commands
            .iter()
            .enumerate()
            .map(|(index, command)| command_value(command, &pipeline, index))
            .collect::<Vec<_>>()
    );
    value["max_fix_rounds"] = json!(workflow.max_fix_rounds);
    value["isolation"] = value_of(&workflow.isolation);
    value["on_pass"] = value_of(&workflow.on_pass);
    value["schedule"] = value_of(&workflow.schedule);
    value["run"] = json!(file.in_flight.as_ref().map(|run| {
        json!({
            "run_id": run.run_id,
            "trigger": value_of(&run.trigger),
            "started": ms(run.started_at),
            "phase": value_of(&run.phase),
            "panes": run
                .panes
                .iter()
                .map(|pane| json!({ "id": short_id(*pane), "uuid": pane }))
                .collect::<Vec<_>>(),
            "steps": steps_value(&run.steps),
        })
    }));
    value["history"] = json!(
        file.history
            .iter()
            .rev()
            .take(runs)
            .map(record_value)
            .collect::<Vec<_>>()
    );
    value
}

/// The `reason` a refused `run` carries.
pub fn refusal_reason(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::Running => "already_running",
        SkipReason::Paused => "paused",
        SkipReason::DailyLimit => "daily_limit",
        SkipReason::Backlog => "backlog",
        SkipReason::Busy => "project_busy",
        SkipReason::Unchanged => "unchanged",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EntryView, WorkflowRef, list_entry, refusal_reason, resolve_workflow, status_value,
    };
    use crate::control::{Error, short_id, skill};
    use crate::workflow::command::CommandEnd;
    use crate::workflow::run::{
        Phase, RunRecord, RunSnapshot, RunTrigger, SkipReason, StepKind, StepRecord, TurnEnd,
        WorkflowRunFile,
    };
    use crate::workflow::{CommandSlot, CommandStep, ReviewStep, Workflow};
    use serde_json::{Value, json};
    use uuid::Uuid;

    /// Ids that differ in their first digits, so short prefixes tell them apart.
    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n << 96)
    }

    fn reference<'a>(id: Uuid, name: &'a str, project: &'a str) -> WorkflowRef<'a> {
        WorkflowRef { id, name, project }
    }

    fn resolve(query: &str, all: &[WorkflowRef]) -> Result<Uuid, Error> {
        resolve_workflow(query, all)
    }

    #[test]
    fn a_workflow_resolves_by_a_unique_id_prefix() {
        let (a, b) = (id(0xa1b2c3d4), id(0xa1b2ffff));
        let all = [
            reference(a, "Nightly", "muxel"),
            reference(b, "Docs", "muxel"),
        ];
        assert_eq!(resolve("a1b2c3d4", &all), Ok(a));
        assert_eq!(resolve("a1b2c", &all), Ok(a));
        assert_eq!(resolve(" A1B2FF ", &all), Ok(b));
        assert_eq!(resolve(&a.to_string(), &all), Ok(a));
        assert_eq!(resolve(&b.simple().to_string(), &all), Ok(b));
        // A prefix both ids share names neither, and no name matches it.
        let error = resolve("a1b2", &all).unwrap_err();
        assert!(error.message.contains("more than one workflow"), "{error}");
        assert!(error.message.contains(&short_id(a)), "{error}");
        assert!(error.message.contains(&short_id(b)), "{error}");
        assert!(error.message.ends_with("use an id"), "{error}");
        // A prefix that matches nothing is no match.
        let error = resolve("ffff", &all).unwrap_err();
        assert!(error.message.contains("no workflow matches"), "{error}");
        assert!(error.message.contains("muxel ctl workflow list"), "{error}");
    }

    #[test]
    fn fewer_than_four_hex_digits_is_not_an_id() {
        let a = id(0xabc0_0000);
        let all = [reference(a, "Nightly", "muxel")];
        // It would be a prefix of the id, but three digits name nothing.
        assert!(resolve("abc", &all).is_err());
        assert!(resolve("a", &all).is_err());
        // Dashes do not make up the digits.
        assert!(resolve("a-b-", &all).is_err());
        assert!(resolve("----", &all).is_err());
        assert_eq!(resolve("abc0", &all), Ok(a));
        // As a name it is a name, whatever it looks like.
        let named = [
            reference(id(1), "abc", "muxel"),
            reference(a, "Nightly", "m"),
        ];
        assert_eq!(resolve("abc", &named), Ok(id(1)));
        // And a name that reads as an id yields to a unique id match.
        let tricky = [
            reference(id(0xdead_beef), "Cafe", "muxel"),
            reference(id(2), "dead", "muxel"),
        ];
        assert_eq!(resolve("dead", &tricky), Ok(id(0xdead_beef)));
        // Several ids share it and a name matches it: the name decides.
        let shared = [
            reference(id(0xdead_0001), "one", "muxel"),
            reference(id(0xdead_0002), "dead", "muxel"),
        ];
        assert_eq!(resolve("dead", &shared), Ok(id(0xdead_0002)));
    }

    #[test]
    fn a_workflow_resolves_by_name_ignoring_case_and_surrounding_spaces() {
        let (a, b) = (id(1), id(2));
        let all = [
            reference(a, "Nightly test fixer", "muxel"),
            reference(b, "Docs drift", "muxel"),
        ];
        assert_eq!(resolve("nightly TEST fixer", &all), Ok(a));
        assert_eq!(resolve("  Docs drift\t", &all), Ok(b));
        // Inside the name, spaces count.
        assert!(resolve("Docs  drift", &all).is_err());
        assert!(resolve("Docs", &all).is_err());
        let error = resolve("Missing", &all).unwrap_err();
        assert!(error.message.contains("no workflow matches 'Missing'"));
        assert!(resolve("", &all).is_err());
        assert!(resolve("   ", &all).is_err());
    }

    #[test]
    fn a_workflow_resolves_by_project_and_name() {
        let (a, b, c) = (id(1), id(2), id(3));
        let all = [
            reference(a, "Nightly", "muxel"),
            reference(b, "Nightly", "Web Site"),
            reference(c, "Docs", "muxel"),
        ];
        // The name alone is ambiguous: every candidate is listed.
        let error = resolve("nightly", &all).unwrap_err();
        assert!(error.message.contains("more than one workflow"), "{error}");
        assert!(error.message.contains("Nightly in muxel"), "{error}");
        assert!(error.message.contains("Nightly in Web Site"), "{error}");
        assert!(error.message.ends_with("use an id"), "{error}");
        assert!(!error.message.contains(&short_id(c)), "{error}");
        // Both parts match like names do.
        assert_eq!(resolve("muxel/Nightly", &all), Ok(a));
        assert_eq!(resolve(" WEB site / nightly ", &all), Ok(b));
        assert_eq!(resolve("muxel/docs", &all), Ok(c));
        assert!(resolve("muxel/missing", &all).is_err());
        assert!(resolve("other/Nightly", &all).is_err());
        // Two workflows alike in project and name still need an id.
        let twins = [
            reference(a, "Nightly", "muxel"),
            reference(b, "Nightly", "muxel"),
        ];
        let error = resolve("muxel/Nightly", &twins).unwrap_err();
        assert!(error.message.contains("more than one workflow"), "{error}");
        // A slash in the name or the project is no obstacle.
        let slashes = [
            reference(a, "fix/docs", "muxel"),
            reference(b, "Docs", "team/muxel"),
        ];
        assert_eq!(resolve("fix/docs", &slashes), Ok(a));
        assert_eq!(resolve("muxel/fix/docs", &slashes), Ok(a));
        assert_eq!(resolve("team/muxel/docs", &slashes), Ok(b));
    }

    fn workflow(name: &str) -> Workflow {
        let mut workflow = Workflow::new(name, id(0x77));
        workflow.id = id(0x1234_5678);
        workflow
    }

    fn view<'a>() -> EntryView<'a> {
        EntryView {
            project: "muxel",
            here: true,
            can_run: true,
            running: None,
            awaiting_head: false,
            paused: false,
            next_run: None,
        }
    }

    fn state(workflow: &Workflow, view: &EntryView) -> String {
        let file = WorkflowRunFile::new(workflow.id);
        list_entry(workflow, &file, view)["state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn a_workflows_state_is_the_first_of_these_that_holds() {
        let mut on = workflow("Nightly");
        on.enabled = true;
        let off = workflow("Nightly");
        assert!(!off.enabled);

        assert_eq!(state(&on, &view()), "idle");
        assert_eq!(state(&off, &view()), "off");
        let cannot = EntryView {
            can_run: false,
            ..view()
        };
        assert_eq!(state(&on, &cannot), "cannot_run");
        // Off is not a problem to fix.
        assert_eq!(state(&off, &cannot), "off");
        let paused = EntryView {
            paused: true,
            ..view()
        };
        assert_eq!(state(&on, &paused), "paused");
        assert_eq!(state(&off, &paused), "off");
        // Paused outranks cannot_run.
        let both = EntryView {
            paused: true,
            can_run: false,
            ..view()
        };
        assert_eq!(state(&on, &both), "paused");
        let waiting = EntryView {
            awaiting_head: true,
            paused: true,
            can_run: false,
            ..view()
        };
        assert_eq!(state(&on, &waiting), "starting");
        assert_eq!(state(&off, &waiting), "starting");
        // A run in flight outranks all of it.
        let running = EntryView {
            running: Some(Phase::Author),
            awaiting_head: true,
            paused: true,
            can_run: false,
            ..view()
        };
        assert_eq!(state(&on, &running), "running");
        assert_eq!(state(&off, &running), "running");
    }

    #[test]
    fn an_entry_names_the_workflow_and_where_it_stands() {
        let mut workflow = workflow("Nightly test fixer");
        workflow.enabled = true;
        let file = WorkflowRunFile::new(workflow.id);
        let entry = list_entry(&workflow, &file, &view());
        assert_eq!(entry["id"], "12345678");
        assert_eq!(entry["uuid"], workflow.id.to_string());
        assert_eq!(entry["name"], "Nightly test fixer");
        assert_eq!(entry["project"], "muxel");
        assert_eq!(entry["project_id"], short_id(workflow.project_id));
        assert_eq!(entry["here"], true);
        assert_eq!(entry["enabled"], true);
        assert_eq!(entry["can_run"], true);
        assert_eq!(entry["state"], "idle");
        assert_eq!(entry["phase"], Value::Null);
        assert_eq!(entry["next_run"], Value::Null);
        assert_eq!(entry["last"], Value::Null);

        let away = EntryView {
            project: "stored name",
            here: false,
            can_run: false,
            ..view()
        };
        let entry = list_entry(&workflow, &file, &away);
        assert_eq!(entry["project"], "stored name");
        assert_eq!(entry["here"], false);
        assert_eq!(entry["can_run"], false);
        assert_eq!(entry["state"], "cannot_run");
    }

    #[test]
    fn the_phase_shows_only_while_a_run_is_in_flight() {
        let workflow = workflow("Nightly");
        let file = WorkflowRunFile::new(workflow.id);
        let phase = |running| {
            let view = EntryView { running, ..view() };
            list_entry(&workflow, &file, &view)["phase"].clone()
        };
        assert_eq!(phase(None), Value::Null);
        assert_eq!(phase(Some(Phase::Author)), "author");
        assert_eq!(
            phase(Some(Phase::Review {
                step: 1,
                attempt: 2
            })),
            json!({ "review": { "step": 1, "attempt": 2 } })
        );
    }

    #[test]
    fn the_next_run_is_reported_in_milliseconds() {
        let workflow = workflow("Nightly");
        let file = WorkflowRunFile::new(workflow.id);
        let next = EntryView {
            next_run: Some(1_800_000_000),
            ..view()
        };
        let entry = list_entry(&workflow, &file, &next);
        assert_eq!(entry["next_run"], 1_800_000_000_000_u64);
    }

    /// A finished run, as the run file keeps it.
    fn record(n: u128, outcome: Value, finished: u64) -> RunRecord {
        serde_json::from_value(json!({
            "id": id(n),
            "trigger": "schedule",
            "started_at": finished - 60,
            "finished_at": finished,
            "outcome": outcome,
            "summary": format!("run {n}"),
            "steps": [{
                "kind": "author",
                "preset_name": "Claude",
                "started_at": finished - 50,
                "finished_at": finished - 10,
                "end": "settled",
            }],
        }))
        .unwrap()
    }

    #[test]
    fn the_last_run_is_the_newest_record() {
        let workflow = workflow("Nightly");
        let mut file = WorkflowRunFile::new(workflow.id);
        file.push_record(record(1, json!("passed"), 1_700_000_100));
        file.push_record(record(2, json!({ "failed": "prepare" }), 1_700_000_200));
        let entry = list_entry(&workflow, &file, &view());
        assert_eq!(
            entry["last"],
            json!({
                "run_id": id(2),
                "outcome": { "failed": "prepare" },
                "finished": 1_700_000_200_000_u64,
                "summary": "run 2",
            })
        );
    }

    fn snapshot() -> RunSnapshot {
        RunSnapshot {
            run_id: id(9),
            trigger: RunTrigger::Control,
            started_at: 1_700_000_000,
            heartbeat_at: 1_700_000_030,
            phase: Phase::Review {
                step: 0,
                attempt: 1,
            },
            base_sha: Some("abc".into()),
            worktree: None,
            panes: vec![id(0xaaaa_bbbb), id(0xcccc_dddd)],
            steps: vec![StepRecord {
                kind: StepKind::Author,
                preset_name: "Claude".into(),
                model: None,
                started_at: 1_700_000_001,
                finished_at: Some(1_700_000_020),
                end: Some(TurnEnd::Settled),
                verdict: None,
                command_name: String::new(),
                command_end: None,
                command_output: String::new(),
            }],
        }
    }

    fn no_names(_: Option<Uuid>) -> Option<String> {
        None
    }

    #[test]
    fn a_status_adds_the_steps_and_the_settings() {
        let claude = id(0xc1);
        let codex = id(0xc2);
        let mut workflow = workflow("Nightly");
        workflow.enabled = true;
        workflow.max_fix_rounds = 2;
        workflow.author.preset_id = Some(claude);
        workflow.author.model = Some("opus".into());
        workflow.reviews = vec![
            ReviewStep {
                id: id(0x51),
                name: "Security".into(),
                agent: crate::workflow::StepAgent {
                    preset_id: Some(codex),
                    effort: Some("high".into()),
                    ..Default::default()
                },
                prompt: "look".into(),
            },
            ReviewStep {
                id: id(0x52),
                name: "Style".into(),
                agent: crate::workflow::StepAgent {
                    preset_id: Some(id(0xc3)),
                    preset_name: Some("Grok".into()),
                    ..Default::default()
                },
                prompt: "look".into(),
            },
        ];
        let file = WorkflowRunFile::new(workflow.id);
        let names = |preset: Option<Uuid>| match preset {
            Some(preset) if preset == claude => Some("Claude".to_string()),
            Some(preset) if preset == codex => Some("Codex".to_string()),
            _ => None,
        };
        let status = status_value(&workflow, &file, &view(), &names, 5);
        assert_eq!(status["name"], "Nightly");
        assert_eq!(status["state"], "idle");
        assert_eq!(
            status["author"],
            json!({ "preset": "Claude", "model": "opus", "effort": null })
        );
        assert_eq!(
            status["reviews"],
            json!([
                { "name": "Security", "preset": "Codex", "model": null, "effort": "high" },
                // A preset that is not on this computer keeps the name it was saved with.
                { "name": "Style", "preset": "Grok", "model": null, "effort": null },
            ])
        );
        assert_eq!(status["max_fix_rounds"], 2);
        assert_eq!(status["isolation"], "worktree");
        assert_eq!(status["on_pass"], "nothing");
        assert_eq!(
            status["schedule"],
            serde_json::to_value(&workflow.schedule).unwrap()
        );
        assert_eq!(status["run"], Value::Null);
        assert_eq!(status["history"], json!([]));
        // Without a preset or a name there is nothing to show.
        let bare = status_value(&self::workflow("Bare"), &file, &view(), &no_names, 5);
        assert_eq!(bare["author"]["preset"], Value::Null);
        assert_eq!(bare["reviews"], json!([]));
    }

    #[test]
    fn a_status_shows_the_run_in_flight() {
        let mut workflow = workflow("Nightly");
        workflow.enabled = true;
        let mut file = WorkflowRunFile::new(workflow.id);
        file.in_flight = Some(snapshot());
        let running = EntryView {
            running: Some(Phase::Review {
                step: 0,
                attempt: 1,
            }),
            ..view()
        };
        let status = status_value(&workflow, &file, &running, &no_names, 5);
        assert_eq!(status["state"], "running");
        assert_eq!(
            status["phase"],
            json!({ "review": { "step": 0, "attempt": 1 } })
        );
        let run = &status["run"];
        assert_eq!(run["run_id"], id(9).to_string());
        assert_eq!(run["trigger"], "control");
        assert_eq!(run["started"], 1_700_000_000_000_u64);
        assert_eq!(
            run["phase"],
            json!({ "review": { "step": 0, "attempt": 1 } })
        );
        assert_eq!(
            run["panes"],
            json!([
                { "id": short_id(id(0xaaaa_bbbb)), "uuid": id(0xaaaa_bbbb).to_string() },
                { "id": short_id(id(0xcccc_dddd)), "uuid": id(0xcccc_dddd).to_string() },
            ])
        );
        let steps = run["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0]["kind"], "author");
        assert_eq!(steps[0]["preset_name"], "Claude");
        assert_eq!(steps[0]["started_at"], 1_700_000_001_000_u64);
        assert_eq!(steps[0]["finished_at"], 1_700_000_020_000_u64);
        assert_eq!(steps[0]["end"], "settled");
        // The run is not a finished one.
        assert_eq!(status["history"], json!([]));
        assert_eq!(status["last"], Value::Null);
    }

    #[test]
    fn a_status_lists_the_newest_runs_first_up_to_the_count() {
        let workflow = workflow("Nightly");
        let mut file = WorkflowRunFile::new(workflow.id);
        let outcomes = [
            json!("passed"),
            json!("changes_requested"),
            json!({ "failed": "prepare" }),
            json!("no_changes"),
        ];
        for (n, outcome) in outcomes.into_iter().enumerate() {
            let n = n as u128 + 1;
            file.push_record(record(n, outcome, 1_700_000_000 + 1000 * n as u64));
        }
        let ids = |runs: usize| -> Vec<Value> {
            status_value(&workflow, &file, &view(), &no_names, runs)["history"]
                .as_array()
                .unwrap()
                .iter()
                .map(|run| run["id"].clone())
                .collect()
        };
        let want = |ns: &[u128]| -> Vec<Value> { ns.iter().map(|n| json!(id(*n))).collect() };
        assert_eq!(ids(2), want(&[4, 3]));
        assert_eq!(ids(1), want(&[4]));
        assert_eq!(ids(4), want(&[4, 3, 2, 1]));
        assert_eq!(ids(50), want(&[4, 3, 2, 1]));
        assert_eq!(ids(0), want(&[]));

        // Each run reads as a run record does, with its times in milliseconds.
        let status = status_value(&workflow, &file, &view(), &no_names, 1);
        let newest = &status["history"][0];
        assert_eq!(newest["outcome"], "no_changes");
        assert_eq!(newest["trigger"], "schedule");
        assert_eq!(newest["summary"], "run 4");
        assert_eq!(newest["finished_at"], 1_700_004_000_000_u64);
        assert_eq!(newest["started_at"], 1_700_003_940_000_u64);
        assert_eq!(newest["steps"][0]["started_at"], 1_700_003_950_000_u64);
        assert_eq!(newest["steps"][0]["finished_at"], 1_700_003_990_000_u64);
        assert_eq!(newest["steps"][0]["preset_name"], "Claude");
        // The last run in the entry is that same one.
        assert_eq!(status["last"]["run_id"], newest["id"]);
        assert_eq!(status["last"]["finished"], newest["finished_at"]);
    }

    #[test]
    fn every_skip_reason_has_a_word() {
        for (reason, word) in [
            (SkipReason::Running, "already_running"),
            (SkipReason::Paused, "paused"),
            (SkipReason::DailyLimit, "daily_limit"),
            (SkipReason::Backlog, "backlog"),
            (SkipReason::Busy, "project_busy"),
            (SkipReason::Unchanged, "unchanged"),
        ] {
            assert_eq!(refusal_reason(reason), word);
        }
    }

    #[test]
    fn the_skill_explains_every_refusal_reason() {
        let text = skill("/usr/bin/muxel");
        for reason in [
            SkipReason::Running,
            SkipReason::Paused,
            SkipReason::DailyLimit,
            SkipReason::Backlog,
            SkipReason::Busy,
            SkipReason::Unchanged,
        ] {
            let word = format!("`{}`", refusal_reason(reason));
            assert!(text.contains(&word), "the skill doesn't explain {word}");
        }
        // The reasons the app gives of its own.
        for word in [
            "needs_allow",
            "project_not_open",
            "remote_project",
            "cannot_run",
            "not_running",
            "creation_disabled",
        ] {
            let word = format!("`{word}`");
            assert!(text.contains(&word), "the skill doesn't explain {word}");
        }
    }

    /// A command step that stops the run when it fails if `n` is even.
    fn command(n: u128, name: &str, text: &str, before: CommandSlot) -> CommandStep {
        CommandStep {
            id: id(n),
            name: name.into(),
            command: text.into(),
            before,
            timeout_minutes: 15,
            stop_on_failure: n.is_multiple_of(2),
        }
    }

    #[test]
    fn a_status_lists_the_commands_and_where_they_run() {
        let mut workflow = workflow("Nightly");
        let review = |n: u128, name: &str| ReviewStep {
            id: id(n),
            name: name.into(),
            agent: Default::default(),
            prompt: "look".into(),
        };
        workflow.reviews = vec![review(0x51, "Security"), review(0x52, "Style")];
        workflow.commands = vec![
            command(0xc1, "Run tests", "cargo test", CommandSlot::End),
            command(0xc2, "", "  npm ci\nnpm run build", CommandSlot::Author),
            command(
                0xc3,
                "Lint",
                "cargo clippy",
                CommandSlot::Review { id: id(0x52) },
            ),
            command(0xc4, "Orphan", "true", CommandSlot::Review { id: id(0x99) }),
        ];
        let file = WorkflowRunFile::new(workflow.id);
        let status = status_value(&workflow, &file, &view(), &no_names, 5);
        assert_eq!(
            status["commands"],
            json!([
                {
                    "id": short_id(id(0xc1)), "uuid": id(0xc1).to_string(),
                    "name": "Run tests", "before": "end",
                    "timeout_minutes": 15, "stop_on_failure": false,
                    "command": "cargo test",
                },
                {
                    "id": short_id(id(0xc2)), "uuid": id(0xc2).to_string(),
                    // No name: the first line of the command.
                    "name": "npm ci", "before": "author",
                    "timeout_minutes": 15, "stop_on_failure": true,
                    "command": "  npm ci\nnpm run build",
                },
                {
                    "id": short_id(id(0xc3)), "uuid": id(0xc3).to_string(),
                    "name": "Lint", "before": { "review": 1 },
                    "timeout_minutes": 15, "stop_on_failure": false,
                    "command": "cargo clippy",
                },
                {
                    "id": short_id(id(0xc4)), "uuid": id(0xc4).to_string(),
                    // A review this workflow does not have: it runs nowhere.
                    "name": "Orphan", "before": null,
                    "timeout_minutes": 15, "stop_on_failure": true,
                    "command": "true",
                },
            ])
        );
        // The list is in the order the commands are saved, not the order they run.
        // A workflow with none has an empty list, not a missing one.
        let bare = status_value(&self::workflow("Bare"), &file, &view(), &no_names, 5);
        assert_eq!(bare["commands"], json!([]));
    }

    #[test]
    fn a_command_that_runs_before_a_review_names_the_review_by_its_place() {
        let mut workflow = workflow("Nightly");
        workflow.reviews = vec![
            ReviewStep {
                id: id(0x51),
                name: String::new(),
                agent: Default::default(),
                prompt: "look".into(),
            },
            ReviewStep {
                id: id(0x52),
                name: String::new(),
                agent: Default::default(),
                prompt: "look".into(),
            },
        ];
        workflow.commands = vec![
            command(1, "first", "a", CommandSlot::Review { id: id(0x51) }),
            command(3, "second", "b", CommandSlot::Review { id: id(0x52) }),
        ];
        let file = WorkflowRunFile::new(workflow.id);
        let status = status_value(&workflow, &file, &view(), &no_names, 5);
        assert_eq!(status["commands"][0]["before"], json!({ "review": 0 }));
        assert_eq!(status["commands"][1]["before"], json!({ "review": 1 }));
    }

    #[test]
    fn a_status_shows_a_command_step_of_a_run_with_its_name_end_and_output() {
        let workflow = workflow("Nightly");
        let mut file = WorkflowRunFile::new(workflow.id);
        let mut snapshot = snapshot();
        snapshot.phase = Phase::Command(1);
        snapshot.steps.push(StepRecord {
            kind: StepKind::Command,
            preset_name: String::new(),
            model: None,
            started_at: 1_700_000_030,
            finished_at: Some(1_700_000_050),
            end: None,
            verdict: None,
            command_name: "Run tests".into(),
            command_end: Some(CommandEnd::Exited(101)),
            command_output: "1 failed".into(),
        });
        snapshot.steps.push(StepRecord {
            kind: StepKind::Command,
            preset_name: String::new(),
            model: None,
            started_at: 1_700_000_060,
            finished_at: None,
            end: None,
            verdict: None,
            command_name: "Lint".into(),
            command_end: None,
            command_output: String::new(),
        });
        file.in_flight = Some(snapshot);
        let running = EntryView {
            running: Some(Phase::Command(1)),
            ..view()
        };
        let status = status_value(&workflow, &file, &running, &no_names, 5);
        assert_eq!(status["phase"], json!({ "command": 1 }));
        assert_eq!(status["run"]["phase"], json!({ "command": 1 }));
        // And while git is asked what a command that ended the run left behind.
        let checking = EntryView {
            running: Some(Phase::CheckingFailedCommand(1)),
            ..view()
        };
        let checked = status_value(&workflow, &file, &checking, &no_names, 5);
        assert_eq!(checked["phase"], json!({ "checking_failed_command": 1 }));
        let steps = status["run"]["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["kind"], "author");
        assert!(steps[0].get("command_name").is_none());
        assert_eq!(steps[1]["kind"], "command");
        assert_eq!(steps[1]["command_name"], "Run tests");
        assert_eq!(steps[1]["command_end"], json!({ "exited": 101 }));
        assert_eq!(steps[1]["command_output"], "1 failed");
        assert_eq!(steps[1]["started_at"], 1_700_000_030_000_u64);
        assert_eq!(steps[1]["finished_at"], 1_700_000_050_000_u64);
        // One still running has no end and nothing printed yet.
        assert_eq!(steps[2]["command_name"], "Lint");
        assert!(steps[2].get("command_end").is_none());
        assert!(steps[2].get("finished_at").is_none());
        // The same in a finished run's record.
        let finished: RunRecord = serde_json::from_value(json!({
            "id": id(5),
            "outcome": { "failed": { "command": 0 } },
            "steps": [{
                "kind": "command", "started_at": 100, "finished_at": 130,
                "command_name": "Install", "command_end": "timed_out",
                "command_output": "downloading…",
            }],
        }))
        .unwrap();
        let mut file = WorkflowRunFile::new(workflow.id);
        file.push_record(finished);
        let status = status_value(&workflow, &file, &view(), &no_names, 5);
        let newest = &status["history"][0];
        assert_eq!(newest["outcome"], json!({ "failed": { "command": 0 } }));
        assert_eq!(newest["steps"][0]["command_end"], "timed_out");
        assert_eq!(newest["steps"][0]["command_name"], "Install");
        assert_eq!(newest["steps"][0]["command_output"], "downloading…");
        assert_eq!(newest["steps"][0]["started_at"], 100_000);
        assert_eq!(status["last"]["outcome"], newest["outcome"]);
    }
}
