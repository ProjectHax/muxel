//! The app's side of `muxel ctl`: answering each outside-control request from the
//! live workspace. The transport is `crate::control`; the protocol, and every
//! decision that doesn't need the app (resolving names, reading a question off a
//! screen, telling when a turn is over), is `muxel_core::control`.
//!
//! Requests are answered on the UI thread from what is already in memory. The
//! slow part of `show` and `screen` — reading a transcript, asking tmux for its
//! scrollback — is gathered here and run on the background executor, as is the
//! check, before typing into an agent, that muxel on another computer sharing its
//! tmux session isn't mid-turn with it (see [`claim_agent`]), and the read that
//! tells whether a Claude is still in its conversation (see [`conversation`]).

use super::pending_input::{PendingInput, PendingKind};
use super::*;
use muxel_core::ReadAloudScope;
use muxel_core::control::{self as ctl, AgentEntry, AgentInfo, AgentState, Command, ErrorCode};
use muxel_core::readaloud;
use muxel_core::tmux::ClaimWrite;
use muxel_terminal::{
    ControlInput, ControlWrite, ControlWriteError, SendRefusal, TerminalStatusCoverage,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

/// What a request comes to: its reply, or why there is none.
type CtlResult<T> = Result<T, ctl::Error>;

mod approval;
mod close;
mod conversation;
mod new;
mod open;
pub(super) use approval::PreparedCreation;
use conversation::{HookRead, Pin, Sessions, read_hook};
#[cfg(all(test, windows))]
mod conversation_tests;
#[cfg(test)]
#[path = "control_api/new_tests.rs"]
mod new_tests;
#[cfg(test)]
mod pending_input_tests;
#[cfg(all(test, windows))]
pub(super) mod request_tests;
#[cfg(all(test, windows))]
mod send_check_tests;
#[cfg(all(test, windows))]
mod startup_reservation_tests;

/// Shared command permission for typing into an existing terminal. This is
/// rechecked on every write, including panes created before the opt-in was revoked.
fn control_program_writable(
    inst: &Instance,
    allow_shells: bool,
    fallback_shell: bool,
) -> CtlResult<()> {
    // Existing panes may run remotely. Match the provider name without
    // resolving local executables on the UI thread.
    if !allow_shells
        && (fallback_shell
            || inst.literal_argv
            || !muxel_core::is_known_agent_program(inst.program.as_deref()))
    {
        let name = inst.display_name();
        let grant = "requires command execution permission in Settings > Outside control > \
                     \"Also allow typing into shell panes\"";
        // An agent whose launch failed runs a shell in its place: the agent
        // asked for isn't running.
        return Err(if fallback_shell {
            ctl::Error::new(
                ErrorCode::NotRunning,
                format!(
                    "'{name}' failed to start, and a shell runs in its place: typing into it {grant}"
                ),
            )
        } else {
            ctl::Error::new(
                ErrorCode::CommandPermissionRequired,
                format!("typing into '{name}' {grant}"),
            )
        });
    }
    Ok(())
}

/// The error for a pane that closed after its request was taken in.
fn just_closed() -> ctl::Error {
    ctl::Error::new(ErrorCode::Exited, "that agent has just closed")
}

/// A task queued by outside creation, or a prompt/answer typed through `ctl`.
/// Runtime-only ownership tells `wait` when submission is still pending and
/// which submitted turn it is waiting for.
pub(super) struct ControlTurn {
    prompt: Option<SentPrompt>,
    sent_at: i64,
    /// How long `wait` expects the agent to take to show it started
    /// (`REPLY_GRACE_MS` for a prompt, `ANSWER_GRACE_MS` for an answer).
    grace_ms: i64,
    startup: Option<ctl::StartupTurn>,
}

/// The last prompt `ctl` sent to a pane, which can outlive the agent it went to.
/// The keys and answers that follow it don't change it.
struct SentPrompt {
    text: String,
    to: SentTo,
}

enum SentTo {
    Launch(Uuid),
    /// Whichever launch takes this task.
    Startup(ctl::StartupTurn),
}

impl SentPrompt {
    fn to(launch: Uuid, text: String) -> Self {
        Self {
            text,
            to: SentTo::Launch(launch),
        }
    }

    /// The launch that got it: none yet for a task no agent has begun.
    fn launch(&self) -> Option<Uuid> {
        match &self.to {
            SentTo::Launch(launch) => Some(*launch),
            SentTo::Startup(task) => task.taken_by(),
        }
    }
}

impl ControlTurn {
    fn startup_error(&self) -> Option<String> {
        self.startup
            .as_ref()
            .and_then(ctl::StartupTurn::startup_error)
    }

    pub(super) fn startup(prompt: String) -> Self {
        Self::task(prompt, ctl::StartupTurn::default())
    }

    /// A workflow step's prompt. A Codex launched with it could hold it at a
    /// menu and start the work after the run has ended, so it is typed.
    pub(super) fn step(prompt: String) -> Self {
        Self::task(prompt, ctl::StartupTurn::typed_into_codex())
    }

    fn task(text: String, startup: ctl::StartupTurn) -> Self {
        Self {
            prompt: Some(SentPrompt {
                text,
                to: SentTo::Startup(startup.clone()),
            }),
            sent_at: 0,
            grace_ms: ctl::REPLY_GRACE_MS,
            startup: Some(startup),
        }
    }

    /// Where the startup task stands. `None` once a later prompt or answer has
    /// replaced it, or when this turn never carried one.
    pub(super) fn startup_state(&self) -> Option<ctl::StartupTurnState> {
        self.startup.as_ref().map(ctl::StartupTurn::state)
    }

    /// What the agent stopped at before taking the startup task, when it did.
    pub(super) fn startup_blocker(&self) -> Option<ctl::StartupBlockerKind> {
        self.startup
            .as_ref()
            .and_then(|startup| startup.delivery("", false).blocked_by)
    }

    /// Whether an agent was launched with the startup task and hasn't begun it.
    pub(super) fn with_the_agent(&self) -> bool {
        self.startup
            .as_ref()
            .is_some_and(ctl::StartupTurn::with_the_agent)
    }

    /// What became of the startup task. A card stays on the screen for a moment
    /// after `keys` or `answer` has answered it, and a `wait` that starts then
    /// must not end at it.
    fn prompt_delivery(
        &self,
        agent: &str,
        exact_draft: bool,
        now: i64,
    ) -> Option<ctl::PromptDelivery> {
        let startup = self.startup.as_ref()?;
        let mut delivery = startup.delivery(agent, exact_draft);
        if startup.card_just_answered(now) {
            delivery.blocked_by = None;
            delivery.screen_excerpt = None;
        }
        Some(delivery)
    }

    pub(super) fn awaiting_reply(
        &self,
        status: Option<AgentState>,
        activity: &muxel_core::AgentActivity,
        now: i64,
    ) -> bool {
        match &self.startup {
            Some(startup) => startup.awaiting_reply(status, activity, now),
            None => ctl::awaiting_reply(Some(self.sent_at), self.grace_ms, status, activity, now),
        }
    }
}

fn turn_has_reply_evidence(turn: &ControlTurn, coverage: Option<TerminalStatusCoverage>) -> bool {
    turn.startup.is_some()
        || matches!(
            coverage,
            Some(TerminalStatusCoverage::VisibleMarkers | TerminalStatusCoverage::ProviderVisible)
        )
}

fn just_submitted_turn(
    turn: &ControlTurn,
    coverage: Option<TerminalStatusCoverage>,
    state: Option<AgentState>,
    activity: &AgentActivity,
    now: i64,
) -> bool {
    let in_grace = match turn.startup.as_ref().map(ctl::StartupTurn::state) {
        Some(ctl::StartupTurnState::Submitted(at)) => now < at.saturating_add(turn.grace_ms),
        Some(ctl::StartupTurnState::Pending | ctl::StartupTurnState::AwaitingAcceptance(_)) => true,
        Some(ctl::StartupTurnState::Cancelled | ctl::StartupTurnState::Failed(_)) => false,
        None => now < turn.sent_at.saturating_add(turn.grace_ms),
    };
    in_grace && turn_has_reply_evidence(turn, coverage) && turn.awaiting_reply(state, activity, now)
}

impl Drop for ControlTurn {
    fn drop(&mut self) {
        if let Some(startup) = &self.startup {
            startup.cancel();
        }
    }
}

/// [`muxel_core::launches_known_agent`] for `instance`'s program, through the
/// `PATH` it would be found by: its preset's own, else muxel's.
fn launches_known_agent(instance: &Instance) -> bool {
    let path = instance
        .env
        .iter()
        .rev()
        .find(|var| var.key.eq_ignore_ascii_case("PATH"))
        .map(|var| std::ffi::OsString::from(&var.value))
        .or_else(|| std::env::var_os("PATH"));
    muxel_core::launches_known_agent(instance.program.as_deref(), path.as_deref(), launchable)
}

/// Whether a PATH search would launch `candidate`: an executable file, or on
/// Windows one with an extension it tries.
fn launchable(candidate: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(candidate)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        ["", ".exe", ".cmd", ".bat", ".com"].iter().any(|ext| {
            let mut path = candidate.as_os_str().to_owned();
            path.push(ext);
            Path::new(&path).is_file()
        })
    }
}

/// Apply outside creation's launch policy after all program/transport wrappers.
/// A missing startup owner must not silently become ordinary runner automation.
pub(super) fn control_launch_spec(
    instance: Option<&Instance>,
    turn: Option<&ControlTurn>,
    owner: Option<ctl::StartupTurnOwner>,
    mut spec: CommandSpec,
) -> CommandSpec {
    spec.allow_shell_fallback &= !instance.is_some_and(|instance| instance.control_created);
    let owner = owner.filter(ctl::StartupTurnOwner::is_pending);
    // Keyed on the task, not on `control_created`: a duplicate drops that
    // approval marker, and must still never type a task nobody owns.
    if owner.is_none()
        && instance
            .is_some_and(|instance| instance.control_prompt && instance.system_prompt.is_some())
    {
        if let Some(startup) = turn.and_then(|turn| turn.startup.as_ref()) {
            startup.cancel();
        }
        // Runtime ownership cannot survive a workspace/app restart. A task
        // cancelled before installation must not replay from saved metadata.
        spec.startup_input = None;
        spec.auto_mode_presses = 0;
        spec.submit = false;
    }
    // Only the admitted task can become a native Antigravity launch argument.
    // Remote and tmux commands have already been wrapped and name their transport.
    if let Some(owner) = owner.as_ref()
        && instance.is_some_and(|instance| instance.control_prompt)
        && !spec.literal_argv
        && spec.submit
        && muxel_core::is_antigravity_program(Some(&spec.program))
        && let Some(task) = spec.startup_input.take()
    {
        spec.auto_mode_presses = 0;
        let preset_has_prompt =
            spec.args
                .iter()
                .take_while(|arg| arg.as_str() != "--")
                .any(|arg| {
                    matches!(
                        arg.split('=').next(),
                        Some("-i" | "--prompt-interactive" | "-p" | "--print" | "--prompt")
                    )
                });
        if preset_has_prompt {
            owner.fail(ctl::StartupFailure::UnsupportedProvider);
        } else {
            spec.startup_argument = Some(task);
        }
    }
    // Codex takes the same task as its prompt argument, wherever its own
    // arguments leave that place free. The keys that pick a permission mode have
    // to be typed first, and a command for Codex leaves no message to confirm it
    // by, so those launches keep typing.
    if let Some(owner) = owner.as_ref()
        && instance.is_some_and(|instance| instance.control_prompt)
        && !spec.literal_argv
        && spec.submit
        && spec.auto_mode_presses == 0
        && !owner.typed_into_codex()
        && muxel_core::is_codex_program(&spec.program)
        && muxel_core::codex_prompt_argument_is_free(&spec.args)
        && let Some(task) = spec.startup_input.take()
    {
        if muxel_core::opens_with_codex_command(&task) {
            owner.opens_with_codex_command();
            spec.startup_input = Some(task);
        } else {
            // One newline for each line break, as typing makes it.
            spec.startup_argument = Some(task.replace("\r\n", "\n"));
        }
    }
    spec.startup_turn = owner;
    spec
}

/// A reply ready now, work to finish off the UI thread first, or typing to do
/// once any other muxel's claim on the agent has been checked.
pub(super) enum Answer {
    Now(CtlResult<Value>),
    ChangeTheme {
        selection: Option<muxel_store::local_theme::Selection>,
        generation: u64,
    },
    Later(Box<dyn FnOnce() -> CtlResult<Value> + Send>),
    /// Like `Later`, then back on the UI thread to see which conversation each
    /// agent is in as the answer goes out.
    Sessions(Box<dyn FnOnce() -> Sessions + Send>),
    Type(Box<Typing>),
    Close(close::CloseRequest),
    Page {
        project: Uuid,
        url: String,
        caller: Option<Uuid>,
    },
    /// A send that must first see what its agent shows, or know which conversation
    /// it is in.
    Held(HeldSend),
    Open {
        project: String,
        options: Box<ctl::NewOptions>,
    },
}

/// A send held while its pane catches up with its output, and then, if it's pinned,
/// while a Claude's hook files are read. It's registered like any other input that
/// waits, so muxel quitting ends it.
pub(super) struct HeldSend {
    iid: Uuid,
    in_flight: SendInFlight,
    pending: PendingInput,
    session: Arc<TerminalSession>,
    input_epoch: u64,
    force: bool,
    pinned: bool,
    then: Box<OnCaughtUp>,
}

type OnCaughtUp =
    dyn FnOnce(&mut MuxelApp, SendInFlight, Option<HookRead>, &mut Context<MuxelApp>) -> Answer;

/// What a send that was held brings with it.
struct Hold {
    in_flight: SendInFlight,
    pin: Option<Pin>,
}

/// What `send`, `answer` and `keys` type.
enum Input {
    /// Pasted, then submitted with Enter `SUBMIT_DELAY_MS` later.
    Prompt(String),
    /// Key presses, `KEY_GAP_MS` apart; `true` marks one that submits. The keys
    /// of one press are written together. `app_cursor` is the cursor-key mode
    /// when the request came in, which a directly written terminal's arrows use.
    /// `answers` says that they pick a choice (see [`ControlInput::Answer`]).
    Keys {
        presses: Vec<(Vec<ctl::Key>, bool)>,
        app_cursor: bool,
        answers: bool,
    },
}

/// The turn a piece of typing starts, for `wait` here and for other muxels.
struct Turn {
    /// The prompt, when it is one (an answer keeps the prompt it follows).
    prompt: Option<SentPrompt>,
    grace_ms: i64,
    /// How long after typing starts the turn does: the prompt's Enter, the last key.
    lead_ms: i64,
}

/// Where an agent's tmux session lives — this machine or its project's SSH host —
/// and so where its claim is kept.
struct ClaimSite {
    loc: integrations::RepoLoc,
    session: muxel_core::tmux::SessionTarget,
}

/// A forced send has inspected the shared option but has not changed it. It
/// publishes its claim only once its paste is in (through tmux, once tmux has
/// run it); a refusal before then, or a paste tmux refused, leaves the earlier
/// claim exactly as found.
#[derive(Debug)]
struct DeferredClaim {
    writes: ClaimWrite,
    expected_pattern: Option<String>,
    claim: ctl::Claim,
    published: Arc<AtomicBool>,
}

#[derive(Debug)]
struct ClaimStart {
    claim: ctl::Claim,
    previous: Option<ctl::Claim>,
}

/// Typing into an agent, already checked against the agent's own state.
pub(super) struct Typing {
    iid: Uuid,
    pending: PendingInput,
    input_epoch: u64,
    admitted_launch: Uuid,
    input: Input,
    /// `None` for keys that start no turn (`esc`, arrows): no claim either.
    turn: Option<Turn>,
    site: Option<ClaimSite>,
    state: Option<AgentState>,
    activity: AgentActivity,
    /// `send --force`: type even over another muxel's claim.
    force: bool,
    /// `send --launch-id`: checked again immediately before the paste.
    launch_id: Option<Uuid>,
    /// `send --session-id`: checked before the paste, and again before Enter.
    pin: Option<Pin>,
    /// A prompt holds its pane until its Enter is in: admitted, or through tmux,
    /// taken by tmux.
    in_flight: Option<SendInFlight>,
    reply: Value,
}

/// A `send` from this process until its Enter: from its admission, or if it has to
/// wait for its pane to catch up before that, from the start of the wait. While one
/// is held, an ordinary send to the same pane is refused: its paste could land
/// between the first send's paste and Enter, and that Enter would submit both
/// texts. The tmux claim can't see this when the first send outlasts
/// [`LOCAL_CLAIM_PENDING_MS`]: its claim's SSH write or readback can, and for a
/// pane kept in tmux so can its paste and Enter, which are tmux commands too
/// (see [`TerminalSession::control_write`]). This marker never ages, and goes
/// only once the Enter is in, through tmux once tmux has taken it.
/// `--force` passes it, as it passes a working or blocked agent.
#[derive(Debug)]
struct SendInFlight(Uuid);

impl SendInFlight {
    fn panes() -> &'static std::sync::Mutex<HashMap<Uuid, usize>> {
        static PANES: std::sync::OnceLock<std::sync::Mutex<HashMap<Uuid, usize>>> =
            std::sync::OnceLock::new();
        PANES.get_or_init(Default::default)
    }

    fn begin(pane: Uuid, force: bool) -> CtlResult<Self> {
        let mut panes = Self::panes().lock().unwrap_or_else(|e| e.into_inner());
        if !force {
            Self::none_in(&panes, pane)?;
        }
        *panes.entry(pane).or_default() += 1;
        Ok(Self(pane))
    }

    /// Whether [`Self::begin`] would pass without `--force`.
    fn check(pane: Uuid) -> CtlResult<()> {
        let panes = Self::panes().lock().unwrap_or_else(|e| e.into_inner());
        Self::none_in(&panes, pane)
    }

    fn none_in(panes: &HashMap<Uuid, usize>, pane: Uuid) -> CtlResult<()> {
        if panes.contains_key(&pane) {
            return Err(ctl::Error::new(
                ErrorCode::ClaimedElsewhere,
                "another `send` to this agent hasn't pressed Enter yet: `wait` on the agent and try again (or pass --force to send anyway)",
            ));
        }
        Ok(())
    }
}

impl Drop for SendInFlight {
    fn drop(&mut self) {
        let mut panes = Self::panes().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sends) = panes.get_mut(&self.0) {
            *sends -= 1;
            if *sends == 0 {
                panes.remove(&self.0);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SendAdmission {
    state: Option<AgentState>,
    just_submitted: bool,
    /// What the prompt would run into on the agent's screen.
    refusal: Option<SendRefusal>,
    force: bool,
}

/// This muxel process, as its claims name it. Random, not secret.
fn owner_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| Uuid::new_v4().simple().to_string()[..12].to_string())
}

/// Shortest wait between writing a claim and reading it back.
const CLAIM_SETTLE_MIN: Duration = Duration::from_millis(200);
/// A same-process claim can be replaced after the predicted Enter plus this
/// margin. Peers still honor the claim's full reply grace. A pane kept in tmux
/// takes its paste and Enter as tmux commands, which can take longer than this;
/// [`SendInFlight`] holds the pane until that Enter is in.
const LOCAL_CLAIM_PENDING_MS: i64 = 2_000;

/// Give the child a head start before its first Enter. This pause does not
/// establish consumption; provider acceptance is checked separately below.
pub(super) const SUBMIT_DELAY_MS: u64 = 400;
/// These are observation allowances, not a bound on the child's input queue.
/// Codex 0.163's Windows detector needs >60ms of processed-character quiet;
/// sleeping before a pipe write cannot establish that. Retry only visible proof.
const SUBMISSION_RETRY_MS: u64 = 5_000;
/// How long a send watches for its receipt, holding its ctl connection.
/// A provider can take in a large paste slowly (Windows Codex receives two
/// console input records per character), so the window grows with the text
/// by [`SUBMISSION_CONFIRM_PER_KCHAR_MS`] for each thousand characters past
/// the first, up to [`SUBMISSION_CONFIRM_MAX_MS`]. That rate is an
/// allowance, not a measured provider speed.
const SUBMISSION_CONFIRM_MS: u64 = 10_000;
const SUBMISSION_CONFIRM_PER_KCHAR_MS: u64 = 1_000;
const SUBMISSION_CONFIRM_MAX_MS: u64 = 60_000;
const SUBMISSION_RETRY_GRACE_MS: u64 = 3_000;
const SUBMISSION_POLL_MS: u64 = 100;
/// Pause between the keys of one `keys` request.
const KEY_GAP_MS: u64 = 80;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn kind_name(kind: InstanceKind) -> &'static str {
    match kind {
        InstanceKind::Terminal => "terminal",
        InstanceKind::Editor => "editor",
        InstanceKind::Diff => "diff",
        InstanceKind::Browser => "browser",
    }
}

fn state_name(state: AgentState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Control decisions use live facts, never the attention record held through a switch.
fn runtime_control_state(
    runtime: muxel_terminal::TerminalRuntimeSnapshot,
    binding_rev: u64,
) -> AgentState {
    if !runtime.is_attributable_to(binding_rev) {
        return AgentState::Working;
    }
    match runtime.status {
        AgentStatus::Working => AgentState::Working,
        AgentStatus::Idle => AgentState::Idle,
        AgentStatus::Blocked => AgentState::Blocked,
        AgentStatus::Done => AgentState::Done,
    }
}

/// A turn held at Working for its background work is over, and its prompt is free.
fn send_admission_state(
    state: Option<AgentState>,
    reason: Option<muxel_terminal::TerminalStatusReason>,
) -> Option<AgentState> {
    if state == Some(AgentState::Working)
        && reason == Some(muxel_terminal::TerminalStatusReason::BackgroundWork)
    {
        return Some(AgentState::Done);
    }
    state
}

fn background_turn_over(
    runtime: muxel_terminal::TerminalRuntimeSnapshot,
    binding_rev: u64,
) -> bool {
    runtime.binding_rev == binding_rev
        && ((runtime.status == AgentStatus::Working
            && runtime.reason == muxel_terminal::TerminalStatusReason::BackgroundWork)
            || (matches!(runtime.status, AgentStatus::Idle | AgentStatus::Done)
                && runtime.background.is_some_and(|work| !work.is_empty())))
}

/// Whether a background turn end also frees the prompt for `ctl send`. A listing
/// says nothing about whose prompt is showing, so while a switch settles, or the
/// screen is held after one, input stays refused as for any unattributable status.
fn background_send_admitted(
    runtime: muxel_terminal::TerminalRuntimeSnapshot,
    binding_rev: u64,
) -> bool {
    runtime.is_attributable_to(binding_rev) && background_turn_over(runtime, binding_rev)
}

fn check_send_state(admission: SendAdmission) -> CtlResult<()> {
    if !admission.force {
        if admission.just_submitted {
            return Err(ctl::Error::new(
                ErrorCode::Working,
                "a control turn was just submitted: `wait` for its reply before sending again (or pass --force)",
            )
            .with_reason("just_submitted"));
        }
        let working = || {
            ctl::Error::new(
                ErrorCode::Working,
                "the agent is working: `wait` for it to finish (or pass --force to \
                 type the prompt anyway)",
            )
        };
        match admission.state {
            Some(AgentState::Working) => return Err(working()),
            Some(AgentState::Blocked) => {
                return Err(ctl::Error::new(
                    ErrorCode::Blocked,
                    "the agent is waiting on a question: see `show`, then `answer` it or \
                     press `keys`",
                ));
            }
            Some(AgentState::Starting) => {
                return Err(ctl::Error::new(
                    ErrorCode::Starting,
                    "the agent hasn't drawn anything yet, and an Enter sent now can be lost: \
                     `wait` for it, then send (--force types anyway)",
                ));
            }
            _ => {}
        }
        match admission.refusal {
            Some(SendRefusal::Working) => return Err(working()),
            Some(SendRefusal::PromptHidden) => {
                return Err(ctl::Error::new(
                    ErrorCode::Blocked,
                    "the agent isn't ready or is asking something: its input box isn't on the \
                     screen, as far as muxel can see. See `screen`, and try again shortly (or \
                     pass --force to type anyway)",
                )
                .with_reason(ctl::PROMPT_HIDDEN));
            }
            Some(SendRefusal::LeftoverPaste) => {
                return Err(ctl::Error::new(
                    ErrorCode::DraftPresent,
                    "a prompt muxel pasted earlier never got its Enter, and this one could be \
                     added to it: see `screen`, and send once that prompt was sent or cleared (or \
                     pass --force)",
                )
                .with_reason(ctl::LEFTOVER_PASTE));
            }
            Some(SendRefusal::TypedText) => {
                return Err(ctl::Error::new(
                    ErrorCode::DraftPresent,
                    "the agent's input box already holds text, and this prompt would be added to \
                     it: see `screen`, and send once the box is empty (or pass --force)",
                )
                .with_reason(ctl::TYPED_TEXT));
            }
            Some(SendRefusal::RecentInput) => {
                return Err(ctl::Error::new(
                    ErrorCode::DraftPresent,
                    "a key or paste went into the agent moments ago or is still on its way, and its \
                     input box may not show it yet: try again in a few seconds (or pass --force)",
                )
                .with_reason(ctl::RECENT_INPUT));
            }
            None => {}
        }
    }
    Ok(())
}

impl MuxelApp {
    /// Closing a pane withholds a task still to be typed or launched. Undo
    /// brings a running agent back with the one it was launched with, so that
    /// one is lost only when the close is final and its view goes.
    pub(super) fn cancel_pending_control_startup(&mut self, iid: Uuid) {
        if let Some(turn) = self.control_turns.get(&iid)
            && let Some(startup) = &turn.startup
            && !(startup.with_the_agent() && self.terminal_view(iid).is_some())
        {
            startup.cancel();
        }
    }
    /// Start or stop the control server to match the setting. Idempotent; called
    /// each tick (so a settings Cancel is honored too) and by the checkbox.
    pub(super) fn sync_control(&mut self, cx: &mut Context<Self>) {
        self.sync_control_approvals(cx);
        let shown = (self.control.is_some(), self.control_failed);
        let task_panes = self.tasks_available()
            && self
                .workspace
                .task_links
                .keys()
                .any(|&iid| self.live_task_launch(iid, cx));
        let want = self.settings.control_enabled || task_panes;
        if want && self.control.is_none() && !self.control_failed {
            let (tx, rx) = async_channel::unbounded();
            match crate::control::Server::start(tx) {
                Ok(server) => {
                    self.control = Some(server);
                    self.control_task = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
                        while let Ok(incoming) = rx.recv().await {
                            if this
                                .update(cx, |app, cx| app.answer_control(incoming, cx))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }));
                }
                Err(error) => {
                    // Reported once; unticking and re-ticking the box retries.
                    self.control_failed = true;
                    log::warn!("outside control could not start: {error:#}");
                    self.add_event(
                        NotifKind::Error,
                        t("Outside control"),
                        format!("{}: {error:#}", t("Couldn't start")),
                    );
                }
            }
        } else if !want {
            self.control_failed = false;
            if self.control.is_some() {
                self.control = None;
                self.control_task = None;
            }
        }
        // Settings says whether it's running.
        if (self.control.is_some(), self.control_failed) != shown {
            cx.notify();
        }
        // Also published for the open workspace, so its panes' `ctl` finds this
        // window when other muxel windows run.
        let workspace = self.current_workspace;
        if let Some(server) = &mut self.control {
            server.set_workspace(workspace);
        }
    }

    // --- Settings → Outside control ------------------------------------------------

    /// Settings → Outside control: setting an agent that can run commands on this
    /// computer (Grok Bot, …) up to drive muxel, step by step — turn outside control
    /// on, let the agent run commands here, give it the skill, check it works.
    pub(super) fn render_settings_outside_control(
        &self,
        form: &settings_kit::Form,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, radius) = (theme.muted_foreground, theme.border, theme.radius);
        let (accent, accent_fg) = (theme.primary, theme.primary_foreground);
        let (success, danger, well) = (theme.success, theme.danger, theme.muted);
        let mono = theme.mono_font_family.clone();
        let enabled = self.settings.control_enabled;
        let listening = self.control.is_some() && enabled;
        let exe = crate::control::exe_path();

        let text = |s: SharedString| div().w_full().text_sm().child(s);
        let hint = |s: SharedString| div().w_full().text_xs().text_color(muted).child(s);
        let step = |n: u8, title: SharedString| {
            v_flex()
                .gap_2()
                .p_3()
                .rounded(radius)
                .border_1()
                .border_color(border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(20.0))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(accent)
                                .text_color(accent_fg)
                                .text_xs()
                                .child(n.to_string()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        ),
                )
        };
        // Checkbox labels need a definite width to wrap (see `check_row`): the
        // column, less the step's padding and the checkbox.
        let label_w = {
            let w = form.w - px(24.0 + 28.0);
            if w < px(180.0) { px(180.0) } else { w }
        };
        let check = |checkbox: Checkbox, label: SharedString| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .child(checkbox)
                .child(div().w(label_w).text_sm().child(label))
        };

        let (status_color, status) = if listening {
            (
                success,
                t(
                    "On. Only programs running as you on this computer can connect; nothing is reachable from the network.",
                ),
            )
        } else if enabled && self.control_failed {
            (
                danger,
                t("On, but muxel couldn't start listening. Untick and tick the box to retry."),
            )
        } else if enabled {
            (muted, t("Starting…"))
        } else if self.control.is_some() {
            (
                muted,
                t("Off. muxel answers only task commands, for panes started on a task."),
            )
        } else {
            (
                muted,
                t("Off. Other agents can't reach muxel until this is on."),
            )
        };

        let test_result = match &self.settings_ui.control_test {
            RemoteTestState::Idle => None,
            RemoteTestState::Testing => Some(hint(t("Testing…"))),
            RemoteTestState::Ok(msg) => Some(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(success)
                    .child(format!("✓ {msg}")),
            ),
            RemoteTestState::Failed(msg) => Some(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(danger)
                    .child(format!("✗ {msg}")),
            ),
        };

        let preview = self.settings_ui.control_skill_preview.then(|| {
            div()
                .id("control-skill-preview")
                .max_h(px(300.0))
                .overflow_y_scroll()
                .p_2()
                .rounded(radius)
                .border_1()
                .border_color(border)
                .bg(well)
                .font_family(mono.clone())
                .text_xs()
                .child(ctl::reflow_for_display(&ctl::skill(&exe)))
        });

        v_flex()
            .gap_3()
            .w(form.w)
            .child(text(t(
                "Another agent, such as xAI's Grok Bot, a coding agent or a script, can work with the agents you run in muxel: list your projects and agents, see which are working or waiting on you, read their replies, send them prompts and answer their questions. It does this by running the muxel ctl command on this computer. Set it up in four steps.",
            )))
            .child(
                step(1, t("Turn on outside control"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(label_w)
                                    .text_sm()
                                    .child(t("Allow outside tools to control muxel")),
                            )
                            .child(form.switch(
                                "control-enabled",
                                enabled,
                                true,
                                cx.listener(|this, on: &bool, _w, cx| {
                                    this.set_control_enabled(*on, cx)
                                }),
                            )),
                    )
                    .child(hint(t("Outside terminal creation")))
                    .child(
                        div().flex().child(
                            form.segmented(
                                "control-new",
                                [
                                    (ctl::CreationPolicy::Off, t("Off")),
                                    (ctl::CreationPolicy::Ask, t("Ask")),
                                    (ctl::CreationPolicy::Allow, t("Allow")),
                                ]
                                .into_iter()
                                .map(|(policy, label)| {
                                    settings_kit::Seg::new(
                                        label,
                                        self.settings.control_allow_new == policy,
                                        cx.listener(move |this, _, _, cx| {
                                            this.settings.control_allow_new = policy;
                                            this.persist_settings();
                                            this.sync_control_approvals(cx);
                                            cx.notify();
                                        }),
                                    )
                                    .disabled(!enabled)
                                })
                                .collect(),
                            ),
                        ),
                    )
                    .child(hint(t(
                        "Off by default, including upgrades. Ask requires a click for each request. Allow opens presets that run a known agent (Claude, Codex, Grok, opencode, Amp, …) from an absolute path or PATH entry without a click; any other program, such as ssh, wsl or python, and any relative path still Asks. Literal commands and shell presets always Ask and also require the shell/command permission below. Approvals expire after 120 seconds. Turning creation or outside control off refuses all pending requests. Outside control off also stops the control server. Existing panes, admitted launches and typing permissions are unchanged. Toolbar creation is unaffected.",
                    )))
                    .child(check(
                        Checkbox::new("control-shells")
                            .checked(self.settings.control_allow_shells)
                            .disabled(!enabled)
                            .on_click(cx.listener(|this, c: &bool, _w, cx| {
                                this.settings.control_allow_shells = *c;
                                this.persist_settings();
                                cx.notify();
                            })),
                        t("Also allow typing into shell panes. This permits writes to shell and raw-command panes. With terminal creation enabled, it also permits shell presets and all literal argv, including agent argv. Commands run as the host muxel process, outside the caller's sandbox. Configured non-literal agent presets do not need this command grant; presets are trusted configuration, not a sandbox."),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            // Level with the first line of the (possibly wrapped) text.
                            .child(
                                div()
                                    .mt(px(4.0))
                                    .size(px(8.0))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(status_color),
                            )
                            .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(status)),
                    ),
            )
            .child(
                step(2, t("Let the agent run commands on this computer"))
                    .child(text(t(
                        "The agent has to run muxel ctl on this computer, not in a cloud sandbox. Grok Bot, for one, works on a cloud computer unless you allow it to run commands on yours: in Grok Bot, open Settings → General → Bot → Execution on Local Computer and choose \"Ask every time\" (you approve each command, which shows exactly what it will run) or \"Always allow\".",
                    ))),
            )
            .child(
                step(3, t("Give the agent the muxel skill"))
                    .child(text(t(
                        "The skill teaches the agent the muxel commands and the rules for using them: one prompt at a time, wait for the reply, and leave your agents' permission prompts to you unless you've told it otherwise.",
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("control-copy-skill")
                                    .primary()
                                    .icon(IconName::Copy)
                                    .label(t("Copy skill"))
                                    .on_click(cx.listener(|this, _e, _w, cx| this.copy_control_skill(cx))),
                            )
                            .child(
                                Button::new("control-preview-skill")
                                    .ghost()
                                    .label(if self.settings_ui.control_skill_preview {
                                        t("Hide skill")
                                    } else {
                                        t("Show skill")
                                    })
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.settings_ui.control_skill_preview =
                                            !this.settings_ui.control_skill_preview;
                                        cx.notify();
                                    })),
                            )
                            .children(self.settings_ui.control_skill_copied.then(|| {
                                div()
                                    .text_xs()
                                    .text_color(success)
                                    .child(t("✓ Copied. Paste it into the agent."))
                            })),
                    )
                    .child(hint(t(
                        "Add it to the agent as a skill, or to its instructions. One copy works on every computer you run muxel on: it tells the agent how to find muxel on each one. In Grok Bot, add a new skill; its skills are shared by all your Bots.",
                    )))
                    .children(preview),
            )
            .child(
                step(4, t("Check it works"))
                    .child(text(t(
                        "Test runs the same command the agent will, and reports what muxel answered.",
                    )))
                    .child(
                        div().flex().items_center().gap_2().child(
                            Button::new("control-test")
                                .ghost()
                                .icon(IconName::Play)
                                .label(t("Test"))
                                .off(!listening, cx)
                                .on_click(cx.listener(|this, _e, _w, cx| this.run_control_test(cx))),
                        ),
                    )
                    .children(test_result)
                    .child(hint(t(
                        "Then ask the agent something like \"Which of my muxel agents are waiting on me?\"",
                    ))),
            )
            .child(hint(t("The muxel command on this computer")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .p_2()
                            .rounded(radius)
                            .bg(well)
                            .font_family(mono)
                            .text_xs()
                            .child(format!("{} ctl", muxel_core::ssh::sh_quote(&exe))),
                    )
                    .child(
                        Button::new("control-copy-exe")
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .tooltip(t("Copy"))
                            .on_click(cx.listener(|_this, _e, _w, cx| {
                                let exe = crate::control::exe_path();
                                cx.write_to_clipboard(ClipboardItem::new_string(exe));
                            })),
                    ),
            )
            .child(
                div().flex().child(
                    Button::new("control-grok-docs")
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label(t("Grok Bot help"))
                        .on_click(cx.listener(|_this, _e, _w, cx| {
                            cx.open_url("https://docs.x.ai/grok-bot");
                        })),
                ),
            )
            .into_any_element()
    }

    fn copy_control_skill(&mut self, cx: &mut Context<Self>) {
        let skill = ctl::skill(&crate::control::exe_path());
        cx.write_to_clipboard(ClipboardItem::new_string(skill));
        self.settings_ui.control_skill_copied = true;
        cx.notify();
    }

    /// Settings → Outside control → Test: run this muxel's own `muxel ctl projects`,
    /// as the agent will, and show what came back.
    fn run_control_test(&mut self, cx: &mut Context<Self>) {
        self.settings_ui.control_test = RemoteTestState::Testing;
        cx.notify();
        let exe = crate::control::exe_path();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let shown = exe.clone();
            let result = cx
                .background_executor()
                .spawn(async move { integrations::run_muxel_ctl(&exe, &["projects"]) })
                .await;
            let state = match result {
                Err(error) => RemoteTestState::Failed(format!("couldn't run {shown}: {error}")),
                Ok(out) => {
                    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
                    match reply["projects"].as_array() {
                        Some(projects) => RemoteTestState::Ok(tn(
                            "Agents can reach muxel on {host}: it sees {count} project.",
                            "Agents can reach muxel on {host}: it sees {count} projects.",
                            projects.len(),
                            &[
                                ("host", reply["host"].as_str().unwrap_or("this computer")),
                                ("count", &projects.len().to_string()),
                            ],
                        )),
                        None => RemoteTestState::Failed(
                            reply["error"]
                                .as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    String::from_utf8_lossy(&out.stderr).trim().to_string()
                                }),
                        ),
                    }
                }
            };
            let _ = this.update(cx, |app, cx| {
                app.settings_ui.control_test = state;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_control_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.control_enabled = on;
        self.control_failed = false;
        self.persist_settings();
        self.sync_control(cx);
        cx.notify();
    }

    fn answer_control(&mut self, incoming: crate::control::Incoming, cx: &mut Context<Self>) {
        // Win admission before even a deferred task or an approval can start.
        if incoming.dispatch_claimed.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(incoming) = self.defer_tmux_task(incoming, cx) else {
            return;
        };
        let crate::control::Incoming {
            dispatch_claimed: _,
            command,
            caller_instance_id,
            task_launch_hash,
            reply,
            written,
        } = incoming;
        let answer = self.control_command(command, caller_instance_id, task_launch_hash, cx);
        self.give_answer(answer, reply, written, cx);
    }

    fn give_answer(
        &mut self,
        answer: Answer,
        reply: std::sync::mpsc::Sender<ctl::Response>,
        written: Option<async_channel::Receiver<()>>,
        cx: &mut Context<Self>,
    ) {
        let respond = |result: CtlResult<Value>| match result {
            Ok(value) => ctl::Response::ok(value),
            Err(error) => ctl::Response::err(error),
        };
        match answer {
            Answer::ChangeTheme {
                selection,
                generation,
            } => {
                cx.spawn(async move |this, cx| {
                    let change = local_theme::Change::read(selection, cx).await;
                    let result = this
                        .update(cx, |app, cx| {
                            if !app.settings.control_enabled {
                                return Err(ctl::creation_refusal(ErrorCode::ControlDisabled));
                            }
                            if app.local_theme.generation != generation {
                                return Err("a newer theme choice superseded this request".into());
                            }
                            change.save().map_err(|e| format!("{e:#}"))?;
                            app.apply_local_theme(change, cx);
                            Ok(app.local_theme.status(cx))
                        })
                        .unwrap_or_else(|_| Err("the muxel window closed".into()));
                    let _ = reply.send(respond(result));
                })
                .detach();
            }
            Answer::Held(HeldSend {
                iid,
                in_flight,
                pending,
                session,
                input_epoch,
                force,
                pinned,
                then,
            }) => {
                pending.attach_caller(reply, written, ctl::Response::err(departing()));
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    let ready = |view: &TerminalView| force || !view.prompt_hidden();
                    catch_up(&this, iid, &session, ready, cx).await;
                    if !force {
                        settle(&this, iid, cx).await;
                    }
                    let read = if pinned {
                        read_hook(&this, iid, cx).await
                    } else {
                        None
                    };
                    let _ = this.update(cx, |app, cx| {
                        let Some((reply, written)) = pending.take_caller() else {
                            return;
                        };
                        let admitted = app
                            .control_writable(iid, cx)
                            .and_then(|now| check_admitted(&now, session.id, input_epoch));
                        let answer = match admitted {
                            Ok(()) => then(app, in_flight, read, cx),
                            Err(error) => Answer::Now(Err(error)),
                        };
                        app.give_answer(answer, reply, written, cx);
                    });
                })
                .detach();
            }
            Answer::Close(request) => self.control_close(request, reply, cx),
            Answer::Page {
                project,
                url,
                caller,
            } => {
                let app = cx.weak_entity();
                let workspace = self.current_workspace;
                cx.defer(move |cx| {
                    let result =
                        Self::in_project_or_main(&app, Some(project), cx, |app, window, cx| {
                            if app.current_workspace != workspace {
                                return Err(
                                    "the workspace changed before the page could open".into()
                                );
                            }
                            app.control_open_page(project, url, caller, window, cx)
                        })
                        .unwrap_or_else(|| Err("the project window is unavailable".into()));
                    let _ = reply.send(respond(result));
                });
            }
            Answer::Open { project, options } => {
                self.admit_control_new(project, *options, reply, cx);
            }
            Answer::Now(result) => {
                let _ = reply.send(respond(result));
            }
            Answer::Later(job) => {
                cx.background_executor()
                    .spawn(async move {
                        let _ = reply.send(respond(job()));
                    })
                    .detach();
            }
            Answer::Sessions(job) => {
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    let sessions = cx.background_executor().spawn(async move { job() }).await;
                    let _ = this.update(cx, |app, cx| {
                        let _ = reply.send(respond(Ok(app.answer_sessions(sessions, cx))));
                    });
                })
                .detach();
            }
            Answer::Type(mut typing) => {
                let pending = typing.pending.clone();
                pending.attach_caller(reply, written, ctl::Response::err(departing()));
                let Some((site, turn)) = typing.site.take().zip(typing.turn.as_ref()) else {
                    // No tmux session (so nothing to share), or keys that start no turn.
                    let pressed = self.control_press(*typing, None, None, cx);
                    cx.spawn(async move |_this: WeakEntity<Self>, _cx| {
                        pending.answer(respond(pressed.await));
                    })
                    .detach();
                    return;
                };
                let (grace_ms, lead_ms) = (turn.grace_ms, turn.lead_ms);
                let site = Arc::new(site);
                let (state, activity, force) =
                    (typing.state, typing.activity.clone(), typing.force);
                let can_force = matches!(typing.input, Input::Prompt(_));
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    let claim_site = site.clone();
                    let claimed = cx
                        .background_executor()
                        .spawn(async move {
                            if force {
                                defer_forced_claim(&claim_site, grace_ms, lead_ms)
                                    .map(|deferred| (deferred.claim.clone(), Some(deferred), None))
                            } else {
                                claim_agent(
                                    &claim_site,
                                    grace_ms,
                                    lead_ms,
                                    can_force,
                                    state,
                                    &activity,
                                )
                                .map(|start| (start.claim, None, start.previous))
                            }
                        })
                        .await;
                    let result = match claimed {
                        Ok((claim, deferred, previous)) => {
                            let published =
                                deferred.as_ref().map(|deferred| deferred.published.clone());
                            let deferred = deferred.map(|deferred| (site.clone(), deferred));
                            let pressed = this.update(cx, |app, cx| {
                                app.control_press(*typing, Some(claim.at), deferred, cx)
                            });
                            let sent = match pressed {
                                Ok(pressed) => pressed.await,
                                Err(_) => Err("muxel is shutting down".into()),
                            };
                            if release_claim_after_result(&sent)
                                && published
                                    .as_ref()
                                    .is_none_or(|published| published.load(Ordering::Acquire))
                            {
                                pending.on_interrupt(|| respond(sent.clone()));
                                cx.background_executor()
                                    .spawn(async move {
                                        restore_claim(&site, &claim, previous.as_ref())
                                    })
                                    .await;
                            }
                            sent
                        }
                        Err(error) => Err(error),
                    };
                    pending.answer(respond(result));
                })
                .detach();
            }
        }
    }

    pub(super) fn control_command(
        &mut self,
        command: Command,
        caller_instance_id: Option<Uuid>,
        task_launch_hash: Option<ctl::TaskLaunchHash>,
        cx: &mut Context<Self>,
    ) -> Answer {
        self.sync_control_approvals(cx);
        if let Command::NewStatus { request_id } = &command {
            return Answer::Now(self.control_approvals.status(*request_id));
        }
        // With outside control off, new-status and scoped task commands
        // can reach the app while a local task pane is live.
        if !self.settings.control_enabled && !command.is_task() {
            return Answer::Now(Err(ctl::creation_refusal(ErrorCode::ControlDisabled)));
        }
        // Known without an open workspace, and without a look at any pane.
        if matches!(command, Command::Capabilities) {
            return Answer::Now(Ok(ctl::capabilities()));
        }
        if let Command::Theme { request } = command {
            let selection = match request {
                ctl::ThemeRequest::Show => return Answer::Now(Ok(self.local_theme.status(cx))),
                ctl::ThemeRequest::Follow(choice) => Some(muxel_store::local_theme::Selection {
                    revision: Uuid::new_v4(),
                    choice,
                }),
                ctl::ThemeRequest::Clear => None,
            };
            return Answer::ChangeTheme {
                selection,
                generation: self.local_theme.begin_change(),
            };
        }
        if self.pending_inputs.departing()
            && matches!(
                command,
                Command::Send { .. } | Command::Keys { .. } | Command::Answer { .. }
            )
        {
            return Answer::Now(Err(departing()));
        }
        if matches!(&command, Command::New { .. })
            && self.settings.control_allow_new == ctl::CreationPolicy::Off
        {
            return Answer::Now(Err(ctl::creation_refusal(ErrorCode::CreationDisabled)));
        }
        if self.current_workspace.is_none() {
            return Answer::Now(Err(
                "no workspace is open in muxel yet: pick one in its workspace selector".into(),
            ));
        }
        let live: HashSet<Uuid> = self.workspace.instances.iter().map(|i| i.id).collect();
        self.control_turns.retain(|id, _| live.contains(id));
        let now = now_ms();
        match command {
            Command::New { project, options } => Answer::Open {
                project,
                options: Box::new(options),
            },
            Command::Open { project, url } => match self.control_new_destination(&project) {
                Ok(project) => Answer::Page {
                    project,
                    url,
                    caller: caller_instance_id,
                },
                Err(error) => Answer::Now(Err(error)),
            },
            Command::Close { agents, force } => {
                self.control_close_request(agents, force, caller_instance_id, cx)
            }
            Command::Capabilities | Command::Theme { .. } | Command::NewStatus { .. } => {
                unreachable!("handled before workspace lookup")
            }
            Command::Projects => Answer::Now(Ok(self.control_projects(cx))),
            Command::Panes { project } => self.control_panes(project.as_deref(), now, cx),
            Command::Label { agent, text } => Answer::Now(self.control_label(&agent, &text, cx)),
            Command::Status { agent: None } => {
                let agents: Vec<AgentInfo> = self
                    .control_instances()
                    .into_iter()
                    .map(|inst| self.control_status(inst, caller_instance_id, now, cx))
                    .collect();
                self.answer_with_sessions(agents, cx, |agents| json!({ "agents": agents }))
            }
            Command::Status { agent: Some(agent) } => {
                let info = self
                    .control_resolve(&agent)
                    .and_then(|iid| self.workspace.instance(iid).ok_or_else(just_closed))
                    .map(|inst| self.control_status(inst, caller_instance_id, now, cx));
                match info {
                    Ok(info) => {
                        self.answer_with_sessions(vec![info], cx, |agents| json!(agents[0]))
                    }
                    Err(error) => Answer::Now(Err(error)),
                }
            }
            Command::Show { agent, full } => match self.control_resolve(&agent) {
                Ok(iid) => self.control_show(iid, full, now, cx),
                Err(error) => Answer::Now(Err(error)),
            },
            Command::Screen { agent, lines } => match self.control_resolve(&agent) {
                Ok(iid) => self.control_screen(iid, lines, cx),
                Err(error) => Answer::Now(Err(error)),
            },
            Command::Send {
                agent,
                text,
                force,
                launch_id,
                session_id,
            } => match self.control_resolve_for_typing(&agent, caller_instance_id, force) {
                Ok(iid) => {
                    let pinned = session_id.is_some();
                    let looks = !force
                        && self
                            .terminal_view(iid)
                            .is_some_and(|view| view.read(cx).checks_sends());
                    if !pinned && !looks {
                        return typed(self.control_send(iid, text, force, launch_id, None, cx));
                    }
                    let send = move |app: &mut Self, in_flight, read, cx: &mut Context<Self>| {
                        let pin = session_id.map(|session_id| Pin { session_id, read });
                        let hold = Hold { in_flight, pin };
                        typed(app.control_send(iid, text, force, launch_id, Some(hold), cx))
                    };
                    match self.hold_send(iid, force, pinned, Box::new(send), cx) {
                        Ok(held) => Answer::Held(held),
                        Err(error) => Answer::Now(Err(error)),
                    }
                }
                Err(error) => Answer::Now(Err(error)),
            },
            Command::Answer {
                agent,
                option,
                force,
            } => typed(
                self.control_resolve_for_typing(&agent, caller_instance_id, force)
                    .and_then(|iid| self.control_answer(iid, &option, force, cx)),
            ),
            Command::Keys { agent, keys, force } => typed(
                self.control_resolve_for_typing(&agent, caller_instance_id, force)
                    .and_then(|iid| self.control_keys(iid, &keys, force, cx)),
            ),
            command @ (Command::TaskList
            | Command::TaskShow { .. }
            | Command::TaskTake { .. }
            | Command::TaskProgress { .. }) => Answer::Now(self.control_task(
                command,
                caller_instance_id,
                task_launch_hash,
                None,
                cx,
            )),
            command @ (Command::WorkflowList
            | Command::WorkflowStatus { .. }
            | Command::WorkflowRun { .. }
            | Command::WorkflowStop { .. }
            | Command::WorkflowEnable { .. }
            | Command::WorkflowPause { .. }) => Answer::Now(self.control_workflow(command, cx)),
        }
    }

    fn control_new_destination(&self, query: &str) -> CtlResult<Uuid> {
        let named: Vec<_> = self
            .workspace
            .projects
            .iter()
            .map(|p| (p.id, p.name.as_str()))
            .collect();
        ctl::resolve_project(query, &named, self.workspace.active_project)
    }

    // --- What is there ---------------------------------------------------------

    /// Every pane of every project: each project's layout in order, then any of
    /// its panes popped out into their own windows.
    pub(super) fn control_instances(&self) -> Vec<&Instance> {
        let mut out: Vec<&Instance> = Vec::new();
        for project in &self.workspace.projects {
            for iid in project.instances() {
                if let Some(inst) = self
                    .workspace
                    .instance(iid)
                    .filter(|_| !self.is_closing(iid))
                {
                    out.push(inst);
                }
            }
            for inst in &self.workspace.instances {
                if inst.project_id == project.id
                    && !self.is_closing(inst.id)
                    && self.popouts.contains_key(&inst.id)
                    && !out.iter().any(|o| o.id == inst.id)
                {
                    out.push(inst);
                }
            }
        }
        out
    }

    // An ended terminal can still have a view in the layout while its last
    // screen is on display. It cannot have just requested a new session.
    fn caller_running(&self, pane: Uuid, cx: &App) -> bool {
        !self.is_closing(pane)
            && self
                .terminal_view(pane)
                .is_some_and(|view| !view.read(cx).exited())
    }

    fn control_label(
        &mut self,
        agent: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        if self.pending_inputs.departing()
            || self.restart_in_progress()
            || self.confirm_quit
            || self.show_quit_confirm
            || self.workspace_busy.is_some()
        {
            return Err(departing());
        }
        let text = ctl::pane_label(text)?;
        let label = (!text.is_empty()).then_some(text);
        let iid = self.control_resolve(agent)?;
        if let Some(error) = self.closing_control_error(iid) {
            return Err(error);
        }
        let inst = self.workspace.instance_mut(iid).expect("resolved pane");
        if inst.label.as_deref() != label {
            let previous = std::mem::replace(&mut inst.label, label.map(str::to_owned));
            if !self.try_persist() {
                self.workspace
                    .instance_mut(iid)
                    .expect("resolved pane")
                    .label = previous;
                cx.notify();
                return Err("could not save the pane label to the workspace".into());
            }
            cx.notify();
        }
        let inst = self.workspace.instance(iid).expect("resolved pane");
        Ok(json!({
            "id": ctl::short_id(iid), "uuid": iid, "name": inst.display_name(), "label": inst.label
        }))
    }

    pub(super) fn control_resolve(&self, query: &str) -> CtlResult<Uuid> {
        self.control_resolver(self.active_instance)(query)
    }

    /// Build the list once for a command that names several panes.
    fn control_resolver(&self, focused: Option<Uuid>) -> impl Fn(&str) -> CtlResult<Uuid> + '_ {
        let mut instances = self.control_instances();
        instances.extend(
            self.workspace
                .instances
                .iter()
                .filter(|inst| self.is_closing(inst.id)),
        );
        let entries: Vec<AgentEntry> = instances
            .into_iter()
            .map(|inst| AgentEntry {
                id: inst.id,
                name: inst.name_without_label(),
                label: inst.label.as_deref(),
                project: self
                    .workspace
                    .project(inst.project_id)
                    .map_or("", |p| p.name.as_str()),
            })
            .collect();
        move |query| {
            if let Ok(iid) = Uuid::parse_str(query)
                && self.workspace.instance(iid).is_none()
            {
                return Err(ctl::Error::new(
                    ErrorCode::Exited,
                    "the pane has closed or is no longer in this workspace",
                ));
            }
            ctl::resolve_agent(query, &entries, focused)
        }
    }

    fn control_resolve_for_typing(
        &self,
        query: &str,
        caller_instance_id: Option<Uuid>,
        force: bool,
    ) -> CtlResult<Uuid> {
        let iid = self.control_resolve(query)?;
        if let Some(error) = self.closing_control_error(iid) {
            return Err(error);
        }
        ctl::check_self_target(caller_instance_id, iid, force)?;
        Ok(iid)
    }

    /// What a terminal pane is doing. `None` for editors, diffs and browsers.
    /// A program that hasn't drawn yet still counts as starting: a fresh Claude
    /// takes text typed that early but can drop the Enter after it.
    pub(super) fn control_state(&self, inst: &Instance, cx: &App) -> Option<AgentState> {
        let state = self.control_program_state(inst, cx)?;
        let undrawn = matches!(
            state,
            AgentState::Working | AgentState::Idle | AgentState::Blocked | AgentState::Done
        ) && self
            .launch_elapsed(inst.id)
            .is_some_and(|elapsed| elapsed <= STARTUP_WINDOW)
            && self
                .terminal_view(inst.id)
                .is_some_and(|view| !view.read(cx).has_visible_content());
        Some(if undrawn { AgentState::Starting } else { state })
    }

    /// What the pane's program itself is doing, drawn or not.
    fn control_program_state(&self, inst: &Instance, cx: &App) -> Option<AgentState> {
        if inst.kind != InstanceKind::Terminal {
            return None;
        }
        let id = inst.id;
        Some(if self.failed_launches.contains_key(&id) {
            AgentState::Failed
        } else if let Some(view) = self.terminal_view(id) {
            let view = view.read(cx);
            if self.reconnecting.contains_key(&id) {
                AgentState::Starting
            } else if view.exited() || view.ended_mid_turn() {
                // A turn cut off beside a tmux split will have no reply, so nobody
                // waiting for one may be told it finished.
                AgentState::Exited
            } else {
                runtime_control_state(view.runtime_snapshot(), view.session().binding_revision())
            }
        } else if self.terminal_launching.contains_key(&id) {
            AgentState::Starting
        } else {
            AgentState::NotRunning
        })
    }

    fn control_pane_numbers(&self, pid: Uuid) -> HashMap<Uuid, usize> {
        self.workspace
            .project(pid)
            .and_then(|p| p.layout.as_ref())
            .map(|layout| ctl::describe_layout(layout).1)
            .unwrap_or_default()
    }

    fn control_info_of(&self, iid: Uuid, now: i64, cx: &App) -> CtlResult<AgentInfo> {
        let inst = self.workspace.instance(iid).ok_or_else(just_closed)?;
        Ok(self.control_info(inst, now, cx))
    }

    /// `status`'s entry for `inst`: its fields, and what a send without options
    /// would get from the pane `caller`, or from outside muxel.
    fn control_status(
        &self,
        inst: &Instance,
        caller: Option<Uuid>,
        now: i64,
        cx: &App,
    ) -> AgentInfo {
        let mut info = self.control_info(inst, now, cx);
        info.send = (inst.kind == InstanceKind::Terminal).then(|| {
            ctl::check_self_target(caller, inst.id, false)
                .and_then(|()| self.control_writable(inst.id, cx))
                .and_then(|_| self.control_trust_guard(inst.id, false, cx))
                .and_then(|()| SendInFlight::check(inst.id))
                .and_then(|()| check_send_state(self.control_send_admission(inst.id, false, cx)))
                .into()
        });
        info
    }

    fn control_info(&self, inst: &Instance, now: i64, cx: &App) -> AgentInfo {
        let pane = self
            .control_pane_numbers(inst.project_id)
            .get(&inst.id)
            .copied();
        self.control_info_in(inst, pane, now, cx)
    }

    fn control_info_in(
        &self,
        inst: &Instance,
        pane: Option<usize>,
        now: i64,
        cx: &App,
    ) -> AgentInfo {
        let project = self.workspace.project(inst.project_id);
        let status = self.control_state(inst, cx);
        let preset = inst
            .preset_id
            .and_then(|id| self.presets.iter().find(|p| p.id == id))
            .or_else(|| self.presets.iter().find(|p| p.name == inst.preset));
        let model_flag = preset
            .and_then(|p| p.model_flag.clone())
            .unwrap_or_else(|| "--model".to_string());
        let root = project.map(|p| match &p.remote {
            Some(remote) => remote.remote_root.clone(),
            None => p.root_path.to_string_lossy().into_owned(),
        });
        let cwd = inst
            .working_directory()
            .map(|p| p.to_string_lossy().into_owned())
            .or(root);
        AgentInfo {
            id: ctl::short_id(inst.id),
            uuid: inst.id,
            name: inst.display_name().to_string(),
            label: inst.label.clone(),
            opened_by: inst.opened_by,
            opened_at: inst.opened_at,
            created_at: inst.created_at,
            project: project.map(|p| p.name.clone()).unwrap_or_default(),
            project_id: ctl::short_id(inst.project_id),
            kind: kind_name(inst.kind).to_string(),
            program: inst.program.clone(),
            preset: inst.preset.clone(),
            model: ctl::flag_value(&inst.args, &model_flag),
            is_agent: inst.kind == InstanceKind::Terminal
                && readaloud::is_agent_program(inst.program.as_deref()),
            status,
            blocked_by: (status == Some(AgentState::Blocked)
                && self
                    .terminal_view(inst.id)
                    .is_some_and(|view| view.read(cx).folder_trust_card()))
            .then_some(ctl::StartupBlockerKind::FolderTrust),
            status_since: ctl::status_since(&inst.activity),
            last_spoke_at: inst.activity.last_spoke_at(),
            is_unread: inst.activity.is_unread(),
            launch_id: ctl::launch_id(
                self.control_program_state(inst, cx),
                self.terminal_view(inst.id)
                    .map(|view| view.read(cx).session().id),
            ),
            // Can take a file read: see `answer_with_sessions`.
            session_id: None,
            send: None,
            awaiting_reply: self
                .control_turns
                .get(&inst.id)
                .is_some_and(|turn| turn.awaiting_reply(status, &inst.activity, now)),
            background: self
                .terminal_view(inst.id)
                .and_then(|view| view.read(cx).background_work()),
            turn_over: self.control_turn_over(inst, now, cx),
            startup_error: self
                .control_turns
                .get(&inst.id)
                .and_then(ControlTurn::startup_error),
            prompt_delivery: self.control_turns.get(&inst.id).and_then(|turn| {
                let startup = turn.startup.as_ref()?;
                let exact_draft = self.terminal_view(inst.id).is_some_and(|view| {
                    let view = view.read(cx);
                    startup.can_inspect_draft(view.session().id, view.session().input_rev())
                        && turn
                            .prompt
                            .as_ref()
                            .is_some_and(|prompt| view.prompt_in_composer(&prompt.text))
                });
                turn.prompt_delivery(&inst.id.to_string(), exact_draft, now)
            }),
            focused: self.active_instance == Some(inst.id),
            pane,
            worktree_branch: inst.worktree_branch.clone(),
            cwd,
            remote: project.is_some_and(|p| p.remote.is_some()),
        }
    }

    /// A project's own fields, shared by `projects` and `panes`.
    fn control_project_fields(&self, project: &Project) -> Value {
        let (path, remote) = match &project.remote {
            Some(remote) => (
                remote.remote_root.clone(),
                self.remotes
                    .iter()
                    .find(|h| h.id == remote.host_id)
                    .map(|h| h.name.clone()),
            ),
            None => (project.root_path.to_string_lossy().into_owned(), None),
        };
        json!({
            "id": ctl::short_id(project.id),
            "uuid": project.id,
            "name": project.name,
            "path": path,
            "remote": remote,
            "branch": self.project_branches.get(&project.id).cloned().flatten(),
            "active": self.workspace.active_project == Some(project.id),
        })
    }

    fn control_projects(&self, cx: &App) -> Value {
        let instances = self.control_instances();
        let projects: Vec<Value> = self
            .workspace
            .projects
            .iter()
            .map(|project| {
                let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
                let mut panes = 0;
                for inst in instances.iter().filter(|i| i.project_id == project.id) {
                    panes += 1;
                    if let Some(state) = self.control_state(inst, cx) {
                        *counts.entry(state_name(state)).or_default() += 1;
                    }
                }
                let mut value = self.control_project_fields(project);
                value["panes"] = json!(panes);
                value["status"] = json!(counts);
                value
            })
            .collect();
        json!({ "projects": projects })
    }

    fn control_panes(&self, project: Option<&str>, now: i64, cx: &App) -> Answer {
        let pids: Vec<Uuid> = match project {
            Some(query) => {
                let named: Vec<(Uuid, &str)> = self
                    .workspace
                    .projects
                    .iter()
                    .map(|p| (p.id, p.name.as_str()))
                    .collect();
                match ctl::resolve_project(query, &named, self.workspace.active_project) {
                    Ok(pid) => vec![pid],
                    Err(error) => return Answer::Now(Err(error)),
                }
            }
            None => self.workspace.projects.iter().map(|p| p.id).collect(),
        };
        let instances = self.control_instances();
        let mut projects = Vec::new();
        let mut agents: Vec<AgentInfo> = Vec::new();
        for pid in pids {
            let Some(project) = self.workspace.project(pid) else {
                continue;
            };
            let (layout, panes) = project
                .layout
                .as_ref()
                .map(ctl::describe_layout)
                .unwrap_or_default();
            let before = agents.len();
            agents.extend(
                instances
                    .iter()
                    .filter(|i| i.project_id == pid)
                    .map(|inst| self.control_info_in(inst, panes.get(&inst.id).copied(), now, cx)),
            );
            let mut value = self.control_project_fields(project);
            value["layout"] = layout;
            projects.push((value, agents.len() - before));
        }
        let focused = self.active_instance.map(ctl::short_id);
        self.answer_with_sessions(agents, cx, move |agents| {
            let mut agents = agents.into_iter();
            let projects: Vec<Value> = projects
                .into_iter()
                .map(|(mut value, count)| {
                    value["agents"] = json!(agents.by_ref().take(count).collect::<Vec<_>>());
                    value
                })
                .collect();
            json!({ "focused": focused, "projects": projects })
        })
    }

    // --- What an agent said ------------------------------------------------------

    fn control_show(&self, iid: Uuid, full: bool, now: i64, cx: &App) -> Answer {
        let info = match self.control_info_of(iid, now, cx) {
            Ok(info) => info,
            Err(error) => return Answer::Now(Err(error)),
        };
        let prompt = self
            .control_turns
            .get(&iid)
            .and_then(|turn| turn.prompt.as_ref());
        let sent = prompt.map(|prompt| prompt.text.clone());
        // Not a live terminal: nothing on screen to read.
        let Some(source) = self.reply_source(iid, cx) else {
            return Answer::Now(Ok(json!({
                "agent": info,
                "last_prompt": sent.map(|text| json!({ "text": text, "source": "muxel" })),
                "last_reply": null,
                "question": null,
            })));
        };
        let question = self
            .terminal_view(iid)
            .map(|view| view.read(cx))
            .filter(|_| info.status == Some(AgentState::Blocked))
            // The question there could be another program's.
            .filter(|view| !view.asks_out_of_sight())
            .and_then(TerminalView::pending_question);
        let scope = if full {
            ReadAloudScope::WholeTurn
        } else {
            ReadAloudScope::FinalMessage
        };
        let inst = self.workspace.instance(iid);
        let site = inst.and_then(|inst| self.control_claim_site(inst));
        let activity = inst.map(|inst| inst.activity.clone()).unwrap_or_default();
        let agents = vec![info];
        // As of the same moment as the screen.
        let conversations = self.conversations(&agents, cx);
        // What the agent said in an earlier conversation can still be on its
        // screen, and the prompt muxel sent last can be from an earlier launch.
        let session = self.terminal_view(iid).map(|view| view.read(cx).session());
        let on_screen = session.is_some_and(|session| session.in_first_conversation());
        let sent_here =
            on_screen && prompt.and_then(SentPrompt::launch) == session.map(|session| session.id);
        Answer::Sessions(Box::new(move || {
            let mut value = show_value(&agents[0], source, question, sent, scope);
            value["controller"] = match site.as_ref().map(read_claim) {
                Some(Ok(Some(claim))) => controller_value(&claim, &value, &activity),
                Some(Err(unanswered)) => json!({ "unknown": unanswered.to_string() }),
                Some(Ok(None)) | None => Value::Null,
            };
            let its_own = said_in_its_conversation(&value, on_screen, sent_here);
            // After the transcript, which can take a while.
            Sessions::read(agents, conversations, move |mut agents| {
                if !its_own {
                    agents[0].session_id = None;
                }
                value["agent"] = json!(agents[0]);
                value
            })
        }))
    }

    fn control_screen(&self, iid: Uuid, lines: Option<usize>, cx: &App) -> Answer {
        let lines = lines
            .unwrap_or(ctl::SCREEN_LINES)
            .clamp(1, ctl::SCREEN_LINES_MAX);
        // In tmux everything the pane shows, also what is beside the agent.
        let Some(text) = self
            .terminal_view(iid)
            .map(|view| view.read(cx).client_text(ctl::SCREEN_LINES_MAX))
        else {
            return Answer::Now(Err(
                "that pane isn't a running terminal, so it has no screen".into(),
            ));
        };
        let id = ctl::short_id(iid);
        Answer::Later(Box::new(move || {
            let kept: Vec<&str> = text.trim_end().lines().collect();
            let tail = kept[kept.len().saturating_sub(lines)..].join("\n");
            Ok(json!({ "agent": id, "text": tail }))
        }))
    }

    // --- Typing into an agent ----------------------------------------------------

    /// The session outside control may type into, or why it may not.
    pub(super) fn control_writable(&self, iid: Uuid, cx: &App) -> CtlResult<Arc<TerminalSession>> {
        if let Some(error) = self.closing_control_error(iid) {
            return Err(error);
        }
        // Admission checked this too, but delayed Enters and keys write later.
        if !self.settings.control_enabled {
            return Err(ctl::creation_refusal(ErrorCode::ControlDisabled));
        }
        let inst = self.workspace.instance(iid).ok_or_else(just_closed)?;
        let name = inst.display_name();
        if inst.kind != InstanceKind::Terminal {
            return Err(format!(
                "'{name}' is {} pane, not a terminal",
                match inst.kind {
                    InstanceKind::Editor => "an editor",
                    InstanceKind::Diff => "a diff",
                    _ => "a browser",
                }
            )
            .into());
        }
        // A failed agent launch leaves its saved program intact while a shell
        // runs instead. Check the current launch at every write, including the
        // delayed Enter/key callbacks, so a relaunch cannot retain an old grant.
        let fallback_shell = self
            .terminal_view(iid)
            .is_some_and(|view| view.read(cx).launch_error().is_some());
        control_program_writable(inst, self.settings.control_allow_shells, fallback_shell)?;
        let refuse = |code, message: String| Err(ctl::Error::new(code, message));
        // A program that hasn't drawn yet can be typed into. Unforced writes wait
        // for it at admission.
        match self.control_program_state(inst, cx) {
            Some(AgentState::Exited) => {
                return refuse(ErrorCode::Exited, format!("'{name}' has exited"));
            }
            Some(AgentState::Failed) => {
                return refuse(ErrorCode::NotRunning, format!("'{name}' failed to start"));
            }
            Some(AgentState::NotRunning) => {
                return refuse(
                    ErrorCode::NotRunning,
                    format!(
                        "'{name}' isn't running this session: the user has to open it in muxel"
                    ),
                );
            }
            Some(AgentState::Starting) => {
                return refuse(
                    ErrorCode::Starting,
                    format!("'{name}' is still starting: try again in a moment"),
                );
            }
            _ => {}
        }
        self.terminal_view(iid)
            .map(|view| view.read(cx).session().clone())
            .ok_or_else(|| {
                ctl::Error::new(ErrorCode::NotRunning, format!("'{name}' isn't running"))
            })
    }

    /// Where `inst`'s claim lives: its tmux session, on this machine or its host.
    /// `None` without tmux — a plain PTY is this muxel's alone.
    fn control_claim_site(&self, inst: &Instance) -> Option<ClaimSite> {
        if self
            .remote_host_for_instance(inst.id)
            .is_some_and(|host| !host.use_tmux(inst.use_tmux))
        {
            return None;
        }
        Some(ClaimSite {
            session: {
                let tmux = InstanceTmux::capture(inst)?;
                muxel_core::tmux::SessionTarget::new(tmux.recorded_session?, tmux.socket)
            },
            loc: self.repo_loc(inst.project_id)?,
        })
    }

    /// Hold a send to `iid` until its pane shows what the agent wrote and, if it's
    /// `pinned`, muxel has read which conversation the agent says it's in. Then do
    /// `then`. The pane is the send's from here on: of two that wait, both would find
    /// its input box empty.
    fn hold_send(
        &self,
        iid: Uuid,
        force: bool,
        pinned: bool,
        then: Box<OnCaughtUp>,
        cx: &App,
    ) -> CtlResult<HeldSend> {
        let session = self.control_writable(iid, cx)?;
        let in_flight = SendInFlight::begin(iid, force)?;
        let pending = self
            .pending_inputs
            .begin(PendingKind::CtlSend, Some(iid))
            .map_err(|_| departing())?;
        Ok(HeldSend {
            iid,
            in_flight,
            pending,
            input_epoch: session.input_epoch(),
            session,
            force,
            pinned,
            then,
        })
    }

    /// Typing into `iid`, checked against its state, with its claim site.
    fn control_typing(
        &self,
        iid: Uuid,
        input: Input,
        turn: Option<Turn>,
        force: bool,
        reply: Value,
        cx: &App,
    ) -> CtlResult<Typing> {
        let inst = self.workspace.instance(iid).ok_or_else(just_closed)?;
        let admitted = self.control_writable(iid, cx)?;
        let kind = match input {
            Input::Prompt(_) => PendingKind::CtlSend,
            Input::Keys { .. } => PendingKind::CtlKeys,
        };
        let pending = self
            .pending_inputs
            .begin(kind, Some(iid))
            .map_err(|_| departing())?;
        Ok(Typing {
            iid,
            pending,
            input_epoch: admitted.input_epoch(),
            admitted_launch: admitted.id,
            input,
            turn,
            site: self.control_claim_site(inst),
            state: self.control_admission_state(inst, cx),
            activity: inst.activity.clone(),
            force,
            launch_id: None,
            pin: None,
            in_flight: None,
            reply,
        })
    }

    /// A current-binding foreground turn beside listed work is over, unless a prompt
    /// sent since then hasn't started yet, whose reply this would pass off as the previous one.
    fn control_turn_over(&self, inst: &Instance, now: i64, cx: &App) -> bool {
        self.terminal_view(inst.id).is_some_and(|view| {
            let view = view.read(cx);
            background_turn_over(view.runtime_snapshot(), view.session().binding_revision())
        }) && !self
            .control_turns
            .get(&inst.id)
            .is_some_and(|turn| turn.awaiting_reply(Some(AgentState::Done), &inst.activity, now))
    }

    /// The state a prompt is admitted against, here and by a peer sharing the pane.
    fn control_admission_state(&self, inst: &Instance, cx: &App) -> Option<AgentState> {
        send_admission_state(
            self.control_state(inst, cx),
            self.terminal_view(inst.id)
                .filter(|view| {
                    let view = view.read(cx);
                    background_send_admitted(
                        view.runtime_snapshot(),
                        view.session().binding_revision(),
                    )
                })
                .map(|_| muxel_terminal::TerminalStatusReason::BackgroundWork),
        )
    }

    fn control_send_admission(&self, iid: Uuid, force: bool, cx: &App) -> SendAdmission {
        let inst = self.workspace.instance(iid);
        let state = inst.and_then(|inst| self.control_admission_state(inst, cx));
        let view = self.terminal_view(iid).map(|view| view.read(cx));
        let coverage = view.map(|view| view.runtime_snapshot().coverage);
        let just_submitted = inst.is_some_and(|inst| {
            self.control_turns.get(&iid).is_some_and(|turn| {
                just_submitted_turn(turn, coverage, state, &inst.activity, now_ms())
            })
        });
        SendAdmission {
            state,
            just_submitted,
            // Always None for an agent whose input box muxel has no reader for.
            refusal: view.filter(|_| !force).and_then(TerminalView::send_refusal),
            force,
        }
    }

    /// A folder-trust question is for a person: an unforced `send` or `answer`
    /// leaves it alone. `--force` is the caller's deliberate way through.
    fn control_trust_guard(&self, iid: Uuid, force: bool, cx: &App) -> CtlResult<()> {
        if force
            || !self
                .terminal_view(iid)
                .is_some_and(|view| view.read(cx).folder_trust_card())
        {
            return Ok(());
        }
        Err(ctl::Error::new(
            ErrorCode::Blocked,
            "the agent is asking whether to trust its folder, which is for a person to \
             answer in the pane (or pass --force to type anyway)",
        )
        .with_reason("folder_trust"))
    }

    /// Something can be over the `prompt` that an unforced `send` or a workflow just
    /// pasted, and Enter would pick an answer there. Only Claude and Codex are asked,
    /// since elsewhere the prompt itself can read as a question.
    pub(super) fn control_enter_guard(
        &self,
        iid: Uuid,
        prompt: &str,
        force: bool,
        cx: &App,
    ) -> CtlResult<()> {
        let view = self.terminal_view(iid).map(|view| view.read(cx));
        let Some(view) = view.filter(|view| !force && view.checks_sends()) else {
            return Ok(());
        };
        if let Some(refusal) = view.enter_refusal(prompt) {
            if refusal == SendRefusal::Working {
                return Err(ctl::Error::new(
                    ErrorCode::Working,
                    "Claude resumed work after the paste, so Enter was withheld. Don't send it \
                     again. Check `screen` once Claude finishes.",
                )
                .after_paste());
            }
            let agent = ctl::short_id(iid);
            return Err(ctl::Error::new(
                ErrorCode::Blocked,
                format!(
                    "the prompt was pasted into the agent but not sent: muxel can't see it in \
                     the input box, and something may have opened over it. Don't send it again. \
                     See `screen`, and once the prompt is there with nothing over it, press \
                     `keys {agent} enter`"
                ),
            )
            .with_reason(ctl::PROMPT_HIDDEN)
            .after_paste());
        }
        let instance = self.workspace.instance(iid);
        match instance.and_then(|instance| self.control_state(instance, cx)) {
            Some(AgentState::Blocked) => Err(ctl::Error::new(
                ErrorCode::Blocked,
                "the agent asked something after the paste, so Enter was withheld: see \
                 `show`, then `answer` it or press `keys`",
            )
            .after_paste()),
            _ => Ok(()),
        }
    }

    fn control_send(
        &mut self,
        iid: Uuid,
        text: String,
        force: bool,
        launch_id: Option<Uuid>,
        hold: Option<Hold>,
        cx: &mut Context<Self>,
    ) -> CtlResult<Typing> {
        let (in_flight, pin) = hold.map_or((None, None), |hold| (Some(hold.in_flight), hold.pin));
        let session = self.control_writable(iid, cx)?;
        ctl::check_launch_id(launch_id, Some(session.id))?;
        if let Some(pin) = &pin {
            self.check_pin_supported(iid, &session)?;
            self.check_pin(iid, pin, pin.read.as_ref(), cx)?;
        }
        if text.trim().is_empty() {
            return Err("nothing to send".into());
        }
        self.control_trust_guard(iid, force, cx)?;
        // Before anything else about the pane: until the other send's Enter is in,
        // its prompt in the input box is no leftover.
        let in_flight = in_flight.map_or_else(|| SendInFlight::begin(iid, force), Ok)?;
        check_send_state(self.control_send_admission(iid, force, cx))?;
        let turn = Turn {
            prompt: Some(SentPrompt::to(session.id, text.clone())),
            grace_ms: ctl::REPLY_GRACE_MS,
            // The turn starts at the Enter, not the paste: an agent that counts
            // typing echo as work must not look finished before it was sent.
            lead_ms: SUBMIT_DELAY_MS as i64,
        };
        // The paste boundary builds the receipt from the terminal it admits to.
        let typing =
            self.control_typing(iid, Input::Prompt(text), Some(turn), force, Value::Null, cx)?;
        Ok(Typing {
            launch_id,
            pin,
            in_flight: Some(in_flight),
            ..typing
        })
    }

    fn control_answer(
        &mut self,
        iid: Uuid,
        option: &str,
        force: bool,
        cx: &mut Context<Self>,
    ) -> CtlResult<Typing> {
        self.control_writable(iid, cx)?;
        self.control_trust_guard(iid, force, cx)?;
        let state = self
            .workspace
            .instance(iid)
            .and_then(|inst| self.control_state(inst, cx));
        if state == Some(AgentState::Starting) {
            return Err(ctl::Error::new(
                ErrorCode::Starting,
                "the agent hasn't drawn a question yet: `wait` for it",
            ));
        }
        if state != Some(AgentState::Blocked) {
            return Err(format!(
                "the agent isn't waiting on a question (it is {}): use `send` for a new prompt",
                state.map(state_name).unwrap_or_default()
            )
            .into());
        }
        let view = self.terminal_view(iid).map(|view| view.read(cx));
        if view.is_some_and(TerminalView::asks_out_of_sight) {
            return Err(
                "the agent asks something, but in tmux muxel can't tell whether the question on \
                 the screen is the agent's: bring the agent's own pane to the front in tmux and \
                 answer it there"
                    .into(),
            );
        }
        let question = view
            .and_then(TerminalView::pending_question)
            .ok_or("couldn't read the question")?;
        let key = option.trim().trim_end_matches(['.', ')']);
        let Some(picked) = question.options.iter().find(|o| o.key == key) else {
            return Err(if question.options.is_empty() {
                "the question has no numbered options: see `show` or `screen`, and use \
                 `keys` (for example `keys AGENT y`)"
                    .into()
            } else {
                let keys: Vec<&str> = question.options.iter().map(|o| o.key.as_str()).collect();
                format!(
                    "there is no option '{key}': pick one of {}",
                    keys.join(", ")
                )
                .into()
            });
        };
        let reply = json!({
            "answered": picked.key,
            "label": picked.label,
            "agent": ctl::short_id(iid),
        });
        let turn = Turn {
            prompt: None,
            grace_ms: ctl::ANSWER_GRACE_MS,
            lead_ms: 0,
        };
        let input = Input::Keys {
            presses: vec![(key.chars().map(ctl::Key::Char).collect(), false)],
            app_cursor: false,
            answers: true,
        };
        self.control_typing(iid, input, Some(turn), false, reply, cx)
    }

    fn control_keys(
        &mut self,
        iid: Uuid,
        keys: &[String],
        force: bool,
        cx: &mut Context<Self>,
    ) -> CtlResult<Typing> {
        let session = self.control_writable(iid, cx)?;
        let app_cursor = session.is_app_cursor_mode();
        let presses: Vec<(Vec<ctl::Key>, bool)> = keys
            .iter()
            .map(|key| {
                ctl::Key::parse(key)
                    .map(|parsed| (vec![parsed], ctl::key_submits(key)))
                    .ok_or_else(|| format!("unknown key '{key}'"))
            })
            .collect::<Result<_, _>>()?;
        let state = self
            .workspace
            .instance(iid)
            .and_then(|inst| self.control_state(inst, cx));
        if !force && state == Some(AgentState::Starting) {
            return Err(ctl::Error::new(
                ErrorCode::Starting,
                "the agent hasn't drawn anything yet, and an Enter sent now can be lost: \
                 `wait` for it, then press the keys (--force presses them anyway)",
            ));
        }
        let was_blocked = state == Some(AgentState::Blocked);
        let submits = presses.iter().any(|(_, submit)| *submit);
        let lead_ms = KEY_GAP_MS as i64 * presses.len().saturating_sub(1) as i64;
        // Answering a prompt, or submitting one, starts a turn `wait` should wait
        // for; other keys (esc, arrows) start none.
        let turn = if was_blocked {
            Some(ctl::ANSWER_GRACE_MS)
        } else if submits {
            Some(ctl::REPLY_GRACE_MS)
        } else {
            None
        }
        .map(|grace_ms| Turn {
            prompt: None,
            grace_ms,
            lead_ms,
        });
        let reply = json!({ "pressed": keys, "agent": ctl::short_id(iid) });
        let input = Input::Keys {
            presses,
            app_cursor,
            answers: false,
        };
        self.control_typing(iid, input, turn, false, reply, cx)
    }

    /// Type `typing` into its agent, and note the turn it starts at `at` (when a
    /// claim fixed it) or when its Enter lands. Known providers then get a
    /// bounded acceptance check; a writer receipt never proves consumption.
    fn control_press(
        &mut self,
        typing: Typing,
        at: Option<i64>,
        deferred: Option<(Arc<ClaimSite>, DeferredClaim)>,
        cx: &mut Context<Self>,
    ) -> Task<CtlResult<Value>> {
        // The pane may have closed while another muxel's claim was checked.
        if typing.pending.interrupted() {
            return Task::ready(Err(departing()));
        }
        // That can take so long that whoever asked was told it timed out.
        if typing.pending.caller_gone() {
            return Task::ready(Err("nobody is waiting for this any more".into()));
        }
        let session = match self.control_writable(typing.iid, cx) {
            Ok(session) => session,
            Err(error) => return Task::ready(Err(error)),
        };
        let Typing {
            iid,
            input_epoch,
            admitted_launch,
            turn,
            reply,
            launch_id,
            pin,
            force,
            in_flight,
            pending,
            ..
        } = typing;
        if let Err(error) = check_admitted(&session, admitted_launch, input_epoch) {
            return Task::ready(Err(error));
        }
        match typing.input {
            Input::Prompt(text) => {
                // This is the same UI update as local keyboard input and PTY
                // draining. Re-read after the asynchronous tmux claim settle.
                if let Some(pin) = &pin
                    && let Err(error) = self.check_pin(iid, pin, pin.read.as_ref(), cx)
                {
                    return Task::ready(Err(error));
                }
                let admission = self.control_send_admission(iid, force, cx);
                if let Err(error) = self.control_trust_guard(iid, force, cx) {
                    return Task::ready(Err(error));
                }
                let mut attempt = self
                    .terminal_view(iid)
                    .and_then(|view| view.read(cx).begin_prompt_submission(&text));
                let (mut reply, paste) =
                    match paste_prompt(&session, iid, &text, launch_id, admission) {
                        Ok(pasted) => pasted,
                        Err(error) => return Task::ready(Err(error)),
                    };
                let pasted = session.prompt_input_rev();
                if let Some(progress) = paste.queued_progress() {
                    pending.on_interrupt_with(move || match progress.departure_result() {
                        Some(Ok(())) => cancelled_enter_reply(),
                        Some(Err(error)) => ctl::Response::err(paste_failed(error)),
                        None => tmux_write_unconfirmed("the paste"),
                    });
                } else {
                    pending.on_interrupt(cancelled_enter_reply);
                }
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    // A paste through tmux is in only once tmux has run it.
                    // Until then there is no receipt and nothing to press
                    // Enter on. A direct paste is already in.
                    paste.finish().await.map_err(paste_failed)?;
                    pending.on_interrupt(cancelled_enter_reply);
                    // A forced claim goes up only over a paste that is in: one
                    // tmux refused typed nothing and leaves the earlier claim.
                    if let Some((site, deferred)) = deferred {
                        cx.background_executor()
                            .spawn(async move { publish_deferred_claim(&site, deferred) })
                            .await?;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(SUBMIT_DELAY_MS))
                        .await;
                    // A question or a change of conversation may be in output the pane
                    // hasn't parsed. An agent that never stops drawing isn't asking
                    // anything. `--force` goes into a question, but never into another
                    // conversation.
                    if pin.is_some() || (!force && attempt.is_some()) {
                        let ready = |view: &TerminalView| {
                            force || !view.checks_sends() || view.takes_enter(&text)
                        };
                        catch_up(&this, iid, &session, ready, cx).await;
                    }
                    // As late as it can be: the next update presses Enter.
                    let read = match &pin {
                        Some(_) => read_hook(&this, iid, cx).await,
                        None => None,
                    };
                    let enter = this.update(cx, |app, cx| -> CtlResult<ControlWrite> {
                        if pending.interrupted() {
                            return Err(departure_cancelled("this queued Enter").after_paste());
                        }
                        if !session.accepts_input_epoch(input_epoch) { return Err(ctl::Error::new(ErrorCode::InputChanged, "closing cancelled this queued Enter").after_paste()); }
                        // The question can draw after the paste went in.
                        let live = app.control_writable(iid, cx).and_then(|live| {
                            app.control_trust_guard(iid, force, cx).map(|()| live)
                        });
                        enter_verdict(live, &session, pasted, session.prompt_input_rev())?;
                        // So can any other question.
                        app.control_enter_guard(iid, &text, force, cx)?;
                        if let Some(pin) = &pin
                            && app.check_pin(iid, pin, read.as_ref(), cx).is_err()
                        {
                            return Err(ctl::left_conversation_after_paste(&pin.session_id));
                        }
                        if attempt.as_ref().is_some_and(|attempt| {
                            app.terminal_view(iid).is_none_or(|view| {
                                view.read(cx).observe_prompt_submission(attempt)
                                    == muxel_terminal::PromptSubmissionState::Interrupted
                            })
                        }) {
                            // It may have left and come back, with the paste in
                            // the conversation between.
                            return Err(pin.as_ref().map_or_else(
                                || ctl::Error::from("the provider conversation changed after the paste, so Enter was withheld: check its `screen`").after_paste(),
                                |pin| ctl::left_conversation_after_paste(&pin.session_id),
                            ));
                        }
                        // A status report confirms only a turn begun after
                        // this Enter, not one begun since the paste.
                        if let Some(attempt) = attempt.as_mut() {
                            attempt.enter_pressed();
                        }
                        let enter = press_prompt_enter(&session, pasted)?;
                        if let Some(progress) = enter.queued_progress() {
                            let receipt = reply.clone();
                            pending.on_interrupt_with(move || match progress.departure_result() {
                                Some(Ok(())) => interrupted_receipt(&receipt, 0),
                                Some(Err(error)) => ctl::Response::err(enter_failed(error)),
                                None => tmux_write_unconfirmed("Enter"),
                            });
                        } else {
                            pending.on_interrupt(|| interrupted_receipt(&reply, 0));
                        }
                        Ok(enter)
                    })
                    .unwrap_or_else(|_| Err(ctl::Error::from("muxel is shutting down").after_paste()))?;
                    // Note a turn whose Enter was admitted or may have landed
                    // before releasing the pane, even if tmux never answered.
                    finish_prompt_enter(enter, in_flight, || {
                        let _ = this.update(cx, |app, _| app.note_control_turn(iid, turn, now_ms()));
                    }).await?;
                    pending.on_interrupt(|| interrupted_receipt(&reply, 0));
                    // Claim timestamps predict settlement. Local wait starts
                    // at the actual Enter admission, never at the prediction.
                    let revision = this.update(cx, |_, _| {
                        session.input_rev()
                    });
                    // Enter is in. Whatever happens next, the reply is this
                    // receipt: an error would read as "Enter withheld".
                    let (Ok(mut revision), Some(attempt)) =
                        (revision, attempt.filter(|attempt| attempt.observable()))
                    else {
                        submission_receipt(&mut reply, None, 0);
                        return Ok(reply);
                    };
                    let started = std::time::Instant::now();
                    let mut confirmation = PromptConfirmation::new(&text);
                    let mut retries = 0_u8;
                    loop {
                        let action = this
                            .update(cx, |app, cx| -> Result<_, Unconfirmed> {
                                if pending.interrupted() || !session.accepts_input_epoch(input_epoch) { return Err(Unconfirmed::Interrupted); }
                                confirmation_verdict(
                                    app.control_writable(iid, cx),
                                    &session,
                                    revision,
                                    session.input_rev(),
                                )?;
                                let view = app.terminal_view(iid).ok_or(Unconfirmed::Interrupted)?;
                                let observation = view.read(cx).observe_prompt_submission(&attempt);
                                if observation == muxel_terminal::PromptSubmissionState::Interrupted {
                                    return Err(Unconfirmed::Interrupted);
                                }
                                let action = confirmation.observe(started.elapsed(), observation);
                                let retry = if action == PromptConfirmationAction::RetryEnter {
                                    // Recheck all input after the first Enter, including
                                    // pointer reports, before admitting a retry.
                                    if session.input_rev() != revision {
                                        return Err(Unconfirmed::Interrupted);
                                    }
                                    // Only Codex gets this retry, so there's
                                    // no hook file to read first.
                                    if let Some(pin) = &pin
                                        && app.check_pin(iid, pin, None, cx).is_err()
                                    {
                                        return Err(Unconfirmed::Interrupted);
                                    }
                                    Some(write_prompt_enter(&session).map_err(|_| Unconfirmed::Interrupted)?)
                                } else {
                                    None
                                };
                                Ok((action, retry))
                            })
                            .unwrap_or(Err(Unconfirmed::Interrupted));
                        let action = match action {
                            Ok((action, Some(retry))) => match retry.finish().await {
                                Ok(()) => {
                                    revision = session.input_rev();
                                    retries += 1;
                                    pending.on_interrupt(|| interrupted_receipt(&reply, retries));
                                    Ok(action)
                                }
                                // The retry may have been pressed.
                                Err(ControlWriteError::Unknown(_)) => {
                                    retries += 1;
                                    Err(Unconfirmed::RetryUnanswered)
                                }
                                Err(_) => Err(Unconfirmed::Interrupted),
                            },
                            Ok((action, None)) => Ok(action),
                            Err(stop) => Err(stop),
                        };
                        let outcome = match action {
                            Ok(PromptConfirmationAction::Confirmed) => Ok(()),
                            Ok(PromptConfirmationAction::Unconfirmed) => Err(Unconfirmed::TimedOut),
                            Ok(PromptConfirmationAction::Observe | PromptConfirmationAction::RetryEnter) => {
                                cx.background_executor()
                                    .timer(Duration::from_millis(SUBMISSION_POLL_MS))
                                    .await;
                                continue;
                            }
                            Err(stop) => Err(stop),
                        };
                        submission_receipt(&mut reply, Some(outcome), retries);
                        if outcome == Err(Unconfirmed::TimedOut) && retries == 0 {
                            let retained = this.update(cx, |app, cx| {
                                session.accepts_input_epoch(input_epoch)
                                    && confirmation_verdict(app.control_writable(iid, cx), &session, revision, session.input_rev()).is_ok()
                                    && app.terminal_view(iid).is_some_and(|view| {
                                        let view = view.read(cx);
                                            view.observe_prompt_submission(&attempt) == muxel_terminal::PromptSubmissionState::Retryable
                                            && view.prompt_in_composer(&text)
                                    })
                            }).unwrap_or(false);
                            if retained {
                                ctl::PromptDelivery::new(&iid.to_string(), ctl::PromptOutcome::PendingInComposer).apply(&mut reply);
                            }
                        }
                        return Ok(reply);
                    }
                })
            }
            Input::Keys {
                presses,
                app_cursor,
                answers,
            } => {
                debug_assert!(deferred.is_none(), "only forced prompts can defer a claim");
                let total = presses.len();
                let receipt = reply;
                let pressed = cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    for (i, (keys, submit)) in presses.into_iter().enumerate() {
                        if i > 0 {
                            cx.background_executor()
                                .timer(Duration::from_millis(KEY_GAP_MS))
                                .await;
                        }
                        // Recheck each key after its delay. A restarted pane
                        // must not receive input meant for its previous session.
                        let write = this
                            .update(cx, |app, cx| -> CtlResult<ControlWrite> {
                                if pending.interrupted() {
                                    return Err(departing());
                                }
                                let current_session = app.control_writable(iid, cx)?;
                                if !Arc::ptr_eq(&session, &current_session) {
                                    return Err(ctl::Error::new(
                                        ErrorCode::LaunchMismatch,
                                        "the pane restarted",
                                    ));
                                }
                                if !session.accepts_input_epoch(input_epoch) {
                                    return Err(ctl::Error::new(
                                        ErrorCode::InputChanged,
                                        "closing cancelled these queued keys",
                                    ));
                                }
                                // A press that submits is an Enter (`key_submits`).
                                // It goes as the submit, so the turn counts as
                                // submitted only once the Enter is taken. With no
                                // prompt of its own, it isn't a prompt submission.
                                let input = if submit {
                                    debug_assert!(keys == [ctl::Key::Enter]);
                                    ControlInput::SubmitKey
                                } else if answers {
                                    let session = session.tmux_session_id().map(String::from);
                                    ControlInput::Answer { keys, session }
                                } else {
                                    ControlInput::Keys { keys, app_cursor }
                                };
                                let write = session.control_write_tracked(input);
                                if let Some(progress) = write.queued_progress() {
                                    let receipt = receipt.clone();
                                    pending.on_interrupt_with(move || {
                                        match progress.departure_result() {
                                            Some(Ok(())) => after_key_press(&receipt, i + 1, total),
                                            Some(Err(error)) => ctl::Response::err(keys_stopped(
                                                keys_failed(error, i),
                                                i,
                                                total,
                                            )),
                                            None => tmux_write_unconfirmed(&format!(
                                                "key {} of {total} ({i} confirmed)",
                                                i + 1
                                            )),
                                        }
                                    });
                                } else if let Some(result) = write.ready() {
                                    pending.on_interrupt(|| match result {
                                        Ok(()) => after_key_press(&receipt, i + 1, total),
                                        Err(error) => ctl::Response::err(keys_stopped(
                                            keys_failed(error, i),
                                            i,
                                            total,
                                        )),
                                    });
                                }
                                Ok(write)
                            })
                            .unwrap_or_else(|_| Err("muxel is shutting down".into()));
                        let written = match write {
                            Ok(write) => {
                                write.finish().await.map_err(|error| keys_failed(error, i))
                            }
                            Err(error) => Err(error),
                        };
                        if let Err(error) = written {
                            return Err(keys_stopped(error, i, total));
                        }
                        pending.on_interrupt(|| after_key_press(&receipt, i + 1, total));
                    }
                    Ok(receipt)
                });
                let lead_ms = turn.as_ref().map_or(0, |turn| turn.lead_ms);
                self.note_control_turn(iid, turn, at.unwrap_or_else(|| now_ms() + lead_ms));
                // The reply says whether every key went in, through tmux or
                // straight to the PTY: either can stop between delayed presses.
                pressed
            }
        }
    }

    /// Remember the turn a prompt or answer typed through `muxel ctl` started, so
    /// `wait` knows which one it is waiting for.
    fn note_control_turn(&mut self, iid: Uuid, turn: Option<Turn>, sent_at: i64) {
        let Some(turn) = turn else { return };
        let entry = self.control_turns.entry(iid).or_insert(ControlTurn {
            prompt: None,
            sent_at,
            grace_ms: turn.grace_ms,
            startup: None,
        });
        // Keys can answer the card an agent holds its launch task behind. The
        // turn that follows is the task's.
        if turn.prompt.is_none()
            && let Some(startup) = &entry.startup
            && startup.with_the_agent()
        {
            startup.card_answered(sent_at);
            return;
        }
        if let Some(startup) = entry.startup.take() {
            startup.cancel();
        }
        entry.sent_at = sent_at;
        entry.grace_ms = turn.grace_ms;
        if turn.prompt.is_some() {
            entry.prompt = turn.prompt;
        }
    }

    pub(super) fn cancel_control_startup(&self, iid: Uuid) {
        if let Some(startup) = self
            .control_turns
            .get(&iid)
            .and_then(|turn| turn.startup.as_ref())
        {
            startup.cancel();
        }
    }

    /// The pane is launching again. In tmux that can find the same agent, still
    /// about to begin a task whose Enter went in. Any other agent never had it.
    pub(super) fn relaunch_control_startup(&self, iid: Uuid) {
        let may_still_begin = self
            .control_turns
            .get(&iid)
            .and_then(|turn| turn.startup.as_ref())
            .is_some_and(ctl::StartupTurn::may_still_begin);
        if may_still_begin && self.agent_may_live_in_tmux(iid) {
            self.cancel_control_startup(iid);
        } else {
            self.retire_control_startup(iid);
        }
    }

    /// Asking a host would block, so there a recorded session counts as alive.
    fn agent_may_live_in_tmux(&self, iid: Uuid) -> bool {
        let Some(instance) = self.workspace.instance(iid) else {
            return false;
        };
        let Some(name) = instance.tmux_session.clone() else {
            return false;
        };
        let socket = instance.tmux_socket.clone();
        self.remote_host_for_instance(iid).is_some()
            || integrations::tmux_session_exists(&muxel_core::tmux::SessionTarget::new(
                name, socket,
            ))
    }

    /// The agent that had the pane's startup task is gone.
    pub(super) fn retire_control_startup(&self, iid: Uuid) {
        if let Some(startup) = self
            .control_turns
            .get(&iid)
            .and_then(|turn| turn.startup.as_ref())
        {
            startup.retire();
        }
    }

    pub(super) fn claim_control_startup(&self, iid: Uuid) -> Option<ctl::StartupTurnOwner> {
        self.control_turns
            .get(&iid)
            .and_then(|turn| turn.startup.as_ref())?
            .claim()
    }

    /// Whether the launch `command_for` builds for `iid` will own its ctl task,
    /// asked before the command exists and without claiming: its reservation's
    /// pending owner, else one a claim would give now. The same owner
    /// [`control_launch_spec`] later receives, so a task this says no to is
    /// never typed and its launch is built without it.
    pub(super) fn control_startup_will_own(&self, iid: Uuid) -> bool {
        match self.terminal_launching.get(&iid) {
            Some(ticket) => ticket
                .startup
                .as_ref()
                .is_some_and(ctl::StartupTurnOwner::is_pending),
            None => self
                .control_turns
                .get(&iid)
                .and_then(|turn| turn.startup.as_ref())
                .is_some_and(ctl::StartupTurn::claimable),
        }
    }

    /// Continue a discovery reservation without replacing its generation or
    /// claiming a second startup owner for an already prepared launch.
    pub(super) fn claim_reserved_control_startup(&mut self, iid: Uuid, token: u64) {
        if !self
            .terminal_launching
            .get(&iid)
            .is_some_and(|ticket| ticket.token == token && ticket.startup.is_none())
        {
            return;
        }
        let startup = self.claim_control_startup(iid);
        self.terminal_launching.get_mut(&iid).unwrap().startup = startup;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptConfirmationAction {
    Observe,
    RetryEnter,
    Confirmed,
    Unconfirmed,
}

struct PromptConfirmation {
    confirm: Duration,
    retried_at: Option<Duration>,
}

impl PromptConfirmation {
    /// Watching for the receipt of `text`.
    fn new(text: &str) -> Self {
        let past_first = (text.chars().count() as u64).saturating_sub(1_000);
        let extra = past_first.div_ceil(1_000) * SUBMISSION_CONFIRM_PER_KCHAR_MS;
        Self {
            confirm: Duration::from_millis(
                (SUBMISSION_CONFIRM_MS + extra).min(SUBMISSION_CONFIRM_MAX_MS),
            ),
            retried_at: None,
        }
    }

    fn observe(
        &mut self,
        elapsed: Duration,
        observation: muxel_terminal::PromptSubmissionState,
    ) -> PromptConfirmationAction {
        use muxel_terminal::PromptSubmissionState;
        if observation == PromptSubmissionState::Accepted {
            return PromptConfirmationAction::Confirmed;
        }
        // A late retry still gets time to show its receipt.
        let confirm = self.confirm;
        let deadline = self.retried_at.map_or(confirm, |at| {
            confirm.max(at + Duration::from_millis(SUBMISSION_RETRY_GRACE_MS))
        });
        if elapsed >= deadline {
            return PromptConfirmationAction::Unconfirmed;
        }
        if elapsed >= Duration::from_millis(SUBMISSION_RETRY_MS)
            && self.retried_at.is_none()
            && observation == PromptSubmissionState::Retryable
        {
            self.retried_at = Some(elapsed);
            return PromptConfirmationAction::RetryEnter;
        }
        PromptConfirmationAction::Observe
    }
}

/// Why checking ended without a provider receipt. Enter was already admitted,
/// so each of these is reported in the receipt, never as an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unconfirmed {
    TimedOut,
    /// Other input reached the pane; no further Enter is sent.
    InputChanged,
    /// The pane closed, restarted, switched conversation or lost permission.
    Interrupted,
    /// tmux didn't answer whether it pressed the retry Enter, so it may have
    /// arrived; no further Enter is sent.
    RetryUnanswered,
}

impl Unconfirmed {
    fn code(self) -> &'static str {
        match self {
            Self::TimedOut => "timed_out",
            Self::InputChanged => "input_changed",
            Self::Interrupted => "interrupted",
            Self::RetryUnanswered => "retry_unanswered",
        }
    }
}

fn confirmation_verdict<T>(
    live: CtlResult<Arc<T>>,
    original: &Arc<T>,
    expected: u64,
    current: u64,
) -> Result<(), Unconfirmed> {
    if !live.as_ref().is_ok_and(|live| Arc::ptr_eq(live, original)) {
        return Err(Unconfirmed::Interrupted);
    }
    if current != expected {
        return Err(Unconfirmed::InputChanged);
    }
    Ok(())
}

/// `outcome` is `None` when this pane can show no receipt, so none was awaited.
fn submission_receipt(
    reply: &mut Value,
    outcome: Option<Result<(), Unconfirmed>>,
    enter_retries: u8,
) {
    let agent = reply["uuid"].as_str().or_else(|| reply["agent"].as_str());
    let proven = if outcome == Some(Ok(())) {
        ctl::PromptOutcome::Submitted
    } else {
        ctl::PromptOutcome::Unconfirmed
    };
    let mut delivery = ctl::PromptDelivery::new(agent.unwrap_or(""), proven);
    if agent.is_none() && proven != ctl::PromptOutcome::Submitted {
        delivery.next = Some("muxel ctl panes".into());
    }
    delivery.apply(reply);
    reply["submission_confirmed"] = outcome.map_or(Value::Null, |outcome| json!(outcome.is_ok()));
    reply["enter_retries"] = json!(enter_retries);
    if let Some(Err(reason)) = outcome {
        reply["unconfirmed_reason"] = json!(reason.code());
    }
}

fn typed(typing: CtlResult<Typing>) -> Answer {
    match typing {
        Ok(typing) => Answer::Type(Box::new(typing)),
        Err(error) => Answer::Now(Err(error)),
    }
}

fn departing() -> ctl::Error {
    ctl::Error::new(
        ErrorCode::Departing,
        "muxel is quitting or restarting; nothing was typed",
    )
}

/// Let a pane parse the output it has, for half a second at most: one without
/// focus does that up to 250 ms late. In that time its agent can also get `ready`: it
/// hides its cursor while it draws, say.
pub(super) async fn catch_up(
    this: &WeakEntity<MuxelApp>,
    iid: Uuid,
    session: &TerminalSession,
    ready: impl Fn(&TerminalView) -> bool,
    cx: &gpui::AsyncApp,
) {
    for _ in 0..20 {
        if !session.output_unparsed()
            && this
                .read_with(cx, |app, cx| {
                    app.terminal_view(iid)
                        .is_none_or(|view| ready(view.read(cx)))
                })
                .unwrap_or(true)
        {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
    }
}

/// Let the agent's input box show the last key or paste, for a `send` right after `keys`:
/// four seconds at most, as somebody can go on typing there.
async fn settle(this: &WeakEntity<MuxelApp>, iid: Uuid, cx: &gpui::AsyncApp) {
    for _ in 0..40 {
        let settling = this.read_with(cx, |app, cx| {
            app.terminal_view(iid)
                .is_some_and(|view| view.read(cx).input_settling())
        });
        if !settling.unwrap_or(false) {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

/// Whether input admitted to a pane's terminal earlier may still go to the one
/// it has now.
fn check_admitted(
    session: &TerminalSession,
    admitted_launch: Uuid,
    input_epoch: u64,
) -> CtlResult<()> {
    if session.id != admitted_launch {
        return Err(ctl::Error::new(
            ErrorCode::LaunchMismatch,
            "the queued input's terminal was replaced",
        ));
    }
    if !session.accepts_input_epoch(input_epoch) {
        return Err(ctl::Error::new(
            ErrorCode::InputChanged,
            "closing cancelled this queued input",
        ));
    }
    Ok(())
}

fn tmux_write_unconfirmed(step: &str) -> ctl::Response {
    ctl::Response::err(ctl::Error::new(
        ErrorCode::InputChanged,
        format!("muxel is quitting or restarting before tmux confirmed {step}. Check its `screen` before sending again"),
    ).after_paste())
}

fn departure_cancelled(what: &str) -> ctl::Error {
    ctl::Error::new(
        ErrorCode::InputChanged,
        format!("quitting or restarting muxel cancelled {what}"),
    )
}

fn cancelled_enter_reply() -> ctl::Response {
    ctl::Response::err(departure_cancelled("this queued Enter").after_paste())
}

fn after_key_press(receipt: &Value, pressed: usize, total: usize) -> ctl::Response {
    if pressed == total {
        ctl::Response::ok(receipt.clone())
    } else {
        ctl::Response::err(keys_stopped(departing(), pressed, total))
    }
}

fn interrupted_receipt(reply: &Value, retries: u8) -> ctl::Response {
    let mut reply = reply.clone();
    submission_receipt(&mut reply, Some(Err(Unconfirmed::Interrupted)), retries);
    ctl::Response::ok(reply)
}

fn enter_verdict<T>(
    live: CtlResult<Arc<T>>,
    pasted_into: &Arc<T>,
    pasted: u64,
    now: u64,
) -> CtlResult<()> {
    match live {
        Ok(live) if Arc::ptr_eq(&live, pasted_into) => {}
        Ok(_) => return Err(ctl::Error::from("the pane restarted after the prompt was pasted, so Enter wasn't pressed: check its `screen`").after_paste()),
        // Refusal codes promise nothing was typed, so a post-paste failure
        // drops its code; the reason and a closing pane's undo deadline still apply.
        Err(why) => return Err(ctl::Error { undo_until: why.undo_until, reason: why.reason.clone(), ..ctl::Error::from(format!("{why}; the prompt was pasted but Enter wasn't pressed: check its `screen`")) }.after_paste()),
    }
    if now != pasted {
        return Err(ctl::Error::new(
            ErrorCode::InputChanged,
            "local input changed after the prompt was pasted, so Enter wasn't pressed: check its `screen` before sending again",
        )
        .after_paste());
    }
    Ok(())
}

/// Paste `text` through the terminal's outside-control input. The receipt
/// belongs to the returned write: a direct paste is already admitted, while a
/// paste through tmux has run only once [`ControlWrite::finish`] succeeds, and
/// the receipt must not be sent before then.
fn paste_prompt(
    session: &Arc<TerminalSession>,
    pane: Uuid,
    text: &str,
    expected_launch: Option<Uuid>,
    admission: SendAdmission,
) -> CtlResult<(Value, ControlWrite)> {
    check_send_state(admission)?;
    ctl::check_launch_id(expected_launch, Some(session.id))?;
    let paste = session.control_write_tracked(ControlInput::Paste(text.to_string()));
    if let Some(Err(error)) = paste.ready() {
        return Err(paste_failed(error));
    }
    Ok((ctl::pasted_prompt_receipt(pane, session.id), paste))
}

/// Whether a failed request typed nothing, so its claim goes back to what was
/// there before. A failure that may have typed (`pasted: true`: after a paste
/// that may have gone in, or once a key may have) keeps it.
fn release_claim_after_result(result: &CtlResult<Value>) -> bool {
    result
        .as_ref()
        .err()
        .is_some_and(|error| error.pasted != Some(true))
}

/// Recheck for prompt input immediately before the first Enter.
fn press_prompt_enter(session: &Arc<TerminalSession>, pasted: u64) -> CtlResult<ControlWrite> {
    enter_verdict(
        Ok(session.clone()),
        session,
        pasted,
        session.prompt_input_rev(),
    )?;
    write_prompt_enter(session)
}

/// Through tmux, the Enter is admitted once [`ControlWrite::finish`] succeeds.
fn write_prompt_enter(session: &Arc<TerminalSession>) -> CtlResult<ControlWrite> {
    let enter = session.control_write_tracked(ControlInput::Submit);
    if let Some(Err(error)) = enter.ready() {
        return Err(enter_failed(error));
    }
    Ok(enter)
}

/// Wait until a prompt's Enter is in, then give back the pane its send held. A
/// direct Enter is in already; one through tmux is in only once tmux has taken
/// it, never when it was queued, since until then a later send's paste could
/// still land ahead of it and that Enter would submit both.
async fn finish_prompt_enter(
    enter: ControlWrite,
    in_flight: Option<SendInFlight>,
    note_turn: impl FnOnce(),
) -> CtlResult<()> {
    let entered = enter.finish().await;
    if entered.is_ok() || entered.as_ref().is_err_and(|error| error.may_have_typed()) {
        note_turn();
    }
    drop(in_flight);
    entered.map_err(enter_failed)
}

/// Why a prompt wasn't pasted. A paste that may have typed
/// ([`ControlWriteError::may_have_typed`]) fails with `pasted: true`; one tmux
/// refused, or that found no pane to go to, typed nothing.
fn paste_failed(error: ControlWriteError) -> ctl::Error {
    let typed = error.may_have_typed();
    let failed: ctl::Error = match error {
        ControlWriteError::Departing => departing(),
        ControlWriteError::InvalidInput(why) => ctl::Error::new(ErrorCode::UnsupportedInput, why),
        ControlWriteError::Closed(why) => format!(
            "couldn't finish pasting the prompt ({why}); input may be partial: check its `screen`"
        )
        .into(),
        ControlWriteError::Unresolved(why) => ctl::Error::new(
            ErrorCode::TmuxPaneUnresolved,
            format!("{why}. Nothing was typed"),
        ),
        ControlWriteError::InMode(why) => ctl::Error::new(ErrorCode::TmuxPaneInMode, why),
        ControlWriteError::Refused(_) => ctl::Error::new(
            ErrorCode::TmuxRefused,
            format!("couldn't paste the prompt through tmux: {error}"),
        ),
        ControlWriteError::Unknown(_) | ControlWriteError::Partial(_) => format!(
            "couldn't confirm the paste through tmux: {error}. Check its `screen` before sending again"
        )
        .into(),
    };
    if typed { failed.after_paste() } else { failed }
}

/// Why the Enter after a paste wasn't pressed. Its prompt is in, so every one
/// fails with `pasted: true`.
fn enter_failed(error: ControlWriteError) -> ctl::Error {
    ctl::Error::from(match error {
        ControlWriteError::Departing => return departure_cancelled("this queued Enter").after_paste(),
        ControlWriteError::InvalidInput(why) => why,
        ControlWriteError::Closed(why) => {
            format!("the prompt was pasted but Enter couldn't be admitted ({why}): check its `screen`")
        }
        ControlWriteError::Unresolved(why) | ControlWriteError::Refused(why) | ControlWriteError::InMode(why) => {
            format!("the prompt was pasted but tmux didn't press Enter ({why}): check its `screen`")
        }
        ControlWriteError::Unknown(why) | ControlWriteError::Partial(why) => format!(
            "the prompt was pasted but tmux didn't answer whether it pressed Enter ({why}): check its `screen` before sending again"
        ),
    })
    .after_paste()
}

/// A `keys` request that stopped at press `i` of `total`. Once earlier presses
/// went in it fails as `keys_partly_pressed` with `pasted: true`, whatever
/// stopped this one, so its claim stays (see [`release_claim_after_result`]):
/// a refusal's own code would say nothing was typed. A closing pane's undo
/// deadline still applies.
fn keys_stopped(error: ctl::Error, i: usize, total: usize) -> ctl::Error {
    if error.code == Some(ErrorCode::Departing) {
        if i == 0 {
            return error;
        }
        return ctl::Error::new(
            ErrorCode::InputChanged,
            format!("quitting or restarting muxel stopped these keys after {i} of {total} keys were pressed"),
        ).after_paste();
    }
    let message = format!(
        "{}; {i} of {total} keys were pressed before it",
        error.message
    );
    if i == 0 {
        return ctl::Error { message, ..error };
    }
    ctl::Error {
        undo_until: error.undo_until,
        ..ctl::Error::new(ErrorCode::KeysPartlyPressed, message)
    }
    .after_paste()
}

/// A failed key press, after `pressed_before` earlier presses went in. Once
/// any key of the request went in, the reply never says nothing was typed:
/// it is `keys_partly_pressed`, whatever stopped the rest. Whenever a key may
/// have gone in, it fails with `pasted: true`, so the claim stays.
fn keys_failed(error: ControlWriteError, pressed_before: usize) -> ctl::Error {
    if matches!(error, ControlWriteError::Departing) {
        return departing();
    }
    let typed = pressed_before > 0 || error.may_have_typed();
    let failed = if pressed_before > 0 || matches!(error, ControlWriteError::Partial(_)) {
        let then = match error {
            ControlWriteError::Departing => unreachable!(),
            ControlWriteError::InvalidInput(why) => why,
            ControlWriteError::Refused(why)
            | ControlWriteError::Unresolved(why)
            | ControlWriteError::InMode(why) => {
                format!("tmux refused the next ({why})")
            }
            ControlWriteError::Unknown(why) => format!(
                "tmux didn't answer for the next ({why}), so it may or may not have been pressed"
            ),
            ControlWriteError::Closed(why) => format!("the terminal's input closed ({why})"),
            ControlWriteError::Partial(why) => why,
        };
        ctl::Error::new(
            ErrorCode::KeysPartlyPressed,
            format!(
                "some keys were pressed, then {then}. Check its `screen` before pressing them again"
            ),
        )
    } else {
        match error {
            ControlWriteError::Unresolved(why) => {
                ctl::Error::new(ErrorCode::TmuxPaneUnresolved, why)
            }
            ControlWriteError::InMode(why) => ctl::Error::new(ErrorCode::TmuxPaneInMode, why),
            ControlWriteError::Refused(_) => ctl::Error::new(
                ErrorCode::TmuxRefused,
                format!("couldn't press a key through tmux: {error}"),
            ),
            ControlWriteError::Closed(why) => {
                format!("couldn't admit a key to the PTY writer: {why}").into()
            }
            error => format!("couldn't press a key through tmux: {error}").into(),
        }
    };
    if typed { failed.after_paste() } else { failed }
}

fn restore_claim(site: &ClaimSite, claim: &ctl::Claim, previous: Option<&ctl::Claim>) {
    restore_claim_with(
        claim,
        previous,
        |pattern, value| {
            if let Err(error) = integrations::restore_tmux_option_if(
                &site.loc,
                &site.session,
                ctl::CLAIM_OPTION,
                pattern,
                value,
            ) {
                log::warn!("muxel ctl: couldn't restore {}: {error:#}", site.session);
            }
        },
        |pattern| {
            if let Err(error) = integrations::unset_tmux_option_if(
                &site.loc,
                &site.session,
                ctl::CLAIM_OPTION,
                pattern,
            ) {
                log::warn!("muxel ctl: couldn't release {}: {error:#}", site.session);
            }
        },
    );
}

fn restore_claim_with(
    claim: &ctl::Claim,
    previous: Option<&ctl::Claim>,
    set_if: impl FnOnce(&str, &str),
    unset_if: impl FnOnce(&str),
) {
    let Some(nonce) = claim.nonce else { return };
    let pattern = ctl::Claim::pattern(&claim.owner, nonce);
    match previous {
        Some(previous) => set_if(&pattern, &previous.encode_tmux_command()),
        None => unset_if(&pattern),
    }
}

/// Without an answer nobody knows whether another muxel is using the agent, so nothing is
/// typed. A tmux that can't be reached at all has no say: typing then fails by itself.
impl From<integrations::TmuxUnanswered> for ctl::Error {
    fn from(unanswered: integrations::TmuxUnanswered) -> Self {
        ctl::Error::new(
            ErrorCode::TmuxRefused,
            format!(
                "{unanswered}, so muxel can't tell whether another muxel is using this agent. \
                 Nothing was typed: try again"
            ),
        )
        .with_reason("tmux_unanswered")
    }
}

fn read_claim(site: &ClaimSite) -> Result<Option<ctl::Claim>, integrations::TmuxUnanswered> {
    let value = integrations::tmux_option(&site.loc, &site.session, ctl::CLAIM_OPTION)?;
    Ok(value.and_then(|value| ctl::Claim::decode(&value)))
}

/// The claim tmux holds before typing. Where the write is conditional, an
/// unreadable value is first repaired so that it can be compared. A server
/// before tmux 2.6 can't compare, so its next write replaces whatever is
/// there, as earlier muxels did, and the readback decides.
fn read_claim_before_typing(site: &ClaimSite, writes: ClaimWrite) -> CtlResult<Option<ctl::Claim>> {
    match writes {
        ClaimWrite::Conditional => read_claim_for_admission(site),
        ClaimWrite::Unconditional => Ok(read_claim(site)?),
    }
}

fn read_claim_for_admission(site: &ClaimSite) -> CtlResult<Option<ctl::Claim>> {
    read_claim_for_admission_with(
        || {
            integrations::tmux_option(&site.loc, &site.session, ctl::CLAIM_OPTION)
                .map_err(ctl::Error::from)
        },
        |raw, normalized| {
            integrations::normalize_tmux_option_if_raw(
                &site.loc,
                &site.session,
                ctl::CLAIM_OPTION,
                raw,
                normalized,
            )
            .map_err(|error| {
                match error.downcast_ref::<integrations::TmuxUnanswered>() {
                    Some(unanswered) => ctl::Error::from(*unanswered),
                    None => ctl::Error::new(
                        ErrorCode::ClaimedElsewhere,
                        format!("couldn't repair a tmux claim before typing ({error:#})"),
                    ),
                }
            })
        },
    )
}

fn read_claim_for_admission_with(
    read: impl Fn() -> CtlResult<Option<String>>,
    normalize: impl Fn(&str, &str) -> CtlResult<()>,
) -> CtlResult<Option<ctl::Claim>> {
    let Some(raw) = read()? else {
        return Ok(None);
    };
    let decoded = ctl::Claim::decode(&raw);
    if decoded
        .as_ref()
        .is_some_and(|claim| claim.compare_pattern().is_some())
    {
        return Ok(decoded);
    }
    // Keep a readable claim's turn and grace when only its bytes are unsafe
    // for tmux's conditional pattern. For unreadable data, install a stale
    // marker so the normal conditional claim can serialize competing senders.
    let replacement = decoded.unwrap_or_else(|| ctl::Claim {
        owner: "muxel-repair".into(),
        host: "unknown".into(),
        at: 0,
        grace_ms: 0,
        nonce: Some(Uuid::new_v4()),
    });
    normalize(&raw, &replacement.encode_tmux_command())?;
    let current = read()?.ok_or_else(|| {
        ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            "the tmux claim could not be read after repair; no input was sent",
        )
    })?;
    if current == raw {
        return Err(ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            "the tmux claim could not be repaired; no input was sent",
        ));
    }
    let claim = ctl::Claim::decode(&current).ok_or_else(|| {
        ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            "another muxel changed the tmux claim during repair; no input was sent",
        )
    })?;
    if claim.compare_pattern().is_none() {
        return Err(ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            "the repaired tmux claim still cannot be compared safely; no input was sent",
        ));
    }
    Ok(Some(claim))
}

/// A forced send's claim, to publish after its paste: over the value it read
/// now, where tmux can compare, or over whatever is there on older tmux.
fn defer_forced_claim(site: &ClaimSite, grace_ms: i64, lead_ms: i64) -> CtlResult<DeferredClaim> {
    let writes = integrations::tmux_claim_write(&site.loc, &site.session)?;
    let observed = match writes {
        ClaimWrite::Conditional => {
            read_claim_for_admission(site)?;
            integrations::tmux_option(&site.loc, &site.session, ctl::CLAIM_OPTION)?
        }
        ClaimWrite::Unconditional => None,
    };
    deferred_claim(observed.as_deref(), grace_ms, lead_ms, writes)
}

fn deferred_claim(
    observed: Option<&str>,
    grace_ms: i64,
    lead_ms: i64,
    writes: ClaimWrite,
) -> CtlResult<DeferredClaim> {
    let expected_pattern = observed
        .filter(|_| writes == ClaimWrite::Conditional)
        .map(|value| {
            ctl::Claim::decode(value)
                .and_then(|claim| claim.compare_pattern())
                .ok_or_else(|| {
                    ctl::Error::new(
                        ErrorCode::ClaimedElsewhere,
                        "the existing tmux claim cannot be compared safely; no input was sent",
                    )
                })
        })
        .transpose()?;
    Ok(DeferredClaim {
        writes,
        expected_pattern,
        claim: ctl::Claim {
            owner: owner_id().to_string(),
            host: crate::control::local_hostname().to_string(),
            at: now_ms() + lead_ms,
            grace_ms,
            nonce: Some(Uuid::new_v4()),
        },
        published: Arc::new(AtomicBool::new(false)),
    })
}

/// Between a forced paste and its Enter: publish the claim and read it back
/// within one bounded deadline (see [`integrations::publish_tmux_claim_bounded`]).
fn publish_deferred_claim(site: &ClaimSite, deferred: DeferredClaim) -> CtlResult<()> {
    let writes = deferred.writes;
    publish_deferred_claim_with(deferred, |expected, claim| {
        integrations::publish_tmux_claim_bounded(
            &site.loc,
            &site.session,
            ctl::CLAIM_OPTION,
            writes,
            expected,
            &claim.encode_tmux_command(),
        )
        .map(|current| current.as_deref().and_then(ctl::Claim::decode))
        .map_err(|error| {
            ctl::Error::from(format!(
                "the prompt was pasted but its tmux claim could not be published ({error:#}); Enter was withheld: check `screen`"
            ))
            .after_paste()
        })
    })
}

/// `publish` writes the claim over the expected pattern and returns the claim
/// it reads back.
fn publish_deferred_claim_with(
    deferred: DeferredClaim,
    publish: impl FnOnce(Option<&str>, &ctl::Claim) -> CtlResult<Option<ctl::Claim>>,
) -> CtlResult<()> {
    let mut claim = deferred.claim;
    claim.at = now_ms() + SUBMIT_DELAY_MS as i64;
    let current = publish(deferred.expected_pattern.as_deref(), &claim)?;
    if !current.is_some_and(|current| current.same_turn(&claim)) {
        return Err(ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            "another muxel changed the tmux claim after the paste; Enter was withheld: check `screen`",
        )
        .after_paste());
    }
    deferred.published.store(true, Ordering::Release);
    Ok(())
}

/// Before typing into an agent whose tmux session other muxels may share: refuse
/// if any earlier turn with it is still open, then claim it for this one. A
/// conditional tmux write and readback keep a peer from claiming the same idle
/// pane between our read and write. The claim settles for twice the read's round
/// trip (at least [`CLAIM_SETTLE_MIN`]). A refusal that typed nothing (before the
/// paste, or a paste tmux refused) conditionally restores the earlier claim. A
/// prompt's local turn uses its actual Enter admission time.
///
/// If tmux cannot accept the write, typing proceeds without a shared claim.
/// If the write succeeds but readback cannot confirm it, or tmux leaves any of
/// this unanswered, typing is refused before paste. A claim whose write went
/// unanswered can be up all the same, and lapses by itself. A forced prompt
/// publishes its claim after paste instead. tmux before 2.6 can't write
/// conditionally ([`ClaimWrite::Unconditional`]); there the write replaces the
/// claim and only the readback picks one winner.
fn claim_agent(
    site: &ClaimSite,
    grace_ms: i64,
    lead_ms: i64,
    can_force: bool,
    state: Option<AgentState>,
    activity: &AgentActivity,
) -> CtlResult<ClaimStart> {
    let writes = integrations::tmux_claim_write(&site.loc, &site.session)?;
    claim_agent_with(
        ClaimAttempt {
            grace_ms,
            lead_ms,
            can_force,
            state,
            activity,
            writes,
        },
        || read_claim_before_typing(site, writes),
        |expected, claim| {
            let claimed = integrations::set_tmux_claim(
                &site.loc,
                &site.session,
                ctl::CLAIM_OPTION,
                writes,
                expected,
                &claim.encode_tmux_command(),
            );
            let Err(error) = claimed else {
                return Ok(true);
            };
            log::warn!("muxel ctl: couldn't claim {}: {error:#}", site.session);
            match error.downcast_ref::<integrations::TmuxUnanswered>() {
                Some(unanswered) => Err(ctl::Error::from(*unanswered)),
                None => Ok(false),
            }
        },
        std::thread::sleep,
    )
}

/// The shared claim sequence with I/O supplied by the tmux site. Tests can
/// replay a live same-owner claim without a tmux daemon or scheduler race.
struct ClaimAttempt<'a> {
    grace_ms: i64,
    lead_ms: i64,
    can_force: bool,
    state: Option<AgentState>,
    activity: &'a AgentActivity,
    writes: ClaimWrite,
}

fn claim_agent_with(
    attempt: ClaimAttempt<'_>,
    read: impl Fn() -> CtlResult<Option<ctl::Claim>>,
    write: impl Fn(Option<&str>, &ctl::Claim) -> CtlResult<bool>,
    settle_wait: impl Fn(Duration),
) -> CtlResult<ClaimStart> {
    let ClaimAttempt {
        grace_ms,
        lead_ms,
        can_force,
        state,
        activity,
        writes,
    } = attempt;
    let busy = |claim: &ctl::Claim, how: &str| {
        let hint = if can_force {
            "`wait` on the agent and try again (or pass --force to send anyway)"
        } else {
            "`wait` on the agent and try again"
        };
        ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            format!("muxel on {} {how}: {hint}", claim.host),
        )
    };
    let asked = Instant::now();
    let theirs = read()?;
    let settle = (asked.elapsed() * 2).max(CLAIM_SETTLE_MIN);
    if let Some(claim) = &theirs
        // Another muxel holds the full grace. Our own claim blocks only a
        // concurrent prompt while its paste/Enter may still be in flight.
        && (claim.owner != owner_id()
            || (can_force && now_ms() < claim.at + LOCAL_CLAIM_PENDING_MS))
        && ctl::awaiting_reply(Some(claim.at), claim.grace_ms, state, activity, now_ms())
    {
        let ago = (now_ms() - claim.at).max(0) / 1000;
        return Err(busy(
            claim,
            &format!("is using this agent (it typed into it {ago}s ago and that turn isn't over)"),
        ));
    }
    let at = now_ms() + settle.as_millis() as i64 + lead_ms;
    let mine = ctl::Claim {
        owner: owner_id().to_string(),
        host: crate::control::local_hostname().to_string(),
        at,
        grace_ms,
        nonce: Some(Uuid::new_v4()),
    };
    let expected_pattern = theirs
        .as_ref()
        .filter(|_| writes == ClaimWrite::Conditional)
        .map(|claim| {
            claim.compare_pattern().ok_or_else(|| {
                ctl::Error::new(
                    ErrorCode::ClaimedElsewhere,
                    "the existing tmux claim cannot be compared safely; no input was sent",
                )
            })
        })
        .transpose()?;
    if !write(expected_pattern.as_deref(), &mine)? {
        return Ok(ClaimStart {
            claim: ctl::Claim {
                at: now_ms() + lead_ms,
                ..mine
            },
            previous: None,
        });
    }
    settle_wait(settle);
    match read()? {
        Some(claim) if !claim.same_turn(&mine) => Err(busy(
            &claim,
            "started typing into this agent at the same moment",
        )),
        None => Err(ctl::Error::new(
            ErrorCode::ClaimedElsewhere,
            "the tmux claim could not be confirmed; no input was sent",
        )),
        Some(_) => Ok(ClaimStart {
            claim: mine,
            previous: theirs,
        }),
    }
}

/// `show`'s `controller`: which muxel last typed into the agent through `muxel
/// ctl`, and whether that turn is still open as far as this muxel can see.
fn controller_value(claim: &ctl::Claim, shown: &Value, activity: &AgentActivity) -> Value {
    let state: Option<AgentState> = serde_json::from_value(shown["agent"]["status"].clone()).ok();
    json!({
        "host": claim.host,
        "at": claim.at,
        "this_muxel": claim.owner == owner_id(),
        "turn_open": ctl::awaiting_reply(Some(claim.at), claim.grace_ms, state, activity, now_ms()),
    })
}

/// `show`'s reply, built off the UI thread: the last prompt and reply — from
/// Claude's transcript while it is the conversation on screen, otherwise from the
/// pane's text — and, for a blocked agent, the question on its screen.
fn show_value(
    info: &AgentInfo,
    source: ReplySource,
    question: Option<ctl::Question>,
    sent: Option<String>,
    scope: ReadAloudScope,
) -> Value {
    let (transcript, reply, reply_from) = match source.transcript_reply(scope) {
        Some((jsonl, reply)) => (Some(jsonl), Some(reply), "transcript"),
        None => (
            None,
            readaloud::reply_from_screen(&source.screen, scope),
            "screen",
        ),
    };
    let prompt = transcript
        .as_deref()
        .and_then(ctl::prompt_from_claude_transcript)
        .map(|text| (text, "transcript"))
        .or_else(|| readaloud::prompt_from_screen(&source.screen).map(|text| (text, "screen")))
        .or_else(|| sent.map(|text| (text, "muxel")));
    json!({
        "agent": info,
        "last_prompt": prompt.map(|(text, from)| json!({ "text": text, "source": from })),
        "last_reply": reply.map(|text| json!({ "text": text, "source": reply_from })),
        "question": question,
    })
}

/// Whether the prompt and the reply `show` found are sure to be from the
/// conversation the agent is in. Those from its own transcript always are, and
/// `on_screen` and `sent` say it of the other two sources.
fn said_in_its_conversation(shown: &Value, on_screen: bool, sent: bool) -> bool {
    ["last_prompt", "last_reply"]
        .iter()
        .all(|text| match shown[text]["source"].as_str() {
            None | Some("transcript") => true,
            Some("muxel") => sent,
            Some(_) => on_screen,
        })
}

#[cfg(test)]
mod prompt_submission_tests {
    use super::{
        ClaimAttempt, PromptConfirmation, PromptConfirmationAction, SendAdmission, SendInFlight,
        Unconfirmed, claim_agent_with, confirmation_verdict, deferred_claim, enter_verdict,
        just_submitted_turn, now_ms, owner_id, paste_prompt, press_prompt_enter,
        publish_deferred_claim_with, read_claim_for_admission_with, restore_claim_with,
        submission_receipt,
    };
    use muxel_core::{
        AgentActivity,
        control::{Claim, Error, ErrorCode},
        tmux::ClaimWrite,
    };
    use muxel_terminal::{CommandSpec, PromptSubmissionState, TerminalSession};
    use serde_json::json;
    use std::{
        cell::{Cell, RefCell},
        sync::Arc,
        time::Duration,
    };
    use uuid::Uuid;

    /// tmux's `#{m:pattern,value}`: fnmatch(3) without flags, where `*` also
    /// matches `|`. Claim patterns hold only `*` and literal characters.
    fn tmux_matches(pattern: &str, value: &str) -> bool {
        match pattern.split_once('*') {
            None => pattern == value,
            Some((head, tail)) => value.strip_prefix(head).is_some_and(|rest| {
                (0..=rest.len())
                    .filter(|at| rest.is_char_boundary(*at))
                    .any(|at| tmux_matches(tail, &rest[at..]))
            }),
        }
    }

    /// A turn held for its background work is over, so a prompt goes in. A turn
    /// actually running still refuses.
    #[test]
    fn send_goes_to_a_turn_held_only_for_its_background_work() {
        use muxel_terminal::TerminalStatusReason as Reason;
        let state =
            |reason| super::send_admission_state(Some(super::AgentState::Working), Some(reason));
        assert_eq!(state(Reason::BackgroundWork), Some(super::AgentState::Done));
        assert_eq!(
            state(Reason::ProgramStatus(None)),
            Some(super::AgentState::Working)
        );
        assert_eq!(
            state(Reason::ProviderScreen),
            Some(super::AgentState::Working)
        );
    }

    #[test]
    fn the_tmux_match_model_is_fnmatch_not_equality() {
        assert!(tmux_matches("v1|me|*|*|*|n*", "v1|me|h|1|2|n"));
        assert!(tmux_matches("v1|me|*|*|*|n*", "v1|me|h|1|2|n|later|fields"));
        assert!(tmux_matches("v1|me|*|*|*|n*", "v1|me|h|a|b|c|1|2|n"));
        assert!(!tmux_matches("v1|me|*|*|*|n", "v1|me|h|1|2|n|later"));
        assert!(!tmux_matches("v1|me|*|*|*|n*", "v1|you|h|1|2|n"));
        assert!(!tmux_matches("v1|me|*|*|*|n*", "v1|me|h|1|2|m"));
        assert!(tmux_matches("exact", "exact") && !tmux_matches("exact", "exact2"));
    }

    /// One tmux session option as the server holds it: raw text, which the
    /// conditional commands compare the way tmux 2.6+ does.
    #[derive(Default)]
    struct TmuxOption(RefCell<Option<String>>);

    impl TmuxOption {
        fn holding(claim: &Claim) -> Self {
            Self::raw(claim.encode_tmux_command())
        }

        fn raw(value: impl Into<String>) -> Self {
            Self(RefCell::new(Some(value.into())))
        }

        fn claim(&self) -> Option<Claim> {
            self.0.borrow().as_deref().and_then(Claim::decode)
        }

        fn put(&self, claim: &Claim) {
            *self.0.borrow_mut() = Some(claim.encode_tmux_command());
        }

        /// `set_option_if_args`: `#{==:#{@muxel-ctl},}` with no pattern,
        /// `#{m:pattern,#{@muxel-ctl}}` with one. True when the set ran.
        fn set_if(&self, expected: Option<&str>, value: &str) -> bool {
            let current = self.0.borrow().clone().unwrap_or_default();
            let holds = match expected {
                None => current.is_empty(),
                Some(pattern) => tmux_matches(pattern, &current),
            };
            if holds {
                *self.0.borrow_mut() = Some(value.to_string());
            }
            holds
        }
    }

    fn attempt(activity: &AgentActivity, writes: ClaimWrite) -> ClaimAttempt<'_> {
        ClaimAttempt {
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            lead_ms: 400,
            can_force: true,
            state: Some(super::AgentState::Idle),
            activity,
            writes,
        }
    }

    #[test]
    fn a_launch_guard_refuses_before_pasting_and_receipts_use_the_admitted_launch() {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn PTY");
        let pane = Uuid::new_v4();
        let before = session.input_rev();
        let admission = SendAdmission {
            state: Some(super::AgentState::Idle),
            just_submitted: false,
            refusal: None,
            force: false,
        };
        let refusal =
            paste_prompt(&session, pane, "prompt", Some(Uuid::new_v4()), admission).unwrap_err();
        assert_eq!(refusal.code, Some(ErrorCode::LaunchMismatch));
        assert_eq!(
            session.input_rev(),
            before,
            "a refused launch must type nothing"
        );
        let (receipt, paste) =
            paste_prompt(&session, pane, "prompt", Some(session.id), admission).unwrap();
        let revision = session.input_rev();
        session.kill();
        assert_eq!(
            paste.ready(),
            Some(Ok(())),
            "a direct paste is admitted at once"
        );
        assert_ne!(revision, before);
        assert_eq!(receipt["pasted"], true);
        assert_eq!(receipt["launch_id"], session.id.to_string());
    }

    /// A failed tmux step is an error, never a `"pasted": true` receipt, and
    /// says whether anything was typed.
    #[test]
    fn tmux_delivery_failures_say_whether_anything_was_typed() {
        use super::{enter_failed, keys_failed, paste_failed};
        use muxel_terminal::ControlWriteError;
        let gone = || ControlWriteError::Unresolved("the tmux pane %3 … is gone".into());
        let unresolved = paste_failed(gone());
        assert_eq!(unresolved.code, Some(ErrorCode::TmuxPaneUnresolved));
        assert!(
            unresolved.message.ends_with("Nothing was typed"),
            "{}",
            unresolved.message
        );
        assert_eq!(
            keys_failed(gone(), 0).code,
            Some(ErrorCode::TmuxPaneUnresolved)
        );
        // Once a key went in, a later refusal never reads as "nothing typed",
        // whether earlier presses went in or part of this one did.
        for (error, before) in [
            (gone(), 2),
            (ControlWriteError::Refused("lost server".into()), 1),
            (
                ControlWriteError::Partial("tmux refused the rest (x)".into()),
                0,
            ),
        ] {
            let partly = keys_failed(error, before);
            assert_eq!(partly.code, Some(ErrorCode::KeysPartlyPressed));
            assert!(
                !partly.message.contains("nothing was typed")
                    && partly.message.contains("`screen`"),
                "{}",
                partly.message
            );
        }

        let refused = paste_failed(ControlWriteError::Refused("target pane has exited".into()));
        assert!(
            refused.message.contains("nothing was typed"),
            "{}",
            refused.message
        );
        let reply = crate::control::failure_body(refused, crate::control::Task::Unsent);
        assert_eq!(
            reply["outcome"], "not_delivered",
            "a paste tmux refused typed nothing: {reply}"
        );
        assert_eq!(
            keys_failed(ControlWriteError::Refused("lost server".into()), 0).code,
            Some(ErrorCode::TmuxRefused)
        );
        let unknown = paste_failed(ControlWriteError::Unknown(
            "no answer within 10 seconds".into(),
        ));
        assert!(
            unknown.message.contains("may or may not have been typed")
                && unknown.message.contains("`screen`"),
            "{}",
            unknown.message
        );
        let enter = enter_failed(ControlWriteError::Refused("lost server".into()));
        assert!(
            enter
                .message
                .starts_with("the prompt was pasted but tmux didn't press Enter"),
            "{}",
            enter.message
        );
    }

    /// A failure that may have typed is `pasted: true` and keeps its claim; one
    /// that typed nothing (tmux refused it, or found no pane) releases it. Every
    /// Enter failure follows a paste.
    #[test]
    fn a_failure_that_may_have_typed_is_pasted_and_keeps_its_claim() {
        use super::{
            enter_failed, keys_failed, keys_stopped, paste_failed, release_claim_after_result,
        };
        use muxel_terminal::ControlWriteError;
        let kinds = || {
            [
                ControlWriteError::InMode("copy mode".into()),
                ControlWriteError::Closed("writer gone".into()),
                ControlWriteError::Unresolved("pane gone".into()),
                ControlWriteError::Refused("lost server".into()),
                ControlWriteError::Unknown("no answer within 10 seconds".into()),
                ControlWriteError::Partial("tmux refused the rest (x)".into()),
            ]
        };
        let releases = |error: muxel_core::control::Error| release_claim_after_result(&Err(error));
        for error in kinds() {
            let typed = error.may_have_typed();
            let paste = paste_failed(error.clone());
            assert_eq!(paste.pasted == Some(true), typed, "{error:?}");
            assert_eq!(releases(paste), !typed, "{error:?}");
            let enter = enter_failed(error.clone());
            assert_eq!(enter.pasted, Some(true), "{error:?}");
            assert!(!releases(enter), "{error:?}");
            // A first key that may have gone in keeps the claim, as does any
            // failure once an earlier key went in.
            assert_eq!(releases(keys_failed(error.clone(), 0)), !typed, "{error:?}");
            assert!(!releases(keys_failed(error, 1)));
        }
        // Not just tmux's failures: a refusal before a later key (the pane
        // restarted, say) keeps the claim once an earlier key went in.
        let restarted = || muxel_core::control::Error::from("the pane restarted");
        let first = keys_stopped(restarted(), 0, 3);
        assert_eq!(first.pasted, None);
        assert!(releases(first));
        let later = keys_stopped(restarted(), 2, 3);
        assert_eq!(later.pasted, Some(true));
        assert!(
            later
                .message
                .ends_with("2 of 3 keys were pressed before it"),
            "{}",
            later.message
        );
        assert!(!releases(later));
    }

    /// A refusal that stops keys after some went in must not keep its own
    /// code, which promises nothing was typed. One before the first keeps it.
    #[test]
    fn keys_refused_after_some_went_in_are_partly_pressed() {
        use super::keys_stopped;
        use muxel_core::control::{Error, ErrorCode};
        let deadline = 1_800_000_000_015;
        let first = keys_stopped(Error::closing(deadline), 0, 3);
        assert_eq!(first.code, Some(ErrorCode::Closing));
        assert_eq!(first.pasted, None);
        assert_eq!(first.undo_until, Some(deadline));
        let later = keys_stopped(Error::closing(deadline), 2, 3);
        assert_eq!(later.code, Some(ErrorCode::KeysPartlyPressed));
        assert_eq!(later.pasted, Some(true));
        assert_eq!(later.undo_until, Some(deadline));
        assert!(
            later
                .message
                .ends_with("2 of 3 keys were pressed before it")
        );
        for refusal in [
            ErrorCode::Starting,
            ErrorCode::Exited,
            ErrorCode::InputChanged,
        ] {
            let later = keys_stopped(Error::new(refusal, "no").with_reason("why"), 1, 2);
            assert_eq!(
                later.code,
                Some(ErrorCode::KeysPartlyPressed),
                "{refusal:?}"
            );
            assert_eq!(
                (later.reason, later.pasted),
                (None, Some(true)),
                "{refusal:?}"
            );
            assert_eq!(later.undo_until, None, "{refusal:?}");
        }
    }

    /// A terminal whose ctl input goes through a fake tmux. Its agent pane is
    /// `%7`, and each `send-keys` waits for the next answer on the returned
    /// sender: `true` presses it, `false` refuses it.
    fn tmux_routed_terminal() -> (
        Arc<TerminalSession>,
        muxel_terminal::PtyReceiver,
        std::sync::mpsc::Sender<Option<bool>>,
    ) {
        #[cfg(unix)]
        fn exit(code: i32) -> std::process::ExitStatus {
            <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(code << 8)
        }
        #[cfg(windows)]
        fn exit(code: i32) -> std::process::ExitStatus {
            <std::process::ExitStatus as std::os::windows::process::ExitStatusExt>::from_raw(
                code as u32,
            )
        }
        let output = |code, stdout: &str, stderr: &str| std::process::Output {
            status: exit(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let (answer, answers) = std::sync::mpsc::channel::<Option<bool>>();
        let answers = std::sync::Mutex::new(answers);
        let route = muxel_terminal::TmuxInputRoute::new(
            "muxel_p_1",
            true,
            move |args: &[String], _: Option<&[u8]>| {
                let args: Vec<String> = if args[0] == "if-shell" {
                    args.last()
                        .unwrap()
                        .split_whitespace()
                        .map(String::from)
                        .collect()
                } else {
                    args.to_vec()
                };
                Ok(match args[0].as_str() {
                    "list-panes" => output(0, "muxel_p_1:%7:1::3.4\n", ""),
                    "display-message" => output(0, "%7\n", ""),
                    "send-keys" => match answers.lock().unwrap().recv() {
                        Ok(Some(true)) => output(0, "", ""),
                        Ok(None) => {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "no answer",
                            ));
                        }
                        _ => output(1, "", "lost server\n"),
                    },
                    _ => output(0, "", ""),
                })
            },
        );
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, rx) =
            TerminalSession::spawn(spec.with_tmux_input(route), 80, 24).expect("spawn PTY");
        (session, rx, answer)
    }

    /// Poll `future` as the app's foreground task would, until it is done.
    fn drive<T>(future: impl std::future::Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let std::task::Poll::Ready(done) = future.as_mut().poll(&mut cx) {
                return done;
            }
            assert!(std::time::Instant::now() < deadline, "tmux never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Through tmux the Enter is a queued tmux command. The send holds its pane
    /// until tmux has taken that Enter, not merely queued it, so a second send's
    /// paste can't land ahead of it; a refused Enter gives the pane back.
    #[test]
    fn a_send_holds_its_pane_until_tmux_takes_its_enter() {
        use super::finish_prompt_enter;
        let (session, _rx, answer) = tmux_routed_terminal();
        let pane = Uuid::new_v4();
        let in_flight = SendInFlight::begin(pane, false).unwrap();
        let pasted = session.prompt_input_rev();
        let enter = press_prompt_enter(&session, pasted).unwrap();
        assert!(enter.is_queued());
        let mut finishing = std::pin::pin!(finish_prompt_enter(enter, Some(in_flight), || {}));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        // Give the worker time to run the Enter, which waits for its answer.
        std::thread::sleep(Duration::from_millis(50));
        assert!(finishing.as_mut().poll(&mut cx).is_pending());
        assert!(
            SendInFlight::begin(pane, false).is_err(),
            "the pane was released while tmux still had its Enter"
        );
        assert!(!session.has_submitted_turn());
        answer.send(Some(true)).unwrap();
        assert_eq!(drive(finishing), Ok(()));
        assert!(session.has_submitted_turn());
        drop(SendInFlight::begin(pane, false).expect("the Enter is in"));

        let in_flight = SendInFlight::begin(pane, false).unwrap();
        let enter = press_prompt_enter(&session, session.prompt_input_rev()).unwrap();
        answer.send(Some(false)).unwrap();
        let refused = drive(finish_prompt_enter(enter, Some(in_flight), || {
            panic!("a refused Enter must not note a turn")
        }))
        .unwrap_err();
        assert_eq!(refused.pasted, Some(true));
        assert!(SendInFlight::begin(pane, false).is_ok());
        session.kill();
    }

    #[test]
    fn an_unanswered_enter_guards_the_turn_before_releasing_the_pane() {
        let (session, _rx, answer) = tmux_routed_terminal();
        let pane = Uuid::new_v4();
        let in_flight = SendInFlight::begin(pane, false).unwrap();
        let enter = press_prompt_enter(&session, session.prompt_input_rev()).unwrap();
        answer.send(None).unwrap();
        let noted = std::cell::Cell::new(false);
        let result = drive(super::finish_prompt_enter(enter, Some(in_flight), || {
            assert!(SendInFlight::begin(pane, false).is_err());
            noted.set(true);
        }));
        assert!(
            noted.get(),
            "an Enter that may have landed must set just_submitted"
        );
        assert_eq!(result.unwrap_err().pasted, Some(true));
        assert!(SendInFlight::begin(pane, false).is_ok());
        session.kill();
    }

    #[test]
    fn copy_mode_is_retryable_only_before_any_input_went_in() {
        let mode = || muxel_terminal::ControlWriteError::InMode("copy mode".into());
        let paste = super::paste_failed(mode());
        assert_eq!(
            (paste.code, paste.pasted),
            (Some(ErrorCode::TmuxPaneInMode), None)
        );
        let enter = super::enter_failed(mode());
        assert_eq!((enter.code, enter.pasted), (None, Some(true)));
        let first = super::keys_failed(mode(), 0);
        assert_eq!(
            (first.code, first.pasted),
            (Some(ErrorCode::TmuxPaneInMode), None)
        );
        let later = super::keys_failed(mode(), 1);
        assert_eq!(
            (later.code, later.pasted),
            (Some(ErrorCode::KeysPartlyPressed), Some(true))
        );
    }

    #[test]
    fn paste_rechecks_working_after_claim_settle() {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn PTY");
        let before = session.input_rev();
        let refused = paste_prompt(
            &session,
            Uuid::new_v4(),
            "late prompt",
            None,
            SendAdmission {
                state: Some(super::AgentState::Working),
                just_submitted: false,
                refusal: None,
                force: false,
            },
        )
        .unwrap_err();
        assert_eq!(refused.code, Some(ErrorCode::Working));
        assert_eq!(
            session.input_rev(),
            before,
            "late working state typed bytes"
        );
        session.kill();
    }

    #[cfg(windows)]
    #[test]
    fn control_press_rechecks_before_paste_and_leaves_forced_claim_unpublished() {
        use gpui::AppContext as _;
        use muxel_core::{Instance, Project};
        use muxel_terminal::{TerminalLaunch, TerminalView};
        use std::time::{Instant, SystemTime};

        super::super::popout_lifecycle_tests::with_app(|cx, window| {
            let (session, before, result, rx_forced, published) = window
                .update(cx, |app, window, cx| {
                    let root = muxel_store::data_dir().unwrap().join("control-paste");
                    std::fs::create_dir_all(&root).unwrap();
                    let project = app.workspace.add_project(Project::new("control", root));
                    let mut instance = Instance::shell(project);
                    instance.program = Some("cmd.exe".into());
                    instance.args = vec!["/D".into(), "/Q".into(), "/K".into()];
                    instance.tmux_session = Some("isolated-test-claim".into());
                    let pane = instance.id;
                    let spec = CommandSpec::program("cmd.exe", instance.args.clone());
                    app.workspace.add_instance(instance);
                    app.settings.control_enabled = true;
                    app.settings.control_allow_shells = true;
                    let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                    let session = view.read(cx).session().clone();
                    app.terminals.insert(pane, view);
                    app.control_turns.insert(
                        pane,
                        super::ControlTurn {
                            prompt: None,
                            sent_at: super::now_ms(),
                            grace_ms: muxel_core::control::REPLY_GRACE_MS,
                            startup: None,
                        },
                    );
                    assert!(
                        !app.control_send_admission(pane, false, cx).just_submitted,
                        "activity-only panes cannot leave later sends in a blind grace"
                    );
                    let typing = app
                        .control_typing(
                            pane,
                            super::Input::Prompt("late prompt".into()),
                            Some(super::Turn {
                                prompt: None,
                                grace_ms: muxel_core::control::REPLY_GRACE_MS,
                                lead_ms: 0,
                            }),
                            false,
                            serde_json::Value::Null,
                            cx,
                        )
                        .unwrap();
                    let before = session.input_rev();
                    let now = SystemTime::now();
                    session.provider_switched(now, now);
                    let pressed = app.control_press(typing, None, None, cx);
                    let (tx, rx) = std::sync::mpsc::channel();
                    cx.spawn(async move |_, _| {
                        tx.send(pressed.await).unwrap();
                    })
                    .detach();
                    let old = muxel_core::control::Claim {
                        owner: "peer".into(),
                        host: "peer".into(),
                        at: super::now_ms(),
                        grace_ms: muxel_core::control::REPLY_GRACE_MS,
                        nonce: Some(Uuid::new_v4()),
                    };
                    let deferred = super::deferred_claim(
                        Some(&old.encode()),
                        muxel_core::control::REPLY_GRACE_MS,
                        super::SUBMIT_DELAY_MS as i64,
                        ClaimWrite::Conditional,
                    )
                    .unwrap();
                    let published = deferred.published.clone();
                    let site = app
                        .control_claim_site(app.workspace.instance(pane).unwrap())
                        .unwrap();
                    let mut forced = app
                        .control_typing(
                            pane,
                            super::Input::Prompt("forced prompt".into()),
                            None,
                            true,
                            serde_json::Value::Null,
                            cx,
                        )
                        .unwrap();
                    forced.launch_id = Some(Uuid::new_v4());
                    let refused =
                        app.control_press(forced, None, Some((Arc::new(site), deferred)), cx);
                    let (tx_forced, rx_forced) = std::sync::mpsc::channel();
                    cx.spawn(async move |_, _| {
                        tx_forced.send(refused.await).unwrap();
                    })
                    .detach();
                    (session, before, rx, rx_forced, published)
                })
                .unwrap();
            cx.run_until_parked();
            let refused = result.try_recv().unwrap();
            assert_eq!(refused.as_ref().unwrap_err().code, Some(ErrorCode::Working));
            assert!(super::release_claim_after_result(&refused));
            let forced = rx_forced.try_recv().unwrap();
            assert_eq!(
                forced.as_ref().unwrap_err().code,
                Some(ErrorCode::LaunchMismatch)
            );
            assert!(!published.load(std::sync::atomic::Ordering::Acquire));
            assert_eq!(session.input_rev(), before, "late state wrote input");
        });
    }

    #[cfg(windows)]
    #[test]
    fn control_send_submits_after_hover() {
        check_send_after_mouse_report(
            |s| s.report_mouse_motion(1, 0, None, false, false, false),
            true,
        );
    }

    #[cfg(windows)]
    #[test]
    fn control_send_withholds_enter_after_button_press() {
        check_send_after_mouse_report(
            |s| s.report_mouse_button(1, 0, 1, true, false, false, false),
            false,
        );
    }

    #[cfg(windows)]
    #[test]
    fn control_send_withholds_enter_after_button_release() {
        check_send_after_mouse_report(
            |s| s.report_mouse_button(1, 0, 1, false, false, false, false),
            false,
        );
    }

    #[cfg(windows)]
    #[test]
    fn control_send_withholds_enter_after_drag() {
        check_send_after_mouse_report(
            |s| s.report_mouse_motion(1, 0, Some(0), false, false, false),
            false,
        );
    }

    #[cfg(windows)]
    #[test]
    fn control_send_withholds_enter_after_wheel_report() {
        check_send_after_mouse_report(
            |s| {
                s.scroll_wheel(20.0, 20.0, 1, 0);
            },
            false,
        );
    }

    #[cfg(windows)]
    fn check_send_after_mouse_report(report: impl FnOnce(&TerminalSession), expect_submit: bool) {
        use gpui::AppContext as _;
        use muxel_core::{Instance, Project};
        use muxel_terminal::{TerminalLaunch, TerminalView};
        use std::time::Instant;

        super::super::popout_lifecycle_tests::with_app(|cx, window| {
            let (pane, session, sent) = window
                .update(cx, |app, window, cx| {
                    let root = muxel_store::data_dir().unwrap().join("control-in-flight");
                    std::fs::create_dir_all(&root).unwrap();
                    let project = app.workspace.add_project(Project::new("control", root));
                    let mut instance = Instance::shell(project);
                    instance.program = Some("cmd.exe".into());
                    instance.args = vec!["/D".into(), "/Q".into(), "/K".into()];
                    let pane = instance.id;
                    let spec = CommandSpec::program("cmd.exe", instance.args.clone());
                    app.workspace.add_instance(instance);
                    app.settings.control_enabled = true;
                    app.settings.control_allow_shells = true;
                    let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                    let session = view.read(cx).session().clone();
                    session.process_probe_output(b"\x1b[?1003h\x1b[?1006h");
                    session.report_mouse_motion(0, 0, None, false, false, false);
                    app.terminals.insert(pane, view);
                    // A fresh shell pane can report Working, which only
                    // `--force` passes. A forced send still takes the marker.
                    let first = app
                        .control_send(pane, "first".into(), true, None, None, cx)
                        .unwrap();
                    let second = SendInFlight::begin(pane, false).unwrap_err();
                    assert_eq!(second.code, Some(ErrorCode::ClaimedElsewhere));
                    let pressed = app.control_press(first, None, None, cx);
                    let (tx, rx) = std::sync::mpsc::channel();
                    cx.spawn(async move |_, _| {
                        tx.send(pressed.await).unwrap();
                    })
                    .detach();
                    (pane, session, rx)
                })
                .unwrap();
            cx.run_until_parked();
            assert!(
                SendInFlight::begin(pane, false).is_err(),
                "the pasted prompt released its pane before Enter"
            );
            let pasted = session.input_rev();
            report(&session);
            assert_eq!(session.input_rev(), pasted + 1, "muxel recorded the report");
            cx.executor()
                .advance_clock(Duration::from_millis(super::SUBMIT_DELAY_MS));
            cx.run_until_parked();
            let sent = sent.try_recv().expect("the send finished");
            if expect_submit {
                assert!(sent.is_ok(), "{sent:?}");
            } else {
                let error = sent.expect_err("the report should have withheld Enter");
                assert_eq!(error.code, Some(ErrorCode::InputChanged));
                assert_eq!(error.pasted, Some(true));
            }
            assert_eq!(session.has_submitted_turn(), expect_submit);
            assert!(SendInFlight::begin(pane, false).is_ok());
        });
    }

    /// A refusal made before anything was typed carries a code, so a `send`
    /// that met one reads `not_delivered`, not `unconfirmed`.
    #[cfg(windows)]
    #[test]
    fn refusals_before_any_input_carry_a_code() {
        use crate::control::{Task, failure_body};
        use gpui::AppContext as _;
        use muxel_core::{AgentPreset, Instance, Project};
        use muxel_terminal::{TerminalLaunch, TerminalView};
        use std::os::windows::process::ExitStatusExt as _;
        use std::time::Instant;

        let args: Vec<String> = vec!["/D".into(), "/Q".into(), "/K".into()];
        let cmd = || CommandSpec::program("cmd.exe", args.clone());
        super::super::popout_lifecycle_tests::with_app(|cx, window| {
            let (refused, later) = window
                .update(cx, |app, window, cx| {
                    let root = muxel_store::data_dir().unwrap().join("control-refusals");
                    std::fs::create_dir_all(&root).unwrap();
                    let project = app.workspace.add_project(Project::new("control", root));
                    app.settings.control_enabled = true;
                    app.settings.control_allow_shells = false;
                    let cmd_pane = || {
                        let mut instance = Instance::shell(project);
                        instance.program = Some("cmd.exe".into());
                        instance.args = args.clone();
                        instance
                    };
                    let mut show = |instance: Instance, launch: TerminalLaunch| {
                        let pane = instance.id;
                        app.workspace.add_instance(instance);
                        let view = cx
                            .new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                        app.terminals.insert(pane, view);
                        pane
                    };
                    let shell = show(cmd_pane(), TerminalLaunch::spawn(cmd(), (80, 24)).unwrap());
                    // An agent whose program is missing: a shell runs instead.
                    let agent = Instance::from_preset(project, &AgentPreset::codex());
                    let missing = std::env::temp_dir()
                        .join(format!("muxel-missing-agent-{}", Uuid::new_v4()))
                        .join("codex.exe");
                    let spec = super::control_launch_spec(
                        Some(&agent),
                        None,
                        None,
                        CommandSpec::program(missing.to_string_lossy().into_owned(), vec![]),
                    );
                    let launch =
                        TerminalLaunch::spawn_for_instance(spec, (80, 24), agent.id).unwrap();
                    let fallback = show(agent, launch);
                    // A shell whose keys go through tmux, which reports
                    // whether they went in.
                    let route = muxel_terminal::TmuxInputRoute::new(
                        "muxel_p_1",
                        true,
                        |command: &[String], _: Option<&[u8]>| {
                            let stdout = match command[0].as_str() {
                                "list-panes" => "muxel_p_1:%7:1::3.4\n",
                                "display-message" => "%7\n",
                                _ => "",
                            };
                            Ok(std::process::Output {
                                status: std::process::ExitStatus::from_raw(0),
                                stdout: stdout.as_bytes().to_vec(),
                                stderr: Vec::new(),
                            })
                        },
                    );
                    let tmux = show(
                        cmd_pane(),
                        TerminalLaunch::spawn(cmd().with_tmux_input(route), (80, 24)).unwrap(),
                    );

                    let refused = [shell, fallback].map(|pane| {
                        app.control_send(pane, "dir".into(), true, None, None, cx)
                            .err()
                            .expect("typing refused")
                    });

                    app.settings.control_allow_shells = true;
                    // The pane closes after the send is taken in, before
                    // its paste.
                    let typing = app
                        .control_send(shell, "dir".into(), true, None, None, cx)
                        .expect("the send is taken in");
                    app.workspace.remove_instance_meta(shell);
                    let closed = app.control_press(typing, None, None, cx);
                    // The pane restarts after the keys are taken in, before
                    // the first is pressed.
                    let typing = app
                        .control_keys(tmux, &["x".into()], false, cx)
                        .expect("the keys are taken in");
                    let restarted = app.control_press(typing, None, None, cx);
                    let view = cx.new(|cx| {
                        let launch = TerminalLaunch::spawn(cmd(), (80, 24)).unwrap();
                        TerminalView::new(launch, tmux, Instant::now(), window, cx)
                    });
                    if let Some(old) = app.terminals.insert(tmux, view) {
                        old.read(cx).session().kill();
                    }
                    let (tx, rx) = std::sync::mpsc::channel();
                    cx.spawn(async move |_, _| {
                        tx.send((closed.await, restarted.await)).unwrap();
                    })
                    .detach();
                    (refused, rx)
                })
                .unwrap();
            cx.run_until_parked();
            let (closed, restarted) = later.try_recv().expect("both finished");
            let [shell, fallback] = refused;
            let closed = closed.expect_err("a closed pane takes no input");
            let restarted = restarted.expect_err("a restarted pane takes no queued keys");
            assert_eq!(
                [&shell, &fallback, &closed, &restarted].map(|error| error.code),
                [
                    Some(ErrorCode::CommandPermissionRequired),
                    Some(ErrorCode::NotRunning),
                    Some(ErrorCode::Exited),
                    Some(ErrorCode::LaunchMismatch),
                ],
                "{shell} | {fallback} | {closed} | {restarted}"
            );
            for refusal in [shell, fallback, closed] {
                let reply = failure_body(refusal, Task::Unsent);
                assert_eq!(reply["outcome"], "not_delivered", "{reply}");
            }
        });
    }

    /// A pane can restart between the delayed presses of one `keys` request.
    /// Written straight to the PTY, as through tmux, the reply waits for the
    /// last press and says how many went in before it stopped.
    #[cfg(windows)]
    #[test]
    fn direct_keys_reply_after_the_last_press_and_report_a_restart_between_presses() {
        use gpui::AppContext as _;
        use muxel_core::{Instance, Project};
        use muxel_terminal::{TerminalLaunch, TerminalView};
        use std::time::Instant;

        super::super::popout_lifecycle_tests::with_app(|cx, window| {
            let args: Vec<String> = vec!["/D".into(), "/Q".into(), "/K".into()];
            let spec = CommandSpec::program("cmd.exe", args.clone());
            let (pane, session, pressed) = window
                .update(cx, |app, window, cx| {
                    let root = muxel_store::data_dir().unwrap().join("control-keys");
                    std::fs::create_dir_all(&root).unwrap();
                    let project = app.workspace.add_project(Project::new("control", root));
                    let mut instance = Instance::shell(project);
                    instance.program = Some("cmd.exe".into());
                    instance.args = args.clone();
                    let pane = instance.id;
                    app.workspace.add_instance(instance);
                    app.settings.control_enabled = true;
                    app.settings.control_allow_shells = true;
                    let launch = TerminalLaunch::spawn(spec.clone(), (80, 24)).unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                    let session = view.read(cx).session().clone();
                    app.terminals.insert(pane, view);
                    let typing = app
                        .control_keys(pane, &["x".into(), "enter".into()], false, cx)
                        .unwrap();
                    let pressed = app.control_press(typing, None, None, cx);
                    let (tx, rx) = std::sync::mpsc::channel();
                    cx.spawn(async move |_, _| {
                        tx.send(pressed.await).unwrap();
                    })
                    .detach();
                    (pane, session, rx)
                })
                .unwrap();
            // `x` goes at once; the Enter waits for the gap between presses.
            cx.run_until_parked();
            assert!(
                pressed.try_recv().is_err(),
                "the reply came before the Enter was pressed"
            );
            let replacement = window
                .update(cx, |app, window, cx| {
                    let launch = TerminalLaunch::spawn(spec.clone(), (80, 24)).unwrap();
                    let view =
                        cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                    let replacement = view.read(cx).session().clone();
                    app.terminals.insert(pane, view);
                    replacement
                })
                .unwrap();
            let untouched = replacement.input_rev();
            cx.executor()
                .advance_clock(Duration::from_millis(super::KEY_GAP_MS));
            cx.run_until_parked();
            let error = pressed
                .try_recv()
                .expect("no reply after the last press")
                .expect_err("the Enter went to the restarted pane");
            assert_eq!(error.code, Some(ErrorCode::KeysPartlyPressed), "{error:?}");
            assert_eq!(error.pasted, Some(true), "{error:?}");
            assert!(error.message.contains("1 of 2 keys"), "{error:?}");
            assert_eq!(
                replacement.input_rev(),
                untouched,
                "the new launch took a key"
            );
            session.kill();
            replacement.kill();
        });
    }

    #[test]
    fn a_prompt_enter_is_withheld_after_intervening_input() {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn PTY");
        let check_edit = |edit: fn(&TerminalSession)| {
            session.paste("a prompt");
            let pasted = session.prompt_input_rev();
            edit(&session);
            let error = press_prompt_enter(&session, pasted).unwrap_err();
            assert_eq!(error.code, Some(ErrorCode::InputChanged));
            assert_eq!(error.pasted, Some(true));
            assert!(!session.has_submitted_turn());
            assert_eq!(
                session.prompt_input_rev(),
                pasted + 1,
                "only the edit was written"
            );
        };
        check_edit(|session| session.write_user_input(b"x"));
        check_edit(|session| session.paste("another paste"));
        session.kill();
    }

    #[test]
    fn a_successful_prompt_enter_notifies_runtime_and_leaves_the_next_key_as_draft() {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn PTY");
        let events = session.runtime_events();
        session.paste("prompt");
        let pasted = session.prompt_input_rev();
        let (before_enter, draft) = session.input_snapshot();
        assert!(draft);
        assert!(events.is_empty());

        let entered = press_prompt_enter(&session, pasted).map(|enter| enter.ready());
        let submitted = session.input_snapshot();
        let notified = events.try_recv();
        let has_submitted = session.has_submitted_turn();
        session.try_write_input(b"x").unwrap();
        let next_draft = session.input_snapshot();
        session.kill();

        assert_eq!(entered, Ok(Some(Ok(()))));
        assert_eq!(submitted, (before_enter + 1, false));
        assert_eq!(notified, Ok(()));
        assert!(has_submitted);
        assert_eq!(next_draft, (before_enter + 2, true));
        assert!(events.is_empty(), "ordinary typing must not submit a turn");
    }

    #[test]
    fn enter_rejects_closed_or_replaced_panes_and_accepts_unchanged_input() {
        let original = Arc::new(1_u8);
        assert_eq!(enter_verdict(Ok(original.clone()), &original, 7, 7), Ok(()));
        let closed = enter_verdict(Err("closed".into()), &original, 7, 7).unwrap_err();
        assert_eq!(
            closed.code, None,
            "a post-paste failure must not imply nothing was typed"
        );
        let replaced = enter_verdict(Ok(Arc::new(1)), &original, 7, 7).unwrap_err();
        assert_eq!(replaced.code, None);
        let changed = enter_verdict(Ok(original.clone()), &original, 7, 8).unwrap_err();
        assert_eq!(changed.code, Some(ErrorCode::InputChanged));
    }

    #[test]
    fn post_paste_refusals_drop_their_code_but_keep_the_undo_deadline() {
        let session = Arc::new(1_u8);
        let deadline = 1_800_000_000_015;
        let closing = enter_verdict(
            Err(muxel_core::control::Error::closing(deadline)),
            &session,
            7,
            7,
        )
        .unwrap_err();
        assert_eq!(
            closing.code, None,
            "a refusal code would say nothing was typed"
        );
        assert_eq!(closing.reason, None);
        assert_eq!(closing.pasted, Some(true));
        assert_eq!(closing.undo_until, Some(deadline));
        let starting = enter_verdict(
            Err(
                muxel_core::control::Error::new(ErrorCode::Starting, "starting")
                    .with_reason("launching"),
            ),
            &session,
            7,
            7,
        )
        .unwrap_err();
        assert_eq!(starting.code, None);
        assert_eq!(starting.reason.as_deref(), Some("launching"));
        assert_eq!(starting.pasted, Some(true));
        assert_eq!(starting.undo_until, None);
        let wire = serde_json::to_value(muxel_core::control::Response::err(closing)).unwrap();
        assert!(wire.get("code").is_none());
        assert_eq!(wire["pasted"], true);
        assert_eq!(wire["undo_until"], deadline);
    }

    #[test]
    fn post_paste_failures_carry_pasted_field() {
        let session = Arc::new(1_u8);
        let error = enter_verdict(Ok(Arc::new(1)), &session, 7, 7).unwrap_err();
        let response = muxel_core::control::Response::err(error);
        assert_eq!(serde_json::to_value(response).unwrap()["pasted"], true);

        // The final #106 contract reports failures after Enter in a successful
        // receipt. A withheld Enter is still an error with pasted input.
        let error = enter_verdict(Ok(session.clone()), &session, 7, 8).unwrap_err();
        let response = muxel_core::control::Response::err(error);
        assert_eq!(serde_json::to_value(response).unwrap()["pasted"], true);
    }

    #[test]
    fn claim_survives_failure_after_enter_admitted() {
        // A failure after paste and before Enter keeps the shared claim. Once
        // Enter lands, #106 returns a successful receipt instead of an error.
        let failure = muxel_core::control::Error::new(ErrorCode::InputChanged, "Enter withheld")
            .after_paste();
        assert!(!super::release_claim_after_result(&Err(failure)));
        let before_paste =
            muxel_core::control::Error::new(ErrorCode::Working, "the agent is working");
        assert!(super::release_claim_after_result(&Err(before_paste)));
        assert!(!super::release_claim_after_result(&Ok(
            json!({"pasted": true})
        )));
    }

    #[test]
    fn ordinary_send_claims_before_it_can_paste_over_a_stale_claim() {
        let old = muxel_core::control::Claim {
            owner: owner_id().to_string(),
            host: "local".into(),
            at: now_ms() - 10_000,
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let stored = TmuxOption::holding(&old);
        let writes = Cell::new(0);
        let activity = AgentActivity::default();
        let started = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            |expected, claim| {
                assert_eq!(expected, old.compare_pattern().as_deref());
                writes.set(writes.get() + 1);
                assert!(stored.set_if(expected, &claim.encode_tmux_command()));
                Ok(true)
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(writes.get(), 1, "ordinary send must claim before paste");
        assert!(stored.claim().unwrap().same_turn(&started.claim));
    }

    #[test]
    fn own_claim_does_not_block_keys_or_answer() {
        let own = muxel_core::control::Claim {
            owner: owner_id().to_string(),
            host: "local".into(),
            at: now_ms(),
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let stored = RefCell::new(Some(own.clone()));
        for grace_ms in [
            muxel_core::control::REPLY_GRACE_MS,
            muxel_core::control::ANSWER_GRACE_MS,
        ] {
            let result = claim_agent_with(
                ClaimAttempt {
                    grace_ms,
                    lead_ms: 0,
                    can_force: false,
                    state: Some(super::AgentState::Blocked),
                    activity: &AgentActivity::default(),
                    writes: ClaimWrite::Conditional,
                },
                || Ok(stored.borrow().clone()),
                |_, claim| {
                    *stored.borrow_mut() = Some(claim.clone());
                    Ok(true)
                },
                |_| {},
            );
            assert!(
                result.is_ok(),
                "own claim blocked keys or answer: {result:?}"
            );
        }
    }

    #[test]
    fn any_unreadable_or_uncomparable_claim_is_conditionally_repaired() {
        let no_nonce = muxel_core::control::Claim {
            owner: "peer".into(),
            host: "desk'name".into(),
            at: 100,
            grace_ms: 30_000,
            nonce: None,
        };
        assert!(no_nonce.compare_pattern().is_none());
        for raw in [
            "\"v1\\174me\\174desk\\17410\\17430000\"".to_string(),
            "v1174me174desk1741017430000".to_string(),
            "unrecognized".to_string(),
            no_nonce.encode(),
        ] {
            let stored = RefCell::new(Some(raw.clone()));
            let repairs = Cell::new(0);
            let result = read_claim_for_admission_with(
                || Ok(stored.borrow().clone()),
                |expected, normalized| {
                    assert_eq!(expected, raw);
                    repairs.set(repairs.get() + 1);
                    *stored.borrow_mut() = Some(normalized.to_string());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(repairs.get(), 1, "raw claim was not repaired: {raw}");
            assert!(result.is_some_and(|claim| claim.compare_pattern().is_some()));
            assert!(
                deferred_claim(
                    stored.borrow().as_deref(),
                    30_000,
                    400,
                    ClaimWrite::Conditional
                )
                .is_ok(),
                "--force could not publish after repair: {raw}"
            );
        }
    }

    #[test]
    fn working_after_control_grace_is_not_just_submitted() {
        let turn = super::ControlTurn {
            prompt: None,
            sent_at: 1_000,
            grace_ms: 5_000,
            startup: None,
        };
        let coverage = Some(muxel_terminal::TerminalStatusCoverage::ProviderVisible);
        let activity = AgentActivity::default();
        assert!(just_submitted_turn(
            &turn,
            coverage,
            Some(super::AgentState::Working),
            &activity,
            5_999
        ));
        assert!(!just_submitted_turn(
            &turn,
            coverage,
            Some(super::AgentState::Working),
            &activity,
            6_000
        ));
    }

    #[test]
    fn submitted_startup_turn_stops_being_just_submitted_at_grace_deadline() {
        let turn = super::ControlTurn::startup("startup prompt".into());
        let owner = turn.startup.as_ref().unwrap().claim().unwrap();
        owner.submitted(1_000, Uuid::nil());
        let grace = muxel_core::control::REPLY_GRACE_MS;
        let activity = AgentActivity::default();
        assert!(just_submitted_turn(
            &turn,
            None,
            Some(super::AgentState::Working),
            &activity,
            1_000 + grace - 1,
        ));
        assert!(!just_submitted_turn(
            &turn,
            None,
            Some(super::AgentState::Working),
            &activity,
            1_000 + grace,
        ));
    }

    #[test]
    fn concurrent_local_send_does_not_replace_an_open_claim() {
        let live = muxel_core::control::Claim {
            owner: owner_id().to_string(),
            host: "local".into(),
            at: now_ms() + 100,
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let stored = TmuxOption::holding(&live);
        let writes = Cell::new(0);
        let activity = AgentActivity::default();
        let write = |expected: Option<&str>, claim: &Claim| {
            writes.set(writes.get() + 1);
            stored.set_if(expected, &claim.encode_tmux_command());
            Ok(true)
        };
        let error = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            write,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(error.code, Some(ErrorCode::ClaimedElsewhere));
        assert_eq!(
            writes.get(),
            0,
            "the second send wrote over the first claim"
        );
        assert!(stored.claim().unwrap().same_turn(&live));

        // A later local send can follow the predicted Enter after its margin,
        // while a peer still sees the full shared reply grace.
        let expired = muxel_core::control::Claim {
            at: now_ms() - super::LOCAL_CLAIM_PENDING_MS - 1_000,
            ..live
        };
        let peer = muxel_core::control::Claim {
            owner: "peer".into(),
            ..expired.clone()
        };
        stored.put(&peer);
        assert!(
            claim_agent_with(
                attempt(&activity, ClaimWrite::Conditional),
                || Ok(stored.claim()),
                write,
                |_| {},
            )
            .is_err()
        );
        assert_eq!(writes.get(), 0);
        assert_eq!(stored.claim().unwrap().owner, "peer");

        stored.put(&expired);
        let next = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            write,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            writes.get(),
            1,
            "the replacement must be claimed before paste"
        );
        assert!(stored.claim().unwrap().same_turn(&next.claim));
        assert!(!next.claim.same_turn(&expired));
        assert_eq!(next.previous, Some(expired.clone()));
        // A delayed pre-paste refusal restores the prior nonce, but only if
        // another sender has not replaced our claim meanwhile.
        let refused = Err(muxel_core::control::Error::new(
            ErrorCode::Working,
            "now working",
        ));
        assert!(super::release_claim_after_result(&refused));
        let restore = || {
            restore_claim_with(
                &next.claim,
                next.previous.as_ref(),
                |pattern, value| {
                    stored.set_if(Some(pattern), value);
                },
                |_| panic!("a prior claim should be restored, not unset"),
            );
        };
        stored.put(&peer);
        restore();
        assert!(stored.claim().unwrap().same_turn(&peer));
        stored.put(&next.claim);
        restore();
        assert!(stored.claim().unwrap().same_turn(&expired));

        let answer = claim_agent_with(
            ClaimAttempt {
                grace_ms: muxel_core::control::ANSWER_GRACE_MS,
                lead_ms: 0,
                can_force: false,
                ..attempt(&activity, ClaimWrite::Conditional)
            },
            || Ok(stored.claim()),
            |expected, claim| {
                stored.set_if(expected, &claim.encode_tmux_command());
                Ok(true)
            },
            |_| {},
        );
        assert!(answer.is_ok(), "own claim blocked answer: {answer:?}");
    }

    /// Not knowing whether the agent is in use is not the same as nobody using it.
    #[test]
    fn a_claim_that_tmux_leaves_unanswered_refuses_the_send() {
        let unanswered = || Error::from(crate::integrations::TmuxUnanswered);
        let check = |refused: Error| {
            assert_eq!(refused.code, Some(ErrorCode::TmuxRefused), "{refused:?}");
            assert_eq!(refused.reason.as_deref(), Some("tmux_unanswered"));
            assert_eq!(refused.pasted, None, "{refused:?}");
            assert!(refused.message.contains("can't tell"), "{refused:?}");
        };
        let activity = AgentActivity::default();
        // The read before the write, the write itself, and the read after it.
        for stuck in 0..3 {
            let stored = TmuxOption::default();
            let step = Cell::new(0);
            let answers = || step.replace(step.get() + 1) != stuck;
            let refused = claim_agent_with(
                attempt(&activity, ClaimWrite::Conditional),
                || {
                    let answered = answers();
                    answered.then(|| stored.claim()).ok_or_else(unanswered)
                },
                |_, claim| {
                    // It can have gone through all the same.
                    stored.put(claim);
                    answers().then_some(true).ok_or_else(unanswered)
                },
                |_| {},
            );
            assert_eq!(step.get(), stuck + 1, "it went on");
            check(refused.unwrap_err());
        }
        // The read after a repair.
        let reads = Cell::new(0);
        let refused = read_claim_for_admission_with(
            || {
                let first = reads.replace(reads.get() + 1) == 0;
                first
                    .then(|| Some("unreadable".into()))
                    .ok_or_else(unanswered)
            },
            |_, _| Ok(()),
        );
        check(refused.unwrap_err());
    }

    #[test]
    fn a_claim_inserted_after_an_empty_read_is_not_overwritten() {
        let peer = muxel_core::control::Claim {
            owner: "peer".into(),
            host: "peer-host".into(),
            at: now_ms(),
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let stored = TmuxOption::default();
        let activity = AgentActivity::default();
        let result = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            |expected, claim| {
                assert!(expected.is_none());
                stored.put(&peer);
                // The conditional tmux set sees the peer's intervening claim
                // and takes its false branch.
                assert!(!stored.set_if(expected, &claim.encode_tmux_command()));
                Ok(true)
            },
            |_| {},
        );
        assert_eq!(result.unwrap_err().code, Some(ErrorCode::ClaimedElsewhere));
        assert!(stored.claim().unwrap().same_turn(&peer));
    }

    #[test]
    fn two_muxels_racing_on_a_stale_claim_have_one_pre_paste_loser() {
        let stale = muxel_core::control::Claim {
            owner: "prior-peer".into(),
            host: "remote".into(),
            at: now_ms() - muxel_core::control::REPLY_GRACE_MS - 1_000,
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let winner = muxel_core::control::Claim {
            owner: "winner".into(),
            host: "remote".into(),
            at: now_ms(),
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let stored = TmuxOption::holding(&stale);
        let activity = AgentActivity::default();
        let loser = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            |expected, claim| {
                assert_eq!(expected, stale.compare_pattern().as_deref());
                // The winner's conditional set lands first; ours no longer
                // matches the stale claim.
                assert!(stored.set_if(expected, &winner.encode_tmux_command()));
                assert!(!stored.set_if(expected, &claim.encode_tmux_command()));
                Ok(true)
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(loser.code, Some(ErrorCode::ClaimedElsewhere));
        assert_eq!(
            loser.pasted, None,
            "the losing sender must refuse before paste"
        );
        assert!(stored.claim().unwrap().same_turn(&winner));
    }

    #[test]
    fn forced_claim_waits_for_paste_and_preserves_an_intervening_peer() {
        let old = muxel_core::control::Claim {
            owner: "old".into(),
            host: "old-host".into(),
            at: now_ms(),
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let stored = TmuxOption::holding(&old);
        let deferred = deferred_claim(
            Some(&old.encode()),
            old.grace_ms,
            400,
            ClaimWrite::Conditional,
        )
        .unwrap();
        let published = deferred.published.clone();
        assert!(stored.claim().unwrap().same_turn(&old));
        assert!(!published.load(std::sync::atomic::Ordering::Acquire));
        let peer = muxel_core::control::Claim {
            owner: "new-peer".into(),
            nonce: Some(Uuid::new_v4()),
            ..old.clone()
        };
        stored.put(&peer);
        let publish = |expected: Option<&str>, claim: &Claim| {
            stored.set_if(expected, &claim.encode_tmux_command());
            Ok(stored.claim())
        };
        let error = publish_deferred_claim_with(deferred, publish).unwrap_err();
        assert_eq!(error.code, Some(ErrorCode::ClaimedElsewhere));
        assert_eq!(error.pasted, Some(true));
        assert!(stored.claim().unwrap().same_turn(&peer));
        assert!(!published.load(std::sync::atomic::Ordering::Acquire));

        stored.put(&old);
        let deferred = deferred_claim(
            Some(&old.encode()),
            old.grace_ms,
            400,
            ClaimWrite::Conditional,
        )
        .unwrap();
        let published = deferred.published.clone();
        publish_deferred_claim_with(deferred, publish).unwrap();
        assert!(published.load(std::sync::atomic::Ordering::Acquire));
        assert!(!stored.claim().unwrap().same_turn(&old));
        assert!(
            deferred_claim(
                Some("unreadable"),
                old.grace_ms,
                400,
                ClaimWrite::Conditional
            )
            .is_err()
        );
    }

    /// A muxel released after this one may append fields to its claim. Every
    /// conditional command still has to recognize it, or this version would
    /// refuse that pane forever.
    #[test]
    fn a_later_muxels_claim_with_extra_fields_is_matched_and_honored() {
        let later = |at: i64| {
            let claim = muxel_core::control::Claim {
                owner: "later-peer".into(),
                host: "other".into(),
                at,
                grace_ms: muxel_core::control::REPLY_GRACE_MS,
                nonce: Some(Uuid::new_v4()),
            };
            let raw = format!("{}|field-from-a-later-muxel", claim.encode_tmux_command());
            (claim, raw)
        };
        let activity = AgentActivity::default();

        // Its turn still open: it holds the pane, as any peer claim does.
        let (live, raw) = later(now_ms());
        let stored = TmuxOption::raw(raw);
        assert!(stored.claim().unwrap().same_turn(&live));
        let refused = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            |_, _| panic!("a live claim must not be replaced"),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(refused.code, Some(ErrorCode::ClaimedElsewhere));

        // Its turn over: the conditional write takes the true branch.
        let (_, raw) = later(now_ms() - muxel_core::control::REPLY_GRACE_MS - 1_000);
        let stored = TmuxOption::raw(raw.clone());
        let took = Cell::new(false);
        let started = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(stored.claim()),
            |expected, claim| {
                assert!(tmux_matches(expected.unwrap(), &raw), "{expected:?}");
                took.set(stored.set_if(expected, &claim.encode_tmux_command()));
                Ok(true)
            },
            |_| {},
        )
        .unwrap();
        assert!(took.get(), "the conditional write took the false branch");
        assert!(stored.claim().unwrap().same_turn(&started.claim));
        // A pre-paste refusal can still give the later claim back.
        restore_claim_with(
            &started.claim,
            started.previous.as_ref(),
            |pattern, value| assert!(stored.set_if(Some(pattern), value)),
            |_| panic!("the later claim should be restored"),
        );
        assert_eq!(stored.claim(), started.previous);

        // `--force` publishes over it after the paste.
        let (_, raw) = later(now_ms());
        let stored = TmuxOption::raw(raw.clone());
        let deferred = deferred_claim(Some(&raw), 30_000, 400, ClaimWrite::Conditional).unwrap();
        let published = deferred.published.clone();
        publish_deferred_claim_with(deferred, |expected, claim| {
            assert!(stored.set_if(expected, &claim.encode_tmux_command()));
            Ok(stored.claim())
        })
        .unwrap();
        assert!(published.load(std::sync::atomic::Ordering::Acquire));
    }

    /// tmux 2.0-2.5 expand `#{m:}` (and before 2.4 `#{==:}`) to nothing, so
    /// every conditional set takes the false branch there.
    struct OldTmux(TmuxOption);

    impl OldTmux {
        fn set_if(&self, _expected: Option<&str>, _value: &str) -> bool {
            false
        }

        fn set(&self, value: &str) {
            *self.0.0.borrow_mut() = Some(value.to_string());
        }
    }

    #[test]
    fn tmux_before_2_6_claims_with_a_plain_write_and_readback() {
        let activity = AgentActivity::default();
        // A claim whose turn is over, as an earlier send left it.
        let earlier = muxel_core::control::Claim {
            owner: "earlier".into(),
            host: "Sams-Mac".into(),
            at: now_ms() - muxel_core::control::REPLY_GRACE_MS - 1_000,
            grace_ms: muxel_core::control::REPLY_GRACE_MS,
            nonce: Some(Uuid::new_v4()),
        };
        let old = OldTmux(TmuxOption::holding(&earlier));

        // The conditional write can never land, so the send is refused before
        // paste: the regression this fallback exists for.
        let refused = claim_agent_with(
            attempt(&activity, ClaimWrite::Conditional),
            || Ok(old.0.claim()),
            |expected, claim| {
                assert!(!old.set_if(expected, &claim.encode_tmux_command()));
                Ok(true)
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(refused.code, Some(ErrorCode::ClaimedElsewhere));
        assert_eq!(refused.pasted, None);

        // The fallback writes over whatever is there and reads it back, even
        // a legacy value that could never be compared safely.
        let legacy = muxel_core::control::Claim {
            host: "Sam's-Mac".into(),
            nonce: None,
            ..earlier.clone()
        };
        assert!(legacy.compare_pattern().is_none());
        old.set(&legacy.encode());
        let started = claim_agent_with(
            attempt(&activity, ClaimWrite::Unconditional),
            || Ok(old.0.claim()),
            |expected, claim| {
                assert_eq!(expected, None, "old tmux has nothing to compare with");
                old.set(&claim.encode_tmux_command());
                Ok(true)
            },
            |_| {},
        )
        .unwrap();
        assert!(old.0.claim().unwrap().same_turn(&started.claim));

        // Two senders: the readback still leaves one winner before paste.
        let winner = muxel_core::control::Claim {
            owner: "winner".into(),
            nonce: Some(Uuid::new_v4()),
            at: now_ms(),
            ..earlier.clone()
        };
        old.set(&earlier.encode());
        let loser = claim_agent_with(
            attempt(&activity, ClaimWrite::Unconditional),
            || Ok(old.0.claim()),
            |_, claim| {
                old.set(&claim.encode_tmux_command());
                old.set(&winner.encode_tmux_command());
                Ok(true)
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(loser.code, Some(ErrorCode::ClaimedElsewhere));
        assert_eq!(loser.pasted, None);
        assert!(old.0.claim().unwrap().same_turn(&winner));

        // `--force` needs no comparable observation and publishes plainly.
        assert!(deferred_claim(Some("unreadable"), 30_000, 400, ClaimWrite::Conditional).is_err());
        let deferred =
            deferred_claim(Some("unreadable"), 30_000, 400, ClaimWrite::Unconditional).unwrap();
        assert_eq!(deferred.writes, ClaimWrite::Unconditional);
        assert_eq!(deferred.expected_pattern, None);
        publish_deferred_claim_with(deferred, |expected, claim| {
            assert_eq!(expected, None);
            old.set(&claim.encode_tmux_command());
            Ok(old.0.claim())
        })
        .unwrap();
    }

    #[test]
    fn a_second_local_send_waits_for_the_first_ones_enter() {
        let pane = Uuid::new_v4();
        let first = SendInFlight::begin(pane, false).unwrap();
        let second = SendInFlight::begin(pane, false).unwrap_err();
        assert_eq!(second.code, Some(ErrorCode::ClaimedElsewhere));
        assert_eq!(second.pasted, None);
        // Other panes are independent.
        let other = SendInFlight::begin(Uuid::new_v4(), false).unwrap();
        // `--force` passes it, and counts while it is in flight itself.
        let forced = SendInFlight::begin(pane, true).unwrap();
        drop(first);
        assert!(SendInFlight::begin(pane, false).is_err());
        drop(forced);
        let third = SendInFlight::begin(pane, false).unwrap();
        drop((third, other));
        assert!(!SendInFlight::panes().lock().unwrap().contains_key(&pane));
    }

    #[test]
    fn submission_retry_needs_positive_proof_and_can_happen_only_once() {
        use PromptConfirmationAction::{Confirmed, Observe, RetryEnter, Unconfirmed};
        use PromptSubmissionState::{Accepted, Retryable, Unconfirmed as Unknown};
        let mut confirm = PromptConfirmation::new("fix the pager");
        assert_eq!(
            confirm.observe(Duration::from_millis(4_999), Retryable),
            Observe
        );
        assert_eq!(confirm.observe(Duration::from_secs(5), Unknown), Observe);
        assert_eq!(
            confirm.observe(Duration::from_secs(6), Retryable),
            RetryEnter
        );
        assert_eq!(confirm.observe(Duration::from_secs(7), Retryable), Observe);
        assert_eq!(
            confirm.observe(Duration::from_secs(10), Retryable),
            Unconfirmed
        );
        // A genuine receipt is still usable when it arrives at the deadline.
        assert_eq!(
            confirm.observe(Duration::from_secs(10), Accepted),
            Confirmed
        );
        let mut fast = PromptConfirmation::new("fix the pager");
        assert_eq!(fast.observe(Duration::ZERO, Accepted), Confirmed);
    }

    #[test]
    fn a_late_retry_keeps_time_to_confirm() {
        use PromptConfirmationAction::{Observe, RetryEnter, Unconfirmed};
        use PromptSubmissionState::{Retryable, Unconfirmed as Unknown};
        let mut confirm = PromptConfirmation::new("fix the pager");
        assert_eq!(
            confirm.observe(Duration::from_millis(9_900), Retryable),
            RetryEnter
        );
        assert_eq!(confirm.observe(Duration::from_secs(12), Unknown), Observe);
        assert_eq!(
            confirm.observe(Duration::from_millis(12_900), Unknown),
            Unconfirmed
        );
    }

    #[test]
    fn an_ordinary_send_holds_its_connection_no_longer_than_on_master() {
        use PromptSubmissionState::Unconfirmed as Unknown;
        let mut confirm = PromptConfirmation::new(&"word ".repeat(200));
        assert_eq!(
            confirm.observe(Duration::from_secs(10), Unknown),
            PromptConfirmationAction::Unconfirmed,
            "a thousand characters get master's ten seconds"
        );
        let mut largest = PromptConfirmation::new(&"x".repeat(1_000_000));
        assert_eq!(
            largest.observe(Duration::from_secs(59), Unknown),
            PromptConfirmationAction::Observe
        );
        assert_eq!(
            largest.observe(Duration::from_secs(60), Unknown),
            PromptConfirmationAction::Unconfirmed,
            "no send watches longer than a minute"
        );
    }

    #[test]
    fn confirmation_stops_after_intervening_input_permission_loss_or_replacement() {
        let session = Arc::new(1_u8);
        assert_eq!(
            confirmation_verdict(Ok(session.clone()), &session, 9, 9),
            Ok(())
        );
        assert_eq!(
            confirmation_verdict(Ok(session.clone()), &session, 9, 10),
            Err(Unconfirmed::InputChanged)
        );
        assert_eq!(
            confirmation_verdict(Err("permission revoked".into()), &session, 9, 9),
            Err(Unconfirmed::Interrupted)
        );
        assert_eq!(
            confirmation_verdict(Ok(Arc::new(1)), &session, 9, 9),
            Err(Unconfirmed::Interrupted)
        );
    }

    #[test]
    fn delayed_writes_recheck_that_outside_control_is_still_on() {
        // Enters and keys run on timers after admission, through this gate.
        let gate = include_str!("control_api.rs")
            .split("fn control_writable(")
            .nth(1)
            .unwrap();
        assert!(
            gate.find("if !self.settings.control_enabled").unwrap()
                < gate.find("let inst = self").unwrap()
        );
    }

    #[test]
    fn ctl_ergonomics_unconfirmed_receipt_names_inspection_without_repasting() {
        let mut reply = json!({"pasted": true, "agent": "abcd1234"});
        submission_receipt(&mut reply, Some(Err(Unconfirmed::Interrupted)), 0);
        assert_eq!(reply["outcome"], "unconfirmed");
        assert_eq!(reply["next"], "muxel ctl screen abcd1234");
        assert_eq!(reply["pasted"], true);
    }

    #[test]
    fn ctl_ergonomics_large_paste_can_finish_after_twenty_seconds() {
        let mut confirmation = PromptConfirmation::new(&"x".repeat(30_000));
        assert_eq!(
            confirmation.observe(Duration::from_secs(20), PromptSubmissionState::Unconfirmed),
            PromptConfirmationAction::Observe,
            "a large provider paste must not be reported unconfirmed while it is still processing"
        );
        assert_eq!(
            confirmation.observe(Duration::from_secs(30), PromptSubmissionState::Accepted),
            PromptConfirmationAction::Confirmed
        );
    }

    #[test]
    fn checking_after_enter_only_ever_extends_the_success_receipt() {
        let pasted = json!({"pasted": true, "launch_id": "L"});
        let mut unwatched = pasted.clone();
        submission_receipt(&mut unwatched, None, 0);
        assert_eq!(
            unwatched,
            json!({"pasted": true, "launch_id": "L", "submission_confirmed": null, "enter_retries": 0, "outcome": "unconfirmed", "next": "muxel ctl panes"})
        );
        let mut confirmed = pasted.clone();
        submission_receipt(&mut confirmed, Some(Ok(())), 1);
        assert_eq!(confirmed["submission_confirmed"], json!(true));
        assert_eq!(confirmed["enter_retries"], json!(1));
        assert!(confirmed.get("unconfirmed_reason").is_none());
        for (reason, code) in [
            (Unconfirmed::TimedOut, "timed_out"),
            (Unconfirmed::InputChanged, "input_changed"),
            (Unconfirmed::Interrupted, "interrupted"),
            (Unconfirmed::RetryUnanswered, "retry_unanswered"),
        ] {
            let mut stopped = pasted.clone();
            submission_receipt(&mut stopped, Some(Err(reason)), 0);
            assert_eq!(stopped["pasted"], json!(true));
            assert_eq!(stopped["submission_confirmed"], json!(false));
            assert_eq!(stopped["unconfirmed_reason"], json!(code));
        }
    }
}

#[cfg(test)]
mod runtime_control_tests {
    use super::{
        AgentState, AgentStatus, SendAdmission, SendInFlight, SendRefusal, check_send_state, ctl,
        runtime_control_state, turn_has_reply_evidence,
    };
    use muxel_core::AgentActivity;
    use muxel_terminal::{
        CommandSpec, TerminalRuntimeSnapshot, TerminalSession, TerminalStatusCoverage,
        TerminalStatusReason,
    };
    use std::time::SystemTime;

    fn held_snapshot() -> TerminalRuntimeSnapshot {
        TerminalRuntimeSnapshot {
            background: Some(ctl::BackgroundWork {
                shells: 1,
                ..Default::default()
            }),
            status: AgentStatus::Working,
            attributable: true,
            reason: TerminalStatusReason::BackgroundWork,
            coverage: TerminalStatusCoverage::ProviderVisible,
            launch_id: uuid::Uuid::nil(),
            binding_rev: 1,
            snapshot_seq: 1,
            input_rev: 0,
            draft_latched: false,
            completion_ready: false,
            completion_revision: 0,
        }
    }

    #[test]
    fn background_hold_send_requires_current_binding() {
        let runtime = held_snapshot();
        for (binding, attributable) in [(1, true), (2, true), (1, false)] {
            let runtime = TerminalRuntimeSnapshot {
                attributable,
                ..runtime
            };
            let reason = super::background_send_admitted(runtime, binding)
                .then_some(TerminalStatusReason::BackgroundWork);
            let state =
                super::send_admission_state(Some(runtime_control_state(runtime, binding)), reason);
            let result = check_send_state(SendAdmission {
                state,
                just_submitted: false,
                refusal: None,
                force: false,
            });
            assert_eq!(result.is_ok(), binding == 1 && attributable);
        }
    }

    #[test]
    fn background_hold_turn_end_requires_current_binding() {
        let runtime = held_snapshot();
        assert!(super::background_turn_over(runtime, 1));
        assert!(!super::background_turn_over(runtime, 2));
        assert!(super::background_turn_over(
            TerminalRuntimeSnapshot {
                attributable: false,
                ..runtime
            },
            1,
        ));
    }

    #[test]
    fn pr136_shared_released_foreground_keeps_current_binding_admission() {
        for status in [AgentStatus::Idle, AgentStatus::Done] {
            let runtime = TerminalRuntimeSnapshot {
                status,
                attributable: false,
                reason: TerminalStatusReason::ProviderTitle,
                ..held_snapshot()
            };
            assert!(super::background_turn_over(runtime, 1));
            for (attributable, admitted) in [(true, true), (false, false)] {
                let runtime = TerminalRuntimeSnapshot {
                    attributable,
                    ..runtime
                };
                let reason = super::background_send_admitted(runtime, 1)
                    .then_some(TerminalStatusReason::BackgroundWork);
                let state =
                    super::send_admission_state(Some(runtime_control_state(runtime, 1)), reason);
                let result = check_send_state(SendAdmission {
                    state,
                    just_submitted: false,
                    refusal: None,
                    force: false,
                });
                // A listing can't vouch for a prompt a switch may have left.
                assert_eq!(result.is_ok(), admitted, "attributable: {attributable}");
            }
            assert!(
                !super::background_turn_over(runtime, 2),
                "an old binding never authorizes input"
            );
            assert!(
                !super::background_turn_over(
                    TerminalRuntimeSnapshot {
                        background: None,
                        ..runtime
                    },
                    1
                ),
                "an ordinary unattributed idle pane stays guarded"
            );
            assert!(
                !super::background_turn_over(
                    TerminalRuntimeSnapshot {
                        background: Some(ctl::BackgroundWork::default()),
                        ..runtime
                    },
                    1
                ),
                "an empty listing supplies no foreground evidence"
            );
        }
        for status in [AgentStatus::Working, AgentStatus::Blocked] {
            let runtime = TerminalRuntimeSnapshot {
                status,
                reason: TerminalStatusReason::ProviderScreen,
                ..held_snapshot()
            };
            assert!(
                !super::background_turn_over(runtime, 1),
                "foreground evidence keeps its refusal"
            );
        }
    }

    /// `send`'s help names, by code, each refusal `--force` passes: every one
    /// below refuses without `--force` and lets the send through with it.
    #[test]
    fn send_help_names_every_refusal_force_passes() {
        let pane = uuid::Uuid::new_v4();
        let admission = |force| SendAdmission {
            state: Some(AgentState::Idle),
            just_submitted: false,
            refusal: None,
            force,
        };
        let state = |state, just_submitted, force| {
            check_send_state(SendAdmission {
                state,
                just_submitted,
                ..admission(force)
            })
        };
        let screen = |refusal, force| {
            check_send_state(SendAdmission {
                refusal: Some(refusal),
                ..admission(force)
            })
        };
        // Another send to the pane that hasn't pressed Enter yet.
        let _in_flight = SendInFlight::begin(pane, false).unwrap();
        let refusals: [&dyn Fn(bool) -> Result<(), ctl::Error>; 11] = [
            &|force| state(Some(AgentState::Working), false, force),
            &|force| state(Some(AgentState::Blocked), false, force),
            &|force| state(Some(AgentState::Starting), false, force),
            &|force| state(None, true, force),
            &|force| ctl::check_self_target(Some(pane), pane, force),
            &|force| SendInFlight::begin(pane, force).map(drop),
            &|force| screen(SendRefusal::Working, force),
            &|force| screen(SendRefusal::PromptHidden, force),
            &|force| screen(SendRefusal::LeftoverPaste, force),
            &|force| screen(SendRefusal::TypedText, force),
            &|force| screen(SendRefusal::RecentInput, force),
        ];
        let help = ctl::command_help("send").unwrap();
        for refusal in refusals {
            let code = refusal(false).unwrap_err().code.unwrap();
            assert!(refusal(true).is_ok(), "--force didn't pass {code:?}");
            let code = serde_json::to_value(code).unwrap();
            let code = code.as_str().unwrap();
            assert!(help.contains(code), "send's help doesn't name {code}");
        }
    }

    #[test]
    fn ordinary_send_and_wait_reject_old_binding_idle_and_done() {
        let send = |state, force| {
            check_send_state(SendAdmission {
                state: Some(state),
                just_submitted: false,
                refusal: None,
                force,
            })
        };
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (session, _receiver) = TerminalSession::spawn(spec, 80, 24).expect("spawn fixture");
        let revision = session.binding_revision();
        let activity = AgentActivity::default();
        let cached = TerminalRuntimeSnapshot {
            background: None,
            status: AgentStatus::Done,
            attributable: true,
            reason: TerminalStatusReason::Quiet,
            coverage: TerminalStatusCoverage::ProviderVisible,
            launch_id: session.id,
            binding_rev: revision,
            snapshot_seq: 1,
            input_rev: 0,
            draft_latched: false,
            completion_ready: true,
            completion_revision: 0,
        };
        let now = SystemTime::now();
        session.provider_switched(now, now);
        for old_status in [AgentStatus::Idle, AgentStatus::Done] {
            let runtime = TerminalRuntimeSnapshot {
                background: None,
                status: old_status,
                ..cached
            };
            let before = runtime_control_state(runtime, revision);
            assert!(send(before, false).is_ok());
            assert_eq!(
                ctl::wait_outcome(Some(before), false),
                Some(ctl::WaitOutcome::Finished)
            );

            // The same facts cannot authorize send or finish wait after adoption,
            // even before the runtime event has been processed.
            let state = runtime_control_state(runtime, session.binding_revision());
            assert_eq!(state, AgentState::Working);
            assert!(send(state, false).is_err());
            assert!(send(state, true).is_ok());
            let awaiting = ctl::awaiting_reply(
                Some(100),
                ctl::REPLY_GRACE_MS,
                Some(state),
                &activity,
                100_000,
            );
            assert!(awaiting);
            assert_eq!(ctl::wait_outcome(Some(state), awaiting), None);
            assert_eq!(ctl::wait_outcome(Some(state), false), None);
        }
        // A reconciled but uncertain level state is equally conservative.
        for status in [
            AgentStatus::Working,
            AgentStatus::Blocked,
            AgentStatus::Idle,
        ] {
            let runtime = TerminalRuntimeSnapshot {
                background: None,
                status,
                attributable: false,
                binding_rev: session.binding_revision(),
                ..cached
            };
            let state = runtime_control_state(runtime, session.binding_revision());
            assert!(send(state, false).is_err());
            assert_eq!(ctl::wait_outcome(Some(state), false), None);
        }
        let fresh = TerminalRuntimeSnapshot {
            binding_rev: session.binding_revision(),
            ..cached
        };
        let state = runtime_control_state(fresh, session.binding_revision());
        assert_eq!(state, AgentState::Done);
        assert!(send(state, false).is_ok());
        assert_eq!(
            ctl::wait_outcome(Some(state), false),
            Some(ctl::WaitOutcome::Finished)
        );
    }

    #[test]
    fn send_refuses_just_submitted_turn_with_reason() {
        let turn = super::ControlTurn {
            prompt: None,
            sent_at: 100,
            grace_ms: ctl::REPLY_GRACE_MS,
            startup: None,
        };
        let activity = AgentActivity::default();
        assert!(turn.awaiting_reply(Some(AgentState::Idle), &activity, 101));
        let error = check_send_state(SendAdmission {
            state: Some(AgentState::Idle),
            just_submitted: true,
            refusal: None,
            force: false,
        })
        .unwrap_err();
        assert_eq!(error.code, Some(ctl::ErrorCode::Working));
        assert_eq!(
            serde_json::to_value(ctl::Response::err(error)).unwrap()["reason"],
            "just_submitted"
        );
        let working = SendAdmission {
            state: Some(AgentState::Working),
            just_submitted: true,
            refusal: None,
            force: false,
        };
        assert_eq!(
            check_send_state(working).unwrap_err().reason.as_deref(),
            Some("just_submitted")
        );
        assert!(
            check_send_state(SendAdmission {
                force: true,
                ..working
            })
            .is_ok()
        );
    }

    #[test]
    fn activity_only_panes_do_not_keep_a_later_send_in_the_grace() {
        let turn = super::ControlTurn {
            prompt: None,
            sent_at: 100,
            grace_ms: ctl::REPLY_GRACE_MS,
            startup: None,
        };
        let activity = AgentActivity::default();
        let state = Some(AgentState::Idle);
        assert!(turn.awaiting_reply(state, &activity, 101));
        assert!(!turn_has_reply_evidence(
            &turn,
            Some(TerminalStatusCoverage::ActivityOnly)
        ));
        for coverage in [
            TerminalStatusCoverage::VisibleMarkers,
            TerminalStatusCoverage::ProviderVisible,
        ] {
            assert!(turn_has_reply_evidence(&turn, Some(coverage)));
        }
    }
}
