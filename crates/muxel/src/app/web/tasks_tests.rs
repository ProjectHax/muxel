//! Tasks in a browser.

use super::super::cloud_ui::CloudPhase;
use super::super::tasks_ui::now_ms;
use super::files_tests::{There, with_browser};
use muxel_cloud::api::{Entitlements, Me, MeDevice, MeUser};
use muxel_cloud::engine::{ActivityView, MemberView, TeamView};
use muxel_core::cloud::WorkspaceCloud;
use muxel_core::cloud::activity::{AgentActivity, Presence, ProjectActivity};
use muxel_core::cloud::tasks::{Task, TaskStatus};
use muxel_web::{Ask, Command, TaskAct, Tasks, Told};
use uuid::Uuid;

const ME: Uuid = Uuid::from_u128(1);
const MATE: Uuid = Uuid::from_u128(2);
const BILLING: Uuid = Uuid::from_u128(3);
const TEAM: Uuid = Uuid::from_u128(4);

impl There<'_> {
    /// Signed in, on a plan that has tasks.
    fn has_tasks(&mut self) {
        self.main.update(self.cx, |app, _, _| {
            app.cloud.phase = CloudPhase::Ready;
            app.cloud.sign_in_as(ME);
            app.cloud.me = Some(Me {
                user: MeUser {
                    id: ME,
                    email: "me@example.com".into(),
                    name: "Me".into(),
                },
                device: MeDevice {
                    id: Uuid::from_u128(9),
                    name: "Here".into(),
                },
                entitlements: Entitlements {
                    personal_sync: true,
                    ..Entitlements::default()
                },
                teams: vec![],
            });
        });
    }

    /// The workspace works for a team, in which the user is `role`.
    fn in_team(&mut self, role: &str, tasks: Vec<Task>) {
        let member = |id, name: &str, role: &str| MemberView {
            user_id: id,
            name: name.into(),
            role: role.into(),
            ..MemberView::default()
        };
        let team = TeamView {
            id: TEAM,
            name: "Team".into(),
            role: role.into(),
            members: vec![
                member(ME, "Me", role),
                member(MATE, "Mate", "member"),
                member(BILLING, "Payer", "billing"),
            ],
            activity: vec![ActivityView {
                user_id: MATE,
                device_id: Uuid::from_u128(8),
                presence: Presence {
                    at_ms: now_ms(),
                    device_name: "Laptop".into(),
                    projects: vec![ProjectActivity {
                        project_key: "name:site".into(),
                        project_name: "site".into(),
                        agents: vec![AgentActivity {
                            program: "claude".into(),
                            status: "working".into(),
                            task_title: Some("Theirs".into()),
                            ..AgentActivity::default()
                        }],
                    }],
                },
                updated_at: 0,
            }],
            ..TeamView::default()
        };
        self.main.update(self.cx, |app, _, _| {
            app.workspace.cloud = Some(WorkspaceCloud {
                team_id: TEAM,
                team_name: "Team".into(),
                share_activity: false,
                tasks_enabled: true,
            });
            app.cloud.teams = vec![team];
            app.cloud.tasks.teams.insert(TEAM, tasks);
            // A change is made to what is saved.
            app.cloud
                .dir()
                .unwrap()
                .save_tasks(&app.cloud.tasks)
                .unwrap();
        });
    }

    fn tasks(&mut self) -> Tasks {
        match self.ask(Ask::Tasks) {
            Told::Tasks(tasks) => tasks,
            other => panic!("{other:?}"),
        }
    }

    /// How many the button says there are, if there is a button.
    fn badge(&mut self) -> Option<usize> {
        self.main
            .update(self.cx, |app, _, _| app.web_launcher().tasks)
    }

    fn task(&mut self, task: Uuid, act: TaskAct) -> Result<(), String> {
        self.try_to(Command::Task { task, act }).map(|_| ())
    }

    fn add_task(&mut self, title: &str, to_team: bool) -> Result<(), String> {
        let command = Command::AddTask {
            project: Some(self.fx.pid),
            title: title.into(),
            to_team,
        };
        self.try_to(command).map(|_| ())
    }
}

fn note(text: &str) -> TaskAct {
    TaskAct::Note { text: text.into() }
}

fn status(status: TaskStatus) -> TaskAct {
    TaskAct::Status { status }
}

#[test]
fn a_browser_has_the_users_own_tasks() {
    with_browser(|mut there| {
        assert!(there.try_ask(Ask::Tasks).is_err(), "there is no account");
        assert!(there.add_task("Too early", false).is_err());
        assert_eq!(there.badge(), None);

        there.has_tasks();
        assert_eq!(there.badge(), Some(0));
        assert!(there.add_task("  ", false).is_err());
        assert!(there.add_task("Not a team's", true).is_err());
        there.add_task(" Write it down ", false).unwrap();
        assert_eq!(there.badge(), Some(1));
        let tasks = there.tasks();
        assert!(tasks.team.is_none() && tasks.activity.is_none());
        let [task] = &tasks.mine[..] else {
            panic!("one task");
        };
        assert_eq!(task.title, "Write it down");
        assert!(task.may_change && task.may_delete && !task.may_take && !task.shared);

        let id = task.id;
        there.task(id, note(" ")).unwrap();
        there.task(id, note("Half of it")).unwrap();
        there.task(id, status(TaskStatus::Blocked)).unwrap();
        let assigned = there.task(id, TaskAct::Assign { to: Some(MATE) });
        assert!(assigned.is_err(), "it is the user's own");
        let task = there.tasks().mine.remove(0);
        assert_eq!(task.status, TaskStatus::Blocked);
        assert_eq!(task.notes.len(), 1);
        assert_eq!(task.notes[0].text, "Half of it");

        there.task(id, status(TaskStatus::Done)).unwrap();
        assert_eq!(there.badge(), Some(0));
        assert_eq!(there.tasks().done.len(), 1);
        there.task(id, status(TaskStatus::Todo)).unwrap();
        there.task(id, TaskAct::Delete).unwrap();
        assert!(there.tasks().mine.is_empty());
        assert!(there.task(id, note("Late")).is_err());
    });
}

#[test]
fn a_browser_starts_an_agent_on_a_task() {
    with_browser(|mut there| {
        there.has_tasks();
        there.add_task("Fix the lamp", false).unwrap();
        let task = there.tasks().mine[0].id;
        let project = Some(there.fx.pid);
        let start = |task| Command::StartTask {
            task,
            project,
            beside: None,
        };
        assert!(there.try_to(start(Uuid::from_u128(7))).is_err());
        let pane = there.act(start(task)).expect("it opened a pane");
        there.main.update(there.cx, |app, _, _| {
            assert_eq!(app.workspace.task_links.get(&pane), Some(&task));
            assert_ne!(app.active_instance, Some(pane), "that is the desktop's");
        });
        let task = there.tasks().mine.remove(0);
        assert_eq!(task.status, TaskStatus::InProgress);
    });
}

#[test]
fn a_browser_does_with_a_teams_tasks_what_the_role_allows() {
    with_browser(|mut there| {
        there.has_tasks();
        let mut theirs = Task::new("Theirs", Some(MATE), 1);
        theirs.assignee = Some(MATE);
        let free = Task::new("Free", Some(MATE), 2);
        let (theirs_id, free_id) = (theirs.id, free.id);
        let list = vec![theirs, free];

        there.in_team("member", list.clone());
        let tasks = there.tasks();
        assert_eq!(tasks.team.as_deref(), Some("Team"));
        assert!(tasks.may_add_to_team && tasks.assignable.is_empty());
        assert_eq!(tasks.in_progress[0].assignee.as_ref().unwrap().name, "Mate");
        assert!(tasks.not_started[0].may_take && !tasks.in_progress[0].may_take);
        let activity = tasks.activity.expect("a member sees it");
        assert_eq!(activity[0].who, "Mate · Laptop");
        assert_eq!(
            activity[0].projects[0].agents[0].task.as_deref(),
            Some("Theirs")
        );
        assert!(there.task(theirs_id, TaskAct::Take).is_err());
        assert!(there.task(free_id, TaskAct::Delete).is_err());
        there.task(free_id, TaskAct::Take).unwrap();
        assert_eq!(there.badge(), Some(1));
        assert_eq!(there.tasks().mine[0].id, free_id);

        there.in_team("manager", list);
        let tasks = there.tasks();
        let names: Vec<_> = tasks.assignable.iter().map(|who| &who.name[..]).collect();
        assert_eq!(names, ["you", "Mate"], "one who pays doesn't see tasks");
        let give = |to| TaskAct::Assign { to: Some(to) };
        assert!(there.task(free_id, give(BILLING)).is_err());
        there.task(free_id, give(MATE)).unwrap();
        assert_eq!(there.tasks().in_progress.len(), 2);
        there.task(free_id, TaskAct::Assign { to: None }).unwrap();
        there.task(theirs_id, TaskAct::Delete).unwrap();
        there.add_task("Another", true).unwrap();
        let tasks = there.tasks();
        assert!(tasks.in_progress.is_empty() && tasks.mine.is_empty());
        assert_eq!(tasks.not_started.len(), 2);

        there.in_team("observer", vec![]);
        assert!(there.add_task("Not allowed", true).is_err());
    });
}
