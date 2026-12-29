//! Workflows in a browser.

use super::super::cloud_ui::CloudPhase;
use super::super::workflows_host::now_at;
use super::files_tests::{There, with_browser};
use muxel_cloud::engine::TeamView;
use muxel_core::cloud::WorkspaceCloud;
use muxel_core::library::WorkflowPin;
use muxel_core::workflow::run::{RunRecord, WorkflowRunFile};
use muxel_core::workflow::templates::WorkflowTemplate;
use muxel_core::workflow::{Isolation, OnPass, Workflow};
use muxel_core::{AgentPreset, SavedItem, SavedKind};
use muxel_web::{
    Ask, Choice, Command, Edited, ItemId, Repo, StepState, TeamItem, TeamPicks, TeamWorkflow, Told,
    Tone, WorkflowFrom, WorkflowRuns, Workflows,
};
use serde_json::json;
use uuid::Uuid;

impl There<'_> {
    /// Claude is the only agent, as with settings that were loaded.
    fn only_claude(&mut self) -> Uuid {
        let preset = AgentPreset::claude();
        let id = preset.id;
        self.main.update(self.cx, |app, _, _| {
            app.current_workspace = Some(Uuid::new_v4());
            app.settings.defaults_since = 0;
            app.presets = vec![preset];
        });
        id
    }

    fn workflows(&mut self) -> Workflows {
        match self.ask(Ask::Workflows) {
            Told::Workflows(workflows) => workflows,
            other => panic!("{other:?}"),
        }
    }

    fn new_workflow(&mut self, from: WorkflowFrom) -> Result<Workflow, String> {
        self.try_ask(Ask::NewWorkflow { from })
            .map(|told| match told {
                Told::NewWorkflow(new) => new.workflow,
                other => panic!("{other:?}"),
            })
    }

    fn save_workflow(&mut self, was: Option<&Workflow>, now: &Workflow) -> Result<(), String> {
        let item = |one: &Workflow| SavedItem::Workflow(Box::new(one.clone()));
        let edited = Box::new(Edited {
            was: was.map(item),
            item: item(now),
            args: None,
            password: None,
        });
        self.try_to(Command::SaveItem { edited }).map(|_| ())
    }

    /// One that can run, saved.
    fn saved_workflow(&mut self) -> Workflow {
        let project = self.fx.pid;
        let mut new = self
            .new_workflow(WorkflowFrom::Nothing { project })
            .unwrap();
        new.name = "Sweep".into();
        new.prompt = "Look around.".into();
        self.save_workflow(None, &new).unwrap();
        self.main.update(self.cx, |app, _, _| {
            app.workflows.last().expect("it was saved").clone()
        })
    }

    fn runs(&mut self, workflow: Uuid) -> WorkflowRuns {
        match self.ask(Ask::WorkflowRuns { workflow }) {
            Told::WorkflowRuns(runs) => runs,
            other => panic!("{other:?}"),
        }
    }

    fn read_team(&mut self, of: TeamItem) -> TeamWorkflow {
        match self.ask(Ask::TeamWorkflow { of }) {
            Told::TeamWorkflow(shown) => *shown,
            other => panic!("{other:?}"),
        }
    }

    /// The team has a workflow with this prompt, and this window has heard of it.
    fn team_shares(&mut self, of: TeamItem, prompt: &str) {
        let shared = json!({
            "name": "Weekly",
            "prompt": prompt,
            "author": { "preset_name": "Someone else's" },
            "reviews": [{
                "id": Uuid::from_u128(5),
                "name": "Look",
                "agent": { "preset_name": "Claude" },
                "prompt": "Check it.",
            }],
            "schedule": { "trigger": { "kind": "every_minutes", "minutes": 5 } },
        });
        self.main.update(self.cx, |app, _, cx| {
            app.workspace.cloud = Some(WorkspaceCloud {
                team_id: of.library,
                team_name: "Team".into(),
                share_activity: false,
                tasks_enabled: true,
            });
            app.cloud.phase = CloudPhase::Ready;
            app.cloud.teams = vec![TeamView {
                id: of.library,
                name: "Team".into(),
                role: "owner".into(),
                items: [("workflows".into(), vec![(of.item, shared)])]
                    .into_iter()
                    .collect(),
                ..TeamView::default()
            }];
            app.sync_team_library(cx);
        });
    }
}

#[test]
fn a_browser_writes_and_switches_workflows() {
    with_browser(|mut there| {
        let claude = there.only_claude();
        let project = there.fx.pid;
        let empty = there.workflows();
        assert!(empty.cards.is_empty());
        assert_eq!(empty.templates.len(), WorkflowTemplate::ALL.len());
        assert_eq!(empty.agents, [claude]);

        let new = there
            .new_workflow(WorkflowFrom::Nothing { project })
            .unwrap();
        assert_eq!(new.author.preset_id, Some(claude));
        assert!(there.workflows().cards.is_empty(), "it isn't saved yet");
        assert!(there.save_workflow(None, &new).is_err(), "it has no prompt");
        let one = there.saved_workflow();
        let cards = there.workflows().cards;
        assert_eq!(cards.len(), 1);
        assert!(!cards[0].on && cards[0].here && cards[0].can_run);
        assert_eq!(cards[0].steps[0].label, "Claude");
        assert_eq!(cards[0].state, StepState::Idle);

        there.act(Command::SwitchWorkflow {
            id: one.id,
            on: true,
        });
        assert!(there.workflows().cards[0].on);
        let mut late = one.clone();
        late.prompt = "Something else.".into();
        assert!(
            there.save_workflow(Some(&one), &late).is_err(),
            "it was switched on since"
        );

        let copy = there.new_workflow(WorkflowFrom::Copy { of: one.id });
        let copy = copy.unwrap();
        assert!(copy.id != one.id && !copy.enabled);
        there.save_workflow(None, &copy).unwrap();
        let from = WorkflowFrom::Template {
            project,
            template: WorkflowTemplate::DocsDriftCheck,
        };
        let template = there.new_workflow(from).unwrap();
        assert_eq!(template.reviews.len(), 1);
        there.save_workflow(None, &template).unwrap();
        assert_eq!(there.workflows().cards.len(), 3);

        let gone = Uuid::new_v4();
        let nowhere = WorkflowFrom::Nothing { project: gone };
        assert!(there.new_workflow(nowhere).is_err());
        assert!(there.new_workflow(WorkflowFrom::Copy { of: gone }).is_err());
        let switch = Command::SwitchWorkflow { id: gone, on: true };
        assert!(there.try_to(switch).is_err());

        let item = ItemId {
            kind: SavedKind::Workflow,
            id: copy.id,
        };
        there.act(Command::DeleteItem { item });
        assert_eq!(there.answer(Choice::Confirm), "Delete workflow?");
        assert_eq!(there.workflows().cards.len(), 2);
    });
}

#[test]
fn a_browser_reads_what_came_of_the_runs() {
    with_browser(|mut there| {
        there.only_claude();
        let mut one = there.saved_workflow();
        let was = one.clone();
        one.isolation = Isolation::InPlace;
        there.save_workflow(Some(&was), &one).unwrap();
        let now = now_at(&chrono::Local::now()).clock.now;
        let record: RunRecord = serde_json::from_value(json!({
            "id": Uuid::from_u128(9),
            "started_at": now - 200,
            "finished_at": now - 120,
            "outcome": "passed",
            "files_changed": 2,
            "summary": "Tidied up.",
            "pr_url": "javascript:alert(1)",
            "steps": [
                { "kind": "author", "preset_name": "Claude", "model": "opus" },
                {
                    "kind": "command",
                    "command_name": "cargo test",
                    "command_end": { "exited": 0 },
                    "command_output": "all good",
                },
            ],
        }))
        .unwrap();
        there.main.update(there.cx, |app, _, _| {
            let engine = app.workflow_engine.as_mut().expect("an engine");
            let mut file = WorkflowRunFile::new(one.id);
            file.push_record(record);
            engine.store().save_runs(&file).unwrap();
            engine.forget_file(one.id);
        });

        let card = there.workflows().cards.remove(0);
        assert_eq!((card.state, card.runs), (StepState::Passed, 1));
        assert!(card.can_dismiss);
        assert_eq!(card.changes, Some(Repo::Project(there.fx.pid)));
        assert_eq!(card.pull_request, None, "that is no page to open");
        let last = card.last.unwrap();
        assert_eq!(last.tone, Tone::Success);
        assert_eq!(last.facts.len(), 2);
        assert_eq!(last.said.as_deref(), Some("Tidied up."));

        let run = there.runs(one.id).runs.remove(0);
        assert_eq!(run.facts.len(), 3);
        assert!(run.steps[0].text.contains("Claude · opus"));
        assert_eq!(run.steps[0].output, None);
        assert_eq!(run.steps[1].output.as_deref(), Some("all good"));

        there.act(Command::DismissWorkflow { id: one.id });
        let card = there.workflows().cards.remove(0);
        assert_eq!(card.state, StepState::Idle);
        assert!(!card.can_dismiss && card.last.is_some());
        let workflow = Uuid::new_v4();
        assert!(there.try_ask(Ask::WorkflowRuns { workflow }).is_err());
    });
}

#[test]
fn a_teams_workflow_goes_on_as_it_was_read() {
    with_browser(|mut there| {
        let claude = there.only_claude();
        let of = TeamItem {
            library: Uuid::new_v4(),
            item: Uuid::new_v4(),
        };
        there.team_shares(of, "Sweep.");
        let offers = there.workflows().offers;
        assert_eq!((offers.len(), offers[0].of), (1, of));

        let first = there.read_team(of);
        assert_eq!(first.content.prompt, "Sweep.");
        assert_eq!((first.project, &first.changes), (None, &None));
        there.team_shares(of, "Sweep all of it.");
        let project = there.fx.pid;
        // For the author. The review's agent is there.
        let pin = |preset_id| WorkflowPin {
            review: None,
            preset_id,
        };
        let on = |version: &str, agent: Option<Uuid>| Command::SwitchOnTeamWorkflow {
            of,
            picks: Some(TeamPicks {
                version: version.into(),
                project,
                agents: agent.map(pin).into_iter().collect(),
                draft_pr: true,
                file_task: false,
            }),
        };
        assert!(there.try_to(on(&first.version, Some(claude))).is_err());
        let second = there.read_team(of);
        assert!(there.try_to(on(&second.version, None)).is_err(), "no agent");
        assert!(there.workflows().cards.is_empty());
        there.act(on(&second.version, Some(claude)));
        let shown = there.workflows();
        assert!(shown.offers.is_empty());
        assert!(shown.cards[0].on);
        let team = shown.cards[0].team.clone().unwrap();
        assert_eq!((team.of, team.said), (of, None));
        there.main.update(there.cx, |app, _, _| {
            let state = app.library_hub.shared_workflow(of.library, of.item);
            assert_eq!(state.unwrap().on_pass, OnPass::DraftPr);
            assert!(app.library_dialog.is_none(), "nothing opened there");
        });

        // Off and on again, there is nothing new to read.
        let again = Command::SwitchOnTeamWorkflow { of, picks: None };
        there.act(Command::SwitchOffTeamWorkflow { of });
        let team = there.workflows().cards[0].team.clone().unwrap();
        assert!(team.off && team.unchanged && team.said.is_some());
        there.act(again.clone());
        assert!(there.workflows().cards[0].on);

        there.team_shares(of, "Something else.");
        let card = there.workflows().cards.remove(0);
        assert!(!card.on && !card.team.unwrap().unchanged);
        assert!(there.try_to(again).is_err());
        assert!(there.read_team(of).changes.is_some());

        there.act(Command::RemoveTeamWorkflow { of });
        assert_eq!(there.answer(Choice::Confirm), "Remove workflow?");
        let shown = there.workflows();
        assert_eq!((shown.cards.len(), shown.offers.len()), (0, 1));
    });
}
