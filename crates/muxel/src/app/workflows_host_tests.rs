//! The workflow engine's timers, run on an app that has a workspace open and no
//! workflows: they have nothing to do, and must do nothing.

use super::control_api::Answer;
use super::{MuxelApp, Project, SaveTarget};
use crate::theme;
use gpui::{Context, TestAppContext, WindowHandle};
use muxel_core::control::{Command, CreationPolicy, Error, ErrorCode, short_id};
use muxel_core::workflow::run::{DayCount, RunRecord, RunRequest, RunTrigger, WorkflowRunFile};
use muxel_core::workflow::{Trigger, Workflow, WorkflowSchedule};
use muxel_core::{AgentPreset, RemoteRef};
use serde_json::{Value, json};
use uuid::Uuid;

fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    with_app_started(|| {}, run);
}

/// [`with_app`], with `prepare` run first, once the test root is set: for what the
/// app should find when it starts, such as a `config.toml`.
pub(super) fn with_app_started(
    prepare: impl FnOnce(),
    run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>),
) {
    let root = std::env::temp_dir().join(format!("muxel-workflows-host-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap_or(root);
    let _storage = muxel_store::test_support::set_root(root.clone());
    prepare();
    let mut cx = TestAppContext::single();
    cx.skip_drawing();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    run(&mut cx, window);
    drop(cx);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_timers_do_nothing_for_an_app_with_no_workflows() {
    with_app(|cx, window| {
        window
            .update(cx, |app, window, cx| {
                let root = muxel_store::data_dir().unwrap().join("shape");
                std::fs::create_dir_all(&root).unwrap();
                let pid = app.workspace.add_project(Project::new("shape", &root));
                app.workspace.active_project = Some(pid);
                // A workspace is open, which the timers wait for.
                app.current_workspace = Some(Uuid::new_v4());
                assert!(app.workflows.is_empty());
                assert!(app.workflow_engine.is_some());
                let panes = (
                    app.workspace.instances.len(),
                    app.terminals.len(),
                    app.control_turns.len(),
                    app.notifications.len(),
                );

                // Twice each, so the second pass sees whatever the first left.
                for _ in 0..2 {
                    app.tick_workflows(window, cx);
                    app.observe_workflows(window, cx);
                }

                let engine = app
                    .workflow_engine
                    .as_ref()
                    .expect("the engine is put back");
                assert_eq!(engine.running().count(), 0);
                assert!(app.workflow_inbox.is_empty());
                assert_eq!(
                    panes,
                    (
                        app.workspace.instances.len(),
                        app.terminals.len(),
                        app.control_turns.len(),
                        app.notifications.len(),
                    ),
                    "no pane was opened, closed or announced"
                );
                assert_eq!(app.workspace.active_project, Some(pid));
            })
            .unwrap();
    });
}

// --- `muxel ctl workflow` ---------------------------------------------------

/// Answer a `muxel ctl workflow` command through the app's control entry point.
fn ask(app: &mut MuxelApp, command: Command, cx: &mut Context<MuxelApp>) -> Result<Value, Error> {
    match app.control_command(command, None, None, cx) {
        Answer::Now(reply) => reply,
        _ => panic!("a workflow command is answered at once"),
    }
}

/// Open a project, with outside control on and outside creation at `policy`, and
/// save one workflow on it that could run. Its preset only names `claude`: these
/// tests never run the app's tick, so nothing is launched.
fn set_up(app: &mut MuxelApp, policy: CreationPolicy) -> Workflow {
    let root = muxel_store::data_dir().unwrap().join("shape");
    std::fs::create_dir_all(&root).unwrap();
    let pid = app.workspace.add_project(Project::new("shape", &root));
    app.workspace.active_project = Some(pid);
    app.current_workspace = Some(Uuid::new_v4());
    app.settings.control_enabled = true;
    app.settings.control_allow_new = policy;
    // As settings that were loaded, which the files written below stand for too.
    app.settings.defaults_since = 0;
    let preset = AgentPreset::claude();
    let mut workflow = Workflow::new("Nightly test fixer", pid);
    workflow.prompt = "Fix the flaky test.".into();
    workflow.author.preset_id = Some(preset.id);
    app.presets = vec![preset];
    app.workflows = vec![workflow.clone()];
    workflow
}

fn queued(app: &MuxelApp) -> Vec<RunRequest> {
    let engine = app.workflow_engine.as_ref().expect("an engine");
    engine
        .store()
        .pending_requests()
        .into_iter()
        .map(|(_, request)| request)
        .collect()
}

mod restart_workflows {
    use super::*;
    use crate::app::UpdateState;
    use crate::app::workflows_host::WorkflowResult;
    use crate::update::RelaunchPlan;
    use crate::workflow_engine::{Delivery, RunWorkspace, Ticket};
    use muxel_core::workflow::Isolation;
    use muxel_core::workflow::run::{InterruptReason, RunOutcome};

    fn workflow(app: &mut MuxelApp) -> Workflow {
        let mut workflow = set_up(app, CreationPolicy::Allow);
        workflow.isolation = Isolation::InPlace;
        let dir = &app
            .workspace
            .project(workflow.project_id)
            .unwrap()
            .root_path;
        app.presets[0].program = Some(dir.join("claude").to_string_lossy().into_owned());
        app.workflows = vec![workflow.clone()];
        workflow
    }

    // Deliver the result at a precise point between GUI actions, as the
    // background git worker does. Only the observer can apply it.
    fn ready(app: &mut MuxelApp, workflow: &Workflow) {
        let run = app
            .workflow_engine
            .as_ref()
            .unwrap()
            .active(workflow.id)
            .unwrap()
            .run_id();
        let dir = app
            .workspace
            .project(workflow.project_id)
            .unwrap()
            .root_path
            .clone();
        app.workflow_inbox.push(WorkflowResult::Delivery {
            ticket: Ticket {
                workflow: workflow.id,
                run,
            },
            delivery: Delivery::Prepared(Ok(RunWorkspace {
                dir,
                base_sha: "1234567".into(),
                worktree: None,
            })),
        });
    }

    /// A workflow whose first step is a command, so it starts with no pane.
    fn starts_with_a_command(app: &mut MuxelApp) -> Workflow {
        let mut workflow = workflow(app);
        workflow.commands.push(editor_tests::command(
            "Check",
            "echo ready",
            muxel_core::workflow::CommandSlot::Author,
        ));
        app.workflows = vec![workflow.clone()];
        workflow
    }

    /// Quitting kills that command. Deleting the open workspace in the picker
    /// leaves it running with no workspace open.
    #[test]
    fn quitting_from_the_picker_asks_while_a_workflow_runs_with_no_pane() {
        with_app(|cx, main| {
            main.update(cx, |app, window, cx| {
                let workflow = starts_with_a_command(app);
                app.run_workflow_now(workflow.id, window, cx);
                ready(app, &workflow);
                app.observe_workflows(window, cx);
                assert!(app.workspace.instances.is_empty());
                app.show_terms = false;
                app.show_workspace_selector = true;
                app.current_workspace = None;
                app.request_quit(cx);
                assert!(!app.confirm_quit, "it quit without asking");
                assert!(app.main_draws_quit());
            })
            .unwrap();
        });
    }

    #[test]
    fn restart_names_the_running_workflow_before_it_has_a_pane() {
        with_app(|cx, main| {
            main.update(cx, |app, window, cx| {
                let workflow = starts_with_a_command(app);
                assert!(app.restart_question_rows(cx).is_empty());
                app.run_workflow_now(workflow.id, window, cx);
                ready(app, &workflow);
                app.observe_workflows(window, cx);
                assert_eq!(
                    app.workflow_engine
                        .as_ref()
                        .unwrap()
                        .active(workflow.id)
                        .unwrap()
                        .phase(),
                    muxel_core::workflow::run::Phase::Command(0)
                );
                assert!(app.workspace.instances.is_empty());
                assert_eq!(
                    app.restart_question_rows(cx),
                    ["Running workflow: Nightly test fixer"]
                );
            })
            .unwrap();
        });
    }

    #[test]
    fn restart_of_a_quiet_workspace_holds_manual_and_queued_workflow_starts() {
        with_app(|cx, main| {
            main.update(cx, |app, window, cx| {
                let workflow = workflow(app);
                ask(app, run(&workflow.name), cx).unwrap();
                assert_eq!(queued(app).len(), 1);
                app.update_state = UpdateState::Ready {
                    plan: RelaunchPlan::Executable(
                        muxel_store::data_dir().unwrap().join("missing replacement"),
                    ),
                    error: None,
                };
                app.apply_update_restart(cx);
                assert!(app.restart_preparing);
                assert!(!app.show_quit_confirm);
                app.run_workflow_now(workflow.id, window, cx);
                app.tick_workflows(window, cx);
                app.observe_workflows(window, cx);
                assert!(
                    !app.workflow_engine
                        .as_ref()
                        .unwrap()
                        .is_running(workflow.id)
                );
                assert_eq!(queued(app).len(), 1);
            })
            .unwrap();
        });
    }

    #[test]
    fn restart_holds_the_next_step_until_a_failed_relaunch_resumes_the_run() {
        with_app(|cx, main| {
            main.update(cx, |app, window, cx| {
                let workflow = workflow(app);
                app.run_workflow_now(workflow.id, window, cx);
                app.update_state = UpdateState::Ready {
                    plan: RelaunchPlan::Executable(
                        muxel_store::data_dir().unwrap().join("missing replacement"),
                    ),
                    error: None,
                };
                app.begin_pending_restart(cx);
                ready(app, &workflow);
                app.observe_workflows(window, cx);
                assert!(
                    app.workspace.instances.is_empty(),
                    "preparation placed a pane during Restart"
                );
                assert!(app.control_turns.is_empty());
                assert_eq!(app.workflow_inbox.len(), 1);
            })
            .unwrap();
            cx.run_until_parked();
            main.update(cx, |app, window, cx| {
                assert!(
                    matches!(&app.update_state, UpdateState::Ready { error: Some(message), .. }
                    if message.contains("Deferred workflow step: Nightly test fixer"))
                );
                app.observe_workflows(window, cx);
                assert_eq!(app.workspace.instances.len(), 1, "the held step resumed");
                assert_eq!(app.control_turns.len(), 1);
            })
            .unwrap();
        });
    }

    #[test]
    fn quit_and_successful_restart_save_no_pane_for_a_deferred_workflow_step() {
        for restart in [false, true] {
            with_app(|cx, main| {
                let workflow = main
                    .update(cx, |app, window, cx| {
                        let workflow = workflow(app);
                        app.run_workflow_now(workflow.id, window, cx);
                        if restart {
                            #[cfg(windows)]
                            let program =
                                std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                                    .join("System32/where.exe");
                            #[cfg(not(windows))]
                            let program = std::path::PathBuf::from("/usr/bin/true");
                            app.update_state = UpdateState::Ready {
                                plan: RelaunchPlan::Executable(program),
                                error: None,
                            };
                            app.apply_update_restart(cx);
                            app.confirm_quit_dialog(cx);
                            ready(app, &workflow);
                            app.observe_workflows(window, cx);
                        } else {
                            ready(app, &workflow);
                            app.open_quit_dialog(cx);
                            assert!(app.quit_pending_input_rows(cx).is_empty());
                            app.confirm_quit_dialog(cx);
                        }
                        workflow
                    })
                    .unwrap();
                cx.run_until_parked();
                main.read_with(cx, |app, _| {
                    assert!(app.confirm_quit);
                    assert_eq!(app.restart_committed, restart);
                    let file = app
                        .workflow_engine
                        .as_ref()
                        .unwrap()
                        .store()
                        .load_runs(workflow.id);
                    assert_eq!(
                        file.last_run().unwrap().outcome,
                        RunOutcome::Interrupted(InterruptReason::Quit)
                    );
                    let path =
                        muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                    let saved = muxel_store::load_workspace_from(&path).unwrap();
                    assert!(saved.instances.is_empty());
                    assert!(saved.project(workflow.project_id).unwrap().layout.is_none());
                })
                .unwrap();
            });
        }
    }
}

fn save_runs(app: &MuxelApp, file: &WorkflowRunFile) {
    let engine = app.workflow_engine.as_ref().expect("an engine");
    engine.store().save_runs(file).unwrap();
}

fn run(workflow: &str) -> Command {
    Command::WorkflowRun {
        workflow: workflow.into(),
    }
}

fn enable(workflow: &str, enabled: bool) -> Command {
    Command::WorkflowEnable {
        workflow: workflow.into(),
        enabled,
    }
}

/// A finished run as the run file keeps it.
fn finished(summary: &str, finished_at: u64) -> RunRecord {
    serde_json::from_value(json!({
        "id": Uuid::new_v4(),
        "finished_at": finished_at,
        "outcome": "passed",
        "summary": summary,
    }))
    .unwrap()
}

#[test]
fn list_shows_every_saved_workflow_in_order() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let first = set_up(app, CreationPolicy::Allow);
                // One whose project is not open here keeps the name it stored.
                let mut away = Workflow::new("Away", Uuid::new_v4());
                away.project_name = "elsewhere".into();
                away.enabled = true;
                app.workflows.push(away.clone());

                let reply = ask(app, Command::WorkflowList, cx).unwrap();
                assert_eq!(reply["paused"], false);
                let entries = reply["workflows"].as_array().unwrap();
                assert_eq!(entries.len(), 2);
                let entry = &entries[0];
                assert_eq!(entry["id"], short_id(first.id));
                assert_eq!(entry["uuid"], first.id.to_string());
                assert_eq!(entry["name"], "Nightly test fixer");
                assert_eq!(entry["project"], "shape");
                assert_eq!(entry["here"], true);
                assert_eq!(entry["enabled"], false);
                assert_eq!(entry["can_run"], true);
                assert_eq!(entry["state"], "off");
                assert_eq!(entry["phase"], Value::Null);
                assert_eq!(entry["next_run"], Value::Null);
                assert_eq!(entry["last"], Value::Null);
                let entry = &entries[1];
                assert_eq!(entry["name"], "Away");
                assert_eq!(entry["project"], "elsewhere");
                assert_eq!(entry["here"], false);
                assert_eq!(entry["can_run"], false);
                assert_eq!(entry["state"], "cannot_run");
                assert_eq!(entry["next_run"], Value::Null);
            })
            .unwrap();
    });
}

#[test]
fn list_gives_the_next_run_of_an_armed_workflow_in_milliseconds() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let mut workflow = set_up(app, CreationPolicy::Allow);
                workflow.enabled = true;
                workflow.schedule = WorkflowSchedule {
                    trigger: Trigger::EveryHours { hours: 2 },
                    ..WorkflowSchedule::default()
                };
                app.workflows = vec![workflow.clone()];
                let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
                let mut file = WorkflowRunFile::new(workflow.id);
                file.arm(now - 3600);
                file.push_record(finished("Looks good.", now - 1800));
                save_runs(app, &file);

                let reply = ask(app, Command::WorkflowList, cx).unwrap();
                let entry = &reply["workflows"][0];
                assert_eq!(entry["state"], "idle");
                let next = entry["next_run"].as_u64().expect("an armed schedule");
                let expected = (now + 3600) * 1000;
                assert!(next.abs_diff(expected) <= 5_000, "{next} vs {expected}");
                assert_eq!(entry["last"]["outcome"], "passed");
                assert_eq!(entry["last"]["summary"], "Looks good.");
                assert_eq!(entry["last"]["finished"], (now - 1800) * 1000);
            })
            .unwrap();
    });
}

#[test]
fn status_reports_one_workflow_and_its_newest_runs() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let workflow = set_up(app, CreationPolicy::Allow);
                let mut file = WorkflowRunFile::new(workflow.id);
                for n in 1..=7u64 {
                    file.push_record(finished(&format!("run {n}"), 1_700_000_000 + n));
                }
                save_runs(app, &file);
                let status = |app: &mut MuxelApp, name: &str, runs, cx: &mut Context<_>| {
                    let command = Command::WorkflowStatus {
                        workflow: name.into(),
                        runs,
                    };
                    ask(app, command, cx)
                };

                let reply = status(app, "shape/NIGHTLY test fixer", None, cx).unwrap();
                let status_of = &reply["workflow"];
                assert_eq!(status_of["name"], "Nightly test fixer");
                assert_eq!(status_of["author"]["preset"], app.presets[0].name);
                assert_eq!(status_of["run"], Value::Null);
                // Five runs by default, the newest first.
                let history = status_of["history"].as_array().unwrap();
                assert_eq!(history.len(), 5);
                assert_eq!(history[0]["summary"], "run 7");
                assert_eq!(history[4]["summary"], "run 3");
                assert_eq!(history[0]["finished_at"], 1_700_000_007_000_u64);
                for (runs, count) in [(1, 1), (2, 2), (50, 7)] {
                    let reply = status(app, &short_id(workflow.id), Some(runs), cx).unwrap();
                    assert_eq!(
                        reply["workflow"]["history"].as_array().unwrap().len(),
                        count
                    );
                }
                let error = status(app, "Nowhere", None, cx).unwrap_err();
                assert!(error.message.contains("no workflow matches"), "{error}");
            })
            .unwrap();
    });
}

#[test]
fn run_needs_outside_creation_set_to_allow() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let workflow = set_up(app, CreationPolicy::Ask);
                let error = ask(app, run("nightly TEST fixer"), cx).unwrap_err();
                assert_eq!(error.reason.as_deref(), Some("needs_allow"));
                assert_eq!(error.code, None);
                app.settings.control_allow_new = CreationPolicy::Off;
                let error = ask(app, run("nightly TEST fixer"), cx).unwrap_err();
                assert_eq!(error.code, Some(ErrorCode::CreationDisabled));
                assert!(queued(app).is_empty());
                assert_eq!(app.workflows, vec![workflow]);
            })
            .unwrap();
    });
}

#[test]
fn run_is_refused_for_a_project_that_is_not_open_or_cannot_run() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let first = set_up(app, CreationPolicy::Allow);
                let reason = |app: &mut MuxelApp, name: &str, cx: &mut Context<_>| {
                    let error = ask(app, run(name), cx).unwrap_err();
                    (error.reason.clone().unwrap_or_default(), error.message)
                };

                // Its project is open in no window here.
                let mut away = Workflow::new("Away", Uuid::new_v4());
                away.prompt = first.prompt.clone();
                away.author = first.author.clone();
                app.workflows.push(away);
                assert_eq!(reason(app, "Away", cx).0, "project_not_open");

                // A remote project has no folder to work in.
                let mut far = Project::new("far", "/srv/far");
                far.remote = Some(RemoteRef {
                    host_id: Uuid::new_v4(),
                    remote_root: "/srv/far".into(),
                });
                let far = app.workspace.add_project(far);
                let mut remote = Workflow::new("Remote", far);
                remote.prompt = first.prompt.clone();
                remote.author = first.author.clone();
                app.workflows.push(remote);
                assert_eq!(reason(app, "Remote", cx).0, "remote_project");

                // The problems are named.
                let mut broken = Workflow::new("Broken", first.project_id);
                broken.author = first.author.clone();
                app.workflows.push(broken);
                let (code, message) = reason(app, "Broken", cx);
                assert_eq!(code, "cannot_run");
                assert!(message.contains("NoPrompt"), "{message}");
                assert!(queued(app).is_empty());
            })
            .unwrap();
    });
}

#[test]
fn run_respects_pause_the_daily_limit_and_a_backlog() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let mut workflow = set_up(app, CreationPolicy::Allow);
                workflow.max_runs_per_day = 1;
                app.workflows = vec![workflow.clone()];
                let clock = super::workflows_host::now_at(&chrono::Local::now()).clock;
                let mut file = WorkflowRunFile::new(workflow.id);
                file.day = Some(DayCount {
                    day: WorkflowRunFile::local_day(clock),
                    runs: 1,
                });
                save_runs(app, &file);
                let reason = |app: &mut MuxelApp, cx: &mut Context<_>| {
                    ask(app, run("Nightly test fixer"), cx)
                        .unwrap_err()
                        .reason
                        .unwrap_or_default()
                };
                assert_eq!(reason(app, cx), "daily_limit");

                // Too many worktrees left from earlier runs.
                app.workflows[0].max_runs_per_day = 0;
                let mut file = WorkflowRunFile::new(workflow.id);
                for _ in 0..5 {
                    let mut record = finished("kept", 1_700_000_000);
                    record.worktree = Some(
                        serde_json::from_value(json!({
                            "id": Uuid::new_v4(),
                            "path": "kept/worktree",
                            "branch": "muxel/kept",
                        }))
                        .unwrap(),
                    );
                    file.push_record(record);
                }
                save_runs(app, &file);
                app.workflow_engine
                    .as_mut()
                    .unwrap()
                    .forget_file(workflow.id);
                assert_eq!(reason(app, cx), "backlog");
                assert!(queued(app).is_empty());
            })
            .unwrap();
    });
}

#[test]
fn run_queues_a_request_for_the_tick_to_answer() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let workflow = set_up(app, CreationPolicy::Allow);
                let panes = (app.workspace.instances.len(), app.terminals.len());
                let id = short_id(workflow.id);

                for name in [
                    id.as_str(),
                    "nightly test fixer",
                    "shape/Nightly test fixer",
                ] {
                    let reply = ask(app, run(name), cx).unwrap();
                    assert_eq!(reply["queued"], true);
                    assert_eq!(
                        reply["workflow"],
                        json!({ "id": id, "uuid": workflow.id, "name": "Nightly test fixer" })
                    );
                    assert_eq!(reply["next"], format!("muxel ctl workflow status {id}"));
                }
                let request = RunRequest::Run {
                    workflow: workflow.id,
                    trigger: RunTrigger::Control,
                };
                assert_eq!(queued(app), vec![request; 3]);

                // Nothing started: that is the tick's work.
                let engine = app.workflow_engine.as_ref().unwrap();
                assert_eq!(engine.running().count(), 0);
                assert!(!engine.awaiting_head(workflow.id));
                assert_eq!(panes, (app.workspace.instances.len(), app.terminals.len()));
            })
            .unwrap();
    });
}

#[test]
fn stop_queues_only_for_a_run_in_flight() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                set_up(app, CreationPolicy::Allow);
                let stop = Command::WorkflowStop {
                    workflow: "Nightly test fixer".into(),
                };
                let error = ask(app, stop, cx).unwrap_err();
                assert_eq!(error.reason.as_deref(), Some("not_running"));
                assert!(queued(app).is_empty());
            })
            .unwrap();
    });
}

#[test]
fn enable_saves_only_the_workflows_into_config_toml() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let workflow = set_up(app, CreationPolicy::Allow);
                let path = muxel_store::settings_path().unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let saved = |path: &std::path::Path| {
                    muxel_store::try_load_settings_from(path)
                        .unwrap()
                        .expect("a settings file")
                };

                // No file yet: one is made.
                let _ = std::fs::remove_file(&path);
                let reply = ask(app, enable("Nightly test fixer", true), cx).unwrap();
                assert_eq!(reply["id"], short_id(workflow.id));
                assert_eq!(reply["enabled"], true);
                assert_eq!(reply["state"], "idle");
                assert!(app.workflows[0].enabled);
                assert!(saved(&path).workflows[0].enabled);

                // A setting another window changed since this one loaded survives.
                std::fs::write(
                    &path,
                    "cursor_shape = \"underline\"\nminimize_to_tray = true\n",
                )
                .unwrap();
                app.settings.cursor_shape = "bar".into();
                let reply = ask(app, enable("Nightly test fixer", false), cx).unwrap();
                assert_eq!(reply["enabled"], false);
                assert_eq!(reply["state"], "off");
                let on_disk = saved(&path);
                assert_eq!(on_disk.workflows.len(), 1);
                assert_eq!(on_disk.workflows[0].id, workflow.id);
                assert!(!on_disk.workflows[0].enabled);
                assert_eq!(on_disk.cursor_shape, "underline");
                assert!(on_disk.minimize_to_tray);
                ask(app, enable("Nightly test fixer", true), cx).unwrap();
                let on_disk = saved(&path);
                assert!(on_disk.workflows[0].enabled);
                assert_eq!(on_disk.cursor_shape, "underline");
            })
            .unwrap();
    });
}

#[test]
fn enable_never_overwrites_a_settings_file_it_cannot_read() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                set_up(app, CreationPolicy::Allow);
                let path = muxel_store::settings_path().unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                for unreadable in ["workflows = [", "  \n"] {
                    std::fs::write(&path, unreadable).unwrap();
                    app.save_errors.clear();
                    // The change is made here, and the failure is reported.
                    ask(app, enable("Nightly test fixer", true), cx).unwrap();
                    assert!(app.workflows[0].enabled);
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), unreadable);
                    assert!(app.save_errors.contains_key(&SaveTarget::Settings));
                    app.workflows[0].enabled = false;
                }
            })
            .unwrap();
    });
}

#[test]
fn enable_and_resume_need_allow_but_disable_and_pause_do_not() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                set_up(app, CreationPolicy::Ask);
                let error = ask(app, enable("Nightly test fixer", true), cx).unwrap_err();
                assert_eq!(error.reason.as_deref(), Some("needs_allow"));
                assert!(!app.workflows[0].enabled);

                let pause = |paused| Command::WorkflowPause { paused };
                assert_eq!(
                    ask(app, pause(true), cx).unwrap(),
                    json!({ "paused": true })
                );
                let error = ask(app, pause(false), cx).unwrap_err();
                assert_eq!(error.reason.as_deref(), Some("needs_allow"));
                assert!(app.workflow_engine.as_ref().unwrap().paused());
                app.settings.control_allow_new = CreationPolicy::Off;
                let error = ask(app, pause(false), cx).unwrap_err();
                assert_eq!(error.code, Some(ErrorCode::CreationDisabled));
                assert!(app.workflow_engine.as_ref().unwrap().store().paused());

                // Switching off is always allowed.
                app.workflows[0].enabled = true;
                let reply = ask(app, enable("Nightly test fixer", false), cx).unwrap();
                assert_eq!(reply["enabled"], false);
            })
            .unwrap();
    });
}

#[test]
fn pause_is_listed_and_holds_back_runs_until_resumed() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                let workflow = set_up(app, CreationPolicy::Allow);
                app.workflows[0].enabled = true;
                let state = |app: &mut MuxelApp, cx: &mut Context<_>| {
                    let reply = ask(app, Command::WorkflowList, cx).unwrap();
                    (
                        reply["paused"].as_bool().unwrap(),
                        reply["workflows"][0]["state"].as_str().unwrap().to_string(),
                    )
                };
                assert_eq!(state(app, cx), (false, "idle".to_string()));

                let paused = ask(app, Command::WorkflowPause { paused: true }, cx).unwrap();
                assert_eq!(paused, json!({ "paused": true }));
                assert!(app.workflow_engine.as_ref().unwrap().store().paused());
                assert_eq!(state(app, cx), (true, "paused".to_string()));
                let error = ask(app, run("Nightly test fixer"), cx).unwrap_err();
                assert_eq!(error.reason.as_deref(), Some("paused"));
                assert!(queued(app).is_empty());

                let resumed = ask(app, Command::WorkflowPause { paused: false }, cx).unwrap();
                assert_eq!(resumed, json!({ "paused": false }));
                assert!(!app.workflow_engine.as_ref().unwrap().store().paused());
                assert_eq!(state(app, cx), (false, "idle".to_string()));
                ask(app, run("Nightly test fixer"), cx).unwrap();
                assert_eq!(queued(app).len(), 1);
                assert_eq!(queued(app)[0].workflow(), workflow.id);
            })
            .unwrap();
    });
}

#[test]
fn the_commands_need_outside_control_and_a_data_folder() {
    with_app(|cx, window| {
        window
            .update(cx, |app, _, cx| {
                set_up(app, CreationPolicy::Allow);
                let every = || {
                    [
                        Command::WorkflowList,
                        Command::WorkflowStatus {
                            workflow: "Nightly test fixer".into(),
                            runs: None,
                        },
                        run("Nightly test fixer"),
                        Command::WorkflowStop {
                            workflow: "Nightly test fixer".into(),
                        },
                        enable("Nightly test fixer", true),
                        Command::WorkflowPause { paused: true },
                    ]
                };
                app.settings.control_enabled = false;
                for command in every() {
                    assert!(command.is_workflow());
                    let error = ask(app, command, cx).unwrap_err();
                    assert_eq!(error.code, Some(ErrorCode::ControlDisabled));
                }
                assert!(!app.workflows[0].enabled);
                assert!(queued(app).is_empty());

                app.settings.control_enabled = true;
                app.workflow_engine = None;
                for command in every() {
                    let error = ask(app, command, cx).unwrap_err();
                    assert!(error.message.contains("unavailable"), "{error}");
                }
                assert!(!app.workflows[0].enabled);
            })
            .unwrap();
    });
}

// --- Settings → Workflows ---------------------------------------------------

mod editor_tests {
    use super::{save_runs, set_up, with_app};
    use gpui::{Context, Window};
    use muxel_core::AgentPreset;
    use muxel_core::control::CreationPolicy;
    use muxel_core::workflow::run::WorkflowRunFile;
    use muxel_core::workflow::{
        CommandSlot, CommandStep, DEFAULT_COMMAND_TIMEOUT_MINUTES, MAX_COMMANDS, PipelineItem,
        ReviewStep, Workflow,
    };
    use uuid::Uuid;

    use crate::app::workflows_labels::template_label;
    use crate::app::workflows_settings::Repeat;
    use crate::app::{MuxelApp, NotifKind};
    use muxel_core::workflow::templates::WorkflowTemplate;

    /// The workflows `config.toml` holds, if it is there.
    pub(super) fn on_disk() -> Vec<Workflow> {
        let path = muxel_store::settings_path().unwrap();
        muxel_store::try_load_settings_from(&path)
            .ok()
            .flatten()
            .map(|settings| settings.workflows)
            .unwrap_or_default()
    }

    /// Type `text` into a step input.
    pub(super) fn type_into(
        input: &gpui::Entity<gpui_component::input::InputState>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<MuxelApp>,
    ) {
        input.update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx)
        });
    }

    pub(super) fn shown(
        input: &gpui::Entity<gpui_component::input::InputState>,
        cx: &Context<MuxelApp>,
    ) -> String {
        input.read(cx).value().to_string()
    }

    #[test]
    fn a_new_workflow_is_added_switched_off_and_selected() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.current_preset = 0;
                    app.add_workflow(window, cx);

                    assert_eq!(app.workflows.len(), 2);
                    assert_eq!(app.workflows[0], first);
                    let added = app.workflows[1].clone();
                    assert!(!added.enabled);
                    assert_ne!(added.id, first.id);
                    assert!(!added.name.is_empty());
                    assert_eq!(added.project_id, first.project_id);
                    assert_eq!(added.project_name, "shape");
                    // The toolbar's agent, which can run a workflow, is the author.
                    assert_eq!(added.author.preset_id, first.author.preset_id);
                    assert_eq!(app.settings_ui.selected_workflow, Some(added.id));
                    assert_eq!(
                        app.settings_ui.wf_draft.as_ref().map(|draft| draft.id),
                        Some(added.id)
                    );
                    assert_eq!(app.settings_ui.wf_step, 0);
                    assert_eq!(on_disk().len(), 2);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_toolbar_agent_that_cannot_run_a_workflow_is_not_the_author() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    app.presets = vec![AgentPreset::shell()];
                    app.current_preset = 0;
                    app.add_workflow(window, cx);
                    assert_eq!(app.workflows.len(), 2);
                    assert_eq!(app.workflows[1].author.preset_id, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn nothing_is_added_without_an_active_project() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.workspace.active_project = None;
                    app.add_workflow(window, cx);
                    assert_eq!(app.workflows, [first]);
                    assert_eq!(app.settings_ui.selected_workflow, None);
                    assert!(on_disk().is_empty());
                })
                .unwrap();
        });
    }

    #[test]
    fn every_template_is_added_switched_off_and_ready_to_turn_on() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.current_preset = 0;
                    let agent = first.author.preset_id;
                    assert!(agent.is_some());
                    for (index, template) in WorkflowTemplate::ALL.into_iter().enumerate() {
                        app.add_workflow_from_template(template, window, cx);

                        assert_eq!(app.workflows.len(), index + 2);
                        let added = app.workflows.last().expect("a workflow").clone();
                        assert_eq!(added.name, template_label(template));
                        assert!(!added.enabled);
                        assert_eq!(added.project_id, first.project_id);
                        assert_eq!(added.project_name, "shape");
                        assert!(
                            added.validate(&app.presets, &app.workflows).is_empty(),
                            "{template:?} is not ready to run"
                        );
                        // The toolbar's agent writes it and, as the one review, checks it.
                        assert_eq!(added.author.preset_id, agent);
                        assert_eq!(added.reviews.len(), 1);
                        assert_eq!(added.reviews[0].agent.preset_id, agent);
                        assert!(!added.reviews[0].name.trim().is_empty());
                        // Settings is open on it.
                        assert!(app.show_settings);
                        assert_eq!(app.settings_ui.selected_workflow, Some(added.id));
                        assert_eq!(
                            app.settings_ui.wf_draft.as_ref().map(|draft| draft.id),
                            Some(added.id)
                        );
                        // And it is in `config.toml`.
                        assert_eq!(on_disk(), app.workflows);
                    }
                    assert_eq!(app.workflows[0], first);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_template_has_no_agent_when_the_toolbar_agent_cannot_run_a_workflow() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    app.presets = vec![AgentPreset::shell()];
                    app.current_preset = 0;
                    app.add_workflow_from_template(WorkflowTemplate::SecuritySweep, window, cx);
                    assert_eq!(app.workflows.len(), 2);
                    let added = &app.workflows[1];
                    assert_eq!(added.author.preset_id, None);
                    assert_eq!(added.reviews[0].agent.preset_id, None);
                    assert!(!added.enabled);
                })
                .unwrap();
        });
    }

    /// Presets in saved order: one that cannot run a workflow step, then Codex,
    /// then Claude.
    fn shell_codex_claude(app: &mut MuxelApp) -> (AgentPreset, AgentPreset) {
        let (codex, claude) = (AgentPreset::codex(), AgentPreset::claude());
        app.presets = vec![AgentPreset::shell(), codex.clone(), claude.clone()];
        (codex, claude)
    }

    #[test]
    fn a_new_workflow_starts_on_the_toolbar_agent_else_the_first_agent_that_can_run_one() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    let (codex, claude) = shell_codex_claude(app);

                    // The toolbar's agent can run one: it is the author, though it is
                    // not the first that can.
                    app.current_preset = 2;
                    app.add_workflow(window, cx);
                    assert_eq!(app.workflows[1].author.preset_id, Some(claude.id));

                    // It cannot: the first that can, in the saved order.
                    app.current_preset = 0;
                    app.add_workflow(window, cx);
                    assert_eq!(app.workflows[2].author.preset_id, Some(codex.id));

                    // Nothing is chosen on the toolbar: the same.
                    app.current_preset = 9;
                    app.add_workflow(window, cx);
                    assert_eq!(app.workflows[3].author.preset_id, Some(codex.id));
                })
                .unwrap();
        });
    }

    #[test]
    fn a_template_has_the_toolbar_agent_or_else_the_first_that_can_for_both_its_steps() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    let (codex, claude) = shell_codex_claude(app);

                    // The toolbar's agent can run one: it writes and reviews.
                    app.current_preset = 2;
                    app.add_workflow_from_template(WorkflowTemplate::SecuritySweep, window, cx);
                    let added = app.workflows[1].clone();
                    assert_eq!(added.author.preset_id, Some(claude.id));
                    assert_eq!(added.reviews[0].agent.preset_id, Some(claude.id));

                    // It cannot: the first that can writes, and reviews its own work.
                    app.current_preset = 0;
                    app.add_workflow_from_template(WorkflowTemplate::DocsDriftCheck, window, cx);
                    let added = app.workflows[2].clone();
                    assert_eq!(added.author.preset_id, Some(codex.id));
                    assert_eq!(added.reviews[0].agent.preset_id, Some(codex.id));
                    assert!(added.validate(&app.presets, &app.workflows).is_empty());
                })
                .unwrap();
        });
    }

    #[test]
    fn with_no_agent_that_can_run_one_the_author_is_unset_and_the_problem_is_shown() {
        use crate::app::workflows_labels::first_problem_label;
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    app.presets = vec![AgentPreset::shell(), AgentPreset::shell()];
                    app.current_preset = 1;
                    app.add_workflow(window, cx);
                    app.add_workflow_from_template(WorkflowTemplate::SecuritySweep, window, cx);
                    for added in &app.workflows[1..] {
                        assert_eq!(added.author.preset_id, None);
                        assert!(added.reviews.iter().all(|r| r.agent.preset_id.is_none()));
                        // What a card says it cannot run for, and the editor says.
                        let problems = added.validate(&app.presets, &app.workflows);
                        assert!(first_problem_label(&problems).is_some(), "{added:?}");
                    }
                })
                .unwrap();
        });
    }

    #[test]
    fn no_template_is_added_without_an_active_project() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.workspace.active_project = None;
                    let events = app.notifications.len();
                    for template in WorkflowTemplate::ALL {
                        app.add_workflow_from_template(template, window, cx);
                    }
                    assert_eq!(app.workflows, [first]);
                    assert_eq!(app.settings_ui.selected_workflow, None);
                    assert!(!app.show_settings);
                    assert!(on_disk().is_empty());
                    // As a new workflow with no project, it says why.
                    assert_eq!(app.notifications.len(), events + 4);
                    let said = app.notifications.last().expect("an event");
                    assert_eq!(said.kind, NotifKind::Error);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_draft_with_a_blank_prompt_saves_nothing_and_says_why() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    let path = muxel_store::settings_path().unwrap();
                    let before = std::fs::read_to_string(&path).ok();
                    app.open_workflow_editor(workflow.id, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);

                    type_into(&app.settings_ui.wf_prompt.clone(), "   ", window, cx);
                    app.save_workflow(window, cx);

                    let error = app
                        .settings_ui
                        .wf_error
                        .clone()
                        .expect("a problem is shown");
                    assert!(!error.trim().is_empty());
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                    assert_eq!(std::fs::read_to_string(&path).ok(), before);
                    // The editor stays open on the same workflow.
                    assert_eq!(app.settings_ui.selected_workflow, Some(workflow.id));

                    // Discard puts the fields back to what was saved.
                    app.open_workflow_editor(workflow.id, window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);
                })
                .unwrap();
        });
    }

    #[test]
    fn every_problem_of_a_draft_keeps_it_unsaved() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.open_workflow_editor(workflow.id, window, cx);
                    // A review with no prompt, and no agent chosen for it.
                    app.add_review_step(window, cx);
                    app.edit_workflow(cx, |draft| draft.reviews[0].agent.preset_id = None);
                    app.save_workflow(window, cx);
                    assert!(app.settings_ui.wf_error.is_some());
                    assert_eq!(app.workflows, [workflow]);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_valid_draft_is_saved_by_id_and_written_to_config_toml() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let mut second = Workflow::new("Second", first.project_id);
                    second.prompt = "Tidy the docs.".into();
                    second.author.preset_id = first.author.preset_id;
                    app.workflows.push(second.clone());
                    app.open_workflow_editor(second.id, window, cx);

                    // A Cloud merge reorders the list under the open editor.
                    app.workflows.reverse();
                    type_into(&app.settings_ui.wf_name.clone(), "  Renamed  ", window, cx);
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "Tidy the docs well.",
                        window,
                        cx,
                    );
                    app.edit_workflow(cx, |draft| {
                        draft.max_fix_rounds = 2;
                        draft.enabled = true;
                    });
                    app.save_workflow(window, cx);

                    assert_eq!(app.settings_ui.wf_error, None);
                    // The list kept its order, and only the edited workflow changed.
                    assert_eq!(app.workflows.len(), 2);
                    assert_eq!(app.workflows[0].id, second.id);
                    assert_eq!(app.workflows[1], first);
                    let saved = &app.workflows[0];
                    assert_eq!(saved.name, "Renamed");
                    assert_eq!(saved.prompt, "Tidy the docs well.");
                    assert_eq!(saved.max_fix_rounds, 2);
                    assert!(saved.enabled);
                    assert_eq!(saved.project_name, "shape");

                    let written = on_disk();
                    assert_eq!(written.len(), 2);
                    assert_eq!(written[0], app.workflows[0]);
                    assert_eq!(written[1], first);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_schedule_typed_into_the_fields_is_saved_with_the_draft() {
        use muxel_core::workflow::Trigger;
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.open_workflow_editor(workflow.id, window, cx);

                    // An interval is read from its field.
                    app.set_workflow_repeat(Repeat::Minutes, window, cx);
                    type_into(&app.settings_ui.wf_interval.clone(), "45", window, cx);
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(
                        app.workflows[0].schedule.trigger,
                        Trigger::EveryMinutes { minutes: 45 }
                    );

                    // Under the shortest interval is refused and saves nothing.
                    type_into(&app.settings_ui.wf_interval.clone(), "2", window, cx);
                    app.save_workflow(window, cx);
                    assert!(app.settings_ui.wf_error.is_some());
                    assert_eq!(
                        app.workflows[0].schedule.trigger,
                        Trigger::EveryMinutes { minutes: 45 }
                    );

                    // A time typed and not yet added is added by the save.
                    app.set_workflow_repeat(Repeat::At, window, cx);
                    type_into(&app.settings_ui.wf_time.clone(), "7:05", window, cx);
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    let Trigger::At { times } = &app.workflows[0].schedule.trigger else {
                        panic!("an At schedule");
                    };
                    assert_eq!(times.len(), 2, "09:00 from the switch, then 07:05");
                    assert!(times[0] < times[1]);

                    // A time that is not a time keeps the draft unsaved.
                    type_into(&app.settings_ui.wf_time.clone(), "25:00", window, cx);
                    app.save_workflow(window, cx);
                    assert!(app.settings_ui.wf_error.is_some());
                    assert_eq!(shown(&app.settings_ui.wf_time, cx), "25:00");
                })
                .unwrap();
        });
    }

    #[test]
    fn the_step_inputs_are_written_to_the_draft_before_a_step_changes() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.open_workflow_editor(workflow.id, window, cx);

                    // A review step is added and shown, and typed into.
                    app.add_review_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, 1);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "");
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "Check the fix.",
                        window,
                        cx,
                    );
                    type_into(
                        &app.settings_ui.wf_step_name.clone(),
                        "  Careful  ",
                        window,
                        cx,
                    );
                    type_into(&app.settings_ui.wf_model.clone(), "opus", window, cx);

                    // Going back to the author keeps what was typed, and shows the author's.
                    app.select_workflow_step(0, window, cx);
                    let draft = app.settings_ui.wf_draft.clone().unwrap();
                    assert_eq!(draft.reviews[0].prompt, "Check the fix.");
                    assert_eq!(draft.reviews[0].name, "Careful");
                    assert_eq!(draft.reviews[0].agent.model.as_deref(), Some("opus"));
                    assert_eq!(draft.prompt, workflow.prompt);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);
                    assert_eq!(shown(&app.settings_ui.wf_model, cx), "");

                    // And the review's text comes back with it.
                    app.select_workflow_step(1, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Check the fix.");
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "Careful");
                    assert_eq!(shown(&app.settings_ui.wf_model, cx), "opus");

                    // A second review, moved above the first: the shown step follows it.
                    app.add_review_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, 2);
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "Second look.",
                        window,
                        cx,
                    );
                    app.move_review_step(false, cx);
                    assert_eq!(app.settings_ui.wf_step, 1);
                    let draft = app.settings_ui.wf_draft.clone().unwrap();
                    assert_eq!(draft.reviews[0].prompt, "Second look.");
                    assert_eq!(draft.reviews[1].prompt, "Check the fix.");
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Second look.");

                    // Removing it shows the step above, and the other review is left.
                    app.remove_review_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, 0);
                    let draft = app.settings_ui.wf_draft.clone().unwrap();
                    assert_eq!(draft.reviews.len(), 1);
                    assert_eq!(draft.reviews[0].prompt, "Check the fix.");

                    // Nothing was saved along the way.
                    assert_eq!(app.workflows, [workflow]);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_cannot_have_more_review_steps_than_the_limit() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.open_workflow_editor(workflow.id, window, cx);
                    for _ in 0..muxel_core::workflow::MAX_REVIEW_STEPS + 3 {
                        app.add_review_step(window, cx);
                    }
                    let draft = app.settings_ui.wf_draft.as_ref().unwrap();
                    assert_eq!(draft.reviews.len(), muxel_core::workflow::MAX_REVIEW_STEPS);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_duplicate_is_a_switched_off_copy_with_new_ids_just_below_it() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut first = set_up(app, CreationPolicy::Allow);
                    first.enabled = true;
                    first.reviews.push(muxel_core::workflow::ReviewStep {
                        id: uuid::Uuid::new_v4(),
                        name: "Look".into(),
                        agent: first.author.clone(),
                        prompt: "Check.".into(),
                    });
                    let other = Workflow::new("Other", first.project_id);
                    app.workflows = vec![first.clone(), other.clone()];

                    app.duplicate_workflow(first.id, window, cx);

                    assert_eq!(app.workflows.len(), 3);
                    assert_eq!(app.workflows[0], first);
                    assert_eq!(app.workflows[2], other);
                    let copy = &app.workflows[1];
                    assert_ne!(copy.id, first.id);
                    assert_ne!(copy.name, first.name);
                    assert!(copy.name.contains(&first.name));
                    assert!(!copy.enabled);
                    assert_eq!(copy.prompt, first.prompt);
                    assert_eq!(copy.reviews.len(), 1);
                    assert_ne!(copy.reviews[0].id, first.reviews[0].id);
                    assert_eq!(copy.reviews[0].prompt, "Check.");
                    assert_eq!(app.settings_ui.selected_workflow, Some(copy.id));
                    assert_eq!(on_disk().len(), 3);
                })
                .unwrap();
        });
    }

    #[test]
    fn deleting_a_workflow_removes_it_and_its_run_file() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    let kept = Workflow::new("Kept", workflow.project_id);
                    app.workflows.push(kept.clone());
                    app.persist_workflows();
                    assert_eq!(on_disk().len(), 2);
                    save_runs(app, &WorkflowRunFile::new(workflow.id));
                    save_runs(app, &WorkflowRunFile::new(kept.id));
                    let run_file = |app: &MuxelApp, id| {
                        let engine = app.workflow_engine.as_ref().expect("an engine");
                        engine.store().run_file_path(id)
                    };
                    assert!(run_file(app, workflow.id).exists());
                    app.open_workflow_editor(workflow.id, window, cx);

                    app.delete_workflow(workflow.id, cx);

                    assert_eq!(app.workflows, std::slice::from_ref(&kept));
                    assert!(!run_file(app, workflow.id).exists());
                    assert!(
                        run_file(app, kept.id).exists(),
                        "another workflow's file stays"
                    );
                    assert_eq!(app.settings_ui.selected_workflow, None);
                    assert!(app.settings_ui.wf_draft.is_none());
                    let written = on_disk();
                    assert_eq!(written.len(), 1);
                    assert_eq!(written[0].id, kept.id);
                })
                .unwrap();
        });
    }

    #[test]
    fn deleting_another_workflow_leaves_the_open_editor_alone() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let open = set_up(app, CreationPolicy::Allow);
                    let other = Workflow::new("Other", open.project_id);
                    app.workflows.push(other.clone());
                    app.open_workflow_editor(open.id, window, cx);
                    app.delete_workflow(other.id, cx);
                    assert_eq!(app.workflows, std::slice::from_ref(&open));
                    assert_eq!(app.settings_ui.selected_workflow, Some(open.id));
                    assert!(app.settings_ui.wf_draft.is_some());
                })
                .unwrap();
        });
    }

    #[test]
    fn deleting_a_workflow_clears_the_links_that_ran_after_it() {
        use muxel_core::workflow::{ChainTrigger, ChainWhen};
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let mut follower = first.clone();
                    follower.id = uuid::Uuid::new_v4();
                    follower.name = "Follower".into();
                    follower.after = Some(ChainTrigger {
                        workflow_id: first.id,
                        when: ChainWhen::Passed,
                    });
                    app.workflows.push(follower.clone());
                    // The follower is open in the editor when the first goes.
                    app.open_workflow_editor(follower.id, window, cx);
                    app.delete_workflow(first.id, cx);

                    assert_eq!(app.workflows.len(), 1);
                    assert_eq!(app.workflows[0].id, follower.id);
                    assert_eq!(app.workflows[0].after, None);
                    assert_eq!(
                        app.settings_ui.wf_draft.as_ref().map(|d| d.after.clone()),
                        Some(None)
                    );
                    assert_eq!(on_disk()[0].after, None);
                    // What is left can be saved as it is.
                    assert!(
                        app.workflows[0]
                            .validate(&app.presets, &app.workflows)
                            .is_empty()
                    );
                })
                .unwrap();
        });
    }

    #[test]
    fn switching_a_workflow_on_outside_the_editor_reaches_the_open_draft() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let open = set_up(app, CreationPolicy::Allow);
                    app.open_workflow_editor(open.id, window, cx);
                    assert!(app.set_workflow_enabled(open.id, true));
                    assert!(app.workflows[0].enabled);
                    assert!(on_disk()[0].enabled);
                    // Saving the editor afterwards keeps it on.
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert!(app.workflows[0].enabled);
                    assert!(on_disk()[0].enabled);
                    assert!(!app.set_workflow_enabled(uuid::Uuid::new_v4(), true));
                })
                .unwrap();
        });
    }

    #[test]
    fn saving_drops_the_names_kept_for_things_that_now_resolve() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let open = set_up(app, CreationPolicy::Allow);
                    app.workflows[0].project_key = Some("name:shape".into());
                    app.workflows[0].author.preset_name = Some("Claude".into());
                    app.open_workflow_editor(open.id, window, cx);
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(app.workflows[0].project_key, None);
                    assert_eq!(app.workflows[0].author.preset_name, None);
                })
                .unwrap();
        });
    }

    // --- Command steps ---

    const LOOK: Uuid = Uuid::from_u128(0xA1);
    const CHECK: Uuid = Uuid::from_u128(0xA2);

    /// A saved workflow with two reviews, `Look` and `Check`, ready to run.
    pub(super) fn with_two_reviews(app: &mut MuxelApp) -> Workflow {
        let mut workflow = set_up(app, CreationPolicy::Allow);
        workflow.reviews = [(LOOK, "Look"), (CHECK, "Check")]
            .into_iter()
            .map(|(id, name)| ReviewStep {
                id,
                name: name.into(),
                agent: workflow.author.clone(),
                prompt: format!("Check {name}."),
            })
            .collect();
        app.workflows = vec![workflow.clone()];
        workflow
    }

    /// A command that is ready to save, running before `before`.
    pub(super) fn command(name: &str, text: &str, before: CommandSlot) -> CommandStep {
        CommandStep {
            id: Uuid::new_v4(),
            name: name.into(),
            command: text.into(),
            before,
            timeout_minutes: DEFAULT_COMMAND_TIMEOUT_MINUTES,
            stop_on_failure: false,
        }
    }

    pub(super) fn draft(app: &MuxelApp) -> Workflow {
        app.settings_ui.wf_draft.clone().expect("a draft")
    }

    /// What the row shown is, in the pipeline.
    fn shown_item(app: &MuxelApp) -> PipelineItem {
        draft(app).pipeline()[app.settings_ui.wf_step]
    }

    /// The names of the commands in the order a run does them.
    pub(super) fn command_names(workflow: &Workflow) -> Vec<String> {
        workflow
            .pipeline()
            .into_iter()
            .filter_map(|item| match item {
                PipelineItem::Command(index) => Some(workflow.commands[index].name.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn commands_added_before_the_author_a_review_and_the_end_are_saved_in_order() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = with_two_reviews(app);
                    app.open_workflow_editor(workflow.id, window, cx);
                    assert_eq!(app.settings_ui.wf_step, 0);

                    // Before the author, which is shown: the new command is row 0.
                    app.add_command_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, 0);
                    assert!(matches!(shown_item(app), PipelineItem::Command(_)));
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "");
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "");
                    type_into(
                        &app.settings_ui.wf_step_name.clone(),
                        " Install ",
                        window,
                        cx,
                    );
                    type_into(&app.settings_ui.wf_prompt.clone(), "npm ci", window, cx);

                    // Before the second review: the pipeline is the command, the
                    // author, the first review, then this one's.
                    app.select_workflow_step(3, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Check Check.");
                    assert_eq!(draft(app).commands[0].command, "npm ci");
                    app.add_command_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, 3);
                    assert_eq!(
                        draft(app).commands[1].before,
                        CommandSlot::Review { id: CHECK }
                    );
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "cargo clippy\ncargo test",
                        window,
                        cx,
                    );

                    // After the one shown, where it runs: still before that review.
                    app.add_command_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, 4);
                    assert_eq!(
                        draft(app).commands[2].before,
                        CommandSlot::Review { id: CHECK }
                    );
                    // And at the end of the run, which is chosen for it.
                    let last = draft(app).commands[2].id;
                    app.set_command_slot_of(last, CommandSlot::End, cx);
                    assert_eq!(shown_item(app), PipelineItem::Command(2));
                    assert_eq!(app.settings_ui.wf_step, 5, "the command stays shown");
                    type_into(&app.settings_ui.wf_step_name.clone(), "Publish", window, cx);
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "./publish.sh",
                        window,
                        cx,
                    );

                    // Switching rows and back loses nothing.
                    for step in [0, 1, 3, 5] {
                        app.select_workflow_step(step, window, cx);
                    }
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "./publish.sh");
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "Publish");
                    app.select_workflow_step(0, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "npm ci");
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "Install");
                    app.select_workflow_step(3, window, cx);
                    assert_eq!(
                        shown(&app.settings_ui.wf_prompt, cx),
                        "cargo clippy\ncargo test"
                    );
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "");

                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    let saved = &app.workflows[0];
                    assert_eq!(saved.commands.len(), 3);
                    let at = |index: usize| {
                        let command = &saved.commands[index];
                        (
                            command.name.as_str(),
                            command.command.as_str(),
                            command.before,
                        )
                    };
                    assert_eq!(at(0), ("Install", "npm ci", CommandSlot::Author));
                    assert_eq!(
                        at(1),
                        (
                            "",
                            "cargo clippy\ncargo test",
                            CommandSlot::Review { id: CHECK }
                        )
                    );
                    assert_eq!(at(2), ("Publish", "./publish.sh", CommandSlot::End));
                    assert!(
                        saved
                            .commands
                            .iter()
                            .all(|c| c.timeout_minutes == DEFAULT_COMMAND_TIMEOUT_MINUTES
                                && !c.stop_on_failure)
                    );
                    // The pipeline puts each where it said, in order.
                    assert_eq!(
                        saved.pipeline(),
                        [
                            PipelineItem::Command(0),
                            PipelineItem::Author,
                            PipelineItem::Review(0),
                            PipelineItem::Command(1),
                            PipelineItem::Review(1),
                            PipelineItem::Command(2),
                        ]
                    );
                    assert_eq!(saved.commands[1].display_name(), "cargo clippy");
                    assert!(saved.validate(&app.presets, &app.workflows).is_empty());
                    assert_eq!(on_disk(), app.workflows);
                    // Nothing else of the workflow changed.
                    assert_eq!(saved.reviews, workflow.reviews);
                    assert_eq!(saved.prompt, workflow.prompt);
                })
                .unwrap();
        });
    }

    #[test]
    fn changing_where_a_command_runs_keeps_it_shown_and_what_was_typed() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut workflow = with_two_reviews(app);
                    workflow.commands = vec![
                        command("first", "one", CommandSlot::Author),
                        command("second", "two", CommandSlot::End),
                    ];
                    app.workflows = vec![workflow.clone()];
                    app.open_workflow_editor(workflow.id, window, cx);
                    // [first, author, look, check, second]
                    app.select_workflow_step(4, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "two");
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "two, edited",
                        window,
                        cx,
                    );

                    let id = draft(app).commands[1].id;
                    app.set_command_slot_of(id, CommandSlot::Review { id: LOOK }, cx);
                    // Now before the first review: [first, author, second, look, check].
                    assert_eq!(app.settings_ui.wf_step, 2);
                    assert_eq!(shown_item(app), PipelineItem::Command(1));
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "two, edited");

                    // Moved to before the author: after the one already there.
                    app.set_command_slot_of(id, CommandSlot::Author, cx);
                    assert_eq!(app.settings_ui.wf_step, 1);
                    assert_eq!(command_names(&draft(app)), ["first", "second"]);

                    // Another row shown stays shown as the command moves.
                    app.select_workflow_step(2, window, cx);
                    assert_eq!(shown_item(app), PipelineItem::Author);
                    app.set_command_slot_of(id, CommandSlot::End, cx);
                    assert_eq!(shown_item(app), PipelineItem::Author);
                    assert_eq!(app.settings_ui.wf_step, 1);
                    app.select_workflow_step(4, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "two, edited");
                    assert_eq!(draft(app).commands[1].command, "two, edited");
                    assert_eq!(draft(app).commands[1].before, CommandSlot::End);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_command_moves_among_those_that_run_at_the_same_place() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut workflow = with_two_reviews(app);
                    workflow.commands = vec![
                        command("a", "one", CommandSlot::Author),
                        command("z", "end", CommandSlot::End),
                        command("b", "two", CommandSlot::Author),
                        command("c", "three", CommandSlot::Author),
                    ];
                    app.workflows = vec![workflow.clone()];
                    app.open_workflow_editor(workflow.id, window, cx);
                    // [a, b, c, author, look, check, z]
                    app.select_workflow_step(1, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "b");

                    app.move_command_step(true, cx);
                    assert_eq!(command_names(&draft(app)), ["a", "c", "b", "z"]);
                    assert_eq!(app.settings_ui.wf_step, 2, "b is still the one shown");
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "b");
                    // At the bottom of its place it goes no further.
                    app.move_command_step(true, cx);
                    assert_eq!(command_names(&draft(app)), ["a", "c", "b", "z"]);
                    app.move_command_step(false, cx);
                    app.move_command_step(false, cx);
                    assert_eq!(command_names(&draft(app)), ["b", "a", "c", "z"]);
                    assert_eq!(app.settings_ui.wf_step, 0);
                    // The command at the end has no company, and a review is not moved.
                    app.select_workflow_step(6, window, cx);
                    app.move_command_step(false, cx);
                    app.move_command_step(true, cx);
                    assert_eq!(command_names(&draft(app)), ["b", "a", "c", "z"]);
                    app.select_workflow_step(4, window, cx);
                    app.move_command_step(true, cx);
                    assert_eq!(draft(app).reviews, workflow.reviews);
                    assert_eq!(shown_item(app), PipelineItem::Review(0));

                    // Moving a command typed into saves what was typed first.
                    app.select_workflow_step(2, window, cx);
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "three, edited",
                        window,
                        cx,
                    );
                    app.move_command_step(false, cx);
                    let moved = draft(app);
                    let three = moved.commands.iter().find(|c| c.name == "c").unwrap();
                    assert_eq!(three.command, "three, edited");
                    assert_eq!(command_names(&moved), ["b", "c", "a", "z"]);
                })
                .unwrap();
        });
    }

    #[test]
    fn removing_a_command_shows_the_step_above_it() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut workflow = with_two_reviews(app);
                    workflow.commands = vec![
                        command("a", "one", CommandSlot::Author),
                        command("b", "two", CommandSlot::Author),
                        command("z", "end", CommandSlot::End),
                    ];
                    app.workflows = vec![workflow.clone()];
                    app.open_workflow_editor(workflow.id, window, cx);
                    // [a, b, author, look, check, z]
                    app.select_workflow_step(1, window, cx);
                    app.remove_command_step(window, cx);
                    assert_eq!(command_names(&draft(app)), ["a", "z"]);
                    assert_eq!(app.settings_ui.wf_step, 0);
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "a");

                    // The first row has nothing above: the one that comes up is shown.
                    app.remove_command_step(window, cx);
                    assert_eq!(command_names(&draft(app)), ["z"]);
                    assert_eq!(shown_item(app), PipelineItem::Author);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);

                    // The last one, from the end: the review above it is shown.
                    app.select_workflow_step(3, window, cx);
                    app.remove_command_step(window, cx);
                    assert!(draft(app).commands.is_empty());
                    assert_eq!(shown_item(app), PipelineItem::Review(1));
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Check Check.");
                    // A row that is not a command removes nothing.
                    app.remove_command_step(window, cx);
                    assert_eq!(draft(app).reviews, workflow.reviews);
                    // Nothing was saved along the way.
                    assert_eq!(app.workflows, [workflow]);
                })
                .unwrap();
        });
    }

    #[test]
    fn removing_a_review_moves_its_commands_and_shows_the_step_above_it() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut workflow = with_two_reviews(app);
                    workflow.commands = vec![
                        command("end", "done", CommandSlot::End),
                        command("own", "before check", CommandSlot::Review { id: CHECK }),
                        command("look", "before look", CommandSlot::Review { id: LOOK }),
                    ];
                    app.workflows = vec![workflow.clone()];
                    app.open_workflow_editor(workflow.id, window, cx);
                    // [author, look-cmd, look, own, check, end]
                    app.select_workflow_step(2, window, cx);
                    assert_eq!(shown_item(app), PipelineItem::Review(0));

                    app.remove_review_step(window, cx);
                    let now = draft(app);
                    assert_eq!(now.reviews.len(), 1);
                    assert_eq!(now.reviews[0].id, CHECK);
                    // Its command runs before the review that is next, ahead of that
                    // review's own command.
                    assert_eq!(command_names(&now), ["look", "own", "end"]);
                    assert!(
                        now.commands[..]
                            .iter()
                            .filter(|c| c.name != "end")
                            .all(|c| c.before == CommandSlot::Review { id: CHECK })
                    );
                    // The step above the review was the command before it, and it is shown.
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "look");
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "before look");
                    assert!(now.validate(&app.presets, &app.workflows).is_empty());

                    // The last review: its commands go to the end of the run.
                    // [author, look-cmd, own, check, end]
                    app.select_workflow_step(3, window, cx);
                    assert_eq!(shown_item(app), PipelineItem::Review(0));
                    app.remove_review_step(window, cx);
                    let now = draft(app);
                    assert!(now.reviews.is_empty());
                    assert!(now.commands.iter().all(|c| c.before == CommandSlot::End));
                    assert_eq!(command_names(&now), ["look", "own", "end"]);
                    assert!(now.validate(&app.presets, &app.workflows).is_empty());
                    // None points at a review that is gone, so Save is not refused.
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(app.workflows[0].commands.len(), 3);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_cannot_have_more_commands_than_the_limit() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = with_two_reviews(app);
                    app.open_workflow_editor(workflow.id, window, cx);
                    for _ in 0..MAX_COMMANDS + 3 {
                        app.add_command_step(window, cx);
                    }
                    assert_eq!(draft(app).commands.len(), MAX_COMMANDS);
                    // A refused add leaves the row shown as it was.
                    let step = app.settings_ui.wf_step;
                    app.add_command_step(window, cx);
                    assert_eq!(app.settings_ui.wf_step, step);
                    assert_eq!(draft(app).commands.len(), MAX_COMMANDS);
                    // And a review can still be added.
                    app.add_review_step(window, cx);
                    assert_eq!(draft(app).reviews.len(), 3);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_blank_command_is_refused_on_save_and_nothing_is_saved() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = with_two_reviews(app);
                    let path = muxel_store::settings_path().unwrap();
                    let before = std::fs::read_to_string(&path).ok();
                    app.open_workflow_editor(workflow.id, window, cx);
                    app.add_command_step(window, cx);

                    // Nothing written, and then only blanks.
                    for text in ["", "  \n\t "] {
                        type_into(&app.settings_ui.wf_prompt.clone(), text, window, cx);
                        app.save_workflow(window, cx);
                        let error = app.settings_ui.wf_error.clone().expect("a problem");
                        assert!(error.contains("Command 1"), "{error}");
                        assert!(error.contains("nothing to run"), "{error}");
                        assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                        assert_eq!(std::fs::read_to_string(&path).ok(), before);
                        // The command, and the editor, are as they were.
                        assert_eq!(draft(app).commands.len(), 1);
                        assert_eq!(app.settings_ui.selected_workflow, Some(workflow.id));
                    }

                    // A name alone does not make one.
                    type_into(&app.settings_ui.wf_step_name.clone(), "Tests", window, cx);
                    app.save_workflow(window, cx);
                    assert!(app.settings_ui.wf_error.is_some());
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));

                    // Written, it is saved.
                    type_into(&app.settings_ui.wf_prompt.clone(), "cargo test", window, cx);
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(app.workflows[0].commands.len(), 1);
                    assert_eq!(app.workflows[0].commands[0].name, "Tests");
                })
                .unwrap();
        });
    }

    #[test]
    fn a_command_whose_review_is_gone_is_a_row_that_can_be_fixed() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut workflow = with_two_reviews(app);
                    workflow.commands = vec![command(
                        "lost",
                        "make",
                        CommandSlot::Review {
                            id: Uuid::from_u128(0x99),
                        },
                    )];
                    app.workflows = vec![workflow.clone()];
                    app.open_workflow_editor(workflow.id, window, cx);
                    // The pipeline leaves it out; the step list still has its row.
                    assert_eq!(workflow.pipeline().len(), 3);
                    app.select_workflow_step(3, window, cx);
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "lost");
                    app.save_workflow(window, cx);
                    let error = app.settings_ui.wf_error.clone().expect("a problem");
                    assert!(error.contains("review step that is gone"), "{error}");
                    assert_eq!(app.settings_ui.wf_step, 3, "the row shown is kept");

                    // Picking a place for it fixes it, and its row follows it up.
                    let id = draft(app).commands[0].id;
                    app.set_command_slot_of(id, CommandSlot::Review { id: CHECK }, cx);
                    assert_eq!(shown_item(app), PipelineItem::Command(0));
                    assert_eq!(app.settings_ui.wf_step, 2, "now before the second review");
                    app.save_workflow(window, cx);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(
                        app.workflows[0].commands[0].before,
                        CommandSlot::Review { id: CHECK }
                    );
                })
                .unwrap();
        });
    }

    #[test]
    fn a_duplicate_runs_its_commands_before_its_own_reviews() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut first = with_two_reviews(app);
                    first.commands = vec![
                        command("look", "one", CommandSlot::Review { id: LOOK }),
                        command("start", "two", CommandSlot::Author),
                        command("check", "three", CommandSlot::Review { id: CHECK }),
                        command("end", "four", CommandSlot::End),
                    ];
                    app.workflows = vec![first.clone()];

                    app.duplicate_workflow(first.id, window, cx);

                    assert_eq!(app.workflows.len(), 2);
                    assert_eq!(app.workflows[0], first, "the original is left alone");
                    let copy = &app.workflows[1];
                    assert_ne!(copy.reviews[0].id, LOOK);
                    assert_ne!(copy.reviews[1].id, CHECK);
                    assert_eq!(copy.commands.len(), 4);
                    let slots: Vec<CommandSlot> = copy.commands.iter().map(|c| c.before).collect();
                    assert_eq!(
                        slots,
                        [
                            CommandSlot::Review {
                                id: copy.reviews[0].id
                            },
                            CommandSlot::Author,
                            CommandSlot::Review {
                                id: copy.reviews[1].id
                            },
                            CommandSlot::End,
                        ]
                    );
                    let texts = |workflow: &Workflow| -> Vec<String> {
                        workflow
                            .commands
                            .iter()
                            .map(|c| c.command.clone())
                            .collect()
                    };
                    assert_eq!(texts(copy), texts(&first));
                    // So the copy is as good as the original, and its pipeline reads the same.
                    assert!(copy.validate(&app.presets, &app.workflows).is_empty());
                    assert_eq!(copy.pipeline(), first.pipeline());
                })
                .unwrap();
        });
    }

    #[test]
    fn the_agent_inputs_are_left_alone_by_a_command_and_the_names_are_put_back() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let mut workflow = with_two_reviews(app);
                    workflow.author.model = Some("opus".into());
                    workflow.commands = vec![command("make", "make", CommandSlot::Author)];
                    app.workflows = vec![workflow.clone()];
                    app.open_workflow_editor(workflow.id, window, cx);
                    // The author is shown, with the command above it.
                    assert_eq!(app.settings_ui.wf_step, 1);
                    assert_eq!(shown(&app.settings_ui.wf_model, cx), "opus");

                    // Typing into a command and leaving it must not copy the
                    // author's model or the command's text anywhere else.
                    app.select_workflow_step(0, window, cx);
                    type_into(&app.settings_ui.wf_prompt.clone(), "make all", window, cx);
                    app.select_workflow_step(1, window, cx);
                    app.select_workflow_step(2, window, cx);
                    // A review: the command's name is not the review's.
                    assert_eq!(shown(&app.settings_ui.wf_step_name, cx), "Look");
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Check Look.");
                    let saved = draft(app);
                    assert_eq!(saved.commands[0].command, "make all");
                    assert_eq!(saved.author.model.as_deref(), Some("opus"));
                    assert_eq!(saved.reviews[0].agent.model, None);
                    assert_eq!(saved.prompt, workflow.prompt);
                })
                .unwrap();
        });
    }

    /// The page, drawn in a window with the settings open on it, for every kind
    /// of schedule and each step of a workflow with problems of every sort. It
    /// skips macOS, where `Root` needs the native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_page_draws_for_every_kind_of_schedule_step_and_problem() {
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext};
        use gpui_component::Root;
        use muxel_core::workflow::{
            ChainTrigger, ChainWhen, DayMask, Isolation, OnPass, ReviewStep, StepAgent,
        };

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-page-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        let first = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let mut first = set_up(app, CreationPolicy::Allow);
                let second = Workflow::new("Second", first.project_id);
                // A review with no agent, a chain, a pull request that cannot be
                // opened from the project folder, a task the plan lacks.
                first.reviews.push(ReviewStep {
                    id: uuid::Uuid::new_v4(),
                    name: "Look".into(),
                    agent: StepAgent::default(),
                    prompt: String::new(),
                });
                first.after = Some(ChainTrigger {
                    workflow_id: second.id,
                    when: ChainWhen::Passed,
                });
                first.on_pass = OnPass::DraftPr;
                first.isolation = Isolation::InPlace;
                first.schedule.days = DayMask::WEEKDAYS;
                first.task_on_changes = true;
                app.workflows = vec![first.clone(), second];
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.toggle_settings(window, cx);
                app.settings_ui.section = crate::settings_view::SettingsSection::Workflows;
                cx.notify();
                first
            })
        });
        draw(&mut visual);
        for repeat in [Repeat::Manual, Repeat::Minutes, Repeat::Hours, Repeat::At] {
            for step in [0, 1] {
                visual.update(|window, cx| {
                    app.update(cx, |app, cx| {
                        if app.settings_ui.selected_workflow.is_none() {
                            app.open_workflow_editor(first.id, window, cx);
                        }
                        app.set_workflow_repeat(repeat, window, cx);
                        app.select_workflow_step(step, window, cx);
                    })
                });
                draw(&mut visual);
            }
        }
        // A refused save is shown, and a selection that is no longer saved is not.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.save_workflow(window, cx);
                assert!(app.settings_ui.wf_error.is_some());
            })
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.settings_ui.selected_workflow = Some(uuid::Uuid::new_v4());
                cx.notify();
            })
        });
        draw(&mut visual);

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }
}

// --- The hotbar's Workflows view -------------------------------------------

mod view_tests {
    use super::{finished, save_runs, set_up, with_app};
    use crate::app::MuxelApp;
    use crate::app::NotifKind;
    use crate::app::PaletteCommand;
    use crate::app::hotbar::MainView;
    use gpui::{point, px};
    use muxel_core::control::CreationPolicy;
    use muxel_core::workflow::Workflow;
    use muxel_core::workflow::run::{FailReason, RunOutcome, RunRecord, WorkflowRunFile};
    #[cfg(not(target_os = "macos"))]
    use muxel_core::workflow::run::{RunSnapshot, RunTrigger, StepKind, StepRecord, TurnEnd};
    #[cfg(not(target_os = "macos"))]
    use muxel_core::workflow::verdict::Verdict;
    use uuid::Uuid;

    /// A finished run that ended `outcome`.
    fn ended(outcome: RunOutcome) -> RunRecord {
        RunRecord {
            outcome,
            summary: "src/lib.rs leaks the handle.".to_string(),
            files_changed: Some(3),
            ..finished("", 1_700_000_000)
        }
    }

    fn failed() -> RunRecord {
        ended(RunOutcome::Failed(FailReason::Prepare))
    }

    #[test]
    fn a_workflow_whose_last_run_needs_a_person_is_counted_until_it_is_dismissed() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 0);
                    assert_eq!(app.hotbar_alerts(MainView::Workflows), 0);
                    assert!(app.workflows_ui.files.contains_key(&workflow.id));

                    let mut file = WorkflowRunFile::new(workflow.id);
                    file.push_record(failed());
                    save_runs(app, &file);
                    // The engine keeps the file it read for a workflow of this
                    // window, which only this window writes: make it read again.
                    app.workflow_engine
                        .as_mut()
                        .expect("an engine")
                        .forget_file(workflow.id);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 1);
                    assert_eq!(app.hotbar_alerts(MainView::Workflows), 1);
                    // The other buttons carry no count of their own.
                    assert_eq!(app.hotbar_alerts(MainView::Dashboard), 0);

                    app.workflow_engine
                        .as_mut()
                        .expect("an engine")
                        .dismiss(workflow.id);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 0);
                    assert_eq!(app.hotbar_alerts(MainView::Workflows), 0);

                    // Switched on and unable to run is a person's to fix too.
                    app.workflows[0].enabled = true;
                    app.workflows[0].prompt.clear();
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 1);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_whose_project_is_not_open_is_not_counted_and_is_read_afresh() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    set_up(app, CreationPolicy::Allow);
                    let mut away = Workflow::new("Away", Uuid::new_v4());
                    away.enabled = true;
                    app.workflows.push(away.clone());
                    let mut file = WorkflowRunFile::new(away.id);
                    file.push_record(failed());
                    save_runs(app, &file);

                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 0);
                    assert_eq!(app.workflows_ui.files[&away.id].history.len(), 1);

                    // Another window ran it since: the next look sees that.
                    file.push_record(finished("Looks good.", 1_700_000_100));
                    save_runs(app, &file);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.files[&away.id].history.len(), 2);
                    assert_eq!(app.workflows_ui.attention, 0);

                    // A workflow that is no longer saved is no longer kept.
                    app.workflows.retain(|workflow| workflow.id != away.id);
                    app.refresh_workflows_view(cx);
                    assert!(!app.workflows_ui.files.contains_key(&away.id));
                })
                .unwrap();
        });
    }

    #[test]
    fn nothing_is_kept_for_an_app_with_no_workflows() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    let mut file = WorkflowRunFile::new(workflow.id);
                    file.push_record(failed());
                    save_runs(app, &file);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 1);

                    app.workflows.clear();
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.attention, 0);
                    assert!(app.workflows_ui.files.is_empty());
                })
                .unwrap();
        });
    }

    #[test]
    fn the_observer_refreshes_the_count_when_the_store_moves() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows_ui.attention, 0);

                    // Saving a run file moves the store's stamp.
                    let mut file = WorkflowRunFile::new(workflow.id);
                    file.push_record(failed());
                    save_runs(app, &file);
                    // As above: make the engine read what was written.
                    app.workflow_engine
                        .as_mut()
                        .expect("an engine")
                        .forget_file(workflow.id);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows_ui.attention, 1);
                })
                .unwrap();
        });
    }

    #[test]
    fn pausing_from_the_view_reaches_the_store_and_the_view() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    set_up(app, CreationPolicy::Allow);
                    let stored = |app: &MuxelApp| {
                        app.workflow_engine
                            .as_ref()
                            .expect("an engine")
                            .store()
                            .paused()
                    };
                    assert!(!stored(app) && !app.workflows_ui.paused);
                    app.set_workflows_paused(true, cx);
                    assert!(stored(app));
                    assert!(app.workflows_ui.paused);
                    app.set_workflows_paused(false, cx);
                    assert!(!stored(app));
                    assert!(!app.workflows_ui.paused);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_run_that_cannot_start_says_why_and_starts_nothing() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    // No prompt: it cannot run, so nothing is launched.
                    app.workflows[0].prompt.clear();
                    let panes = (app.workspace.instances.len(), app.terminals.len());
                    let events = app.notifications.len();
                    app.run_workflow_now(workflow.id, window, cx);
                    assert_eq!(app.notifications.len(), events + 1);
                    let said = app.notifications.last().expect("an event");
                    assert_eq!(said.kind, NotifKind::Error);
                    assert!(!said.subtitle.is_empty());
                    assert!(
                        !app.workflow_engine
                            .as_ref()
                            .expect("an engine")
                            .is_running(workflow.id)
                    );
                    assert_eq!(panes, (app.workspace.instances.len(), app.terminals.len()));
                    // A workflow that is not saved is ignored, not reported.
                    app.run_workflow_now(Uuid::new_v4(), window, cx);
                    assert_eq!(app.notifications.len(), events + 1);
                })
                .unwrap();
        });
    }

    /// The workflows the palette offers to run.
    fn offered_runs(app: &MuxelApp, cx: &gpui::App) -> Vec<uuid::Uuid> {
        app.palette_commands(cx)
            .into_iter()
            .filter_map(|cmd| match cmd {
                PaletteCommand::RunWorkflow(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_palette_offers_to_run_only_what_this_workspace_can_start() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    let menu = |app: &MuxelApp, cx: &gpui::App| {
                        let all = app.palette_commands(cx);
                        [
                            all.iter()
                                .any(|cmd| matches!(cmd, PaletteCommand::OpenWorkflows)),
                            all.iter()
                                .any(|cmd| matches!(cmd, PaletteCommand::NewWorkflow)),
                            all.iter()
                                .any(|cmd| matches!(cmd, PaletteCommand::ToggleWorkflowsPaused)),
                        ]
                    };
                    assert_eq!(menu(app, cx), [true; 3]);
                    assert_eq!(offered_runs(app, cx), [workflow.id]);
                    assert!(
                        app.palette_command_label(PaletteCommand::RunWorkflow(workflow.id))
                            .contains(&workflow.name)
                    );

                    // One whose project is open in another workspace is not offered.
                    let mut away = Workflow::new("Away", Uuid::new_v4());
                    away.project_name = "elsewhere".into();
                    app.workflows.push(away);
                    let mut near = Workflow::new("Near", workflow.project_id);
                    near.prompt = "Tidy.".into();
                    let near_id = near.id;
                    app.workflows.push(near);
                    assert_eq!(offered_runs(app, cx), [workflow.id, near_id]);
                    // The entry names its workflow whatever order the list is in.
                    app.workflows.reverse();
                    assert!(
                        app.palette_command_label(PaletteCommand::RunWorkflow(near_id))
                            .contains("Near")
                    );
                    app.workflows.reverse();

                    // Nor is any, with no engine to run it.
                    app.workflow_engine = None;
                    assert!(offered_runs(app, cx).is_empty());
                    assert_eq!(menu(app, cx), [true; 3]);
                })
                .unwrap();
        });
    }

    #[test]
    fn the_palette_names_pausing_by_what_it_would_do() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    let toggle = PaletteCommand::ToggleWorkflowsPaused;
                    let before = app.palette_command_label(toggle);
                    assert!(!before.is_empty());

                    app.run_palette_command(toggle, window, cx);
                    let engine = app.workflow_engine.as_ref().expect("an engine");
                    assert!(engine.paused() && engine.store().paused());
                    let after = app.palette_command_label(toggle);
                    assert!(!after.is_empty());
                    assert_ne!(before, after);

                    app.run_palette_command(toggle, window, cx);
                    assert!(!app.workflow_engine.as_ref().expect("an engine").paused());
                    assert_eq!(app.palette_command_label(toggle), before);
                })
                .unwrap();
        });
    }

    #[test]
    fn the_palette_shows_the_view_adds_a_workflow_and_runs_one_by_hand() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.show_terms = false;
                    app.show_workspace_selector = false;

                    app.run_palette_command(PaletteCommand::OpenWorkflows, window, cx);
                    assert_eq!(app.main_view, MainView::Workflows);

                    app.run_palette_command(PaletteCommand::NewWorkflow, window, cx);
                    assert_eq!(app.workflows.len(), 2);
                    assert_eq!(
                        app.settings_ui.selected_workflow,
                        app.workflows.last().map(|added| added.id)
                    );

                    // A refusal is said in the feed, as the card's Run now says it.
                    app.workflows[0].prompt.clear();
                    let events = app.notifications.len();
                    app.run_palette_command(PaletteCommand::RunWorkflow(workflow.id), window, cx);
                    assert_eq!(app.notifications.len(), events + 1);
                    let said = app.notifications.last().expect("an event");
                    assert_eq!(said.kind, NotifKind::Error);
                    assert!(!said.subtitle.is_empty());
                    assert!(
                        !app.workflow_engine
                            .as_ref()
                            .expect("an engine")
                            .is_running(workflow.id)
                    );
                    // A workflow that is no longer saved is ignored.
                    app.run_palette_command(
                        PaletteCommand::RunWorkflow(uuid::Uuid::new_v4()),
                        window,
                        cx,
                    );
                    assert_eq!(app.notifications.len(), events + 1);
                })
                .unwrap();
        });
    }

    #[test]
    fn the_template_menu_counts_as_an_overlay_until_it_is_dismissed() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    set_up(app, CreationPolicy::Allow);
                    app.show_terms = false;
                    app.show_workspace_selector = false;
                    assert!(!app.any_overlay_open(cx));

                    app.workflow_template_menu = Some(point(px(40.0), px(40.0)));
                    assert!(app.any_overlay_open(cx));

                    app.workflow_template_menu = None;
                    assert!(!app.any_overlay_open(cx));
                })
                .unwrap();
        });
    }

    /// The view, drawn in a window that shows it, for no workflows and then for
    /// each kind of card, at a narrow width and a wide one. It skips macOS, where
    /// `Root` needs the native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_view_draws_for_every_kind_of_card() {
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext, px, size};
        use gpui_component::Root;
        use muxel_core::workflow::run::{Attention, Phase, RunWorktree};
        use muxel_core::workflow::{ReviewStep, StepAgent, Trigger};

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-view-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        // No workflows, and no project to add one to.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.set_main_view(MainView::Workflows, window, cx);
            })
        });
        draw(&mut visual);

        // A switched-off workflow, never run.
        let pid = visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let off = set_up(app, CreationPolicy::Allow);
                app.refresh_workflows_view(cx);
                off.project_id
            })
        });
        draw(&mut visual);

        // One with a passed run, its history open and a run opened in it.
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let review = |name: &str| ReviewStep {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            agent: StepAgent::default(),
            prompt: "Review it.".into(),
        };
        let passed = visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let mut passed = Workflow::new("Passed nightly", pid);
                passed.prompt = "Tidy up.".into();
                passed.enabled = true;
                passed.author = app.workflows[0].author.clone();
                passed.author.model = Some("opus".into());
                passed.reviews = vec![review("Look")];
                passed.reviews[0].agent = passed.author.clone();
                passed.schedule.trigger = Trigger::EveryHours { hours: 6 };
                app.workflows.push(passed.clone());
                let mut file = WorkflowRunFile::new(passed.id);
                file.arm(now - 3_600);
                let step = |kind, verdict| StepRecord {
                    kind,
                    preset_name: "Claude".into(),
                    model: Some("opus".into()),
                    started_at: now - 700,
                    finished_at: Some(now - 650),
                    end: Some(TurnEnd::Settled),
                    verdict,
                    command_name: String::new(),
                    command_end: None,
                    command_output: String::new(),
                };
                for n in 0..10u64 {
                    file.push_record(RunRecord {
                        id: uuid::Uuid::new_v4(),
                        trigger: RunTrigger::Schedule,
                        started_at: now - 20_000 + n * 1_000,
                        finished_at: now - 19_500 + n * 1_000,
                        outcome: RunOutcome::Passed,
                        worktree: Some(RunWorktree {
                            id: uuid::Uuid::new_v4(),
                            path: root.join("wt"),
                            branch: "workflow/passed".into(),
                        }),
                        files_changed: Some(2),
                        steps: vec![
                            step(StepKind::Author, None),
                            step(
                                StepKind::Review {
                                    step: 0,
                                    attempt: 1,
                                },
                                Some(Verdict::Pass),
                            ),
                        ],
                        detail: Some("Opened a draft pull request.".into()),
                        pr_url: Some("https://example.invalid/pull/7".into()),
                        ..finished("Everything reads well.", now - 19_500 + n * 1_000)
                    });
                }
                save_runs(app, &file);
                app.workflows_ui.history_open.insert(passed.id);
                app.workflows_ui.run_open = Some((passed.id, file.history[9].id));
                app.refresh_workflows_view(cx);
                passed
            })
        });
        draw(&mut visual);

        // One that needs a person: its last run, and one that cannot run.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let mut attention = Workflow::new("Needs you", pid);
                attention.prompt = "Fix it.".into();
                attention.enabled = true;
                attention.author = app.workflows[0].author.clone();
                app.workflows.push(attention.clone());
                let mut file = WorkflowRunFile::new(attention.id);
                file.push_record(RunRecord {
                    summary: String::new(),
                    ..ended(RunOutcome::NeedsAttention(Attention::Step {
                        kind: StepKind::Author,
                        end: TurnEnd::NotDelivered(
                            muxel_core::workflow::run::DeliveryFailure::FolderTrust,
                        ),
                    }))
                });
                file.last_skip = Some(muxel_core::workflow::run::SkipRecord {
                    at: now,
                    reason: muxel_core::workflow::run::SkipReason::Paused,
                });
                save_runs(app, &file);
                let mut stuck = Workflow::new("Stuck", pid);
                stuck.enabled = true;
                app.workflows.push(stuck);
                app.refresh_workflows_view(cx);
                assert_eq!(app.workflows_ui.attention, 2);
                assert_eq!(app.hotbar_alerts(MainView::Workflows), 2);
            })
        });
        draw(&mut visual);

        // One whose project is in another workspace, running there and gone quiet.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let mut away = Workflow::new("Elsewhere", uuid::Uuid::new_v4());
                away.project_name = "other project".into();
                away.enabled = true;
                app.workflows.push(away.clone());
                let mut file = WorkflowRunFile::new(away.id);
                file.push_record(ended(RunOutcome::Passed));
                file.in_flight = Some(RunSnapshot {
                    run_id: uuid::Uuid::new_v4(),
                    trigger: RunTrigger::Schedule,
                    started_at: now - 600,
                    heartbeat_at: now - 600,
                    phase: Phase::Author,
                    base_sha: None,
                    worktree: None,
                    panes: Vec::new(),
                    steps: Vec::new(),
                });
                save_runs(app, &file);
                app.refresh_workflows_view(cx);
                assert!(app.workflows_ui.files[&away.id].in_flight.is_some());
            })
        });
        draw(&mut visual);

        // Every width: the cards of this window's workflows fill a grid from the
        // left, as many to a row as the width holds. Every card is as wide as
        // every other, and as wide in a window that fits only one to a row, and
        // 150 pixels wider than that, as in one that fits four. Only a window too
        // narrow for a whole card gets a narrower one, and none sticks out of the
        // window.
        let here: Vec<uuid::Uuid> = visual.update(|_, cx| {
            app.update(cx, |app, _| {
                let open =
                    |workflow: &&Workflow| app.workspace.project(workflow.project_id).is_some();
                app.workflows.iter().filter(open).map(|w| w.id).collect()
            })
        });
        assert_eq!(here.len(), 4);
        let rem = visual.update(|window, _| window.rem_size());
        let one_card = px(f32::from(rem * 28.0).floor());
        let mut first_row = Vec::new();
        let mut card_widths = Vec::new();
        for width in [420.0, 700.0, 850.0, 1_300.0, 1_900.0, 2_600.0] {
            visual.simulate_resize(size(px(width), px(900.0)));
            draw(&mut visual);
            let cards: Vec<_> = here
                .iter()
                .map(|id| {
                    let selector: &'static str = format!("workflow card {}", id.simple()).leak();
                    visual
                        .debug_bounds(selector)
                        .unwrap_or_else(|| panic!("a card is drawn at {width}"))
                })
                .collect();
            let top = cards.iter().map(|card| card.origin.y).min().unwrap();
            let columns = cards.iter().filter(|card| card.origin.y == top).count();
            for card in &cards {
                assert!(
                    card.right() <= px(width),
                    "a card sticks out of a window {width} wide: {card:?}"
                );
                assert!(card.size.width >= px(150.0), "{card:?}");
                assert_eq!(card.size.width, cards[0].size.width, "{width}");
            }
            first_row.push(columns);
            card_widths.push(cards[0].size.width);
        }
        assert!(
            first_row.windows(2).all(|pair| pair[0] <= pair[1]),
            "{first_row:?}"
        );
        assert_eq!(first_row.first(), Some(&1), "{first_row:?}");
        // As many as there are cards, once the window holds that many.
        assert_eq!(first_row.last(), Some(&4), "{first_row:?}");
        // 700 and 850 pixels both fit one card to a row, and the cards are the
        // same width in both, and in every wider window.
        assert_eq!(first_row[1..3], [1, 1], "{first_row:?}");
        assert_eq!(card_widths[1], card_widths[2], "{card_widths:?}");
        assert!(
            card_widths[1..].iter().all(|width| *width == one_card),
            "{card_widths:?} is not {one_card:?}"
        );
        // A window narrower than a card shrinks it.
        assert!(card_widths[0] < one_card, "{card_widths:?}");

        // All workflows paused, and a confirm showing.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.set_workflows_paused(true, cx);
                app.workflows_ui.confirm_stop = Some(passed.id);
                assert!(app.workflows_ui.paused);
            })
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.set_workflows_paused(false, cx);
                // Back to the panes, and the view is not drawn.
                app.main_view = MainView::Panes;
                cx.notify();
                assert!(!app.workflows_ui.paused);
            })
        });
        draw(&mut visual);

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The starter templates, drawn: as a list on the empty view with no project
    /// and with one, in Settings with no workflow selected, and in the header's
    /// menu, which a click anywhere else dismisses. It skips macOS, where `Root`
    /// needs the native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_view_draws_the_templates_and_their_menu() {
        use crate::app::Project;
        use crate::theme;
        use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};
        use gpui_component::Root;
        use muxel_core::workflow::templates::WorkflowTemplate;

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-templates-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        // No workflows and no project: the templates are listed, and cannot be used.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.set_main_view(MainView::Workflows, window, cx);
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("wf-template").is_some());

        // A project to add them to.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let folder = muxel_store::data_dir().unwrap().join("shape");
                std::fs::create_dir_all(&folder).unwrap();
                let pid = app.workspace.add_project(Project::new("shape", &folder));
                app.workspace.active_project = Some(pid);
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("wf-template").is_some());

        // Used: the page now has a card, and Settings opens on the new workflow.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.add_workflow_from_template(WorkflowTemplate::DocsDriftCheck, window, cx);
                assert_eq!(app.workflows.len(), 1);
                app.refresh_workflows_view(cx);
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("wf-template").is_none());

        // Settings with nothing selected lists them again.
        assert!(visual.debug_bounds("wf-settings-template").is_none());
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.settings_ui.selected_workflow = None;
                app.settings_ui.wf_draft = None;
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("wf-settings-template").is_some());

        // Back to the view, with its menu open under the button.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.toggle_settings(window, cx);
                assert!(!app.show_settings);
                app.workflow_template_menu = Some(point(px(400.0), px(60.0)));
                cx.notify();
            })
        });
        draw(&mut visual);
        let menu = visual
            .debug_bounds("workflow template menu")
            .expect("the menu is drawn");
        assert!(
            menu.size.width > px(0.0) && menu.size.height > px(0.0),
            "{menu:?}"
        );
        let window_size = visual.update(|window, _| window.viewport_size());
        assert!(menu.right() <= window_size.width && menu.bottom() <= window_size.height);
        assert!(visual.update(|_, cx| app.read(cx).any_overlay_open(cx)));

        // A click away from it puts it away.
        visual.simulate_click(point(px(10.0), px(500.0)), Modifiers::none());
        draw(&mut visual);
        assert!(visual.update(|_, cx| app.read(cx).workflow_template_menu.is_none()));
        assert!(visual.debug_bounds("workflow template menu").is_none());
        assert!(visual.update(|_, cx| !app.read(cx).any_overlay_open(cx)));

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The editor page, drawn in the view in place of the cards: at a narrow
    /// window and a wide one, and in one so short that the sections run past the
    /// footer. It sees where things are drawn: the footer inside the window and
    /// pinned to its bottom, the sections inside it, no wider than the cap and no
    /// narrower than 280 pixels, and the cards gone and back. It cannot see colours,
    /// that a text field takes typing, or what a click on a button does (those are
    /// the functions the buttons call, tested above). It skips macOS, where `Root`
    /// needs the native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_editor_page_draws_inside_the_view_with_its_footer_in_the_window() {
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext, size};
        use gpui_component::Root;
        use muxel_core::workflow::{ReviewStep, StepAgent};

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-editor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        // A workflow with two reviews, so the page is tall, shown in the view.
        let id = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                let mut workflow = set_up(app, CreationPolicy::Allow);
                workflow.reviews = (0..2)
                    .map(|n| ReviewStep {
                        id: uuid::Uuid::new_v4(),
                        name: format!("Look {n}"),
                        agent: workflow.author.clone(),
                        prompt: "Review it.".into(),
                    })
                    .collect();
                workflow.author = StepAgent {
                    ..workflow.author.clone()
                };
                app.workflows[0] = workflow.clone();
                app.set_main_view(MainView::Workflows, window, cx);
                app.refresh_workflows_view(cx);
                workflow.id
            })
        });
        let card: &'static str = format!("workflow card {}", id.simple()).leak();
        draw(&mut visual);
        assert!(visual.debug_bounds(card).is_some());
        assert!(visual.debug_bounds("workflow editor footer").is_none());

        visual.update(|window, cx| {
            app.update(cx, |app, cx| app.edit_workflow_in_view(id, window, cx))
        });
        let rem = visual.update(|window, _| window.rem_size());
        for (width, height) in [
            (700.0, 900.0),
            (1_900.0, 1_100.0),
            (640.0, 700.0),
            (700.0, 420.0),
        ] {
            visual.simulate_resize(size(px(width), px(height)));
            draw(&mut visual);
            let (width, height) = (px(width), px(height));
            let at = format!("{width:?} x {height:?}");
            assert!(visual.debug_bounds(card).is_none(), "{at}");
            let footer = visual
                .debug_bounds("workflow editor footer")
                .unwrap_or_else(|| panic!("a footer is drawn at {at}"));
            let sections = visual
                .debug_bounds("workflow editor sections")
                .unwrap_or_else(|| panic!("sections are drawn at {at}"));
            // The footer is in the window, and pinned to the bottom of it.
            assert!(
                footer.origin.x >= px(0.0) && footer.right() <= width,
                "{at}: {footer:?}"
            );
            assert!(footer.bottom() <= height, "{at}: {footer:?}");
            assert!(footer.bottom() >= height - px(60.0), "{at}: {footer:?}");
            // The sections start above it, inside the window's width, and are as
            // wide as the page is, between 280 pixels and the cap Settings has.
            assert!(sections.origin.y < footer.origin.y, "{at}: {sections:?}");
            assert!(sections.right() <= width, "{at}: {sections:?}");
            assert!(sections.size.width >= px(280.0), "{at}: {sections:?}");
            assert!(sections.size.width <= rem * 54.0, "{at}: {sections:?}");
            if width > px(1_000.0) {
                assert_eq!(sections.size.width, rem * 54.0, "{at}");
            } else {
                assert!(sections.size.width < rem * 54.0, "{at}: {sections:?}");
            }
            // In the short window the sections are taller than the room above
            // the footer, and the footer has not been pushed out: they scroll.
            if height < px(500.0) {
                assert!(sections.bottom() > footer.origin.y, "{at}: {sections:?}");
            }
        }

        // Saved, the cards are back and the editor is gone.
        visual.simulate_resize(size(px(1_300.0), px(900.0)));
        visual.update(|window, cx| app.update(cx, |app, cx| app.save_workflow_in_view(window, cx)));
        draw(&mut visual);
        assert!(visual.debug_bounds(card).is_some());
        assert!(visual.debug_bounds("workflow editor footer").is_none());
        assert!(visual.debug_bounds("workflow editor sections").is_none());

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }
}

// --- The editor in the Workflows view -----------------------------------------

mod editor_view_tests {
    #[cfg(not(target_os = "macos"))]
    use super::editor_tests::command;
    use super::editor_tests::{command_names, draft, on_disk, shown, type_into, with_two_reviews};
    use super::{set_up, with_app};
    use crate::app::hotbar::MainView;
    use crate::app::workflows_settings::Repeat;
    use crate::app::workflows_ui::EditorPlace;
    use crate::app::{ConfirmAction, MuxelApp, PaletteCommand};
    use gpui::{Context, Window, point, px};
    use muxel_core::control::CreationPolicy;
    use muxel_core::workflow::templates::WorkflowTemplate;
    use muxel_core::workflow::{CommandSlot, PipelineItem, TimeOfDay, Trigger, Workflow};

    /// The app on the Workflows view, with one saved workflow whose editor the
    /// view shows.
    fn editing(app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>) -> Workflow {
        let workflow = set_up(app, CreationPolicy::Allow);
        app.show_terms = false;
        app.show_workspace_selector = false;
        app.set_main_view(MainView::Workflows, window, cx);
        app.edit_workflow_in_view(workflow.id, window, cx);
        workflow
    }

    /// The id of the workflow the view shows the editor of.
    fn shown_id(app: &MuxelApp) -> Option<uuid::Uuid> {
        app.workflows_editing().map(|draft| draft.id)
    }

    #[test]
    fn commands_are_added_edited_moved_removed_and_saved_through_the_page_in_the_view() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = with_two_reviews(app);
                    app.show_terms = false;
                    app.show_workspace_selector = false;
                    app.set_main_view(MainView::Workflows, window, cx);
                    app.edit_workflow_in_view(workflow.id, window, cx);
                    assert_eq!(shown_id(app), Some(workflow.id));

                    // Before the author, then before the second review.
                    app.add_command_step(window, cx);
                    type_into(&app.settings_ui.wf_step_name.clone(), "Install", window, cx);
                    type_into(&app.settings_ui.wf_prompt.clone(), "npm ci", window, cx);
                    app.select_workflow_step(3, window, cx);
                    app.add_command_step(window, cx);
                    type_into(&app.settings_ui.wf_prompt.clone(), "cargo test", window, cx);
                    // A third, which runs where the second does and after it, and is
                    // sent to the end of the run.
                    app.add_command_step(window, cx);
                    type_into(
                        &app.settings_ui.wf_prompt.clone(),
                        "./publish.sh",
                        window,
                        cx,
                    );
                    let publish = draft(app).commands[2].id;
                    app.set_command_slot_of(publish, CommandSlot::End, cx);
                    assert_eq!(
                        command_names(&draft(app)),
                        ["Install", "", "" /* the end */]
                    );

                    // Moved about: nothing to move it past, as it is alone there.
                    app.move_command_step(false, cx);
                    assert_eq!(draft(app).commands[2].before, CommandSlot::End);

                    // A blank one keeps the page open and says which.
                    app.add_command_step(window, cx);
                    app.save_workflow_in_view(window, cx);
                    assert_eq!(shown_id(app), Some(workflow.id));
                    let error = app.settings_ui.wf_error.clone().expect("a problem");
                    assert!(error.contains("Command 4"), "{error}");
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                    assert!(on_disk().is_empty());

                    // Removed, it is saved and the cards are back.
                    app.remove_command_step(window, cx);
                    assert_eq!(draft(app).commands.len(), 3);
                    app.save_workflow_in_view(window, cx);
                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(app.workflows[0].commands.len(), 3);
                    assert_eq!(on_disk(), app.workflows);
                    assert_eq!(
                        app.workflows[0].pipeline(),
                        [
                            PipelineItem::Command(0),
                            PipelineItem::Author,
                            PipelineItem::Review(0),
                            PipelineItem::Command(1),
                            PipelineItem::Review(1),
                            PipelineItem::Command(2),
                        ]
                    );

                    // Opened again, it shows the author, as it always has, and a
                    // review that goes takes its place for the commands before it.
                    app.edit_workflow_in_view(workflow.id, window, cx);
                    assert_eq!(app.settings_ui.wf_step, 1);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);
                    app.select_workflow_step(4, window, cx);
                    app.remove_review_step(window, cx);
                    assert_eq!(draft(app).reviews.len(), 1);
                    assert!(draft(app).validate(&app.presets, &app.workflows).is_empty());
                    app.save_workflow_in_view(window, cx);
                    assert_eq!(shown_id(app), None);
                    assert_eq!(
                        app.workflows[0].commands[1].before,
                        CommandSlot::End,
                        "the command before the last review runs at the end now"
                    );
                })
                .unwrap();
        });
    }

    /// The editor with commands in it, drawn in Settings and on the page in the
    /// view: each row shown in turn (an agent step, a command at each place, and
    /// one whose review is gone), then with every command a workflow can have.
    /// It sees that it draws and where; not what it looks like. It skips macOS,
    /// where `Root` needs the native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_editor_draws_its_commands_in_settings_and_in_the_view() {
        use crate::settings_view::SettingsSection;
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext, size};
        use gpui_component::Root;
        use muxel_core::workflow::MAX_COMMANDS;

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-commands-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        let id = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                let mut workflow = with_two_reviews(app);
                workflow.commands = vec![
                    command("first", "make\nmake test", CommandSlot::Author),
                    command(
                        "",
                        "cargo test",
                        CommandSlot::Review {
                            id: uuid::Uuid::from_u128(0xA2),
                        },
                    ),
                    command("last", "./publish.sh", CommandSlot::End),
                    command(
                        "lost",
                        "make",
                        CommandSlot::Review {
                            id: uuid::Uuid::from_u128(0x99),
                        },
                    ),
                ];
                workflow.commands[2].stop_on_failure = true;
                workflow.commands[2].timeout_minutes = 120;
                app.workflows[0] = workflow.clone();
                app.toggle_settings(window, cx);
                app.settings_ui.section = SettingsSection::Workflows;
                app.open_workflow_editor(workflow.id, window, cx);
                workflow.id
            })
        });

        // Settings: every row shown in turn.
        for step in 0..8 {
            visual.update(|window, cx| {
                app.update(cx, |app, cx| app.select_workflow_step(step, window, cx))
            });
            draw(&mut visual);
        }
        // And with every command a workflow can have.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                for _ in 0..MAX_COMMANDS {
                    app.add_command_step(window, cx);
                }
                assert_eq!(draft(app).commands.len(), MAX_COMMANDS);
            })
        });
        draw(&mut visual);

        // The page in the view, at a narrow window and a wide one.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.toggle_settings(window, cx);
                app.set_main_view(MainView::Workflows, window, cx);
                app.refresh_workflows_view(cx);
                app.edit_workflow_in_view(id, window, cx);
            })
        });
        for (width, height) in [(700.0, 900.0), (1_900.0, 1_100.0)] {
            visual.simulate_resize(size(px(width), px(height)));
            for step in 0..8 {
                visual.update(|window, cx| {
                    app.update(cx, |app, cx| app.select_workflow_step(step, window, cx))
                });
                draw(&mut visual);
                let sections = visual
                    .debug_bounds("workflow editor sections")
                    .unwrap_or_else(|| panic!("the page is drawn at {width}, row {step}"));
                assert!(sections.right() <= px(width), "{sections:?}");
            }
        }

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_workflow_made_while_settings_is_open_is_edited_there() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    app.show_terms = false;
                    app.show_workspace_selector = false;
                    app.toggle_settings(window, cx);
                    assert!(app.show_settings);

                    // What the palette's "New workflow…" calls.
                    app.add_workflow_and_edit(window, cx);

                    assert_eq!(app.workflows.len(), 2);
                    let new = app.workflows[1].id;
                    assert!(app.show_settings, "Settings stays in front");
                    assert_eq!(app.settings_ui.selected_workflow, Some(new));
                    assert_eq!(shown_id(app), None, "the view under it shows its cards");
                })
                .unwrap();
        });
    }

    #[test]
    fn edit_on_a_card_opens_the_editor_in_the_view_and_not_settings() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = set_up(app, CreationPolicy::Allow);
                    app.set_main_view(MainView::Workflows, window, cx);
                    assert_eq!(shown_id(app), None);

                    // What the card's Edit button calls.
                    app.edit_workflow_in_view(workflow.id, window, cx);

                    assert_eq!(shown_id(app), Some(workflow.id));
                    assert!(!app.show_settings);
                    assert_eq!(app.main_view, MainView::Workflows);
                    // The draft is what is saved, in the fields Settings has.
                    assert_eq!(app.settings_ui.selected_workflow, Some(workflow.id));
                    assert_eq!(app.settings_ui.wf_draft.as_ref(), Some(&workflow));
                    assert_eq!(shown(&app.settings_ui.wf_name, cx), workflow.name);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);

                    // A workflow that is not saved opens nothing.
                    app.close_workflow_editor(workflow.id, window, cx);
                    app.edit_workflow_in_view(uuid::Uuid::new_v4(), window, cx);
                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.workflows_ui.editing, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn saving_goes_back_to_the_cards_and_a_problem_keeps_the_editor_open() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = editing(app, window, cx);

                    // An empty prompt: the problem is shown, from the top of the
                    // page, and nothing is saved.
                    type_into(&app.settings_ui.wf_prompt.clone(), "  ", window, cx);
                    type_into(&app.settings_ui.wf_name.clone(), "Renamed", window, cx);
                    app.workflows_ui
                        .editor_scroll
                        .set_offset(point(px(0.0), px(-120.0)));
                    app.save_workflow_in_view(window, cx);
                    assert_eq!(shown_id(app), Some(workflow.id));
                    assert!(app.settings_ui.wf_error.is_some());
                    assert_eq!(app.workflows_ui.editor_scroll.offset().y, px(0.0));
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                    assert!(on_disk().is_empty());

                    // Fixed, it is saved, and the cards are back.
                    type_into(&app.settings_ui.wf_prompt.clone(), "Fix it.", window, cx);
                    app.save_workflow_in_view(window, cx);
                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.workflows_ui.editing, None);
                    assert_eq!(app.settings_ui.wf_error, None);
                    assert_eq!(app.main_view, MainView::Workflows);
                    assert!(!app.show_settings);
                    // The cards are drawn from this list.
                    assert_eq!(app.workflows.len(), 1);
                    assert_eq!(app.workflows[0].name, "Renamed");
                    assert_eq!(app.workflows[0].prompt, "Fix it.");
                    let written = on_disk();
                    assert_eq!(written.len(), 1);
                    assert_eq!(written[0].name, "Renamed");
                })
                .unwrap();
        });
    }

    #[test]
    fn cancel_saves_nothing_and_the_editor_opens_again_on_what_is_saved() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = editing(app, window, cx);
                    type_into(&app.settings_ui.wf_name.clone(), "Changed", window, cx);
                    type_into(&app.settings_ui.wf_prompt.clone(), "Other.", window, cx);
                    app.edit_workflow(cx, |draft| draft.max_fix_rounds = 2);
                    assert!(app.workflow_has_unsaved_changes(cx));

                    // What the Cancel button calls.
                    app.close_workflow_editor(workflow.id, window, cx);

                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.main_view, MainView::Workflows);
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                    assert!(on_disk().is_empty());
                    assert!(app.confirm.is_none());

                    app.edit_workflow_in_view(workflow.id, window, cx);
                    assert_eq!(shown_id(app), Some(workflow.id));
                    assert_eq!(shown(&app.settings_ui.wf_name, cx), workflow.name);
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);
                    assert_eq!(app.settings_ui.wf_draft.as_ref(), Some(&workflow));
                    assert!(!app.workflow_has_unsaved_changes(cx));
                })
                .unwrap();
        });
    }

    #[test]
    fn back_goes_straight_to_the_cards_unless_there_is_something_to_lose() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = editing(app, window, cx);

                    // Nothing changed: no question.
                    app.back_from_workflow_editor(window, cx);
                    assert!(app.confirm.is_none());
                    assert_eq!(shown_id(app), None);

                    // A change typed into a field, not yet in the draft, asks.
                    app.edit_workflow_in_view(workflow.id, window, cx);
                    type_into(&app.settings_ui.wf_prompt.clone(), "Different.", window, cx);
                    app.back_from_workflow_editor(window, cx);
                    assert_eq!(shown_id(app), Some(workflow.id));
                    let pending = app.confirm.as_ref().expect("a question");
                    assert!(
                        matches!(pending.action, ConfirmAction::DiscardWorkflowEdits(id) if id == workflow.id)
                    );
                    assert!(!pending.title.is_empty());
                    assert!(pending.message.as_ref().contains(&workflow.name));
                    assert!(!pending.confirm_label.is_empty());

                    // Declined: the editor and what was typed stay.
                    app.cancel_confirm(cx);
                    assert_eq!(shown_id(app), Some(workflow.id));
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Different.");
                    assert!(app.workflow_has_unsaved_changes(cx));

                    // Confirmed: the draft is thrown away, and the cards are back.
                    app.back_from_workflow_editor(window, cx);
                    app.run_confirm(window, cx);
                    assert_eq!(shown_id(app), None);
                    assert!(app.confirm.is_none());
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                    assert!(on_disk().is_empty());
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), workflow.prompt);

                    // A change put back as it was is no change.
                    app.edit_workflow_in_view(workflow.id, window, cx);
                    type_into(&app.settings_ui.wf_name.clone(), "x", window, cx);
                    type_into(&app.settings_ui.wf_name.clone(), &workflow.name, window, cx);
                    app.back_from_workflow_editor(window, cx);
                    assert!(app.confirm.is_none());
                    assert_eq!(shown_id(app), None);
                })
                .unwrap();
        });
    }

    #[test]
    fn what_counts_as_an_unsaved_change() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.workflows[0].schedule.trigger = Trigger::At {
                        times: vec![TimeOfDay { hour: 9, minute: 0 }],
                    };
                    app.open_workflow_editor(first.id, window, cx);
                    assert!(!app.workflow_has_unsaved_changes(cx));

                    // A field, a control of the draft, a step's field, a time typed
                    // and not yet added, and a schedule changed: each is one, and
                    // each can be put back.
                    let name = app.settings_ui.wf_name.clone();
                    type_into(&name, "Other", window, cx);
                    assert!(app.workflow_has_unsaved_changes(cx));
                    type_into(&name, &first.name, window, cx);
                    assert!(!app.workflow_has_unsaved_changes(cx));

                    app.edit_workflow(cx, |draft| draft.enabled = true);
                    assert!(app.workflow_has_unsaved_changes(cx));
                    app.edit_workflow(cx, |draft| draft.enabled = false);
                    assert!(!app.workflow_has_unsaved_changes(cx));

                    let model = app.settings_ui.wf_model.clone();
                    type_into(&model, "opus", window, cx);
                    assert!(app.workflow_has_unsaved_changes(cx));
                    type_into(&model, "", window, cx);
                    assert!(!app.workflow_has_unsaved_changes(cx));

                    let time = app.settings_ui.wf_time.clone();
                    type_into(&time, "10:30", window, cx);
                    assert!(app.workflow_has_unsaved_changes(cx));
                    type_into(&time, "", window, cx);
                    assert!(!app.workflow_has_unsaved_changes(cx));

                    app.set_workflow_repeat(Repeat::Minutes, window, cx);
                    assert!(app.workflow_has_unsaved_changes(cx));
                    let interval = app.settings_ui.wf_interval.clone();
                    type_into(&interval, "45", window, cx);
                    assert!(app.workflow_has_unsaved_changes(cx));
                    // Back to the saved schedule: nothing differs.
                    app.set_workflow_repeat(Repeat::At, window, cx);
                    assert!(!app.workflow_has_unsaved_changes(cx));
                    app.set_workflow_repeat(Repeat::Manual, window, cx);
                    assert!(app.workflow_has_unsaved_changes(cx));

                    // Without an open editor there is nothing unsaved.
                    app.close_workflow_editor(first.id, window, cx);
                    app.settings_ui.selected_workflow = None;
                    app.settings_ui.wf_draft = None;
                    assert!(!app.workflow_has_unsaved_changes(cx));
                })
                .unwrap();
        });
    }

    #[test]
    fn a_new_workflow_and_a_template_open_in_the_view_and_settings_keeps_its_own_list() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.set_main_view(MainView::Workflows, window, cx);

                    // The header's and the empty page's New workflow.
                    app.add_workflow_and_edit(window, cx);
                    assert_eq!(app.workflows.len(), 2);
                    let added = app.workflows[1].id;
                    assert_ne!(added, first.id);
                    assert_eq!(shown_id(app), Some(added));
                    assert!(!app.show_settings);
                    assert_eq!(app.main_view, MainView::Workflows);
                    assert_eq!(on_disk().len(), 2);

                    // A starter template, from the view's header menu or its list.
                    for (index, template) in WorkflowTemplate::ALL.into_iter().enumerate() {
                        app.use_workflow_template(template, EditorPlace::View, window, cx);
                        assert_eq!(app.workflows.len(), index + 3);
                        let id = app.workflows.last().expect("a workflow").id;
                        assert_eq!(shown_id(app), Some(id));
                        assert_eq!(app.settings_ui.selected_workflow, Some(id));
                        assert!(!app.show_settings);
                        assert_eq!(on_disk(), app.workflows);
                    }

                    // The Settings page's own list opens it in Settings.
                    let count = app.workflows.len();
                    app.use_workflow_template(
                        WorkflowTemplate::SecuritySweep,
                        EditorPlace::Settings,
                        window,
                        cx,
                    );
                    assert_eq!(app.workflows.len(), count + 1);
                    let id = app.workflows.last().expect("a workflow").id;
                    assert!(app.show_settings);
                    assert_eq!(app.settings_ui.selected_workflow, Some(id));
                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.workflows_ui.editing, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn nothing_opens_in_the_view_without_a_project_to_add_to() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.workspace.active_project = None;
                    app.main_view = MainView::Panes;
                    app.add_workflow_and_edit(window, cx);
                    for template in WorkflowTemplate::ALL {
                        app.use_workflow_template(template, EditorPlace::View, window, cx);
                    }
                    assert_eq!(app.workflows, [first]);
                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.main_view, MainView::Panes);
                })
                .unwrap();
        });
    }

    #[test]
    fn the_palette_adds_a_workflow_from_any_view_and_shows_its_editor_in_the_workflows_view() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    set_up(app, CreationPolicy::Allow);
                    app.show_terms = false;
                    app.show_workspace_selector = false;
                    app.main_view = MainView::Dashboard;

                    app.run_palette_command(PaletteCommand::NewWorkflow, window, cx);

                    assert_eq!(app.main_view, MainView::Workflows);
                    assert_eq!(app.workflows.len(), 2);
                    let added = app.workflows.last().map(|workflow| workflow.id);
                    assert_eq!(shown_id(app), added);
                    assert!(!app.show_settings);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_that_goes_while_the_view_edits_it_puts_the_view_back_on_the_cards() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = editing(app, window, cx);
                    let other = Workflow::new("Other", workflow.project_id);
                    app.workflows.push(other.clone());

                    // Another workflow going leaves the editor as it is.
                    app.adopt_workflows(vec![workflow.clone()]);
                    assert_eq!(shown_id(app), Some(workflow.id));

                    // The open one going, as another window or a sync removes it.
                    app.adopt_workflows(vec![other]);
                    assert_eq!(app.settings_ui.selected_workflow, None);
                    assert_eq!(shown_id(app), None);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.editing, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn choosing_a_workflow_in_settings_does_not_open_it_in_the_view() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let second = Workflow::new("Second", first.project_id);
                    app.workflows.push(second.clone());
                    app.set_main_view(MainView::Workflows, window, cx);

                    // Settings' list row.
                    app.open_workflow_editor(first.id, window, cx);
                    assert_eq!(app.settings_ui.selected_workflow, Some(first.id));
                    assert_eq!(shown_id(app), None);

                    // The view edits the first; Settings picks the second, which
                    // replaces the draft: the view is back on the cards, and picking
                    // the first again in Settings does not bring the editor back.
                    app.edit_workflow_in_view(first.id, window, cx);
                    assert_eq!(shown_id(app), Some(first.id));
                    app.open_workflow_editor(second.id, window, cx);
                    assert_eq!(shown_id(app), None);
                    app.open_workflow_editor(first.id, window, cx);
                    assert_eq!(shown_id(app), None);

                    // Settings' own Discard changes opens the same workflow again,
                    // and leaves an editor in the view where it is.
                    app.edit_workflow_in_view(first.id, window, cx);
                    app.open_workflow_editor(first.id, window, cx);
                    assert_eq!(shown_id(app), Some(first.id));
                })
                .unwrap();
        });
    }

    #[test]
    fn leaving_for_another_view_and_coming_back_keeps_the_editor_and_the_draft() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = editing(app, window, cx);
                    type_into(&app.settings_ui.wf_prompt.clone(), "Half typed", window, cx);
                    app.edit_workflow(cx, |draft| draft.max_fix_rounds = 1);

                    for view in [MainView::Panes, MainView::Dashboard, MainView::Reminders] {
                        app.set_main_view(view, window, cx);
                        app.refresh_workflows_view(cx);
                    }
                    app.set_main_view(MainView::Workflows, window, cx);

                    assert_eq!(shown_id(app), Some(workflow.id));
                    assert_eq!(shown(&app.settings_ui.wf_prompt, cx), "Half typed");
                    let draft = app.settings_ui.wf_draft.as_ref().expect("a draft");
                    assert_eq!(draft.max_fix_rounds, 1);
                    assert!(app.workflow_has_unsaved_changes(cx));
                })
                .unwrap();
        });
    }

    #[test]
    fn duplicate_shows_the_copy_and_delete_goes_back_to_the_cards() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let workflow = editing(app, window, cx);

                    app.duplicate_workflow(workflow.id, window, cx);
                    assert_eq!(app.workflows.len(), 2);
                    let copy = app.workflows[1].id;
                    assert_ne!(copy, workflow.id);
                    assert_eq!(shown_id(app), Some(copy));
                    assert!(!app.show_settings);

                    // What the confirmed Delete… runs.
                    app.delete_workflow(copy, cx);
                    assert_eq!(app.workflows, std::slice::from_ref(&workflow));
                    assert_eq!(shown_id(app), None);
                    assert_eq!(app.main_view, MainView::Workflows);
                    app.refresh_workflows_view(cx);
                    assert_eq!(app.workflows_ui.editing, None);

                    // A duplicate made in Settings' editor leaves the view on the cards.
                    app.open_workflow_editor(workflow.id, window, cx);
                    app.duplicate_workflow(workflow.id, window, cx);
                    assert_eq!(app.workflows.len(), 2);
                    assert_eq!(shown_id(app), None);
                })
                .unwrap();
        });
    }
}

// --- Workflows that reach this window from elsewhere -------------------------

mod sync_tests {
    use super::{set_up, with_app, with_app_started};
    use crate::app::MuxelApp;
    use crate::app::cloud_ui::{CloudPhase, claim_workflows_mark};
    use gpui::Context;
    use muxel_cloud::engine::{Output, SettingsDelta};
    use muxel_cloud::store::CloudDir;
    use muxel_core::Settings;
    use muxel_core::cloud::items::{Collection, Resolver, extract};
    use muxel_core::control::CreationPolicy;
    use muxel_core::workflow::Workflow;
    use muxel_core::workflow::run::WorkflowRunFile;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, UNIX_EPOCH};
    use uuid::Uuid;

    fn config_path() -> PathBuf {
        muxel_store::settings_path().unwrap()
    }

    /// The workflows `config.toml` holds.
    fn on_disk() -> Vec<Workflow> {
        muxel_store::try_load_settings_from(&config_path())
            .unwrap()
            .expect("a settings file")
            .workflows
    }

    /// Say the file was last written at second `secs` of the epoch. Two writes in
    /// one instant can look the same to a stamp of its time and size.
    fn stamp_at(path: &Path, secs: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    /// Save `workflows` into `config.toml` as another window would, then tell the
    /// windows through the workflow store, as `persist_workflows` does.
    fn another_window_saves(app: &MuxelApp, workflows: Vec<Workflow>) {
        static MOMENT: AtomicU64 = AtomicU64::new(1_000_000_000);
        let path = config_path();
        let mut settings = muxel_store::try_load_settings_from(&path)
            .ok()
            .flatten()
            .unwrap_or_default();
        settings.workflows = workflows;
        muxel_store::save_settings_to(&path, &settings).unwrap();
        stamp_at(&path, MOMENT.fetch_add(1, Ordering::SeqCst));
        tell_windows(app);
    }

    fn tell_windows(app: &MuxelApp) {
        let engine = app.workflow_engine.as_ref().expect("an engine");
        assert!(engine.store().bump_stamp().is_some());
    }

    /// A second workflow, on the first one's project.
    fn second(first: &Workflow) -> Workflow {
        let mut second = Workflow::new("Weekly docs", first.project_id);
        second.prompt = "Check the docs.".into();
        second
    }

    /// The settings this window would save, with `change` applied to its workflows.
    fn settings_with(app: &MuxelApp, change: impl FnOnce(&mut Vec<Workflow>)) -> Settings {
        let mut settings = app.settings_base();
        change(&mut settings.workflows);
        settings
    }

    #[test]
    fn adopting_settings_takes_in_a_new_workflow_and_nothing_when_nothing_changed() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let added = second(&first);
                    app.refresh_workflows_view(cx);
                    assert!(!app.workflows_ui.files.contains_key(&added.id));

                    // The same list: nothing is done.
                    assert!(!app.adopt_workflows(app.workflows.clone()));
                    app.observe_workflows(window, cx);

                    let adopted = settings_with(app, |list| list.push(added.clone()));
                    app.cloud_adopt_fields(&adopted);
                    assert_eq!(app.workflows, vec![first.clone(), added.clone()]);
                    // The Workflows view reads it again at the next tick, with
                    // no store stamp having moved.
                    assert!(!app.workflows_ui.files.contains_key(&added.id));
                    app.observe_workflows(window, cx);
                    assert!(app.workflows_ui.files.contains_key(&added.id));
                    // And the engine hears of it with the next call.
                    assert!(app.settings_base().workflows.contains(&added));
                })
                .unwrap();
        });
    }

    #[test]
    fn adopting_settings_without_the_open_workflow_closes_its_editor() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let other = second(&first);
                    app.workflows.push(other.clone());
                    app.open_workflow_editor(first.id, window, cx);
                    app.settings_ui.wf_step = 1;
                    app.settings_ui.wf_error = Some("a problem".into());

                    // Another workflow going leaves the editor as it is.
                    let without_other =
                        settings_with(app, |list| list.retain(|w| w.id == first.id));
                    app.cloud_adopt_fields(&without_other);
                    assert_eq!(app.settings_ui.selected_workflow, Some(first.id));
                    assert!(app.settings_ui.wf_draft.is_some());
                    assert_eq!(app.settings_ui.wf_step, 1);

                    // The open one going closes it, as deleting it does.
                    let none = settings_with(app, Vec::clear);
                    app.cloud_adopt_fields(&none);
                    assert!(app.workflows.is_empty());
                    assert_eq!(app.settings_ui.selected_workflow, None);
                    assert!(app.settings_ui.wf_draft.is_none());
                    assert_eq!(app.settings_ui.wf_step, 0);
                    assert_eq!(app.settings_ui.wf_error, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn the_open_draft_keeps_its_edits_and_follows_a_changed_switch() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.open_workflow_editor(first.id, window, cx);
                    app.edit_workflow(cx, |draft| draft.prompt = "Half typed".into());

                    // Switched on elsewhere, and its prompt changed too.
                    let remote = settings_with(app, |list| {
                        list[0].enabled = true;
                        list[0].prompt = "Changed elsewhere".into();
                    });
                    app.cloud_adopt_fields(&remote);
                    assert_eq!(app.workflows[0].prompt, "Changed elsewhere");
                    assert!(app.workflows[0].enabled);
                    let draft = app.settings_ui.wf_draft.clone().expect("still open");
                    assert!(draft.enabled);
                    assert_eq!(draft.prompt, "Half typed");
                    assert_eq!(draft.name, first.name);

                    // The person switches it off in the editor, unsaved. Another
                    // change to the workflow that leaves its switch alone does not
                    // put it back.
                    app.edit_workflow(cx, |draft| draft.enabled = false);
                    let remote = settings_with(app, |list| list[0].name = "Renamed".into());
                    app.cloud_adopt_fields(&remote);
                    let draft = app.settings_ui.wf_draft.clone().expect("still open");
                    assert!(!draft.enabled);
                    assert_eq!(draft.name, first.name);
                    assert_eq!(draft.prompt, "Half typed");
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_another_window_saved_is_taken_in_and_this_windows_next_save_keeps_it() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    let added = second(&first);
                    app.refresh_workflows_view(cx);
                    app.observe_workflows(window, cx);

                    another_window_saves(app, vec![first.clone(), added.clone()]);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first.clone(), added.clone()]);
                    assert!(app.workflows_ui.files.contains_key(&added.id));

                    // A save of any setting writes that list, not the old one.
                    app.settings.cursor_shape = "bar".into();
                    app.persist_settings();
                    assert_eq!(on_disk(), vec![first.clone(), added.clone()]);
                    let saved = muxel_store::try_load_settings_from(&config_path())
                        .unwrap()
                        .unwrap();
                    assert_eq!(saved.cursor_shape, "bar");

                    // Nor does it take it back when it has nothing new to read.
                    app.workflows[1].name = "Edited here".into();
                    app.persist_workflows();
                    app.observe_workflows(window, cx);
                    assert_eq!(on_disk()[1].name, "Edited here");
                })
                .unwrap();
        });
    }

    #[test]
    fn a_save_of_settings_reads_the_file_first_even_before_the_next_tick() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, _| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    let added = second(&first);

                    // No tick has run since the other window saved.
                    another_window_saves(app, vec![first.clone(), added.clone()]);
                    app.settings.cursor_shape = "underline".into();
                    app.persist_settings();
                    assert_eq!(app.workflows, vec![first.clone(), added.clone()]);
                    assert_eq!(on_disk(), vec![first, added]);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_window_does_not_read_back_its_own_saves() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first.clone()]);

                    // The file is changed behind the window's back, in a way its
                    // stamp (time and size) cannot tell from its own write: were
                    // the file read, the new name would show.
                    let path = config_path();
                    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
                    let text = std::fs::read_to_string(&path).unwrap();
                    let swapped = text.replacen("fixer", "fixed", 1);
                    assert_ne!(swapped, text);
                    assert_eq!(swapped.len(), text.len());
                    std::fs::write(&path, swapped).unwrap();
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(written)
                        .unwrap();
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows[0].name, first.name);

                    // Once the stamp differs, it is read.
                    stamp_at(&path, 1_000_000_000);
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows[0].name, "Nightly test fixed");

                    // The same for a save of settings.
                    app.settings.cursor_shape = "bar".into();
                    app.persist_settings();
                    let text = std::fs::read_to_string(&path).unwrap();
                    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
                    let swapped = text.replacen("fixed", "fixer", 1);
                    assert_eq!(swapped.len(), text.len());
                    std::fs::write(&path, swapped).unwrap();
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(written)
                        .unwrap();
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows[0].name, "Nightly test fixed");
                })
                .unwrap();
        });
    }

    #[test]
    fn a_file_that_cannot_be_used_changes_nothing_and_is_read_again_once_it_can() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    let added = second(&first);
                    let path = config_path();
                    let unusable = [
                        // Unparsable.
                        "workflows = [",
                        // Blank, as a file caught mid-write is.
                        "  \n",
                        // Written by a muxel that does not know workflows, which
                        // drops them: not another window deleting them. What says
                        // so is the mark, not whether the file mentions them.
                        "cursor_shape = \"underline\"\nworkflows = []\nworkflows_saved = false\n",
                    ];
                    for (n, text) in unusable.into_iter().enumerate() {
                        std::fs::write(&path, text).unwrap();
                        stamp_at(&path, 1_000_000_100 + n as u64);
                        tell_windows(app);
                        app.observe_workflows(window, cx);
                        assert_eq!(app.workflows, vec![first.clone()], "{text:?}");
                    }
                    // A file that is gone.
                    std::fs::remove_file(&path).unwrap();
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first.clone()]);

                    // A usable one afterwards is taken in.
                    another_window_saves(app, vec![first.clone(), added.clone()]);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first, added]);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_change_that_is_not_saved_is_never_replaced_by_the_file() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    let path = config_path();

                    // A save that fails: the file cannot be used, so the change
                    // stays in this window and is reported.
                    std::fs::write(&path, "workflows = [").unwrap();
                    assert!(app.set_workflow_enabled(first.id, true));
                    assert!(app.workflows[0].enabled);
                    assert!(app.save_errors.contains_key(&super::SaveTarget::Settings));

                    // Another window then writes a good file, with the switch off.
                    let mut theirs = first.clone();
                    theirs.name = "Theirs".into();
                    another_window_saves(app, vec![theirs.clone()]);
                    app.observe_workflows(window, cx);
                    app.settings.cursor_shape = "bar".into();
                    app.persist_settings();
                    assert!(app.workflows[0].enabled);
                    assert_eq!(app.workflows[0].name, first.name);

                    // Unsaved changes made through a pull wait for their save too.
                    let pulled = settings_with(app, |list| list[0].prompt = "Pulled".into());
                    app.cloud_adopt_fields(&pulled);
                    another_window_saves(app, vec![theirs]);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows[0].prompt, "Pulled");
                })
                .unwrap();
        });
    }

    /// What a finished cycle brings in for a workflow, as the engine reports it.
    fn pulled_delta(workflow: &Workflow) -> SettingsDelta {
        let mut remote = Settings::default();
        remote.workflows.push(workflow.clone());
        let carry = HashMap::new();
        let resolver = Resolver {
            presets: &[],
            projects: &[],
            carry: &carry,
        };
        let item = extract(&remote, &resolver, &[Collection::Workflows]).remove(0);
        SettingsDelta {
            scope: Uuid::new_v4(),
            collection: Collection::Workflows,
            id: workflow.id,
            data: Some(item.data),
            before: None,
        }
    }

    fn finish(app: &mut MuxelApp, out: Output, cx: &mut Context<MuxelApp>) {
        app.cloud.phase = CloudPhase::Ready;
        app.settings.cloud.enabled = true;
        app.finish_cycle_with(out, cx);
    }

    #[test]
    fn a_pulled_workflow_reaches_the_app_off_and_is_saved_and_a_held_back_collection_is_kept() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    let mut pulled = second(&first);
                    pulled.enabled = true;

                    let out = Output {
                        settings_changes: vec![pulled_delta(&pulled)],
                        unsupported: vec![Collection::Workflows],
                        ..Output::default()
                    };
                    finish(app, out, cx);
                    let got = app
                        .workflows
                        .iter()
                        .find(|w| w.id == pulled.id)
                        .expect("the pulled workflow is live");
                    assert_eq!(got.name, pulled.name);
                    assert!(!got.enabled, "a pulled workflow arrives switched off");
                    // What the next push is built from has it, so it is not deleted.
                    assert!(
                        app.settings_base()
                            .workflows
                            .iter()
                            .any(|w| w.id == pulled.id)
                    );
                    assert!(on_disk().iter().any(|w| w.id == pulled.id));
                    assert_eq!(app.cloud.unsupported, vec![Collection::Workflows]);
                    assert_eq!(app.cloud.last_error, None);

                    // Nothing reads the old file back over it.
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert!(app.workflows.iter().any(|w| w.id == pulled.id));

                    // The value is the last cycle's: a later one that held nothing back.
                    finish(app, Output::default(), cx);
                    assert!(app.cloud.unsupported.is_empty());
                    assert!(app.workflows.iter().any(|w| w.id == pulled.id));
                })
                .unwrap();
        });
    }

    // --- A muxel that does not know workflows saved `config.toml` ---

    /// `config.toml` as a muxel that does not know workflows leaves it: written
    /// with the store's own save, so the file is a whole valid one, but with no
    /// workflows and not the mark.
    fn older_muxel_saves(change: impl FnOnce(&mut Settings)) {
        let path = config_path();
        let mut settings = muxel_store::try_load_settings_from(&path)
            .ok()
            .flatten()
            .unwrap_or_default();
        settings.workflows.clear();
        settings.workflows_saved = false;
        change(&mut settings);
        muxel_store::save_settings_to(&path, &settings).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("workflows_saved = false"), "{text}");
    }

    /// The mark, as `config.toml` holds it now.
    fn mark_on_disk() -> bool {
        muxel_store::try_load_settings_from(&config_path())
            .unwrap()
            .expect("a settings file")
            .workflows_saved
    }

    #[test]
    fn only_a_file_with_the_mark_can_delete_this_windows_workflows() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let added = second(&first);
                    app.workflows.push(added.clone());
                    app.persist_workflows();
                    assert!(mark_on_disk());
                    let both = vec![first.clone(), added.clone()];

                    // Without it, whatever the file says, and however much of its
                    // text mentions them, nothing changes.
                    let path = config_path();
                    for (n, text) in [
                        "cursor_shape = \"underline\"\n".to_string(),
                        "cursor_shape = \"underline\"\ntheme = \"my workflows\"\n".to_string(),
                        "workflows = []\nworkflows_saved = false\n".to_string(),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        std::fs::write(&path, &text).unwrap();
                        stamp_at(&path, 1_000_000_200 + n as u64);
                        tell_windows(app);
                        app.observe_workflows(window, cx);
                        assert_eq!(app.workflows, both, "{text:?}");
                    }
                    assert!(!app.reload_workflows_from_config());

                    // With it, one that is gone from the file is gone here.
                    app.persist_workflows();
                    another_window_saves(app, vec![first.clone()]);
                    assert!(mark_on_disk());
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first.clone()]);
                    // And so is the last one.
                    another_window_saves(app, Vec::new());
                    app.observe_workflows(window, cx);
                    assert!(app.workflows.is_empty());
                })
                .unwrap();
        });
    }

    #[test]
    fn saving_workflows_writes_the_mark_and_a_window_that_has_not_claimed_it_does_not() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, _| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    older_muxel_saves(|_| {});
                    assert!(!mark_on_disk());
                    app.persist_workflows();
                    assert!(mark_on_disk(), "a save of the workflows is marked");
                    assert_eq!(on_disk(), vec![first.clone()]);
                })
                .unwrap();
        });

        let dir = std::env::temp_dir().join(format!("muxel-workflow-mark-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let older = Settings {
            workflows_saved: false,
            ..Settings::default()
        };
        muxel_store::save_settings_to(&path, &older).unwrap();
        let load = || muxel_store::try_load_settings_from(&path).unwrap().unwrap();
        let workflow = Workflow::new("Nightly", Uuid::from_u128(1));
        // A window whose request is not on disk leaves the mark as it found it.
        crate::app::workflows_ctl::save_workflow_fields_to(
            &path,
            Settings::default,
            std::slice::from_ref(&workflow),
            &[],
            false,
            true,
        )
        .unwrap();
        assert!(!load().workflows_saved);
        assert_eq!(load().workflows, vec![workflow.clone()]);
        crate::app::workflows_ctl::save_workflow_fields_to(
            &path,
            Settings::default,
            std::slice::from_ref(&workflow),
            &[],
            true,
            true,
        )
        .unwrap();
        assert!(load().workflows_saved);
        // And never takes one away from a file that has it.
        crate::app::workflows_ctl::save_workflow_fields_to(
            &path,
            Settings::default,
            &[],
            &[],
            false,
            true,
        )
        .unwrap();
        assert!(load().workflows_saved);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_after_a_muxel_without_workflows_wrote_the_file_puts_the_workflows_back() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let added = second(&first);
                    app.workflows.push(added.clone());
                    app.persist_workflows();
                    let both = vec![first.clone(), added.clone()];

                    // Without an account: the file is not read for the workflows.
                    older_muxel_saves(|_| {});
                    assert!(on_disk().is_empty() && !mark_on_disk());
                    app.settings.font_size += 1.0;
                    app.persist_settings();
                    assert_eq!(app.workflows, both);
                    assert_eq!(on_disk(), both);
                    assert!(mark_on_disk());

                    // With one, through the three-way merge.
                    let dir = muxel_store::data_dir().unwrap().join("cloud");
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("account.json"), "{}").unwrap();
                    app.persist_settings();
                    older_muxel_saves(|settings| settings.theme = "Nord".into());
                    assert!(on_disk().is_empty() && !mark_on_disk());
                    app.settings.font_size += 1.0;
                    app.persist_settings();
                    assert_eq!(app.workflows, both);
                    assert_eq!(on_disk(), both);
                    assert!(mark_on_disk());
                    assert_eq!(app.theme, "Nord", "and what it changed is taken in");

                    // A tick in between changes nothing either.
                    older_muxel_saves(|_| {});
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, both);
                })
                .unwrap();
        });
    }

    #[test]
    fn another_windows_stamp_does_not_make_an_unmarked_file_the_list_this_window_has_saved() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let added = second(&first);
                    app.workflows.push(added.clone());
                    app.persist_settings();
                    let both = vec![first.clone(), added.clone()];
                    // The first tick takes the window's own save as the base.
                    app.tick_cloud(cx);

                    // A muxel without workflows saves, and the stamp moves.
                    older_muxel_saves(|settings| settings.theme = "Nord".into());
                    let dir = app.cloud.dir().expect("a cloud folder");
                    assert!(dir.bump_stamp().is_some());
                    app.tick_cloud(cx);
                    assert_eq!(app.theme, "Nord", "the file was read");
                    assert_eq!(app.workflows, both);

                    // What it did not say is not what this window last saw: a
                    // workflow another window really deletes is still taken in.
                    let path = config_path();
                    let mut theirs = muxel_store::try_load_settings_from(&path).unwrap().unwrap();
                    theirs.workflows = vec![first.clone()];
                    theirs.workflows_saved = true;
                    muxel_store::save_settings_to(&path, &theirs).unwrap();
                    stamp_at(&path, 1_000_000_300);
                    tell_windows(app);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first]);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_save_of_library_state_leaves_the_mark_as_the_file_has_it() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, _| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    let path = config_path();
                    let save = |app: &MuxelApp| {
                        crate::app::libraries_ui::save_library_state_to(
                            &path,
                            app.settings_base(),
                            &app.library_hub,
                            true,
                        )
                        .unwrap();
                    };
                    // Read back from the file, the rest of it is kept as it was.
                    older_muxel_saves(|_| {});
                    save(app);
                    assert!(!mark_on_disk() && on_disk().is_empty());
                    app.persist_workflows();
                    save(app);
                    assert!(mark_on_disk());
                    assert_eq!(on_disk(), vec![first]);
                    // With no file to read, it is this window's settings that are written.
                    std::fs::remove_file(&path).unwrap();
                    save(app);
                    assert!(mark_on_disk());
                })
                .unwrap();
        });
    }

    // --- Putting back what an older muxel strips ---

    /// Say `config.toml` was written at a moment of its own, one no earlier write
    /// of these tests has had.
    fn touch_config() {
        static MOMENT: AtomicU64 = AtomicU64::new(2_000_000_000);
        stamp_at(&config_path(), MOMENT.fetch_add(1, Ordering::SeqCst));
    }

    /// An older muxel saves: no workflows, no mark, and the stamp moves. Nothing
    /// is told: the workflow store's stamp is not touched.
    fn older_muxel_strips() {
        older_muxel_saves(|_| {});
        touch_config();
        assert!(on_disk().is_empty() && !mark_on_disk());
    }

    /// Another window, which knows workflows, saves `workflows` and the mark.
    fn knowing_window_saves(workflows: Vec<Workflow>) {
        let path = config_path();
        let mut settings = muxel_store::try_load_settings_from(&path)
            .ok()
            .flatten()
            .unwrap_or_default();
        settings.workflows = workflows;
        settings.workflows_saved = true;
        muxel_store::save_settings_to(&path, &settings).unwrap();
        touch_config();
    }

    /// What `config.toml` is, down to its stamp.
    fn file_state() -> (String, std::time::SystemTime) {
        let path = config_path();
        (
            std::fs::read_to_string(&path).unwrap(),
            std::fs::metadata(&path).unwrap().modified().unwrap(),
        )
    }

    fn open_a_workspace(app: &mut MuxelApp) {
        app.current_workspace = Some(Uuid::new_v4());
    }

    #[test]
    fn a_window_that_knows_the_list_puts_back_what_an_older_muxel_stripped_once() {
        with_app_started(config_before_start(true), |cx, window| {
            window
                .update(cx, |app, window, cx| {
                    open_a_workspace(app);
                    let list = app.workflows.clone();
                    assert_eq!(list.len(), 1);
                    app.observe_workflows(window, cx);
                    assert!(mark_on_disk());

                    // The older muxel saves; nothing but the file says so.
                    older_muxel_strips();
                    app.observe_workflows(window, cx);
                    assert_eq!(on_disk(), list);
                    assert!(mark_on_disk());
                    assert_eq!(app.workflows, list);

                    // It is its own write now: no tick reads it back, or writes again.
                    let written = file_state();
                    for _ in 0..4 {
                        app.observe_workflows(window, cx);
                        app.tick_workflows(window, cx);
                    }
                    assert_eq!(file_state(), written);
                    assert_eq!(app.workflows, list);

                    // A change of its own that is not saved is the list to keep.
                    app.workflows[0].prompt = "Edited here, not saved.".into();
                    older_muxel_strips();
                    app.observe_workflows(window, cx);
                    assert_eq!(on_disk()[0].prompt, "Edited here, not saved.");
                    assert!(mark_on_disk());
                    let written = file_state();
                    app.observe_workflows(window, cx);
                    app.observe_workflows(window, cx);
                    assert_eq!(file_state(), written);

                    // And what it saves is the file's other settings as they are.
                    older_muxel_saves(|settings| settings.theme = "Nord".into());
                    touch_config();
                    app.observe_workflows(window, cx);
                    let healed = muxel_store::try_load_settings_from(&config_path())
                        .unwrap()
                        .unwrap();
                    assert_eq!(healed.theme, "Nord");
                    assert_eq!(healed.workflows, app.workflows);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_window_that_started_from_an_unmarked_file_leaves_it_until_it_takes_a_marked_one() {
        with_app_started(config_before_start(false), |cx, window| {
            window
                .update(cx, |app, window, cx| {
                    open_a_workspace(app);
                    assert!(app.workflows.is_empty());
                    assert!(app.settings.workflows_saved, "it claimed the mark");

                    // Its list may lack what the file lost: not written over it,
                    // whether or not it holds a change of its own.
                    let unmarked = file_state();
                    app.observe_workflows(window, cx);
                    assert_eq!(file_state(), unmarked);
                    app.workflows
                        .push(Workflow::new("Mine", Uuid::from_u128(1)));
                    older_muxel_strips();
                    let stripped = file_state();
                    for _ in 0..3 {
                        app.observe_workflows(window, cx);
                    }
                    assert_eq!(file_state(), stripped);
                    app.workflows.clear();

                    // A window that knows workflows saves; this one takes its list,
                    // and from then on holds the real one.
                    let theirs = Workflow::new("Theirs", Uuid::from_u128(2));
                    knowing_window_saves(vec![theirs.clone()]);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![theirs.clone()]);
                    older_muxel_strips();
                    app.observe_workflows(window, cx);
                    assert_eq!(on_disk(), vec![theirs]);
                    assert!(mark_on_disk());
                })
                .unwrap();
        });
    }

    #[test]
    fn a_window_that_started_from_an_unmarked_file_is_sure_once_it_saved_the_mark() {
        for saves in [
            (|app: &mut MuxelApp| app.persist_settings()) as fn(&mut MuxelApp),
            |app: &mut MuxelApp| app.persist_workflows(),
        ] {
            with_app_started(config_before_start(false), |cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        open_a_workspace(app);
                        let mine = Workflow::new("Mine", Uuid::from_u128(1));
                        app.workflows.push(mine.clone());
                        older_muxel_strips();
                        app.observe_workflows(window, cx);
                        assert!(on_disk().is_empty(), "not sure yet");

                        saves(app);
                        assert_eq!(on_disk(), vec![mine.clone()]);
                        assert!(mark_on_disk());
                        older_muxel_strips();
                        app.observe_workflows(window, cx);
                        assert_eq!(on_disk(), vec![mine]);
                        assert!(mark_on_disk());
                    })
                    .unwrap();
            });
        }
    }

    #[test]
    fn a_window_that_holds_no_mark_does_not_put_one_back() {
        // One whose request could not be made keeps the field off for the session.
        with_app_started(config_before_start(true), |cx, window| {
            window
                .update(cx, |app, window, cx| {
                    open_a_workspace(app);
                    older_muxel_strips();
                    app.observe_workflows(window, cx);
                    assert!(mark_on_disk(), "a window with the mark puts it back");

                    app.settings.workflows_saved = false;
                    older_muxel_strips();
                    app.observe_workflows(window, cx);
                    assert!(!mark_on_disk() && on_disk().is_empty());
                })
                .unwrap();
        });
    }

    #[test]
    fn the_older_muxel_strips_and_a_new_window_saves_before_the_first_ticks() {
        with_app_started(config_before_start(true), |cx, window| {
            window
                .update(cx, |app, window, cx| {
                    open_a_workspace(app);
                    let list = app.workflows.clone();
                    app.observe_workflows(window, cx);

                    // The window that knows the list ticks before anything else
                    // writes: it puts the list back, and a window that starts later
                    // finds it there.
                    older_muxel_strips();
                    app.observe_workflows(window, cx);
                    assert_eq!(on_disk(), list);

                    // The other order: a window that started from the stripped file
                    // saves the mark with an empty list before this one ticks. That
                    // is a marked file with no workflows, which another window
                    // deleting them looks like too, so it is taken: only the sync's
                    // request to look before deleting stands between this and the
                    // server.
                    older_muxel_strips();
                    knowing_window_saves(Vec::new());
                    app.observe_workflows(window, cx);
                    assert!(app.workflows.is_empty());
                    assert!(on_disk().is_empty() && mark_on_disk());
                })
                .unwrap();
        });
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_looked_at_again_until_it_is_written() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    app.persist_workflows();
                    app.observe_workflows(window, cx);
                    let path = config_path();

                    // Unreadable, and the same length as the marked file below.
                    let good = "workflows_saved = true\nworkflows = []\n";
                    let head = "workflows = [\n";
                    let bad = format!("{head}{}", "#".repeat(good.len() - head.len()));
                    assert_eq!(bad.len(), good.len());
                    std::fs::write(&path, &bad).unwrap();
                    touch_config();
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first.clone()]);
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);

                    // The same stamp on another text: a tick that read the file
                    // again would take it, and delete the workflow.
                    let looked = std::fs::metadata(&path).unwrap().modified().unwrap();
                    std::fs::write(&path, good).unwrap();
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(looked)
                        .unwrap();
                    for _ in 0..3 {
                        app.observe_workflows(window, cx);
                    }
                    assert_eq!(app.workflows, vec![first.clone()], "read again");

                    // A later write is looked at, on the stamp alone.
                    touch_config();
                    app.observe_workflows(window, cx);
                    assert!(app.workflows.is_empty());
                })
                .unwrap();
        });
    }

    // --- Startup ---

    /// A `config.toml` as an older muxel leaves it, or as one that knows
    /// workflows does, with a workflow in it that the first would have dropped.
    fn config_before_start(marked: bool) -> impl FnOnce() {
        move || {
            let mut settings = Settings::default();
            settings
                .workflows
                .push(Workflow::new("Nightly", Uuid::from_u128(5)));
            settings.workflows_saved = marked;
            if !marked {
                settings.workflows.clear();
            }
            muxel_store::save_settings_to(&config_path(), &settings).unwrap();
        }
    }

    fn requested() -> bool {
        CloudDir::new(&muxel_store::data_dir().unwrap()).workflow_recheck_requested()
    }

    #[test]
    fn starting_from_a_file_without_the_mark_asks_for_the_look_before_any_save_claims_it() {
        with_app_started(config_before_start(false), |cx, window| {
            window
                .update(cx, |app, _, _| {
                    // Nothing has saved yet: the file is as it was, and the request
                    // is already on disk.
                    assert!(!mark_on_disk());
                    assert!(requested());
                    assert!(app.settings.workflows_saved);
                    assert!(app.settings_base().workflows_saved);
                    // From here every save writes the mark.
                    app.persist_settings();
                    assert!(mark_on_disk());
                    assert!(requested(), "a save does not meet the request");
                })
                .unwrap();
        });
    }

    #[test]
    fn starting_from_a_file_with_the_mark_or_none_asks_for_nothing() {
        with_app_started(config_before_start(true), |cx, window| {
            window
                .update(cx, |app, _, _| {
                    assert!(app.settings.workflows_saved);
                    assert_eq!(app.workflows.len(), 1);
                    assert!(!requested());
                })
                .unwrap();
        });
        with_app(|cx, window| {
            window
                .update(cx, |app, _, _| {
                    assert!(app.settings.workflows_saved);
                    assert!(!requested());
                })
                .unwrap();
        });
    }

    #[test]
    fn a_request_that_cannot_be_written_leaves_the_mark_off_for_the_session() {
        let blocked = || {
            config_before_start(false)();
            // A file where the Cloud folder should be.
            let data = muxel_store::data_dir().unwrap();
            std::fs::create_dir_all(&data).unwrap();
            std::fs::write(data.join("cloud"), b"in the way").unwrap();
        };
        with_app_started(blocked, |cx, window| {
            window
                .update(cx, |app, _, _| {
                    assert!(!requested());
                    assert!(!app.settings.workflows_saved);
                    // Saving does not claim it either, whoever saves.
                    app.persist_settings();
                    assert!(!mark_on_disk());
                    app.persist_workflows();
                    assert!(!mark_on_disk());
                    assert!(on_disk().is_empty());
                })
                .unwrap();
        });
    }

    #[test]
    fn claiming_the_mark_needs_the_request_when_there_is_somewhere_to_make_it() {
        let root = std::env::temp_dir().join(format!("muxel-workflow-claim-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let dir = CloudDir::new(&root);
        let unmarked = || Settings {
            workflows_saved: false,
            ..Settings::default()
        };

        // Marked already: nothing is asked for.
        let mut s = Settings::default();
        claim_workflows_mark(&mut s, Some(&dir));
        assert!(s.workflows_saved && !dir.workflow_recheck_requested());
        // Not marked: asked for first, then claimed.
        let mut s = unmarked();
        claim_workflows_mark(&mut s, Some(&dir));
        assert!(s.workflows_saved && dir.workflow_recheck_requested());
        // Not marked and nowhere to ask: there is no sync to look, so claimed.
        let mut s = unmarked();
        claim_workflows_mark(&mut s, None);
        assert!(s.workflows_saved);
        // Not marked and the request cannot be written: left off.
        let blocked = root.join("blocked");
        std::fs::write(&blocked, b"a file").unwrap();
        let mut s = unmarked();
        claim_workflows_mark(&mut s, Some(&CloudDir::new(&blocked)));
        assert!(!s.workflows_saved);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_request_is_met_only_by_a_cycle_that_checked_and_then_saved_its_state() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let checked = || Output {
                        workflows_rechecked: true,
                        ..Output::default()
                    };
                    let dir = CloudDir::new(&muxel_store::data_dir().unwrap());
                    dir.request_workflow_recheck().unwrap();

                    // A cycle that did not check, however it went.
                    finish(app, Output::default(), cx);
                    assert!(requested());
                    // One that checked, but was dropped: sync was paused or signed
                    // out while it ran.
                    app.settings.cloud.enabled = true;
                    app.cloud.phase = CloudPhase::SignedOut;
                    app.finish_cycle_with(checked(), cx);
                    assert!(requested());
                    // One that checked, whose state could not be saved.
                    let state = dir.root().join("state.json");
                    let _ = std::fs::remove_file(&state);
                    std::fs::create_dir_all(&state).unwrap();
                    finish(app, checked(), cx);
                    assert!(requested());
                    std::fs::remove_dir(&state).unwrap();
                    // One that checked and saved it.
                    finish(app, checked(), cx);
                    assert!(!requested());
                    assert!(state.is_file());
                })
                .unwrap();
        });
    }

    // --- A workflow that disappears while this window has it ---

    /// A run file for `id`, as a run of it leaves one.
    fn leave_a_run_file(app: &MuxelApp, id: Uuid) -> PathBuf {
        let store = app.workflow_engine.as_ref().expect("an engine").store();
        store.save_runs(&WorkflowRunFile::new(id)).unwrap();
        let path = store.run_file_path(id);
        assert!(path.exists());
        path
    }

    #[test]
    fn a_workflow_that_disappears_loses_its_run_file_at_the_next_tick_and_nothing_else_does() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let other = second(&first);
                    app.workflows.push(other.clone());
                    // A run file with no workflow in this window's list: not ours.
                    let stranger = Uuid::new_v4();
                    let (kept, going, strange) = (
                        leave_a_run_file(app, other.id),
                        leave_a_run_file(app, first.id),
                        leave_a_run_file(app, stranger),
                    );
                    app.observe_workflows(window, cx);

                    // The same list, a reordered one and an edited one: nothing.
                    assert!(!app.adopt_workflows(app.workflows.clone()));
                    app.observe_workflows(window, cx);
                    let reordered = vec![other.clone(), first.clone()];
                    assert!(app.adopt_workflows(reordered));
                    app.observe_workflows(window, cx);
                    let edited = settings_with(app, |list| list[0].prompt = "Edited.".into());
                    app.cloud_adopt_fields(&edited);
                    app.observe_workflows(window, cx);
                    assert!(kept.exists() && going.exists() && strange.exists());

                    // One goes: its file stays until the tick, then it is removed.
                    let without = settings_with(app, |list| list.retain(|w| w.id != first.id));
                    app.cloud_adopt_fields(&without);
                    assert!(going.exists());
                    app.observe_workflows(window, cx);
                    assert!(!going.exists());
                    assert!(
                        kept.exists(),
                        "a workflow that is still here keeps its file"
                    );
                    assert!(strange.exists(), "and so does a file that was never ours");
                    app.observe_workflows(window, cx);
                    assert!(kept.exists() && strange.exists());

                    // One that goes and comes back before the tick keeps its file.
                    let without = settings_with(app, |list| list.clear());
                    app.cloud_adopt_fields(&without);
                    let back = settings_with(app, |list| list.push(other.clone()));
                    app.cloud_adopt_fields(&back);
                    app.observe_workflows(window, cx);
                    assert!(kept.exists());
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_another_window_deleted_from_the_file_loses_its_run_file_too() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let first = set_up(app, CreationPolicy::Allow);
                    let other = second(&first);
                    app.workflows.push(other.clone());
                    app.persist_workflows();
                    let (kept, going) = (
                        leave_a_run_file(app, first.id),
                        leave_a_run_file(app, other.id),
                    );
                    app.observe_workflows(window, cx);
                    assert!(kept.exists() && going.exists());

                    another_window_saves(app, vec![first.clone()]);
                    app.observe_workflows(window, cx);
                    assert_eq!(app.workflows, vec![first]);
                    assert!(!going.exists());
                    assert!(kept.exists());
                })
                .unwrap();
        });
    }
}

// --- Settings → muxel Cloud --------------------------------------------------

mod cloud_page_tests {
    use super::with_app;
    #[cfg(not(target_os = "macos"))]
    use crate::app::cloud_ui::CloudPhase;
    use crate::app::cloud_ui::cloud_held_back_notes;
    use crate::i18n::t;
    use muxel_core::cloud::items::Collection;

    #[test]
    fn the_category_rows_list_workflows_after_loops() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let form = app.form(cx);
                    let labels: Vec<_> = app
                        .cloud_category_rows(&form, cx)
                        .into_iter()
                        .map(|row| row.label)
                        .collect();
                    let expected = [
                        t("Runners"),
                        t("Loops"),
                        t("Workflows"),
                        t("Snippets"),
                        t("Hosts and identities"),
                        t("Appearance"),
                        t("Keybindings"),
                        t("Tasks"),
                    ];
                    assert_eq!(labels, expected);
                })
                .unwrap();
        });
    }

    #[test]
    fn only_a_held_back_collection_with_a_line_of_its_own_is_noted() {
        assert!(cloud_held_back_notes(&[]).is_empty());
        assert_eq!(
            cloud_held_back_notes(&[Collection::Workflows]),
            vec![t(
                "This muxel Cloud server doesn't sync workflows yet. They stay on this computer until it does."
            )]
        );
        assert!(cloud_held_back_notes(&[Collection::Runners]).is_empty());
    }

    /// The page, drawn when signed in, with nothing held back and then with
    /// workflows held back. It skips macOS, where `Root` needs the native window a
    /// test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_cloud_page_draws_with_the_workflows_row_and_the_held_back_note() {
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext};
        use gpui_component::Root;

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-cloud-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| crate::app::MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.cloud.phase = CloudPhase::Ready;
                app.settings.cloud.enabled = true;
                app.toggle_settings(window, cx);
                app.settings_ui.section = crate::settings_view::SettingsSection::Cloud;
                cx.notify();
            })
        });
        draw(&mut visual);
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.cloud.unsupported = vec![Collection::Workflows];
                cx.notify();
            })
        });
        draw(&mut visual);
        // Another collection held back has no line of its own, and adds none.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.cloud.unsupported = vec![Collection::Runners, Collection::Workflows];
                cx.notify();
            })
        });
        draw(&mut visual);

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }
}

// --- Sharing a workflow with the team -----------------------------------------

mod share_tests {
    use super::{set_up, with_app};
    use crate::app::MuxelApp;
    use crate::app::cloud_ui::CloudPhase;
    use muxel_cloud::engine::{TeamSettingWrite, TeamView};
    use muxel_cloud::store::Op;
    use muxel_core::cloud::WorkspaceCloud;
    use muxel_core::cloud::items::{Collection, Resolver, WorkflowItem, extract};
    use muxel_core::control::CreationPolicy;
    use muxel_core::workflow::{
        ChainTrigger, ChainWhen, Isolation, OnPass, ReviewStep, StepAgent, Workflow,
    };
    use serde_json::json;
    use std::collections::HashMap;
    use uuid::Uuid;

    const PROJECT_KEY: &str = "git:github.com/o/widgets";

    /// Work for a team this user has `role` in, and sync as signed in. Returns
    /// the team's id.
    fn bind_team(app: &mut MuxelApp, role: &str) -> Uuid {
        let team = Uuid::new_v4();
        app.workspace.cloud = Some(WorkspaceCloud {
            team_id: team,
            team_name: "Team".into(),
            share_activity: false,
            tasks_enabled: true,
        });
        app.cloud.phase = CloudPhase::Ready;
        app.cloud.teams = vec![TeamView {
            id: team,
            name: "Team".into(),
            role: role.into(),
            ..TeamView::default()
        }];
        team
    }

    /// Say that the team already has a copy of workflow `id`.
    fn team_has(app: &mut MuxelApp, id: Uuid) {
        app.cloud.teams[0]
            .items
            .insert("workflows".into(), vec![(id, json!({}))]);
    }

    /// Two saved workflows that validate, with every field a team copy leaves
    /// out set between them (a workflow cannot have the last two at once): the
    /// first has a project key, runs in the project folder, files tasks and
    /// runs after the second; the second opens draft pull requests.
    fn with_member_fields(app: &mut MuxelApp) -> (Workflow, Workflow) {
        let mut first = set_up(app, CreationPolicy::Allow);
        let preset = app.presets[0].id;
        let mut second = Workflow::new("Second", first.project_id);
        second.prompt = "Tidy the docs.".into();
        second.author.preset_id = Some(preset);
        second.reviews = vec![ReviewStep {
            id: Uuid::new_v4(),
            name: "Look".into(),
            agent: StepAgent {
                preset_id: Some(preset),
                ..StepAgent::default()
            },
            prompt: "Check it.".into(),
        }];
        second.on_pass = OnPass::DraftPr;
        first.project_key = Some(PROJECT_KEY.into());
        first.isolation = Isolation::InPlace;
        first.task_on_changes = true;
        first.after = Some(ChainTrigger {
            workflow_id: second.id,
            when: ChainWhen::Passed,
        });
        app.workflows = vec![first.clone(), second.clone()];
        for workflow in &app.workflows {
            assert!(workflow.validate(&app.presets, &app.workflows).is_empty());
        }
        (first, second)
    }

    /// What is queued for the window that syncs, in order.
    fn queued_shares(app: &MuxelApp) -> Vec<TeamSettingWrite> {
        app.cloud
            .dir()
            .expect("a Cloud folder")
            .peek()
            .into_iter()
            .filter_map(|(_, op)| match op {
                Op::Share(write) => Some(write),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_shared_workflow_is_queued_without_what_each_member_decides() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let (first, second) = with_member_fields(app);
                    let team = bind_team(app, "owner");

                    // What nothing clearing them would send does have them set.
                    let carry = HashMap::new();
                    let resolver = Resolver {
                        presets: &app.presets,
                        projects: &[],
                        carry: &carry,
                    };
                    let raw: Vec<WorkflowItem> =
                        extract(&app.settings_base(), &resolver, &[Collection::Workflows])
                            .into_iter()
                            .map(|local| serde_json::from_value(local.data).unwrap())
                            .collect();
                    assert_eq!(raw[0].project_key.as_deref(), Some(PROJECT_KEY));
                    assert_eq!(raw[0].isolation, Isolation::InPlace);
                    assert!(raw[0].task_on_changes);
                    assert_eq!(
                        raw[0].after.as_ref().map(|a| a.workflow_id),
                        Some(second.id)
                    );
                    assert_eq!(raw[1].on_pass, OnPass::DraftPr);

                    app.share_with_team(Collection::Workflows, first.id, true, cx);
                    app.share_with_team(Collection::Workflows, second.id, true, cx);
                    let shares = queued_shares(app);
                    assert_eq!(shares.len(), 2);
                    for (share, saved) in shares.iter().zip([&first, &second]) {
                        assert_eq!(share.team, team);
                        assert_eq!(share.collection, Collection::Workflows);
                        assert_eq!(share.id, saved.id);
                        let item: WorkflowItem =
                            serde_json::from_value(share.data.clone().expect("a share")).unwrap();
                        assert_eq!(item.project_key, None);
                        assert_eq!(item.isolation, Isolation::default());
                        assert_eq!(item.on_pass, OnPass::default());
                        assert!(!item.task_on_changes);
                        assert_eq!(item.after, None);
                        // The rest goes as saved.
                        assert_eq!(item.name, saved.name);
                        assert_eq!(item.prompt, saved.prompt);
                        assert_eq!(item.author.preset_name.as_deref(), Some("Claude"));
                        assert_eq!(item.reviews.len(), saved.reviews.len());
                    }

                    // Stopping the share sends a deletion, nothing more.
                    app.share_with_team(Collection::Workflows, first.id, false, cx);
                    let shares = queued_shares(app);
                    assert_eq!(shares.len(), 3);
                    assert_eq!(shares[2].id, first.id);
                    assert_eq!(shares[2].data, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn what_is_shared_is_the_saved_workflow_not_the_draft() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let (first, _) = with_member_fields(app);
                    bind_team(app, "owner");
                    app.open_workflow_editor(first.id, window, cx);
                    app.edit_workflow(cx, |draft| draft.prompt = "Typed, not saved.".into());
                    assert_eq!(
                        app.settings_ui.wf_draft.as_ref().map(|d| d.prompt.as_str()),
                        Some("Typed, not saved.")
                    );

                    app.share_with_team(Collection::Workflows, first.id, true, cx);
                    let shares = queued_shares(app);
                    assert_eq!(shares.len(), 1);
                    let item: WorkflowItem =
                        serde_json::from_value(shares[0].data.clone().unwrap()).unwrap();
                    assert_eq!(item.prompt, first.prompt);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_workflow_with_problems_is_not_offered_or_queued_but_can_stop_being_shared() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let (first, _) = with_member_fields(app);
                    let id = first.id;
                    bind_team(app, "owner");
                    let buttons = |app: &MuxelApp, cx: &mut gpui::Context<MuxelApp>| {
                        app.share_actions(Collection::Workflows, id, cx).len()
                    };

                    // Nothing wrong: "Share with…", and with a copy there also
                    // "Stop sharing".
                    assert_eq!(buttons(app, cx), 1);
                    team_has(app, id);
                    assert_eq!(buttons(app, cx), 2);

                    // The saved workflow has no prompt now.
                    app.workflows[0].prompt.clear();
                    assert!(
                        !app.workflows[0]
                            .validate(&app.presets, &app.workflows)
                            .is_empty()
                    );
                    // Shared already: it can still be taken back, not updated.
                    assert_eq!(buttons(app, cx), 1);
                    app.share_with_team(Collection::Workflows, id, true, cx);
                    assert!(queued_shares(app).is_empty(), "nothing is queued");
                    app.share_with_team(Collection::Workflows, id, false, cx);
                    assert_eq!(queued_shares(app).len(), 1);
                    assert_eq!(queued_shares(app)[0].data, None);
                    // Not shared: nothing at all.
                    app.cloud.teams[0].items.clear();
                    assert_eq!(buttons(app, cx), 0);

                    // A workflow that is not saved is not offered either.
                    assert!(
                        app.share_actions(Collection::Workflows, Uuid::new_v4(), cx)
                            .is_empty()
                    );

                    // A member who may not write settings has no buttons.
                    app.workflows[0].prompt = first.prompt.clone();
                    assert_eq!(buttons(app, cx), 1);

                    // A problem with what a team's copy does not carry (here, the
                    // project) does not stand in the way.
                    app.workflows[0].project_id = Uuid::nil();
                    assert_eq!(
                        app.workflows[0].validate(&app.presets, &app.workflows),
                        vec![muxel_core::workflow::WorkflowProblem::NoProject]
                    );
                    assert_eq!(buttons(app, cx), 1);

                    bind_team(app, "member");
                    assert_eq!(buttons(app, cx), 0);
                })
                .unwrap();
        });
    }

    /// The editor, drawn in a window with the settings open on it: the note
    /// that goes with the share buttons is there exactly when they are. It
    /// skips macOS, where `Root` needs the native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_editor_draws_the_share_buttons_only_when_there_is_a_team_and_nothing_to_fix() {
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext};
        use gpui_component::Root;

        let root =
            std::env::temp_dir().join(format!("muxel-workflows-share-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        let note = |visual: &mut VisualTestContext| visual.debug_bounds("workflow share note");

        let first = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let (first, _) = with_member_fields(app);
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.toggle_settings(window, cx);
                app.settings_ui.section = crate::settings_view::SettingsSection::Workflows;
                app.open_workflow_editor(first.id, window, cx);
                cx.notify();
                first
            })
        });

        // No team: the editor has no buttons, and no note.
        draw(&mut visual);
        assert!(note(&mut visual).is_none());

        // A team this user may share with.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                bind_team(app, "owner");
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(note(&mut visual).is_some());

        // A saved workflow with something to fix has none...
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.workflows[0].prompt.clear();
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(note(&mut visual).is_none());

        // ...unless the team has it, when it can be taken back.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                team_has(app, first.id);
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(note(&mut visual).is_some());

        // A member who may not write settings sees nothing of it.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.workflows[0].prompt = first.prompt.clone();
                bind_team(app, "member");
                cx.notify();
            })
        });
        draw(&mut visual);
        assert!(note(&mut visual).is_none());

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }
}

// --- A team's shared workflows -------------------------------------------------

mod team_tests {
    use super::{finished, queued, save_runs, set_up, with_app};
    use crate::app::cloud_ui::CloudPhase;
    use crate::app::libraries_ui::LibraryDialog;
    use crate::app::workflows_host::now_at;
    use crate::app::workflows_labels::shared_status_label;
    use crate::app::workflows_settings::{TeamWorkflowAction, TeamWorkflowLine};
    use crate::app::{ConfirmAction, MuxelApp, NotifKind, Project};
    use gpui::Context;
    use muxel_cloud::engine::TeamView;
    use muxel_cloud::store::Op;
    use muxel_core::RemoteRef;
    use muxel_core::cloud::WorkspaceCloud;
    use muxel_core::cloud::items::Collection;
    use muxel_core::control::{Command, CreationPolicy};
    use muxel_core::library::{
        LibWorkflow, ParsedLibrary, SharedWorkflowState, SharedWorkflowStatus, WorkflowChange,
        WorkflowContent,
    };
    use muxel_core::workflow::run::{InterruptReason, RunRequest, RunTrigger, WorkflowRunFile};
    use muxel_core::workflow::{OnPass, Workflow};
    use serde_json::{Value, json};
    use uuid::Uuid;

    const REVIEW: Uuid = Uuid::from_u128(0x7E);

    /// What the team shares: a workflow with one review, every five minutes.
    fn team_item(name: &str, prompt: &str) -> Value {
        json!({
            "name": name,
            "prompt": prompt,
            "author": { "preset_name": "Claude" },
            "reviews": [{
                "id": REVIEW,
                "name": "Look",
                "agent": { "preset_name": "Claude" },
                "prompt": "Check it.",
            }],
            "schedule": { "trigger": { "kind": "every_minutes", "minutes": 5 } },
        })
    }

    /// The content a member is shown of `team_item`.
    fn content(name: &str, prompt: &str) -> WorkflowContent {
        let item = serde_json::from_value(team_item(name, prompt)).unwrap();
        WorkflowContent::from_item(item).expect("a team workflow").1
    }

    /// Work for a team that this user may read and write settings of.
    fn bind_team(app: &mut MuxelApp) -> Uuid {
        let team = Uuid::new_v4();
        app.workspace.cloud = Some(WorkspaceCloud {
            team_id: team,
            team_name: "Team".into(),
            share_activity: false,
            tasks_enabled: true,
        });
        app.cloud.phase = CloudPhase::Ready;
        app.cloud.teams = vec![TeamView {
            id: team,
            name: "Team".into(),
            role: "owner".into(),
            ..TeamView::default()
        }];
        team
    }

    /// What the team has shared, as the window last heard of it.
    fn team_shares(app: &mut MuxelApp, name: &str, item: Uuid, prompt: &str) {
        app.cloud.teams[0]
            .items
            .insert("workflows".into(), vec![(item, team_item(name, prompt))]);
    }

    /// A window working for a team that shares one workflow, with an open project
    /// and one workflow of its own.
    struct Rig {
        team: Uuid,
        item: Uuid,
        project: Uuid,
        own: Workflow,
    }

    fn rig(app: &mut MuxelApp, cx: &mut Context<MuxelApp>, prompt: &str) -> Rig {
        let own = set_up(app, CreationPolicy::Allow);
        let team = bind_team(app);
        let item = Uuid::new_v4();
        team_shares(app, "Weekly sweep", item, prompt);
        app.sync_team_library(cx);
        Rig {
            team,
            item,
            project: own.project_id,
            own,
        }
    }

    /// Open the dialog, pick the rig's project and confirm.
    fn switch_on(app: &mut MuxelApp, cx: &mut Context<MuxelApp>, rig: &Rig) {
        app.open_workflow_switch_on(rig.team, rig.item, cx);
        app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(rig.project));
        app.confirm_workflow_dialog(cx);
    }

    fn state_of(app: &MuxelApp, rig: &Rig) -> SharedWorkflowState {
        app.library_hub
            .shared_workflow(rig.team, rig.item)
            .cloned()
            .expect("a state")
    }

    fn status_of(app: &MuxelApp, rig: &Rig) -> SharedWorkflowStatus {
        let run_id = state_of(app, rig).run_id;
        app.shared_runtimes()
            .into_iter()
            .find(|shared| shared.workflow.id == run_id)
            .expect("a runtime")
            .status
    }

    /// The shared workflows `config.toml` holds.
    fn on_disk() -> Vec<SharedWorkflowState> {
        let path = muxel_store::settings_path().unwrap();
        muxel_store::try_load_settings_from(&path)
            .unwrap()
            .expect("a settings file")
            .shared_workflows
    }

    fn now() -> u64 {
        now_at(&chrono::Local::now()).clock.now
    }

    fn run_file(app: &MuxelApp, run_id: Uuid) -> WorkflowRunFile {
        app.workflow_engine
            .as_ref()
            .expect("an engine")
            .store()
            .load_runs(run_id)
    }

    /// A run file whose workflow was armed, and last fired, long ago: every slot
    /// since is missed.
    fn long_ago(app: &mut MuxelApp, run_id: Uuid) -> WorkflowRunFile {
        let mut file = WorkflowRunFile::new(run_id);
        file.arm(now() - 7_200);
        save_runs(app, &file);
        app.workflow_engine
            .as_mut()
            .expect("an engine")
            .forget_file(run_id);
        file
    }

    fn running(app: &MuxelApp) -> usize {
        app.workflow_engine
            .as_ref()
            .expect("an engine")
            .running()
            .count()
    }

    fn names(list: &[Workflow]) -> Vec<String> {
        let mut names: Vec<String> = list.iter().map(|w| w.name.clone()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_team_workflow_nobody_switched_on_has_no_card_and_is_offered_in_settings() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    assert!(app.library_hub.shared_workflows.is_empty());
                    assert!(app.shared_runtimes().is_empty());
                    app.refresh_workflows_view(cx);
                    let cards: Vec<Uuid> = app.workflows_ui.files.keys().copied().collect();
                    assert_eq!(cards, vec![rig.own.id], "only the user's own has a card");

                    assert_eq!(
                        app.team_workflow_lines(rig.team),
                        vec![TeamWorkflowLine {
                            item: rig.item,
                            name: "Weekly sweep".into(),
                            said: "Not switched on".into(),
                            action: TeamWorkflowAction::SwitchOn,
                        }]
                    );
                    // Nothing to run, and nothing was saved for it.
                    let lists = app.workflow_lists();
                    assert_eq!(names(&lists.startable), std::slice::from_ref(&rig.own.name));
                    assert_eq!(names(&lists.all), std::slice::from_ref(&rig.own.name));
                    let path = muxel_store::settings_path().unwrap();
                    let saved = muxel_store::try_load_settings_from(&path).ok().flatten();
                    assert!(saved.is_none_or(|settings| settings.shared_workflows.is_empty()));
                })
                .unwrap();
        });
    }

    #[test]
    fn switching_on_through_the_dialog_needs_a_project_and_saves_a_state_that_is_on() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    let Some(LibraryDialog::WorkflowSwitchOn(dialog)) = app.library_dialog.clone()
                    else {
                        panic!("the dialog is open");
                    };
                    // All of what the team shares, and nothing picked for the member.
                    assert_eq!(dialog.shown, content("Weekly sweep", "Sweep the repo."));
                    assert_eq!(dialog.name, "Weekly sweep");
                    assert_eq!(dialog.earlier, None);
                    assert_eq!(dialog.project, None);
                    assert!(dialog.pins.is_empty() && !dialog.draft_pr && !dialog.file_task);
                    assert!(app.any_overlay_open(cx));

                    // No project: refused, and the dialog stays.
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_hub.shared_workflows.is_empty());
                    assert!(app.library_dialog.is_some());
                    // A project that is not open here is not one.
                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(Uuid::new_v4()));
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_hub.shared_workflows.is_empty());
                    // Nor is a remote one: a workflow cannot run there.
                    let mut far = Project::new("far", "/srv/far");
                    far.remote = Some(RemoteRef {
                        host_id: Uuid::new_v4(),
                        remote_root: "/srv/far".into(),
                    });
                    let far = app.workspace.add_project(far);
                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(far));
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_hub.shared_workflows.is_empty());
                    assert!(app.library_dialog.is_some());

                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(rig.project));
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_dialog.is_none());
                    let state = state_of(app, &rig);
                    assert!(state.enabled);
                    assert_eq!(state.project_id, rig.project);
                    assert_eq!(state.approved, content("Weekly sweep", "Sweep the repo."));
                    assert_eq!(state.on_pass, OnPass::Nothing);
                    assert!(!state.task_on_changes && state.pins.is_empty());
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);
                    // Saved at once, under `shared_workflows`.
                    assert_eq!(on_disk(), vec![state.clone()]);
                    // And it has a card now, with its run id.
                    assert!(app.workflows_ui.files.contains_key(&state.run_id));
                    assert_eq!(
                        app.team_workflow_lines(rig.team)[0].action,
                        TeamWorkflowAction::SwitchOff
                    );
                })
                .unwrap();
        });
    }

    #[test]
    fn the_two_choices_are_the_members_and_a_draft_pull_request_needs_a_review() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    app.edit_workflow_dialog(cx, |dialog| {
                        dialog.project = Some(rig.project);
                        dialog.draft_pr = true;
                        dialog.file_task = true;
                    });
                    app.confirm_workflow_dialog(cx);
                    let state = state_of(app, &rig);
                    assert_eq!(state.on_pass, OnPass::DraftPr);
                    assert!(state.task_on_changes);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);

                    // Reviewing it again starts from what the member chose.
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    let Some(LibraryDialog::WorkflowSwitchOn(dialog)) = app.library_dialog.clone()
                    else {
                        panic!("the dialog is open");
                    };
                    assert_eq!(dialog.project, Some(rig.project));
                    assert!(dialog.draft_pr && dialog.file_task);
                    assert_eq!(dialog.earlier, Some(state.approved));

                    // A workflow with no review has nothing to wait for before a pull
                    // request, whatever the dialog says.
                    let mut bare = *dialog;
                    bare.shown.reviews.clear();
                    assert_eq!(bare.blocked_by(&app.presets, &|_| true), None);
                    let (workflow, _) = bare.outcome(&app.presets);
                    assert_eq!(workflow.on_pass, OnPass::Nothing);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_step_whose_agent_is_not_here_needs_a_pick_that_becomes_a_pin() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    // The team's author names an agent this computer lacks.
                    app.cloud.teams[0].items.get_mut("workflows").unwrap()[0].1["author"] =
                        json!({ "preset_name": "Mystery" });
                    app.sync_team_library(cx);
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(rig.project));
                    let blocked = |app: &MuxelApp| {
                        let Some(LibraryDialog::WorkflowSwitchOn(dialog)) = &app.library_dialog
                        else {
                            panic!("the dialog is open");
                        };
                        dialog.blocked_by(&app.presets, &|_| true)
                    };
                    let reason = blocked(app).expect("a reason");
                    assert!(reason.contains("Author"), "{reason}");
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_hub.shared_workflows.is_empty());

                    let claude = app.presets[0].id;
                    app.edit_workflow_dialog(cx, |dialog| dialog.pick(None, claude));
                    assert_eq!(blocked(app), None);
                    app.confirm_workflow_dialog(cx);
                    let state = state_of(app, &rig);
                    assert_eq!(state.pins.len(), 1);
                    assert_eq!(state.pins[0].review, None);
                    assert_eq!(state.pins[0].preset_id, claude);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);
                })
                .unwrap();
        });
    }

    #[test]
    fn switching_on_starts_the_schedule_from_now_so_no_missed_slot_fires() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let run_id = state_of(app, &rig).run_id;
                    // Armed as it was switched on.
                    let armed = run_file(app, run_id).armed_at.expect("armed");
                    assert!(armed.abs_diff(now()) <= 5, "{armed}");

                    // Switched off, and a long while goes by: every slot is missed.
                    app.switch_shared_workflow(rig.team, rig.item, false, cx);
                    let stale = long_ago(app, run_id);
                    let clock = now_at(&chrono::Local::now()).clock;
                    let schedule = content("Weekly sweep", "x").schedule;
                    assert!(
                        schedule.is_due(stale.anchor(), clock),
                        "the control: the old arming would fire at once"
                    );

                    // Reviewed and switched on again: counted from now.
                    switch_on(app, cx, &rig);
                    let file = run_file(app, run_id);
                    assert!(file.armed_at.is_some_and(|at| at.abs_diff(now()) <= 5));
                    assert!(!schedule.is_due(file.anchor(), clock));
                    app.tick_workflows(window, cx);
                    assert_eq!(running(app), 0);
                    assert_eq!(run_file(app, run_id).last_fired, None);
                })
                .unwrap();
        });
    }

    #[test]
    fn what_the_team_changes_switches_it_off_says_what_and_starts_nothing() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let state = state_of(app, &rig);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);
                    let events = app.notifications.len();

                    // The team edits the prompt.
                    team_shares(app, "Weekly sweep", rig.item, "Sweep, then delete things.");
                    app.sync_team_library(cx);

                    let now_state = state_of(app, &rig);
                    assert!(!now_state.enabled);
                    // What the member approved is what stays.
                    assert_eq!(now_state.approved, state.approved);
                    assert_eq!(now_state.run_id, state.run_id);
                    assert_eq!(
                        status_of(app, &rig),
                        SharedWorkflowStatus::Changed(vec![WorkflowChange::Prompt])
                    );
                    // Saved at once.
                    let saved = on_disk();
                    assert_eq!(saved.len(), 1);
                    assert!(!saved[0].enabled);
                    assert_eq!(saved[0].approved, state.approved);
                    // Said, naming what changed.
                    assert_eq!(app.notifications.len(), events + 1);
                    let said = app.notifications.last().unwrap();
                    assert_eq!(said.kind, NotifKind::Error);
                    assert_eq!(
                        said.title,
                        "Team workflow “Weekly sweep” was switched off because its prompt changed. Look it over and switch it on again."
                    );
                    // The card says it too.
                    let runtime = app.shared_runtimes().remove(0);
                    let line = shared_status_label(&runtime.status, &runtime.workflow.reviews);
                    assert!(line.contains("prompt") && line.contains("Changed"), "{line}");
                    // It runs what was approved, switched off.
                    assert_eq!(runtime.workflow.prompt, "Sweep the repo.");
                    assert!(!runtime.workflow.enabled);

                    // A queued request for it starts nothing, in either window's name.
                    let engine = app.workflow_engine.as_ref().unwrap();
                    for trigger in [RunTrigger::Control, RunTrigger::Manual] {
                        let request = RunRequest::Run {
                            workflow: state.run_id,
                            trigger,
                        };
                        engine.store().enqueue_request(&request).unwrap();
                    }
                    assert_eq!(queued(app).len(), 2);
                    app.observe_workflows(window, cx);
                    assert_eq!(running(app), 0);
                    // Run now is refused, with the status as the reason.
                    let events = app.notifications.len();
                    app.run_workflow_now(state.run_id, window, cx);
                    assert_eq!(running(app), 0);
                    assert_eq!(app.notifications.len(), events + 1);
                    let refused = app.notifications.last().unwrap();
                    assert_eq!(refused.kind, NotifKind::Error);
                    assert_eq!(refused.subtitle, line);
                    // And the timer, with every slot missed, starts nothing.
                    let before = long_ago(app, state.run_id);
                    app.tick_workflows(window, cx);
                    app.observe_workflows(window, cx);
                    assert_eq!(running(app), 0);
                    assert_eq!(run_file(app, state.run_id), before);
                    assert!(
                        !app.workflow_engine
                            .as_ref()
                            .unwrap()
                            .awaiting_head(state.run_id)
                    );
                })
                .unwrap();
        });
    }

    #[test]
    fn a_state_the_team_stopped_sharing_or_whose_library_is_not_loaded_cannot_start() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let run_id = state_of(app, &rig).run_id;
                    let startable = |app: &MuxelApp| {
                        app.workflow_lists()
                            .startable
                            .iter()
                            .any(|workflow| workflow.id == run_id)
                    };
                    assert!(startable(app));

                    // The team stops sharing it: the state stays, and cannot run.
                    app.cloud.teams[0].items.clear();
                    app.sync_team_library(cx);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::Gone);
                    assert!(!startable(app));
                    assert!(state_of(app, &rig).enabled);
                    assert_eq!(on_disk().len(), 1);

                    // It is shared again, as it was: it is as it was.
                    team_shares(app, "Weekly sweep", rig.item, "Sweep the repo.");
                    app.sync_team_library(cx);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);

                    // The workspace stops working for the team: its library is hidden.
                    app.workspace.cloud = None;
                    app.sync_team_library(cx);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::Unavailable);
                    assert!(!startable(app));
                    long_ago(app, run_id);
                    app.tick_workflows(window, cx);
                    assert_eq!(running(app), 0);
                    assert_eq!(run_file(app, run_id).last_fired, None);
                    app.run_workflow_now(run_id, window, cx);
                    assert_eq!(running(app), 0);
                    // Its card says so, and still has the means to remove it.
                    let runtime = app.shared_runtimes().remove(0);
                    assert_eq!(
                        shared_status_label(&runtime.status, &runtime.workflow.reviews),
                        "The team's workflows are not loaded here"
                    );
                })
                .unwrap();
        });
    }

    #[test]
    fn a_rename_is_saved_and_switches_nothing_off() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let events = app.notifications.len();
                    team_shares(app, "Monthly sweep", rig.item, "Sweep the repo.");
                    app.sync_team_library(cx);
                    assert_eq!(app.notifications.len(), events);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);
                    assert_eq!(state_of(app, &rig).name, "Monthly sweep");
                    let saved = on_disk();
                    assert_eq!(saved[0].name, "Monthly sweep");
                    assert!(saved[0].enabled);
                })
                .unwrap();
        });
    }

    #[test]
    fn a_dialog_whose_content_is_out_of_date_changes_nothing_and_shows_the_new_version() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(rig.project));

                    // The team changes it while the member looks.
                    team_shares(app, "Weekly sweep", rig.item, "Sweep, then delete things.");
                    app.sync_team_library(cx);
                    app.confirm_workflow_dialog(cx);

                    assert!(
                        app.library_hub.shared_workflows.is_empty(),
                        "what was not shown is not approved"
                    );
                    let Some(LibraryDialog::WorkflowSwitchOn(dialog)) = app.library_dialog.clone()
                    else {
                        panic!("the dialog stays open");
                    };
                    assert!(dialog.changed_meanwhile);
                    assert_eq!(
                        dialog.shown,
                        content("Weekly sweep", "Sweep, then delete things.")
                    );
                    // They look at it again and pick the project again.
                    assert_eq!(dialog.project, None);
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_hub.shared_workflows.is_empty());
                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(rig.project));
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_dialog.is_none());
                    assert_eq!(
                        state_of(app, &rig).approved,
                        content("Weekly sweep", "Sweep, then delete things.")
                    );
                })
                .unwrap();
        });
    }

    #[test]
    fn a_dialog_for_a_workflow_the_team_stopped_sharing_closes_with_a_word() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    app.edit_workflow_dialog(cx, |dialog| dialog.project = Some(rig.project));
                    app.cloud.teams[0].items.clear();
                    app.sync_team_library(cx);
                    let events = app.notifications.len();
                    app.confirm_workflow_dialog(cx);
                    assert!(app.library_dialog.is_none());
                    assert!(app.library_hub.shared_workflows.is_empty());
                    assert_eq!(app.notifications.len(), events + 1);
                    // Nothing opens for what is not there.
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    assert!(app.library_dialog.is_none());
                })
                .unwrap();
        });
    }

    #[test]
    fn switching_off_and_on_again_from_the_card_asks_nothing_and_keeps_the_run_id() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    app.open_workflow_switch_on(rig.team, rig.item, cx);
                    app.edit_workflow_dialog(cx, |dialog| {
                        dialog.project = Some(rig.project);
                        dialog.file_task = true;
                    });
                    app.confirm_workflow_dialog(cx);
                    let first = state_of(app, &rig);

                    app.switch_shared_workflow(rig.team, rig.item, false, cx);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::Off);
                    assert!(!on_disk()[0].enabled);
                    assert!(!app.shared_runtimes()[0].workflow.enabled);

                    let stale = long_ago(app, first.run_id);
                    assert!(stale.armed_at.is_some());
                    app.switch_shared_workflow(rig.team, rig.item, true, cx);
                    assert!(app.library_dialog.is_none(), "nothing changed: no dialog");
                    let again = state_of(app, &rig);
                    assert_eq!(again.run_id, first.run_id);
                    assert!(again.enabled);
                    // With the project and the choices it had.
                    assert_eq!(again.project_id, first.project_id);
                    assert!(again.task_on_changes);
                    assert_eq!(again.approved, first.approved);
                    assert_eq!(status_of(app, &rig), SharedWorkflowStatus::On);
                    assert_eq!(on_disk(), vec![again]);
                    // Armed from now, as the dialog does.
                    let armed = run_file(app, first.run_id).armed_at.expect("armed");
                    assert!(armed.abs_diff(now()) <= 5, "{armed}");

                    // Once the team has changed it, the switch asks.
                    app.switch_shared_workflow(rig.team, rig.item, false, cx);
                    team_shares(app, "Weekly sweep", rig.item, "Sweep, then delete things.");
                    app.sync_team_library(cx);
                    app.switch_shared_workflow(rig.team, rig.item, true, cx);
                    assert!(matches!(
                        app.library_dialog,
                        Some(LibraryDialog::WorkflowSwitchOn(_))
                    ));
                    assert!(!state_of(app, &rig).enabled);
                    let Some(LibraryDialog::WorkflowSwitchOn(dialog)) = app.library_dialog.clone()
                    else {
                        unreachable!()
                    };
                    // It says what changed since the member approved it, and starts
                    // from what they chose then.
                    assert_eq!(dialog.earlier, Some(first.approved.clone()));
                    assert_eq!(dialog.project, Some(rig.project));
                })
                .unwrap();
        });
    }

    #[test]
    fn removing_asks_first_is_refused_during_a_run_and_deletes_its_history() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let run_id = state_of(app, &rig).run_id;
                    let mut file = WorkflowRunFile::new(run_id);
                    file.push_record(finished("Looks good.", 1_700_000_000));
                    save_runs(app, &file);
                    let path = app
                        .workflow_engine
                        .as_ref()
                        .unwrap()
                        .store()
                        .run_file_path(run_id);
                    assert!(path.exists());

                    app.request_remove_shared_workflow(rig.team, rig.item, cx);
                    let pending = app.confirm.as_ref().expect("it asks first");
                    assert!(matches!(
                        pending.action,
                        ConfirmAction::RemoveSharedWorkflow { library, item }
                            if library == rig.team && item == rig.item
                    ));
                    assert!(app.any_overlay_open(cx));
                    assert!(
                        app.library_hub
                            .shared_workflow(rig.team, rig.item)
                            .is_some()
                    );

                    // A run in flight: refused, and nothing is lost.
                    app.run_workflow_now(run_id, window, cx);
                    assert_eq!(running(app), 1);
                    app.run_confirm(window, cx);
                    assert!(
                        app.library_hub
                            .shared_workflow(rig.team, rig.item)
                            .is_some()
                    );
                    assert!(path.exists());
                    assert_eq!(app.notifications.last().unwrap().kind, NotifKind::Error);
                    app.with_workflow_engine(window, cx, |engine, host, _| {
                        engine.stop(host, run_id, InterruptReason::Stopped)
                    });
                    assert_eq!(running(app), 0);

                    // Then it is removed: its state, in the saved settings too, and its
                    // run history.
                    app.request_remove_shared_workflow(rig.team, rig.item, cx);
                    app.run_confirm(window, cx);
                    assert!(
                        app.library_hub
                            .shared_workflow(rig.team, rig.item)
                            .is_none()
                    );
                    assert!(on_disk().is_empty());
                    assert!(!path.exists());
                    assert!(!app.workflows_ui.files.contains_key(&run_id));
                    // The team still shares it: it is offered again.
                    assert_eq!(
                        app.team_workflow_lines(rig.team)[0].action,
                        TeamWorkflowAction::SwitchOn
                    );
                })
                .unwrap();
        });
    }

    /// One shared workflow of each status, and the user's own, all of whose
    /// schedules are long overdue. Returns each one's run id by its name.
    fn every_status(app: &mut MuxelApp, cx: &mut Context<MuxelApp>) -> Vec<(String, Uuid)> {
        let own = set_up(app, CreationPolicy::Allow);
        let team = bind_team(app);
        let project = own.project_id;
        let (on, off, changed, no_agent, invalid) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let gone = Uuid::new_v4();
        let mut mystery = content("No agent", "Sweep.");
        mystery.author.preset = "Mystery".into();
        let mut empty = content("Invalid", "Sweep.");
        empty.prompt.clear();
        let loaded = [
            (on, "On", content("On", "Sweep.")),
            (off, "Off", content("Off", "Sweep.")),
            (
                changed,
                "Changed",
                content("Changed", "Sweep, now with more."),
            ),
            (no_agent, "No agent", mystery),
            (invalid, "Invalid", empty),
        ];
        let parsed = ParsedLibrary {
            workflows: loaded
                .iter()
                .map(|(id, name, content)| LibWorkflow {
                    id: *id,
                    name: name.to_string(),
                    content: content.clone(),
                })
                .collect(),
            ..ParsedLibrary::default()
        };
        app.library_hub
            .set_cloud_library(team, "Team", Some(parsed));
        let state = |library: Uuid, item: Uuid, name: &str, approved: WorkflowContent, enabled| {
            SharedWorkflowState {
                library,
                item,
                name: name.into(),
                run_id: Uuid::new_v4(),
                project_id: project,
                enabled,
                approved,
                pins: Vec::new(),
                on_pass: OnPass::Nothing,
                task_on_changes: false,
            }
        };
        let states = vec![
            state(team, on, "On", content("On", "Sweep."), true),
            state(team, off, "Off", content("Off", "Sweep."), false),
            state(
                team,
                changed,
                "Changed",
                content("Changed", "Sweep."),
                false,
            ),
            state(team, gone, "Gone", content("Gone", "Sweep."), true),
            // Its team's workflows are not loaded here.
            state(
                Uuid::new_v4(),
                Uuid::new_v4(),
                "Unavailable",
                content("Unavailable", "Sweep."),
                true,
            ),
            state(team, no_agent, "No agent", loaded[3].2.clone(), true),
            state(team, invalid, "Invalid", loaded[4].2.clone(), true),
        ];
        let runs: Vec<(String, Uuid)> = states
            .iter()
            .map(|state| (state.name.clone(), state.run_id))
            .collect();
        app.library_hub.shared_workflows = states;
        for (_, run_id) in &runs {
            long_ago(app, *run_id);
        }
        let _ = cx;
        runs
    }

    #[test]
    fn only_a_workflow_that_is_on_or_off_can_be_started_and_only_one_that_is_on_alone() {
        with_app(|cx, window| {
            window
                .update(cx, |app, _, cx| {
                    let runs = every_status(app, cx);
                    let status = |name: &str| {
                        let id = runs.iter().find(|(n, _)| n == name).unwrap().1;
                        app.shared_runtimes()
                            .into_iter()
                            .find(|shared| shared.workflow.id == id)
                            .unwrap()
                            .status
                    };
                    assert_eq!(status("On"), SharedWorkflowStatus::On);
                    assert_eq!(status("Off"), SharedWorkflowStatus::Off);
                    assert!(matches!(
                        status("Changed"),
                        SharedWorkflowStatus::Changed(_)
                    ));
                    assert_eq!(status("Gone"), SharedWorkflowStatus::Gone);
                    assert_eq!(status("Unavailable"), SharedWorkflowStatus::Unavailable);
                    assert!(matches!(
                        status("No agent"),
                        SharedWorkflowStatus::NoAgent { review: None }
                    ));
                    assert!(matches!(
                        status("Invalid"),
                        SharedWorkflowStatus::Invalid(_)
                    ));

                    let own = app.workflows[0].name.clone();
                    let lists = app.workflow_lists();
                    // What may be started by a person, or by nobody.
                    assert_eq!(names(&lists.startable), names_of(&[&own, "Off", "On"]));
                    assert_eq!(names(&lists.unattended), names_of(&[&own, "On"]));
                    // Everything, for what only looks.
                    assert_eq!(
                        names(&lists.all),
                        names_of(&[
                            &own,
                            "Changed",
                            "Gone",
                            "Invalid",
                            "No agent",
                            "Off",
                            "On",
                            "Unavailable",
                        ])
                    );
                    // Only a workflow that is on has its schedule switched on.
                    for workflow in &lists.all {
                        let on = workflow.name == "On";
                        let shared = runs.iter().any(|(_, id)| *id == workflow.id);
                        assert_eq!(workflow.enabled, on && shared, "{}", workflow.name);
                    }

                    // Settings lists the team's five, and the one it stopped sharing.
                    let team = app.settings_team().expect("a team");
                    let lines = app.team_workflow_lines(team);
                    let line = |name: &str| lines.iter().find(|line| line.name == name).unwrap();
                    assert_eq!(lines.len(), 6);
                    assert_eq!(line("On").action, TeamWorkflowAction::SwitchOff);
                    assert_eq!(line("On").said, "Switched on");
                    assert_eq!(line("Off").action, TeamWorkflowAction::SwitchOn);
                    assert_eq!(line("Off").said, "Switched off");
                    assert!(line("Changed").said.contains("Changed by the team"));
                    assert_eq!(line("Changed").action, TeamWorkflowAction::SwitchOn);
                    assert_eq!(line("Gone").action, TeamWorkflowAction::Nothing);
                    assert_eq!(line("Gone").said, "No longer shared by the team");
                })
                .unwrap();
        });
    }

    fn names_of(list: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = list.iter().map(|name| name.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn the_timer_starts_only_a_shared_workflow_that_is_on() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let runs = every_status(app, cx);
                    app.tick_workflows(window, cx);
                    let started: Vec<&str> = runs
                        .iter()
                        .filter(|(_, id)| {
                            app.workflow_engine.as_ref().unwrap().is_running(*id)
                                || run_file(app, *id).last_fired.is_some()
                        })
                        .map(|(name, _)| name.as_str())
                        .collect();
                    assert_eq!(started, ["On"], "the one that is on, and no other");
                    let on = runs.iter().find(|(n, _)| n == "On").unwrap().1;
                    app.with_workflow_engine(window, cx, |engine, host, _| {
                        engine.stop(host, on, InterruptReason::Stopped)
                    });
                })
                .unwrap();
        });
    }

    #[test]
    fn a_queued_request_starts_only_a_shared_workflow_that_is_on() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let runs = every_status(app, cx);
                    let engine = app.workflow_engine.as_ref().unwrap();
                    for (_, id) in &runs {
                        for trigger in [RunTrigger::Control, RunTrigger::Manual] {
                            let request = RunRequest::Run {
                                workflow: *id,
                                trigger,
                            };
                            engine.store().enqueue_request(&request).unwrap();
                        }
                    }
                    app.observe_workflows(window, cx);
                    let started: Vec<&str> = runs
                        .iter()
                        .filter(|(_, id)| app.workflow_engine.as_ref().unwrap().is_running(*id))
                        .map(|(name, _)| name.as_str())
                        .collect();
                    assert_eq!(started, ["On"], "the one that is on, and no other");
                    let on = runs.iter().find(|(n, _)| n == "On").unwrap().1;
                    app.with_workflow_engine(window, cx, |engine, host, _| {
                        engine.stop(host, on, InterruptReason::Stopped)
                    });
                })
                .unwrap();
        });
    }

    #[test]
    fn a_head_check_that_comes_back_after_the_workflow_was_switched_off_starts_nothing() {
        // The control first: left on, the answer starts the run that was due.
        for switched_off in [false, true] {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = rig(app, cx, "Sweep the repo.");
                        // It only runs when the project has changed, so a due slot
                        // waits for the answer to a check of the project's head.
                        app.cloud.teams[0].items.get_mut("workflows").unwrap()[0].1
                            ["only_when_changed"] = json!(true);
                        app.sync_team_library(cx);
                        switch_on(app, cx, &rig);
                        let run_id = state_of(app, &rig).run_id;
                        long_ago(app, run_id);
                        app.tick_workflows(window, cx);
                        let engine = app.workflow_engine.as_ref().unwrap();
                        assert!(engine.awaiting_head(run_id));
                        assert_eq!(running(app), 0);
                        if switched_off {
                            app.switch_shared_workflow(rig.team, rig.item, false, cx);
                        }
                    })
                    .unwrap();
                cx.run_until_parked();
                window
                    .update(cx, |app, window, cx| {
                        app.observe_workflows(window, cx);
                        let run_id = app.library_hub.shared_workflows[0].run_id;
                        let expected = usize::from(!switched_off);
                        assert_eq!(running(app), expected, "switched off: {switched_off}");
                        assert!(!app.workflow_engine.as_ref().unwrap().awaiting_head(run_id));
                        app.with_workflow_engine(window, cx, |engine, host, _| {
                            engine.stop(host, run_id, InterruptReason::Stopped)
                        });
                    })
                    .unwrap();
            });
        }
    }

    #[test]
    fn run_now_is_refused_unless_the_workflow_is_on_or_off_and_says_why() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let runs = every_status(app, cx);
                    for (name, id) in &runs {
                        if name == "On" || name == "Off" {
                            continue;
                        }
                        let events = app.notifications.len();
                        app.run_workflow_now(*id, window, cx);
                        assert_eq!(running(app), 0, "{name}");
                        assert_eq!(app.notifications.len(), events + 1, "{name}");
                        let said = app.notifications.last().unwrap();
                        assert_eq!(said.kind, NotifKind::Error);
                        assert!(said.title.contains(name.as_str()), "{}", said.title);
                        let runtime = app
                            .shared_runtimes()
                            .into_iter()
                            .find(|shared| shared.workflow.id == *id)
                            .unwrap();
                        assert_eq!(
                            said.subtitle,
                            shared_status_label(&runtime.status, &runtime.workflow.reviews)
                        );
                    }
                    // One that is switched off runs what the member approved, by hand.
                    let off = runs.iter().find(|(n, _)| n == "Off").unwrap().1;
                    app.run_workflow_now(off, window, cx);
                    assert!(app.workflow_engine.as_ref().unwrap().is_running(off));
                    app.with_workflow_engine(window, cx, |engine, host, _| {
                        engine.stop(host, off, InterruptReason::Stopped)
                    });
                })
                .unwrap();
        });
    }

    #[test]
    fn a_run_in_flight_when_the_workflow_changes_is_left_to_finish_and_recovery_still_sees_it() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let run_id = state_of(app, &rig).run_id;
                    app.run_workflow_now(run_id, window, cx);
                    assert_eq!(running(app), 1);
                    let run = app
                        .workflow_engine
                        .as_ref()
                        .unwrap()
                        .active(run_id)
                        .unwrap()
                        .workflow()
                        .clone();

                    // The team changes it, and the member switches it off.
                    team_shares(app, "Weekly sweep", rig.item, "Sweep, then delete things.");
                    app.sync_team_library(cx);
                    app.switch_shared_workflow(rig.team, rig.item, false, cx);
                    assert!(matches!(
                        status_of(app, &rig),
                        SharedWorkflowStatus::Changed(_)
                    ));
                    app.tick_workflows(window, cx);
                    app.observe_workflows(window, cx);
                    assert_eq!(running(app), 1, "it is left to finish");
                    let after = app
                        .workflow_engine
                        .as_ref()
                        .unwrap()
                        .active(run_id)
                        .unwrap()
                        .workflow()
                        .clone();
                    assert_eq!(after, run, "and runs what was approved");
                    assert_eq!(after.prompt, "Sweep the repo.");

                    // A run another muxel left in flight is settled even then.
                    app.with_workflow_engine(window, cx, |engine, host, _| {
                        engine.stop(host, run_id, InterruptReason::Stopped)
                    });
                    let mut file = run_file(app, run_id);
                    file.in_flight = Some(
                        serde_json::from_value(json!({
                            "run_id": Uuid::new_v4(),
                            "trigger": "schedule",
                            "started_at": now() - 100,
                            "heartbeat_at": now() - 90,
                            "phase": "author",
                        }))
                        .unwrap(),
                    );
                    save_runs(app, &file);
                    app.workflow_engine.as_mut().unwrap().forget_file(run_id);
                    app.recover_workflows(window, cx);
                    assert!(run_file(app, run_id).in_flight.is_none());
                })
                .unwrap();
        });
    }

    #[test]
    fn what_edits_the_users_own_workflows_does_nothing_for_a_shared_one() {
        with_app(|cx, window| {
            window
                .update(cx, |app, window, cx| {
                    let rig = rig(app, cx, "Sweep the repo.");
                    switch_on(app, cx, &rig);
                    let shared = state_of(app, &rig);
                    let id = shared.run_id;
                    let own = app.workflows.clone();
                    let settings = app.library_hub.shared_workflows.clone();

                    app.delete_workflow(id, cx);
                    assert!(!app.set_workflow_enabled(id, true));
                    app.duplicate_workflow(id, window, cx);
                    app.open_workflow_editor(id, window, cx);
                    app.share_with_team(Collection::Workflows, id, true, cx);
                    assert_eq!(app.workflows, own);
                    assert_eq!(app.library_hub.shared_workflows, settings);
                    assert_eq!(app.settings_ui.selected_workflow, None);
                    assert_eq!(app.settings_ui.wf_error, None);
                    let shares = app
                        .cloud
                        .dir()
                        .expect("a Cloud folder")
                        .peek()
                        .into_iter()
                        .filter(|(_, op)| matches!(op, Op::Share(_)))
                        .count();
                    assert_eq!(shares, 0, "nothing was queued for the team");
                    assert!(app.share_actions(Collection::Workflows, id, cx).is_empty());

                    // `muxel ctl workflow` knows only the user's own.
                    app.settings.control_enabled = true;
                    for name in [id.to_string(), shared.name.clone()] {
                        for command in [
                            Command::WorkflowStatus {
                                workflow: name.clone(),
                                runs: None,
                            },
                            Command::WorkflowRun {
                                workflow: name.clone(),
                            },
                            Command::WorkflowStop {
                                workflow: name.clone(),
                            },
                            Command::WorkflowEnable {
                                workflow: name.clone(),
                                enabled: true,
                            },
                        ] {
                            let error = super::ask(app, command, cx).unwrap_err();
                            assert!(error.message.contains("no workflow matches"), "{error}");
                        }
                    }
                    let listed = super::ask(app, Command::WorkflowList, cx).unwrap();
                    assert_eq!(listed["workflows"].as_array().unwrap().len(), 1);
                    assert!(queued(app).is_empty());
                    assert_eq!(app.library_hub.shared_workflows, settings);
                })
                .unwrap();
        });
    }

    /// The team's section in Settings, the dialog (with the picker of an agent that
    /// is not here) and the cards, drawn. It skips macOS, where `Root` needs the
    /// native window a test window lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_team_section_the_dialog_and_the_cards_draw() {
        use crate::app::hotbar::MainView;
        use crate::settings_view::SettingsSection;
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext};
        use gpui_component::Root;

        let root = std::env::temp_dir().join(format!("muxel-workflows-team-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        // Settings → Workflows, with a team that shares one.
        let rig = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let rig = rig(app, cx, "Sweep the repo.");
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.toggle_settings(window, cx);
                app.settings_ui.section = SettingsSection::Workflows;
                cx.notify();
                rig
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("workflow team section").is_some());
        assert!(visual.debug_bounds("workflow switch-on dialog").is_none());

        // The dialog, over Settings: nothing hides under the native webviews.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.open_workflow_switch_on(rig.team, rig.item, cx);
                assert!(app.any_overlay_open(cx));
            })
        });
        draw(&mut visual);
        let window_size = visual.update(|window, _| window.viewport_size());
        let dialog = visual
            .debug_bounds("workflow switch-on dialog")
            .expect("the dialog is drawn");
        assert!(dialog.size.width > gpui::px(0.0) && dialog.size.height > gpui::px(0.0));
        assert!(dialog.right() <= window_size.width && dialog.bottom() <= window_size.height);

        // With a step whose agent is not here, so that it has a picker, and a
        // longer prompt than the dialog has room for.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let long = "Sweep the repo, and then sweep it again. ".repeat(80);
                let item = &mut app.cloud.teams[0].items.get_mut("workflows").unwrap()[0].1;
                item["author"] = json!({ "preset_name": "Mystery", "model": "opus", "effort": "high", "auto_mode_presses": 2 });
                item["prompt"] = json!(long);
                app.sync_team_library(cx);
                app.open_workflow_switch_on(rig.team, rig.item, cx);
            })
        });
        draw(&mut visual);
        let dialog = visual
            .debug_bounds("workflow switch-on dialog")
            .expect("the dialog is drawn");
        assert!(dialog.right() <= window_size.width && dialog.bottom() <= window_size.height);
        // However long it is, the buttons stay inside it.
        let footer = visual
            .debug_bounds("workflow switch-on footer")
            .expect("the footer is drawn");
        assert!(
            footer.bottom() <= dialog.bottom() + gpui::px(1.0),
            "{footer:?} {dialog:?}"
        );
        assert!(footer.size.height > gpui::px(0.0));
        visual.update(|_, cx| app.update(cx, |app, _| app.library_dialog = None));

        // A workflow that was switched on, then changed by the team, and one the
        // team stopped sharing: each has a card with its team's name.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                team_shares(app, "Weekly sweep", rig.item, "Sweep the repo.");
                app.sync_team_library(cx);
                switch_on(app, cx, &rig);
                app.toggle_settings(window, cx);
                app.set_main_view(MainView::Workflows, window, cx);
                app.refresh_workflows_view(cx);
            })
        });
        draw(&mut visual);
        let run_id = visual.update(|_, cx| state_of(app.read(cx), &rig).run_id);
        let card = |visual: &mut VisualTestContext| {
            let key = run_id.simple();
            let selector: &'static str = format!("workflow card {key}").leak();
            let chip: &'static str = format!("workflow team chip {key}").leak();
            (visual.debug_bounds(selector), visual.debug_bounds(chip))
        };
        let (shown, chip) = card(&mut visual);
        assert!(shown.is_some() && chip.is_some());

        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                team_shares(app, "Weekly sweep", rig.item, "Sweep, then delete things.");
                app.sync_team_library(cx);
            })
        });
        draw(&mut visual);
        let (shown, chip) = card(&mut visual);
        assert!(shown.is_some() && chip.is_some());

        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.cloud.teams[0].items.clear();
                app.sync_team_library(cx);
                assert_eq!(status_of(app, &rig), SharedWorkflowStatus::Gone);
                app.request_remove_shared_workflow(rig.team, rig.item, cx);
            })
        });
        draw(&mut visual);
        let (shown, chip) = card(&mut visual);
        assert!(shown.is_some() && chip.is_some());

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The switch-on dialog of a team's workflow that has commands: the heading
    /// over them, and each command's whole text in a block of its own, as tall as
    /// the text needs and inside the dialog, however long the text. With none, no
    /// heading. It skips macOS, where `Root` needs the native window a test window
    /// lacks.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_dialog_shows_every_command_of_the_workflow_in_full() {
        use crate::settings_view::SettingsSection;
        use crate::theme;
        use gpui::{AppContext as _, TestAppContext, VisualTestContext, px};
        use gpui_component::Root;

        let root = std::env::temp_dir().join(format!("muxel-workflows-dialog-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::register_bundled_themes(cx);
            cx.set_global(theme::UiScale(1.0));
            cx.set_global(theme::UiFontSize(14.0));
            theme::apply_initial_theme("", cx);
        });
        let mut app = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| MuxelApp::new(window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let app = app.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        let rig = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let rig = rig(app, cx, "Sweep the repo.");
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.toggle_settings(window, cx);
                app.settings_ui.section = SettingsSection::Workflows;
                cx.notify();
                rig
            })
        });

        // None: the dialog has no heading for them.
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.open_workflow_switch_on(rig.team, rig.item, cx)
            })
        });
        draw(&mut visual);
        assert!(visual.debug_bounds("workflow switch-on dialog").is_some());
        assert!(
            visual
                .debug_bounds("workflow switch-on commands heading")
                .is_none()
        );
        visual.update(|_, cx| app.update(cx, |app, _| app.library_dialog = None));

        // Three commands: one short, one of several lines, and one long enough
        // to wrap many times over.
        let short = Uuid::from_u128(0xC1);
        let lines = Uuid::from_u128(0xC2);
        let long = Uuid::from_u128(0xC3);
        let script: String = (1..=12)
            .map(|n| format!("echo step {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let wide = "cargo test --workspace -- ".to_string() + &"--nocapture ".repeat(60);
        visual.update(|_, cx| {
            app.update(cx, |app, cx| {
                let item = &mut app.cloud.teams[0].items.get_mut("workflows").unwrap()[0].1;
                item["commands"] = json!([
                    { "id": short, "name": "Install", "command": "npm ci",
                      "before": { "kind": "author" }, "timeout_minutes": 30,
                      "stop_on_failure": true },
                    { "id": lines, "name": "", "command": script,
                      "before": { "kind": "review", "id": REVIEW }, "timeout_minutes": 5,
                      "stop_on_failure": false },
                    { "id": long, "name": "Tests", "command": wide,
                      "before": { "kind": "end" }, "timeout_minutes": 120,
                      "stop_on_failure": false },
                ]);
                app.sync_team_library(cx);
                app.open_workflow_switch_on(rig.team, rig.item, cx);
                let Some(LibraryDialog::WorkflowSwitchOn(dialog)) = app.library_dialog.clone()
                else {
                    panic!("the dialog is open");
                };
                assert_eq!(dialog.shown.commands.len(), 3);
                assert_eq!(dialog.shown.commands[2].command, wide);
            })
        });
        draw(&mut visual);
        let dialog = visual
            .debug_bounds("workflow switch-on dialog")
            .expect("the dialog is drawn");
        assert!(
            visual
                .debug_bounds("workflow switch-on commands heading")
                .is_some()
        );
        let block = |visual: &mut VisualTestContext, id: Uuid| {
            let selector: &'static str = format!("wf-switch-on-command-{}", id.simple()).leak();
            visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("the block of {id} is drawn"))
        };
        let (short, lines, long) = (
            block(&mut visual, short),
            block(&mut visual, lines),
            block(&mut visual, long),
        );
        // Each is inside the dialog's width, wrapped rather than cut.
        for block in [short, lines, long] {
            assert!(block.origin.x >= dialog.origin.x && block.right() <= dialog.right());
            assert!(block.size.width > px(100.0));
        }
        // And as tall as its text: a line to a line, and the long one's many
        // wrapped lines more than the short one's single line, however narrow.
        let line = short.size.height - px(18.0);
        assert!(line > px(10.0), "{short:?}");
        assert!(lines.size.height >= line * 12.0, "{lines:?} {short:?}");
        assert!(
            long.size.height >= short.size.height * 4.0,
            "{long:?} {short:?}"
        );
        // None is cut to a height of its own: the dialog scrolls instead.
        assert!(long.size.height < px(1_000.0));
        assert!(lines.size.height < px(1_000.0));

        drop(visual);
        drop(app);
        drop(cx);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }

    // --- Team workflows that reach this window from elsewhere ---

    /// The team workflows other windows save into `config.toml`, and what this
    /// window does with them. "Another window" is the file rewritten with the
    /// store's save and the workflow store's stamp moved, as `persist_workflows`
    /// does.
    mod shared_sync {
        use super::super::{with_app, with_app_started};
        use super::{Rig, content, on_disk, rig, state_of, switch_on, team_item};
        use crate::app::MuxelApp;
        use gpui::{Context, Window};
        use muxel_core::Settings;
        use muxel_core::library::SharedWorkflowState;
        use muxel_core::workflow::run::WorkflowRunFile;
        use muxel_core::workflow::{OnPass, Workflow};
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        use uuid::Uuid;

        fn config_path() -> PathBuf {
            muxel_store::settings_path().unwrap()
        }

        fn load() -> Settings {
            muxel_store::try_load_settings_from(&config_path())
                .unwrap()
                .expect("a settings file")
        }

        fn stamp_at(path: &Path, secs: u64) {
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }

        /// Say `config.toml` was written at a moment no earlier write of these
        /// tests has had: two writes in one instant can look the same to a stamp.
        fn touch_config() {
            static MOMENT: AtomicU64 = AtomicU64::new(3_000_000_000);
            stamp_at(&config_path(), MOMENT.fetch_add(1, Ordering::SeqCst));
        }

        fn tell_windows(app: &MuxelApp) {
            let engine = app.workflow_engine.as_ref().expect("an engine");
            assert!(engine.store().bump_stamp().is_some());
        }

        /// Another window saves `config.toml` with `change` made to it.
        fn another_window_saves(app: &MuxelApp, change: impl FnOnce(&mut Settings)) {
            let mut settings = load();
            change(&mut settings);
            muxel_store::save_settings_to(&config_path(), &settings).unwrap();
            touch_config();
            tell_windows(app);
        }

        /// The state another window makes when it switches `item` on, made as this
        /// window would make it, with a run id of its own.
        fn their_state(
            app: &MuxelApp,
            rig: &Rig,
            item: Uuid,
            name: &str,
            prompt: &str,
        ) -> SharedWorkflowState {
            let mut hub = app.library_hub.clone();
            hub.switch_on_workflow(
                rig.team,
                item,
                &content(name, prompt),
                rig.project,
                Vec::new(),
                OnPass::Nothing,
                false,
            )
            .expect("switched on");
            hub.shared_workflow(rig.team, item)
                .cloned()
                .expect("a state")
        }

        /// What another window saves when it switches the rig's workflow on.
        fn theirs(app: &MuxelApp, rig: &Rig) -> SharedWorkflowState {
            their_state(app, rig, rig.item, "Weekly sweep", "Sweep the repo.")
        }

        const SECOND: (&str, &str) = ("Daily tidy", "Tidy up.");

        /// The team shares a second workflow, which this window has loaded.
        fn second_item(app: &mut MuxelApp, cx: &mut Context<MuxelApp>) -> Uuid {
            let item = Uuid::new_v4();
            app.cloud.teams[0]
                .items
                .get_mut("workflows")
                .unwrap()
                .push((item, team_item(SECOND.0, SECOND.1)));
            app.sync_team_library(cx);
            item
        }

        /// `config.toml` as it is, down to its stamp.
        fn file_state() -> (String, SystemTime) {
            let path = config_path();
            (
                std::fs::read_to_string(&path).unwrap(),
                std::fs::metadata(&path).unwrap().modified().unwrap(),
            )
        }

        /// Change `config.toml` behind this window's back without moving its stamp
        /// (time and size): a tick that read the file would see the new text.
        fn swap_behind_its_back(app: &MuxelApp, from: &str, to: &str) {
            let path = config_path();
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let swapped = text.replacen(from, to, 1);
            assert_ne!(swapped, text);
            assert_eq!(swapped.len(), text.len());
            std::fs::write(&path, swapped).unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(written)
                .unwrap();
            tell_windows(app);
        }

        /// A run file for `id`, as a run of it leaves one.
        fn leave_a_run_file(app: &MuxelApp, id: Uuid) -> PathBuf {
            let store = app.workflow_engine.as_ref().expect("an engine").store();
            store.save_runs(&WorkflowRunFile::new(id)).unwrap();
            let path = store.run_file_path(id);
            assert!(path.exists());
            path
        }

        /// A window with a team that shares one workflow, whose file holds what it
        /// has saved and which has looked at the file.
        fn settled(app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>) -> Rig {
            let rig = rig(app, cx, "Sweep the repo.");
            app.persist_workflows();
            app.observe_workflows(window, cx);
            rig
        }

        #[test]
        fn a_team_workflow_another_window_switched_on_is_taken_in_by_the_tick_and_every_save_keeps_it()
         {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        assert!(on_disk().is_empty());
                        let theirs = theirs(app, &rig);

                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![theirs.clone()];
                        });
                        // Only the tick brings it in.
                        assert!(app.library_hub.shared_workflows.is_empty());
                        app.observe_workflows(window, cx);
                        assert_eq!(app.library_hub.shared_workflows, vec![theirs.clone()]);
                        // It has its card, and the engine is handed it.
                        assert!(app.workflows_ui.files.contains_key(&theirs.run_id));
                        let lists = app.workflow_lists();
                        assert!(lists.all.iter().any(|w| w.id == theirs.run_id));

                        app.settings.cursor_shape = "bar".into();
                        app.persist_settings();
                        assert_eq!(on_disk(), vec![theirs.clone()]);
                        assert_eq!(load().cursor_shape, "bar");
                        app.persist_library_state();
                        assert_eq!(on_disk(), vec![theirs.clone()]);
                        app.persist_workflows();
                        assert_eq!(on_disk(), vec![theirs.clone()]);
                        app.observe_workflows(window, cx);
                        assert_eq!(app.library_hub.shared_workflows, vec![theirs]);
                    })
                    .unwrap();
            });
        }

        #[test]
        fn a_save_of_library_state_before_the_first_tick_keeps_what_another_window_switched_on() {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        let theirs = theirs(app, &rig);
                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![theirs.clone()];
                        });

                        // This window has not heard of it: its hub is stale.
                        assert!(app.library_hub.shared_workflows.is_empty());
                        app.persist_library_state();
                        assert_eq!(on_disk(), vec![theirs.clone()]);
                        // It was taken in on the way, and the tick has nothing to add.
                        assert_eq!(app.library_hub.shared_workflows, vec![theirs.clone()]);
                        app.observe_workflows(window, cx);
                        assert_eq!(on_disk(), vec![theirs.clone()]);

                        // And so is a save of every setting, as it was before.
                        let more = SharedWorkflowState {
                            item: Uuid::new_v4(),
                            run_id: Uuid::new_v4(),
                            ..theirs.clone()
                        };
                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![theirs.clone(), more.clone()];
                        });
                        app.settings.cursor_shape = "underline".into();
                        app.persist_settings();
                        assert_eq!(on_disk(), vec![theirs, more]);
                    })
                    .unwrap();
            });
        }

        #[test]
        fn a_state_another_window_removed_is_gone_here_and_its_run_file_is_forgotten() {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = rig(app, cx, "Sweep the repo.");
                        switch_on(app, cx, &rig);
                        let state = state_of(app, &rig);
                        let (gone, own) = (
                            leave_a_run_file(app, state.run_id),
                            leave_a_run_file(app, rig.own.id),
                        );
                        app.observe_workflows(window, cx);
                        assert!(gone.exists() && own.exists());
                        assert!(app.workflows_ui.files.contains_key(&state.run_id));

                        another_window_saves(app, |settings| settings.shared_workflows.clear());
                        // The tick reads the file, and its run file goes with it.
                        assert!(gone.exists());
                        app.observe_workflows(window, cx);
                        assert!(app.library_hub.shared_workflows.is_empty());
                        assert!(!app.workflows_ui.files.contains_key(&state.run_id));
                        assert!(!gone.exists());
                        assert!(own.exists(), "the user's own workflow keeps its file");
                        assert_eq!(app.workflows, vec![rig.own.clone()]);

                        // One that goes and comes back before the tick keeps its file.
                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![state.clone()];
                        });
                        assert!(app.reload_workflows_from_config());
                        let kept = leave_a_run_file(app, state.run_id);
                        another_window_saves(app, |settings| settings.shared_workflows.clear());
                        assert!(app.reload_workflows_from_config());
                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![state.clone()];
                        });
                        assert!(app.reload_workflows_from_config());
                        app.observe_workflows(window, cx);
                        assert_eq!(app.library_hub.shared_workflows, vec![state]);
                        assert!(kept.exists());
                    })
                    .unwrap();
            });
        }

        #[test]
        fn this_windows_own_unsaved_change_to_its_team_workflows_is_kept_and_saved_by_its_next_save()
         {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        let item = second_item(app, cx);

                        // A switch-on whose save failed: in the hub, not in the file.
                        let mine = their_state(app, &rig, item, SECOND.0, SECOND.1);
                        app.library_hub.shared_workflows = vec![mine.clone()];
                        assert!(on_disk().is_empty());

                        // Another window then switches the other one on.
                        let theirs = theirs(app, &rig);
                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![theirs.clone()];
                        });
                        app.observe_workflows(window, cx);
                        assert_eq!(app.library_hub.shared_workflows, vec![mine.clone()]);
                        assert_eq!(on_disk(), vec![theirs]);
                        // Nor does a look before a save.
                        assert!(!app.reload_workflows_from_config());
                        assert_eq!(app.library_hub.shared_workflows, vec![mine.clone()]);

                        // Its next save writes its own, and it is not read back.
                        app.persist_workflows();
                        assert_eq!(on_disk(), vec![mine.clone()]);
                        for _ in 0..2 {
                            app.observe_workflows(window, cx);
                        }
                        assert_eq!(app.library_hub.shared_workflows, vec![mine.clone()]);
                        assert_eq!(on_disk(), vec![mine]);
                    })
                    .unwrap();
            });
        }

        /// What `config.toml` and this window hold after a change of a team
        /// workflow: the team workflows `expected`, the workflows `own` and the
        /// setting another window changed, as the window saved them; and that the
        /// window does not read its own write back, though the file is changed
        /// behind its back in a way its stamp cannot tell.
        fn written_and_not_read_back(
            app: &mut MuxelApp,
            window: &mut Window,
            cx: &mut Context<MuxelApp>,
            own: &[Workflow],
            expected: &[SharedWorkflowState],
        ) {
            assert_eq!(on_disk(), expected);
            assert_eq!(app.library_hub.shared_workflows, expected);
            let saved = load();
            assert_eq!(saved.cursor_shape, "bar");
            assert_eq!(saved.workflows, own);
            assert!(saved.workflows_saved);

            swap_behind_its_back(app, "fixer", "fixed");
            assert_ne!(load().workflows, own, "the control: it was changed");
            for _ in 0..2 {
                app.observe_workflows(window, cx);
            }
            assert_eq!(app.workflows, own);
            assert_eq!(app.library_hub.shared_workflows, expected);
            swap_behind_its_back(app, "fixed", "fixer");
        }

        #[test]
        fn a_switch_on_a_switch_off_and_a_remove_write_the_workflow_fields_and_are_not_read_back() {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        let own = app.workflows.clone();
                        // Another window changed a setting that has nothing to do
                        // with workflows, and this one has looked at the file since.
                        another_window_saves(app, |settings| {
                            settings.cursor_shape = "bar".into();
                        });
                        app.observe_workflows(window, cx);
                        assert_ne!(app.settings.cursor_shape, "bar");

                        switch_on(app, cx, &rig);
                        let on = state_of(app, &rig);
                        assert!(on.enabled);
                        written_and_not_read_back(app, window, cx, &own, std::slice::from_ref(&on));

                        app.switch_shared_workflow(rig.team, rig.item, false, cx);
                        let off = state_of(app, &rig);
                        assert!(!off.enabled);
                        assert_eq!(off.run_id, on.run_id);
                        written_and_not_read_back(app, window, cx, &own, &[off]);

                        app.switch_shared_workflow(rig.team, rig.item, true, cx);
                        let again = state_of(app, &rig);
                        assert!(again.enabled);
                        written_and_not_read_back(app, window, cx, &own, &[again]);

                        app.request_remove_shared_workflow(rig.team, rig.item, cx);
                        app.run_confirm(window, cx);
                        assert!(app.library_hub.shared_workflows.is_empty());
                        written_and_not_read_back(app, window, cx, &own, &[]);
                    })
                    .unwrap();
            });
        }

        /// A window that has not ticked since another switched on a second team
        /// workflow makes `change` to the first, after `before`. Both are in the
        /// file afterwards, the second as the other window saved it.
        fn changed_before_the_tick(
            before: impl FnOnce(&mut MuxelApp, &mut Context<MuxelApp>, &Rig),
            change: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>, &Rig),
            after: impl FnOnce(&SharedWorkflowState),
        ) {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        let item = second_item(app, cx);
                        before(app, cx, &rig);
                        let theirs = their_state(app, &rig, item, SECOND.0, SECOND.1);
                        another_window_saves(app, |settings| {
                            settings.shared_workflows.push(theirs.clone());
                        });
                        assert!(app.library_hub.shared_workflow(rig.team, item).is_none());

                        change(app, window, cx, &rig);
                        assert_eq!(
                            app.library_hub.shared_workflow(rig.team, item),
                            Some(&theirs)
                        );
                        let saved = on_disk();
                        assert!(saved.contains(&theirs), "{saved:?}");
                        match saved.iter().find(|state| state.item == rig.item) {
                            Some(first) => {
                                assert_eq!(saved.len(), 2);
                                after(first);
                            }
                            None => assert_eq!(saved, vec![theirs]),
                        }
                    })
                    .unwrap();
            });
        }

        #[test]
        fn switching_off_on_and_removing_are_done_to_the_newest_list() {
            // Off.
            changed_before_the_tick(
                switch_on,
                |app, _, cx, rig| app.switch_shared_workflow(rig.team, rig.item, false, cx),
                |first| assert!(!first.enabled),
            );
            // On again, with no dialog.
            changed_before_the_tick(
                |app, cx, rig| {
                    switch_on(app, cx, rig);
                    app.switch_shared_workflow(rig.team, rig.item, false, cx);
                },
                |app, _, cx, rig| {
                    app.switch_shared_workflow(rig.team, rig.item, true, cx);
                    assert!(app.library_dialog.is_none());
                },
                |first| assert!(first.enabled),
            );
            // On through the dialog.
            changed_before_the_tick(
                |_, _, _| {},
                |app, _, cx, rig| switch_on(app, cx, rig),
                |first| assert!(first.enabled),
            );
            // Removing.
            changed_before_the_tick(
                switch_on,
                |app, window, cx, rig| {
                    app.request_remove_shared_workflow(rig.team, rig.item, cx);
                    app.run_confirm(window, cx);
                    assert!(
                        app.library_hub
                            .shared_workflow(rig.team, rig.item)
                            .is_none()
                    );
                },
                |_| unreachable!("it was removed"),
            );
        }

        #[test]
        fn what_the_team_changes_is_changed_in_the_newest_list_and_saved() {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        let item = second_item(app, cx);
                        switch_on(app, cx, &rig);
                        // Another window switched the second on, and this one has
                        // not heard.
                        let theirs = their_state(app, &rig, item, SECOND.0, SECOND.1);
                        another_window_saves(app, |settings| {
                            settings.shared_workflows.push(theirs.clone());
                        });
                        assert!(app.library_hub.shared_workflow(rig.team, item).is_none());

                        // The team then changes it: this window switches it off.
                        let shared = app.cloud.teams[0].items.get_mut("workflows").unwrap();
                        let entry = shared.iter_mut().find(|(id, _)| *id == item).unwrap();
                        entry.1 = team_item(SECOND.0, "Tidy up, then delete things.");
                        app.sync_team_library(cx);

                        let saved = on_disk();
                        assert_eq!(saved.len(), 2, "{saved:?}");
                        let second = saved.iter().find(|state| state.item == item).unwrap();
                        assert!(!second.enabled);
                        assert_eq!(second.run_id, theirs.run_id);
                        assert_eq!(second.approved, theirs.approved);
                        let first = saved.iter().find(|state| state.item == rig.item).unwrap();
                        assert!(first.enabled);
                        assert_eq!(saved.len(), app.library_hub.shared_workflows.len());
                    })
                    .unwrap();
            });
        }

        // --- Past an older muxel ---

        /// A team workflow state that no library is loaded for.
        fn a_state() -> SharedWorkflowState {
            SharedWorkflowState {
                library: Uuid::from_u128(0x11),
                item: Uuid::from_u128(0x12),
                name: "Weekly sweep".into(),
                run_id: Uuid::from_u128(0x13),
                project_id: Uuid::from_u128(0x14),
                enabled: true,
                approved: content("Weekly sweep", "Sweep the repo."),
                pins: Vec::new(),
                on_pass: OnPass::Nothing,
                task_on_changes: false,
            }
        }

        /// A `config.toml` as one that knows workflows leaves it (`marked`), or as
        /// an older muxel does: with the mark off, and the workflows and the team
        /// workflows it dropped gone.
        fn config_before_start(marked: bool) -> impl FnOnce() {
            move || {
                let mut settings = Settings::default();
                settings
                    .workflows
                    .push(Workflow::new("Nightly", Uuid::from_u128(5)));
                settings.shared_workflows.push(a_state());
                settings.workflows_saved = marked;
                if !marked {
                    settings.workflows.clear();
                    settings.shared_workflows.clear();
                }
                muxel_store::save_settings_to(&config_path(), &settings).unwrap();
            }
        }

        /// An older muxel saves: no workflows, no team workflows, no mark, and the
        /// stamp moves. Nothing is told.
        fn older_muxel_strips() {
            let mut settings = load();
            settings.workflows.clear();
            settings.shared_workflows.clear();
            settings.workflows_saved = false;
            muxel_store::save_settings_to(&config_path(), &settings).unwrap();
            touch_config();
            let stripped = load();
            assert!(stripped.workflows.is_empty() && stripped.shared_workflows.is_empty());
            assert!(!stripped.workflows_saved);
        }

        #[test]
        fn a_window_that_knows_the_lists_puts_its_team_workflows_back_with_its_workflows_and_the_mark()
         {
            with_app_started(config_before_start(true), |cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        app.current_workspace = Some(Uuid::new_v4());
                        let (list, shared) = (
                            app.workflows.clone(),
                            app.library_hub.shared_workflows.clone(),
                        );
                        assert_eq!((list.len(), shared.len()), (1, 1));
                        app.observe_workflows(window, cx);

                        older_muxel_strips();
                        app.observe_workflows(window, cx);
                        let healed = load();
                        assert_eq!(healed.workflows, list);
                        assert_eq!(healed.shared_workflows, shared);
                        assert!(healed.workflows_saved);

                        // It is its own write now: no tick reads it back, or writes again.
                        let written = file_state();
                        for _ in 0..4 {
                            app.observe_workflows(window, cx);
                            app.tick_workflows(window, cx);
                        }
                        assert_eq!(file_state(), written);
                        assert_eq!(app.library_hub.shared_workflows, shared);

                        // Another window removes the state, and this one, which started
                        // with the file's list, takes that in: it held nothing unsaved.
                        another_window_saves(app, |settings| settings.shared_workflows.clear());
                        app.observe_workflows(window, cx);
                        assert!(app.library_hub.shared_workflows.is_empty());
                    })
                    .unwrap();
            });
        }

        #[test]
        fn a_window_starts_out_knowing_the_team_workflows_the_file_held() {
            with_app_started(config_before_start(true), |cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        app.current_workspace = Some(Uuid::new_v4());
                        assert_eq!(app.library_hub.shared_workflows, vec![a_state()]);
                        // Another window removes it before this one has saved anything.
                        // This one holds no change of its own, so it takes that in.
                        another_window_saves(app, |settings| settings.shared_workflows.clear());
                        app.observe_workflows(window, cx);
                        assert!(app.library_hub.shared_workflows.is_empty());
                    })
                    .unwrap();
            });
        }

        #[test]
        fn a_window_that_started_from_an_unmarked_file_writes_no_team_workflows_there() {
            with_app_started(config_before_start(false), |cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        app.current_workspace = Some(Uuid::new_v4());
                        assert!(app.library_hub.shared_workflows.is_empty());
                        // It holds a team workflow and a workflow of its own, which
                        // may be all the file lost, or only some of it.
                        app.library_hub.shared_workflows.push(a_state());
                        app.workflows
                            .push(Workflow::new("Mine", Uuid::from_u128(1)));
                        older_muxel_strips();
                        let stripped = file_state();
                        for _ in 0..3 {
                            app.observe_workflows(window, cx);
                        }
                        assert_eq!(file_state(), stripped);
                        assert!(on_disk().is_empty());
                    })
                    .unwrap();
            });
        }

        // --- Looking at what this window wrote ---

        #[test]
        fn after_a_save_of_library_state_the_file_is_read_once_more_and_then_not_again() {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        let first = app.workflows[0].clone();
                        assert_eq!(first.name, "Nightly test fixer");

                        // The window has looked at the file as it is, so that its own
                        // write cannot be mistaken for it by a tie in the stamp.
                        touch_config();
                        app.observe_workflows(window, cx);
                        // Its stamp is not recorded as read: the file moved from the
                        // window's point of view, though the window moved it.
                        app.persist_library_state();
                        // The one look finds what was changed behind its back, which
                        // shows that the file was read.
                        swap_behind_its_back(app, "fixer", "fixed");
                        app.observe_workflows(window, cx);
                        assert_eq!(app.workflows[0].name, "Nightly test fixed");

                        // And from then on it is not read: nothing is written either.
                        swap_behind_its_back(app, "fixed", "fixer");
                        let quiet = file_state();
                        for _ in 0..4 {
                            app.observe_workflows(window, cx);
                            app.tick_workflows(window, cx);
                        }
                        assert_eq!(app.workflows[0].name, "Nightly test fixed");
                        assert_eq!(file_state(), quiet);
                        assert!(!app.reload_workflows_from_config());

                        // What it saved is what it knows of the file: a team workflow
                        // saved by this alone, and then another window's change to
                        // it, is taken in.
                        let mine =
                            their_state(app, &rig, rig.item, "Weekly sweep", "Sweep the repo.");
                        app.library_hub.shared_workflows = vec![mine.clone()];
                        app.persist_library_state();
                        assert_eq!(on_disk(), vec![mine.clone()]);
                        let mut theirs = mine;
                        theirs.enabled = false;
                        another_window_saves(app, |settings| {
                            settings.shared_workflows = vec![theirs.clone()];
                        });
                        app.observe_workflows(window, cx);
                        assert_eq!(app.library_hub.shared_workflows, vec![theirs]);
                    })
                    .unwrap();
            });
        }

        // --- The pull's merge ---

        #[test]
        fn a_pull_that_reloads_the_file_leaves_its_team_workflows_to_the_tick() {
            with_app(|cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        let rig = settled(app, window, cx);
                        // The first look takes this window's own save as its base.
                        app.tick_cloud(cx);
                        let theirs = theirs(app, &rig);
                        another_window_saves(app, |settings| {
                            settings.theme = "Nord".into();
                            settings.shared_workflows = vec![theirs.clone()];
                        });
                        let dir = app.cloud.dir().expect("a cloud folder");
                        assert!(dir.bump_stamp().is_some());
                        app.tick_cloud(cx);
                        assert_eq!(app.theme, "Nord", "the file was merged");

                        // The merge took in the synced fields only. It did not record
                        // the team workflows as read: they are still there to adopt,
                        // not a change of this window's own that is not saved.
                        assert!(app.library_hub.shared_workflows.is_empty());
                        app.observe_workflows(window, cx);
                        assert_eq!(app.library_hub.shared_workflows, vec![theirs]);
                    })
                    .unwrap();
            });
        }
    }
}

/// Steps whose agent is a real process stopped at a trust menu.
#[cfg(windows)]
mod held_prompt_tests {
    use super::*;
    use crate::app::workflows_host::WorkflowResult;
    use crate::workflow_engine::{Delivery, RunWorkspace, Ticket};
    use muxel_core::workflow::Isolation;
    use muxel_core::workflow::run::{DeliveryFailure, TurnEnd};
    use muxel_core::{EnvVar, InjectionMode, TerminalLaunchReason};
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Run a workflow whose author does `prompt` with the preset `agent` makes
    /// in the project's folder. Returns the workflow and the author's pane.
    fn start(
        cx: &mut TestAppContext,
        main: WindowHandle<MuxelApp>,
        prompt: &str,
        agent: impl FnOnce(&Path) -> AgentPreset,
    ) -> (Uuid, Uuid) {
        main.update(cx, |app, window, cx| {
            let mut workflow = set_up(app, CreationPolicy::Allow);
            let project = app.workspace.project(workflow.project_id).unwrap();
            let dir = project.root_path.clone();
            let preset = agent(&dir);
            workflow.isolation = Isolation::InPlace;
            workflow.prompt = prompt.into();
            workflow.author.preset_id = Some(preset.id);
            app.presets = vec![preset];
            app.workflows = vec![workflow.clone()];
            app.run_workflow_now(workflow.id, window, cx);
            let engine = app.workflow_engine.as_ref().unwrap();
            let ticket = Ticket {
                workflow: workflow.id,
                run: engine.active(workflow.id).unwrap().run_id(),
            };
            app.workflow_inbox.push(WorkflowResult::Delivery {
                ticket,
                delivery: Delivery::Prepared(Ok(RunWorkspace {
                    dir,
                    base_sha: "1234567".into(),
                    worktree: None,
                })),
            });
            app.observe_workflows(window, cx);
            (workflow.id, app.workspace.instances[0].id)
        })
        .unwrap()
    }

    /// Look at the run as the app's timer does until `done` says so.
    fn watch(
        cx: &mut TestAppContext,
        main: WindowHandle<MuxelApp>,
        pane: Uuid,
        done: impl Fn(&mut MuxelApp, &mut Context<MuxelApp>) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            // The PTY is real and the app's timers are not: both have to move.
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            let (done, seen) = main
                .update(cx, |app, window, cx| {
                    app.observe_workflows(window, cx);
                    let done = done(app, cx);
                    let screen = app
                        .terminal_view(pane)
                        .map(|view| view.read(cx).visible_text());
                    (done, (screen, app.failed_launches.clone()))
                })
                .unwrap();
            if done {
                return;
            }
            assert!(Instant::now() < deadline, "it never happened: {seen:?}");
        }
    }

    fn step_ended_at_the_menu(app: &MuxelApp, workflow: Uuid) -> bool {
        let runs = app.workflow_engine.as_ref().unwrap().store();
        runs.load_runs(workflow).last_run().is_some_and(|run| {
            let trust = TurnEnd::NotDelivered(DeliveryFailure::FolderTrust);
            assert_eq!(run.steps[0].end, Some(trust));
            true
        })
    }

    fn exited(app: &MuxelApp, pane: Uuid, cx: &gpui::App) -> bool {
        let view = app.terminal_view(pane).expect("the step's pane stays");
        view.read(cx).exited()
    }

    fn codex_at(program: &Path) -> AgentPreset {
        let mut preset = AgentPreset::codex();
        let program = program.to_string_lossy();
        preset.program = Some(program.strip_prefix(r"\\?\").unwrap_or(&program).into());
        preset
    }

    /// A shell under Codex's name takes the same launch, and its own prompt can
    /// look like the menu.
    fn codex_at_a_trust_menu(dir: &Path) -> AgentPreset {
        let program = dir.join("codex.exe");
        std::fs::copy(std::env::var_os("ComSpec").unwrap(), &program).unwrap();
        let mut preset = codex_at(&program);
        // The shell would run what follows the `/c` in the example path.
        preset.injection = InjectionMode::None;
        preset.env.push(EnvVar {
            key: "PROMPT".into(),
            value: "Trust this folder?$_1. Trust and continue$_2. Quit$_".into(),
        });
        preset
    }

    #[test]
    fn a_step_that_ends_at_a_menu_ends_the_agent_launched_with_its_prompt() {
        const PROMPT: &str = "Fix the flaky test.";
        with_app(|cx, main| {
            let (workflow, pane) = start(cx, main, PROMPT, codex_at_a_trust_menu);
            watch(cx, main, pane, |app, _| {
                step_ended_at_the_menu(app, workflow)
            });
            watch(cx, main, pane, |app, cx| exited(app, pane, cx));
            // Long enough for the app to notice the exit.
            cx.executor().advance_clock(Duration::from_secs(3));
            cx.run_until_parked();
            main.update(cx, |app, window, cx| {
                let alerts: Vec<_> = app.notifications.iter().map(|n| &n.title).collect();
                assert!(
                    !alerts.iter().any(|title| title.contains("unexpectedly")),
                    "{alerts:?}"
                );
                // Restarting the pane opens a plain Codex.
                let reason = TerminalLaunchReason::Restart;
                app.terminals.remove(&pane);
                let token = app
                    .reserve_admitted_spawn(pane, reason, window, cx)
                    .unwrap();
                let (_, spec, _) = app
                    .prepare_resolved_terminal_spawn(pane, token, reason, None, cx)
                    .unwrap();
                assert!(spec.startup_argument.is_none() && spec.startup_input.is_none());
                assert!(!spec.args.iter().any(|arg| arg.contains(PROMPT)));
            })
            .unwrap();
        });
    }

    /// The prompt drawn on the screen looks the same as the menu it quotes, and
    /// that agent may be working.
    #[test]
    fn a_step_whose_prompt_quotes_a_menu_is_not_ended_by_one() {
        with_app(|cx, main| {
            let prompt = "Reword the 'Trust this folder?' menu.";
            let (workflow, pane) = start(cx, main, prompt, codex_at_a_trust_menu);
            watch(cx, main, pane, |app, cx| {
                let agent = Some(short_id(pane));
                let status = ask(app, Command::Status { agent }, cx).unwrap();
                status["prompt_delivery"]["blocked_by"] == "folder_trust"
            });
            let looks = std::cell::Cell::new(0);
            watch(cx, main, pane, |app, cx| {
                looks.set(looks.get() + 1);
                let engine = app.workflow_engine.as_ref().unwrap();
                assert!(engine.is_running(workflow) && !exited(app, pane, cx));
                looks.get() == 20
            });
        });
    }

    #[test]
    fn a_step_that_ends_at_a_menu_leaves_an_agent_its_prompt_was_never_given_to() {
        with_app(|cx, main| {
            let (workflow, pane) = start(cx, main, "Fix the flaky test.", |dir| {
                let program = dir.join("codex.cmd");
                let menu = "@echo Trust this folder?\r\n@echo 1. Trust and continue\r\n@echo 2. Quit\r\n@more\r\n";
                std::fs::write(&program, menu).unwrap();
                codex_at(&program)
            });
            watch(cx, main, pane, |app, _| {
                step_ended_at_the_menu(app, workflow)
            });
            let looks = std::cell::Cell::new(0);
            watch(cx, main, pane, |app, cx| {
                looks.set(looks.get() + 1);
                assert!(!exited(app, pane, cx));
                looks.get() == 20
            });
        });
    }
}
