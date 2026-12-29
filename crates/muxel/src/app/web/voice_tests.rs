//! What a browser rings, reads aloud and opens, with real terminals.

use super::super::default_preset_tests::with_app;
use super::super::{AgentStatus, MuxelApp, NotifKind, TerminalView, diff_refresh_tests};
use super::tests::{Said, join, open, open_as};
use gpui::Context;
use muxel_core::{PaneNode, Project, Settings, sound_alert::AlertSound};
use muxel_web::{LinkTo, Sound, ToPage, UpdateStep, reply};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// What `said` rang and notified of since the last time.
fn heard(said: &mut Said) -> (Vec<Sound>, Vec<Option<Uuid>>) {
    let mut rang = Vec::new();
    let mut notes = Vec::new();
    for told in said.all() {
        match told {
            ToPage::Chime { sound } => rang.push(sound),
            ToPage::Notify { note } => notes.push(note.pane),
            _ => {}
        }
    }
    (rang, notes)
}

fn look_at(app: &mut MuxelApp, browser: Uuid, pane: Option<Uuid>, cx: &mut Context<MuxelApp>) {
    app.on_behalf_of(Some(browser), cx, |app, _| app.web_looks_at(pane));
}

fn agent(app: &mut MuxelApp, window: &mut gpui::Window, cx: &mut Context<MuxelApp>) -> Uuid {
    let root = muxel_store::data_dir().unwrap().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let pid = app.workspace.add_project(Project::new("Panes", root));
    let (pane, _) = open_as(app, pid, Some("claude"), window, cx);
    app.workspace.instance_mut(pane).unwrap().program = Some("claude".into());
    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(pane));
    pane
}

#[test]
fn each_browser_is_alerted_about_panes_that_it_does_not_look_at() {
    with_app(&Settings::default(), |app, window, cx| {
        let pane = agent(app, window, cx);
        let (near, mut near_said) = join(app);
        let (_, mut far_said) = join(app);
        look_at(app, near, Some(pane), cx);
        let states = HashMap::from([(pane, Some(AlertSound::Done))]);
        let settled = Duration::from_secs(1);

        let start = Instant::now();
        app.tell_browsers_of_pane(pane, Some(NotifKind::Done), true, start);
        app.ring_browsers(&states, start);
        assert_eq!(heard(&mut far_said), (vec![], vec![Some(pane)]));
        app.ring_browsers(&states, start + settled);
        assert_eq!(heard(&mut far_said), (vec![Sound::Done], vec![]));
        assert_eq!(heard(&mut near_said), (vec![], vec![]));

        // A pane that has rung is quiet until somebody looks at it there.
        let next = start + Duration::from_secs(20);
        app.tell_browsers_of_pane(pane, Some(NotifKind::Done), true, next);
        app.ring_browsers(&states, next + settled);
        assert_eq!(heard(&mut far_said).0, []);

        // Done rings for a pane in view as well, if the user wants that.
        app.settings.sound_done_when = muxel_core::DONE_CHIME_ALWAYS.into();
        let last = start + Duration::from_secs(40);
        app.tell_browsers_of_pane(pane, Some(NotifKind::Done), true, last);
        app.ring_browsers(&states, last + settled);
        assert_eq!(heard(&mut near_said), (vec![Sound::Done], vec![]));

        // Whoever leaves is forgotten.
        app.web.browsers.remove(&near);
        app.browser_left(near, cx);
        assert!(!app.web.hears.contains_key(&near));
    });
}

/// The page is told of a finished turn before the tick takes note of it.
#[test]
fn a_reply_seen_at_once_in_a_browser_is_still_news() {
    diff_refresh_tests::with_app(|cx, main, _| {
        let (pane, mut said) = main.update(cx, |app, window, cx| {
            let pane = agent(app, window, cx);
            (pane, join(app).1)
        });
        let until =
            |cx: &mut gpui::TestAppContext, what: &str, is: &dyn Fn(&TerminalView) -> bool| {
                let start = Instant::now();
                while !main.update(cx, |app, _, cx| is(app.terminals[&pane].read(cx))) {
                    assert!(start.elapsed() < Duration::from_secs(10), "never {what}");
                    std::thread::sleep(Duration::from_millis(5));
                    // Output waits a moment before it is read.
                    cx.executor().advance_clock(Duration::from_millis(50));
                    cx.run_until_parked();
                }
            };
        let session = main.update(cx, |app, _, cx| {
            app.terminals[&pane].read(cx).session().clone()
        });
        let becomes = |cx: &mut gpui::TestAppContext, said: &str, status| {
            let report = format!("\x1b]7501;state={said}\x07");
            session.process_probe_output(report.as_bytes());
            // The status follows.
            session.clear_bell();
            until(cx, said, &|view| view.status() == status);
        };
        // Nobody can have seen an empty pane. The program prints what it is told.
        session.write_input(b"hello\r");
        until(cx, "printing", &TerminalView::has_visible_content);
        let mut replies = Vec::new();
        for _ in 0..2 {
            becomes(cx, "working", AgentStatus::Working);
            main.update(cx, |app, window, cx| app.tick(window, cx));
            becomes(cx, "done", AgentStatus::Done);
            main.update(cx, |app, window, cx| {
                let noted = app.last_status.get(&pane).map(|seen| seen.status);
                assert_eq!(noted, Some(AgentStatus::Working), "the browser was late");
                app.web_saw(pane, cx);
                app.tick(window, cx);
                let activity = &app.workspace.instance(pane).unwrap().activity;
                assert!(activity.completed_at.is_some());
                assert!(!activity.has_unattended_completion());
            });
            replies.extend(said.all().into_iter().filter_map(|told| match told {
                ToPage::Replied { pane } => Some(pane),
                _ => None,
            }));
        }
        assert_eq!(replies, [pane, pane]);
    });
}

#[test]
fn a_shell_rings_nowhere_and_neither_does_a_sound_that_is_off() {
    let quiet = Settings {
        sound_on_done: false,
        ..Settings::default()
    };
    for (settings, is_agent) in [(Settings::default(), false), (quiet, true)] {
        with_app(&settings, |app, window, cx| {
            let pane = agent(app, window, cx);
            let (_, mut said) = join(app);
            let now = Instant::now();
            app.tell_browsers_of_pane(pane, Some(NotifKind::Done), is_agent, now);
            let states = HashMap::from([(pane, Some(AlertSound::Done))]);
            app.ring_browsers(&states, now + Duration::from_secs(1));
            assert_eq!(heard(&mut said), (vec![], vec![Some(pane)]));
        });
    }
}

#[test]
fn an_alert_is_sent_as_a_sound_file() {
    diff_refresh_tests::with_app(|cx, main, _| {
        let mut heard = main.update(cx, |app, _window, cx| {
            let (answer, heard) = reply();
            app.sound_for_browser(Sound::Blocked, answer, cx);
            heard
        });
        cx.run_until_parked();
        let wav = heard.try_recv().unwrap().unwrap();
        assert!(
            wav.starts_with(b"RIFF") && wav.len() > 1000,
            "{}",
            wav.len()
        );
    });
}

#[test]
fn what_cannot_be_heard_or_read_says_why() {
    with_app(&Settings::default(), |app, window, cx| {
        agent(app, window, cx);
        let nowhere = Uuid::new_v4();
        assert!(app.web_reply(nowhere, cx).is_err());
        let (answer, mut told) = reply();
        app.dictated_in_browser(None, Some(nowhere), vec![0; 64_000], answer, cx);
        assert!(told.try_recv().unwrap().is_err());
        // Tests are no release, so there is nothing to update to.
        assert_eq!(app.web_update().step, UpdateStep::Off);
        let (browser, _) = join(app);
        let did = app.on_behalf_of(Some(browser), cx, |app, cx| app.web_restart(None, cx));
        assert!(did.is_err());
    });
}

#[test]
fn links_lead_to_pages_and_to_files() {
    diff_refresh_tests::with_app(|cx, main, _| {
        let (pane, session) = main.update(cx, |app, window, cx| {
            let root = muxel_store::data_dir().unwrap().join("project");
            std::fs::create_dir_all(&root).unwrap();
            let pid = app.workspace.add_project(Project::new("Panes", root));
            open(app, pid, window, cx)
        });
        let row = "at http://localhost:3000/a";
        session.viewer_pasted(row).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            let links = main.update(cx, |app, _window, cx| app.web_links(pane, 0, row, cx));
            if let [link] = &*links.unwrap() {
                assert_eq!((link.start, link.end), (3, row.len()));
                let url = "http://localhost:3000/a".to_string();
                assert_eq!(link.to, LinkTo::Page { url });
                break;
            }
            assert!(Instant::now() < deadline, "no link was found");
            std::thread::sleep(Duration::from_millis(5));
        }
    });
}
