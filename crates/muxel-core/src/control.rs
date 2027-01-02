//! Outside control: the protocol behind `muxel ctl`, which lets another program on
//! this computer — an orchestrating agent such as Grok Bot — list muxel's projects,
//! panes and agents, see what each agent is doing, read what it was last asked and
//! what it answered, and type into it.
//!
//! This is the pure half. The running app (`muxel` crate, `control.rs`) listens on
//! a loopback port named in [`ENDPOINT_FILE`] and answers each [`Request`] from its
//! live state; the `muxel ctl` command line is the client. Parsing the command line,
//! resolving "which agent", naming keys, finding the question an agent is blocked
//! on and deciding when a turn is over all live here, deterministic and tested.

use crate::pane::PaneNode;
use crate::workflow::run::HISTORY_CAP;
use crate::{AgentActivity, SplitDirection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// Work an agent's screen says is still running beside its turn. Read from the
/// screen every time, so it is never persisted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundWork {
    pub shells: u32,
    pub monitors: u32,
    /// Running subagents, which the agent's screen may name without a count.
    pub subagents: bool,
}

impl BackgroundWork {
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

mod request;
pub use request::{capabilities, read_request, request_version};
pub mod theme;
pub use theme::{ThemeChoice, ThemeRequest};
mod new;
pub use new::{
    MAX_LABEL_CHARS, MAX_PROMPT_CHARS, NewOptions, NewPlacement, place_new_pane,
    place_new_pane_beside,
};
mod startup;
pub use startup::{StartupFailure, StartupTurn, StartupTurnOwner, StartupTurnState};
mod delivery;
pub use delivery::{PromptDelivery, PromptOutcome, StartupBlocker, StartupBlockerKind};
mod choices;
pub use choices::{Choice, Choices, choices_on};
mod card;
pub use card::{CardPrompt, card_lines, card_prompt, card_value, is_hidden_char};
mod approval;
pub use approval::{
    APPROVAL_ARM_DELAY_MS, APPROVAL_TIMEOUT_MS, ApprovalQueue, CreationDecision, CreationPolicy,
    LaunchClass, PendingApproval, creation_decision, creation_refusal,
};

/// Endpoint and plain-request version. Guards and plain creation require v2.
pub const PROTOCOL_VERSION: u32 = 1;
/// An older v1 host ignores unknown fields but rejects this request version
/// before forwarding a guarded send to the app.
pub const GUARDED_SEND_VERSION: u32 = 2;
/// Model/effort fields must never be silently ignored by older creation hosts.
pub const PARAMETERIZED_NEW_VERSION: u32 = 3;
/// So must a system prompt: without it the agent would run on the preset's.
pub const SYSTEM_PROMPT_VERSION: u32 = 4;
/// A send that must stay in one conversation. A host too old to check it
/// refuses the version, so it can't type into another conversation instead.
pub const PINNED_SEND_VERSION: u32 = 5;
/// Close the named panes as one request.
pub const CLOSE_VERSION: u32 = 9;
/// Set or clear a pane label independently of its current title.
pub const LABEL_VERSION: u32 = 14;
/// Open a web page in a project.
pub const OPEN_VERSION: u32 = 17;
/// Refuse to silently attach a parent on a host that predates --top-level.
pub const TOP_LEVEL_VERSION: u32 = 18;

/// The file, in muxel's data directory, where the running app says how to reach
/// it. The owner-only file holds the profile's connection credential.
pub const ENDPOINT_FILE: &str = "control.json";

/// The environment variable that tells a program muxel starts in a pane which
/// pane it runs in: the pane's `uuid`, which works as AGENT. Only a pane on this
/// computer has one; a remote pane is kept from taking one (see `ssh`).
pub const INSTANCE_ID_ENV: &str = "MUXEL_INSTANCE_ID";

/// Set only in the environment of a local task pane's launched program.
pub const TASK_LAUNCH_TOKEN_ENV: &str = "MUXEL_TASK_LAUNCH_PROOF";
pub const TMUX_TASK_LAUNCH_FLAG: &str = "--tmux-task-launch";
pub type TaskLaunchHash = [u8; 32];

pub fn task_launch_refusal(has_pane: bool, has_proof: bool, launch_ready: bool) -> Error {
    if !has_pane || (launch_ready && !has_proof) {
        "outside control is off: this process did not receive the task pane's environment. Run `ctl task` from a tool that inherits that environment.".into()
    } else if !launch_ready {
        "outside control is off: no task launch proof is available for this process. Relaunch the task pane if it was started before launch proofs were available. Run `ctl task` from a tool that inherits the task pane's environment.".into()
    } else {
        "outside control is off: `ctl task` needs the proof from the current task pane launch."
            .into()
    }
}

#[cfg(test)]
#[test]
fn task_launch_refusal_names_missing_environment_and_preupgrade_relaunch() {
    for (pane, proof, launch) in [(false, false, false), (true, false, true)] {
        assert!(
            task_launch_refusal(pane, proof, launch)
                .message
                .contains("did not receive the task pane's environment")
        );
    }
    assert!(
        task_launch_refusal(true, false, false)
            .message
            .contains("Relaunch the task pane")
    );
}

/// Plaintext only while constructing a pane environment or a control request.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskLaunchToken(pub String);

impl std::fmt::Debug for TaskLaunchToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TaskLaunchToken(..)")
    }
}

/// How long after a prompt is sent an agent may take to visibly start working
/// before `wait` stops expecting it to.
pub const REPLY_GRACE_MS: i64 = 30_000;

/// The same for an answer to a question: an agent takes one in at once, and one
/// that goes straight back to idle ("No, and tell me what to do instead") never
/// shows a turn at all, so `wait` gives up expecting one sooner.
pub const ANSWER_GRACE_MS: i64 = 5_000;

/// Lines `screen` returns by default, and at most.
pub const SCREEN_LINES: usize = 60;
pub const SCREEN_LINES_MAX: usize = 2000;

/// How to reach the running app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub version: u32,
    pub port: u16,
    pub token: String,
    pub pid: u32,
    /// The running muxel binary — how an agent on a computer whose muxel lives
    /// somewhere unexpected finds the command to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
}

/// One request: one line of JSON on a fresh connection.
///
/// A host refuses a field here that it doesn't know. A client that adds one to
/// every request can't talk to any older host, so leave a new field out unless
/// it is in use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    pub token: String,
    /// The calling pane, if this client runs inside one. A declared label,
    /// not an authenticated identity; older hosts ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_instance_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_launch_token: Option<TaskLaunchToken>,
    pub command: Command,
}

/// What a request asks for. The app answers each from its live state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "each request carries one command; boxing adds an allocation without reducing a collection"
)]
pub enum Command {
    /// Which commands and options this muxel supports, whatever is open in it.
    Capabilities,
    /// Read or change this data directory's desktop theme.
    Theme { request: ThemeRequest },
    /// Every project, with a count of its agents by status.
    Projects,
    /// The pane layout and every agent, of one project or all of them.
    Panes {
        #[serde(default)]
        project: Option<String>,
    },
    /// Open a terminal in a project: a tab in the calling pane's group, else in
    /// the focused one.
    New {
        project: String,
        #[serde(flatten)]
        options: NewOptions,
    },
    /// Poll a creation approval without keeping a connection open.
    NewStatus { request_id: Uuid },
    /// Change a saved routing label without renaming the pane.
    Label {
        agent: String,
        #[serde(default)]
        text: String,
    },
    /// Open a web page without selecting its pane.
    Open { project: String, url: String },
    /// One agent's state, or every agent's.
    Status {
        #[serde(default)]
        agent: Option<String>,
    },
    /// An agent's last prompt, last reply and pending question.
    Show {
        agent: String,
        /// The whole last turn rather than only its final message.
        #[serde(default)]
        full: bool,
    },
    /// The raw text of an agent's terminal.
    Screen {
        agent: String,
        #[serde(default)]
        lines: Option<usize>,
    },
    /// Type a prompt and press Enter.
    Send {
        agent: String,
        text: String,
        /// Type even though the agent is working or blocked.
        #[serde(default)]
        force: bool,
        /// Refuse if the pane no longer has this terminal launch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_id: Option<Uuid>,
        /// Refuse unless muxel can confirm that the agent is in this
        /// conversation (see [`check_session_id`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// Pick a numbered option of the question the agent is blocked on.
    Answer {
        agent: String,
        option: String,
        /// Override the caller's own-pane guard only.
        #[serde(default, skip_serializing_if = "is_false")]
        force: bool,
    },
    /// Press keys (see [`key_bytes`]).
    Keys {
        agent: String,
        keys: Vec<String>,
        /// Override the caller's own-pane guard only.
        #[serde(default, skip_serializing_if = "is_false")]
        force: bool,
    },
    /// Close all the named panes or none of them.
    Close {
        agents: Vec<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        force: bool,
    },
    /// The Tasks panel's open tasks.
    TaskList,
    /// One task with its progress notes. `task` is its id or an id prefix.
    TaskShow { task: String },
    /// Take a task: assign it to this user and start it.
    TaskTake { task: String },
    /// Report progress on a task, optionally with a percentage or a new
    /// status (`in_progress`, `blocked`, `done`).
    TaskProgress {
        task: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        percent: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    /// Every saved workflow, with its state.
    WorkflowList,
    /// One workflow with its steps, its run in flight and its last `runs` runs
    /// (5 when absent). `workflow` is an id or id prefix, a name, or
    /// `project/name`.
    WorkflowStatus {
        workflow: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runs: Option<usize>,
    },
    /// Queue a run of a workflow now.
    WorkflowRun { workflow: String },
    /// Stop a workflow's run in flight.
    WorkflowStop { workflow: String },
    /// Switch a workflow's schedule on or off.
    WorkflowEnable { workflow: String, enabled: bool },
    /// Pause or resume every workflow.
    WorkflowPause { paused: bool },
}

impl Command {
    /// Task commands, available with outside control off to an authenticated
    /// local task pane on its own task.
    pub fn is_task(&self) -> bool {
        matches!(
            self,
            Command::TaskList
                | Command::TaskShow { .. }
                | Command::TaskTake { .. }
                | Command::TaskProgress { .. }
        )
    }

    /// Workflow commands. Unlike [`Self::is_task`] commands they need outside
    /// control on.
    pub fn is_workflow(&self) -> bool {
        matches!(
            self,
            Command::WorkflowList
                | Command::WorkflowStatus { .. }
                | Command::WorkflowRun { .. }
                | Command::WorkflowStop { .. }
                | Command::WorkflowEnable { .. }
                | Command::WorkflowPause { .. }
        )
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The reply to a [`Request`]: one line of JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Why it failed, when that is one of the [`ErrorCode`]s.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_code"
    )]
    pub code: Option<ErrorCode>,
    /// A stable detail of a refusal or a lost reply, even without a code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Present and true once input may have reached the pane: after a paste that
    /// may have gone in, or a key of `keys` or `answer`. A writer error may leave
    /// partial input; a paste tmux refused typed nothing and leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pasted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Deadline (unix ms) until which the user can undo this pane's close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_until: Option<i64>,
    /// Which panes refused a batch close. Nothing in the batch closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<Refusal>,
}

/// One name as supplied to `close`, the pane it resolved to if any, and why it stayed open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<Uuid>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_code"
    )]
    pub code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub error: String,
}

impl Response {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            code: None,
            reason: None,
            pasted: None,
            error: None,
            undo_until: None,
            refused: Vec::new(),
        }
    }

    pub fn err(error: impl Into<Error>) -> Self {
        let error = error.into();
        Self {
            ok: false,
            result: None,
            code: error.code,
            reason: error.reason,
            pasted: error.pasted,
            error: Some(error.message),
            undo_until: error.undo_until,
            refused: error.refused,
        }
    }

    /// The result, or why there is none.
    pub fn into_result(self) -> Result<Value, Error> {
        if self.ok {
            return Ok(self.result.unwrap_or(Value::Null));
        }
        Err(Error {
            code: self.code,
            reason: self.reason,
            pasted: self.pasted,
            message: self
                .error
                .unwrap_or_else(|| "muxel refused the request".into()),
            undo_until: self.undo_until,
            refused: self.refused,
        })
    }
}

/// A code from a newer muxel, which this one doesn't know, reads as none rather
/// than making the whole reply unreadable.
fn known_code<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<ErrorCode>, D::Error> {
    Ok(Option::<Value>::deserialize(de)?.and_then(|code| serde_json::from_value(code).ok()))
}

/// Why `muxel ctl` didn't type into an agent, or couldn't reach muxel, as a word a
/// script can act on; `error` says the same for people and may be reworded. Other
/// failures such as a bad command line carry only `error`.
///
/// These refusals type nothing, except `input_changed` (input was interrupted
/// and may have reached the pane) and `keys_partly_pressed` (some keys went in).
/// A lost reply after sending has an uncertain outcome. Inspect the agent before retrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// No pane matches the supplied name or no pane holds the keyboard.
    UnknownAgent,
    /// More than one pane matches the supplied name or ID prefix.
    AmbiguousAgent,
    /// No project matches the supplied name or there is no active project.
    UnknownProject,
    /// More than one project matches the supplied name or ID prefix.
    AmbiguousProject,
    /// Outside control was revoked before the mutation.
    ControlDisabled,
    /// Outside terminal creation is Off.
    CreationDisabled,
    /// Literal argv, a shell launch, or typing into a shell or literal-argv pane
    /// needs the shell/command grant.
    CommandPermissionRequired,
    /// The user denied this creation request.
    ApprovalDenied,
    /// No approval arrived within 120 seconds of admission.
    ApprovalTimeout,
    /// Only configured non-shell terminal presets accept user tasks.
    PromptUnsupported,
    /// A preset cannot safely express the requested model or effort override, or
    /// muxel can never confirm which conversation the agent of a pinned send is
    /// in: `reason` then says why.
    ParameterUnsupported,
    /// The agent is working: `wait` for it (or `send --force`).
    Working,
    /// The agent is waiting on a question: `answer` it, or press `keys`. With
    /// `reason: prompt_hidden`, muxel can't see its input box.
    Blocked,
    /// Text is in the way in the agent's input box: `reason` says what kind.
    DraftPresent,
    /// The agent is still starting: try again in a moment.
    Starting,
    /// Input is refused while the pane is held for closing. Reads still work.
    /// `undo_until` is present only during its countdown; otherwise `reason`
    /// describes `counting_down`, `checking`, `awaiting_decision` or `restoring`
    /// with no deadline. A countdown whose wall-clock deadline elapsed (for
    /// example across suspend) omits that expired deadline too.
    Closing,
    /// Muxel is quitting or restarting. Nothing was typed by this operation.
    Departing,
    /// The pane isn't running this session, or its program failed to start.
    NotRunning,
    /// The agent's program has exited, or the addressed UUID is no longer in
    /// this workspace. A missing pane does not prove a remote process is dead.
    Exited,
    /// Another request holds the shared tmux claim, or another `send` from this
    /// muxel hasn't pressed its Enter yet.
    ClaimedElsewhere,
    /// The pane's terminal was replaced since the caller inspected it.
    LaunchMismatch,
    /// The agent isn't confirmed to be in the conversation the caller named:
    /// `reason` is `conversation_changed` or `conversation_unconfirmed`.
    SessionMismatch,
    /// Closing or shutdown interrupted typing, or prompt input intervened before Enter.
    /// `pasted: true` means some text or keys may already have reached the pane.
    InputChanged,
    /// The provider cannot insert these characters literally. Nothing was typed.
    UnsupportedInput,
    /// A pane behind tmux takes ctl input only through tmux, at the agent's own
    /// tmux pane, and that pane couldn't be found or has gone. Nothing was typed.
    TmuxPaneUnresolved,
    /// A tmux pane mode is open. Leave it before retrying; nothing was typed.
    TmuxPaneInMode,
    /// tmux refused the input, couldn't be run, or (`reason` is `tmux_unanswered`)
    /// didn't say in time whether another muxel is using the agent. Nothing was typed.
    TmuxRefused,
    /// Some of a `keys` request's keys were pressed, then the rest failed.
    KeysPartlyPressed,
    /// The caller selected its own pane without explicitly forcing the action.
    SelfTarget,
    /// The client couldn't reach muxel, the host expired this request before
    /// starting it, or a read-only creation status could not be answered.
    HostUnavailable,
    /// The endpoint's owner process did not pass the liveness check.
    StaleEndpoint,
    /// muxel was already serving as many `muxel ctl` connections as it takes at
    /// once, or `close` couldn't confirm a pane was idle.
    Busy,
    /// This muxel doesn't know the request's command, or a field in or beside it,
    /// or its version isn't the one they need: `reason` is `unknown_command`,
    /// `unknown_field` or `version`. Refused before the app saw it.
    UnsupportedRequest,
}

/// `reason` of a [`ErrorCode::Blocked`]: the agent's input box isn't on its screen. It
/// isn't ready, or it's asking something, and Enter would pick an answer.
pub const PROMPT_HIDDEN: &str = "prompt_hidden";
/// `reason` of a [`ErrorCode::DraftPresent`]: a prompt muxel pasted, most often for
/// an earlier `send`, had its Enter withheld.
pub const LEFTOVER_PASTE: &str = "leftover_paste";
/// `reason` of a [`ErrorCode::DraftPresent`]: the input box holds text.
pub const TYPED_TEXT: &str = "typed_text";
/// `reason` of a [`ErrorCode::DraftPresent`]: a key or paste went in, and the input
/// box may not show it yet. Trying again in a few seconds can pass.
pub const RECENT_INPUT: &str = "recent_input";

/// A failed request: what to tell the user, and its [`ErrorCode`] when it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: Option<ErrorCode>,
    pub reason: Option<String>,
    pub pasted: Option<bool>,
    pub message: String,
    pub undo_until: Option<i64>,
    pub refused: Vec<Refusal>,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: Some(code),
            reason: None,
            pasted: None,
            message: message.into(),
            undo_until: None,
            refused: Vec::new(),
        }
    }

    pub fn closing(undo_until: i64) -> Self {
        Self {
            code: Some(ErrorCode::Closing),
            reason: None,
            pasted: None,
            message: "the pane is closing: undo the close in muxel before sending more input"
                .into(),
            undo_until: Some(undo_until),
            refused: Vec::new(),
        }
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn after_paste(mut self) -> Self {
        self.pasted = Some(true);
        self
    }
}

/// What a `send` without options would have got when an agent's status was read:
/// that it was admitted, or its refusal's code, with a reason if it has one. `send`
/// checks again, and also sees another muxel's claim on an agent the two share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendCheck {
    pub admitted: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_code"
    )]
    pub code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<Result<(), Error>> for SendCheck {
    fn from(checked: Result<(), Error>) -> Self {
        let refusal = checked.err();
        Self {
            admitted: refusal.is_none(),
            code: refusal.as_ref().and_then(|error| error.code),
            reason: refusal.and_then(|error| error.reason),
        }
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self {
            code: None,
            reason: None,
            pasted: None,
            message,
            undo_until: None,
            refused: Vec::new(),
        }
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Check immediately before pasting, including after asynchronous claim work.
/// `--force` never overrides a launch mismatch.
pub fn check_launch_id(expected: Option<Uuid>, current: Option<Uuid>) -> Result<(), Error> {
    if let Some(expected) = expected
        && current != Some(expected)
    {
        return Err(Error::new(
            ErrorCode::LaunchMismatch,
            format!(
                "the agent's terminal was replaced since you saw launch_id {expected}: check `status` before sending again"
            ),
        ));
    }
    Ok(())
}

/// `reason` of a [`ErrorCode::SessionMismatch`]: the agent has left the
/// conversation the caller named.
pub const CONVERSATION_CHANGED: &str = "conversation_changed";
/// `reason` of a [`ErrorCode::SessionMismatch`]: muxel can't tell yet which
/// conversation the agent is in, so the same send may pass a little later.
pub const CONVERSATION_UNCONFIRMED: &str = "conversation_unconfirmed";

/// Check immediately before pasting. `confirmed` is the conversation muxel can
/// prove the agent is in, not the last one it stored. `--force` never overrides
/// a mismatch.
pub fn check_session_id(expected: Option<&str>, confirmed: Option<&str>) -> Result<(), Error> {
    let Some(expected) = expected else {
        return Ok(());
    };
    match confirmed {
        Some(current) if current.eq_ignore_ascii_case(expected) => Ok(()),
        Some(current) => Err(left_conversation(expected, Some(current))),
        None => Err(Error::new(
            ErrorCode::SessionMismatch,
            format!(
                "muxel can't confirm yet that the agent is in conversation {expected}: try again in a few seconds"
            ),
        )
        .with_reason(CONVERSATION_UNCONFIRMED)),
    }
}

/// The agent isn't in `expected`, but in `current` if that much is known.
pub fn left_conversation(expected: &str, current: Option<&str>) -> Error {
    let into = current.map_or(" for another one".to_string(), |id| {
        format!(" and is in {id}")
    });
    Error::new(
        ErrorCode::SessionMismatch,
        format!(
            "the agent has left conversation {expected}{into}: check `status` before sending again"
        ),
    )
    .with_reason(CONVERSATION_CHANGED)
}

/// A send for `expected` was pasted, and then its check failed, so its Enter was
/// withheld. The text may still be in the agent's input box, whichever
/// conversation that now belongs to.
pub fn left_conversation_after_paste(expected: &str) -> Error {
    Error::new(
        ErrorCode::SessionMismatch,
        format!(
            "once the text was pasted, muxel could no longer confirm that the agent is in conversation {expected}, so Enter was withheld. The text may still be in the agent's input box: look at the pane with `screen` before sending anything"
        ),
    )
    .with_reason(CONVERSATION_CHANGED)
    .after_paste()
}

/// A pane cannot direct input at itself by accident. This uses the caller's
/// declared environment value for convenience, not as an authorization check.
pub fn check_self_target(caller: Option<Uuid>, target: Uuid, force: bool) -> Result<(), Error> {
    if caller == Some(target) && !force {
        return Err(Error::new(
            ErrorCode::SelfTarget,
            "this command targets your own pane; pass --force if you mean to type into it",
        ));
    }
    Ok(())
}

/// A successful send receipt, created only after the paste was admitted to the
/// PTY writer. Admission does not confirm delivery to or consumption by the agent.
pub fn pasted_prompt_receipt(pane: Uuid, launch: Uuid) -> Value {
    json!({ "sent": true, "pasted": true, "agent": short_id(pane), "uuid": pane, "launch_id": launch })
}

/// What an agent pane is doing, as `muxel ctl` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Generating or running tools.
    Working,
    /// Alive and waiting for a prompt.
    Idle,
    /// Waiting on a permission or choice prompt.
    Blocked,
    /// Finished a turn.
    Done,
    /// The program ended.
    Exited,
    /// Launching, or reconnecting to its host.
    Starting,
    /// In the layout, but not started this session.
    NotRunning,
    /// Could not be launched at all.
    Failed,
}

/// One pane's entry in `panes` / `status`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Short id: the first eight hex digits of `uuid`.
    pub id: String,
    pub uuid: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_by: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    pub project: String,
    pub project_id: String,
    /// `terminal`, `editor` or `browser`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    pub preset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A coding agent rather than a shell (or an editor/browser pane).
    pub is_agent: bool,
    /// `None` for editors and browsers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AgentState>,
    /// Why it's blocked, when that is the provider asking to trust the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<StartupBlockerKind>,
    /// When the agent last started working, finished or blocked (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_since: Option<i64>,
    /// Last finish or request for input, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_spoke_at: Option<i64>,
    #[serde(default)]
    pub is_unread: bool,
    /// This run of the pane's terminal: a new id each time muxel opens a terminal
    /// for the pane (starting or restarting its program, reconnecting or
    /// recovering its session, reopening its workspace), so a caller can tell
    /// that what it saw may be out of date. An agent kept in tmux can still be in
    /// the same conversation under a new id, and an agent that changes
    /// conversation by itself (Claude's `/resume`) keeps its id. `None` while it
    /// isn't running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<Uuid>,
    /// The conversation the agent is in, only while muxel can confirm it: a send
    /// for this `session_id` would pass [`check_session_id`]. `None` says muxel
    /// can't tell, never that there is no conversation. In `show`, it can also say
    /// that the prompt and reply beside it may be from an earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Only in `status`, and only for a terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<SendCheck>,
    /// A prompt sent through `muxel ctl` whose turn hasn't ended yet.
    pub awaiting_reply: bool,
    /// What the agent's own screen says is still running beside its turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<BackgroundWork>,
    /// The foreground turn is over with background work still listed. Only
    /// subagents hold the pane Working; shells and monitors remain metadata.
    /// `wait --turn` stops here even during a subagent hold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_over: bool,
    /// A startup task that failed before provider acceptance. The terminal itself
    /// may still be running, for example at a folder-trust menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_delivery: Option<PromptDelivery>,
    /// The pane the user has focused.
    pub focused: bool,
    /// The pane (tab group) it is a tab of, numbered in layout order from 1.
    /// `None` when popped out into its own window or held outside the layout
    /// for a recoverable close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Runs on a remote host over SSH.
    pub remote: bool,
}

/// An instance's short id, as tmux session names and `muxel ctl` show it.
pub fn short_id(id: Uuid) -> String {
    id.simple().to_string()[..8].to_string()
}

/// The latest lifecycle transition an agent has recorded (unix ms).
pub fn status_since(activity: &AgentActivity) -> Option<i64> {
    activity.last_lifecycle_at()
}

/// The [`AgentInfo::launch_id`] of an agent in `state` whose pane's terminal has
/// session id `terminal`: that id while the program runs, none while it starts
/// and none once it has exited, though its pane keeps the terminal open.
pub fn launch_id(state: Option<AgentState>, terminal: Option<Uuid>) -> Option<Uuid> {
    match state? {
        AgentState::Working | AgentState::Idle | AgentState::Blocked | AgentState::Done => terminal,
        AgentState::Starting | AgentState::Exited | AgentState::NotRunning | AgentState::Failed => {
            None
        }
    }
}

/// The value given to `flag` in `args` (`--model x` or `--model=x`).
pub fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let flag = flag.trim();
    if flag.is_empty() {
        return None;
    }
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == flag {
            return it.next().cloned();
        }
        if let Some(value) = arg.strip_prefix(flag).and_then(|r| r.strip_prefix('=')) {
            return Some(value.to_string());
        }
    }
    None
}

// --- Which agent ---------------------------------------------------------------

/// What an agent reference is matched against.
#[derive(Clone, Copy, Debug)]
pub struct AgentEntry<'a> {
    pub id: Uuid,
    pub name: &'a str,
    pub label: Option<&'a str>,
    pub project: &'a str,
}

/// A name as it is matched: lowercase letters, digits and single spaces, so the
/// status glyphs agents put in their titles (`✳ Fix the pager`) don't count.
fn normalize(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                ' '
            }
        })
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_focus_alias(text: &str) -> bool {
    matches!(text, "focused" | "active" | ".")
}

/// Check the original text before trimming so a trailing line break is refused.
pub fn pane_label(text: &str) -> Result<&str, String> {
    let trimmed = text.trim();
    if text.chars().any(is_hidden_char) || trimmed.chars().count() > MAX_LABEL_CHARS {
        return Err(format!(
            "a pane label takes up to {MAX_LABEL_CHARS} characters without controls, format characters or line breaks"
        ));
    }
    if trimmed.starts_with('-') {
        return Err("a pane label cannot start with a dash".into());
    }
    if is_focus_alias(trimmed) || trimmed.contains('/') {
        return Err(
            "labels cannot contain '/'. The labels `active`, `focused` and `.` are reserved".into(),
        );
    }
    // The host also recognizes braced UUIDs and UUID URNs before name lookup.
    if is_pane_address(trimmed) || Uuid::parse_str(trimmed).is_ok() {
        return Err("a pane label cannot be an ID or pane<ID> address".into());
    }
    Ok(trimmed)
}

/// Whether `query` can be an id: a full UUID, or at least four hex digits.
pub(crate) fn id_like(query: &str) -> bool {
    let mut digits = 0;
    for byte in query.bytes() {
        if byte.is_ascii_hexdigit() {
            digits += 1;
        } else if byte != b'-' {
            return false;
        }
    }
    digits >= 4
}

pub(crate) fn id_matches(id: Uuid, query: &str) -> bool {
    let query = query.replace('-', "").to_ascii_lowercase();
    id.simple().to_string().starts_with(&query)
}

fn is_pane_address(query: &str) -> bool {
    let target = query.split_once('/').map_or(query, |(_, name)| name.trim());
    let id = match target.split_at_checked(4) {
        Some((prefix, rest)) if prefix.eq_ignore_ascii_case("pane") => rest,
        _ => target,
    };
    id_like(id)
}

/// Resolve an agent reference: `focused`, a UUID or short id (any unique prefix of
/// four or more hex digits), a name, `project/name` when names repeat, or an id
/// prefixed by `pane` that no agent's name matches.
pub fn resolve_agent(
    query: &str,
    agents: &[AgentEntry],
    focused: Option<Uuid>,
) -> Result<Uuid, Error> {
    let query = query.trim();
    if query.is_empty() {
        return Err(Error::new(ErrorCode::UnknownAgent, "no agent given"));
    }
    if is_focus_alias(query) {
        return focused
            .filter(|id| agents.iter().any(|a| a.id == *id))
            .ok_or_else(|| Error::new(ErrorCode::UnknownAgent, "no pane is focused"));
    }
    let by_id = |id_query: &str| -> Option<Result<Uuid, Error>> {
        let hits: Vec<&AgentEntry> = agents
            .iter()
            .filter(|a| id_matches(a.id, id_query))
            .collect();
        match hits.as_slice() {
            [one] => Some(Ok(one.id)),
            [] => None,
            many => Some(Err(ambiguous(query, many))),
        }
    };
    if id_like(query)
        && let Some(found) = by_id(query)
    {
        return found;
    }
    let (project, name) = match query.split_once('/') {
        Some((project, name)) => (Some(normalize(project)), normalize(name)),
        None => (None, normalize(query)),
    };
    let mut hits: Vec<&AgentEntry> = agents
        .iter()
        .filter(|a| normalize(a.name) == name)
        .filter(|a| project.as_ref().is_none_or(|p| normalize(a.project) == *p))
        .collect();
    // Keep the existing name and ID rules, including project/name and
    // names spelled like pane<ID>. A label can add a match or make a name
    // ambiguous. It cannot break a tie or stand in for an ID.
    if hits.len() < 2 && !is_pane_address(query) {
        let named = hits.first().map(|a| a.id);
        hits.extend(
            agents
                .iter()
                .filter(|a| Some(a.id) != named)
                .filter(|a| {
                    a.label
                        .is_some_and(|label| !label.trim().is_empty() && normalize(label) == name)
                })
                .filter(|a| project.as_ref().is_none_or(|p| normalize(a.project) == *p)),
        );
    }
    match hits.as_slice() {
        [one] => Ok(one.id),
        // `pane<ID>` only once no agent has that name.
        [] => query
            .strip_prefix("pane")
            .filter(|id| id_like(id))
            .and_then(&by_id)
            .unwrap_or_else(|| {
                Err(Error::new(
                    ErrorCode::UnknownAgent,
                    format!("no agent matches '{query}' — run `muxel ctl panes` to list them"),
                ))
            }),
        many => Err(ambiguous(query, many)),
    }
}

fn ambiguous(query: &str, hits: &[&AgentEntry]) -> Error {
    let list: Vec<String> = hits
        .iter()
        .map(|a| format!("{} ({} in {})", short_id(a.id), a.name, a.project))
        .collect();
    Error::new(
        ErrorCode::AmbiguousAgent,
        format!(
            "'{query}' matches more than one agent: {} — use an id",
            list.join(", ")
        ),
    )
}

/// Resolve a project reference: `active`, an id (unique prefix), or a name.
pub fn resolve_project(
    query: &str,
    projects: &[(Uuid, &str)],
    active: Option<Uuid>,
) -> Result<Uuid, Error> {
    let query = query.trim();
    if is_focus_alias(query) {
        return active.ok_or_else(|| Error::new(ErrorCode::UnknownProject, "no project is active"));
    }
    let ambiguous_id = if id_like(query) {
        let hits: Vec<Uuid> = projects
            .iter()
            .filter(|(id, _)| id_matches(*id, query))
            .map(|(id, _)| *id)
            .collect();
        if let [one] = hits.as_slice() {
            return Ok(*one);
        }
        !hits.is_empty()
    } else {
        false
    };
    let name = normalize(query);
    let hits: Vec<Uuid> = projects
        .iter()
        .filter(|(_, n)| normalize(n) == name)
        .map(|(id, _)| *id)
        .collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] if !ambiguous_id => Err(Error::new(
            ErrorCode::UnknownProject,
            format!("no project matches '{query}' — run `muxel ctl projects` to list them"),
        )),
        _ => Err(Error::new(
            ErrorCode::AmbiguousProject,
            format!("'{query}' matches more than one project — use its id"),
        )),
    }
}

// --- The layout ------------------------------------------------------------------

/// A project's pane tree as JSON, and the pane (numbered in layout order from 1)
/// each instance is a tab of.
pub fn describe_layout(node: &PaneNode) -> (Value, HashMap<Uuid, usize>) {
    fn walk(node: &PaneNode, next: &mut usize, panes: &mut HashMap<Uuid, usize>) -> Value {
        match node {
            PaneNode::Leaf(leaf) => {
                *next += 1;
                for tab in &leaf.tabs {
                    panes.insert(*tab, *next);
                }
                json!({
                    "pane": *next,
                    "tabs": leaf.tabs.iter().map(|t| short_id(*t)).collect::<Vec<_>>(),
                    "active_tab": leaf.tabs.get(leaf.active).map(|t| short_id(*t)),
                })
            }
            PaneNode::Split {
                direction,
                sizes,
                children,
            } => json!({
                "split": match direction {
                    SplitDirection::Horizontal => "side_by_side",
                    SplitDirection::Vertical => "stacked",
                },
                "sizes": sizes,
                "children": children
                    .iter()
                    .map(|child| walk(child, next, panes))
                    .collect::<Vec<_>>(),
            }),
        }
    }
    let mut panes = HashMap::new();
    let value = walk(node, &mut 0, &mut panes);
    (value, panes)
}

// --- Keys --------------------------------------------------------------------------

/// One key `ctl keys` can press. A terminal muxel writes to directly gets its
/// [`Key::bytes`]; a pane behind tmux gets the tmux key it names (see
/// `tmux::key_name`), which tmux encodes for that pane's own modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Escape,
    Tab,
    BackTab,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Backspace,
    Delete,
    PageUp,
    PageDown,
    Space,
    /// `ctrl-<letter>`, lowercase ASCII.
    Ctrl(char),
    /// Any single character, typed as itself.
    Char(char),
}

impl Key {
    /// `enter`, `esc`, `tab`, `shift-tab`, the arrows, `backspace`, `delete`,
    /// `space`, `home`, `end`, `pageup`, `pagedown`, `ctrl-<letter>`, or any
    /// single character.
    pub fn parse(key: &str) -> Option<Self> {
        let mut chars = key.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(Self::Char(c));
        }
        let name = key.trim().to_ascii_lowercase().replace('_', "-");
        Some(match name.as_str() {
            "enter" | "return" => Self::Enter,
            "esc" | "escape" => Self::Escape,
            "tab" => Self::Tab,
            "shift-tab" | "backtab" => Self::BackTab,
            "up" => Self::Up,
            "down" => Self::Down,
            "right" => Self::Right,
            "left" => Self::Left,
            "home" => Self::Home,
            "end" => Self::End,
            "backspace" => Self::Backspace,
            "delete" | "del" => Self::Delete,
            "pageup" | "page-up" => Self::PageUp,
            "pagedown" | "page-down" => Self::PageDown,
            "space" => Self::Space,
            _ => {
                let letter = name.strip_prefix("ctrl-")?;
                let mut it = letter.chars();
                match (it.next(), it.next()) {
                    (Some(c), None) if c.is_ascii_lowercase() => Self::Ctrl(c),
                    _ => return None,
                }
            }
        })
    }

    /// The bytes this key sends to a terminal muxel writes to itself. Arrows
    /// (and home/end) follow the terminal's cursor-key mode, as a real keypress
    /// would.
    pub fn bytes(self, app_cursor: bool) -> Vec<u8> {
        let arrow = |c: char| {
            let lead = if app_cursor { "\x1bO" } else { "\x1b[" };
            format!("{lead}{c}").into_bytes()
        };
        match self {
            Self::Enter => b"\r".to_vec(),
            Self::Escape => b"\x1b".to_vec(),
            Self::Tab => b"\t".to_vec(),
            Self::BackTab => b"\x1b[Z".to_vec(),
            Self::Up => arrow('A'),
            Self::Down => arrow('B'),
            Self::Right => arrow('C'),
            Self::Left => arrow('D'),
            Self::Home => arrow('H'),
            Self::End => arrow('F'),
            Self::Backspace => b"\x7f".to_vec(),
            Self::Delete => b"\x1b[3~".to_vec(),
            Self::PageUp => b"\x1b[5~".to_vec(),
            Self::PageDown => b"\x1b[6~".to_vec(),
            Self::Space => b" ".to_vec(),
            Self::Ctrl(c) => vec![c as u8 - b'a' + 1],
            Self::Char(c) => c.to_string().into_bytes(),
        }
    }
}

/// The bytes a key name sends (see [`Key::parse`] and [`Key::bytes`]).
pub fn key_bytes(key: &str, app_cursor: bool) -> Option<Vec<u8>> {
    Key::parse(key).map(|key| key.bytes(app_cursor))
}

/// Whether pressing `key` submits what's typed.
pub fn key_submits(key: &str) -> bool {
    matches!(key.trim().to_ascii_lowercase().as_str(), "enter" | "return")
}

// --- The question an agent is blocked on ------------------------------------------

/// A numbered choice in an agent's prompt (`❯ 1. Yes`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub key: String,
    pub label: String,
    /// What the prompt prints beside the label, a column two or more spaces
    /// on (Codex's `1. Alpha (Recommended)  Choose Alpha for this request.`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The option the prompt's cursor is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selected: bool,
}

/// What a blocked agent is asking, read off its screen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    pub options: Vec<QuestionOption>,
}

/// Glyphs a prompt puts in front of the option its cursor is on.
const SELECT_GLYPHS: &[char] = &['❯', '>', '›', '▶', '→', '➜'];
/// How far up from the bottom of the screen a prompt's options are looked for.
const QUESTION_REACH: usize = 30;
/// Lines of question text kept above the options (or of screen, with none).
const QUESTION_LINES: usize = 14;

fn is_box_char(c: char) -> bool {
    ('\u{2500}'..='\u{257F}').contains(&c)
}

/// `line` without the box frame some prompts are drawn in, or its indent.
fn unbox(line: &str) -> &str {
    line.trim()
        .trim_start_matches(['│', '┃', '║'])
        .trim_end_matches(['│', '┃', '║'])
        .trim()
}

/// How far in a row's text begins, behind a frame's side and the cursor.
fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace() || is_box_char(*c) || SELECT_GLYPHS.contains(c))
        .count()
}

/// A horizontal rule or a frame's top or bottom edge (`────`, `╭──╮`) — not an
/// empty line inside a frame (`│    │`), which is only its sides.
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty()
        && t.chars().all(|c| is_box_char(c) || c.is_whitespace())
        && t.chars()
            .any(|c| is_box_char(c) && !matches!(c, '│' | '┃' | '║'))
}

/// `❯ 1. Yes` → ("1", "Yes", selected). Grok draws its question's options as
/// `1 (○) Alpha (Recommended)  Choose Alpha.`, with a scrollbar `█` at the
/// row's end. Codex and Grok both set an option's description in a column
/// after its name, two or more spaces on: the name is the label, and the
/// rest its `description`. Padding between Grok's marker and the name is
/// not a column. A label with a double space of its own is cut short there,
/// which only shortens what `show` lists: an answer goes by key.
fn option_line(line: &str) -> Option<QuestionOption> {
    let s = unbox(line);
    let (selected, s) = match s.strip_prefix(SELECT_GLYPHS) {
        Some(rest) => (true, rest.trim_start()),
        None => (false, s),
    };
    let (digits, row) = numbered_option(s)?;
    let (label, description) = match row.find("  ") {
        Some(at) => (&row[..at], Some(row[at..].trim().to_string())),
        None => (row, None),
    };
    (!label.is_empty()).then(|| QuestionOption {
        key: digits.to_string(),
        label: label.to_string(),
        description,
        selected,
    })
}

/// The label may wrap onto the next row. The number alone is enough to
/// keep Auto out, though the answer menu still needs a label.
fn numbered_option(s: &str) -> Option<(&str, &str)> {
    let after = s.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = &s[..s.len() - after.len()];
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let row = match after.strip_prefix(['.', ')']) {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => rest.trim(),
        Some(_) => return None,
        None => after
            .strip_prefix(" (○) ")
            .or_else(|| after.strip_prefix(" (●) "))?
            .trim_start()
            .trim_end_matches(|c: char| c == '█' || c.is_whitespace()),
    };
    Some((digits, row))
}

/// A highlighted numbered choice anywhere on the visible screen. A numbered
/// draft looks the same, so only use this when the input box can't be read.
pub fn cursor_on_a_choice(screen: &str) -> bool {
    screen
        .lines()
        .map(unbox)
        .filter_map(|row| row.strip_prefix(['❯', '›', '»']))
        .any(|row| numbered_option(row.trim_start()).is_some())
}

/// The question at the bottom of a blocked agent's screen: its numbered options,
/// counted back from the last one to `1`, and the text above them up to the rule
/// the prompt is drawn under. A prompt with no numbered options (`Allow? (y/n)`)
/// comes back as the last lines of the screen, `None` when there are none.
pub fn pending_question(screen: &str) -> Option<Question> {
    question_on(screen, false)
}

/// [`pending_question`], on a screen that is the agent's `own` and shows nothing else. A label
/// can wrap over any number of rows there. Beside a tmux split its rows could be another's.
pub fn question_on(screen: &str, own: bool) -> Option<Question> {
    let lines: Vec<&str> = screen.lines().collect();
    let bottom = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let rows = option_rows(&lines, bottom, own);
    let text = text_above(&lines, rows.first().map_or(bottom + 1, |(row, _)| *row));
    let options: Vec<QuestionOption> = rows.into_iter().map(|(_, option)| option).collect();
    (!text.is_empty() || !options.is_empty()).then_some(Question { text, options })
}

/// The numbered options at the bottom of `lines`, with their rows.
fn option_rows(lines: &[&str], bottom: usize, own: bool) -> Vec<(usize, QuestionOption)> {
    let reach = bottom.saturating_sub(QUESTION_REACH);

    let last = (reach..=bottom)
        .rev()
        .find(|&i| option_line(lines[i]).is_some());
    let mut options = Vec::new();
    if let Some(last) = last {
        let mut gap = 0;
        // Rule and blank lines crossed since the last option.
        let mut divider = (0, 0);
        let mut expect: Option<u32> = None;
        // Where the labels begin.
        let mut column = 0;
        for i in (reach..=last).rev() {
            let line = lines[i];
            let blank = line.trim().is_empty();
            let beside_rule = |j: usize| lines.get(j).is_some_and(|l| is_rule(l));
            match option_line(line) {
                Some(opt) => {
                    let n: u32 = opt.key.parse().unwrap_or(0);
                    if expect.is_some_and(|e| n != e) {
                        break;
                    }
                    column = indent(line) + opt.key.len() + 2;
                    options.push((i, opt));
                    (gap, divider) = (0, (0, 0));
                    if n <= 1 {
                        break;
                    }
                    expect = Some(n - 1);
                }
                // A label wrapped onto the next lines, or a hint under an option.
                None if !blank && !is_rule(line) && (gap < 2 || own && indent(line) >= column) => {
                    gap += 1;
                }
                // Claude's question card draws a rule between its choices and
                // `Chat about this`. One rule, with a blank beside it, doesn't
                // end the options: the next one up must still carry on the
                // count, or nothing is added.
                None if expect.is_some() && gap == 0 && is_rule(line) && divider.0 == 0 => {
                    divider.0 += 1;
                }
                None if expect.is_some()
                    && gap == 0
                    && blank
                    && divider.1 == 0
                    && (beside_rule(i + 1) || i.checked_sub(1).is_some_and(beside_rule)) =>
                {
                    divider.1 += 1;
                }
                None => break,
            }
        }
        options.reverse();
    }
    options
}

/// The text above the row `text_end`, up to a rule or a gap.
fn text_above(lines: &[&str], text_end: usize) -> String {
    let mut text: Vec<&str> = Vec::new();
    let mut blanks = 0;
    for i in (0..text_end).rev() {
        let line = lines[i];
        if is_rule(line) || text.len() >= QUESTION_LINES {
            break;
        }
        if unbox(line).is_empty() {
            blanks += 1;
            if blanks >= 2 && !text.is_empty() {
                break;
            }
            continue;
        }
        if blanks > 0 && !text.is_empty() {
            text.push("");
        }
        blanks = 0;
        text.push(unbox(line));
    }
    text.reverse();
    text.join("\n")
}

/// Whether `keys`, as named below some choices, are those of a question that Claude asks, and
/// nothing else. Most menus that somebody opened have other keys, as `/model` has `enter to save`,
/// and a numbered draft can name a key, too. The lines are from recordings of 2.1.312, 2.1.322 and
/// 2.1.358, except the one with the tab key: that's for several questions at once, as reported.
pub fn claude_question_keys(keys: &str) -> bool {
    // A permission request names the ones that it takes, and versions differ in their order.
    const PERMISSION: [&str; 4] = [
        "esc to cancel",
        "tab to amend",
        "ctrl+e to explain",
        "ctrl+x r to report unwanted prompt",
    ];
    let others = PERMISSION
        .iter()
        .fold(keys.to_owned(), |keys, key| keys.replacen(key, "", 1));
    // With the cursor where somebody can answer in words, and those of a plan, which name its
    // file after the editor. A narrow pane shortens that.
    let edited = keys
        .split_once("ctrl+g to edit in ")
        .and_then(|(before, rest)| Some((before, rest.strip_suffix(" esc to cancel")?)))
        .is_some_and(|(before, editor)| match before {
            "enter to submit " | "enter to confirm " => true,
            "" => editor.contains(' ') && editor.ends_with(".md"),
            _ => false,
        });
    keys.contains(PERMISSION[0]) && others.trim().is_empty()
        || edited
        || matches!(
            keys,
            "enter to confirm esc to cancel"
                | "enter to select ↑/↓ to navigate esc to cancel"
                | "enter to select tab/arrow keys to navigate esc to cancel"
                // 2.1.358 leaves out the first ones where they have no room.
                | "enter to select esc to cancel"
                | "↑/↓ to navigate enter to select esc to cancel"
                | "↑/↓ to navigate ←/→ to switch enter to select esc to cancel"
                // Several can be taken.
                | "space to toggle esc to cancel"
                | "↑/↓ to navigate space to toggle esc to cancel"
                | "↑/↓ to navigate ←/→ to switch space to toggle esc to cancel"
        )
}

/// The same for Codex. These are the lines that `approval_overlay.rs` and
/// `request_user_input/mod.rs` of codex-rs/tui put together, in 0.164.0 as in 0.180.0. Its menus
/// have `esc to go back`.
pub fn codex_question_keys(keys: &str) -> bool {
    // Its questions, and only those, say first which choice it is when they don't all fit, as in
    // `option 2/5`.
    let number = |n: &str| n.bytes().all(|b| b.is_ascii_digit()) && n.bytes().any(|b| b != b'0');
    let question = keys
        .strip_prefix("option ")
        .and_then(|rest| rest.split_once(' '))
        .filter(|(place, _)| {
            place
                .split_once('/')
                .is_some_and(|(n, of)| number(n) && number(of))
        })
        .map_or(keys, |(_, question)| question);
    matches!(
        keys,
        "press enter to confirm or esc to cancel"
            | "press enter to confirm or esc to cancel or o to open thread"
    ) || matches!(
        question,
        "tab to add notes enter to submit answer esc to interrupt"
            | "tab to add notes enter to submit answer ←/→ to navigate questions esc to interrupt"
            | "tab to add notes enter to submit all ←/→ to navigate questions esc to interrupt"
    )
}

/// Whether the screen ends in a card that waits for one of its numbered choices: the cursor
/// is on one of several, and right below them stand the keys to take one and nothing else.
/// `question_keys` tells them, in small letters and without the marks between them.
/// Below that there's nothing, or tmux's bar on the last row when the screen isn't the agent's
/// `own` (see [`question_on`]).
pub fn asks_for_a_choice(screen: &str, own: bool, question_keys: fn(&str) -> bool) -> bool {
    let rows: Vec<&str> = screen.lines().collect();
    let last = rows
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, row)| Some((i, option_line(row)?)));
    let Some((last, choice)) = last else {
        return false;
    };
    let column = indent(rows[last]) + choice.key.len() + 2;
    let below: Vec<&str> = rows[last + 1..]
        .iter()
        // The last choice can wrap, too.
        .skip_while(|row| indent(row) >= column && !unbox(row).is_empty())
        .map(|row| if is_rule(row) { "" } else { unbox(row) })
        .collect();
    // One text, the keys. A narrow pane wraps them, and Codex leaves out the mark between two of
    // them there.
    let are_keys = |rows: &[&str]| {
        let mut texts = rows
            .split(|row| row.is_empty())
            .filter(|text| !text.is_empty());
        let (Some(text), None) = (texts.next(), texts.next()) else {
            return false;
        };
        let words = text.iter().flat_map(|row| row.split_whitespace());
        let words: Vec<&str> = words.filter(|word| !matches!(*word, "·" | "|")).collect();
        let keys = words.join(" ").to_lowercase();
        question_keys(&keys)
    };
    // tmux's bar can stand right below the keys.
    let above_bar = below.split_last().map(|(_, above)| above);
    (are_keys(&below) || !own && above_bar.is_some_and(are_keys))
        // Codex after one Esc: what was said, and no prompt until the next key.
        && !below.iter().any(|row| row.contains("again to edit"))
        && question_on(screen, own)
            .is_some_and(|q| q.options.len() > 1 && q.options.iter().any(|o| o.selected))
}

// --- The last prompt -----------------------------------------------------------------

/// The last prompt the user sent in a Claude session transcript
/// (`~/.claude/projects/<slug>/<session>.jsonl`, or just its tail). Tool results,
/// meta entries, subagents' prompts and interruption notes are skipped; a slash
/// command comes back as `/name args`.
pub fn prompt_from_claude_transcript(jsonl: &str) -> Option<String> {
    let mut last = None;
    for line in jsonl.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("user")
            || entry.get("isMeta").and_then(Value::as_bool) == Some(true)
            || entry.get("isSidechain").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let content = &entry["message"]["content"];
        let text = match content {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .filter(|t| !t.trim_start().starts_with("<system-reminder>"))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
        if let Some(prompt) = user_prompt(&text) {
            last = Some(prompt);
        }
    }
    last
}

/// A user entry's text as the prompt it was, or `None` when it is bookkeeping.
fn user_prompt(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty()
        || text.starts_with("[Request interrupted")
        || text.starts_with("<local-command-")
        || text.starts_with("Caveat:")
    {
        return None;
    }
    if let Some(name) = between(text, "<command-name>", "</command-name>") {
        let args = between(text, "<command-args>", "</command-args>").unwrap_or("");
        let name = name.trim();
        let name = if name.starts_with('/') {
            name.to_string()
        } else {
            format!("/{name}")
        };
        return Some(format!("{name} {}", args.trim()).trim().to_string());
    }
    Some(text.to_string())
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let end = text[start..].find(close)? + start;
    Some(&text[start..end])
}

// --- Waiting for a turn -----------------------------------------------------------------

/// Whether a prompt (or answer) `muxel ctl` sent at `sent_at` (unix ms) is still
/// waiting on its turn to end. A working agent is mid-turn. A quiet one is done
/// with it once it has worked, finished or blocked since the prompt — or, having
/// shown no sign of starting, once `grace_ms` ([`REPLY_GRACE_MS`] or
/// [`ANSWER_GRACE_MS`]) has passed.
///
/// A blocked agent is asking something new only if it blocked after the prompt: a
/// block from before it is the question just answered, still on screen until the
/// agent redraws (or until the once-a-second status refresh catches up).
pub fn awaiting_reply(
    sent_at: Option<i64>,
    grace_ms: i64,
    state: Option<AgentState>,
    activity: &AgentActivity,
    now: i64,
) -> bool {
    let Some(sent) = sent_at else {
        return false;
    };
    let since = |at: Option<i64>| at.is_some_and(|at| at >= sent);
    match state {
        Some(AgentState::Working | AgentState::Starting) => true,
        Some(AgentState::Idle | AgentState::Done | AgentState::Blocked) => {
            !(since(activity.work_started_at)
                || since(activity.completed_at)
                || since(activity.blocked_at))
                && now - sent < grace_ms
        }
        _ => false,
    }
}

/// Why `wait` stopped waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitOutcome {
    /// The startup task never obtained provider-owned acceptance.
    SubmissionFailed,
    /// The turn ended; the reply is ready.
    Finished,
    /// The agent is asking something (see `question`).
    Blocked,
    /// The program ended or failed to start.
    Exited,
    /// The pane isn't running this session.
    NotRunning,
    /// `--timeout` passed with the agent still working.
    TimedOut,
}

/// Whether `wait` is over for an agent in `state`, and why. `None` keeps waiting.
pub fn wait_outcome(state: Option<AgentState>, awaiting: bool) -> Option<WaitOutcome> {
    match state? {
        AgentState::Blocked => (!awaiting).then_some(WaitOutcome::Blocked),
        AgentState::Exited | AgentState::Failed => Some(WaitOutcome::Exited),
        AgentState::NotRunning => Some(WaitOutcome::NotRunning),
        AgentState::Working | AgentState::Starting => None,
        AgentState::Idle | AgentState::Done => (!awaiting).then_some(WaitOutcome::Finished),
    }
}

// --- Sharing an agent with muxel on other computers -----------------------------------

/// The tmux session option in which a muxel records that it has just typed a
/// prompt or answer into the agent. The session lives wherever the agent runs, so
/// every muxel attached to it — a remote project opened on several computers, or a
/// local one a peer attached to over SSH — reads the same value.
pub const CLAIM_OPTION: &str = "@muxel-ctl";

/// Which muxel last typed into an agent through `muxel ctl`, and when: stored on
/// the agent's tmux session as `v1|owner|host|at|grace[|nonce]`. Older readers
/// ignore the optional suffix; their claims remain readable without it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    /// A random id for the muxel process (not secret; it only tells muxels apart).
    pub owner: String,
    /// The computer that muxel runs on, for the message another one shows.
    pub host: String,
    /// When the prompt or answer was submitted (unix ms, the owner's clock).
    pub at: i64,
    /// [`REPLY_GRACE_MS`] or [`ANSWER_GRACE_MS`], as for [`awaiting_reply`].
    pub grace_ms: i64,
    /// Unique per send, including concurrent sends from the same process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<Uuid>,
}

fn claim_field(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '|' || c.is_whitespace() || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect()
}

fn claim_command_field(s: &str) -> String {
    claim_field(s)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

impl Claim {
    pub fn encode(&self) -> String {
        let mut value = format!(
            "v1|{}|{}|{}|{}",
            claim_field(&self.owner),
            claim_field(&self.host),
            self.at,
            self.grace_ms
        );
        if let Some(nonce) = self.nonce {
            value.push('|');
            value.push_str(&nonce.to_string());
        }
        value
    }

    /// A claim for a nested tmux command string. Keep `encode`'s host display
    /// compatibility, but replace metacharacters before this value is parsed by
    /// tmux 2.x, which cannot decode octal escapes in that position.
    pub fn encode_tmux_command(&self) -> String {
        let mut value = format!(
            "v1|{}|{}|{}|{}",
            claim_command_field(&self.owner),
            claim_command_field(&self.host),
            self.at,
            self.grace_ms,
        );
        if let Some(nonce) = self.nonce {
            value.push('|');
            value.push_str(&nonce.to_string());
        }
        value
    }

    /// Both admission and cleanup must distinguish same-process, same-ms sends.
    pub fn same_turn(&self, other: &Self) -> bool {
        self.owner == other.owner && self.nonce.is_some() && self.nonce == other.nonce
    }

    /// A tmux `#{m:}` (fnmatch) pattern for one send's claim. The trailing `*`
    /// keeps matching a claim a later muxel writes with extra fields after the
    /// nonce, which [`Claim::decode`] already accepts.
    pub fn pattern(owner: &str, nonce: Uuid) -> String {
        format!("v1|{}|*|*|*|{nonce}*", claim_field(owner))
    }

    /// A safe tmux format pattern for comparing the claim before replacing it.
    /// A nonce identifies modern sends even when a hostname needs quoting;
    /// legacy claims need every encoded byte to be literal and format-safe.
    pub fn compare_pattern(&self) -> Option<String> {
        if let Some(nonce) = self.nonce {
            let owner = claim_field(&self.owner);
            owner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                .then(|| Self::pattern(&self.owner, nonce))
        } else {
            let value = self.encode();
            value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "|-_.".contains(c))
                .then_some(value)
        }
    }

    /// `None` for an unset option, or a value this version doesn't understand.
    pub fn decode(value: &str) -> Option<Self> {
        let mut parts = value.trim().split('|');
        if parts.next()? != "v1" {
            return None;
        }
        let owner = parts.next()?.to_string();
        let host = parts.next()?.to_string();
        let at = parts.next()?.parse().ok()?;
        let grace_ms = parts.next()?.parse().ok()?;
        let nonce = parts.next().map(Uuid::parse_str).transpose().ok()?;
        (!owner.is_empty()).then_some(Self {
            owner,
            host,
            at,
            grace_ms,
            nonce,
        })
    }
}

/// Whether another muxel's claim still holds the agent: its turn hasn't visibly
/// ended, judged from what this muxel sees by the same rule as [`awaiting_reply`].
/// A claim left by a muxel that quit or crashed lapses the same way — when the
/// agent is seen to finish, or when its grace runs out without a turn starting.
/// (The claim's time is the other computer's clock; they're assumed to agree to
/// within a second or so, as NTP keeps them.)
pub fn claim_holds(
    claim: &Claim,
    me: &str,
    state: Option<AgentState>,
    activity: &AgentActivity,
    now: i64,
) -> bool {
    claim.owner != me && awaiting_reply(Some(claim.at), claim.grace_ms, state, activity, now)
}

// --- The command line --------------------------------------------------------------

/// What `muxel ctl …` asked for.
#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "only one command is parsed per CLI invocation; boxing adds an allocation without reducing a collection"
)]
pub enum CliCommand {
    /// A request the app answers directly.
    Request(Command),
    /// Poll an agent until its turn ends, then show it.
    Wait {
        agent: String,
        timeout_secs: u64,
        full: bool,
        /// Stop when the turn ends, even with background work still running.
        turn: bool,
    },
    /// Print the instructions for an orchestrating agent.
    Skill,
    Help(Option<String>),
}

/// `wait`'s default patience.
pub const WAIT_TIMEOUT_SECS: u64 = 600;

/// Usage text for `muxel ctl help`.
pub const USAGE: &str = "\
usage: muxel ctl <command> [args]

  capabilities                   which newer commands and options this muxel supports
  theme [NAME | --file PATH [NAME] | --clear]
                                 show, follow or clear a local desktop theme
  projects                       list projects
  panes [PROJECT]                pane layout and agents (all projects, or one)
  new PROJECT [--cwd DIR] [--name TEXT] [--label TEXT] [--top-level] [--tab | --split right|down]
              [--focus] [--prompt TEXT [--wait-delivery]] [--from LABEL] [--no-wait]
              [--system-prompt TEXT | --system-prompt-file PATH]
              [--preset NAME] [--model MODEL] [--effort LEVEL] [-- PROGRAM [ARGS...]]
                                 open in background; --focus selects and raises;
                                 --background is a compatibility no-op; --prompt - reads stdin
  new-status REQUEST_ID          poll a pending creation's final reply
  label AGENT [TEXT]             set a saved label or clear it without TEXT
  open PROJECT URL               add an http or https page to a project
  status [AGENT]                 an agent's status (or every agent's)
  show AGENT [--full]            last prompt, last reply, pending question
  screen AGENT [--lines N]       raw terminal text (default 60 lines)
  send AGENT TEXT [--force] [--launch-id ID] [--session-id ID]
                                 type TEXT and press Enter ('-' reads stdin);
                                 --launch-id refuses a replaced terminal,
                                 --session-id another conversation
  wait AGENT [--timeout SECS] [--full] [--turn]
                                 wait for the agent to finish, then show it;
                                 --turn stops at an observable turn end, even
                                 with background work; a provider still
                                 reporting Working keeps waiting
  answer AGENT OPTION [--force]  pick a numbered option of a pending question
  keys AGENT KEY... [--force]    press keys: enter esc tab shift-tab up down
                                 left right backspace space ctrl-c, or a character
  close AGENT... [--force]       close named terminals, pages and saved files
  task list                      open tasks in the Tasks panel
  task show TASK                 one task and its notes
  task take TASK                 assign a task to yourself and start it
  task progress TASK TEXT [--percent N] [--status in_progress|blocked|done]
                                 note progress on a task
  workflow list                  saved workflows and their state
  workflow status WORKFLOW [--runs N]
                                 one workflow, its run in flight and recent runs
  workflow run WORKFLOW          queue a run now (needs outside creation Allow)
  workflow stop WORKFLOW         stop the run in flight
  workflow enable WORKFLOW       switch its schedule on (needs outside creation Allow)
  workflow disable WORKFLOW      switch its schedule off
  workflow pause                 pause every workflow
  workflow resume                resume every workflow (needs outside creation Allow)
  skill                          instructions for an orchestrating agent
  help [COMMAND]                 show general or command-specific help

AGENT is an id from `panes` (also pane<ID>), a name, a label, or `focused`.
Use project/name or project/label to narrow the search. IDs work without a
project prefix. If a name and a label point to different panes, use an ID.
WORKFLOW is an id from \"workflow list\", a name, or project/name.
Never re-send text after an uncertain receipt. Follow the read-only `next` command to inspect the current pane; a pending_in_composer receipt does not authorize a later Enter.
send, answer and keys refuse the caller's own pane unless --force is explicit.
A `departing` refusal means muxel is quitting or restarting and nothing was typed.
If shutdown interrupts a paste or key sequence, inspect the pane before retrying an `input_changed` reply with `pasted: true`.
Everything after `--` is taken literally (for text that starts with -).
Input to a pane kept in tmux goes to its tmux pane through tmux, never through the tmux client; agent panes need no shell grant.
For `new` without --prompt, presets/defaults keep toolbar injection, resume and hooks; raw argv bypasses them.
ALL `new` requests require outside control AND Settings > Outside control > Outside terminal creation set to Ask or Allow.
Ask requires a click for every request. Allow covers configured non-shell terminal presets.
Literal argv and shell presets always Ask; the click card never takes keyboard focus.
Each card disables Allow and Deny for 750 ms after appearing and ignores double-clicks.
Both mouse-down and release must belong to that same armed card.
`--prompt` submits a user task through the one-shot runner path, once on first launch; only non-shell terminal presets support it.
It replaces the preset's configured system prompt with the task; preset arguments are kept.
`--system-prompt` (`-` reads stdin) or `--system-prompt-file` gives the pane your own instructions in place of the preset's, with or without --prompt.
They need a preset that passes instructions apart from the conversation, as Claude, Codex, Grok and Muse do; line breaks may become spaces.
A launch that couldn't carry them (too long, characters a Windows batch file can't take, Muse settings that can't take muxel's hook) is refused with parameter_unsupported.
muxel saves them with the pane and puts them on the agent's command line, which other programs can read, even when they came from stdin or --system-prompt-file. Keep anything private in a file and have the system prompt name it.
The typed task stays exact; automatic instructions use a separate flag/config channel when available.
In Git Bash, set MSYS_NO_PATHCONV=1 for leading-slash prompts, or use --prompt - with stdin.
Its task text is discarded after the first launch and is not re-typed on a later launch.
Ask returns a pending request id immediately; the CLI polls once per second until the final reply.
Connection and host-availability failures retry up to three times against the same id; creation is never reissued.
Uncoded status errors also name the id to query with `new-status`; do not repeat `new` while the original may still wait.
`--no-wait` returns that id for scripts; poll with `new-status REQUEST_ID`. Requests expire after 120 seconds.
With --prompt the reply comes once the pane exists: its task submitted, refused, or prompt_pending with `status` as next.
`--wait-delivery` keeps reading until the task settles, for up to 90 seconds.
`--from` and the caller's MUXEL_INSTANCE_ID are declared labels, not verified identities.
All raw argv (even agent argv) and shell presets/defaults ALSO require \"Also allow typing into shell panes\".
All three grants default off; upgrades do not infer creation permission from the older grants.
Creation opt-out or outside control off refuses all pending requests. Existing panes, admitted launches and typing permissions are unchanged; toolbar creation is unaffected.
With outside control off, the server stays up only while a local task pane is live. It answers scoped `ctl task` and `new-status`; pollers get host_unavailable after the server closes.
Commands run as the host muxel process, outside the caller's sandbox; agents/presets are not a sandbox.
Turning \"Also allow typing into shell panes\" off blocks subsequent control writes to all raw-argv panes and shell-classified panes.
Configured non-literal agents remain controllable while outside control is on. Revocation does not stop processes or undo input.
Raw argv panes restore stopped; only Run again replays their saved command.
`new` launch directories are never owned, registered or deleted by muxel.
On Windows, raw argv requires a native executable; use --preset for batch wrappers.
`new` opens terminal panes; browser presets (including a browser default) are not supported yet.
muxel must be running with Settings > Outside control > \"Allow outside tools to control muxel\" on
(`task` commands excepted: a pane started on a task may use them on its own task).
To reach a muxel started with --user-data-dir DIR, run `muxel --user-data-dir DIR ctl ...`;
its own panes reach it without the flag.

Replies are JSON. A failure is {\"ok\": false, \"error\": ...}, with a \"code\" when a
script can act on it (see `muxel ctl skill`). Exit status: 0 success,
1 request failure (including no running muxel), 2 invalid command line or stdin.";

pub fn command_help(command: &str) -> Option<&'static str> {
    Some(match command {
        "theme" => theme::HELP,
        "capabilities" => {
            "usage: muxel ctl capabilities\nList the commands and options that need a request version above 1, as {\"name\": \"command\" or \"command.option\", \"version\": N}. Commands and options at version 1 are not listed. A request you write yourself carries the highest version among the options it uses. Support says nothing of permission or readiness. Works with no workspace open and looks at no pane. A muxel older than this command fails it: treat its support as unknown."
        }
        "projects" => "usage: muxel ctl projects\nList every project and its agent counts.",
        "panes" => {
            "usage: muxel ctl panes [PROJECT]\nShow pane layout and agents in all projects or one project."
        }
        "new" => {
            "usage: muxel ctl new PROJECT [--cwd DIR] [--name TEXT] [--label TEXT] [--top-level] [--tab | --split right|down] [--focus] [--prompt TEXT [--wait-delivery]] [--system-prompt TEXT | --system-prompt-file PATH] [--from LABEL] [--no-wait] [--preset NAME] [--model MODEL] [--effort LEVEL] [-- PROGRAM [ARGS...]]\nOpen a terminal as a tab in the calling pane's group (else the focused group); --split makes a pane beside it instead. --top-level leaves the pane without a recorded parent. --name sets a fixed display name. --label sets a saved address that stays usable after an agent changes its title. Labels cannot start with '-' or contain '/'. Pane IDs, `active`, `focused` and `.` are reserved. --prompt - reads stdin. --system-prompt (- reads stdin) or --system-prompt-file replaces the preset's system prompt; either way the text is saved with the pane and goes on the agent's command line, so keep anything private in a file and have the text name that file. With --prompt the reply comes once the pane exists, with its task submitted, refused, or prompt_pending (follow next); --wait-delivery keeps reading until it settles, for up to 90 seconds. Blockers are reported as blocked_by with a screen excerpt; trust is never answered automatically. Never repeat new: its pane already exists. Never re-send text after an uncertain receipt; follow next. not_delivered means nothing was typed: resolve the blocker before sending the task to the existing pane. -- starts literal program arguments. Creation permissions apply. The --top-level option requires protocol v18."
        }
        "new-status" => {
            "usage: muxel ctl new-status REQUEST_ID\nPoll a pending creation by its full request UUID."
        }
        "label" => {
            "usage: muxel ctl label AGENT [TEXT]\nSet a saved label of up to 100 characters on one line. Omit TEXT to clear it. Labels cannot start with '-' or contain '/'. IDs, `pane<ID>`, `active`, `focused` and `.` are reserved. Returns id, uuid, name and label. Requires protocol v14."
        }
        "status" => {
            "usage: muxel ctl status [AGENT]\nShow one agent's status or every agent's status. A terminal's `send` says whether a send without options would be admitted now, or else its refusal's code, with a reason if it has one. It doesn't ask tmux whether another muxel has claimed the agent; `send` does."
        }
        "show" => {
            "usage: muxel ctl show AGENT [--full]\nShow the last prompt, reply and pending question; --full includes the whole reply. The agent's session_id is the conversation the prompt and the reply are from, and the one to pin a send to that answers them. It doesn't say which one the question is from. Without a session_id, don't pin a send to this text: it can be from a conversation the agent has left."
        }
        "screen" => {
            "usage: muxel ctl screen AGENT [--lines N]\nShow raw terminal text; default 60 lines, maximum 2000."
        }
        "send" => {
            "usage: muxel ctl send AGENT TEXT [--force] [--launch-id ID] [--session-id ID]\nPaste TEXT and press Enter. '-' reads stdin; `--` makes following text literal, including -h and --help. Provider confirmation can take up to 63 seconds. Inspect outcome and follow the read-only next command. Never re-send text after an uncertain receipt. pending_in_composer describes the observed draft; it does not authorize a later Enter. not_delivered means nothing was typed: resolve the refusal before trying again. For Claude and Codex, blocked with the reason prompt_hidden means muxel can't see the agent's input box: it isn't ready or is asking something, and Enter would pick an answer, so look at `screen` and try again shortly. With pasted: true the text is in the agent but wasn't sent: don't send it again, and press `keys AGENT enter` once `screen` shows it in the input box. draft_present means your prompt would be added to text in its input box: with the reason typed_text, text is there; with leftover_paste, a prompt muxel pasted earlier never got its Enter and may still be there; with recent_input, a key or paste went in and may not show yet, so try again in a few seconds. --launch-id refuses a terminal that was replaced since you read its launch_id. --session-id types only while muxel can confirm that a local Claude or Codex is in that conversation, the session_id in `status`. session_mismatch gives a reason: conversation_unconfirmed means muxel can't tell yet, so try again in a few seconds; conversation_changed means the agent is in another conversation, so read `status` and decide. With pasted: true muxel lost track of the conversation after the paste and withheld Enter: the text may be in the agent's input box, so look at `screen` first, then decide. parameter_unsupported means muxel can never tell for this agent: send without --session-id, or don't send. --force overrides working, blocked, draft_present and self_target, and claimed_elsewhere when another send to the agent hasn't pressed Enter or another request holds its tmux claim; it never overrides launch_mismatch or session_mismatch. It overrides starting too, once the agent has a launch_id, but that early the agent can lose the Enter: `wait` for it instead."
        }
        "wait" => {
            "usage: muxel ctl wait AGENT [--timeout SECS] [--full] [--turn]\nWait for the turn and any subagent hold to finish, or for the agent to block, exit or time out, then show its result. Shell and monitor listings do not delay completion. Subagent holds last at most three hours. --turn stops at an observable turn end even during a subagent hold; it cannot override a provider still reporting Working."
        }
        "answer" => {
            "usage: muxel ctl answer AGENT OPTION [--force]\nPick a numbered option of a pending question. Refused at a folder-trust question, which is for a person. --force overrides that and permits your own pane."
        }
        "keys" => {
            "usage: muxel ctl keys AGENT KEY... [--force]\nPress keys such as enter, esc, tab, arrows, backspace and ctrl-c. --force permits your own pane, and one that hasn't drawn anything yet."
        }
        "open" => {
            "usage: muxel ctl open PROJECT URL\nAdd an http or https page without a user name or password. Requires outside control and the built-in browser. On Windows and macOS, a new tab waits until it is visible in the active window, even for the first tab of an empty project. A matching tab is reused without reloading. Returns agent, uuid and waiting (true while the tab waits to open). Reopening a workspace restores pages as usual. On Linux a separate helper window opens, both IDs are null and waiting is false. If the helper fails to start, open returns an error."
        }
        "close" => {
            "usage: muxel ctl close AGENT... [--force]\nClose named terminals, pages and editors, all or none. `focused` requires a pane with the keyboard in an active muxel window. Name the pane explicitly when another app is in front or a web page has the keyboard. The user has 15 seconds to Undo a running terminal or page close. Undo restores only the page address. An exited terminal with no session left and a saved file close immediately. Unsaved text refuses even with --force. Terminals need the same permissions as typing. A busy or uncertain terminal needs --force, which skips its final work check. Check refused for the panes that kept the batch open."
        }
        "task" => {
            "usage: muxel ctl task list | show TASK | take TASK | progress TASK TEXT [--percent N] [--status in_progress|blocked|done]\nWork with the Tasks panel. TASK is a task id or the start of one. With outside control off, a local task pane may use these on its own task if its environment reaches the agent's tools. The CLI reads the pane ID and per-launch proof from that environment. Relaunch older task panes to get a proof. progress adds a note; agents should report every meaningful step, and --status done when the task is finished."
        }
        "workflow" => {
            "usage: muxel ctl workflow list | status WORKFLOW [--runs N] | run WORKFLOW | stop WORKFLOW | enable WORKFLOW | disable WORKFLOW | pause | resume\nWork with workflows: an author agent, then reviewers, run on a schedule. WORKFLOW is an id from `workflow list` (any unique prefix of four or more hex digits), a name, or project/name; a name may be several words. list shows each workflow's state and next run. status adds its steps, the run in flight and its last N runs (default 5, at most 50); show is the same. run queues a run and replies at once: follow it with status. run, enable and resume need Settings > Outside control > Outside terminal creation set to Allow. run works only in the muxel window that has the workflow's project open, and respects pause and the daily limit. stop ends the run in flight. enable and disable switch the schedule on and off. pause and resume apply to every workflow."
        }
        "skill" => "usage: muxel ctl skill\nPrint instructions for an orchestrating agent.",
        "help" => {
            "usage: muxel ctl help [COMMAND]\nShow general or command-specific help. Use `--` before literal prompt text that starts with -."
        }
        _ => return None,
    })
}

fn unknown_command_error(command: &str) -> String {
    let suggestion = if command == "list" {
        Some("panes")
    } else {
        const VERBS: &[&str] = &[
            "theme",
            "capabilities",
            "projects",
            "panes",
            "new",
            "new-status",
            "label",
            "open",
            "status",
            "show",
            "screen",
            "send",
            "wait",
            "answer",
            "keys",
            "close",
            "task",
            "workflow",
            "skill",
            "help",
        ];
        VERBS
            .iter()
            .map(|verb| (*verb, edit_distance(command, verb)))
            .min_by_key(|(_, distance)| *distance)
            .filter(|(_, distance)| *distance <= 3)
            .map(|(verb, _)| verb)
    };
    let hint = suggestion.map_or(String::new(), |verb| format!("\ndid you mean `{verb}`?"));
    format!("unknown command '{command}'{hint}\n\n{USAGE}")
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (row, ch) in left.chars().enumerate() {
        let mut current = vec![row + 1; right.len() + 1];
        for (col, other) in right.iter().enumerate() {
            current[col + 1] = (previous[col + 1] + 1)
                .min(current[col] + 1)
                .min(previous[col] + usize::from(ch != *other));
        }
        previous = current;
    }
    previous[right.len()]
}

/// Parse the arguments after `muxel ctl`.
pub fn parse_cli(args: &[String]) -> Result<CliCommand, String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Ok(CliCommand::Help(None));
    };
    if matches!(cmd.as_str(), "help" | "-h" | "--help") {
        return match rest {
            [] => Ok(CliCommand::Help(None)),
            [target] if command_help(target).is_some() => {
                Ok(CliCommand::Help(Some(target.clone())))
            }
            [target] => Err(unknown_command_error(target)),
            _ => Err("usage: muxel ctl help [COMMAND]".into()),
        };
    }
    if rest
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return if command_help(cmd).is_some() {
            Err(format!(
                "{cmd} was not run: use `muxel ctl help {cmd}` for help, or `--` before literal -h/--help text"
            ))
        } else {
            Err(unknown_command_error(cmd))
        };
    }
    if cmd == "theme" {
        return theme::parse(rest);
    }
    if cmd == "new" {
        return new::parse(rest);
    }
    if cmd == "open" {
        return match rest {
            [project, url] if !url.starts_with("--") => Ok(CliCommand::Request(Command::Open {
                project: project.clone(),
                url: url.clone(),
            })),
            _ => Err("usage: muxel ctl open PROJECT URL".into()),
        };
    }
    if cmd == "task" {
        return parse_task(rest);
    }
    if cmd == "workflow" {
        return parse_workflow(rest);
    }
    if cmd == "new-status" {
        return match rest {
            [id] => Ok(CliCommand::Request(Command::NewStatus {
                request_id: id
                    .parse()
                    .map_err(|_| "new-status needs a full request UUID")?,
            })),
            _ => Err("usage: muxel ctl new-status REQUEST_ID".into()),
        };
    }
    let mut words: Vec<String> = Vec::new();
    let mut full = false;
    let mut turn = false;
    let mut force = false;
    let mut launch_id: Option<Uuid> = None;
    let mut session_id: Option<String> = None;
    let mut lines: Option<usize> = None;
    let mut timeout: Option<u64> = None;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                words.extend(it.by_ref().cloned());
                break;
            }
            flag if cmd == "label" && flag.starts_with("--") => {
                return Err(format!("unknown label option {flag}"));
            }
            "--full" => full = true,
            "--turn" => turn = true,
            "--force" => force = true,
            "--launch-id" => {
                let value = it.next().ok_or("--launch-id needs an ID")?;
                launch_id = Some(Uuid::parse_str(value).map_err(|_| "--launch-id needs a UUID")?);
            }
            // A missing value must not take the next option as the ID, or send
            // without the guard the caller asked for.
            "--session-id" => {
                let value = it
                    .next()
                    .filter(|value| !value.trim().is_empty() && !value.starts_with("--"));
                session_id = Some(value.ok_or("--session-id needs an ID")?.clone());
            }
            "--lines" => lines = Some(number(it.next(), "--lines")?),
            "--timeout" => timeout = Some(number(it.next(), "--timeout")?),
            flag if flag.starts_with("--") && flag.len() > 2 => {
                return Err(format!("unknown option {flag}"));
            }
            _ => words.push(arg.clone()),
        }
    }
    if launch_id.is_some() && cmd != "send" {
        return Err("--launch-id is only valid with send".into());
    }
    if session_id.is_some() && cmd != "send" {
        return Err("--session-id is only valid with send".into());
    }
    let agent = |words: &[String]| -> Result<String, String> {
        words
            .first()
            .cloned()
            .ok_or_else(|| format!("`{cmd}` needs an AGENT (an id from `muxel ctl panes`)"))
    };
    let at_most = |n: usize| -> Result<(), String> {
        if words.len() > n {
            Err(format!("unexpected argument '{}'", words[n]))
        } else {
            Ok(())
        }
    };
    let command = match cmd.as_str() {
        "capabilities" => {
            at_most(0)?;
            Command::Capabilities
        }
        "projects" => {
            at_most(0)?;
            Command::Projects
        }
        "panes" => {
            at_most(1)?;
            Command::Panes {
                project: words.first().cloned(),
            }
        }
        "label" => {
            at_most(2)?;
            let agent = agent(&words)?;
            if agent.trim().is_empty() {
                return Err("label needs an AGENT".into());
            }
            Command::Label {
                agent,
                text: pane_label(words.get(1).map_or("", String::as_str))?.into(),
            }
        }
        "status" => {
            at_most(1)?;
            Command::Status {
                agent: words.first().cloned(),
            }
        }
        "show" => {
            at_most(1)?;
            Command::Show {
                agent: agent(&words)?,
                full,
            }
        }
        "screen" => {
            at_most(1)?;
            Command::Screen {
                agent: agent(&words)?,
                lines,
            }
        }
        "send" => {
            let agent = agent(&words)?;
            let text = words[1..].join(" ");
            if text.is_empty() {
                return Err("`send` needs the TEXT to type ('-' reads it from stdin)".into());
            }
            Command::Send {
                agent,
                text,
                force,
                launch_id,
                session_id,
            }
        }
        "answer" => {
            at_most(2)?;
            let agent = agent(&words)?;
            let option = words
                .get(1)
                .cloned()
                .ok_or("`answer` needs the OPTION number to pick")?;
            Command::Answer {
                agent,
                option,
                force,
            }
        }
        "keys" => {
            let agent = agent(&words)?;
            let keys = words[1..].to_vec();
            if keys.is_empty() {
                return Err("`keys` needs at least one KEY".into());
            }
            if let Some(bad) = keys.iter().find(|k| key_bytes(k, false).is_none()) {
                return Err(format!("unknown key '{bad}'"));
            }
            Command::Keys { agent, keys, force }
        }
        "close" => {
            agent(&words)?;
            if full || turn || lines.is_some() || timeout.is_some() {
                return Err("usage: muxel ctl close AGENT... [--force]".into());
            }
            let mut seen = std::collections::HashSet::new();
            let agents = words
                .into_iter()
                .filter(|s| seen.insert(s.clone()))
                .collect();
            Command::Close { agents, force }
        }
        "wait" => {
            at_most(1)?;
            return Ok(CliCommand::Wait {
                agent: agent(&words)?,
                timeout_secs: timeout.unwrap_or(WAIT_TIMEOUT_SECS),
                full,
                turn,
            });
        }
        "skill" => return Ok(CliCommand::Skill),
        other => return Err(unknown_command_error(other)),
    };
    Ok(CliCommand::Request(command))
}

/// `muxel ctl task …`.
fn parse_task(args: &[String]) -> Result<CliCommand, String> {
    const USAGE_TASK: &str = "usage: muxel ctl task list | show TASK | take TASK | progress TASK TEXT [--percent N] [--status in_progress|blocked|done]";
    let Some((sub, rest)) = args.split_first() else {
        return Err(USAGE_TASK.into());
    };
    let mut words: Vec<String> = Vec::new();
    let mut percent: Option<u8> = None;
    let mut status: Option<String> = None;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                words.extend(it.by_ref().cloned());
                break;
            }
            "--percent" => {
                let n: u8 = number(it.next(), "--percent")?;
                if n > 100 {
                    return Err("--percent is 0 to 100".into());
                }
                percent = Some(n);
            }
            "--status" => {
                let value = it.next().ok_or("--status needs a value")?;
                if !matches!(value.as_str(), "in_progress" | "blocked" | "done") {
                    return Err("--status is in_progress, blocked or done".into());
                }
                status = Some(value.clone());
            }
            flag if flag.starts_with("--") && flag.len() > 2 => {
                return Err(format!("unknown option {flag}"));
            }
            _ => words.push(arg.clone()),
        }
    }
    if (percent.is_some() || status.is_some()) && sub != "progress" {
        return Err("--percent and --status are only valid with `task progress`".into());
    }
    let task = |words: &[String]| -> Result<String, String> {
        words
            .first()
            .cloned()
            .ok_or_else(|| format!("`task {sub}` needs a TASK id (see `muxel ctl task list`)"))
    };
    let command = match sub.as_str() {
        "list" if words.is_empty() => Command::TaskList,
        "show" if words.len() == 1 => Command::TaskShow {
            task: task(&words)?,
        },
        "take" if words.len() == 1 => Command::TaskTake {
            task: task(&words)?,
        },
        "progress" => {
            let id = task(&words)?;
            let text = words[1..].join(" ");
            if text.trim().is_empty() && status.is_none() && percent.is_none() {
                return Err("`task progress` needs TEXT, --percent or --status".into());
            }
            Command::TaskProgress {
                task: id,
                text,
                percent,
                status,
            }
        }
        _ => return Err(USAGE_TASK.into()),
    };
    Ok(CliCommand::Request(command))
}

/// `muxel ctl workflow …`.
fn parse_workflow(args: &[String]) -> Result<CliCommand, String> {
    const USAGE_WORKFLOW: &str = "usage: muxel ctl workflow list | status WORKFLOW [--runs N] | run WORKFLOW | stop WORKFLOW | enable WORKFLOW | disable WORKFLOW | pause | resume";
    let Some((sub, rest)) = args.split_first() else {
        return Err(USAGE_WORKFLOW.into());
    };
    let mut words: Vec<String> = Vec::new();
    let mut runs: Option<usize> = None;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                words.extend(it.by_ref().cloned());
                break;
            }
            "--runs" => {
                let n: usize = number(it.next(), "--runs")?;
                if !(1..=HISTORY_CAP).contains(&n) {
                    return Err(format!("--runs is 1 to {HISTORY_CAP}"));
                }
                runs = Some(n);
            }
            flag if flag.starts_with("--") && flag.len() > 2 => {
                return Err(format!("unknown option {flag}"));
            }
            _ => words.push(arg.clone()),
        }
    }
    if runs.is_some() && !matches!(sub.as_str(), "status" | "show") {
        return Err("--runs is only valid with `workflow status`".into());
    }
    // A name may be several words: they are rejoined with single spaces.
    let workflow = |words: &[String]| -> Result<String, String> {
        let name = words.join(" ");
        if name.trim().is_empty() {
            Err(format!(
                "`workflow {sub}` needs a WORKFLOW (see `muxel ctl workflow list`)"
            ))
        } else {
            Ok(name)
        }
    };
    let command = match sub.as_str() {
        "list" if words.is_empty() => Command::WorkflowList,
        "status" | "show" => Command::WorkflowStatus {
            workflow: workflow(&words)?,
            runs,
        },
        "run" => Command::WorkflowRun {
            workflow: workflow(&words)?,
        },
        "stop" => Command::WorkflowStop {
            workflow: workflow(&words)?,
        },
        "enable" | "disable" => Command::WorkflowEnable {
            workflow: workflow(&words)?,
            enabled: sub == "enable",
        },
        "pause" if words.is_empty() => Command::WorkflowPause { paused: true },
        "resume" if words.is_empty() => Command::WorkflowPause { paused: false },
        _ => return Err(USAGE_WORKFLOW.into()),
    };
    Ok(CliCommand::Request(command))
}

fn number<T: std::str::FromStr>(value: Option<&String>, flag: &str) -> Result<T, String> {
    value
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("{flag} needs a number"))
}

// --- Instructions for an orchestrating agent -----------------------------------------

/// The skill an orchestrating agent (Grok Bot, …) is given so it can drive muxel:
/// how to find muxel on whichever computer it is working on, the commands, what the
/// statuses mean, and the rules for using them. `exe` is the muxel binary on the
/// computer it was made on — the first place to look, not the only one, since one
/// skill may serve agents on several computers.
pub fn skill(exe: &str) -> String {
    SKILL.replace("MUXEL_PATH", &crate::ssh::sh_quote(exe))
}

/// `markdown` with its hard line breaks inside paragraphs and list items joined,
/// for showing in a box of any width: text wrapped at 80 columns and shown in a
/// narrower one breaks raggedly, a short line after every long one. Headings, list
/// items, rules, front matter and indented code keep their own lines.
pub fn reflow_for_display(markdown: &str) -> String {
    #[derive(PartialEq)]
    enum Last {
        Blank,
        Text,
        Fixed,
        Code,
    }
    let mut out: Vec<String> = Vec::new();
    let mut last = Last::Blank;
    let mut front_matter = false;
    for (i, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let starts_item = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if trimmed.is_empty() {
            out.push(String::new());
            last = Last::Blank;
        } else if trimmed == "---" {
            // Front matter opens with a rule on the first line and ends at the next.
            front_matter = i == 0;
            out.push(line.to_string());
            last = Last::Fixed;
        } else if front_matter || trimmed.starts_with('#') {
            out.push(line.to_string());
            last = Last::Fixed;
        } else if indent >= 4 && matches!(last, Last::Blank | Last::Code) {
            out.push(line.to_string());
            last = Last::Code;
        } else if last == Last::Text && !starts_item {
            let joined = out.last_mut().expect("text follows a line");
            joined.push(' ');
            joined.push_str(trimmed);
        } else {
            out.push(line.to_string());
            last = Last::Text;
        }
    }
    out.join("\n")
}

const SKILL: &str = r#"---
name: muxel
description: Drive the coding agents running in muxel on this computer - list its projects, panes and agents, see which are working, done or waiting on a question, read an agent's last prompt and reply, send it a prompt, and answer its questions.
---

# muxel

muxel is a desktop app on the user's computer that runs coding agents (Claude,
Codex, opencode, Grok, ...) and shells side by side, grouped into projects. You
control it with its `ctl` command, run on the **local computer** (not a cloud
computer). The user may run muxel on several computers; each one's `muxel ctl`
only reaches the muxel on that computer.

## Find muxel on this computer

Do this once on each computer. Below, `muxel` means the command you found.

1. `MUXEL_PATH` - where muxel was when these instructions were made. Use it if
   it exists on this computer.
2. Otherwise read `exe` from muxel's control file, which muxel writes while it is
   running with outside control on:
   - macOS: `~/Library/Application Support/dev.muxel.muxel/control.json`
   - Linux: `$XDG_DATA_HOME/muxel/control.json` (usually
     `~/.local/share/muxel/control.json`)
   - Windows: `%APPDATA%\muxel\muxel\data\control.json`
3. Otherwise look where it is usually installed:
   - Linux, from the .deb or .rpm package: `/usr/bin/muxel` (on the PATH as
     `muxel`).
   - Linux AppImage: the `.AppImage` file itself, wherever the user saved it
     (often `~/Applications` or `~/Downloads`, named like
     `muxel-linux-x86_64.AppImage`). Run it like any command:
     `~/Applications/muxel-linux-x86_64.AppImage ctl projects`.
   - Linux tarball or install script: `~/.local/bin/muxel` or
     `/usr/local/bin/muxel`.
   - macOS: `/Applications/muxel.app/Contents/MacOS/muxel`.
   - Anywhere: `muxel` on the PATH.

Then run `muxel ctl projects`. Every reply includes `host`: the name of the
computer whose muxel answered. If you work with more than one computer, check
it's the one you meant.

If muxel won't run:

- An AppImage that says it needs FUSE: put `APPIMAGE_EXTRACT_AND_RUN=1` in front
  of the command (slower, but works without FUSE).
- `error while loading shared libraries` or `symbol lookup error`: the library
  path you run commands with (often set when you are an AppImage yourself) doesn't
  suit muxel. Run it as `env -u LD_LIBRARY_PATH muxel ctl ...`.
- It says muxel isn't running when the user says it is: your commands may see a
  different home directory than muxel does. Find its control file (step 2) and
  put `MUXEL_CONTROL=/path/to/control.json` in front of the command.

Every command prints JSON. A failure exits non-zero and prints
`{"ok": false, "error": "..."}` - the error says what went wrong and what to do,
and a `code` is added when there is something to act on (see Errors below). If
it says muxel isn't running or outside control is off, ask the user to open
muxel and turn on Settings > Outside control > "Allow outside tools to control muxel".

## Commands

- `muxel ctl theme` - show the active theme and its source. A desktop hook can
  run `muxel ctl theme NAME` or `muxel ctl theme --file PATH [NAME]` after each
  change. `muxel ctl theme --clear` restores the choice in Settings.

- `muxel ctl capabilities` - which of the newer commands and options the running
  muxel supports: `operations`, each a `name` (`new`, or `send.launch_id` for an
  option of `send`) and the request `version` it needs. It lists only what needs
  a version above 1; everything else is at version 1 and isn't listed. `muxel ctl`
  picks the version itself; in a request you write yourself, use the highest
  version among the options you use. The list says nothing of the user's settings
  or of whether an agent is ready. If the command fails, support is unknown: don't
  rely on an option you haven't seen listed.
- `muxel ctl projects` - every project: id, name, folder, git branch, and how
  many agents are working / blocked / done / idle.
- `muxel ctl panes [PROJECT]` - the pane layout and every agent in it: id, name,
  program, model, status, which pane it's in, and which one the user has focused.
- `muxel ctl new PROJECT [--cwd DIR] [--name TEXT] [--label TEXT] [--top-level] [--tab | --split right|down]
  [--focus] [--preset NAME] [--model MODEL] [--effort LEVEL] [-- PROGRAM [ARGS...]]` - open a terminal as a
  new tab: in your own pane's group when you run it from one of that project's
  panes, otherwise in the group the user has focused. `--split right|down` makes
  a new pane beside that group instead. PROJECT resolves as for `panes`.
  `--top-level` leaves the new session without a recorded parent.
  DIR must be an existing absolute directory; it defaults to the project root
  and may be a linked worktree or another directory. A preset matches its name
  or id; omitting both launch choices uses the toolbar's preset for that project.
  `--model` and `--effort` override the preset's values for this pane, including
  prompt launches; restarts retain the chosen arguments. Values must contain
  1–64 characters from `[A-Za-z0-9._:/@+-]` with no leading `-`. Each override
  requires a Program and its Model flag or Effort flag in Settings > Agents.
  That flag must be absent from Extra args. A flag containing `{}` emits one
  argument with the value substituted. Other flags emit flag then value.
  Fill in the flag fields on existing presets. Literal `-- PROGRAM` cannot use overrides.
  New Codex presets use `--config=model_reasoning_effort={}`; existing `-c` or
  `--config` arguments setting that key also conflict with an effort override.
  Unsupported combinations receive `parameter_unsupported`. Parameterized
  presets remain eligible for Allow; Ask shows the requested model and effort.
  Everything after `--` is literal argv, including spaces, quotes and empty
  arguments. `--prompt TEXT` sends a user task through the existing runner path;
  `--prompt -` reads stdin. In Git Bash, set `MSYS_NO_PATHCONV=1` for leading-slash
  prompts, or use stdin. This replaces the preset's configured system prompt
  with the task; preset arguments are kept. The typed task stays exact.
  Automatic instructions use the preset's separate flag/config transport when
  available; they are omitted for TypeIn-only presets. The task is submitted
  once and its text is discarded after first launch. Restart, restore and resume neither
  re-type nor resubmit it, including launches without a resumable conversation.
  Prompts for literal, shell and browser launches receive
  `prompt_unsupported`. `--system-prompt TEXT` (`-` reads stdin) or
  `--system-prompt-file PATH` gives the pane your own instructions in place of
  the preset's system prompt, with or without `--prompt`; muxel's automatic
  instructions follow them. Only one option can read stdin, and the text is
  limited to 10,000 characters. The pane keeps it across restarts. It needs a
  preset that passes instructions apart from the conversation, as Claude, Codex,
  Grok and Muse do, and whose Extra args don't already set them; anything else
  receives `parameter_unsupported`. So does a launch that couldn't carry the
  text: too long, characters a Windows batch file can't take, or Muse settings
  that can't take muxel's hook. Line breaks may become spaces. muxel saves the
  text with the pane and puts it on the agent's command line, where other
  programs can read it, even when it came from stdin or a file: keep anything private in a file and have the
  system prompt tell the agent to read that file. Creation preserves the selected tab, focus, project and
  window by default, without raising the window. `--focus` selects the new pane
  and activates its window. `--background` is accepted as a compatibility no-op,
  including alongside `--focus`. JSON callers use `focus` (default false);
  the legacy `background` field remains accepted and does not control focus.
  Every `new` request requires outside control plus Settings > Outside control >
  Outside terminal creation set to Ask or Allow. Ask requires a click for every
  request; Allow permits configured non-shell terminal presets. All literal argv,
  even an agent
  executable, and shell presets/defaults additionally require "Also allow typing
  into shell panes". Configured non-literal presets not classified as shells need
  only the first two grants. Literal argv and shell presets always Ask, even
  under Allow. The existing shell/non-shell classifier is a soft
  policy for trusted configured presets, not an executable allowlist.
  All three permissions default off; upgrades leave creation off even if both
  older grants are on. Ask the user to enable the required settings themselves.
  Ask returns `{ "pending": true, "request_id": "UUID" }` immediately, without
  holding a connection. The CLI polls every second and prints the final reply.
  Temporary connection and host-availability failures retry up to three times
  against that same UUID; a successful pending reply resets the retry count.
  The CLI never reissues `new`. If retries fail, its error names the UUID to
  query with `new-status`. Uncoded status errors, including an older host's
  uncoded timeout, also give that advice, and so does a status check the running
  muxel doesn't support. Do not repeat `new` while the original may still wait.
  `--no-wait` prints the pending reply for scripts; use `ctl new-status UUID` to
  poll it. Requests expire 120 seconds after admission, including time behind
  another card. Each visible card disables both buttons for 750 ms and ignores
  double-clicks. Mouse-down and release must belong to the same armed card.
  The card offers click-only Allow once / Deny, keeps terminal
  keyboard focus, and shows the waiting count in FIFO order. `--from LABEL` and
  the caller's MUXEL_INSTANCE_ID are displayed as declared information, not
  authenticated identity (the token is the whole authorization).
  Final replies remain available for ten minutes, bounded to the latest 256;
  up to 64 approvals may wait. Approvals are runtime-only and do not survive a
  host restart. Plain creation and status requests use protocol v2; creation with
  model or effort uses v3, and with a system prompt v4, so older hosts cannot
  silently discard the choices.
  The host requires the exact command version, including for JSON callers, and
  refuses a command it doesn't know, or an unknown field in or beside one
  (`unsupported_request`).
  Turning creation or outside control off refuses all pending requests. With
  outside control off, the server stays up only while a local task pane is live,
  and answers scoped `ctl task` and `new-status`. After the
  server closes, pollers receive `host_unavailable` after connection retries.
  Revocation leaves
  existing panes, already admitted launches and
  typing permissions unchanged. Deferred requests recheck current permission;
  human toolbar creation is unaffected.
  Commands run as the host muxel process with its permissions and environment,
  outside the caller's sandbox. Coding agents and configurable presets are not
  a security sandbox. Ask the user to grant authority; do not change settings.
  Turning "Also allow typing into shell panes" off also refuses later control
  writes to every raw argv pane, even agent-looking or interpreter programs, and
  shell-classified panes. Configured non-literal agents remain controllable while
  outside control is enabled. Disabling all outside control is a separate setting. Revocation
  does not stop the process or undo input already delivered; queued Enter/keys
  recheck the shell-input grant and terminal/session availability before each write.
  The JSON reply contains `id` (short), `uuid` (full), `project`, `project_id`,
  `cwd`, `program` and `args`. Without `--prompt`, presets and defaults keep toolbar
  system-prompt injection (including TypeIn), resume and hooks; raw argv bypasses those and tmux.
  Raw argv panes restore stopped. Project selection, Restart and wake never replay
  their opening brief; the pane's explicit Run again action reruns the saved argv.
  DIR is a launch directory, never an owned worktree; closing the pane does not
  remove it and worktree migration does not register it.
  On Windows raw argv requires a native executable; use `--preset` for batch
  wrappers. Installed Codex resolves to its packaged native executable.
  Remote projects are currently refused.
  `new` opens terminal panes; browser presets, including a browser default, are
  not supported yet and receive a refusal.
- `muxel ctl label AGENT [TEXT]` sets a pane's routing label. Omit TEXT to clear it.
  `new --label` sets it at launch. `new --name` keeps a fixed display name.
  Labels cannot start with `-`, contain `/` or look like an ID or `pane<ID>` address.
  `active`, `focused` and `.` are reserved. Older versions of muxel drop labels
  when saving a workspace.
- `muxel ctl status [AGENT]` - one agent's status, or every agent's. A terminal's
  `send` says what a `send` without options would get at that moment:
  `admitted: true`, or `admitted: false` with the refusal's `code` and, if it has
  one, its `reason`. `send` checks again, and also sees whether muxel on another
  computer is mid-turn with the agent.
- `muxel ctl show AGENT [--full]` - the agent's last prompt, its last reply (the
  final message; `--full` for everything it wrote that turn), and, when it is
  blocked, the `question` it's asking with its numbered `options` (each a `key`,
  a `label`, and the `description` some prompts print beside it). `controller`
  says which computer's muxel last typed into the agent through `muxel ctl`
  (`this_muxel` is true when it was this one) and whether that turn is still open;
  it holds only `unknown`, with the reason, when tmux didn't answer in time.
  The `session_id` in its `agent` is the conversation the prompt and reply are
  from, and the one to pin a `send` to that answers them. Without one, don't pin a
  `send` to this text: it can be from a conversation the agent has left.
- `muxel ctl screen AGENT [--lines N]` - the raw text of the agent's terminal.
  Use it when `show` doesn't explain what's on screen.
- `muxel ctl send AGENT TEXT` - type TEXT into the agent and press Enter. Refused
  while the agent is working, blocked, or still in the grace after a submitted
  control turn, while muxel on another computer is mid-turn with it, or while
  another `send` to it from this muxel hasn't pressed Enter yet. For long
  or multi-line text, pass `-` and pipe the text on stdin. Use `--` before
  literal prompt text that starts with `-`; `-h` and `--help` before `--` refuse
  with exit 2 and are never typed. Use `muxel ctl help COMMAND` for help.
  The reply waits for Enter. If muxel observes another input attempt for the
  pane after the paste, `send` withholds Enter. Of forwarded pointer events,
  only motion with no button held lets Enter proceed. Focus reports, terminal
  replies and local scrollback do not count. Closing or restarting the terminal
  also withholds Enter. Check `screen` before sending again. Input from another
  tmux client is outside this guard.
  Add `--launch-id ID` with the full ID from `panes` or `status` to refuse a replaced
  terminal. This guard is checked again immediately before pasting after any
  asynchronous claim work, and `--force` never bypasses it. A successful reply
  includes the actual `launch_id` and `"pasted": true` for admission to the PTY
  writer (for an agent kept in tmux: tmux pasted it into the agent's tmux pane),
  not confirmation of agent delivery. A lost reply does not make a
  retry safe; inspect the agent before typing again.
  Add `--session-id ID` to type only while the agent is still in that
  conversation. Take the `session_id` from `show` if your text answers what you
  read there, and from `panes` or `status` otherwise. A `launch_id` can't tell
  you this: it stays the same when a user runs `/clear` or `/resume` or opens a
  new thread. muxel checks just before pasting and again before Enter, and
  `--force` never bypasses it. With both options, both must hold. What to do when
  it refuses:
  - `session_mismatch`, `reason` `conversation_unconfirmed`: muxel can't tell
    yet. Try again in a few seconds. If it stays that way, the agent is most
    likely a Claude whose hooks are turned off or whose conversation is in a
    background session, which muxel can never confirm.
  - `session_mismatch`, `reason` `conversation_changed`: the agent is in another
    conversation. Read `status` and decide whether your text still belongs there.
    With `pasted: true`, muxel lost track of the conversation after the paste and
    withheld Enter, also if the agent has come back since. Your text may be in its
    input box, whichever conversation that now belongs to, so look at `screen`
    first, then decide. Don't just send it again.
  - `parameter_unsupported`: muxel can never tell for this agent. Send without
    `--session-id`, or don't send. The `reason` is `remote_project`,
    `tmux_delivery`, `unsupported_agent` (not a Claude or Codex, or run as a
    literal command) or `own_settings` (a Claude given its own `--settings`).

  muxel can only act on a change the agent has reported, so a prompt sent in the
  moment around the report can still be pasted, and even submitted, in the new
  conversation.
  A failure with `pasted: true`
  means the prompt may have reached the agent, in whole or in part; a paste tmux
  refused typed nothing and has no `pasted`. Check `screen` before
  retrying. A `working` error with `reason: just_submitted` means the prior
  control turn is still in its grace on a pane with provider status or configured
  screen markers; `wait` for its reply. Activity-only panes allow a later send.
  Codex, Claude and Grok sends also observe provider acceptance for up to sixty
  seconds (three more after a retry). `submission_confirmed` is true only for a fresh provider receipt and
  false when acceptance remains unknown, with `unconfirmed_reason` `timed_out`,
  `input_changed` (muxel observed other input and withheld any further Enter),
  `interrupted` (the pane closed, restarted, switched conversation or lost
  permission) or `retry_unanswered` (tmux didn't answer whether it pressed the
  retry Enter, so it may have arrived). Once Enter is in, the app produces this
  receipt even if the connection worker has already timed out.
  `submission_confirmed` is null, without waiting, when the pane can't show a receipt: an
  unsupported provider, or neither a readable idle status title nor OSC 7501
  status reports (tmux hides both) with a Grok, multi-paragraph or repeated
  prompt.
  `enter_retries` reports zero or one additional Enter. Windows Codex alone may
  receive that retry after five seconds while its exact, fully visible ASCII
  prose remains in the idle composer and no local input intervened. Clipped,
  multiline, Unicode or completion drafts get no retry. Text is never pasted
  twice. Retry also requires a compact composer frame from before the paste
  and an added blank cursor line proving that the first Enter was consumed;
  a pending Enter never authorizes another.
  An unconfirmed receipt requires inspecting `screen` before more input.
  `outcome` is `submitted` only with provider acceptance, `pending_in_composer`
  only with the complete retained draft and current guards, or `not_delivered`
  when input was refused before delivery. `unconfirmed` preserves uncertainty,
  including clipped or collapsed drafts. Follow the exact command in `next`.
  Never re-send the text. `next` inspects the current pane; a pending receipt
  cannot guard a later Enter after the draft or launch changes. Switch and
  input protection covers muxel-observed changes; another tmux client's input
  is untracked.
  Native Windows Codex launches disable heuristic paste bursts only after a
  version probe verifies the matching codec. Configured Codex 0.167+ preserves
  line breaks and Unicode; CRLF becomes one newline. Unsupported controller
  characters, including tabs, are refused before typing. Its clipboard encoder
  also refuses unsupported controls before writing and reports the refusal.
- `muxel ctl wait AGENT [--timeout SECS] [--full] [--turn]` - wait until the agent's
  turn and any subagent hold have finished (or it blocks on a question, or exits),
  then print what `show` prints. Shell and monitor listings do not delay completion;
  they remain visible in `wait.background`. Subagents hold a finished turn for at
  most three hours. `--turn` stops at an observable foreground turn end instead,
  even during a subagent hold; it cannot override a provider still reporting
  Working. Either way `wait.background` lists anything still running.
  Startup tasks stay pending until fresh provider-owned acceptance, not merely
  our Enter. Codex may receive one extra Enter only while its exact task remains
  on one exact ASCII row in its live idle editor, with no new user row. Wrapped
  or ambiguous drafts get no retry; task text is never pasted again. A missing acceptance
  within sixty seconds, failed readiness or unsupported provider sets
  `agent.startup_error` in show (or `startup_error` in status). A Codex launched
  with its task has ninety seconds, not counting its own startup, and accepts it
  by saving it in its session file. Inspect the pane
  before sending another task; do not repeat creation. When the task went in
  without a receipt (`prompt_delivery.outcome` `unconfirmed` with
  `enter_admitted: true`, or `launched_with_task: true` for one passed as a
  launch argument), a wait that then sees the pane working or blocked
  follows that turn instead of returning submission_failed, since the task may
  have started it, until the pane is restarted. The turn may also be another, so
  inspect the pane after a `finished` wait that still shows `startup_error`. Muse
  and other providers without a verified startup protocol receive no task input.
  The `wait.outcome` values are finished, blocked, exited, not_running,
  submission_failed or timed_out. Default
  timeout 600 seconds.
- `muxel ctl answer AGENT OPTION` - pick numbered option OPTION of the question
  the agent is blocked on.
- `muxel ctl keys AGENT KEY...` - press keys: enter, esc, tab, shift-tab, up, down,
  left, right, backspace, space, ctrl-c, or any single character.
- `muxel ctl open PROJECT URL` - add an http or https page to a project.
  Requires outside control and the built-in browser. Omit user names and
  passwords. A matching page is reused without reloading. On Windows and macOS
  a new tab joins the caller's group in PROJECT or the project's current group.
  It waits until visible in the active window, even in an empty project.
  Reopening a workspace restores its pages as usual. The reply gives `agent`
  and `uuid` for `close` and `waiting` (true while the tab waits to open).
  Both IDs are null and `waiting` is false on Linux, where
  the browser opens in a separate window (`window` is `helper`). If the helper
  fails to start, the request fails without opening the system browser.
- `muxel ctl close AGENT... [--force]` - close named terminals, pages and editors.
  `focused` requires a pane with the keyboard in an active muxel window.
  If any refuse, all stay open and `refused` lists the reasons. A saved file
  closes immediately. Unsaved text refuses even with `--force` (`unsaved_text`).
  Terminals need the same permissions as typing. An exited terminal with no
  session left closes immediately. Running terminals and pages give the user
  15 seconds to Undo. A page gets only its address back. The reply gives
  `undo_until` in Unix milliseconds, or null for an immediate close. Use
  `--force` only if willing to interrupt work. A busy or uncertain pane then
  closes without a final work check. Quiet panes are checked again.

For an agent kept in tmux, `send`, `answer`, `keys` and a `new --prompt` task
go to the agent's own tmux pane through tmux (`paste-buffer`, `send-keys`),
never through the tmux client muxel shows, so tmux's prefix and key bindings
never act on them, and agent panes need no shell grant. The pane is the agent's
own, the one its tmux session was created with, whichever pane or window the
user has opened or made active. A prompt arrives as tmux's own `paste-buffer -p`
pastes: line breaks as CR, without ESC. The reply to `keys` comes once tmux
has taken every key, one tmux command per key; over SSH without a shared
connection each is a new login. A `keys` or `answer` failure once a key may
have gone in has `pasted: true`. If the agent's pane is gone or can't be
reached, input is refused with `tmux_pane_unresolved` and nothing is typed;
after a failed lookup the next waits a little longer each time, up to two
minutes. A remote agent's input needs muxel's background SSH commands to that
host to work.

Newly created agents record their pane id before the program starts. That
record survives pane moves and splits; reattaches preserve it. Older or adopted
sessions use the lowest-pane lookup. Copy mode refuses input with
`tmux_pane_in_mode`, leaving the user's scroll position intact. Leave copy mode
before retrying. In tmux `show` reads the agent's own pane. While another window, a
zoomed split or copy mode covers it, or when only the title tmux passes on says that the
agent asks, `show` has no `question` and `answer` is refused. The same goes for a card with
choices in a session where tmux doesn't say which pane is the agent's, unless one of the
preset's markers tells of it. Bring the agent's own pane to the front in tmux and answer it
there: `screen` shows what is in front, and `keys` go to the agent's pane. `answer` is also
refused with `tmux_refused` while no client is in the agent's tmux session, or its pane was
moved to another one: the question on the screen can be another session's then. In a session
that muxel didn't start, or before the agent's first title there, muxel can't tell that the
pane was moved.
If the prompt was already pasted before Enter was refused,
the failure has `pasted: true`: inspect `screen` before resending. An unanswered
Enter also guards the turn as just submitted, because it may have landed.
Servers reporting version 2.4+ check mode and write in one tmux command queue.
Older or unreported server versions check separately before each write, adding
a round trip. That legacy path has a small race if the user enters copy mode
between the check and Enter; stock 2.2/2.3 use it too (server version reporting
arrived in 2.4). There is no new tmux version requirement.

AGENT is an agent's `id` from `panes` (like `1a2b3c4d`, also `pane1a2b3c4d`),
its name, its label, or `focused` for the pane the user is looking at. Use
`project/name` or `project/label` to limit the search. A project prefix always
asks for a name or label, even in `project/1234`. PROJECT is a project's id
or name. muxels on different computers that share
a project usually show its agents under the same ids, but each command only
reaches the muxel on the computer it runs on.

If you are running in a muxel pane yourself, the environment variable
`MUXEL_INSTANCE_ID` holds your own pane's `uuid`, which works as AGENT. `send`,
`answer`, and `keys` refuse that pane unless you pass `--force`. Older muxel
hosts ignore this caller ID, so check the target when driving one.

## Statuses

- `working` - generating or running tools. Don't type into it; `wait` for it.
- `blocked` - waiting on a permission or choice prompt; `show` has the `question`.
  `blocked_by: folder_trust` means the provider asks whether to trust the folder.
  That is for a person: `send` and `answer` refuse with `reason: folder_trust`
  unless forced. Pass `--force` there only when the user told you to.
- `done` - finished its turn; the reply is ready to read.
- `idle` - alive and waiting for a prompt.
- `starting` - launching or reconnecting, or running with nothing on screen yet.
  A program that never draws stops being `starting` a minute after it was
  launched. An agent can lose an Enter that arrives this early, so `wait` for
  it. Once it has a `launch_id`, `send` and `keys` type into it with `--force`.
- `exited` - the program ended.
- `failed` - it couldn't start.
- `not_running` - the pane hasn't been started this session; the user has to
  open it in muxel.

Each agent also has a `launch_id`, which changes whenever muxel opens a new
terminal for it: when its program starts or restarts, when muxel reconnects to
it, and when the user reopens its workspace. A different one means the agent may
have been restarted since you last looked (one kept in tmux can still be in the
same conversation), so check `show` before relying on what you saw. It stays the
same when the agent switches conversation by itself, as with Claude's `/resume`,
and is left out until the agent has a terminal and once it has exited.

A `session_id` is the conversation the agent is in now, and is there only when
muxel can confirm it: `send --session-id` checks the same thing. Left out, it
means muxel can't tell, not that there is no conversation. That is always so for
an agent other than Claude and Codex, on a remote host or in tmux. A Codex
confirms its thread in its window title, and a Claude through the hook muxel
starts it with, so either can lack one for a moment after it starts or changes
conversation. `show` also leaves it out beside text that can be from an earlier
conversation. It's back once `show` has a prompt and a reply from the new one; for a
Codex that takes a restart and a new prompt. A new Codex thread lacks one until its
first prompt, so send that one without `--session-id`. A Claude lacks one for good
when its hooks are turned off, it was given its own `--settings` or its
conversation is in a background session.

## Workflows

A workflow runs coding agents on a project, on a schedule or on request: an
author agent works on a saved prompt, then reviewer agents check what it
changed, and the author may be sent back to fix what they find. The user
defines them in muxel's settings; these commands inspect and drive them.
WORKFLOW is an `id` from `workflow list` (any unique prefix of four or more
hex digits), a name (it may be several words), or `project/name`.

- `muxel ctl workflow list` - every saved workflow: `id`, `name`, `project`,
  whether it is `enabled`, its `state` (`running`, `starting`, `paused`, `off`,
  `cannot_run` or `idle`), its `next_run` (unix ms) and its `last` run's
  `outcome`. The reply's `paused` says whether the user paused all workflows.
- `muxel ctl workflow status WORKFLOW [--runs N]` (also `show`) - the same, plus
  the steps, the `commands` (shell commands that run between the steps, with
  where they run, their time limit and the command line), the run in flight
  (`run`, with its `phase` and `panes`) and the last N runs, newest first
  (default 5, at most 50). A step of a run that was a command shows its
  `command_name`, how it ended (`command_end`) and the end of its output
  (`command_output`). `status` is how to follow a run.
- `muxel ctl workflow run WORKFLOW` - queue a run now. The reply says
  `queued: true` at once, before anything has started; the run begins within
  about a second, so follow it with `status`. It works only in the muxel window
  that has the workflow's project open, and it respects pause and the daily
  limit.
- `muxel ctl workflow stop WORKFLOW` - stop the run in flight. Also queued.
- `muxel ctl workflow enable WORKFLOW` and `disable WORKFLOW` - switch its
  schedule on or off.
- `muxel ctl workflow pause` and `resume` - pause or resume every workflow.

`run`, `enable` and `resume` need Settings > Outside control > Outside
terminal creation set to Allow. Under Off they fail with `creation_disabled`;
under Ask they fail with `reason: needs_allow`, because no click card exists
for them. `stop`, `disable` and `pause` never need it. Ask the user to change
the setting; do not change it yourself. A refused `run` or `stop` has a
`reason`: `needs_allow`, `project_not_open`, `remote_project`, `cannot_run`
(the workflow has problems, named in the error), `already_running`, `paused`,
`daily_limit`, `backlog` (too many worktrees from earlier runs are still
kept), `project_busy`, `unchanged`, or `not_running` (`stop` found no run
here).

## Errors

Creation permission/approval refusals, typing refusals from `send`, `answer` or
`keys`, pane close refusals and host connection failures can have a `code`:

- `working`, `blocked`, `starting` - not now: `wait`, answer its question, or try
  again in a moment. `blocked` with `reason: prompt_hidden` means muxel can't see
  Claude's or Codex's input box: the agent isn't ready, or it's asking something and
  Enter would pick an answer. See `screen`. A choice there is the user's, so don't
  press `keys` in it unasked. If nothing is asked, try again shortly. When the agent
  is at its prompt and muxel still doesn't see that, `--force` types anyway.
  With `pasted: true` your prompt is in the agent, but Enter was withheld. Don't send
  it again: once `screen` shows it in the input box with nothing over it, press
  `keys AGENT enter`.
- `draft_present` - text is, or may be, in the way in Claude's or Codex's input
  box, and your prompt would be added to it and submitted with it. Nothing was
  typed. By its `reason`:
  - `typed_text`: the box holds text, most likely the user's half-written message.
    Leave it to them.
  - `recent_input`: a key or paste went in less than about three seconds ago, or it
    or the agent's answer to it is still on its way, so the box may not show it
    yet. `send` waits a few seconds for that to pass, so somebody may be typing. Try
    again in a few seconds.
  - `leftover_paste`: a prompt muxel pasted earlier, most often for a `send`, had
    its Enter withheld. See `screen`, and send once that prompt was sent or
    cleared. A box that looks empty can still be the one from before the paste:
    wait a few seconds, look again, and send without `--force`, which would submit
    both prompts together.
- `not_running`, `exited` - the agent isn't running; the user has to open it.
- `claimed_elsewhere` - another request holds the shared tmux claim, or another
  `send` to the agent hasn't pressed Enter yet.
- `closing` - input is refused while a pane is held for close. Reads (`status`, `show`, `screen`, `wait`) still work by id/name. `undo_until` is the countdown deadline (unix ms); once that clock deadline expires it is omitted and `reason` is `counting_down`, `checking`, `awaiting_decision` or `restoring`. Use Keep or Undo in muxel, or wait for restoration, before sending input. If the pane closes while `wait` polls or collects its result, it returns `exited` with an explanation instead of waiting indefinitely.
- `launch_mismatch` - the terminal was replaced since the supplied `launch_id`.
- `session_mismatch` - the agent isn't confirmed to be in the supplied
  `session_id`. By its `reason`: `conversation_unconfirmed`, try again in a few
  seconds; `conversation_changed`, read `status` and decide. Nothing was typed
  unless the reply has `pasted: true`: then Enter was withheld and the text may
  be in the agent's input box, so look at `screen`.
- `departing` - muxel is quitting or restarting. Nothing was typed.
- `input_changed` - closing or shutdown interrupted input, or muxel observed another
  input attempt after the paste and withheld Enter. Of forwarded pointer events,
  only motion with no button held is exempt. With `pasted: true`, text or keys may
  already be in the pane. Inspect `screen` before retrying. Interrupted key sequences
  name how many presses were confirmed. On success, `sent: true` records local admission. Check
  `submission_confirmed` for provider acceptance.
- `unsupported_input` - the native provider cannot insert the supplied control
  characters or its multiline protocol could not be verified. Nothing was typed.
- `tmux_pane_unresolved` - the agent's tmux pane, which takes its input, is
  gone or couldn't be found; nothing was typed. Check `screen`; the user may
  need to restart the agent.
- `keys_partly_pressed` - some keys were pressed, then the rest failed. Inspect
  `screen` before pressing any again.
- `tmux_pane_in_mode` - the pane is in copy mode; nothing was typed. Leave
  copy mode before retrying. A failure after a paste instead has `pasted: true`.
- `tmux_refused` - tmux refused the input or couldn't be run; nothing was
  typed. Check `screen` before retrying. With `reason: tmux_unanswered` tmux didn't
  answer in time, so muxel can't tell whether another muxel is using the agent.
- `self_target` - this command would type into its caller's own pane; select a
  different target or pass `--force` deliberately.
- `host_unavailable` - muxel was unreachable, the request expired before it
  started, or a creation status poll failed. `stale_endpoint` means the
  recorded host process could not be verified.
- `busy` - muxel was already serving as many ctl connections as it takes and
  read nothing of this request. Try again shortly. On a pane in `refused`,
  check the reason before closing it (`settling`, `awaiting_reply`,
  `another_client`, `session_may_outlive` or `unconfirmed_idle`).
- `unsupported_request` - the running muxel doesn't know the command (`reason:
  unknown_command`) or a field in or beside it (`unknown_field`), or the request's
  `version` isn't the one they need (`version`). Nothing was done. Use the muxel
  binary that is running (`exe` in its control file). Never drop the option or
  change the version to get the request through: it would then run without what
  you asked for. From `new-status` it means only that the check wasn't made: the
  creation may still be waiting or already open, so do not repeat `new`.
- `control_disabled` - outside control was turned off before the mutation.
- `creation_disabled` - Outside terminal creation is Off; the user must choose Ask or Allow.
- `command_permission_required` - literal argv, a shell launch, or typing into a shell or literal-argv pane needs the shell/command grant.
- `approval_denied` - the user clicked Deny; nothing was created.
- `approval_timeout` - no approval arrived within 120 seconds; nothing was created.
- `prompt_unsupported` - prompts require a configured non-shell terminal preset.
- `parameter_unsupported` - model/effort require a preset with a Program and a configured flag absent from Extra args. A system prompt requires a preset that passes instructions apart from the conversation and doesn't set them in Extra args. Literal commands cannot use them. From `send --session-id`, muxel can never confirm this agent's conversation; `reason` says why.

The host waits 90 seconds for the app to reply. With `host_unavailable` and
`reason: expired_before_start`, that request did nothing and cannot run later.
Check the target before trying again. `poll_expired_before_start` applies only
to a `new-status` poll. Query the same creation ID and never repeat `new` on
the strength of a failed poll.

With `reason: reply_timeout` the app took the request and may still carry it out.
`reply_disconnected` means the app's reply channel closed. A client-side
`transport_error`, including a shorter local timeout, also leaves the result
unknown, even when `pasted` is absent. An older host may give only an error
message. Check `status`, `show`
or `screen` before typing anything again. After a paste, pane closure, restart
or a writer failure can also withhold Enter and return an error without a code.

## How to work

1. Run `panes` to find the agent. Use one whose status is `idle` or `done`.
2. `send` the prompt, then `wait` on the same agent. `wait` returns when the turn
   ends and includes the reply, so you don't need to poll.
3. If `wait` comes back `blocked`, read `question`. Permission prompts (run a
   command, edit a file, fetch a URL) are the user's decision: approve only what
   the user has told you to approve; otherwise tell the user what the agent is
   asking and let them choose. Answer with `answer AGENT N`, then `wait` again.
   If it's still blocked afterwards, check `screen` and use `keys` (often
   `enter`) to confirm.
4. If the reply ends with a question for the user (status `done`, no `question`),
   pass it on to the user, or answer it with `send` if you've been told how.
5. If `wait` times out, the agent is still working: `wait` again, or report
   progress to the user.

## Rules

- One prompt at a time per agent. Never `send` to an agent that is `working` or
  `blocked`.
- Never re-send prompt text after a pasted or uncertain receipt. Follow the
  read-only `next` command to inspect the current screen. `pending_in_composer`
  describes an observed draft; it does not guard or authorize a later Enter.
  `not_delivered` means nothing was typed; resolve its refusal before
  sending the task. Never repeat `new`; use its existing pane. `new --prompt`
  replies once the pane exists, with the task `submitted`, refused, or still
  `prompt_pending` with `status` as `next`; `--wait-delivery` reads until it
  settles, for up to 90 seconds. `--no-wait` replies before approval, with
  `new-status` as `next`. A failed `send` or `new --prompt` has an `outcome`
  too: `not_delivered` only for a coded refusal before any input, otherwise
  `unconfirmed`, as when `new`'s approval poll is lost while the task can
  still arrive. Other commands' failures carry no outcome. `status` and
  `show.agent` include `prompt_delivery`. A folder trust, update or login blocker
  reports `blocked_by` and `screen_excerpt`; leave trust decisions to the user.
- Only type into shell panes (`"is_agent": false`) when the user asks; muxel
  refuses unless the user has also allowed it in its settings.
- To stop an agent mid-turn press `esc` (`keys AGENT esc`). Don't send `ctrl-c`
  to an agent unless asked - twice exits it.
- An agent can be shared with muxel on another computer (a remote project opened
  on both, or one the other attached to). If `send` or `answer` says muxel on
  another computer is using the agent, don't `--force` it: `wait` on the agent
  and try again, or tell the user. Several of you may be driving the same agents.
- Create panes only when asked, using `new` within the user's granted authority.
  This interface can't close or rearrange existing panes; the layout is the user's.
"#;

#[cfg(test)]
mod tests {
    use super::{
        AgentEntry, AgentInfo, AgentState, CliCommand, Command, Error, ErrorCode, PaneNode,
        Request, Response, WaitOutcome, asks_for_a_choice, awaiting_reply, claude_question_keys,
        codex_question_keys, describe_layout, flag_value, key_bytes, option_line, parse_cli,
        pending_question, prompt_from_claude_transcript, question_on, resolve_agent,
        resolve_project, short_id, skill, wait_outcome,
    };
    use crate::{AgentActivity, SplitDirection};
    use uuid::Uuid;

    fn words(s: &[&str]) -> Vec<String> {
        s.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn task_commands_parse() {
        let req = |a: &[&str]| match parse_cli(&words(a)) {
            Ok(CliCommand::Request(c)) => c,
            other => panic!("{a:?}: {other:?}"),
        };
        assert_eq!(req(&["task", "list"]), Command::TaskList);
        assert_eq!(
            req(&["task", "take", "ab12"]),
            Command::TaskTake {
                task: "ab12".into()
            }
        );
        let c = req(&[
            "task",
            "progress",
            "ab12",
            "wrote",
            "the",
            "parser",
            "--percent",
            "40",
        ]);
        assert_eq!(
            c,
            Command::TaskProgress {
                task: "ab12".into(),
                text: "wrote the parser".into(),
                percent: Some(40),
                status: None,
            }
        );
        assert!(c.is_task());
        assert!(!Command::Projects.is_task());
        let c = req(&["task", "progress", "ab12", "--status", "done"]);
        assert!(matches!(c, Command::TaskProgress { status: Some(ref s), .. } if s == "done"));
        // The wire form round-trips.
        let wire = serde_json::to_string(&c).unwrap();
        assert!(wire.contains("\"cmd\":\"task_progress\""), "{wire}");
        assert_eq!(serde_json::from_str::<Command>(&wire).unwrap(), c);
        for bad in [
            &["task"][..],
            &["task", "show"],
            &["task", "progress", "ab12"],
            &["task", "progress", "ab12", "x", "--percent", "101"],
            &["task", "progress", "ab12", "x", "--status", "cancelled"],
            &["task", "take", "ab12", "--percent", "3"],
        ] {
            assert!(parse_cli(&words(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn workflow_commands_parse() {
        let req = |a: &[&str]| match parse_cli(&words(a)) {
            Ok(CliCommand::Request(c)) => c,
            other => panic!("{a:?}: {other:?}"),
        };
        let status = |workflow: &str, runs: Option<usize>| Command::WorkflowStatus {
            workflow: workflow.into(),
            runs,
        };
        assert_eq!(req(&["workflow", "list"]), Command::WorkflowList);
        assert_eq!(req(&["workflow", "status", "ab12"]), status("ab12", None));
        // `show` is another spelling of `status`; --runs may come either side.
        assert_eq!(
            req(&["workflow", "show", "ab12", "--runs", "7"]),
            status("ab12", Some(7))
        );
        assert_eq!(
            req(&["workflow", "status", "--runs", "3", "ab12"]),
            status("ab12", Some(3))
        );
        assert_eq!(
            req(&["workflow", "run", "ab12"]),
            Command::WorkflowRun {
                workflow: "ab12".into()
            }
        );
        assert_eq!(
            req(&["workflow", "stop", "ab12"]),
            Command::WorkflowStop {
                workflow: "ab12".into()
            }
        );
        for (word, enabled) in [("enable", true), ("disable", false)] {
            assert_eq!(
                req(&["workflow", word, "ab12"]),
                Command::WorkflowEnable {
                    workflow: "ab12".into(),
                    enabled
                }
            );
        }
        assert_eq!(
            req(&["workflow", "pause"]),
            Command::WorkflowPause { paused: true }
        );
        assert_eq!(
            req(&["workflow", "resume"]),
            Command::WorkflowPause { paused: false }
        );
        // A name may be several words, joined with single spaces; `project/name`
        // is one word; `--` makes what follows literal.
        assert_eq!(
            req(&["workflow", "run", "Nightly", "test", "fixer"]),
            Command::WorkflowRun {
                workflow: "Nightly test fixer".into()
            }
        );
        assert_eq!(
            req(&["workflow", "status", "muxel/Nightly", "--runs", "1"]),
            status("muxel/Nightly", Some(1))
        );
        assert_eq!(
            req(&["workflow", "run", "--", "--odd", "name"]),
            Command::WorkflowRun {
                workflow: "--odd name".into()
            }
        );
        // --runs takes 1 to 50.
        assert_eq!(
            req(&["workflow", "status", "a", "--runs", "50"]),
            status("a", Some(50))
        );
        for bad in [
            &["workflow", "status", "a", "--runs", "0"][..],
            &["workflow", "status", "a", "--runs", "51"],
            &["workflow", "status", "a", "--runs", "-1"],
            &["workflow", "status", "a", "--runs", "many"],
            &["workflow", "status", "a", "--runs"],
        ] {
            assert!(parse_cli(&words(bad)).is_err(), "{bad:?}");
        }
        // Usage errors: no subcommand, a missing or blank WORKFLOW, extra words,
        // an unknown subcommand or option, and --runs on anything but status.
        for bad in [
            &["workflow"][..],
            &["workflow", "frobnicate"],
            &["workflow", "status"],
            &["workflow", "run"],
            &["workflow", "stop"],
            &["workflow", "enable"],
            &["workflow", "disable"],
            &["workflow", "run", ""],
            &["workflow", "run", "  "],
            &["workflow", "list", "extra"],
            &["workflow", "pause", "now"],
            &["workflow", "resume", "now"],
            &["workflow", "run", "a", "--nope"],
            &["workflow", "run", "a", "--runs", "3"],
            &["workflow", "list", "--runs", "3"],
            &["workflow", "enable", "a", "--runs", "3"],
            &["workflow", "pause", "--runs", "3"],
        ] {
            assert!(parse_cli(&words(bad)).is_err(), "{bad:?}");
        }
        assert!(
            parse_cli(&words(&["workflow", "status"]))
                .unwrap_err()
                .contains("needs a WORKFLOW")
        );
        assert!(
            parse_cli(&words(&["workflow"]))
                .unwrap_err()
                .starts_with("usage: muxel ctl workflow list")
        );

        // The wire form round-trips, and `runs` is left out when absent.
        let every = [
            Command::WorkflowList,
            status("ab12", None),
            status("ab12", Some(7)),
            Command::WorkflowRun {
                workflow: "Nightly test fixer".into(),
            },
            Command::WorkflowStop {
                workflow: "ab12".into(),
            },
            Command::WorkflowEnable {
                workflow: "ab12".into(),
                enabled: true,
            },
            Command::WorkflowEnable {
                workflow: "ab12".into(),
                enabled: false,
            },
            Command::WorkflowPause { paused: true },
            Command::WorkflowPause { paused: false },
        ];
        for command in &every {
            let wire = serde_json::to_string(command).unwrap();
            assert!(wire.contains("\"cmd\":\"workflow_"), "{wire}");
            assert_eq!(&serde_json::from_str::<Command>(&wire).unwrap(), command);
            assert!(command.is_workflow(), "{wire}");
            assert!(!command.is_task(), "{wire}");
            // A host that knows these commands takes them at the base version;
            // one that doesn't can't deserialize them at all.
            assert_eq!(super::request_version(command), super::PROTOCOL_VERSION);
        }
        assert_eq!(super::request_version(&every[0]), 1);
        assert_eq!(
            serde_json::to_string(&every[1]).unwrap(),
            r#"{"cmd":"workflow_status","workflow":"ab12"}"#
        );
        assert_eq!(
            serde_json::to_string(&every[2]).unwrap(),
            r#"{"cmd":"workflow_status","workflow":"ab12","runs":7}"#
        );
        assert_eq!(
            serde_json::to_string(&every[7]).unwrap(),
            r#"{"cmd":"workflow_pause","paused":true}"#
        );
        assert_eq!(
            serde_json::from_str::<Command>(r#"{"cmd":"workflow_status","workflow":"x"}"#).unwrap(),
            status("x", None)
        );
        // A flag with no value is not guessed at.
        for wire in [
            r#"{"cmd":"workflow_enable","workflow":"x"}"#,
            r#"{"cmd":"workflow_pause"}"#,
            r#"{"cmd":"workflow_run"}"#,
        ] {
            assert!(serde_json::from_str::<Command>(wire).is_err(), "{wire}");
        }
        for other in [
            Command::Projects,
            Command::TaskList,
            Command::Status { agent: None },
        ] {
            assert!(!other.is_workflow(), "{other:?}");
        }
    }

    #[test]
    fn ctl_theme_is_discoverable_and_uses_the_advertised_protocol() {
        assert!(super::USAGE.contains("theme"));
        let help = super::command_help("theme").unwrap();
        assert!(help.contains("--file") && help.contains("--clear"));
        let CliCommand::Request(show) = parse_cli(&words(&["theme"])).unwrap() else {
            panic!("expected a request")
        };
        assert_eq!(super::request_version(&show), 16);
        assert!(
            super::capabilities()["operations"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!({"name":"theme","version":16}))
        );
        for args in [&["theme", "--file"][..], &["theme", "--clear", "other"]] {
            assert!(parse_cli(&words(args)).is_err());
        }
    }

    #[test]
    fn workflow_help_is_listed() {
        assert!(super::command_help("workflow").is_some());
        assert_eq!(
            parse_cli(&words(&["help", "workflow"])),
            Ok(CliCommand::Help(Some("workflow".into())))
        );
        let refused = parse_cli(&words(&["workflow", "run", "--help"])).unwrap_err();
        assert!(refused.contains("workflow was not run"), "{refused}");
        let suggested = parse_cli(&words(&["workflo"])).unwrap_err();
        assert!(
            suggested.contains("did you mean `workflow`?"),
            "{suggested}"
        );
        assert!(super::USAGE.contains("workflow list"));
        assert!(
            super::USAGE
                .contains("WORKFLOW is an id from \"workflow list\", a name, or project/name.")
        );
        let text = skill("/usr/bin/muxel");
        assert!(text.contains("`muxel ctl workflow status WORKFLOW [--runs N]`"));
        assert!(text.contains("`run`, `enable` and `resume` need"));
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn claim_matches(pattern: &str, value: &str) -> bool {
        match pattern.split_once('*') {
            None => pattern == value,
            Some((head, tail)) => {
                value.starts_with(head)
                    && (head.len()..=value.len()).any(|at| claim_matches(tail, &value[at..]))
            }
        }
    }

    #[test]
    fn same_process_claims_in_the_same_millisecond_have_distinct_identity() {
        let first = super::Claim {
            owner: "same-process".into(),
            host: "desk".into(),
            at: 1234,
            grace_ms: 30_000,
            nonce: Some(id(1)),
        };
        let second = super::Claim {
            nonce: Some(id(2)),
            ..first.clone()
        };
        assert!(first.same_turn(&super::Claim::decode(&first.encode()).unwrap()));
        assert!(!first.same_turn(&second));
        let pattern = super::Claim::pattern(&first.owner, first.nonce.unwrap());
        assert!(claim_matches(&pattern, &first.encode()));
        assert!(
            !claim_matches(&pattern, &second.encode()),
            "cleanup must preserve a newer same-ms claim"
        );
        let legacy = super::Claim {
            nonce: None,
            ..first.clone()
        };
        assert!(!claim_matches(&pattern, &legacy.encode()));
        assert_eq!(super::Claim::decode(&legacy.encode()), Some(legacy));
    }

    #[test]
    fn claim_pattern_matches_a_later_version_claim_with_extra_fields() {
        let claim = super::Claim {
            owner: "later".into(),
            host: "desk".into(),
            at: 1234,
            grace_ms: 30_000,
            nonce: Some(id(3)),
        };
        let later = format!("{}|field-from-a-later-muxel", claim.encode_tmux_command());
        let decoded = super::Claim::decode(&later).unwrap();
        assert!(decoded.same_turn(&claim));
        let pattern = decoded.compare_pattern().unwrap();
        assert_eq!(pattern, super::Claim::pattern("later", id(3)));
        assert!(pattern.ends_with(&format!("{}*", id(3))), "{pattern}");
        assert!(claim_matches(&pattern, &later));
        assert!(claim_matches(&pattern, &claim.encode_tmux_command()));
        let other = super::Claim {
            nonce: Some(id(4)),
            ..claim
        };
        assert!(!claim_matches(&pattern, &other.encode_tmux_command()));
    }

    #[test]
    fn claims_from_before_the_nonce_field_still_deserialize() {
        let legacy: super::Claim =
            serde_json::from_str(r#"{"owner":"old","host":"desk","at":1,"grace_ms":30000}"#)
                .unwrap();
        assert_eq!(legacy.nonce, None);
        assert_eq!(super::Claim::decode("v1|old|desk|1|30000"), Some(legacy));
    }

    #[test]
    fn requests_round_trip_as_tagged_json() {
        let req = Request {
            version: 1,
            token: "t".into(),
            caller_instance_id: None,
            task_launch_token: None,
            command: Command::Show {
                agent: "claude".into(),
                full: true,
            },
        };
        let line = serde_json::to_string(&req).unwrap();
        assert!(line.contains(r#""cmd":"show""#), "{line}");
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), req);
        let unit: Request =
            serde_json::from_str(r#"{"version":1,"token":"t","command":{"cmd":"projects"}}"#)
                .unwrap();
        assert_eq!(unit.command, Command::Projects);
        assert_eq!(unit.caller_instance_id, None);
        assert_eq!(unit.task_launch_token, None);
        let defaults: Request = serde_json::from_str(
            r#"{"version":1,"token":"t","command":{"cmd":"send","agent":"a","text":"hi"}}"#,
        )
        .unwrap();
        assert_eq!(
            defaults.command,
            Command::Send {
                agent: "a".into(),
                text: "hi".into(),
                force: false,
                launch_id: None,
                session_id: None,
            }
        );
        // No guard: older requests retain their original shape.
        let line = serde_json::to_string(&defaults).unwrap();
        assert!(!line.contains("launch_id"), "{line}");
        assert!(!line.contains("session_id"), "{line}");
        assert!(!line.contains("caller_instance_id"), "{line}");
        assert!(!line.contains("task_launch_token"), "{line}");
        let caller = Request {
            caller_instance_id: Some(id(7)),
            command: Command::Keys {
                agent: "self".into(),
                keys: vec!["esc".into()],
                force: true,
            },
            ..req
        };
        let line = serde_json::to_string(&caller).unwrap();
        assert!(line.contains("caller_instance_id"), "{line}");
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), caller);
    }

    #[test]
    fn open_takes_one_project_and_one_address() {
        let args = words(&["open", "my project", "https://example.test/?a=b#c"]);
        let CliCommand::Request(parsed) = parse_cli(&args).unwrap() else {
            panic!("expected a request");
        };
        assert_eq!(super::request_version(&parsed), 17);
        assert_eq!(
            serde_json::to_value(parsed).unwrap(),
            serde_json::json!({"cmd":"open","project":"my project","url":"https://example.test/?a=b#c"})
        );
        for args in [
            words(&["open", "active"]),
            words(&["open", "active", "https://example.test/", "--focus"]),
            words(&["open", "active", "https://example.test/", "--force"]),
        ] {
            assert!(parse_cli(&args).is_err());
        }
    }

    #[test]
    fn close_names_each_pane_once_and_keeps_force_explicit() {
        for (args, command) in [
            (
                words(&["close", "a", "b", "a", "--force"]),
                serde_json::json!({"cmd":"close","agents":["a","b"],"force":true}),
            ),
            (
                words(&["close", "a"]),
                serde_json::json!({"cmd":"close","agents":["a"]}),
            ),
        ] {
            let CliCommand::Request(parsed) = parse_cli(&args).unwrap() else {
                panic!("expected a request");
            };
            assert_eq!(super::request_version(&parsed), 9);
            assert_eq!(serde_json::to_value(parsed).unwrap(), command);
        }
        for args in [
            words(&["close", "--force"]),
            words(&["close", "a", "--session-id", "s"]),
            words(&["close", "a", "--lines", "2"]),
        ] {
            assert!(parse_cli(&args).is_err());
        }
    }

    #[test]
    fn closing_refusal_round_trips_its_undo_deadline() {
        let deadline = 1_800_000_000_015;
        let error = Error::closing(deadline);
        assert_eq!(error.code, Some(ErrorCode::Closing));
        assert_eq!(error.undo_until, Some(deadline));
        let wire = serde_json::to_value(Response::err(error.clone())).unwrap();
        assert_eq!(wire["code"], "closing");
        assert_eq!(wire["undo_until"], deadline);
        assert_eq!(wire["ok"], false);
        let response: Response = serde_json::from_value(wire).unwrap();
        assert_eq!(response.into_result(), Err(error));
    }

    #[test]
    fn replies_without_undo_deadlines_keep_their_legacy_shape() {
        for wire in [
            r#"{"ok":false,"code":"working","error":"busy"}"#,
            r#"{"ok":false,"error":"no match"}"#,
            r#"{"ok":true,"result":{"sent":true}}"#,
        ] {
            let response: Response = serde_json::from_str(wire).unwrap();
            assert_eq!(response.undo_until, None);
            assert_eq!(
                serde_json::to_value(&response).unwrap(),
                serde_json::from_str::<serde_json::Value>(wire).unwrap()
            );
            if !response.ok {
                assert_eq!(response.into_result().unwrap_err().undo_until, None);
            }
        }
        assert_eq!(Error::new(ErrorCode::Working, "busy").undo_until, None);
        assert_eq!(Error::from("no match").undo_until, None);
    }

    #[test]
    fn unknown_refusal_codes_preserve_the_message_and_undo_deadline() {
        let response: Response = serde_json::from_str(
            r#"{"ok":false,"code":"from_later","error":"keep this message","undo_until":1800000000015}"#,
        )
        .unwrap();
        let error = response.into_result().unwrap_err();
        assert_eq!(error.code, None);
        assert_eq!(error.message, "keep this message");
        assert_eq!(error.undo_until, Some(1_800_000_000_015));
        let reemitted = serde_json::to_value(Response::err(error)).unwrap();
        assert!(reemitted.get("code").is_none());
        assert_eq!(reemitted["undo_until"], 1_800_000_000_015_i64);
    }

    #[test]
    fn a_failure_carries_a_code_when_there_is_something_to_act_on() {
        let line = |reply: &Response| serde_json::to_string(reply).unwrap();
        let working = Response::err(Error::new(ErrorCode::Working, "the agent is working"));
        assert_eq!(
            line(&working),
            r#"{"ok":false,"code":"working","error":"the agent is working"}"#
        );
        // The rest keep the shape they had.
        assert_eq!(
            line(&Response::err("no agent matches 'x'")),
            r#"{"ok":false,"error":"no agent matches 'x'"}"#
        );
        assert_eq!(
            line(&Response::ok(serde_json::json!({ "sent": true }))),
            r#"{"ok":true,"result":{"sent":true}}"#
        );
        let back: Response = serde_json::from_str(&line(&working)).unwrap();
        assert_eq!(
            back.into_result(),
            Err(Error::new(ErrorCode::Working, "the agent is working"))
        );
        // A code this muxel doesn't know (from a newer one) reads as none.
        let newer: Response =
            serde_json::from_str(r#"{"ok":false,"code":"from_later","error":"x"}"#).unwrap();
        assert_eq!(newer.code, None);
        assert_eq!(newer.error.as_deref(), Some("x"));
        let uncertain = Response::err(
            Error::new(ErrorCode::Working, "check screen")
                .with_reason("just_submitted")
                .after_paste(),
        );
        let back: Response = serde_json::from_str(&line(&uncertain)).unwrap();
        assert_eq!(back.reason.as_deref(), Some("just_submitted"));
        assert_eq!(back.pasted, Some(true));
        for (code, word) in [
            (ErrorCode::Working, "working"),
            (ErrorCode::Blocked, "blocked"),
            (ErrorCode::Starting, "starting"),
            (ErrorCode::Closing, "closing"),
            (ErrorCode::Departing, "departing"),
            (ErrorCode::NotRunning, "not_running"),
            (ErrorCode::Exited, "exited"),
            (ErrorCode::ClaimedElsewhere, "claimed_elsewhere"),
            (ErrorCode::DraftPresent, "draft_present"),
            (ErrorCode::LaunchMismatch, "launch_mismatch"),
            (ErrorCode::SessionMismatch, "session_mismatch"),
            (ErrorCode::InputChanged, "input_changed"),
            (ErrorCode::TmuxPaneUnresolved, "tmux_pane_unresolved"),
            (ErrorCode::TmuxPaneInMode, "tmux_pane_in_mode"),
            (ErrorCode::TmuxRefused, "tmux_refused"),
            (ErrorCode::KeysPartlyPressed, "keys_partly_pressed"),
            (ErrorCode::SelfTarget, "self_target"),
            (ErrorCode::HostUnavailable, "host_unavailable"),
            (ErrorCode::StaleEndpoint, "stale_endpoint"),
            (ErrorCode::Busy, "busy"),
            (ErrorCode::UnsupportedRequest, "unsupported_request"),
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), word);
            let response = Response::err(Error::new(code, "refused"));
            let line = serde_json::to_string(&response).unwrap();
            let decoded: Response = serde_json::from_str(&line).unwrap();
            assert_eq!(decoded.into_result(), Err(Error::new(code, "refused")));
        }
    }

    #[test]
    fn guarded_sends_use_a_version_legacy_hosts_reject() {
        assert_eq!(super::request_version(&Command::Projects), 1);
        let mut send = Command::Send {
            agent: "a".into(),
            text: "hi".into(),
            force: false,
            launch_id: None,
            session_id: None,
        };
        assert_eq!(super::request_version(&send), 1);
        if let Command::Send { launch_id, .. } = &mut send {
            *launch_id = Some(id(42));
        }
        assert_eq!(super::request_version(&send), 2);
        // With both guards the later version wins: a host that knows only
        // `launch_id` must not type.
        if let Command::Send { session_id, .. } = &mut send {
            *session_id = Some("conversation".into());
        }
        assert_eq!(super::request_version(&send), 5);
    }

    #[test]
    fn launch_guard_accepts_only_the_expected_terminal() {
        let launch = id(42);
        assert_eq!(super::check_launch_id(None, None), Ok(()));
        assert_eq!(super::check_launch_id(None, Some(launch)), Ok(()));
        assert_eq!(super::check_launch_id(Some(launch), Some(launch)), Ok(()));
        for current in [None, Some(id(43))] {
            let error = super::check_launch_id(Some(launch), current).unwrap_err();
            assert_eq!(error.code, Some(ErrorCode::LaunchMismatch));
        }
    }

    #[test]
    fn a_pinned_send_needs_its_own_conversation_confirmed() {
        let check = |confirmed| super::check_session_id(Some("019b-aa"), confirmed);
        assert_eq!(super::check_session_id(None, None), Ok(()));
        assert_eq!(super::check_session_id(None, Some("019b-bb")), Ok(()));
        assert_eq!(check(Some("019b-aa")), Ok(()));
        assert_eq!(check(Some("019B-AA")), Ok(()));
        for (confirmed, reason) in [
            (Some("019b-bb"), "conversation_changed"),
            (Some("019b-a"), "conversation_changed"),
            (None, "conversation_unconfirmed"),
        ] {
            let error = check(confirmed).unwrap_err();
            assert_eq!(error.code, Some(ErrorCode::SessionMismatch));
            assert_eq!(error.reason.as_deref(), Some(reason));
            assert_eq!(error.pasted, None, "nothing was typed yet");
        }
    }

    #[test]
    fn send_receipt_identifies_the_admitted_launch_and_paste() {
        let receipt = super::pasted_prompt_receipt(id(7), id(42));
        assert_eq!(receipt["agent"], short_id(id(7)));
        assert_eq!(receipt["launch_id"], id(42).to_string());
        assert_eq!(receipt["sent"], true);
        assert_eq!(receipt["pasted"], true);
    }

    #[test]
    fn cli_keeps_the_launch_guard_even_with_force_and_rejects_invalid_ids() {
        let launch = id(42).to_string();
        assert_eq!(
            parse_cli(&words(&[
                "send",
                "a",
                "hi",
                "--force",
                "--launch-id",
                &launch
            ])),
            Ok(CliCommand::Request(Command::Send {
                agent: "a".into(),
                text: "hi".into(),
                force: true,
                launch_id: Some(id(42)),
                session_id: None,
            }))
        );
        assert_eq!(
            parse_cli(&words(&[
                "send",
                "a",
                "--session-id",
                "019b-aa",
                "--launch-id",
                &launch,
                "hi"
            ])),
            Ok(CliCommand::Request(Command::Send {
                agent: "a".into(),
                text: "hi".into(),
                force: false,
                launch_id: Some(id(42)),
                session_id: Some("019b-aa".into()),
            }))
        );
        for args in [
            words(&["send", "a", "hi", "--launch-id"]),
            words(&["send", "a", "hi", "--launch-id", "invalid"]),
            words(&["status", "a", "--launch-id", &launch]),
            words(&["send", "a", "hi", "--session-id"]),
            words(&["send", "a", "hi", "--session-id", ""]),
            words(&["send", "a", "hi", "--session-id", "--force"]),
            words(&["status", "a", "--session-id", "019b-aa"]),
            words(&["send", "a", "hi", "--once", "key"]),
        ] {
            assert!(parse_cli(&args).is_err(), "{args:?}");
        }
        // A literal flag belongs to the prompt and does not set a guard.
        assert_eq!(
            parse_cli(&words(&["send", "a", "--", "--launch-id", "text"])),
            Ok(CliCommand::Request(Command::Send {
                agent: "a".into(),
                text: "--launch-id text".into(),
                force: false,
                launch_id: None,
                session_id: None,
            }))
        );
    }

    #[test]
    fn an_agent_shows_its_launch_and_conversation_only_when_it_has_them() {
        let mut info = AgentInfo {
            id: short_id(id(7)),
            uuid: id(7),
            name: "Claude".into(),
            label: None,
            opened_by: None,
            opened_at: None,
            created_at: None,
            project: "p".into(),
            project_id: "11111111".into(),
            kind: "terminal".into(),
            program: Some("claude".into()),
            preset: "claude".into(),
            model: None,
            is_agent: true,
            status: Some(AgentState::NotRunning),
            blocked_by: None,
            status_since: None,
            last_spoke_at: None,
            is_unread: false,
            launch_id: None,
            session_id: None,
            send: None,
            awaiting_reply: false,
            background: None,
            turn_over: false,
            startup_error: None,
            prompt_delivery: None,
            focused: false,
            pane: Some(1),
            worktree_branch: None,
            cwd: None,
            remote: false,
        };
        let json = serde_json::to_value(&info).unwrap();
        assert!(json.get("launch_id").is_none(), "{json}");
        assert!(json.get("session_id").is_none(), "{json}");
        info.status = Some(AgentState::Idle);
        info.launch_id = Some(id(42));
        info.session_id = Some("019b-aa".into());
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["launch_id"], id(42).to_string());
        assert_eq!(json["session_id"], "019b-aa");
        assert_eq!(serde_json::from_value::<AgentInfo>(json).unwrap(), info);
    }

    #[test]
    fn a_send_check_is_admitted_or_carries_its_refusal() {
        use super::SendCheck;
        let json = |checked: Result<(), Error>| {
            let check = SendCheck::from(checked);
            let json = serde_json::to_value(&check).unwrap();
            assert_eq!(
                serde_json::from_value::<SendCheck>(json.clone()).unwrap(),
                check
            );
            json
        };
        assert_eq!(json(Ok(())), serde_json::json!({"admitted": true}));
        assert_eq!(
            json(Err(Error::new(ErrorCode::Working, "at work"))),
            serde_json::json!({"admitted": false, "code": "working"})
        );
        assert_eq!(
            json(Err(
                Error::new(ErrorCode::DraftPresent, "text").with_reason(super::TYPED_TEXT)
            )),
            serde_json::json!({"admitted": false, "code": "draft_present", "reason": "typed_text"})
        );
        // A newer muxel's code, which this one doesn't know.
        let newer = serde_json::json!({"admitted": false, "code": "newer_code"});
        assert_eq!(
            serde_json::from_value::<SendCheck>(newer).unwrap(),
            SendCheck {
                admitted: false,
                code: None,
                reason: None
            }
        );
    }

    #[test]
    fn launch_id_is_the_terminals_only_while_its_program_runs() {
        let terminal = Some(id(42));
        for state in [
            AgentState::Working,
            AgentState::Idle,
            AgentState::Blocked,
            AgentState::Done,
        ] {
            assert_eq!(
                super::launch_id(Some(state), terminal),
                terminal,
                "{state:?}"
            );
        }
        // Its pane keeps the terminal of a program that exited, or of a session
        // being reconnected: that run is over, so it has no id to report.
        for state in [
            AgentState::Starting,
            AgentState::Exited,
            AgentState::NotRunning,
            AgentState::Failed,
        ] {
            assert_eq!(super::launch_id(Some(state), terminal), None, "{state:?}");
        }
        // Editors and browsers have no status, and no terminal either.
        assert_eq!(super::launch_id(None, terminal), None);
        assert_eq!(super::launch_id(Some(AgentState::Idle), None), None);
    }

    #[test]
    fn skill_explains_every_code() {
        let text = skill("/usr/bin/muxel");
        for code in [
            ErrorCode::Working,
            ErrorCode::Blocked,
            ErrorCode::Starting,
            ErrorCode::Closing,
            ErrorCode::Departing,
            ErrorCode::NotRunning,
            ErrorCode::Exited,
            ErrorCode::ClaimedElsewhere,
            ErrorCode::DraftPresent,
            ErrorCode::LaunchMismatch,
            ErrorCode::SessionMismatch,
            ErrorCode::InputChanged,
            ErrorCode::TmuxPaneUnresolved,
            ErrorCode::KeysPartlyPressed,
            ErrorCode::HostUnavailable,
            ErrorCode::StaleEndpoint,
            ErrorCode::Busy,
        ] {
            let word = serde_json::to_value(code).unwrap();
            let word = format!("`{}`", word.as_str().unwrap());
            assert!(text.contains(&word), "the skill doesn't explain {word}");
        }
        assert!(text.contains("--launch-id ID"));
        assert!(text.contains("--session-id ID"));
        for reason in [super::CONVERSATION_CHANGED, super::CONVERSATION_UNCONFIRMED] {
            assert!(text.contains(&format!("`{reason}`")), "{reason}");
        }
        assert!(text.contains("\"pasted\": true"));
        assert!(!text.contains("--once"));
        assert!(text.contains("launch_id"));
    }

    #[test]
    fn ctl_label_parses_optional_single_line_text() {
        let parse = |args: &[&str]| match parse_cli(&words(args))? {
            CliCommand::Request(command) => Ok(command),
            _ => Err(String::from("expected a label request")),
        };
        let limit = "界".repeat(100);
        for (input, expected) in [
            (vec!["label", "pane"], ""),
            (vec!["label", "pane", ""], ""),
            (vec!["label", "pane", "  Page review  "], "Page review"),
            (vec!["label", "pane", "active build.v2"], "active build.v2"),
            (vec!["label", "pane", "code-review"], "code-review"),
            (vec!["label", "pane", &limit], limit.as_str()),
        ] {
            let command = parse(&input).unwrap();
            assert_eq!(super::request_version(&command), 14);
            assert_eq!(
                serde_json::to_value(command).unwrap(),
                serde_json::json!({"cmd":"label", "agent":"pane", "text":expected})
            );
        }
        for args in [
            vec!["label"],
            vec!["label", "pane", "first", "second"],
            vec!["label", "pane", "--force"],
            vec!["label", "pane", "--", "--force"],
            vec!["label", "pane", "--", "-h"],
            vec!["label", "pane", " -review "],
            vec!["label", "pane", "active"],
            vec!["label", "pane", " focused "],
            vec!["label", "pane", "."],
            vec!["label", "pane", "repo/review"],
            vec!["label", "pane", "/review"],
            vec!["label", "pane", "review/"],
            vec!["label", "pane", "ends in newline\n"],
            vec!["label", "pane", "\t"],
            vec!["label", "pane", "line\u{2028}break"],
            vec!["label", "pane", "bad\x1b"],
            vec!["label", "pane", "ab\u{202e}cd"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
        assert!(parse(&["label", "pane", &"界".repeat(101)]).is_err());
    }

    #[test]
    fn saved_labels_cannot_redirect_pane_addresses() {
        let original = id(0x1a2b3c4d_0000_0000_0000_000000000001);
        let other = id(0x56780000_0000_0000_0000_000000000003);
        for address in ["pane1a2b3c4d", "1a2b3c4d", "pane1A2B-3C4D"] {
            let agents = [
                AgentEntry {
                    id: original,
                    name: "Builder",
                    label: None,
                    project: "repo",
                },
                AgentEntry {
                    id: other,
                    name: "Other",
                    label: Some(address),
                    project: "repo",
                },
            ];
            assert_eq!(resolve_agent(address, &agents, None), Ok(original));
            assert!(resolve_agent(address, &agents[1..], None).is_err());
            assert!(resolve_agent(&format!("repo/{address}"), &agents, None).is_err());
        }
    }

    #[test]
    fn project_names_keep_their_target_when_a_matching_id_arrives() {
        let named = id(0x56780000_0000_0000_0000_000000000001);
        let newcomer = id(0x12340000_0000_0000_0000_000000000002);
        let sibling = id(0x1234ffff_0000_0000_0000_000000000003);
        for name in ["1234", "pane1234"] {
            let agents = [
                AgentEntry {
                    id: named,
                    name,
                    label: None,
                    project: "repo",
                },
                AgentEntry {
                    id: newcomer,
                    name: "Builder",
                    label: None,
                    project: "repo",
                },
                AgentEntry {
                    id: sibling,
                    name: "Tester",
                    label: None,
                    project: "repo",
                },
            ];
            let query = format!("repo/{name}");
            for count in 1..=agents.len() {
                assert_eq!(resolve_agent(&query, &agents[..count], None), Ok(named));
            }
            assert!(resolve_agent(&query, &agents[1..2], None).is_err());
        }
    }

    #[test]
    fn a_label_cannot_choose_between_two_real_names_or_steal_one() {
        let mut agents = [
            AgentEntry {
                id: id(1),
                name: "Review",
                label: Some("review"),
                project: "repo",
            },
            AgentEntry {
                id: id(2),
                name: "Other",
                label: Some("Review"),
                project: "repo",
            },
        ];
        assert_eq!(resolve_agent("review", &agents[..1], None), Ok(id(1)));
        assert!(resolve_agent("repo/review", &agents, None).is_err());
        agents[1].name = "Review";
        assert!(resolve_agent("review", &agents, None).is_err());
    }

    #[test]
    fn pane_labels_refuse_id_addresses_even_before_a_matching_pane_exists() {
        for address in [
            "1a2b",
            " pane1A2b ",
            "pane1a-2b",
            "repo/1a2b",
            "repo/pane1A2b",
            "1a2b3c4d-0000-0000-0000-000000000001",
        ] {
            assert!(super::pane_label(address).is_err(), "{address}");
        }
        for ordinary in ["pane", "panebench", "1ab", "release 1234"] {
            assert_eq!(super::pane_label(ordinary).unwrap(), ordinary);
        }
    }

    #[test]
    fn agents_resolve_by_id_name_project_and_focus() {
        let a = id(0x1a2b3c4d_0000_0000_0000_000000000001);
        let b = id(0x9f000000_0000_0000_0000_000000000002);
        let c = id(0x9f001111_0000_0000_0000_000000000003);
        let agents = [
            AgentEntry {
                id: a,
                name: "✳ Claude",
                label: Some("build team"),
                project: "muxel",
            },
            AgentEntry {
                id: b,
                name: "Codex",
                label: Some("builder"),
                project: "muxel",
            },
            AgentEntry {
                id: c,
                name: "Codex",
                label: Some("Codex"),
                project: "Other Repo",
            },
        ];
        assert_eq!(resolve_agent("build team", &agents, None), Ok(a));
        assert_eq!(resolve_agent("muxel/builder", &agents, None), Ok(b));
        assert_eq!(resolve_agent("1a2b3c4d", &agents, None), Ok(a));
        assert_eq!(resolve_agent("1A2B", &agents, None), Ok(a));
        assert_eq!(resolve_agent(&a.to_string(), &agents, None), Ok(a));
        assert_eq!(resolve_agent("claude", &agents, None), Ok(a));
        assert_eq!(resolve_agent("other repo/codex", &agents, None), Ok(c));
        assert_eq!(resolve_agent("focused", &agents, Some(b)), Ok(b));
        assert!(resolve_agent("focused", &agents, None).is_err());
        let err = resolve_agent("codex", &agents, None).unwrap_err();
        assert_eq!(err.code, Some(ErrorCode::AmbiguousAgent));
        assert!(
            err.message.contains("9f000000") && err.message.contains("9f001111"),
            "{err}"
        );
        // A shared id prefix is ambiguous rather than silently picking one.
        assert!(resolve_agent("9f00", &agents, None).is_err());
        assert_eq!(resolve_agent("9f000", &agents, None), Ok(b));
        assert!(resolve_agent("gemini", &agents, None).is_err());
    }

    #[test]
    fn ctl_ergonomics_accepts_pane_ids_without_changing_name_or_ambiguity_rules() {
        let a = id(0x1a2b3c4d_0000_0000_0000_000000000001);
        let b = id(0x1a2bffff_0000_0000_0000_000000000002);
        let agents = [
            AgentEntry {
                id: a,
                name: "panebench",
                label: None,
                project: "sample",
            },
            AgentEntry {
                id: b,
                name: "other",
                label: None,
                project: "sample",
            },
        ];
        assert_eq!(resolve_agent("pane1a2b3c4d", &agents, None), Ok(a));
        assert_eq!(resolve_agent(&format!("pane{a}"), &agents, None), Ok(a));
        assert!(
            resolve_agent("pane1a2b", &agents, None)
                .unwrap_err()
                .message
                .contains("more than one")
        );
        assert_eq!(resolve_agent("panebench", &agents, None), Ok(a));
        for query in ["pane----", "pane1-a2", "----", "1a2-"] {
            assert!(resolve_agent(query, &agents[..1], None).is_err(), "{query}");
        }
        assert_eq!(resolve_agent("pane1a-2b", &agents[..1], None), Ok(a));
    }

    #[test]
    fn a_name_spelled_like_a_pane_id_resolves_to_its_own_agent() {
        let named = id(0x0000aaaa_0000_0000_0000_000000000001);
        let other = id(0x12340000_0000_0000_0000_000000000002);
        let agents = [
            AgentEntry {
                id: named,
                name: "pane1234",
                label: None,
                project: "sample",
            },
            AgentEntry {
                id: other,
                name: "other",
                label: None,
                project: "sample",
            },
        ];
        assert_eq!(resolve_agent("pane1234", &agents, None), Ok(named));
        assert_eq!(resolve_agent("pane12340000", &agents, None), Ok(other));
    }

    #[test]
    fn projects_resolve_by_id_name_or_active() {
        let p = id(0xabcd0000_0000_0000_0000_000000000001);
        let projects = [(p, "My App")];
        assert_eq!(resolve_project("abcd", &projects, None), Ok(p));
        assert_eq!(resolve_project("my app", &projects, None), Ok(p));
        assert_eq!(resolve_project("active", &projects, Some(p)), Ok(p));
        assert!(resolve_project("nope", &projects, None).is_err());
    }

    #[test]
    fn layout_numbers_panes_in_tree_order() {
        let (a, b, c) = (id(1), id(2), id(3));
        let mut right = PaneNode::leaf(b);
        if let PaneNode::Leaf(leaf) = &mut right {
            leaf.tabs.push(c);
            leaf.active = 1;
        }
        let tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![PaneNode::leaf(a), right],
        };
        let (value, panes) = describe_layout(&tree);
        assert_eq!(panes[&a], 1);
        assert_eq!(panes[&b], 2);
        assert_eq!(panes[&c], 2);
        assert_eq!(value["split"], "side_by_side");
        assert_eq!(value["children"][1]["active_tab"], short_id(c));
    }

    #[test]
    fn model_comes_from_either_flag_form() {
        let args = words(&["--model", "opus", "--x"]);
        assert_eq!(flag_value(&args, "--model"), Some("opus".into()));
        let args = words(&["--model=sonnet"]);
        assert_eq!(flag_value(&args, "--model"), Some("sonnet".into()));
        assert_eq!(flag_value(&args, ""), None);
        assert_eq!(flag_value(&words(&["--models", "x"]), "--model"), None);
    }

    #[test]
    fn keys_map_to_terminal_bytes() {
        assert_eq!(key_bytes("enter", false), Some(b"\r".to_vec()));
        assert_eq!(key_bytes("ESC", false), Some(b"\x1b".to_vec()));
        assert_eq!(key_bytes("up", false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes("up", true), Some(b"\x1bOA".to_vec()));
        assert_eq!(key_bytes("shift-tab", false), Some(b"\x1b[Z".to_vec()));
        assert_eq!(key_bytes("ctrl-c", false), Some(vec![3]));
        assert_eq!(key_bytes("1", false), Some(b"1".to_vec()));
        assert_eq!(key_bytes("é", false), Some("é".as_bytes().to_vec()));
        assert_eq!(key_bytes("ctrl-shift", false), None);
        assert_eq!(key_bytes("hello", false), None);
    }

    #[test]
    fn claude_permission_prompt_parses_into_question_and_options() {
        let screen = "\
⏺ I'll clean the build directory.

────────────────────────────────────────────────────────────
 Bash command

   rm -rf build/
   Remove old build output

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for rm commands in
      /Users/me/proj
   3. No, and tell Claude what to do differently (esc)

";
        let q = pending_question(screen).unwrap();
        assert_eq!(q.options.len(), 3);
        assert_eq!(q.options[0].key, "1");
        assert_eq!(q.options[0].label, "Yes");
        assert!(q.options[0].selected);
        assert!(!q.options[1].selected);
        assert!(q.options[2].label.starts_with("No, and tell Claude"));
        assert!(q.text.starts_with("Bash command"), "{}", q.text);
        assert!(q.text.contains("rm -rf build/"));
        assert!(q.text.ends_with("Do you want to proceed?"));
        assert!(!q.text.contains("clean the build"));
    }

    #[test]
    fn boxed_prompt_loses_its_frame() {
        let screen = "\
╭──────────────────────────────╮
│ Allow command?               │
│                              │
│ › 1. Yes (y)                 │
│   2. No (esc)                │
╰──────────────────────────────╯";
        let q = pending_question(screen).unwrap();
        assert_eq!(q.text, "Allow command?");
        assert_eq!(q.options.len(), 2);
        assert_eq!(q.options[1].label, "No (esc)");
        assert!(q.options[0].selected);
    }

    /// Grok 1.0.70's ask_user_question card, as muxel-terminal's
    /// provider-state-screens fixture records it. The free-text row (`z`)
    /// isn't a numbered option. Grok 1.0.77 draws the same rows, and pressing
    /// `1` answers Alpha.
    #[test]
    fn grok_question_rows_are_numbered_options() {
        let screen = "\
   ♦ Waiting on answers for Which option do you want?                                               9.2s ↓13.7k [stop]

  │
  │  Which option do you want?
  │
  │
  │  1 (○) Alpha (Recommended)  Choose Alpha.                                                                        █
  │  2 (○) Beta                 Choose Beta.                                                                         █
  │  z (○) Type your answer here
  │
  │  ↑/↓ navigate · y copy                                                                            Enter:submit
  │

  Tab:next answer  │  Esc:scrollback  │  Shift+x:dismiss
";
        let q = pending_question(screen).unwrap();
        assert_eq!(q.text, "Which option do you want?");
        assert_eq!(
            q.options
                .iter()
                .map(|o| (
                    o.key.as_str(),
                    o.label.as_str(),
                    o.description.as_deref(),
                    o.selected
                ))
                .collect::<Vec<_>>(),
            [
                ("1", "Alpha (Recommended)", Some("Choose Alpha."), false),
                ("2", "Beta", Some("Choose Beta."), false),
            ]
        );
        // Padding after the marker, which no captured row has, is not the
        // gap before a description.
        for (row, description) in [
            ("  │  1 (○)   Alpha", None),
            (
                "  │  1 (○)   Alpha   Choose Alpha.  █",
                Some("Choose Alpha."),
            ),
        ] {
            let option = option_line(row).expect("a padded row is still an option");
            assert_eq!(
                (option.key.as_str(), option.label.as_str()),
                ("1", "Alpha"),
                "{row:?}"
            );
            assert_eq!(option.description.as_deref(), description, "{row:?}");
        }
    }

    /// Codex 0.164.0's question overlay sets each option's description in a
    /// column beside its label. The rows are as Codex drew them.
    #[test]
    fn a_codex_options_description_is_not_its_label() {
        let screen = "  Question 1/1 (1 unanswered)\n  Would you like to choose Alpha or Beta?\n\n  \
                      › 1. Alpha (Recommended)  Choose Alpha for this request.\n    2. Beta                 \
                      Choose Beta for this request.\n    3. None of the above    Optionally, add details \
                      in notes (tab)\n\n  tab to add notes · enter to submit answer · esc to interrupt\n";
        let q = pending_question(screen).unwrap();
        let options: Vec<(&str, &str, Option<&str>, bool)> = q
            .options
            .iter()
            .map(|o| {
                let description = o.description.as_deref();
                (o.key.as_str(), o.label.as_str(), description, o.selected)
            })
            .collect();
        assert_eq!(
            options,
            [
                (
                    "1",
                    "Alpha (Recommended)",
                    Some("Choose Alpha for this request."),
                    true
                ),
                ("2", "Beta", Some("Choose Beta for this request."), false),
                (
                    "3",
                    "None of the above",
                    Some("Optionally, add details in notes (tab)"),
                    false
                ),
            ]
        );
        assert_eq!(
            q.text,
            "Question 1/1 (1 unanswered)\nWould you like to choose Alpha or Beta?"
        );
        // A label with no column beside it has no description, and `show` says
        // nothing about one.
        let claude = pending_question(" Continue?\n ❯ 1. Yes\n   2. No").unwrap();
        assert_eq!(claude.options[0].description, None);
        let shown = serde_json::to_value(&claude.options[0]).unwrap();
        assert_eq!(
            shown,
            serde_json::json!({"key": "1", "label": "Yes", "selected": true})
        );
    }

    /// Claude's and Codex's.
    const QUESTION_KEYS: [fn(&str) -> bool; 2] = [claude_question_keys, codex_question_keys];

    /// Claude's form, wrapped by hand as a pane of 30 columns would.
    const NARROW_CARD: &str = " Do you want to create\n note.txt?\n   1. Yes\n ❯ 2. Yes, and allow\n      Claude to edit its own\n      settings for this\n      session (shift+tab)\n   3. No\n\n Esc to cancel · Tab to\n amend\n";

    /// The cards as Claude 2.1.322 and Codex 0.164.0 drew them.
    #[test]
    fn a_card_that_waits_for_a_choice_is_told_from_a_list() {
        const BAR: &str = "[work] 0:claude*                 \"host\" 07:29 25-Dec-26";
        let [claude, codex] = QUESTION_KEYS;
        for card in [
            " Do you want to create note.txt?\n ❯ 1. Yes\n   2. Yes, and switch to accept edits\n   \
             3. No\n\n Esc to cancel · Tab to amend\n",
            "Which one?\n\n  1. Alpha\n     Do Alpha.\n❯ 2. Beta\n     Do Beta.\n  3. Type \
             something.\n────────\n  4. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc \
             to cancel\n",
            // Several questions at once.
            "Which one?\n\n❯ 1. Alpha\n  2. Beta\n\nEnter to select · Tab/Arrow keys to navigate · \
             Esc to cancel\n",
            // As 2.1.358 has them: the keys in another order, and one more.
            " Do you want to create hello.txt?\n   1. Yes\n ❯ 2. Yes, and switch to accept edits\n   \
             3. No\n\n ctrl+x r to report unwanted prompt · esc to cancel\n",
            " Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n tab to amend · ctrl+x r to report \
             unwanted prompt · esc to cancel\n",
            "  Tea or coffee?\n    1. Tea\n       Tea\n  ❯ 2. Coffee\n       Coffee\n    3. Type \
             something else\n\n  ↑/↓ to navigate · enter to select · esc to cancel\n",
            "  Tea or coffee?\n  ❯ 1. Tea\n       Tea\n    2. Coffee\n       Coffee\n\n  ↑/↓ to \
             navigate · ←/→ to switch · enter to select · esc to cancel\n",
            // In a narrow pane.
            "  Tea or coffee?\n    1. Tea\n  ❯ 2. Coffee\n    3. Type something else\n\n  enter to \
             select · esc to cancel\n",
            // Several to tick, and what sends them.
            "  Which toppings?\n    1. [✔] Cheese\n         A lot.\n  ❯ 2. [ ] Olives\n         \
             Black.\n    3. [ ] Type something else\n       Submit\n\n  ↑/↓ to navigate · space to \
             toggle · esc to cancel\n",
            "  Which toppings?\n    1. [ ] Cheese\n  ❯ 2. [ ] Olives\n       Next\n\n  ↑/↓ to \
             navigate · ←/→ to switch · space to toggle · esc to cancel\n",
            "  Which toppings?\n    1. [ ] Cheese\n  ❯ 2. [ ] Olives\n       Next\n\n  space to \
             toggle · esc to cancel\n",
            // In words, typed there.
            "  Tea or coffee?\n    1. Tea\n    2. Coffee\n  ❯ 3. Type something else\n\n  enter to \
             submit · ctrl+g to edit in Vim ·\n  esc to cancel\n",
            "  Which toppings?\n    1. [✔] Cheese\n  ❯ 2. [✔] cocoa\n       Submit\n\n  enter to \
             confirm · ctrl+g to edit in Vim ·\n  esc to cancel\n",
            // A plan, whose last choice says more, and whose keys wrap.
            "   Would you like to proceed?\n\n     1. Yes, and use auto mode\n   ❯ 2. Yes, manually \
             approve edits\n     3. Tell Claude what to change\n        shift+tab to approve with \
             this\n        feedback\n\n   ctrl+g to edit in Vim · …-plan.md ·\n   esc to cancel\n",
            "  Run it?\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently \
             (esc)\n\n  Press enter to confirm or esc to cancel\n",
            "  Which one?\n\n  › 1. Alpha  Do Alpha.\n    2. Beta   Do Beta.\n\n  tab to add notes | \
             enter to submit answer | esc to interrupt\n",
            // Too small a pane for all the choices, and for the keys on one row.
            "  Which one?\n\n    2. Beta\n  › 3. Gamma\n\n  option 3/5 | tab to add notes\n  enter to \
             submit all\n  ←/→ to navigate questions\n  esc to interrupt\n",
            // The last choice wraps, and the keys do.
            "  Run it?\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex\n     what to do\n     \
             differently (esc)\n\n  Press enter to\n  confirm or esc to\n  cancel\n",
        ] {
            let keys = if card.contains('›') { codex } else { claude };
            for (below, own) in [("", true), ("", false), (BAR, false)] {
                for blank in ["", "\n"] {
                    let screen = format!("{card}{blank}{below}");
                    assert!(asks_for_a_choice(&screen, own, keys), "{own}: {screen}");
                }
            }
            // Nothing else is on the agent's own screen, so that's its text.
            let more = format!("{card}\n{BAR}");
            assert!(!asks_for_a_choice(&more, true, keys), "{more}");
            let more = format!("{card}\n{BAR}\n{BAR}");
            assert!(!asks_for_a_choice(&more, false, keys), "{more}");
            let more = format!("{card}\nDone.\n\n{BAR}");
            assert!(!asks_for_a_choice(&more, false, keys), "{more}");
        }
        assert!(asks_for_a_choice(NARROW_CARD, true, claude));
        assert!(!asks_for_a_choice(NARROW_CARD, false, claude));
        for text in [
            "● Next:\n  1. Build\n  2. Test\n\nPress Esc to leave.\n",
            "❯ 1. Build\n  2. Test\n\n● Both are done, as described.\n",
            "> 1. Build it\n\n✦ Done. The description is in README.md.\n",
            "● Done.\n\n  esc to interrupt\n",
            // `/model` in 2.1.358, and a list with half of a request's keys.
            "    4.  Sonnet      For simpler tasks\n  ❯ 5.  Haiku ✔     For quick answers\n\n  ↑/↓ to \
             navigate · s to use this session only · enter to save · esc to cancel\n",
            "❯ 1. Build\n  2. Test\n\n  tab to amend\n",
            // Codex after one Esc: what you sent, and no prompt until the next key.
            "› 1. Explain the failure\n\n• The file was missing.\n\n  esc again to edit previous \
             message\n",
            "› 1. Explain the failure\n  2. Fix it\n\n• Done.\n\n  esc again to edit previous \
             message\n",
            "› 1. Which key is it?\n\n• Press enter to confirm.\n",
            // Both the choices and the key, and neither is a card's.
            "› 1. Which key confirms?\n  2. Which key cancels?\n\n• Press Enter to confirm, Esc to \
             cancel.\n\n  esc again to edit previous message\n",
            "› 1. Which key confirms?\n  2. Which key cancels?\n\n• Press Enter to confirm.\n",
            "› 1. Which key confirms?\n  2. Which key cancels?\n\n• These:\n\n  Press Enter to \
             confirm.\n",
            "› 1. Which key confirms?\n  2. Which key cancels?\n\n  Press Enter to confirm.\n\n  \
             esc again to edit previous message\n",
            "",
        ] {
            for (own, keys) in [
                (true, claude),
                (false, claude),
                (true, codex),
                (false, codex),
            ] {
                assert!(!asks_for_a_choice(text, own, keys), "{own}: {text}");
            }
        }
    }

    #[test]
    fn a_menu_that_somebody_opened_is_no_question() {
        for keys in [
            // `/model` in Claude Code 2.1.322.
            "Enter to set as default · s to use this session only · Esc to cancel",
            // Codex 0.164.0, `standard_popup_hint_line` and `picker_hint_line_for_keymap` in
            // codex-rs/tui/src/bottom_pane/popup_consts.rs.
            "Press enter to confirm or esc to go back",
            "enter select · esc back",
            // Words that muxel doesn't know.
            "Enter to open · Esc to cancel",
            "Space to toggle · Enter to save · Esc to cancel",
            "Press enter to confirm or esc to close",
            // A file that somebody edits, and no plan.
            "ctrl+g to edit in Vim · esc to cancel",
        ] {
            for cursor in ['❯', '›'] {
                let menu =
                    format!("  Select a model\n\n  1. Alpha\n{cursor} 2. Beta\n\n  {keys}\n");
                for own in [true, false] {
                    for known in QUESTION_KEYS {
                        assert!(!asks_for_a_choice(&menu, own, known), "{own}: {menu}");
                    }
                }
            }
        }
    }

    /// Codex marks a prompt as it marks a choice, and just after its start nothing is drawn below
    /// one. So a list that somebody writes there looks like a card, up to its last line. In Claude
    /// that goes for a prompt that muxel doesn't tell from the rest of the screen.
    #[test]
    fn a_draft_that_names_a_key_is_no_question() {
        for last in [
            "Use Enter to submit the form.",
            "Keyboard shortcuts │ Enter to submit",
            "Press Enter to confirm or Esc to cancel the upload.",
            "Press Enter to confirm, Esc to cancel",
            "Enter to submit answer",
            // Only a question of Codex's says which choice it is, and in numbers.
            "Option label: Press Enter to confirm or Esc to cancel",
            "Option 2/5 Press Enter to confirm or Esc to cancel",
            "Option label: Tab to add notes | Enter to submit answer | Esc to interrupt",
            "Option 0/5 | Tab to add notes | Enter to submit answer | Esc to interrupt",
            "Esc to cancel the upload",
        ] {
            let draft = format!("› 1. Add a name field.\n  2. Add a button.\n  {last}\n");
            for own in [true, false] {
                for keys in QUESTION_KEYS {
                    assert!(!asks_for_a_choice(&draft, own, keys), "{own}: {draft}");
                }
            }
        }
    }

    #[test]
    fn a_choice_that_wraps_over_many_rows_keeps_the_ones_above() {
        let question = question_on(NARROW_CARD, true).unwrap();
        let options: Vec<_> = question
            .options
            .iter()
            .map(|o| (o.key.as_str(), o.label.as_str(), o.selected))
            .collect();
        assert_eq!(
            options,
            [
                ("1", "Yes", false),
                ("2", "Yes, and allow", true),
                ("3", "No", false)
            ]
        );
        assert_eq!(question.text, "Do you want to create\nnote.txt?");
        // Where a split can be beside it, no choice is read past a second row.
        let question = pending_question(NARROW_CARD).unwrap();
        assert!(question.options.iter().all(|o| o.key == "3"));
    }

    #[test]
    fn prompt_without_numbered_options_is_the_screen_tail() {
        let screen = "working on it\n\nOverwrite config.toml? (y/n)\n";
        let q = pending_question(screen).unwrap();
        assert!(q.options.is_empty());
        assert!(q.text.ends_with("Overwrite config.toml? (y/n)"));
        assert_eq!(pending_question("\n  \n"), None);
        // A screen that ends in a rule (a composer's frame) holds no question.
        assert_eq!(pending_question("⏺ Done.\n────────\n"), None);
    }

    /// Claude's AskUserQuestion card, as Claude Code 2.1.310 drew it (2.1.322
    /// draws the same rows), puts a rule between its choices and `Chat about
    /// this`. The choices above the rule are still the question's.
    #[test]
    fn a_rule_between_a_cards_choices_doesnt_end_them() {
        let rule = "─".repeat(120);
        let card = |between: &str| {
            format!(
                "❯ Ask me to choose Alpha or Beta.\n{rule}\n ☐ Choice\n\nWhich do \
                 you choose: Alpha or Beta?\n\n❯ 1. Alpha\n     Choose Alpha.\n  2. Beta\n     \
                 Choose Beta.\n  3. Type something.\n{between}  4. Chat about this\n\nEnter to \
                 select · ↑/↓ to navigate · Esc to cancel\n\n\n"
            )
        };
        let read = |screen: &str| {
            let q = pending_question(screen).unwrap();
            let options: Vec<(String, String, bool)> = q
                .options
                .into_iter()
                .map(|o| (o.key, o.label, o.selected))
                .collect();
            (q.text, options)
        };
        let choices = vec![
            ("1".into(), "Alpha".into(), true),
            ("2".into(), "Beta".into(), false),
            ("3".into(), "Type something.".into(), false),
            ("4".into(), "Chat about this".into(), false),
        ];
        let text = "☐ Choice\n\nWhich do you choose: Alpha or Beta?".to_string();
        assert_eq!(
            read(&card(&format!("{rule}\n"))),
            (text.clone(), choices.clone())
        );
        // A blank beside the rule, either side, doesn't end them either.
        assert_eq!(
            read(&card(&format!("{rule}\n\n"))),
            (text.clone(), choices.clone())
        );
        assert_eq!(read(&card(&format!("\n{rule}\n"))), (text, choices));
        // Two rules, or a blank with no rule, still end the options.
        for between in [format!("{rule}\n{rule}\n"), "\n".to_string()] {
            let (_, options) = read(&card(&between));
            assert_eq!(options.len(), 1, "{between:?}");
        }
        // So does a numbered list above a rule that doesn't carry the count on.
        let reply = format!("Steps:\n1. Build\n2. Test\n{rule}\n  4. Chat about this\n");
        let (_, options) = read(&reply);
        assert_eq!(options, [("4".into(), "Chat about this".into(), false)]);
    }

    #[test]
    fn numbered_list_in_a_reply_above_the_prompt_is_not_its_options() {
        let screen = "\
Steps:
1. Build
2. Test
────────
 Continue?
 ❯ 1. Yes
   2. No";
        let q = pending_question(screen).unwrap();
        assert_eq!(q.text, "Continue?");
        assert_eq!(
            q.options
                .iter()
                .map(|o| o.label.as_str())
                .collect::<Vec<_>>(),
            ["Yes", "No"]
        );
    }

    #[test]
    fn transcript_gives_the_last_real_prompt() {
        let jsonl = [
            r#"{"type":"user","message":{"content":"first prompt"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"second prompt"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","isSidechain":true,"message":{"content":"subagent task"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
            "{torn line",
        ]
        .join("\n");
        assert_eq!(
            prompt_from_claude_transcript(&jsonl),
            Some("second prompt".into())
        );
        let slash = r#"{"type":"user","message":{"content":"<command-name>/review</command-name>\n<command-args>src/app.rs</command-args>"}}"#;
        assert_eq!(
            prompt_from_claude_transcript(slash),
            Some("/review src/app.rs".into())
        );
        assert_eq!(prompt_from_claude_transcript(""), None);
    }

    #[test]
    fn a_sent_prompt_is_awaited_until_its_turn_ends() {
        let sent = 10_000;
        let quiet = AgentActivity {
            completed_at: Some(5_000),
            ..AgentActivity::default()
        };
        // Still showing the previous turn's Done: the new one hasn't started.
        assert!(awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Done),
            &quiet,
            sent + 500
        ));
        // Working on it.
        assert!(awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Working),
            &quiet,
            sent + 5_000
        ));
        // Finished after the prompt.
        let finished = AgentActivity {
            work_started_at: Some(sent + 400),
            completed_at: Some(sent + 9_000),
            ..AgentActivity::default()
        };
        assert!(!awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Done),
            &finished,
            sent + 9_500
        ));
        // Worked, then went idle without a completion mark.
        let idled = AgentActivity {
            work_started_at: Some(sent + 400),
            ..AgentActivity::default()
        };
        assert!(!awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Idle),
            &idled,
            sent + 3_000
        ));
        // Never visibly started: give up after the grace period.
        assert!(!awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Idle),
            &quiet,
            sent + super::REPLY_GRACE_MS
        ));
        // Just answered: the question is still on screen, blocked from before.
        let asked = AgentActivity {
            blocked_at: Some(sent - 2_000),
            ..AgentActivity::default()
        };
        assert!(awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Blocked),
            &asked,
            sent + 300
        ));
        // An answer that sent the agent straight back to idle: done once the
        // shorter answer grace has passed.
        assert!(awaiting_reply(
            Some(sent),
            super::ANSWER_GRACE_MS,
            Some(AgentState::Idle),
            &asked,
            sent + 1_000
        ));
        assert!(!awaiting_reply(
            Some(sent),
            super::ANSWER_GRACE_MS,
            Some(AgentState::Idle),
            &asked,
            sent + super::ANSWER_GRACE_MS
        ));
        // Blocked again after the answer: a new question.
        let asked_again = AgentActivity {
            work_started_at: Some(sent + 500),
            blocked_at: Some(sent + 4_000),
            ..AgentActivity::default()
        };
        assert!(!awaiting_reply(
            Some(sent),
            super::REPLY_GRACE_MS,
            Some(AgentState::Blocked),
            &asked_again,
            sent + 4_500
        ));
        // Nothing sent through muxel: nothing to await.
        assert!(!awaiting_reply(
            None,
            super::REPLY_GRACE_MS,
            Some(AgentState::Working),
            &quiet,
            sent
        ));
    }

    #[test]
    fn wait_ends_on_finish_block_or_exit() {
        assert_eq!(wait_outcome(Some(AgentState::Working), false), None);
        assert_eq!(wait_outcome(Some(AgentState::Done), true), None);
        assert_eq!(
            wait_outcome(Some(AgentState::Done), false),
            Some(WaitOutcome::Finished)
        );
        assert_eq!(
            wait_outcome(Some(AgentState::Blocked), false),
            Some(WaitOutcome::Blocked)
        );
        // The question just answered, not yet off the screen.
        assert_eq!(wait_outcome(Some(AgentState::Blocked), true), None);
        assert_eq!(
            wait_outcome(Some(AgentState::Failed), false),
            Some(WaitOutcome::Exited)
        );
        assert_eq!(
            wait_outcome(Some(AgentState::NotRunning), false),
            Some(WaitOutcome::NotRunning)
        );
        assert_eq!(wait_outcome(None, false), None);
    }

    #[test]
    fn cli_parses_commands_flags_and_literal_text() {
        assert_eq!(parse_cli(&[]), Ok(CliCommand::Help(None)));
        assert_eq!(
            parse_cli(&words(&["panes"])),
            Ok(CliCommand::Request(Command::Panes { project: None }))
        );
        assert_eq!(
            parse_cli(&words(&["show", "claude", "--full"])),
            Ok(CliCommand::Request(Command::Show {
                agent: "claude".into(),
                full: true
            }))
        );
        assert_eq!(
            parse_cli(&words(&["send", "a1b2", "fix", "the", "tests"])),
            Ok(CliCommand::Request(Command::Send {
                agent: "a1b2".into(),
                text: "fix the tests".into(),
                force: false,
                launch_id: None,
                session_id: None,
            }))
        );
        assert_eq!(
            parse_cli(&words(&["send", "a1b2", "--", "--help", "--force"])),
            Ok(CliCommand::Request(Command::Send {
                agent: "a1b2".into(),
                text: "--help --force".into(),
                force: false,
                launch_id: None,
                session_id: None,
            }))
        );
        assert_eq!(
            parse_cli(&words(&["wait", "a1b2", "--timeout", "30"])),
            Ok(CliCommand::Wait {
                agent: "a1b2".into(),
                timeout_secs: 30,
                full: false,
                turn: false
            })
        );
        assert_eq!(
            parse_cli(&words(&["wait", "a1b2", "--turn"])),
            Ok(CliCommand::Wait {
                agent: "a1b2".into(),
                timeout_secs: crate::control::WAIT_TIMEOUT_SECS,
                full: false,
                turn: true
            })
        );
        assert_eq!(
            parse_cli(&words(&["screen", "a1b2", "--lines", "200"])),
            Ok(CliCommand::Request(Command::Screen {
                agent: "a1b2".into(),
                lines: Some(200)
            }))
        );
        assert!(parse_cli(&words(&["send", "a1b2"])).is_err());
        assert!(parse_cli(&words(&["show"])).is_err());
        assert!(parse_cli(&words(&["keys", "a1b2", "warp"])).is_err());
        assert!(parse_cli(&words(&["wait", "a", "--timeout", "soon"])).is_err());
        assert!(parse_cli(&words(&["show", "a", "--nope"])).is_err());
        assert!(parse_cli(&words(&["frobnicate"])).is_err());
        assert!(parse_cli(&words(&["status", "a", "b"])).is_err());
    }

    #[test]
    fn dash_h_after_command_refuses_without_typing() {
        for args in [
            words(&["send", "agent", "-h"]),
            words(&["send", "--help"]),
            words(&["keys", "agent", "enter", "--help"]),
            words(&["new", "project", "-h"]),
        ] {
            let error = parse_cli(&args).unwrap_err();
            assert!(error.contains("was not run"), "{args:?}: {error}");
            assert!(error.contains("muxel ctl help"), "{args:?}: {error}");
            assert!(error.contains("`--`"), "{args:?}: {error}");
        }
        assert_eq!(
            parse_cli(&words(&["help", "send"])),
            Ok(CliCommand::Help(Some("send".into())))
        );
        assert!(super::command_help("send").unwrap().contains("--force"));
        assert!(matches!(
            parse_cli(&words(&["send", "agent", "--", "-h"])),
            Ok(CliCommand::Request(Command::Send { text, .. })) if text == "-h"
        ));
    }

    #[test]
    fn unknown_command_suggests_nearest_verb() {
        let error = parse_cli(&words(&["list"])).unwrap_err();
        assert!(error.contains("did you mean `panes`?"), "{error}");
    }

    #[test]
    fn send_to_own_pane_is_refused() {
        let me = id(7);
        let error = super::check_self_target(Some(me), me, false).unwrap_err();
        assert_eq!(error.code, Some(ErrorCode::SelfTarget));
        assert_eq!(super::check_self_target(Some(me), me, true), Ok(()));
        assert_eq!(super::check_self_target(Some(me), id(8), false), Ok(()));
        assert_eq!(super::check_self_target(None, me, false), Ok(()));
    }

    #[test]
    fn skill_names_the_binary_it_was_made_with_and_how_to_find_another() {
        let text = skill("/Applications/muxel.app/Contents/MacOS/muxel");
        assert!(text.contains("`/Applications/muxel.app/Contents/MacOS/muxel` - where muxel was"));
        assert!(!text.contains("MUXEL_PATH"));
        // Commands name the muxel found on whichever computer runs them.
        assert!(text.contains("`muxel ctl send AGENT TEXT`"));
        assert!(text.contains("dev.muxel.muxel/control.json"));
        // Every Linux install: package, AppImage, tarball.
        assert!(text.contains("`/usr/bin/muxel`"));
        assert!(text.contains("muxel-linux-x86_64.AppImage ctl projects"));
        assert!(text.contains("APPIMAGE_EXTRACT_AND_RUN=1"));
        assert!(text.contains("MUXEL_CONTROL="));
        assert!(text.contains("%APPDATA%\\muxel\\muxel\\data\\control.json"));
        let spaced = skill("/Users/me/My Apps/muxel");
        assert!(spaced.contains("`'/Users/me/My Apps/muxel'`"), "{spaced}");
    }

    #[test]
    fn skill_preview_joins_wrapped_lines_but_keeps_structure() {
        let md = "---\nname: muxel\ndescription: one line\n---\n\n# Title\n\nA paragraph\nwrapped here\nand here.\n\n    code line\n    another\n\n- item one\n  continued\n- item two\n   - nested: `a` (usually\n     `b`)\n1. step one\n   still one\n2. step two\n";
        assert_eq!(
            super::reflow_for_display(md),
            "---\nname: muxel\ndescription: one line\n---\n\n# Title\n\nA paragraph wrapped here and here.\n\n    code line\n    another\n\n- item one continued\n- item two\n   - nested: `a` (usually `b`)\n1. step one still one\n2. step two"
        );
        // The real skill: no line is a stray fragment of the one before.
        let shown = super::reflow_for_display(&skill("/usr/bin/muxel"));
        assert!(shown.contains("muxel is a desktop app on the user's computer that runs coding agents (Claude, Codex, opencode, Grok, ...) and shells side by side"));
        assert!(shown.contains("\n1. `/usr/bin/muxel` - where muxel was when these instructions were made. Use it if it exists on this computer.\n"));
        assert!(shown.contains(
            "\n   - macOS: `~/Library/Application Support/dev.muxel.muxel/control.json`\n"
        ));
    }

    #[test]
    fn claims_round_trip_and_survive_odd_host_names() {
        let claim = super::Claim {
            owner: "a1b2c3d4e5f6".into(),
            host: "Sam's Mac|mini".into(),
            at: 1_790_000_000_000,
            grace_ms: super::REPLY_GRACE_MS,
            nonce: None,
        };
        let value = claim.encode();
        assert_eq!(value, "v1|a1b2c3d4e5f6|Sam's-Mac-mini|1790000000000|30000");
        assert_eq!(
            claim.encode_tmux_command(),
            "v1|a1b2c3d4e5f6|Sam-s-Mac-mini|1790000000000|30000"
        );
        let back = super::Claim::decode(&value).unwrap();
        assert_eq!(back.owner, claim.owner);
        assert_eq!(back.host, "Sam's-Mac-mini");
        assert_eq!(back.at, claim.at);
        assert_eq!(super::Claim::decode(""), None);
        assert_eq!(super::Claim::decode("v2|x|y|1|2"), None);
        assert_eq!(super::Claim::decode("v1||y|1|2"), None);
        assert_eq!(super::Claim::decode("v1|x|y|soon|2"), None);
    }

    #[test]
    fn another_muxels_claim_holds_until_its_turn_ends() {
        let at = 50_000;
        let claim = super::Claim {
            owner: "other".into(),
            host: "desk".into(),
            at,
            grace_ms: super::REPLY_GRACE_MS,
            nonce: None,
        };
        let before = AgentActivity {
            completed_at: Some(at - 10_000),
            ..AgentActivity::default()
        };
        // Sent, not visibly started yet: held.
        assert!(super::claim_holds(
            &claim,
            "me",
            Some(AgentState::Done),
            &before,
            at + 800
        ));
        // Our own claim never blocks us.
        assert!(!super::claim_holds(
            &claim,
            "other",
            Some(AgentState::Done),
            &before,
            at + 800
        ));
        // Their turn finished: free.
        let finished = AgentActivity {
            work_started_at: Some(at + 1_000),
            completed_at: Some(at + 9_000),
            ..AgentActivity::default()
        };
        assert!(!super::claim_holds(
            &claim,
            "me",
            Some(AgentState::Done),
            &finished,
            at + 9_500
        ));
        // Left by a muxel that went away before anything happened: lapses.
        assert!(!super::claim_holds(
            &claim,
            "me",
            Some(AgentState::Idle),
            &before,
            at + super::REPLY_GRACE_MS
        ));
    }

    #[test]
    fn claim_compare_patterns_keep_modern_nonce_and_refuse_unsafe_legacy_values() {
        let claim = super::Claim {
            owner: "owner".into(),
            host: "desk'name".into(),
            at: 42,
            grace_ms: super::REPLY_GRACE_MS,
            nonce: Some(uuid::Uuid::from_u128(7)),
        };
        assert_eq!(
            claim.compare_pattern(),
            Some(super::Claim::pattern("owner", uuid::Uuid::from_u128(7)))
        );
        let legacy = super::Claim {
            nonce: None,
            host: "desk".into(),
            ..claim
        };
        assert_eq!(legacy.compare_pattern(), Some(legacy.encode()));
        assert!(
            super::Claim {
                host: "desk'name".into(),
                ..legacy
            }
            .compare_pattern()
            .is_none()
        );
    }
}
