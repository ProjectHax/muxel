//! What the control socket does with a request, as a program that writes the
//! JSON itself would send it: which ones reach the app, and which are refused
//! first. The lines are spelled out rather than built from `Command`, since the
//! point is what a client may write.

use super::serve;
use muxel_core::control::Response;
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};

const LAUNCH: &str = "00000000-0000-0000-0000-00000000002a";

/// Send one request line over a socket to `serve`. Returns the reply, and the
/// `cmd` of the request the app was handed, if it was handed one.
fn send_line(line: &str) -> (Value, Option<String>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let (tx, rx) = async_channel::unbounded();
    let app = std::thread::spawn(move || {
        let incoming: super::Incoming = rx.recv_blocking().ok()?;
        incoming.reply.send(Response::ok(json!({}))).unwrap();
        let command = serde_json::to_value(&incoming.command).unwrap();
        Some(command["cmd"].as_str().unwrap().to_string())
    });
    writeln!(client, "{line}").unwrap();
    serve(
        stream,
        "test",
        &tx,
        #[cfg(windows)]
        || {},
    );
    drop(tx);
    let mut reply = String::new();
    BufReader::new(client).read_line(&mut reply).unwrap();
    (serde_json::from_str(&reply).unwrap(), app.join().unwrap())
}

fn send(version: u32, command: Value) -> (Value, Option<String>) {
    send_line(&json!({ "version": version, "token": "test", "command": command }).to_string())
}

/// Whether the app never saw the request and the reply says so, for `reason`.
fn refused(reply: &Value, admitted: &Option<String>, reason: &str) -> bool {
    let error = reply["error"].as_str().unwrap_or_default();
    admitted.is_none()
        && reply["ok"] == false
        && reply["code"] == "unsupported_request"
        && reply["reason"] == reason
        && reply.get("pasted").is_none()
        // A version in the refusal would read as one to retry at.
        && !error.contains(|c: char| c.is_ascii_digit())
}

/// A field this muxel doesn't know may be the guard that makes the request safe,
/// so it can't be dropped, whatever version it is sent at and whichever known
/// option is beside it.
#[test]
fn a_request_this_muxel_does_not_know_is_refused_before_the_app() {
    let with = |mut command: Value, extra: Value| {
        for (field, value) in extra.as_object().unwrap() {
            command[field] = value.clone();
        }
        command
    };
    let prompt = |extra| with(json!({"cmd":"send","agent":"a","text":"hi"}), extra);
    let new = |extra| with(json!({"cmd":"new","project":"p"}), extra);
    let unknown_field = vec![
        (2, prompt(json!({"launch_id":LAUNCH,"only_if_idle":true}))),
        (9, prompt(json!({"launch_id":LAUNCH,"only_if_idle":true}))),
        (1, prompt(json!({"only_if_idle":true}))),
        (1, prompt(json!({"only_if_idle":null}))),
        // `new`'s options sit beside its project in the JSON.
        (2, new(json!({"read_only":true}))),
        (3, new(json!({"model":"sonnet","read_only":true}))),
        (3, new(json!({"effort":"high","read_only":true}))),
        (1, json!({"cmd":"projects","only":"p"})),
    ];
    let unknown_command = vec![
        (1, json!({"cmd":"teleport","agent":"a"})),
        (9, json!({"cmd":"teleport"})),
    ];
    let version = vec![
        (1, prompt(json!({"launch_id":LAUNCH}))),
        (3, prompt(json!({"launch_id":LAUNCH}))),
        (2, prompt(json!({}))),
        (1, prompt(json!({"session_id":"s"}))),
        // The version `launch_id` alone needs: a muxel that knows no
        // `session_id` would take it.
        (2, prompt(json!({"session_id":"s","launch_id":LAUNCH}))),
        (5, prompt(json!({"launch_id":LAUNCH}))),
        (2, new(json!({"model":"sonnet"}))),
        (2, new(json!({"effort":"high"}))),
        (3, new(json!({}))),
        (1, json!({"cmd":"new_status","request_id":LAUNCH})),
    ];
    let mut wrong = Vec::new();
    for (reason, requests) in [
        ("unknown_field", unknown_field),
        ("unknown_command", unknown_command),
        ("version", version),
    ] {
        for (version, command) in requests {
            let sent = format!("v{version} {command}");
            let (reply, admitted) = send(version, command);
            if !refused(&reply, &admitted, reason) {
                wrong.push(format!("{sent}\n  admitted {admitted:?}, answered {reply}"));
            }
        }
    }
    assert!(wrong.is_empty(), "not refused:\n{}", wrong.join("\n"));
    // Written as an array, a field has a place instead of a name to go by.
    let (reply, admitted) = send(2, json!(["send", "a", "hi", false, LAUNCH, true]));
    assert!(admitted.is_none() && reply["ok"] == false, "{reply}");
}

/// The same beside the command, where `caller_instance_id` is itself a guard: it
/// keeps a pane from typing into itself. One written there by mistake, or under
/// another name, can't be dropped either.
#[test]
fn a_field_this_muxel_does_not_know_beside_the_command_is_refused_too() {
    let mut wrong = Vec::new();
    for (field, value) in [
        ("launch_id", json!(LAUNCH)),
        ("caller_pane_id", json!(LAUNCH)),
        ("caller_pane_id", Value::Null),
    ] {
        let mut request = json!({
            "version":1,"token":"test","command":{"cmd":"send","agent":"a","text":"hi"},
        });
        request[field] = value;
        let (reply, admitted) = send_line(&request.to_string());
        if !refused(&reply, &admitted, "unknown_field") {
            wrong.push(format!(
                "{request}\n  admitted {admitted:?}, answered {reply}"
            ));
        }
    }
    assert!(wrong.is_empty(), "not refused:\n{}", wrong.join("\n"));
}

/// Every request a released `muxel ctl` writes, back to the first (0.2.4).
#[test]
fn requests_from_every_released_client_reach_the_app() {
    // `new` always writes its options, unused ones as null.
    let new = |model: Value| {
        json!({
            "cmd":"new","project":"p","cwd":null,"name":null,"placement":"tab",
            "background":true,"focus":false,"preset":null,"model":model,"effort":null,
            "argv":null,"prompt":null,"from":null,"requesting_pane":null,
        })
    };
    for (version, command) in [
        (1, json!({"cmd":"projects"})),
        (1, json!({"cmd":"panes","project":null})),
        (1, json!({"cmd":"status","agent":null})),
        (1, json!({"cmd":"status","agent":"a"})),
        (1, json!({"cmd":"show","agent":"a","full":false})),
        (1, json!({"cmd":"screen","agent":"a","lines":null})),
        (
            1,
            json!({"cmd":"send","agent":"a","text":"hi","force":false}),
        ),
        (
            1,
            json!({"cmd":"send","agent":"a","text":"hi","launch_id":null}),
        ),
        (
            2,
            json!({"cmd":"send","agent":"a","text":"hi","force":true,"launch_id":LAUNCH}),
        ),
        (1, json!({"cmd":"answer","agent":"a","option":"1"})),
        (
            1,
            json!({"cmd":"answer","agent":"a","option":"1","force":true}),
        ),
        (
            1,
            json!({"cmd":"keys","agent":"a","keys":["esc"],"force":true}),
        ),
        (2, new(Value::Null)),
        (3, new(json!("sonnet"))),
        (2, json!({"cmd":"new_status","request_id":LAUNCH})),
        (1, json!({"cmd":"task_list"})),
        (1, json!({"cmd":"task_show","task":"t"})),
        (1, json!({"cmd":"task_take","task":"t"})),
        (
            1,
            json!({"cmd":"task_progress","task":"t","text":"x","percent":5,"status":"done"}),
        ),
        (1, json!({"cmd":"workflow_list"})),
        (1, json!({"cmd":"workflow_status","workflow":"w","runs":3})),
        (1, json!({"cmd":"workflow_run","workflow":"w"})),
        (1, json!({"cmd":"workflow_stop","workflow":"w"})),
        (
            1,
            json!({"cmd":"workflow_enable","workflow":"w","enabled":false}),
        ),
        (1, json!({"cmd":"workflow_pause","paused":true})),
    ] {
        let name = command["cmd"].as_str().unwrap().to_string();
        let sent = format!("v{version} {command}");
        let (reply, admitted) = send(version, command);
        assert_eq!(admitted, Some(name), "{sent}: {reply}");
        assert_eq!(reply["ok"], true, "{sent}: {reply}");
    }
    // Beside the command: the caller's pane, from 0.3.4, and in a task pane its
    // launch proof, from 0.4.2.
    for request in [
        json!({
            "version":1,"token":"test","caller_instance_id":LAUNCH,
            "command":{"cmd":"projects"},
        }),
        json!({
            "version":1,"token":"test","caller_instance_id":LAUNCH,"task_launch_token":"proof",
            "command":{"cmd":"task_list"},
        }),
    ] {
        let (reply, admitted) = send_line(&request.to_string());
        assert_eq!(
            admitted.as_deref(),
            request["command"]["cmd"].as_str(),
            "{reply}"
        );
    }
}

/// A guard named twice is refused, not read as whichever came last.
#[test]
fn a_repeated_guard_is_refused() {
    for guards in [
        format!(r#""launch_id":"{LAUNCH}","launch_id":null"#),
        format!(r#""launch_id":null,"launch_id":"{LAUNCH}""#),
    ] {
        for version in [1, 2] {
            let (reply, admitted) = send_line(&format!(
                r#"{{"version":{version},"token":"test","command":{{"cmd":"send","agent":"a","text":"hi",{guards}}}}}"#
            ));
            assert_eq!((admitted, &reply["ok"]), (None, &json!(false)), "{reply}");
        }
    }
}

/// Without the token a caller is told only that, not what this muxel supports.
#[test]
fn the_token_is_checked_before_what_is_asked() {
    for request in [
        json!({"version":1,"token":"guess","command":{"cmd":"capabilities"}}),
        json!({"version":1,"token":"guess","command":{"cmd":"teleport"}}),
        json!({"version":1,"token":"guess","command":{"cmd":"projects","only":"p"}}),
        json!({"version":1,"token":"guess","only":"p","command":{"cmd":"projects"}}),
    ] {
        let (reply, admitted) = send_line(&request.to_string());
        assert_eq!(admitted, None);
        assert!(reply.get("code").is_none(), "{reply}");
        assert!(
            reply["error"].as_str().unwrap().contains("wrong token"),
            "{reply}"
        );
    }
}
