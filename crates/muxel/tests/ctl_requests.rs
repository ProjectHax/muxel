//! `muxel ctl`, through the real binary, against a host older or newer than it.
//!
//! The host is a loopback listener behind an endpoint file. It answers every
//! request with the same line and keeps what it was asked, so a test sees both
//! what the command printed and whether it asked for anything more.

use muxel_core::control::{ENDPOINT_FILE, Endpoint};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run `muxel ctl ARGS` against a host that answers `reply`. Returns the exit
/// code, the JSON printed, and each request's version and command.
fn ctl(args: &[&str], reply: &str) -> (Option<i32>, Value, Vec<Value>) {
    let root = std::env::temp_dir().join(format!("muxel-ctl-requests-{}", uuid::Uuid::new_v4()));
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = Endpoint {
        version: 1,
        port: listener.local_addr().unwrap().port(),
        token: "test".into(),
        pid: std::process::id(),
        exe: None,
    };
    std::fs::write(
        data.join(ENDPOINT_FILE),
        serde_json::to_vec(&endpoint).unwrap(),
    )
    .unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_muxel"));
    command
        .arg("--user-data-dir")
        .arg(&root)
        .arg("ctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // This test may itself run in a muxel pane.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("MUXEL_") {
            command.env_remove(key);
        }
    }
    let mut child = command.spawn().unwrap();
    let mut asked = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("muxel ctl {args:?} did not exit");
        }
        if let Ok((mut stream, _)) = listener.accept() {
            stream.set_nonblocking(false).unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            asked.push(json!({"version":request["version"],"command":request["command"]}));
            writeln!(stream, "{reply}").unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let printed = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| json!(String::from_utf8_lossy(&output.stdout)));
    (output.status.code(), printed, asked)
}

#[test]
fn ctl_theme_sends_the_hooks_path_once_even_if_the_host_is_too_old() {
    let (code, printed, asked) = ctl(
        &["theme", "--file", "desktop.json", "Desk"],
        r#"{"ok":false,"code":"unsupported_request","reason":"unknown_command","error":"unknown command"}"#,
    );
    assert_eq!(code, Some(1), "{printed}");
    assert_eq!(printed["code"], "unsupported_request");
    assert_eq!(asked.len(), 1, "{asked:?}");
    let path = std::env::current_dir().unwrap().join("desktop.json");
    assert_eq!(
        asked[0],
        json!({"version":16,"command":{"cmd":"theme","request":{"follow":{
            "source":"file","path":path,"name":"Desk"
        }}}})
    );
}

#[test]
fn capabilities_prints_what_the_host_supports_and_which_host_it_is() {
    // A later host may list more, and say more about each.
    let reply = json!({"ok":true,"result":{
        "operations":[{"name":"send.launch_id","version":2},{"name":"later","version":40,"more":1}],
        "later":true,
    }});
    let (code, printed, asked) = ctl(&["capabilities"], &reply.to_string());
    assert_eq!(code, Some(0), "{printed}");
    assert_eq!(printed["operations"], reply["result"]["operations"]);
    assert_eq!(printed["later"], true);
    assert!(printed["host"].is_string(), "{printed}");
    assert_eq!(
        asked,
        [json!({"version":1,"command":{"cmd":"capabilities"}})]
    );
}

/// A host from before `capabilities` answers as it does any command it can't
/// read. That leaves its support unknown; its status would say no more.
#[test]
fn capabilities_against_an_older_host_fails_without_asking_anything_else() {
    let (code, printed, asked) = ctl(
        &["capabilities"],
        r#"{"ok":false,"error":"not a muxel ctl request: unknown variant `capabilities`, expected one of `projects`, `panes` at line 1 column 97"}"#,
    );
    assert_eq!(code, Some(1), "{printed}");
    assert_eq!(printed["ok"], false);
    assert!(printed.get("operations").is_none(), "{printed}");
    assert_eq!(asked.len(), 1, "{asked:?}");
}

/// A refusal under a code this client knows says the prompt didn't go in. One
/// under a code from a later host, which is how a client from before
/// `unsupported_request` reads it, still fails, but claims neither.
#[test]
fn a_refused_send_claims_only_what_its_code_says() {
    for (code, outcome) in [
        ("unsupported_request", "not_delivered"),
        ("a_later_code", "unconfirmed"),
    ] {
        let reply = json!({
            "ok":false,"code":code,"reason":"unknown_field","error":"refused","later":{"more":1},
        });
        let (exit, printed, asked) = ctl(&["send", "a", "hi"], &reply.to_string());
        assert_eq!(exit, Some(1), "{printed}");
        assert_eq!(printed["ok"], false);
        assert_eq!(printed["reason"], "unknown_field", "{printed}");
        assert_eq!(printed["outcome"], outcome, "{printed}");
        assert!(printed.get("pasted").is_none(), "{printed}");
        assert_eq!(asked.len(), 1, "the prompt was sent again: {asked:?}");
    }
}
