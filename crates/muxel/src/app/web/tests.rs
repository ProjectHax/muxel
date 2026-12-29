//! What a browser does to the app and is shown of it, with real terminals.

use super::super::default_preset_tests::with_app;
use super::super::{ConfirmAction, DropZone, MuxelApp, diff_refresh_tests};
use super::act::At;
use super::feed;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, Context, Window};
use muxel_core::library::parse::parse_library;
use muxel_core::worktree::Worktree;
use muxel_core::{
    AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef, Settings, SplitDirection,
    SshAuth, add_tab, split,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use muxel_web::{
    Browser, Choice, Command, Key, Layout, Named, PaneEvent, Place, Shared, Spot, Teller,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A pane of project `pid` that prints back what is typed in it.
pub(super) fn open(
    app: &mut MuxelApp,
    pid: Uuid,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    open_as(app, pid, None, window, cx)
}

/// `agent` is the one that muxel takes it for, and whose reports it believes.
pub(super) fn open_as(
    app: &mut MuxelApp,
    pid: Uuid,
    agent: Option<&str>,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    open_with(app, pid, "/bin/cat", Vec::new(), agent, window, cx)
}

pub(super) fn open_with(
    app: &mut MuxelApp,
    pid: Uuid,
    program: &str,
    args: Vec<String>,
    agent: Option<&str>,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, Arc<TerminalSession>) {
    let instance = Instance::shell(pid);
    let iid = instance.id;
    let spec = CommandSpec::program(program, args).with_status_program(agent.map(str::to_string));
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
                app.do_for_browser(Uuid::new_v4(), command, cx)
                    .unwrap()
                    .unwrap();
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
        app.do_for_browser(phone, size, cx).unwrap().unwrap();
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
        assert_eq!(
            refused.unwrap().unwrap_err(),
            "This pane has no running terminal"
        );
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
            app.do_for_browser(Uuid::new_v4(), open, cx)
                .unwrap()
                .unwrap();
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

/// Two panes side by side, the first of them focused, and a browser that has joined.
fn beside_each_other(
    app: &mut MuxelApp,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, [Uuid; 2], Uuid, Said) {
    let pid = project(app);
    let (one, _) = open(app, pid, window, cx);
    let (two, _) = open(app, pid, window, cx);
    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
    *layout = Some(PaneNode::leaf(one));
    split(layout, one, SplitDirection::Horizontal, two);
    app.active_instance = Some(one);
    let (browser, said) = join(app);
    (pid, [one, two], browser, said)
}

pub(super) type Said = muxel_web::Overheard;

pub(super) fn join(app: &mut MuxelApp) -> (Uuid, Said) {
    let id = Uuid::new_v4();
    let browser = Browser {
        id,
        name: "Test".into(),
        address: None,
    };
    let (teller, told) = Teller::pair();
    app.web.browsers.insert(id, (browser, teller));
    (id, told)
}

/// What the desktop is on, which nothing done for a browser may change.
fn on(app: &MuxelApp) -> (Option<Uuid>, Option<Uuid>) {
    (app.workspace.active_project, app.active_instance)
}

/// The tabs in front in project `pid` on the desktop.
fn in_front(app: &MuxelApp, pid: Uuid) -> Vec<Uuid> {
    let layout = app.workspace.project(pid).unwrap().layout.as_ref();
    layout.unwrap().shown_tabs(None, None)
}

#[test]
fn what_a_browser_does_leaves_the_desktop_where_it_was() {
    with_app(&Settings::default(), |app, window, cx| {
        let (pid, [one, two], browser, _said) = beside_each_other(app, window, cx);
        let before = on(app);
        app.maximized = Some(one);
        app.on_behalf_of(Some(browser), cx, |app, cx| {
            app.duplicate_instance(two, window, cx);
        });
        assert_eq!(in_front(app, pid), [one, two], "the copy is behind it");
        app.on_behalf_of(Some(browser), cx, |app, cx| {
            app.focus_instance(two, window, cx);
            app.focus_relaunched(two, window, cx);
            assert!(app.dock_tab_at(two, one, None, Some(DropZone::Center), window, cx));
        });
        assert_eq!(on(app), before);
        assert_eq!(
            in_front(app, pid)[0],
            one,
            "what is used here stays in front"
        );
        assert_eq!(app.maximized, Some(one));
        let panes = app.workspace.project(pid).unwrap().instances();
        assert_eq!(panes.len(), 3, "the copy opened");
        assert_eq!(app.asker(), None);

        // The desktop itself still can.
        app.focus_instance(two, window, cx);
        assert_eq!(app.active_instance, Some(two));
    });
}

#[test]
fn a_question_goes_to_the_browser_that_asked() {
    with_app(&Settings::default(), |app, window, cx| {
        let (_, [one, two], browser, mut said) = beside_each_other(app, window, cx);
        let (other, mut heard_by_other) = join(app);
        let ask = |app: &mut MuxelApp, pane, cx: &mut Context<MuxelApp>| {
            let action = ConfirmAction::CloseBatch(vec![pane]);
            app.request_confirm("Close terminals?", "busy", "Close", action, cx);
        };
        ask(app, one, cx);
        app.on_behalf_of(Some(browser), cx, |app, cx| ask(app, two, cx));

        // The desktop's own question is still the one it had.
        let desktop = app.confirm.as_ref().map(|open| open.action.clone());
        assert!(matches!(desktop, Some(ConfirmAction::CloseBatch(panes)) if panes == [one]));
        let question = said.question().expect("it was asked");
        assert_eq!(question.confirm, "Close");
        assert!(question.offers_stop_asking);
        assert!(heard_by_other.question().is_none());

        // Another browser can't answer it, nor can this one answer something older.
        for (who, id) in [(other, question.id), (browser, Uuid::new_v4())] {
            let answered = app.on_behalf_of(Some(who), cx, |app, cx| {
                app.take_answer(id, Choice::Confirm, false, None, window, cx)
            });
            assert!(answered.is_err());
        }
        let answered = app.on_behalf_of(Some(browser), cx, |app, cx| {
            app.take_answer(question.id, Choice::Cancel, false, None, window, cx)
        });
        assert!(answered.is_ok());
        assert!(app.workspace.instance(two).is_some());
        assert!(app.confirm.is_some(), "the desktop's stays open");
    });
}

#[test]
fn the_same_question_about_something_else_needs_a_new_answer() {
    with_app(&Settings::default(), |app, window, cx| {
        let (_, panes, browser, mut said) = beside_each_other(app, window, cx);
        let ids = panes.map(|pane| {
            app.on_behalf_of(Some(browser), cx, |app, cx| {
                let action = ConfirmAction::CloseBatch(vec![pane]);
                app.request_confirm("Close terminals?", "busy", "Close", action, cx);
            });
            said.question().expect("it was asked").id
        });
        assert_ne!(ids[0], ids[1]);
    });
}

#[test]
fn a_question_goes_with_the_browser() {
    with_app(&Settings::default(), |app, window, cx| {
        let (_, [one, _], browser, _said) = beside_each_other(app, window, cx);
        app.on_behalf_of(Some(browser), cx, |app, cx| {
            let action = ConfirmAction::CloseBatch(vec![one]);
            app.request_confirm("Close terminals?", "busy", "Close", action, cx);
        });
        app.web.browsers.remove(&browser);
        app.browser_left(browser, cx);
        assert!(app.web.asked.is_empty());
        assert!(app.confirm.is_none());
        assert!(app.workspace.instance(one).is_some());
    });
}

/// Each thing a browser can do to panes, one after the other.
#[test]
fn nothing_a_browser_does_to_panes_moves_the_desktop() {
    with_app(&Settings::default(), |app, window, cx| {
        let (pid, [one, two], browser, _said) = beside_each_other(app, window, cx);
        let (third, _) = open(app, pid, window, cx);
        add_tab(
            &mut app.workspace.project_mut(pid).unwrap().layout,
            two,
            third,
        );
        app.active_instance = Some(one);
        let elsewhere = Project::new("Elsewhere", std::env::temp_dir());
        let elsewhere = app.workspace.add_project(elsewhere);
        app.workspace.active_project = Some(pid);
        let cat = cat(app);
        let before = on(app);
        for place in [Place::Tab, Place::Right, Place::Below] {
            for project in [pid, elsewhere] {
                let at = At {
                    project,
                    beside: (project == pid).then_some(two),
                    worktree: None,
                };
                let opened = app.on_behalf_of(Some(browser), cx, |app, cx| {
                    app.web_new_pane(at, place, Some(cat), window, cx)
                });
                let pane = opened.unwrap().expect("it says which pane it opened");
                assert_eq!(app.workspace.instance(pane).unwrap().project_id, project);
                assert_eq!(on(app), before, "a new pane at {place:?}");
            }
        }
        let to = "Another name".to_string();
        let commands = [
            Command::Rename {
                what: Named::Pane(two),
                to: to.clone(),
            },
            Command::Rename {
                what: Named::Project(pid),
                to: to.clone(),
            },
            Command::TogglePin { pane: third },
            Command::Seen { pane: two },
            Command::ClearScrollback { pane: two },
            Command::MoveGroup {
                pane: two,
                beside: one,
                to: Spot::Left,
            },
            Command::Broadcast {
                panes: vec![one, two],
                text: "hello".into(),
            },
            Command::Close { panes: vec![third] },
            Command::ClearNotifications,
        ];
        for command in commands {
            let what = format!("{command:?}");
            let did = app.on_behalf_of(Some(browser), cx, |app, cx| {
                app.act_without_window(command, cx)
            });
            assert_eq!(did, Ok(None), "{what}");
            assert_eq!(on(app), before, "{what}");
        }
        assert_eq!(app.workspace.project(pid).unwrap().name, to);
    });
}

/// Adding them up would give infinity, which a workspace file can't hold.
#[test]
fn a_browser_cannot_set_sizes_that_are_no_sizes() {
    with_app(&Settings::default(), |app, window, cx| {
        let (project, _, browser, _said) = beside_each_other(app, window, cx);
        let mut resize = |sizes: [f32; 2]| {
            let command = Command::Resize {
                project,
                split: "split".into(),
                sizes: sizes.into(),
            };
            app.on_behalf_of(Some(browser), cx, |app, cx| {
                app.act_without_window(command, cx)
            })
        };
        for wrong in [f32::MAX, f32::INFINITY, f32::NAN, 0.0, -1.0] {
            assert!(resize([wrong, 100.0]).is_err(), "{wrong}");
        }
        assert_eq!(resize([300.0, 100.0]), Ok(None));
    });
}

/// Its box would take the keyboard from whoever is at the desktop.
#[test]
fn a_browser_does_not_open_the_password_box_on_the_desktop() {
    with_app(&Settings::default(), |app, window, cx| {
        let (pid, _, browser, mut said) = beside_each_other(app, window, cx);
        let mut host = RemoteHost::new("fixture", "127.0.0.1");
        host.auth = SshAuth::Password;
        let host_id = host.id;
        app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
            host_id: host.id,
            remote_root: "/srv/fixture".into(),
        });
        app.remotes.push(host);
        app.on_behalf_of(Some(browser), cx, |app, cx| {
            app.ensure_project_terminals(pid, window, cx)
        });
        assert!(app.password_prompt.is_none() && app.confirm.is_none());
        let question = said.question().expect("the browser was asked");
        assert_eq!(question.title, "“fixture” needs its password");
        assert!(question.password && !question.destroys);

        // One connection at a time: this test makes none.
        app.remote_connecting.insert(pid);
        let typed = Some(String::from("typed there"));
        app.on_behalf_of(Some(browser), cx, |app, cx| {
            app.take_answer(question.id, Choice::Confirm, false, typed, window, cx)
        })
        .unwrap();
        assert_eq!(app.session_passwords[&host_id], "typed there");
        assert!(app.web.typed.is_empty());
        app.session_passwords.clear();
        app.remote_connecting.clear();

        app.ensure_project_terminals(pid, window, cx);
        assert!(app.password_prompt.is_some(), "the desktop is still asked");
    });
}

/// The question what to do with the work is the desktop's, and would come up there.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_worktree_with_work_stays_when_a_browser_closes_its_last_pane() {
    diff_refresh_tests::with_app(|cx, main, fx| {
        let wt = diff_refresh_tests::worktree_of_a(cx, main, fx, Some("main"));
        main.update(cx, |app, _, cx| {
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            let iid = pane.id;
            app.workspace.add_instance(pane);
            let (browser, _said) = join(app);
            let close = |app: &mut MuxelApp, asker, cx: &mut Context<MuxelApp>| {
                app.on_behalf_of(asker, cx, |app, cx| {
                    app.preflight_close_worktrees(vec![iid], cx)
                })
            };
            assert_eq!(close(app, Some(browser), cx), Some(vec![iid]));
            assert!(app.pending_worktree_dispose.is_empty());

            // Its pane is closed for good later, with no browser asking.
            app.workspace.instances.retain(|pane| pane.id != iid);
            app.dispose_worktree_if_orphaned(wt.wid, cx);
            assert!(app.pending_worktree_dispose.is_empty());
            assert!(app.workspace.worktree(wt.wid).unwrap().detached, "kept");

            // Closed on the desktop, it asks as ever.
            let mut pane = Instance::shell(fx.pid);
            (pane.id, pane.worktree_id) = (iid, Some(wt.wid));
            app.workspace.add_instance(pane);
            assert_eq!(close(app, None, cx), None);
            assert_eq!(app.pending_worktree_dispose.len(), 1);
            // Until that is answered, the browser is told so.
            let again = app.on_behalf_of(Some(browser), cx, |app, cx| {
                app.act_without_window(Command::Close { panes: vec![iid] }, cx)
            });
            assert!(again.is_err());
        });
        assert!(wt.path.exists());
    });
}

/// A preset for a program that prints back what is typed in it.
fn cat(app: &mut MuxelApp) -> Uuid {
    let mut preset = AgentPreset::shell();
    preset.name = "Cat".into();
    preset.program = Some("/bin/cat".into());
    let id = preset.id;
    app.presets.push(preset);
    id
}

#[test]
fn a_shared_task_shows_what_it_does_before_it_runs() {
    with_app(&Settings::default(), |app, window, cx| {
        let (pid, [_, two], browser, mut said) = beside_each_other(app, window, cx);
        cat(app);
        let library = Uuid::new_v4();
        let share = |app: &mut MuxelApp, prompt: &str| {
            let text = format!(
                "[[runners]]\nname = \"Review\"\npreset = \"Cat\"\nprompt = \"{prompt}\"\n\
                 [[runners]]\nname = \"Lost\"\npreset = \"Nobody has this\"\nprompt = \"x\"\n\
                 [[snippets]]\nname = \"Go on\"\ntext = \"continue\"\n"
            );
            let items = parse_library(&text).unwrap();
            let _ = app
                .library_hub
                .set_cloud_library(library, "Team", Some(items));
        };
        share(app, "Look at it");
        let shown = app.web_libraries();
        assert_eq!((shown.len(), shown[0].name.as_str()), (1, "Team"));
        assert_eq!(shown[0].runners[0].unavailable, None);
        assert!(shown[0].runners[1].unavailable.is_some());
        assert_eq!(shown[0].snippets[0].name, "Go on");

        let at = At {
            project: pid,
            beside: Some(two),
            worktree: None,
        };
        let shared = |item: &str| Shared {
            library,
            item: item.into(),
        };
        let run = |app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>| {
            app.on_behalf_of(Some(browser), cx, |app, cx| {
                app.web_run_shared(shared("Review"), at, String::new(), window, cx)
            })
        };
        let panes = |app: &MuxelApp| app.workspace.project(pid).unwrap().instances().len();
        let before = (on(app), panes(app));
        assert_eq!(run(app, window, cx), Ok(None));
        let question = said.question().expect("it was asked");
        assert_eq!(question.details[0].1, "Look at it");
        assert_eq!((on(app), panes(app)), before, "nothing runs yet");
        assert!(app.confirm.is_none(), "the desktop isn't asked");

        // The library changed while it was being read: it is shown again.
        share(app, "Look at it closely");
        let answer = |app: &mut MuxelApp, id, window: &mut Window, cx: &mut Context<MuxelApp>| {
            app.on_behalf_of(Some(browser), cx, |app, cx| {
                app.take_answer(id, Choice::Confirm, false, None, window, cx)
            })
        };
        assert_eq!(answer(app, question.id, window, cx), Ok(None));
        let question = said.question().expect("it was asked again");
        assert_eq!(question.details[0].1, "Look at it closely");
        assert_eq!(panes(app), before.1);

        let opened = answer(app, question.id, window, cx).unwrap();
        assert!(opened.is_some_and(|pane| app.workspace.instance(pane).is_some()));
        assert_eq!((on(app), panes(app)), (before.0, before.1 + 1));

        // It was read once: from now on it just runs.
        assert!(run(app, window, cx).unwrap().is_some());
        assert_eq!(panes(app), before.1 + 2);
        let lost = app.on_behalf_of(Some(browser), cx, |app, cx| {
            app.web_run_shared(shared("Lost"), at, String::new(), window, cx)
        });
        assert!(lost.is_err());
    });
}

#[test]
fn a_kept_worktree_is_shown_and_only_its_own_project_can_use_it() {
    with_app(&Settings::default(), |app, window, cx| {
        let (pid, [one, _], browser, _said) = beside_each_other(app, window, cx);
        let elsewhere = Project::new("Elsewhere", std::env::temp_dir());
        let elsewhere = app.workspace.add_project(elsewhere);
        let path = app.workspace.project(pid).unwrap().root_path.clone();
        let worktree = Worktree {
            id: Uuid::new_v4(),
            project_id: pid,
            name: "quiet-otter".into(),
            path: path.clone(),
            branch: "muxel/quiet".into(),
            color: 0,
            detached: true,
            base: None,
        };
        let wid = worktree.id;
        app.workspace.worktrees.push(worktree);
        let kept = |app: &MuxelApp, cx: &Context<MuxelApp>| -> Vec<Uuid> {
            let projects = app.web_projects(cx);
            let there = projects.iter().find(|project| project.id == pid).unwrap();
            there.kept.iter().map(|worktree| worktree.id).collect()
        };
        assert_eq!(kept(app, cx), [wid]);

        let cat = cat(app);
        let start = |app: &mut MuxelApp, project, window: &mut Window, cx: &mut Context<_>| {
            let at = At {
                project,
                beside: (project == pid).then_some(one),
                worktree: Some(wid),
            };
            app.on_behalf_of(Some(browser), cx, |app, cx| {
                app.web_new_pane(at, Place::Right, Some(cat), window, cx)
            })
        };
        assert!(start(app, elsewhere, window, cx).is_err());
        let pane = start(app, pid, window, cx).unwrap().expect("it opened");
        assert_eq!(app.workspace.instance(pane).unwrap().worktree_id, Some(wid));
        assert!(kept(app, cx).is_empty(), "it is in use now");
    });
}
