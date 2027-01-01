//! Which requests a running muxel takes. [`COMMANDS`] names every command and
//! field a request may carry, and the request version each needs. The client
//! takes its version from it, the host checks an arriving request against it and
//! `capabilities` reports it, so the three can't disagree.

use super::{
    CLOSE_VERSION, Command, Error, ErrorCode, GUARDED_SEND_VERSION, LABEL_VERSION, OPEN_VERSION,
    PARAMETERIZED_NEW_VERSION, PINNED_SEND_VERSION, PROTOCOL_VERSION, Request,
    SYSTEM_PROMPT_VERSION,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// One command as it is written in a request.
struct CommandSpec {
    /// Its `cmd`.
    name: &'static str,
    /// The version of a request that uses none of `versioned`.
    version: u32,
    fields: &'static [&'static str],
    /// Fields that need a later version, so that a host too old to know one
    /// refuses the request instead of ignoring the field.
    versioned: &'static [(&'static str, u32)],
}

/// A command and fields at version 1, which `capabilities` never lists. Give a new
/// command a version above 1 if scripts should find it there.
const fn plain(name: &'static str, fields: &'static [&'static str]) -> CommandSpec {
    CommandSpec {
        name,
        version: PROTOCOL_VERSION,
        fields,
        versioned: &[],
    }
}

/// Every field of a [`Request`]. A new one needs its name here: a host refuses
/// what isn't named.
const REQUEST_FIELDS: &[&str] = &[
    "version",
    "token",
    "caller_instance_id",
    "task_launch_token",
    "command",
];

/// A new command or field needs its line here: a host refuses what isn't named.
/// One that changes what an existing command does goes in `versioned`, under a
/// version no released muxel uses.
const COMMANDS: &[CommandSpec] = &[
    plain("capabilities", &[]),
    CommandSpec {
        name: "theme",
        version: super::theme::VERSION,
        fields: &["request"],
        versioned: &[],
    },
    plain("projects", &[]),
    plain("panes", &["project"]),
    CommandSpec {
        name: "new",
        version: GUARDED_SEND_VERSION,
        fields: &[
            "project",
            "cwd",
            "name",
            "placement",
            "background",
            "focus",
            "preset",
            "argv",
            "prompt",
            "from",
            "requesting_pane",
        ],
        versioned: &[
            ("model", PARAMETERIZED_NEW_VERSION),
            ("effort", PARAMETERIZED_NEW_VERSION),
            ("top_level", super::TOP_LEVEL_VERSION),
            ("system_prompt", SYSTEM_PROMPT_VERSION),
            ("label", LABEL_VERSION),
        ],
    },
    CommandSpec {
        name: "new_status",
        version: GUARDED_SEND_VERSION,
        fields: &["request_id"],
        versioned: &[],
    },
    CommandSpec {
        name: "label",
        version: LABEL_VERSION,
        fields: &["agent", "text"],
        versioned: &[],
    },
    plain("status", &["agent"]),
    plain("show", &["agent", "full"]),
    plain("screen", &["agent", "lines"]),
    CommandSpec {
        name: "send",
        version: PROTOCOL_VERSION,
        fields: &["agent", "text", "force"],
        versioned: &[
            ("launch_id", GUARDED_SEND_VERSION),
            ("session_id", PINNED_SEND_VERSION),
        ],
    },
    plain("answer", &["agent", "option", "force"]),
    plain("keys", &["agent", "keys", "force"]),
    CommandSpec {
        name: "close",
        version: CLOSE_VERSION,
        fields: &["agents", "force"],
        versioned: &[],
    },
    CommandSpec {
        name: "open",
        version: OPEN_VERSION,
        fields: &["project", "url"],
        versioned: &[],
    },
    plain("task_list", &[]),
    plain("task_show", &["task"]),
    plain("task_take", &["task"]),
    plain("task_progress", &["task", "text", "percent", "status"]),
    plain("workflow_list", &[]),
    plain("workflow_status", &["workflow", "runs"]),
    plain("workflow_run", &["workflow"]),
    plain("workflow_stop", &["workflow"]),
    plain("workflow_enable", &["workflow", "enabled"]),
    plain("workflow_pause", &["paused"]),
];

fn spec(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|command| command.name == name)
}

/// The version a request for `command` must carry: the highest among the command
/// and the fields it uses.
pub fn request_version(command: &Command) -> u32 {
    let sent = serde_json::to_value(command).unwrap_or_default();
    let Some(spec) = sent["cmd"].as_str().and_then(spec) else {
        return PROTOCOL_VERSION;
    };
    spec.versioned
        .iter()
        .filter(|(field, _)| !sent[*field].is_null())
        .fold(spec.version, |highest, (_, version)| highest.max(*version))
}

/// The reply to `capabilities`: each command, and each field as `command.field`,
/// that needs a request version above [`PROTOCOL_VERSION`]. It says what this
/// muxel can be asked for, not what its settings allow or an agent is ready for.
pub fn capabilities() -> Value {
    let mut operations = Vec::new();
    for command in COMMANDS {
        if command.version > PROTOCOL_VERSION {
            operations.push(json!({ "name": command.name, "version": command.version }));
        }
        for (field, version) in command.versioned {
            let name = format!("{}.{field}", command.name);
            operations.push(json!({ "name": name, "version": version }));
        }
    }
    json!({ "operations": operations })
}

/// Read one request line, or say why it is refused. `authorized` judges its token
/// first, so a caller without the right one learns nothing about the rest.
pub fn read_request(line: &str, authorized: impl FnOnce(&str) -> bool) -> Result<Request, Error> {
    #[derive(Deserialize)]
    struct Arrived {
        token: String,
        command: Value,
        #[serde(flatten)]
        beside: Map<String, Value>,
    }
    let malformed = |error: serde_json::Error| format!("not a muxel ctl request: {error}");
    let arrived: Arrived = serde_json::from_str(line).map_err(malformed)?;
    if !authorized(&arrived.token) {
        return Err("wrong token: run `muxel ctl` as the user running muxel".into());
    }
    if let Some(field) = arrived
        .beside
        .keys()
        .find(|field| !REQUEST_FIELDS.contains(&field.as_str()))
    {
        return Err(unsupported(
            "unknown_field",
            format!(
                "this muxel doesn't know the field `{field}` beside `command`, so nothing was \
                 done: an option of the command goes inside `command`"
            ),
        ));
    }
    check_names(&arrived.command)?;
    // Read from the line again: a `Value` keeps only the last of a repeated
    // field, and a request that names a guard twice must still be refused.
    let request: Request = serde_json::from_str(line).map_err(malformed)?;
    if request.version != request_version(&request.command) {
        return Err(unsupported(
            "version",
            "this request's version isn't the one its command and fields need, so nothing was \
             done: run `ctl` with the running muxel's own binary, which picks the version itself"
                .into(),
        ));
    }
    Ok(request)
}

/// Refuse a command or field this muxel doesn't know. Reading it as a [`Command`]
/// would drop an unknown field in silence, and carry out a guarded request as if
/// the guard had never been asked for.
fn check_names(command: &Value) -> Result<(), Error> {
    // Without a `cmd` it isn't a command at all, which reading it reports.
    let Some((sent, name)) = command
        .as_object()
        .and_then(|sent| Some((sent, sent.get("cmd")?.as_str()?)))
    else {
        return Ok(());
    };
    let Some(spec) = spec(name) else {
        return Err(unsupported(
            "unknown_command",
            format!(
                "this muxel has no `{name}` request, so nothing was done: run `ctl` with the \
                 running muxel's own binary"
            ),
        ));
    };
    let known = |field: &str| {
        field == "cmd"
            || spec.fields.contains(&field)
            || spec.versioned.iter().any(|(name, _)| *name == field)
    };
    match sent.keys().find(|field| !known(field)) {
        Some(field) => Err(unsupported(
            "unknown_field",
            format!(
                "this muxel doesn't know the field `{field}` of a `{name}` request, so nothing \
                 was done: `muxel ctl capabilities` lists the newer options it supports"
            ),
        )),
        None => Ok(()),
    }
}

/// Never names a version: a caller that switched to it could lose the very guard
/// this refusal is about.
fn unsupported(reason: &str, message: String) -> Error {
    Error::new(ErrorCode::UnsupportedRequest, message).with_reason(reason)
}

#[cfg(test)]
mod tests {
    use super::{COMMANDS, Command, REQUEST_FIELDS, Request, request_version};
    use crate::control::{NewOptions, NewPlacement, TaskLaunchToken};
    use std::collections::BTreeSet;
    use uuid::Uuid;

    /// A command missing from the table would be refused by the very muxel that
    /// has it. Serde lists the commands it knows when it meets one it doesn't.
    #[test]
    fn the_table_names_every_command() {
        let error = serde_json::from_str::<Command>(r#"{"cmd":"?"}"#)
            .unwrap_err()
            .to_string();
        let (_, expected) = error.split_once("expected one of ").expect(&error);
        let known: BTreeSet<&str> = expected.split('`').skip(1).step_by(2).collect();
        let named: BTreeSet<&str> = COMMANDS.iter().map(|command| command.name).collect();
        assert_eq!(named, known);
        assert_eq!(named.len(), COMMANDS.len(), "a command is named twice");
    }

    /// The same for fields: each command here has all of its fields set, so what
    /// it serializes to is every name it can send. `NewOptions` is written out in
    /// full, as a default one leaves out the fields it skips.
    #[test]
    fn the_table_names_every_field() {
        let text = || Some("x".to_string());
        let every = [
            Command::Capabilities,
            Command::Theme {
                request: crate::control::ThemeRequest::Show,
            },
            Command::Projects,
            Command::Panes { project: text() },
            Command::New {
                project: "x".into(),
                options: NewOptions {
                    cwd: Some("x".into()),
                    name: text(),
                    label: text(),
                    top_level: true,
                    placement: NewPlacement::Right,
                    background: true,
                    focus: true,
                    preset: text(),
                    model: text(),
                    effort: text(),
                    argv: Some(vec!["x".into()]),
                    prompt: text(),
                    system_prompt: text(),
                    system_prompt_file: Some("x".into()),
                    from: text(),
                    requesting_pane: Some(Uuid::nil()),
                    no_wait: true,
                    wait_delivery: true,
                },
            },
            Command::NewStatus {
                request_id: Uuid::nil(),
            },
            Command::Label {
                agent: "x".into(),
                text: "example".into(),
            },
            Command::Status { agent: text() },
            Command::Show {
                agent: "x".into(),
                full: true,
            },
            Command::Screen {
                agent: "x".into(),
                lines: Some(1),
            },
            Command::Send {
                agent: "x".into(),
                text: "x".into(),
                force: true,
                launch_id: Some(Uuid::nil()),
                session_id: text(),
            },
            Command::Answer {
                agent: "x".into(),
                option: "1".into(),
                force: true,
            },
            Command::Keys {
                agent: "x".into(),
                keys: vec!["esc".into()],
                force: true,
            },
            Command::Close {
                agents: vec!["x".into()],
                force: true,
            },
            Command::Open {
                project: "x".into(),
                url: "https://example.test/".into(),
            },
            Command::TaskList,
            Command::TaskShow { task: "x".into() },
            Command::TaskTake { task: "x".into() },
            Command::TaskProgress {
                task: "x".into(),
                text: "x".into(),
                percent: Some(1),
                status: text(),
            },
            Command::WorkflowList,
            Command::WorkflowStatus {
                workflow: "x".into(),
                runs: Some(1),
            },
            Command::WorkflowRun {
                workflow: "x".into(),
            },
            Command::WorkflowStop {
                workflow: "x".into(),
            },
            Command::WorkflowEnable {
                workflow: "x".into(),
                enabled: true,
            },
            Command::WorkflowPause { paused: true },
        ];
        assert_eq!(every.len(), COMMANDS.len());
        for command in &every {
            let sent = serde_json::to_value(command).unwrap();
            let sent = sent.as_object().unwrap();
            let spec = super::spec(sent["cmd"].as_str().unwrap()).unwrap();
            let named: BTreeSet<&str> = spec
                .fields
                .iter()
                .copied()
                .chain(spec.versioned.iter().map(|(field, _)| *field))
                .chain(["cmd"])
                .collect();
            let sent: BTreeSet<&str> = sent.keys().map(String::as_str).collect();
            assert_eq!(named, sent, "{}", spec.name);
        }
    }

    /// The same for the fields beside the command. Also written out in full, as the
    /// optional ones are left out when unset.
    #[test]
    fn the_list_names_every_field_beside_the_command() {
        let sent = serde_json::to_value(Request {
            version: 1,
            token: "x".into(),
            caller_instance_id: Some(Uuid::nil()),
            task_launch_token: Some(TaskLaunchToken("x".into())),
            command: Command::Projects,
        })
        .unwrap();
        let sent: BTreeSet<&str> = sent
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            REQUEST_FIELDS.iter().copied().collect::<BTreeSet<_>>(),
            sent
        );
    }

    /// An option left out, or sent as null, asks for nothing and needs no
    /// later version.
    #[test]
    fn only_options_in_use_raise_the_version() {
        let version =
            |command: serde_json::Value| request_version(&serde_json::from_value(command).unwrap());
        let id = Uuid::nil();
        for (command, expected) in [
            (serde_json::json!({"cmd":"capabilities"}), 1),
            (serde_json::json!({"cmd":"send","agent":"a","text":"t"}), 1),
            (
                serde_json::json!({"cmd":"send","agent":"a","text":"t","launch_id":null}),
                1,
            ),
            (
                serde_json::json!({"cmd":"send","agent":"a","text":"t","launch_id":id}),
                2,
            ),
            (
                serde_json::json!({"cmd":"send","agent":"a","text":"t","session_id":null}),
                1,
            ),
            (
                serde_json::json!({"cmd":"send","agent":"a","text":"t","session_id":"s","launch_id":id}),
                5,
            ),
            (serde_json::json!({"cmd":"new_status","request_id":id}), 2),
            (serde_json::json!({"cmd":"new","project":"p"}), 2),
            (
                serde_json::json!({"cmd":"new","project":"p","top_level":true}),
                18,
            ),
            (
                serde_json::json!({"cmd":"new","project":"p","name":"QA","label":null}),
                2,
            ),
            (
                serde_json::json!({"cmd":"new","project":"p","label":"review","model":"m"}),
                14,
            ),
            (
                serde_json::json!({"cmd":"new","project":"p","model":null}),
                2,
            ),
            (
                serde_json::json!({"cmd":"new","project":"p","effort":"high"}),
                3,
            ),
        ] {
            assert_eq!(version(command.clone()), expected, "{command}");
        }
    }
}
