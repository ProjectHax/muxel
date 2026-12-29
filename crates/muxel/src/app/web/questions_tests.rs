//! An agent's question, answered from a browser, with programs that ask one.

use super::super::diff_refresh_tests;
use super::tests::open_with;
use gpui::TestAppContext;
use muxel_core::Project;
use muxel_web::{Answer, Asked, Command};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Draws a question, moves its cursor with the arrow keys and says what was taken.
const ASKS: &str = r#"
stty raw -echo
at=0
row() { [ "$at" = "$1" ] && printf ' \342\235\257 %s\r\n' "$2" || printf '   %s\r\n' "$2"; }
while :; do
  printf '\033[H\033[2J\033]7501;state=blocked:kind=question\007'
  printf 'Trust this folder?\r\n\r\n'
  row 0 'No, exit'; row 1 'Yes'; row 2 'Yes, for all of them'
  printf '\r\nenter to confirm \302\267 esc to cancel\r\n'
  key=$(dd bs=8 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
  case "$key" in
    1b5b42) sleep 0.05; at=$((at + 1));;
    1b5b41) sleep 0.05; at=$((at - 1));;
    0d) break;;
    *) printf 'unexpected %s' "$key"; break;;
  esac
done
printf '\033[H\033[2J\033]7501;state=working\007took %s\r\n' "$at"
sleep 30
"#;

struct Asking<'a> {
    cx: &'a mut TestAppContext,
    main: &'a diff_refresh_tests::Main,
    pane: Uuid,
}

impl Asking<'_> {
    fn asked(&mut self) -> Option<Asked> {
        let pane = self.pane;
        self.main
            .update(self.cx, |app, _, cx| app.web_asked(pane, cx))
    }

    fn screen(&mut self) -> String {
        let pane = self.pane;
        self.main.update(self.cx, |app, _, cx| {
            app.terminals[&pane].read(cx).visible_text()
        })
    }

    fn until(&mut self, what: &str, mut is: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is(self) {
            assert!(Instant::now() < deadline, "never {what}: {}", self.screen());
            std::thread::sleep(Duration::from_millis(5));
            self.cx.executor().advance_clock(Duration::from_millis(50));
            self.cx.run_until_parked();
        }
    }

    fn choose(&mut self, asked: &Asked, choice: usize, label: &str) -> Result<(), String> {
        let (answer, mut heard) = Answer::pair();
        let command = Command::Choose {
            pane: self.pane,
            question: asked.text.clone(),
            choice,
            label: label.to_string(),
        };
        self.main.update(self.cx, |app, _, cx| {
            app.act_for_browser(Uuid::new_v4(), command, answer, cx)
        });
        let mut said = None;
        self.until("answered", |_| {
            said = heard.answer();
            said.is_some()
        });
        said.unwrap().map(drop)
    }
}

fn asking(run: impl FnOnce(Asking)) {
    diff_refresh_tests::with_app(|cx, main, _| {
        let (pane, _session) = main.update(cx, |app, window, cx| {
            let root = muxel_store::data_dir().unwrap().join("project");
            std::fs::create_dir_all(&root).unwrap();
            let pid = app.workspace.add_project(Project::new("Panes", root));
            let args = vec!["-c".to_string(), ASKS.to_string()];
            open_with(app, pid, "/bin/sh", args, Some("claude"), window, cx)
        });
        let mut asking = Asking { cx, main, pane };
        asking.until("asked", |asking| asking.asked().is_some());
        run(asking);
    });
}

#[test]
fn a_question_without_numbers_is_answered_with_the_arrow_keys() {
    asking(|mut asking| {
        let asked = asking.asked().unwrap();
        assert_eq!(asked.text, "Trust this folder?");
        let labels: Vec<&str> = asked.choices.iter().map(|one| one.label.as_str()).collect();
        assert_eq!(labels, ["No, exit", "Yes", "Yes, for all of them"]);
        // It can be wrapped otherwise by now.
        asking.choose(&asked, 2, "Yes, for all\nof them").unwrap();
        asking.until("taken", |asking| asking.screen().contains("took 2"));
        asking.until("over", |asking| asking.asked().is_none());
        let late = asking.choose(&asked, 0, "No, exit").unwrap_err();
        assert_eq!(late, "The question has changed since");
    });
}

#[test]
fn a_choice_that_was_shown_otherwise_is_not_taken() {
    asking(|mut asking| {
        let asked = asking.asked().unwrap();
        let other = Asked {
            text: "Delete this folder?".into(),
            choices: asked.choices.clone(),
        };
        for (question, choice, label) in [
            (&other, 1, "Yes"),
            (&asked, 0, "Yes"),
            (&asked, 1, "No, exit"),
            (&asked, 3, "Yes"),
        ] {
            let refused = asking.choose(question, choice, label).unwrap_err();
            assert_eq!(refused, "The question has changed since");
        }
        assert_eq!(asking.asked(), Some(asked));
    });
}
