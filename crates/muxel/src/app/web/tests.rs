//! What a browser does to the app and is shown of it, with real terminals.

use super::super::default_preset_tests::with_app;
use super::super::{MuxelApp, diff_refresh_tests};
use super::feed;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, Context, Window};
use muxel_core::{Instance, PaneNode, Project, Settings, add_tab};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use muxel_web::{Command, Key, Layout, PaneEvent};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A pane of project `pid` that prints back what is typed in it.
fn open(
    app: &mut MuxelApp,
    pid: Uuid,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    let instance = Instance::shell(pid);
    let iid = instance.id;
    let spec = CommandSpec::program("/bin/cat", Vec::new());
    let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
    let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
    app.workspace.add_instance(instance);
    app.terminals.insert(iid, view.clone());
    let session = view.read(cx).session().clone();
    (iid, session)
}

fn project(app: &mut MuxelApp) -> Uuid {
    let root = muxel_store::data_dir().unwrap().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let pid = app.workspace.add_project(Project::new("Panes", root));
    app.workspace.active_project = Some(pid);
    pid
}

fn sized_by(app: &MuxelApp, pane: Uuid, cx: &Context<MuxelApp>) -> Option<Uuid> {
    app.web_statuses(cx)[&pane].sized_by
}

#[test]
fn a_browser_is_shown_the_panes_as_the_desktop_has_them() {
    with_app(&Settings::default(), |app, window, cx| {
        let pid = project(app);
        let (one, session) = open(app, pid, window, cx);
        let (two, _) = open(app, pid, window, cx);
        let idle = Instance::shell(pid);
        let not_started = idle.id;
        app.workspace.add_instance(idle);
        let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
        *layout = Some(PaneNode::leaf(one));
        assert!(add_tab(layout, one, two));
        assert!(add_tab(layout, two, not_started));

        let shown = app.web_projects(cx);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].name, "Panes");
        let panes: Vec<_> = shown[0].panes.iter().map(|pane| pane.id).collect();
        assert_eq!(panes, [one, two, not_started]);
        assert_eq!(shown[0].panes[0].run, Some(session.id));
        assert_eq!(shown[0].panes[2].run, None);
        let Some(Layout::Tabs { panes, active, .. }) = shown[0].layout.clone() else {
            panic!("one group of tabs");
        };
        assert_eq!((panes.len(), panes[active]), (3, not_started));

        let statuses = app.web_statuses(cx);
        assert_eq!((statuses[&one].cols, statuses[&one].rows), (80, 24));
        assert!(!statuses[&one].label.is_empty());
        assert!(!statuses.contains_key(&not_started));
    });
}

#[test]
fn a_browser_types_and_sees_what_comes_back() {
    diff_refresh_tests::with_app(|cx, main, _| {
        let mut feed = main.update(cx, |app, window, cx| {
            let pid = project(app);
            let (pane, session) = open(app, pid, window, cx);
            let feed = feed(session.attach_viewer(100));
            let enter = Key {
                key: "enter".into(),
                ctrl: false,
                shift: false,
                alt: false,
                platform: false,
            };
            for command in [
                Command::Type {
                    pane,
                    text: "typed there ".into(),
                },
                Command::Paste {
                    pane,
                    text: "and pasted".into(),
                },
                Command::Press { pane, key: enter },
            ] {
                app.do_for_browser(Uuid::new_v4(), command, cx).unwrap();
            }
            feed
        });
        let mut seen = String::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        // Twice: as it is typed, and from `cat`.
        while seen.matches("typed there and pasted").count() < 2 {
            assert!(Instant::now() < deadline, "saw only {seen:?}");
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            match feed.next().now_or_never() {
                Some(Some(PaneEvent::Screen { bytes, .. })) => {
                    seen = String::from_utf8_lossy(&bytes).into_owned();
                }
                Some(Some(PaneEvent::Output(bytes))) => seen += &String::from_utf8_lossy(&bytes),
                Some(None) => panic!("it ended after {seen:?}"),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
}

#[test]
fn a_pane_gets_its_size_back_when_the_browser_leaves() {
    with_app(&Settings::default(), |app, window, cx| {
        let pid = project(app);
        let (pane, session) = open(app, pid, window, cx);
        let (phone, laptop) = (Uuid::new_v4(), Uuid::new_v4());
        let size = Command::TakeSize {
            pane,
            cols: 41,
            rows: 17,
        };
        app.do_for_browser(phone, size, cx).unwrap();
        assert_eq!(sized_by(app, pane, cx), Some(phone));

        // The phone's size isn't the pane's, which is what is saved.
        app.tick(window, cx);
        let saved = app.workspace.instance(pane).unwrap().grid;
        assert_ne!(saved, Some((41, 17)));

        app.browser_left(laptop, cx);
        assert_eq!(sized_by(app, pane, cx), Some(phone));
        app.browser_left(phone, cx);
        assert_eq!(sized_by(app, pane, cx), None);
        assert!(session.held_size().is_none());
    });
}

#[test]
fn a_pane_without_a_terminal_says_so() {
    with_app(&Settings::default(), |app, _window, cx| {
        let command = Command::Type {
            pane: Uuid::new_v4(),
            text: "x".into(),
        };
        let refused = app.do_for_browser(Uuid::new_v4(), command, cx);
        assert_eq!(refused.unwrap_err(), "This pane has no running terminal");
    });
}

#[test]
fn a_project_opened_there_starts_without_showing_here() {
    diff_refresh_tests::with_app(|cx, main, _| {
        let (shown, pane) = main.update(cx, |app, _window, cx| {
            app.main_window = Some(main.window.into());
            let shown = app.workspace.active_project;
            let root = muxel_store::data_dir().unwrap().join("behind");
            std::fs::create_dir_all(&root).unwrap();
            let pid = app.workspace.add_project(Project::new("Behind", root));
            app.workspace.active_project = shown;
            let mut instance = Instance::shell(pid);
            instance.program = Some("/bin/cat".into());
            instance.use_tmux = false;
            let pane = instance.id;
            app.workspace.add_instance(instance);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(pane));
            let open = Command::OpenProject { project: pid };
            app.do_for_browser(Uuid::new_v4(), open, cx).unwrap();
            (shown, pane)
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        while !main.update(cx, |app, _, cx| app.web_statuses(cx).contains_key(&pane)) {
            assert!(Instant::now() < deadline, "it never started");
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        let still = main.update(cx, |app, _, _| app.workspace.active_project);
        assert_eq!(still, shown);
    });
}
