//! Requests written as JSON, sent through the control socket to the real app.

use super::super::MuxelApp;
use super::super::popout_lifecycle_tests::with_app_drawing;
use super::pending_input_tests::add_shell;
use super::{ControlTurn, SUBMIT_DELAY_MS, SendInFlight};
use gpui::{TestAppContext, WindowHandle};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Send one request and let the app answer it.
pub(in crate::app) fn ask(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    version: u32,
    command: Value,
) -> Value {
    ask_during(cx, window, version, command, |_| {})
}

/// [`ask`], running `before_wait` each time the app has done all it can and is
/// left to wait, as it is between a paste and its Enter.
pub(super) fn ask_during(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    version: u32,
    command: Value,
    before_wait: impl FnMut(&mut TestAppContext),
) -> Value {
    let app = window.entity(cx).unwrap();
    ask_from(cx, &app, version, command, None, before_wait)
}

pub(in crate::app) fn ask_from(
    cx: &mut TestAppContext,
    app: &gpui::Entity<MuxelApp>,
    version: u32,
    command: Value,
    caller: Option<Uuid>,
    mut before_wait: impl FnMut(&mut TestAppContext),
) -> Value {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut line = json!({ "version": version, "token": "test", "command": command });
    if let Some(caller) = caller {
        line["caller_instance_id"] = json!(caller);
    }
    writeln!(client, "{line}").unwrap();
    let (tx, rx) = async_channel::unbounded();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        crate::control::serve(stream, "test", &tx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "muxel did not answer {line}");
        if let Ok(incoming) = rx.try_recv() {
            app.update(cx, |app, cx| app.answer_control(incoming, cx));
        }
        cx.run_until_parked();
        before_wait(cx);
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap();
    let mut reply = String::new();
    BufReader::new(client).read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn theme_request(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, args: &[&str]) -> Value {
    use muxel_core::control::{CliCommand, parse_cli, request_version};
    let args: Vec<_> = std::iter::once("theme")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let CliCommand::Request(command) = parse_cli(&args).unwrap() else {
        panic!("no theme request")
    };
    ask(cx, window, request_version(&command), json!(command))
}

#[test]
fn ctl_theme_newest_request_wins_when_the_first_file_finishes_first() {
    use crate::app::popout_lifecycle_tests::{in_order, with_app_drawing_in};
    use muxel_core::control::{Command, ThemeChoice, ThemeRequest};
    with_app_drawing_in(in_order, false, |cx, window| {
        let dir = muxel_store::data_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        // Admit both in one update, then run their reads in submission order.
        let [older, newer] = window
            .update(cx, |app, _, cx| {
                app.settings.control_enabled = true;
                ["#123456", "#654321"].map(|color| {
                    let path = dir.join(format!("{color}.json"));
                    let file = json!({"themes":[{"name":"Desk","colors":{"background":color}}]});
                    std::fs::write(&path, file.to_string()).unwrap();
                    let command = Command::Theme {
                        request: ThemeRequest::Follow(ThemeChoice::File { path, name: None }),
                    };
                    let (reply, result) = std::sync::mpsc::channel();
                    let answer = app.control_command(command, None, None, cx);
                    app.give_answer(answer, reply, None, cx);
                    result
                })
            })
            .unwrap();
        cx.run_until_parked();
        let older = older.try_recv().unwrap().into_result();
        let newer = newer.try_recv().unwrap().into_result();
        assert!(
            older.is_err() && newer.is_ok(),
            "first {older:?}, second {newer:?}"
        );
        cx.update(|cx| assert_eq!(crate::theme::palette_from_theme(cx).background, 0x654321));
        assert_eq!(
            muxel_store::local_theme::load().unwrap().unwrap().choice,
            ThemeChoice::File {
                path: dir.join("#654321.json"),
                name: None
            }
        );
    });
}

#[test]
fn ctl_theme_reselecting_the_saved_swatch_cancels_an_in_flight_hook() {
    use muxel_core::control::{Command, ThemeChoice, ThemeRequest};
    with_app_drawing(false, |cx, window| {
        let reply = window
            .update(cx, |app, _, cx| {
                app.settings.control_enabled = true;
                app.set_theme("Tokyo Night".into(), cx);
                let command = Command::Theme {
                    request: ThemeRequest::Follow(ThemeChoice::Bundled {
                        name: "Tokyo Moon".into(),
                    }),
                };
                let (reply, result) = std::sync::mpsc::channel();
                let answer = app.control_command(command, None, None, cx);
                app.give_answer(answer, reply, None, cx);
                app.set_theme("Tokyo Night".into(), cx);
                result
            })
            .unwrap();
        cx.run_until_parked();
        assert!(reply.try_recv().unwrap().into_result().is_err());
        cx.update(|cx| assert_eq!(crate::theme::palette_from_theme(cx).background, 0x1a1b26));
        assert!(muxel_store::local_theme::load().unwrap().is_none());
    });
}

#[test]
fn ctl_theme_clear_restores_the_saved_pick_from_another_window() {
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, _, cx| {
                app.settings.control_enabled = true;
                app.set_theme("Tokyo Moon".into(), cx);
                let mut other = app.settings_base();
                other.theme = "Tokyo Night".into();
                muxel_store::save_settings(&other).unwrap();
            })
            .unwrap();
        let follow = theme_request(cx, window, &["tokyo-storm"]);
        assert_eq!(follow["result"]["name"], "Tokyo Storm", "{follow}");
        let clear = theme_request(cx, window, &["--clear"]);
        assert_eq!(clear["result"]["name"], "Tokyo Night", "{clear}");
        cx.update(|cx| assert_eq!(crate::theme::palette_from_theme(cx).background, 0x1a1b26));
    });
}

#[test]
fn ctl_theme_survives_sync_and_revert_until_a_settings_pick() {
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, _, cx| {
                app.current_workspace = None;
                app.settings.control_enabled = true;
                app.set_theme("Tokyo Moon".into(), cx);
            })
            .unwrap();
        let path = muxel_store::settings_path().unwrap();
        let before = std::fs::read(&path).unwrap();
        let reply = theme_request(cx, window, &["tokyo-night"]);
        assert_eq!(reply["result"]["name"], "Tokyo Night", "{reply}");
        assert!(reply["result"].get("background").is_none(), "{reply}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let colors = window
            .update(cx, |app, w, cx| {
                let mut synced = app.settings_base();
                synced.theme = "Tokyo Storm".into();
                app.cloud_adopt_fields(&synced);
                app.cloud_apply_appearance(cx);
                let after_sync = crate::theme::palette_from_theme(cx).background;
                assert_eq!(app.settings_base().theme, "Tokyo Storm");
                app.toggle_settings(w, cx);
                app.settings.zoom = 1.5;
                app.revert_settings(w, cx);
                let after_revert = crate::theme::palette_from_theme(cx).background;
                app.set_theme("Tokyo Moon".into(), cx);
                (after_sync, after_revert)
            })
            .unwrap();
        assert_eq!(colors, (0x1a1b26, 0x1a1b26));
        let reply = theme_request(cx, window, &[]);
        assert_eq!(reply["result"]["source"], "settings", "{reply}");
        assert_eq!(reply["result"]["name"], "Tokyo Moon");
        assert_eq!(muxel_store::load_settings().theme, "Tokyo Moon");
        assert!(
            !muxel_store::data_dir()
                .unwrap()
                .join("local-theme.json")
                .exists()
        );
    });
}

#[test]
fn ctl_theme_rejects_broken_files_and_never_replaces_a_bundled_theme() {
    with_app_drawing(false, |cx, window| {
        let file = muxel_store::data_dir().unwrap().join("desk.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let args = ["--file", file.to_str().unwrap()];
        std::fs::write(&file, r##"{"themes":[{"name":"Tokyo Night","mode":"dark","colors":{"background":"#123456"}}]}"##).unwrap();
        assert_eq!(theme_request(cx, window, &args)["code"], "control_disabled");
        let project = window
            .update(cx, |app, _, cx| {
                app.settings.control_enabled = true;
                app.set_theme("Tokyo Night".into(), cx);
                app.workspace
                    .add_project(muxel_core::Project::new("shared", file.parent().unwrap()))
            })
            .unwrap();
        let shared = |cx: &TestAppContext| {
            window
                .read_with(cx, |app, _| {
                    let appearance =
                        muxel_core::cloud::items::Appearance::from_settings(&app.settings_base());
                    let project = app.workspace.project(project).unwrap();
                    let layout = muxel_core::RemoteLayout::capture(project, &app.workspace, 1);
                    json!([appearance, layout])
                })
                .unwrap()
        };
        let published = shared(cx);
        let before = std::fs::read(muxel_store::settings_path().unwrap()).unwrap();
        let names = cx.update(|cx| crate::theme::theme_names(cx));
        let reply = theme_request(cx, window, &args);
        assert_eq!(reply["result"]["source"], "file", "{reply}");
        assert_eq!(shared(cx), published);
        let marker = file.with_file_name("local-theme.json");
        let previous = std::fs::read(&marker).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(theme_request(cx, window, &args)["ok"], false);
        let mut large = r##"{"themes":[{"name":"Big","colors":{"background":"#abcdef"}}]}"##
            .as_bytes()
            .to_vec();
        large.resize(1_048_577, b' ');
        std::fs::write(&file, large).unwrap();
        assert_eq!(theme_request(cx, window, &args)["ok"], false);
        for broken in [
            "{",
            r##"{"themes":[{"name":"Bad","colors":{"background":"#aa0011","foreground":"oops"}}]}"##,
            r##"{"themes":[{"name":"Bad","colors":{"background":"#aa0011","foreground":"linear-gradient(#ffffff, #aaaaaa)"}}]}"##,
            r#"{"themes":[{"name":"Bad","colors":{}}]}"#,
        ] {
            std::fs::write(&file, broken).unwrap();
            let reply = theme_request(cx, window, &args);
            assert_eq!(reply["ok"], false, "{reply}");
            assert_eq!(std::fs::read(&marker).unwrap(), previous);
            cx.update(|cx| {
                assert_eq!(crate::theme::palette_from_theme(cx).background, 0x123456);
                assert_eq!(crate::theme::theme_names(cx), names);
            });
        }
        assert_eq!(
            theme_request(cx, window, &["--clear"])["result"]["source"],
            "settings"
        );
        cx.update(|cx| assert_eq!(crate::theme::palette_from_theme(cx).background, 0x1a1b26));
        assert_eq!(
            std::fs::read(muxel_store::settings_path().unwrap()).unwrap(),
            before
        );
    });
}

/// A guard this muxel doesn't know, beside one it does, at the version the known
/// one needs: nothing but the field's name says the send isn't safe.
#[test]
fn a_send_with_a_guard_muxel_does_not_know_types_nothing() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        let status = ask(cx, window, 1, json!({"cmd":"status","agent":pane}));
        let launch = status["result"]["launch_id"].clone();
        assert!(launch.is_string(), "{status}");
        let send = |launch: Value| json!({"cmd":"send","agent":pane,"text":"rem typed","force":true,"launch_id":launch});
        let before = session.input_rev();
        for version in [2, 3] {
            let mut guarded = send(launch.clone());
            guarded["only_if_idle"] = json!(true);
            let refused = ask(cx, window, version, guarded);
            assert_eq!(session.input_rev(), before, "typed unguarded: {refused}");
            assert_eq!(refused["code"], "unsupported_request", "{refused}");
            assert_eq!(refused["reason"], "unknown_field", "{refused}");
        }
        // The guard muxel does know still decides by itself.
        let replaced = ask(cx, window, 2, send(json!(Uuid::new_v4())));
        assert_eq!(replaced["code"], "launch_mismatch", "{replaced}");
        assert_eq!(session.input_rev(), before, "typed into a replaced launch");
        let sent = ask(cx, window, 2, send(launch));
        assert_eq!(sent["result"]["pasted"], true, "{sent}");
        assert_ne!(session.input_rev(), before);
    });
}

/// The check for another muxel can outlast the caller, who is told that the send timed out
/// and looks after the agent. Nothing goes in after that.
#[test]
fn a_send_whose_caller_has_given_up_types_nothing() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        for waiting in [false, true] {
            let before = session.input_rev();
            let (reply, _answer) = std::sync::mpsc::channel();
            let (finished, written) = async_channel::bounded(1);
            let finished = waiting.then_some(finished);
            let send = json!({"cmd":"send","agent":pane,"text":"rem typed","force":true});
            let incoming = crate::control::Incoming {
                dispatch_claimed: Default::default(),
                command: serde_json::from_value(send).unwrap(),
                caller_instance_id: None,
                task_launch_hash: None,
                reply,
                written: Some(written),
            };
            window
                .update(cx, |app, _, cx| app.answer_control(incoming, cx))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(session.input_rev() != before, waiting, "waiting: {waiting}");
            if !waiting {
                SendInFlight::begin(pane, false).expect("the pane is free again");
            }
            drop(finished);
        }
    });
}

#[test]
fn a_label_shown_on_the_tab_keeps_the_original_title_addressable() {
    with_app_drawing(false, |cx, window| {
        let (pane, _session) = add_shell(cx, window);
        window
            .update(cx, |app, _, _| {
                let inst = app.workspace.instance_mut(pane).unwrap();
                inst.custom_name = None;
                inst.auto_name = None;
                inst.title = "Original title".into();
            })
            .unwrap();
        let set = ask(
            cx,
            window,
            14,
            json!({"cmd":"label", "agent":pane, "text":"Review"}),
        );
        assert_eq!(set["result"]["name"], "Review", "{set}");
        for address in [
            "Original title",
            "control/Original title",
            "Review",
            "control/Review",
        ] {
            let status = ask(cx, window, 1, json!({"cmd":"status", "agent":address}));
            assert_eq!(
                status["result"]["uuid"],
                pane.to_string(),
                "{address} {status}"
            );
        }
    });
}

#[test]
fn saved_label_routes_after_a_title_change_and_a_failed_edit() {
    with_app_drawing(false, |cx, window| {
        let (pane, _session) = add_shell(cx, window);
        let label = |text: &str| json!({"cmd":"label", "agent":pane, "text":text});
        let set = ask(cx, window, 14, label("build review"));
        assert_eq!(set["result"]["label"], "build review", "{set}");
        assert_eq!(set["result"]["name"], "Input fixture");
        for address in [
            "1a2b",
            "pane1A2b",
            "repo/1a2b",
            "repo/pane1a-2b",
            " active ",
            "focused",
            ".",
            "repo/review",
            "{1a2b3c4d-0000-0000-0000-000000000001}",
            "urn:uuid:1a2b3c4d-0000-0000-0000-000000000001",
            "--force",
            "-h",
            " -review ",
        ] {
            let refused = ask(cx, window, 14, label(address));
            assert_eq!(refused["ok"], false, "{address} {refused}");
        }
        let doc = window
            .update(cx, |app, _, _| {
                let inst = app.workspace.instance_mut(pane).unwrap();
                inst.custom_name = Some("Renamed".into());
                muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap()
            })
            .unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&doc).unwrap()).unwrap();
        assert_eq!(saved["instances"][0]["label"], "build review");
        // A directory at the document path makes the next atomic save fail.
        let backup = doc.with_extension("saved");
        std::fs::rename(&doc, &backup).unwrap();
        std::fs::create_dir(&doc).unwrap();
        let refused = ask(cx, window, 14, label("other"));
        std::fs::remove_dir(&doc).unwrap();
        std::fs::rename(backup, doc).unwrap();
        assert_eq!(refused["ok"], false, "{refused}");
        let status = ask(
            cx,
            window,
            1,
            json!({"cmd":"status","agent":"build review"}),
        );
        assert_eq!(status["result"]["uuid"], pane.to_string(), "{status}");
        assert_eq!(status["result"]["name"], "Renamed");
        assert_eq!(status["result"]["label"], "build review");
        let panes = ask(cx, window, 1, json!({"cmd":"panes"}));
        assert_eq!(
            panes["result"]["projects"][0]["agents"][0]["label"],
            "build review"
        );
        let cleared = ask(cx, window, 14, label(""));
        assert_eq!(cleared["ok"], true, "{cleared}");
        assert!(cleared["result"]["label"].is_null());
        let missing = ask(
            cx,
            window,
            1,
            json!({"cmd":"status","agent":"build review"}),
        );
        assert_eq!(missing["ok"], false, "{missing}");
    });
}

#[test]
fn ctl_open_reuses_a_waiting_tab_behind_the_caller_and_leaves_the_keyboard_alone() {
    use muxel_core::{Instance, SplitDirection, split};

    with_app_drawing(false, |cx, window| {
        let (pane, _session) = add_shell(cx, window);
        let (pid, beside, focus) = window
            .update(cx, |app, window, cx| {
                app.settings.browser_enabled = true;
                app.settings.control_allow_new = muxel_core::control::CreationPolicy::Off;
                app.settings.control_allow_shells = false;
                let pid = app.workspace.active_project.unwrap();
                let mut editor = Instance::editor(pid, None);
                editor.record_opener(Some(pane), 1);
                let beside = editor.id;
                app.workspace.add_instance(editor);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                assert!(split(layout, pane, SplitDirection::Horizontal, beside));
                app.focus_instance(pane, window, cx);
                (pid, beside, window.focused(cx).unwrap())
            })
            .unwrap();
        let command = json!({"cmd":"open","project":"control","url":"https://example.test/@x?y#z"});
        let app = window.entity(cx).unwrap();
        let opened = ask_from(cx, &app, 17, command.clone(), Some(beside), |_| {});
        assert_eq!(opened["ok"], true, "{opened}");
        let page: Uuid = serde_json::from_value(opened["result"]["uuid"].clone()).unwrap();
        assert_eq!(
            opened["result"]["agent"],
            muxel_core::control::short_id(page)
        );
        let again = ask(cx, window, 17, command.clone());
        assert_eq!(again["result"]["uuid"], page.to_string(), "{again}");
        window
            .update(cx, |app, window, _| {
                let layout = app.workspace.project(pid).unwrap().layout.as_ref().unwrap();
                assert_eq!(layout.tab_group(beside).unwrap(), &[beside, page]);
                assert_eq!(layout.shown_tabs(Some(pane), None), [pane, beside]);
                assert!(app.browser_view(page).is_none());
                let tab = app.workspace.instance(page).unwrap();
                assert_eq!(tab.title, "example.test");
                assert_eq!(tab.opened_by, Some(pane));
                assert!(tab.created_at.is_some());
                assert_eq!(
                    tab.browser_url.as_deref(),
                    Some("https://example.test/@x?y#z")
                );
                assert_eq!(app.active_instance, Some(pane));
                assert!(focus.is_focused(window));
            })
            .unwrap();
        assert_eq!(opened["result"]["waiting"], true, "{opened}");
        assert_eq!(again["result"]["waiting"], true, "{again}");
        let (other, created) = window
            .update(cx, |app, _, _| {
                let other = Instance::shell(pid);
                let id = other.id;
                app.workspace.add_instance(other);
                (id, app.workspace.instance(page).unwrap().created_at)
            })
            .unwrap();
        let reused = ask_from(cx, &app, 17, command, Some(other), |_| {});
        assert_eq!(reused["result"]["uuid"], page.to_string());
        window
            .read_with(cx, |app, _| {
                let tab = app.workspace.instance(page).unwrap();
                assert_eq!(tab.opened_by, Some(other));
                assert_eq!(tab.created_at, created);
            })
            .unwrap();
    });
}

#[test]
fn ctl_open_checks_the_address_and_browser_setting_on_the_host() {
    with_app_drawing(false, |cx, window| {
        let _shell = add_shell(cx, window);
        let open = |url: &str| json!({"cmd":"open","project":"active","url":url});
        window
            .update(cx, |app, _, _| app.settings.browser_enabled = true)
            .unwrap();
        let host = "@example.test/";
        let no_user = format!("https://:pass{host}");
        let with_user = format!("http://user:pass{host}");
        for url in [
            "file:///example.txt",
            "about:blank",
            "example.test",
            "https://",
            "http://bad host",
            "https://user@example.test/",
            no_user.as_str(),
            with_user.as_str(),
            "https://@example.test/",
        ] {
            let reply = ask(cx, window, 17, open(url));
            assert_eq!(reply["ok"], false, "{reply}");
            assert_eq!(
                reply["error"],
                "open accepts only http and https web addresses"
            );
        }
        window
            .update(cx, |app, _, _| app.settings.browser_enabled = false)
            .unwrap();
        let reply = ask(cx, window, 17, open("http://example.test/"));
        assert_eq!(reply["ok"], false, "{reply}");
        window
            .read_with(cx, |app, _| assert!(app.browsers.is_empty()))
            .unwrap();
        let missing = ask(
            cx,
            window,
            17,
            json!({"cmd":"open","project":"missing","url":"https://example.test/"}),
        );
        assert_eq!(missing["code"], "unknown_project", "{missing}");
        window
            .update(cx, |app, _, _| {
                app.workspace
                    .add_project(muxel_core::Project::new("control", "other"));
            })
            .unwrap();
        let ambiguous = ask(
            cx,
            window,
            17,
            json!({"cmd":"open","project":"control","url":"https://example.test/"}),
        );
        assert_eq!(ambiguous["code"], "ambiguous_project", "{ambiguous}");
    });
}

#[test]
fn status_remembers_an_unread_question_during_the_next_turn() {
    use muxel_core::AgentActivityState::{Blocked, Done, Working};

    with_app_drawing(false, |cx, window| {
        let (pane, _session) = add_shell(cx, window);
        let status = |cx: &mut TestAppContext| {
            ask(cx, window, 1, json!({"cmd":"status", "agent":pane}))["result"].clone()
        };
        window
            .update(cx, |app, _, _| {
                let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
                activity.observe(None, Done, 100);
                activity.attend(110);
                activity.observe(Some(Done), Blocked, 120);
                activity.observe(Some(Blocked), Working, 130);
            })
            .unwrap();
        let before = status(cx);
        assert_eq!(before["last_spoke_at"], 120, "{before}");
        assert_eq!(before["is_unread"], true);
        window
            .update(cx, |app, _, _| {
                let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
                activity.attend(140);
            })
            .unwrap();
        let after = status(cx);
        assert_eq!(after["last_spoke_at"], 120);
        assert_eq!(after["is_unread"], false);
    });
}

#[test]
fn capabilities_needs_outside_control_but_no_workspace_and_no_pane() {
    let supported = json!({"ok":true,"result":{"operations":[
        {"name":"theme","version":16},
        {"name":"new","version":2},
        {"name":"new.model","version":3},
        {"name":"new.effort","version":3},
        {"name":"new.top_level","version":18},
        {"name":"new.system_prompt","version":4},
        {"name":"new.label","version":14},
        {"name":"new_status","version":2},
        {"name":"label","version":14},
        {"name":"send.launch_id","version":2},
        {"name":"send.session_id","version":5},
        {"name":"close","version":9},
        {"name":"open","version":17},
    ]}});
    let capabilities = || json!({"cmd":"capabilities"});
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, _, _| {
                app.settings.control_enabled = true;
                app.current_workspace = None;
            })
            .unwrap();
        assert_eq!(ask(cx, window, 1, capabilities()), supported);
        let status = ask(cx, window, 1, json!({"cmd":"status"}));
        assert_eq!(status["ok"], false, "a workspace was open: {status}");

        // Every request that goes on to the workspace first compares its panes
        // with the turns muxel is following, and forgets the turn of a closed one.
        add_shell(cx, window);
        let closed = Uuid::new_v4();
        let followed = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |app, _| app.control_turns.contains_key(&closed))
                .unwrap()
        };
        window
            .update(cx, |app, _, _| {
                app.control_turns
                    .insert(closed, ControlTurn::startup("task".into()));
            })
            .unwrap();
        assert_eq!(ask(cx, window, 1, capabilities()), supported);
        assert!(followed(cx), "capabilities went through the panes");
        ask(cx, window, 1, json!({"cmd":"projects"}));
        assert!(!followed(cx), "projects left the turn, so it shows nothing");

        window
            .update(cx, |app, _, _| app.settings.control_enabled = false)
            .unwrap();
        let off = ask(cx, window, 1, capabilities());
        assert_eq!(off["code"], "control_disabled", "{off}");
        assert!(off.get("result").is_none(), "{off}");
    });
}
