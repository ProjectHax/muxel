//! Memory, finished work and reminders for a browser, in real files.

use super::super::reminders_ui::{Ringing, utc_now};
use super::files_tests::{There, with_browser};
use muxel_core::accomplishments::AccomplishmentKind;
use muxel_web::{Ask, Command, Memory, MemoryEdit, ProjectOption, Reminder, ReminderAct, Told};

impl There<'_> {
    fn turn_on(&mut self, option: ProjectOption) {
        let project = self.fx.pid;
        self.act(Command::SetProject { project, option });
    }

    fn memory(&mut self) -> Memory {
        let project = self.fx.pid;
        match self.ask(Ask::Memory { project }) {
            Told::Memory(memory) => memory,
            other => panic!("{other:?}"),
        }
    }

    fn remember(&mut self, edit: MemoryEdit) -> Result<Told, String> {
        let project = self.fx.pid;
        self.try_ask(Ask::EditMemory { project, edit })
    }

    fn reminders(&mut self) -> Vec<Reminder> {
        match self.ask(Ask::Reminders) {
            Told::Reminders(mut reminders) => reminders.projects.remove(0).entries,
            other => panic!("{other:?}"),
        }
    }

    fn remind(&mut self, when: &str, message: &str, offset: i32) -> Result<(), String> {
        let (project, when, message) = (self.fx.pid, when.into(), message.into());
        let command = Command::AddReminder {
            project,
            when,
            message,
            offset,
        };
        self.try_to(command).map(|_| ())
    }

    fn log_file(&self, name: &str) -> String {
        std::fs::read_to_string(self.fx.a.path().join(".muxel").join(name)).unwrap()
    }
}

fn add(title: &str) -> MemoryEdit {
    MemoryEdit::Add {
        title: title.into(),
        note: "Run it twice.".into(),
        tags: vec!["build".into()],
    }
}

#[test]
fn a_browser_edits_a_projects_memory() {
    with_browser(|mut there| {
        let off = there.memory();
        assert!(!off.on && off.entries.is_empty());
        assert!(there.remember(add("Slow build")).is_err(), "it is off");
        assert!(!there.fx.a.path().join(".muxel/MEMORY.md").exists());

        there.turn_on(ProjectOption::Memory(true));
        assert!(there.remember(add(" ")).is_err());
        there.remember(add(" Slow build ")).unwrap();
        there.remember(add("Second")).unwrap();
        let memory = there.memory();
        assert_eq!(memory.entries.len(), 2);
        let first = memory.entries.iter().find(|e| e.title == "Slow build");
        let id = first.expect("it was added").id;
        assert!(there.log_file("MEMORY.md").contains("Run it twice."));

        // The desktop has it open.
        let pid = there.fx.pid;
        there
            .main
            .update(there.cx, |app, _, _| app.memory_pid = Some(pid));
        there.remember(MemoryEdit::TogglePin { id }).unwrap();
        assert_eq!(there.memory().entries[0].id, id, "pinned ones come first");
        let shown = |there: &mut There| {
            there
                .main
                .update(there.cx, |app, _, _| app.memory_entries.clone())
        };
        assert!(shown(&mut there)[0].pinned);
        there.remember(MemoryEdit::Delete { id }).unwrap();
        assert_eq!(there.memory().entries.len(), 1);
        assert_eq!(shown(&mut there).len(), 1);
    });
}

#[test]
fn a_browser_logs_finished_work() {
    with_browser(|mut there| {
        let project = there.fx.pid;
        let log = |there: &mut There, text: &str| {
            let text = text.into();
            there.try_to(Command::AddAccomplishment { project, text })
        };
        assert!(log(&mut there, "fix: a leak").is_err(), "it is off");
        there.turn_on(ProjectOption::Accomplishments(true));
        assert!(log(&mut there, "  ").is_err());
        log(&mut there, "fix: a leak").unwrap();
        log(&mut there, "wrote it down").unwrap();
        let entries = |there: &mut There| match there.ask(Ask::Accomplishments) {
            Told::Accomplishments(mut all) => {
                assert_eq!(all.projects.len(), 1);
                all.projects.remove(0).entries
            }
            other => panic!("{other:?}"),
        };
        let all = entries(&mut there);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].kind, AccomplishmentKind::Fix);
        assert_eq!(all[0].summary, "a leak");
        let entry = all[0].clone();
        there.act(Command::DeleteAccomplishment { project, entry });
        assert_eq!(entries(&mut there), all[1..]);
        assert!(!there.log_file("ACCOMPLISHMENTS.md").contains("a leak"));
        // Someone looks at it, so changes to the file show soon.
        there.main.update(there.cx, |app, _, _| {
            assert!(app.web.shows_accomplishments());
        });
    });
}

#[test]
fn a_browsers_reminders_go_by_its_clock() {
    with_browser(|mut there| {
        there.turn_on(ProjectOption::Reminders(true));
        assert!(there.remind("whenever", "stretch", 0).is_err());
        assert!(there.remind("15m", " ", 0).is_err());
        // Five hours and a half ahead of UTC.
        let offset = 19_800;
        there.remind("12:00", "eat", offset).unwrap();
        let all = there.reminders();
        let due = all[0].due.expect("a time");
        assert_eq!((due + i64::from(offset)).rem_euclid(86_400), 12 * 3600);
        assert!(due > utc_now());

        let (project, id) = (there.fx.pid, all[0].id.clone());
        let act = ReminderAct::Snooze { minutes: 60 };
        there.act(Command::Reminder { project, id, act });
        let all = there.reminders();
        let away = all[0].due.expect("a time") - utc_now();
        assert!((3500..=3600).contains(&away), "{away}");

        there.remind("2h", "drink", offset).unwrap();
        assert_eq!(there.reminders().len(), 2);
        let (id, act) = (all[0].id.clone(), ReminderAct::Dismiss);
        there.act(Command::Reminder { project, id, act });
        let left = there.reminders();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].message, "drink");
        assert!(!there.log_file("REMINDERS.md").contains("eat"));
    });
}

#[test]
fn a_reminder_answered_in_a_browser_stops_ringing_everywhere() {
    with_browser(|mut there| {
        there.turn_on(ProjectOption::Reminders(true));
        there.remind("1m", "call back", 0).unwrap();
        let project = there.fx.pid;
        let one = there.reminders().remove(0);
        there.main.update(there.cx, |app, _, _| {
            app.reminders.ringing.push(Ringing {
                pid: project,
                id: one.id.clone(),
                due: one.due.unwrap(),
                message: one.message.clone(),
                agent: None,
            });
            app.reminders.popup = true;
            assert_eq!(app.web_alarm().ringing.len(), 1);
        });
        there.act(Command::DismissReminders);
        there.main.update(there.cx, |app, _, _| {
            assert!(app.web_alarm().ringing.is_empty());
            assert!(!app.reminders.popup);
            assert!(app.front.by_you.is_none(), "nobody pressed a key there");
        });
        assert!(there.reminders().is_empty());
    });
}
