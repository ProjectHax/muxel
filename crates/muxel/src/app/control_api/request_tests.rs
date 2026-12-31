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
                let editor = Instance::editor(pid, None);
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
        let again = ask(cx, window, 17, command);
        assert_eq!(again["result"]["uuid"], page.to_string(), "{again}");
        window
            .update(cx, |app, window, _| {
                let layout = app.workspace.project(pid).unwrap().layout.as_ref().unwrap();
                assert_eq!(layout.tab_group(beside).unwrap(), &[beside, page]);
                assert_eq!(layout.shown_tabs(Some(pane), None), [pane, beside]);
                assert!(app.browser_view(page).is_none());
                let tab = app.workspace.instance(page).unwrap();
                assert_eq!(tab.title, "example.test");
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
fn capabilities_needs_outside_control_but_no_workspace_and_no_pane() {
    let supported = json!({"ok":true,"result":{"operations":[
        {"name":"new","version":2},
        {"name":"new.model","version":3},
        {"name":"new.effort","version":3},
        {"name":"new_status","version":2},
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
