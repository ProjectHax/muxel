//! Tasks for a browser.

use super::super::MuxelApp;
use super::super::tasks_ui::{NOTES_SHOWN, assignable, is_stale, now_ms, shared_activity};
use super::ask::Did;
use crate::i18n::t;
use gpui::{Context, Window};
use muxel_cloud::engine::TeamView;
use muxel_cloud::store::TaskHome;
use muxel_core::cloud::roles::Permission;
use muxel_core::cloud::tasks::{self, Actor, PanelTask, ProgressNote};
use muxel_web::{self as web, Person, TaskAct};
use uuid::Uuid;

impl MuxelApp {
    fn there_are_tasks(&self) -> Result<(), String> {
        let there = self.tasks_available().then_some(());
        there.ok_or_else(|| t("Tasks need muxel Cloud, with sync on your plan.").to_string())
    }

    pub(super) fn web_tasks(&self) -> Result<web::Tasks, String> {
        self.there_are_tasks()?;
        let team = self.tasks_team();
        let groups = self.task_groups();
        let rows = |rows: Vec<PanelTask>| rows.iter().map(|row| self.web_task(row)).collect();
        let may_assign = |team: &&TeamView| team.grants().has(Permission::TasksAssign);
        let me = self.cloud.me.as_ref();
        Ok(web::Tasks {
            team: team.map(|team| team.name.clone()),
            may_add_to_team: self.team_for_new_task().is_some(),
            read_only: me.is_some_and(|me| me.entitlements.read_only),
            waiting_for_keys: team.is_some_and(|team| team.waiting_for_keys),
            mine: rows(groups.mine),
            in_progress: rows(groups.in_progress),
            not_started: rows(groups.not_started),
            done: rows(groups.done),
            assignable: team
                .filter(may_assign)
                .into_iter()
                .flat_map(|team| assignable(team).map(|who| self.web_member(team.id, who.user_id)))
                .collect(),
            activity: self
                .activity_team()
                .map(|team| self.web_activity(team, now_ms())),
        })
    }

    fn web_member(&self, team: Uuid, user: Uuid) -> Person {
        Person {
            id: user,
            name: self.member_name(Some(team), user),
        }
    }

    fn web_task(&self, row: &PanelTask) -> web::Task {
        let PanelTask { team, task } = row;
        let grants = team.map(|team| self.grants_in(team));
        let actor = Actor {
            me: self.cloud_me(),
            grants: grants.as_ref(),
        };
        let note = |note: &ProgressNote| web::TaskNote {
            at: note.at_ms,
            by: self.note_author(*team, note),
            text: note.text.clone(),
        };
        web::Task {
            id: task.id,
            title: task.title.clone(),
            body: task.body.trim().to_string(),
            status: task.status,
            percent: task.percent.filter(|_| task.status.is_open()),
            shared: team.is_some(),
            assignee: team.and_then(|team| Some(self.web_member(team, task.assignee?))),
            notes: task
                .progress
                .iter()
                .rev()
                .take(NOTES_SHOWN)
                .map(note)
                .collect(),
            may_change: actor.can_update(task),
            may_take: team.is_some() && actor.can_take(task),
            may_delete: actor.can_delete(task),
        }
    }

    fn web_activity(&self, team: &TeamView, now: u64) -> Vec<web::Activity> {
        let shared = shared_activity(team).into_iter();
        shared
            .map(|one| web::Activity {
                who: self.activity_author(team, one),
                at: one.presence.at_ms,
                stale: is_stale(one, now),
                projects: one
                    .presence
                    .projects
                    .iter()
                    .filter(|project| !project.agents.is_empty())
                    .map(|project| web::ActiveProject {
                        name: project.project_name.clone(),
                        agents: project
                            .agents
                            .iter()
                            .map(|agent| web::ActiveAgent {
                                program: agent.program.clone(),
                                status: agent.status.clone(),
                                branch: agent.branch.clone(),
                                task: agent.task_title.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect()
    }

    pub(super) fn web_add_task(
        &mut self,
        project: Option<Uuid>,
        title: &str,
        to_team: bool,
        cx: &mut Context<Self>,
    ) -> Did {
        self.there_are_tasks()?;
        let title = title.trim();
        if title.is_empty() {
            return Err(t("Give it a title.").to_string());
        }
        if to_team && self.team_for_new_task().is_none() {
            return Err(t("Your team role doesn't allow that.").to_string());
        }
        self.add_task(title.to_string(), project, to_team, cx);
        Ok(None)
    }

    pub(super) fn web_task_act(&mut self, id: Uuid, act: TaskAct, cx: &mut Context<Self>) -> Did {
        self.there_are_tasks()?;
        let did = match act {
            TaskAct::Take => self.try_edit_task(id, cx, tasks::take),
            TaskAct::Assign { to } => {
                if let Some(to) = to
                    && !self.may_be_given(id, to)
                {
                    return Err(t("They can't have that task.").to_string());
                }
                self.try_edit_task(id, cx, move |task, actor, now| {
                    tasks::assign(task, to, actor, now)
                })
            }
            TaskAct::Status { status } => self.try_edit_task(id, cx, move |task, actor, now| {
                tasks::set_status(task, status, actor, now)
            }),
            TaskAct::Note { text } => match text.trim() {
                "" => Ok(()),
                text => self.task_add_note(id, text.to_string(), None, None, cx),
            },
            TaskAct::Delete => self.try_delete_task(id, cx),
        };
        did.map(|()| None).map_err(|why| why.to_string())
    }

    /// Whether `user` is somebody who would see task `id` once it is theirs.
    fn may_be_given(&self, id: Uuid, user: Uuid) -> bool {
        let Some((TaskHome::Team(team), _)) = self.cloud.tasks.find(id) else {
            return false;
        };
        let team = self.cloud.teams.iter().find(|one| one.id == team);
        team.is_some_and(|team| assignable(team).any(|member| member.user_id == user))
    }

    /// Open the toolbar's agent on a task. The browser has project `at` in front, for a
    /// task that names none that is open here.
    pub(super) fn web_start_task(
        &mut self,
        id: Uuid,
        at: Option<Uuid>,
        beside: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        self.there_are_tasks()?;
        let gone = || t("That task no longer exists.").to_string();
        let (_, task) = self.find_task(id).ok_or_else(gone)?;
        let closed = || t("That project is closed").to_string();
        let pid = self.task_project(&task, at).ok_or_else(closed)?;
        let target = self.web_target(pid, beside)?;
        self.opening(Some(pid), cx, |app, cx| {
            app.start_agent_on(&task, pid, target, window, cx);
        })
    }
}
