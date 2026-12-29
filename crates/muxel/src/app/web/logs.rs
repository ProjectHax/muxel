//! Shared memory, finished work and reminders for a browser.

use super::super::reminders_ui::utc_now;
use super::super::{MuxelApp, now_secs};
use super::ask::Did;
use super::files::Wanted;
use crate::accomplishments_view::{OverviewProject, local_now_secs};
use crate::i18n::t;
use crate::integrations;
use gpui::Context;
use muxel_core::accomplishments::{self, Accomplishment};
use muxel_core::memory::{self, MemoryEntry};
use muxel_core::reminders::{self, FixedZone, LocalZone, Zone as _};
use muxel_web::{self as web, Ask, MemoryEdit, ReminderAct, Told};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A page that shows a log asks for it more often than this.
const LOOKS_FOR: Duration = Duration::from_secs(15);

/// When a browser last looked at the logs of all projects.
#[derive(Default)]
pub(super) struct Looked {
    accomplishments: Option<Instant>,
    reminders: Option<Instant>,
}

/// Whether nobody has looked for a while, and that somebody does now.
fn anew(looked: &mut Option<Instant>) -> bool {
    let before = looked.replace(Instant::now());
    before.is_none_or(|before| before.elapsed() > LOOKS_FOR)
}

impl super::Web {
    /// Whether a browser shows every project's finished work.
    pub(in super::super) fn shows_accomplishments(&self) -> bool {
        let looked = self.looked.accomplishments;
        !self.browsers.is_empty() && looked.is_some_and(|at| at.elapsed() <= LOOKS_FOR)
    }
}

impl MuxelApp {
    /// What a browser asks about logs. Gives back what is about something else.
    pub(super) fn web_look_at_logs(
        &mut self,
        ask: Ask,
        cx: &mut Context<Self>,
    ) -> Result<Result<Wanted, String>, Ask> {
        Ok(match ask {
            Ask::Memory { project } => self.web_memory(project, None),
            Ask::EditMemory { project, edit } => self.web_memory(project, Some(edit)),
            Ask::Accomplishments => {
                if anew(&mut self.web.looked.accomplishments) {
                    self.refresh_all_accomplishments(cx);
                }
                let shown = self.accomplishments_snapshot();
                let log = |project: OverviewProject| web::AccomplishmentLog {
                    project: project.id,
                    entries: project.entries,
                    error: project.error,
                    loading: project.loading,
                };
                let shown = web::Accomplishments {
                    days: shown.retention_days,
                    projects: shown.projects.into_iter().map(log).collect(),
                };
                Ok(Wanted::new(move || Ok(Told::Accomplishments(shown))))
            }
            Ask::Reminders => {
                if anew(&mut self.web.looked.reminders) {
                    self.refresh_all_reminders(cx);
                }
                let shown = self.web_reminders();
                Ok(Wanted::new(move || Ok(Told::Reminders(shown))))
            }
            other => return Err(other),
        })
    }

    /// The memory of project `pid`, after `edit` if there is one. Looking tidies the
    /// file as it does on the desktop.
    fn web_memory(&self, pid: Uuid, edit: Option<MemoryEdit>) -> Result<Wanted, String> {
        let project = self.workspace.project(pid);
        let project = project.ok_or_else(|| t("That project is closed").to_string())?;
        if !project.memory_enabled {
            if edit.is_some() {
                return Err(t("Shared memory is off for this project.").to_string());
            }
            let off = web::Memory {
                on: false,
                entries: Vec::new(),
            };
            return Ok(Wanted::new(move || Ok(Told::Memory(off))));
        }
        let unknown = || t("its SSH host isn't configured").to_string();
        let loc = self.repo_loc(pid).ok_or_else(unknown)?;
        let now = now_secs();
        let edited = edit.is_some();
        let edit = match edit {
            None => None,
            Some(MemoryEdit::TogglePin { id }) => Some(memory::Edit::TogglePin(id)),
            Some(MemoryEdit::Delete { id }) => Some(memory::Edit::Delete(id)),
            Some(MemoryEdit::Add { title, note, tags }) => {
                let title = title.trim();
                if title.is_empty() {
                    return Err(t("Give it a title.").to_string());
                }
                let entry = MemoryEntry::new(title, note.trim(), tags, now);
                Some(memory::Edit::Add(entry))
            }
        };
        let look = Wanted::new(move || {
            let entries = match &edit {
                None => integrations::maintain_memory(&loc, now),
                Some(edit) => integrations::edit_memory(&loc, now, edit),
            };
            let entries = entries.map_err(|error| format!("{error:#}"))?;
            let memory = web::Memory { on: true, entries };
            Ok(match edit {
                None => Told::Memory(memory),
                Some(_) => Told::EditMemory(memory),
            })
        });
        Ok(
            look.then(Box::new(move |app, told, _window, cx| match told {
                // The desktop may have the same memory open.
                Ok(Told::Memory(memory) | Told::EditMemory(memory))
                    if app.memory_pid == Some(pid) =>
                {
                    if app.memory_entries != memory.entries {
                        app.memory_entries = memory.entries.clone();
                        cx.notify();
                    }
                }
                Err(why) if edited => app.ask_about_host_key(None, why, cx),
                _ => {}
            })),
        )
    }

    pub(super) fn web_add_accomplishment(
        &mut self,
        pid: Uuid,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_log_is_on(pid, |project| project.accomplishments_enabled)?;
        let typed = accomplishments::parse_user_input(text);
        let (kind, summary) = typed.ok_or_else(|| t("Say what was done.").to_string())?;
        let entry = Accomplishment::new(kind, summary, None, local_now_secs());
        self.edit_accomplishments(pid, move |entries| entries.push(entry), cx);
        Ok(None)
    }

    pub(super) fn web_delete_accomplishment(
        &mut self,
        pid: Uuid,
        entry: Accomplishment,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_log_is_on(pid, |project| project.accomplishments_enabled)?;
        self.delete_accomplishment(pid, entry, cx);
        Ok(None)
    }

    fn web_log_is_on(
        &self,
        pid: Uuid,
        is_on: fn(&muxel_core::Project) -> bool,
    ) -> Result<(), String> {
        match self.workspace.project(pid) {
            None => Err(t("That project is closed").to_string()),
            Some(project) if !is_on(project) => Err(t("That is off for this project.").to_string()),
            Some(_) if self.repo_loc(pid).is_none() => {
                Err(t("its SSH host isn't configured").to_string())
            }
            Some(_) => Ok(()),
        }
    }

    fn web_reminders(&self) -> web::Reminders {
        let projects = self.reminder_projects().map(|project| {
            let list = self.reminders.lists.get(&project.id);
            let entries = list.map(|list| list.entries.as_slice()).unwrap_or_default();
            web::ReminderList {
                project: project.id,
                entries: entries
                    .iter()
                    .map(|reminder| web::Reminder {
                        id: reminder.id(),
                        due: reminder.due,
                        message: match &reminder.raw {
                            Some(line) => line.clone(),
                            None => reminder.message.clone(),
                        },
                        agent: reminder.agent.clone(),
                    })
                    .collect(),
                error: list.and_then(|list| list.error.clone()),
                loading: !list.is_some_and(|list| list.loaded),
            }
        });
        web::Reminders {
            projects: projects.collect(),
        }
    }

    pub(super) fn web_alarm(&self) -> web::Alarm {
        let ringing = self.reminders.ringing.iter();
        let ringing = ringing.map(|one| web::Ringing {
            project: one.pid,
            id: one.id.clone(),
            due: one.due,
            message: one.message.clone(),
            agent: one.agent.clone(),
        });
        web::Alarm {
            sounding: self.reminders.sounding(),
            ringing: ringing.collect(),
        }
    }

    /// `offset` is how far the browser's clock is from UTC, in seconds: "14:30" is
    /// meant as the user's own clock has it.
    pub(super) fn web_add_reminder(
        &mut self,
        pid: Uuid,
        when: &str,
        message: &str,
        offset: i32,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_log_is_on(pid, |project| project.reminders_enabled)?;
        let now = utc_now();
        let due = match LocalZone.offset_at(now) == offset {
            // This one knows about summer time.
            true => reminders::parse_when(when, now, &LocalZone),
            false => reminders::parse_when(when, now, &FixedZone(offset.clamp(-86_400, 86_400))),
        };
        self.add_reminder_at(pid, due, message, cx)
            .map(|()| None)
            .map_err(|why| why.to_string())
    }

    pub(super) fn web_answer_reminder(
        &mut self,
        pid: Uuid,
        id: String,
        act: ReminderAct,
        cx: &mut Context<Self>,
    ) -> Did {
        self.web_log_is_on(pid, |project| project.reminders_enabled)?;
        match act {
            ReminderAct::Dismiss => self.dismiss_reminder(pid, id, cx),
            // A year at most: it is a number from outside.
            ReminderAct::Snooze { minutes } => {
                let minutes = i64::from(minutes.clamp(1, 525_600));
                self.snooze_reminder(pid, id, minutes, cx)
            }
        }
        Ok(None)
    }
}
