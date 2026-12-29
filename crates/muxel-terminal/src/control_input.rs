//! Outside-control (`muxel ctl`) input, and its route through tmux for a
//! terminal whose program is a tmux client.
//!
//! Bytes written to a tmux client's terminal pass through that client's key
//! tables before any pane sees them: the prefix, `prefix2`, `bind -n` keys and
//! the extended-key decoder can turn them into tmux commands, such as opening a
//! shell window inside an agent's pane. So ctl input to such a terminal goes to
//! its tmux pane through tmux itself (`paste-buffer`, `send-keys`), on the
//! server the client attached to, and never through the client. The pane is the
//! agent's own, recorded by its initial launch and read at the first ctl write
//! (or found by lookup for an older session), then kept for the terminal's life, whichever pane the user
//! has made active. If it can't be found, the write is refused; it never falls
//! back to the client.
//!
//! Every other terminal takes the same input as PTY bytes, as it always has.

use muxel_core::control::Key;
use muxel_core::tmux;
use parking_lot::Mutex;
use std::{
    io,
    process::Output,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

/// After a failed lookup of the pane, how long until the next may run. Each
/// lookup is a tmux command, over SSH for a remote pane (a full login when the
/// host's connection can't be shared), so a caller retrying a pane that can't
/// be reached never runs one more often than this allows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PinBackoff {
    failures: u32,
    next: Option<Instant>,
}

impl PinBackoff {
    /// The first wait, doubled after each further failure up to [`Self::MAX`].
    const FIRST: Duration = Duration::from_secs(2);
    const MAX: Duration = Duration::from_secs(120);

    /// The wait after `failures` failed lookups in a row.
    pub(crate) fn delay(failures: u32) -> Duration {
        if failures == 0 {
            return Duration::ZERO;
        }
        Self::FIRST
            .saturating_mul(1 << (failures - 1).min(16))
            .min(Self::MAX)
    }

    /// How long until a lookup may run, or `None` when one may run at `now`.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        self.next.filter(|&next| next > now).map(|next| next - now)
    }

    pub(crate) fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        self.next = Some(now + Self::delay(self.failures));
    }
}

/// One write `muxel ctl` makes to a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlInput {
    /// Text pasted as one paste. A terminal muxel writes to gets what
    /// [`crate::TerminalSession::try_paste`] sends; a tmux pane gets
    /// [`tmux::control_paste_input`]'s bytes, bracketed when it asked.
    Paste(String),
    /// Keys pressed together. `app_cursor` is the cursor-key mode a directly
    /// written terminal's arrow bytes are encoded for; tmux encodes keys for its
    /// own pane's modes.
    Keys { keys: Vec<Key>, app_cursor: bool },
    /// The number of a choice that was read off the screen. A tmux pane gets it only while a
    /// client is in its session, and that is `session` (`$3`) where muxel knows it. Otherwise
    /// that screen can have been another session's.
    Answer {
        keys: Vec<Key>,
        session: Option<String>,
    },
    /// The Enter that submits a pasted prompt or task. Its lifecycle facts are
    /// recorded only once the Enter is admitted, as a prompt submission.
    Submit,
    /// An Enter pressed on its own (`keys enter`). It submits a turn as
    /// [`Self::Submit`] does, but proves no prompt (it may pick a resume item),
    /// so it records a plain submission, as keyboard Enter does.
    SubmitKey,
}

/// Runs `tmux <args>` on the server holding a terminal's tmux session, on this
/// machine or over SSH, with `stdin` (when given) as its standard input.
/// Blocking, so it only runs on a terminal's input worker; it must bound its own
/// time. An `Err` of kind `TimedOut` or `ConnectionAborted` means the command
/// may have run; any other `Err` means it never started.
pub type TmuxRunner = Arc<dyn Fn(&[String], Option<&[u8]>) -> io::Result<Output> + Send + Sync>;

/// How a terminal whose program is a tmux client takes ctl input: through its
/// session's tmux server. Built with the launch, from the session and server the
/// client attaches to.
#[derive(Clone)]
pub struct TmuxInputRoute {
    session: String,
    run: TmuxRunner,
    task_target: Option<Arc<TmuxTaskTarget>>,
    /// Whether muxel created the session with a program of its own (an agent),
    /// rather than the user's default shell. See [`tmux::parse_control_pane`].
    with_command: bool,
}

/// The receipt lookup follows the same socket environment and directory as
/// the attached client. A failed permit save delays task-only authorization.
pub struct TmuxTaskTarget {
    pub session: tmux::SessionTarget,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    pub needs_save: AtomicBool,
}

impl TmuxInputRoute {
    pub fn new(
        session: impl Into<String>,
        with_command: bool,
        run: impl Fn(&[String], Option<&[u8]>) -> io::Result<Output> + Send + Sync + 'static,
    ) -> Self {
        Self {
            session: session.into(),
            run: Arc::new(run),
            task_target: None,
            with_command,
        }
    }

    /// The exact local target selected when this task pane's client launched.
    pub fn with_task_target(mut self, target: TmuxTaskTarget) -> Self {
        self.task_target = Some(Arc::new(target));
        self
    }
}

impl std::fmt::Debug for TmuxInputRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TmuxInputRoute")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

/// Why a ctl write wasn't delivered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlWriteError {
    /// The complete payload was refused before any input was written.
    InvalidInput(String),
    /// The terminal's PTY writer is gone.
    Closed(String),
    /// Departure stopped this write before the worker started it.
    Departing,
    /// The agent's tmux pane couldn't be found, or has gone. Nothing was typed.
    Unresolved(String),
    /// A pane mode (such as copy mode) is open. Nothing was typed.
    InMode(String),
    /// tmux refused the command, or it couldn't be started. Nothing was typed.
    Refused(String),
    /// The command started, but no answer came back in time or its connection
    /// dropped: it may or may not have been delivered.
    Unknown(String),
    /// Part of the write was delivered (some of its keys), then the rest failed.
    Partial(String),
}

impl ControlWriteError {
    /// Whether some of the write may have reached the pane: a write that may
    /// have typed counts as typed.
    pub fn may_have_typed(&self) -> bool {
        matches!(self, Self::Closed(_) | Self::Unknown(_) | Self::Partial(_))
    }
}

impl std::fmt::Display for ControlWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(why) => write!(f, "{why}"),
            Self::Closed(why) => write!(f, "the terminal's input is closed ({why})"),
            Self::Departing => write!(f, "muxel is quitting or restarting; nothing was typed"),
            Self::Unresolved(why) => write!(f, "{why}"),
            Self::InMode(why) => write!(f, "{why}"),
            Self::Refused(why) => write!(f, "tmux refused it ({why}), so nothing was typed"),
            Self::Unknown(why) => write!(
                f,
                "tmux didn't answer ({why}), so it may or may not have been typed"
            ),
            Self::Partial(why) => write!(f, "part of it was typed, then {why}"),
        }
    }
}

type Delivered = Result<(), ControlWriteError>;

/// A ctl write, done at once for a terminal muxel writes to itself, or queued
/// on its tmux route. Await [`Self::finish`] before the next write that depends
/// on its outcome.
#[must_use = "await finish to learn whether the write was delivered"]
pub struct ControlWrite(WriteState);

impl std::fmt::Debug for ControlWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            WriteState::Done(result) => f.debug_tuple("Done").field(result).finish(),
            WriteState::Queued { .. } => f.write_str("Queued"),
        }
    }
}

enum WriteState {
    Done(Delivered),
    Queued {
        delivered: async_channel::Receiver<Delivered>,
        progress: QueuedWriteProgress,
    },
}

/// What the ordered tmux worker can still do with a queued write.
#[derive(Clone, Default)]
pub struct QueuedWriteProgress(Arc<Mutex<WriteProgress>>);

#[derive(Default)]
enum WriteProgress {
    #[default]
    Queued,
    Started,
    Finished(Delivered),
}

impl QueuedWriteProgress {
    /// Cancel an unstarted write and report its refusal, or report an
    /// existing outcome. Returns `None` while a started write is unresolved.
    pub fn departure_result(&self) -> Option<Result<(), ControlWriteError>> {
        let mut progress = self.0.lock();
        match &*progress {
            WriteProgress::Started => None,
            WriteProgress::Finished(result) => Some(result.clone()),
            WriteProgress::Queued => {
                *progress = WriteProgress::Finished(Err(ControlWriteError::Departing));
                Some(Err(ControlWriteError::Departing))
            }
        }
    }

    fn start(&self) -> bool {
        let mut progress = self.0.lock();
        if !matches!(*progress, WriteProgress::Queued) {
            return false;
        }
        *progress = WriteProgress::Started;
        true
    }

    fn finish(&self, result: Delivered) {
        *self.0.lock() = WriteProgress::Finished(result);
    }
}

impl ControlWrite {
    pub(crate) fn done(result: Delivered) -> Self {
        Self(WriteState::Done(result))
    }

    fn queued(
        delivered: async_channel::Receiver<Delivered>,
        progress: QueuedWriteProgress,
    ) -> Self {
        Self(WriteState::Queued {
            delivered,
            progress,
        })
    }

    /// Whether this write went to tmux rather than to the PTY.
    pub fn is_queued(&self) -> bool {
        matches!(self.0, WriteState::Queued { .. })
    }

    /// A direct write's outcome, which is known at once; `None` while queued.
    pub fn ready(&self) -> Option<Delivered> {
        match &self.0 {
            WriteState::Done(result) => Some(result.clone()),
            WriteState::Queued { .. } => None,
        }
    }

    /// A handle that can distinguish an unstarted, running or finished write
    /// when a departure interrupts the operation awaiting it.
    pub fn queued_progress(&self) -> Option<QueuedWriteProgress> {
        match &self.0 {
            WriteState::Queued { progress, .. } => Some(progress.clone()),
            WriteState::Done(_) => None,
        }
    }

    /// The write's outcome. A direct write is already done; a queued one waits
    /// for tmux to answer.
    pub async fn finish(self) -> Delivered {
        match self.0 {
            WriteState::Done(result) => result,
            WriteState::Queued { delivered, .. } => delivered.recv().await.unwrap_or_else(|_| {
                Err(ControlWriteError::Unknown(
                    "the terminal closed before tmux answered".into(),
                ))
            }),
        }
    }
}

#[derive(Clone, Debug)]
struct PinnedPane {
    id: String,
    atomic_mode_guard: bool,
}

struct Shared {
    /// The agent's pane, once found. It never changes after that.
    pin: Mutex<Option<PinnedPane>>,
    /// Failed lookups of the pane, so one that can't be found isn't looked up
    /// again too soon.
    backoff: Mutex<PinBackoff>,
    closed: AtomicBool,
    /// The terminal's close hold. A job admitted in an epoch the hold has
    /// since ended is never delivered.
    gate: Arc<crate::session::InputGate>,
    pending: AtomicUsize,
    untracked: AtomicUsize,
    dispatch: Mutex<Dispatch>,
    completed: AtomicU64,
}

#[derive(Default)]
struct Dispatch {
    /// The low bit holds admission closed. Jobs also carry the generation so
    /// reopening after an aborted departure cannot revive cancelled jobs.
    generation: u64,
    /// Standalone writes that have not crossed the dispatch boundary.
    queued_untracked: usize,
    worker_end: Option<u64>,
}

struct WorkerEnd<'a>(&'a Shared);

impl Drop for WorkerEnd<'_> {
    fn drop(&mut self) {
        self.0.dispatch.lock().worker_end = Some(self.0.completed.load(Ordering::Acquire));
    }
}

/// What a terminal records once tmux has taken a write.
pub(crate) enum Landing {
    Paste,
    /// Keys that can put text in the input box.
    Keys,
    /// An Enter: its admission time, and whether it follows a prompt.
    Submission(SystemTime, bool),
}

struct PendingWrite {
    shared: Arc<Shared>,
    untracked: bool,
    queued: bool,
    generation: u64,
}

impl PendingWrite {
    fn start(&mut self, progress: &QueuedWriteProgress) -> bool {
        let mut dispatch = self.shared.dispatch.lock();
        self.queued = false;
        if self.generation != dispatch.generation {
            return false;
        }
        if self.untracked {
            dispatch.queued_untracked -= 1;
        }
        progress.start()
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if self.untracked {
            if self.queued {
                let mut dispatch = self.shared.dispatch.lock();
                if self.generation == dispatch.generation {
                    dispatch.queued_untracked -= 1;
                }
            }
            self.shared.untracked.fetch_sub(1, Ordering::AcqRel);
        }
        self.shared.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Job {
    input: ControlInput,
    epoch: u64,
    done: async_channel::Sender<Delivered>,
    landing: Option<(Weak<crate::TerminalSession>, Landing)>,
    pending: PendingWrite,
    progress: QueuedWriteProgress,
}

enum Work {
    Write(Job),
    Fence {
        completed: u64,
        done: async_channel::Sender<io::Result<()>>,
    },
}

/// A terminal's tmux route and its ordered input worker. ctl writes to one
/// terminal run one at a time, in the order they were made.
pub(crate) struct TmuxInput {
    route: TmuxInputRoute,
    shared: Arc<Shared>,
    worker: Mutex<Option<mpsc::Sender<Work>>>,
}

impl TmuxInput {
    pub(crate) fn new(route: TmuxInputRoute, gate: Arc<crate::session::InputGate>) -> Self {
        Self {
            route,
            shared: Arc::new(Shared {
                pin: Mutex::new(None),
                backoff: Mutex::new(PinBackoff::default()),
                closed: AtomicBool::new(false),
                gate,
                pending: AtomicUsize::new(0),
                untracked: AtomicUsize::new(0),
                dispatch: Mutex::default(),
                completed: AtomicU64::new(0),
            }),
            worker: Mutex::new(None),
        }
    }

    /// The tmux pane id ctl input goes to, once found.
    pub(crate) fn pinned_pane(&self) -> Option<String> {
        self.shared.pin.lock().as_ref().map(|pane| pane.id.clone())
    }

    /// Whether the session was made since `launched`. `None` without an answer.
    /// Blocking.
    pub(crate) fn made_since(&self, launched: Instant) -> Option<bool> {
        let args = tmux::session_age_args(&self.route.session);
        let out = (self.route.run)(&args, None).ok()?;
        tmux::made_since_launch(&tmux_answer(&out.stdout), launched.elapsed())
    }

    pub(crate) fn task_target(&self) -> Option<&Arc<TmuxTaskTarget>> {
        self.route.task_target.as_ref()
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.shared.pending.load(Ordering::Acquire) != 0
    }

    pub(crate) fn untracked_pending(&self) -> usize {
        self.shared.untracked.load(Ordering::Acquire)
    }

    pub(crate) fn interrupt(&self) -> usize {
        // Serialize with both admission (including a failed send) and dispatch.
        let _worker = self.worker.lock();
        let mut dispatch = self.shared.dispatch.lock();
        dispatch.generation |= 1;
        std::mem::take(&mut dispatch.queued_untracked)
    }

    pub(crate) fn resume_departure(&self) {
        let mut dispatch = self.shared.dispatch.lock();
        if dispatch.generation & 1 != 0 {
            dispatch.generation = dispatch.generation.wrapping_add(1);
        }
    }

    /// Queue `input`, admitted in input `epoch`, for the agent's pane, which
    /// the first write looks up.
    pub(crate) fn deliver(
        &self,
        input: ControlInput,
        epoch: u64,
        landing: Option<(Weak<crate::TerminalSession>, Landing)>,
        tracked: bool,
        queued: impl FnOnce(),
    ) -> Result<ControlWrite, ControlWriteError> {
        let mut worker = self.worker.lock();
        // A writer and a fence share this lock. The gate check under it
        // puts each admitted write before the fence.
        let generation = self.shared.dispatch.lock().generation;
        if generation & 1 != 0 {
            return Err(ControlWriteError::Departing);
        }
        if !self.shared.gate.accepts(epoch) {
            return Err(ControlWriteError::Closed("terminal input is held".into()));
        }
        if worker.is_none() {
            let (tx, rx) = mpsc::channel();
            let route = self.route.clone();
            let shared = self.shared.clone();
            std::thread::Builder::new()
                .name("muxel-tmux-input".into())
                .spawn(move || {
                    // Publish the end after unwinding the receiver and its jobs.
                    let _end = WorkerEnd(&shared);
                    work(&route, &shared, rx);
                })
                .map_err(|error| {
                    ControlWriteError::Refused(format!(
                        "muxel couldn't start its tmux input worker ({error})"
                    ))
                })?;
            *worker = Some(tx);
        }
        let (tx, rx) = async_channel::bounded(1);
        self.shared.pending.fetch_add(1, Ordering::AcqRel);
        if !tracked {
            self.shared.untracked.fetch_add(1, Ordering::AcqRel);
            self.shared.dispatch.lock().queued_untracked += 1;
        }
        let progress = QueuedWriteProgress::default();
        worker
            .as_ref()
            .expect("worker started above")
            .send(Work::Write(Job {
                input,
                epoch,
                done: tx,
                landing,
                pending: PendingWrite {
                    shared: self.shared.clone(),
                    untracked: !tracked,
                    queued: true,
                    generation,
                },
                progress: progress.clone(),
            }))
            .map_err(|_| ControlWriteError::Refused("muxel's tmux input worker stopped".into()))?;
        queued();
        Ok(ControlWrite::queued(rx, progress))
    }

    /// Hold actor input and fence work admitted before the hold. Serialize
    /// admission and the worker-end snapshot with that boundary.
    pub(crate) fn fence_after<R>(
        &self,
        hold: impl FnOnce() -> R,
    ) -> (R, Option<async_channel::Receiver<io::Result<()>>>) {
        let worker = self.worker.lock();
        let dispatch = self.shared.dispatch.lock();
        let completed = self.shared.completed.load(Ordering::Acquire);
        let ended_before_hold = dispatch.worker_end == Some(completed) && !self.has_pending();
        let held = hold();
        drop(dispatch);
        let fence = worker
            .as_ref()
            .filter(|_| !ended_before_hold)
            .map(|worker| {
                let (done, acked) = async_channel::bounded(1);
                // A worker lost during this hold drops the acknowledgement.
                let _ = worker.send(Work::Fence { completed, done });
                acked
            });
        (held, fence)
    }
}

impl Drop for TmuxInput {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        // Dropping the sender ends the worker after its current job.
        self.worker.lock().take();
    }
}

fn work(route: &TmuxInputRoute, shared: &Shared, jobs: mpsc::Receiver<Work>) {
    // A fence reports failures among the writes outstanding at its own
    // boundary. A later departure must not inherit an abandoned fence's
    // acknowledgement or a delivery failure that has already settled.
    let mut last_failure = None::<(u64, ControlWriteError)>;
    let mut completed = 0;
    while let Ok(work) = jobs.recv() {
        let Job {
            input,
            epoch,
            done,
            landing,
            mut pending,
            progress,
        } = match work {
            Work::Write(job) => job,
            Work::Fence { completed, done } => {
                let result = match &last_failure {
                    Some((failed, error)) if *failed > completed => {
                        Err(io::Error::other(format!("tmux input failed: {error}")))
                    }
                    _ => Ok(()),
                };
                let _ = done.try_send(result);
                continue;
            }
        };
        let result = if !pending.start(&progress) {
            Err(ControlWriteError::Departing)
        } else if shared.closed.load(Ordering::Acquire) {
            Err(ControlWriteError::Refused("the terminal closed".into()))
        } else if !shared.gate.current(epoch) {
            // As a held PTY write fails: the pane closed, or was closed and
            // brought back, after this write was queued.
            Err(ControlWriteError::Closed("terminal is closing".into()))
        } else {
            pinned_pane(route, shared, Instant::now())
                .and_then(|pane| deliver(&route.run, &pane.id, &input, pane.atomic_mode_guard))
        };
        if let Some((session, landing)) = landing
            && let Some(session) = session.upgrade()
        {
            let typed = result
                .as_ref()
                .map_or_else(ControlWriteError::may_have_typed, |_| true);
            match landing {
                Landing::Submission(at, prompt) if result.is_ok() => {
                    session.commit_submission(at, prompt);
                }
                Landing::Paste if typed => session.paste_landed(),
                Landing::Keys if typed => session.keys_landed(),
                _ => {}
            }
        }
        progress.finish(result.clone());
        completed += 1;
        if let Err(error) = &result
            && !matches!(
                error,
                ControlWriteError::Departing | ControlWriteError::Closed(_)
            )
        {
            last_failure = Some((completed, error.clone()));
        }
        shared.completed.store(completed, Ordering::Release);
        drop(pending);
        let _ = done.try_send(result);
    }
}

/// The agent's pane, looking it up if this terminal has none yet. Once found
/// it never changes: a pane that later vanishes fails delivery rather than
/// redirecting it. After a failed lookup, writes fail without running tmux
/// until [`PinBackoff`] allows the next one.
fn pinned_pane(
    route: &TmuxInputRoute,
    shared: &Shared,
    now: Instant,
) -> Result<PinnedPane, ControlWriteError> {
    if let Some(pane) = shared.pin.lock().clone() {
        return Ok(pane);
    }
    let unresolved = |why: &str| {
        ControlWriteError::Unresolved(format!(
            "couldn't find the agent's tmux pane in session {} ({why}); ctl input to a tmux pane never goes through its client",
            route.session
        ))
    };
    if let Some(wait) = shared.backoff.lock().wait(now) {
        return Err(unresolved(&format!(
            "the last lookup failed; the next can run in {} s",
            wait.as_secs_f64().ceil()
        )));
    }
    let args = tmux::control_pane_args(&route.session);
    let why = match (route.run)(&args, None) {
        Ok(out) if out.status.success() => {
            let panes = String::from_utf8_lossy(&out.stdout);
            match tmux::parse_control_pane(&route.session, &panes, route.with_command) {
                Some(id) => {
                    let pane = PinnedPane {
                        id,
                        atomic_mode_guard: tmux::control_pane_supports_mode_guard(
                            &route.session,
                            &panes,
                        ),
                    };
                    *shared.pin.lock() = Some(pane.clone());
                    return Ok(pane);
                }
                None if panes.trim().is_empty() => "tmux listed no panes".to_string(),
                None => "the pane the session was created with has gone".to_string(),
            }
        }
        Ok(out) => stderr_line(&out),
        Err(error) => error.to_string(),
    };
    shared.backoff.lock().failed(now);
    Err(unresolved(&why))
}

/// Deliver `input` to `pane`. A refusal from a pane that has since gone is
/// reported as unresolved: the agent's pane is no more, and no other takes its
/// place.
fn deliver(run: &TmuxRunner, pane: &str, input: &ControlInput, atomic: bool) -> Delivered {
    match deliver_once(run, pane, input, atomic) {
        Err(ControlWriteError::Refused(why)) if pane_gone(run, pane) => {
            Err(ControlWriteError::Unresolved(format!(
                "the agent's tmux pane {pane} is gone ({why}); ctl input to a tmux pane never goes through its client"
            )))
        }
        delivered => delivered,
    }
}

/// A remote shell's startup files can print before tmux does, on the same stdout.
/// tmux's answer is the last line with anything on it.
fn tmux_answer(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// Whether tmux answered that `pane` doesn't exist. An unanswered or unstarted
/// check says nothing either way.
fn pane_gone(run: &TmuxRunner, pane: &str) -> bool {
    run(&tmux::control_pane_exists_args(pane), None)
        .is_ok_and(|out| !out.status.success() || tmux_answer(&out.stdout) != pane)
}

fn deliver_once(run: &TmuxRunner, pane: &str, input: &ControlInput, atomic: bool) -> Delivered {
    match input {
        ControlInput::Paste(text) => {
            paste(run, pane, &tmux::control_paste_input(text), true, atomic)
        }
        ControlInput::Keys { keys, .. } => {
            for (i, key_step) in tmux::control_key_steps(keys).into_iter().enumerate() {
                let pressed = match key_step {
                    tmux::KeyStep::Send(keys) => step(
                        run,
                        pane,
                        &tmux::control_keys_args(pane, &keys),
                        None,
                        atomic,
                    ),
                    tmux::KeyStep::Paste(text) => paste(run, pane, text.as_bytes(), false, atomic),
                };
                match pressed {
                    Ok(()) => {}
                    // Earlier keys of this write went in.
                    Err(error) if i > 0 => return Err(partial(error)),
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }
        ControlInput::Answer { keys, session } => {
            let asked = run(&tmux::control_attached_args(pane), None);
            let answer = asked.ok().filter(|out| out.status.success());
            let answer = answer.map(|out| tmux_answer(&out.stdout));
            let clients = answer
                .as_deref()
                .and_then(|answer| answer.split_once(' '))
                .filter(|(id, _)| session.as_deref().is_none_or(|known| known == *id))
                .and_then(|(_, clients)| clients.parse::<usize>().ok());
            if clients.is_none_or(|clients| clients == 0) {
                return Err(ControlWriteError::Refused(
                    "the agent's tmux session isn't on the screen, or tmux didn't answer".into(),
                ));
            }
            let args = tmux::control_keys_args(pane, keys);
            step(run, pane, &args, None, atomic)
        }
        ControlInput::Submit | ControlInput::SubmitKey => step(
            run,
            pane,
            &tmux::control_keys_args(pane, &[Key::Enter]),
            None,
            atomic,
        ),
    }
}

/// `error` for the rest of a write whose first part was delivered.
fn partial(error: ControlWriteError) -> ControlWriteError {
    ControlWriteError::Partial(match error {
        ControlWriteError::Refused(why)
        | ControlWriteError::Unresolved(why)
        | ControlWriteError::InMode(why) => {
            format!("tmux refused the rest ({why})")
        }
        ControlWriteError::Unknown(why) => format!("tmux didn't answer for the rest ({why})"),
        ControlWriteError::Closed(why)
        | ControlWriteError::Partial(why)
        | ControlWriteError::InvalidInput(why) => why,
        ControlWriteError::Departing => error.to_string(),
    })
}

/// Paste `bytes` as they are from a buffer of its own, bracketed (`-p`) only
/// when `bracket` and the pane asked for it.
fn paste(run: &TmuxRunner, pane: &str, bytes: &[u8], bracket: bool, atomic: bool) -> Delivered {
    let buffer = tmux::control_buffer_name(uuid::Uuid::new_v4());
    let pasted = step(
        run,
        pane,
        &tmux::control_paste_args(&buffer, pane, bracket),
        Some(bytes),
        atomic,
    );
    if pasted
        .as_ref()
        .is_err_and(|error| !matches!(error, ControlWriteError::InMode(_)))
    {
        // A failed paste leaves its buffer behind.
        let _ = run(&tmux::delete_buffer_args(&buffer), None);
    }
    pasted
}

fn step(
    run: &TmuxRunner,
    pane: &str,
    args: &[String],
    stdin: Option<&[u8]>,
    atomic: bool,
) -> Delivered {
    if !atomic {
        let out = run(&tmux::control_pane_mode_args(pane), None).map_err(|error| {
            ControlWriteError::Refused(format!("couldn't check copy mode: {error}"))
        })?;
        if !out.status.success() {
            return Err(ControlWriteError::Refused(stderr_line(&out)));
        }
        match tmux_answer(&out.stdout).parse::<usize>() {
            Ok(0) => {}
            Ok(_) => return Err(in_mode(pane)),
            Err(_) => {
                return Err(ControlWriteError::Refused(
                    "couldn't read the pane's copy mode; nothing was typed".into(),
                ));
            }
        }
    }
    let guarded = atomic.then(|| tmux::control_mode_guard_args(pane, args));
    match run(guarded.as_deref().unwrap_or(args), stdin) {
        Ok(out)
            if out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .trim_end()
                    .ends_with("muxel-ctl-pane-in-mode") =>
        {
            Err(in_mode(pane))
        }
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(ControlWriteError::Refused(stderr_line(&out))),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::ConnectionAborted
            ) =>
        {
            Err(ControlWriteError::Unknown(error.to_string()))
        }
        Err(error) => Err(ControlWriteError::Refused(error.to_string())),
    }
}

fn in_mode(pane: &str) -> ControlWriteError {
    ControlWriteError::InMode(format!(
        "the agent's tmux pane {pane} has a mode open (such as copy mode); leave it before retrying"
    ))
}

fn stderr_line(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stderr);
    let text = text.trim();
    if text.is_empty() {
        format!("tmux exited with {}", out.status)
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ControlInput, ControlWrite, ControlWriteError, PinBackoff, Shared, TmuxInput,
        TmuxInputRoute, pinned_pane,
    };
    use crate::session::{CommandSpec, PtyChunk, TerminalSession};
    use muxel_core::control::Key;
    use parking_lot::Mutex;
    use std::{
        io,
        process::Output,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };

    #[cfg(unix)]
    fn status(code: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn status(code: i32) -> std::process::ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code as u32)
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: status(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    type Calls = Arc<Mutex<Vec<(Vec<String>, Option<Vec<u8>>)>>>;

    /// What a fake tmux lists for an agent session: the agent's pane `%7`,
    /// started with its program, and a user's split `%9` with none.
    const AGENT_PANES: &str = "muxel_p_1:%9:0::3.4\nmuxel_p_1:%7:1::3.4\n";

    // Fake runners model the admitted command, while the real-tmux tests
    // exercise the mode guard itself. These input words contain no user text.
    pub(super) fn admitted_args(args: &[String]) -> Vec<String> {
        if args[0] == "if-shell" {
            args.last()
                .unwrap()
                .split_whitespace()
                .map(String::from)
                .collect()
        } else {
            args.to_vec()
        }
    }

    /// A fake tmux for an agent session: records every command, lists
    /// [`AGENT_PANES`] and answers every other command with `answer`.
    fn route(answer: fn(&[String]) -> io::Result<Output>) -> (TmuxInputRoute, Calls) {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let route = TmuxInputRoute::new(
            "muxel_p_1",
            true,
            move |args: &[String], stdin: Option<&[u8]>| {
                let args = admitted_args(args);
                seen.lock().push((args.clone(), stdin.map(<[u8]>::to_vec)));
                if args[0] == "list-panes" {
                    return Ok(output(0, AGENT_PANES, ""));
                }
                answer(&args)
            },
        );
        (route, calls)
    }

    fn commands(calls: &Calls) -> Vec<String> {
        calls
            .lock()
            .iter()
            .map(|(args, _)| args[0].clone())
            .collect()
    }

    fn deliver(input: &TmuxInput, write: ControlInput) -> Result<(), ControlWriteError> {
        finish(input.deliver(write, 0, None, false, || {})?)
    }

    /// Drive a write to its end, as the app's foreground task awaits it.
    pub(super) fn finish(write: ControlWrite) -> Result<(), ControlWriteError> {
        let mut write = std::pin::pin!(write.finish());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let std::task::Poll::Ready(done) = write.as_mut().poll(&mut cx) {
                return done;
            }
            assert!(Instant::now() < deadline, "tmux never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn writes_go_in_order_to_the_agents_pane_found_once() {
        let (route, calls) = route(|_| Ok(output(0, "", "")));
        let input = TmuxInput::new(route, Arc::default());
        assert_eq!(
            input.pinned_pane(),
            None,
            "nothing is looked up before a write"
        );
        deliver(&input, ControlInput::Paste("two\nlines".into())).unwrap();
        deliver(
            &input,
            ControlInput::Keys {
                keys: vec![Key::Ctrl('b'), Key::Char('c')],
                app_cursor: true,
            },
        )
        .unwrap();
        deliver(&input, ControlInput::Submit).unwrap();
        assert_eq!(
            input.pinned_pane().as_deref(),
            Some("%7"),
            "the agent's pane, not the user's split"
        );
        let calls = calls.lock();
        let commands: Vec<&str> = calls.iter().map(|(args, _)| args[0].as_str()).collect();
        assert_eq!(
            commands,
            ["list-panes", "load-buffer", "send-keys", "send-keys"],
            "the pane is looked up once, then every write targets it"
        );
        assert!(calls[1].0.ends_with(&["-t".to_string(), "%7".to_string()]));
        assert!(calls[1].0.contains(&"-p".to_string()), "{:?}", calls[1].0);
        assert!(calls[1].0.contains(&"-r".to_string()), "{:?}", calls[1].0);
        assert_eq!(calls[1].1.as_deref(), Some(&b"two\rlines"[..]));
        assert_eq!(calls[2].0, ["send-keys", "-t", "%7", "C-b", "0x63"]);
        assert_eq!(calls[3].0, ["send-keys", "-t", "%7", "Enter"]);
        assert!(calls[2].1.is_none() && calls[3].1.is_none());
    }

    /// The choice was read off the screen. That can have been another session's when no client is
    /// in the agent's, when its pane was moved to another one, or when tmux doesn't say.
    #[test]
    fn a_choice_is_typed_only_while_a_client_is_in_the_agents_session() {
        type Asked = fn() -> io::Result<Output>;
        let known = Some("$3");
        let asked: [(Asked, Option<&str>, bool); 10] = [
            (|| Ok(output(0, "$3 1\n", "")), known, true),
            (|| Ok(output(0, "Welcome back\n$3 2\n", "")), known, true),
            (|| Ok(output(0, "$3 0\n", "")), known, false),
            (|| Ok(output(0, "$4 1\n", "")), known, false),
            (|| Ok(output(0, "\n", "")), known, false),
            (|| Ok(output(1, "$3 1\n", "lost server")), known, false),
            (|| Err(io::ErrorKind::TimedOut.into()), known, false),
            // Muxel doesn't know the number of a session that somebody else made.
            (|| Ok(output(0, "$4 1\n", "")), None, true),
            (|| Ok(output(0, "$4 0\n", "")), None, false),
            (|| Ok(output(0, "\n", "")), None, false),
        ];
        for (i, (clients, session, typed)) in asked.into_iter().enumerate() {
            let calls: Calls = Arc::default();
            let seen = calls.clone();
            let run = move |args: &[String], _: Option<&[u8]>| {
                let args = admitted_args(args);
                seen.lock().push((args.clone(), None));
                match args.last().unwrap().as_str() {
                    "#{session_id} #{session_attached}" => clients(),
                    "#{pane_id}" => Ok(output(0, "%7\n", "")),
                    _ if args[0] == "list-panes" => Ok(output(0, AGENT_PANES, "")),
                    _ => Ok(output(0, "", "")),
                }
            };
            let route = TmuxInputRoute::new("muxel_p_1", true, run);
            let input = TmuxInput::new(route, Arc::default());
            let keys = vec![Key::Char('1')];
            let choice = ControlInput::Answer {
                keys: keys.clone(),
                session: session.map(String::from),
            };
            let answered = deliver(&input, choice);
            let sent = || {
                commands(&calls)
                    .iter()
                    .filter(|c| *c == "send-keys")
                    .count()
            };
            assert_eq!(
                (answered.is_ok(), sent()),
                (typed, usize::from(typed)),
                "{i}"
            );
            if let Err(error) = answered {
                assert!(
                    matches!(error, ControlWriteError::Refused(_)),
                    "{i}: {error}"
                );
            }
            // `ctl keys` presses what it was told to, whatever is on the screen.
            let before = sent();
            let app_cursor = false;
            deliver(&input, ControlInput::Keys { keys, app_cursor }).unwrap();
            assert_eq!(sent(), before + 1, "{i}");
        }
    }

    #[test]
    fn a_key_outside_ascii_is_pasted_raw_between_the_named_keys() {
        let (route, calls) = route(|_| Ok(output(0, "", "")));
        let input = TmuxInput::new(route, Arc::default());
        deliver(
            &input,
            ControlInput::Keys {
                keys: vec![Key::Char('a'), Key::Char('é'), Key::Enter],
                app_cursor: false,
            },
        )
        .unwrap();
        let calls = calls.lock();
        assert_eq!(calls[1].0, ["send-keys", "-t", "%7", "0x61"]);
        assert_eq!(calls[2].0[0], "load-buffer");
        assert!(
            !calls[2].0.contains(&"-p".to_string()),
            "a typed character is never bracketed: {:?}",
            calls[2].0
        );
        assert_eq!(calls[2].1.as_deref(), Some("é".as_bytes()));
        assert_eq!(calls[3].0, ["send-keys", "-t", "%7", "Enter"]);
        assert_eq!(calls.len(), 4);
    }

    /// Keys refused after earlier keys of the same press went in are a partial
    /// write, which counts as typed; a refusal of the first is not.
    #[test]
    fn keys_refused_after_earlier_ones_went_in_are_partly_typed() {
        let (route, calls) = route(|args| {
            Ok(match args[0].as_str() {
                "send-keys" if args.contains(&"Enter".to_string()) => output(1, "", "not now\n"),
                "display-message" => output(0, "%7\n", ""),
                _ => output(0, "", ""),
            })
        });
        let input = TmuxInput::new(route, Arc::default());
        let press = |keys: Vec<Key>| ControlInput::Keys {
            keys,
            app_cursor: false,
        };
        let error = deliver(
            &input,
            press(vec![Key::Char('a'), Key::Char('é'), Key::Enter]),
        )
        .unwrap_err();
        assert_eq!(
            error,
            ControlWriteError::Partial("tmux refused the rest (not now)".into())
        );
        assert!(error.may_have_typed());
        assert_eq!(
            commands(&calls),
            ["list-panes", "send-keys", "load-buffer", "send-keys"],
            "a partial write isn't taken for a pane that has gone"
        );

        let error = deliver(&input, press(vec![Key::Enter])).unwrap_err();
        assert_eq!(error, ControlWriteError::Refused("not now".into()));
        assert!(!error.may_have_typed());
    }

    /// A terminal whose program would be a tmux client, behind a fake tmux
    /// that records every command and refuses `send-keys` while `refuse` is set.
    fn tmux_terminal(
        refuse: Arc<AtomicBool>,
    ) -> (Arc<TerminalSession>, crate::session::PtyReceiver, Calls) {
        tmux_terminal_where(move || {
            Ok(if refuse.load(Ordering::Acquire) {
                output(1, "", "not now\n")
            } else {
                output(0, "", "")
            })
        })
    }

    /// The same, where `typing` is what tmux says to a command that types.
    fn tmux_terminal_where(
        typing: impl Fn() -> io::Result<Output> + Send + Sync + 'static,
    ) -> (Arc<TerminalSession>, crate::session::PtyReceiver, Calls) {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let route = TmuxInputRoute::new(
            "muxel_p_1",
            true,
            move |args: &[String], stdin: Option<&[u8]>| {
                let args = admitted_args(args);
                seen.lock().push((args.to_vec(), stdin.map(<[u8]>::to_vec)));
                match args[0].as_str() {
                    "list-panes" => Ok(output(0, AGENT_PANES, "")),
                    "display-message" => Ok(output(0, "%7\n", "")),
                    "send-keys" | "load-buffer" => typing(),
                    _ => Ok(output(0, "", "")),
                }
            },
        );
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, rx) =
            TerminalSession::spawn(spec.with_tmux_input(route), 80, 24).expect("spawn PTY");
        (session, rx, calls)
    }

    /// muxel sees only the client terminal's bracketed-paste mode, which can
    /// differ from the agent pane's, so a paste through tmux is the same bytes
    /// either way: line breaks as CR and no ESC, bracketed by tmux only if the
    /// pane asked.
    #[test]
    fn a_paste_through_tmux_is_the_same_whatever_the_clients_mode() {
        let (session, _rx, calls) = tmux_terminal(Arc::default());
        let text = "one\r\ntwo\nthree\x1b[201~four\r";
        finish(session.control_write(ControlInput::Paste(text.into()))).unwrap();
        session.process_output(b"\x1b[?2004h");
        assert!(session.is_bracketed_paste());
        finish(session.control_write(ControlInput::Paste(text.into()))).unwrap();
        let calls = calls.lock();
        let pastes: Vec<_> = calls
            .iter()
            .filter(|(args, _)| args[0] == "load-buffer")
            .collect();
        assert_eq!(pastes.len(), 2);
        for (args, bytes) in pastes {
            assert_eq!(bytes.as_deref(), Some(&b"one\rtwo\rthree[201~four\r"[..]));
            assert!(args.contains(&"-p".to_string()) && args.contains(&"-r".to_string()));
        }
        drop(calls);
        session.kill();
    }

    /// The Enter of `keys enter` counts as a submitted turn only once tmux
    /// has taken it.
    #[test]
    fn a_submit_tmux_refuses_records_no_submitted_turn() {
        let refuse = Arc::new(AtomicBool::new(true));
        let (session, _rx, _calls) = tmux_terminal(refuse.clone());
        let refused = finish(session.control_write(ControlInput::Submit));
        assert!(
            matches!(refused, Err(ControlWriteError::Refused(_))),
            "{refused:?}"
        );
        assert!(!session.has_submitted_turn());

        refuse.store(false, Ordering::Release);
        finish(session.control_write(ControlInput::Submit)).unwrap();
        assert!(session.has_submitted_turn());
        session.kill();
    }

    /// Text that never went in would hold off later sends, and a prompt still there
    /// from an earlier one must stay known.
    #[test]
    fn a_paste_tmux_refuses_leaves_what_went_in_before_it() {
        let refuse = Arc::new(AtomicBool::new(true));
        let (session, _rx, _calls) = tmux_terminal(refuse.clone());
        let paste = || finish(session.control_write(ControlInput::Paste("a prompt".into())));
        let since = || {
            let since = session.since_enter();
            (since.typed.is_some(), since.pasted.is_some())
        };
        assert!(paste().is_err());
        assert_eq!(since(), (false, false));

        refuse.store(false, Ordering::Release);
        paste().unwrap();
        assert_eq!(since(), (true, true));
        refuse.store(true, Ordering::Release);
        assert!(paste().is_err());
        assert_eq!(since(), (true, true));
        session.kill();
    }

    /// One that never went in, as in copy mode, would hold off the next send.
    #[test]
    fn a_key_counts_once_tmux_has_taken_it_or_may_have() {
        type Answer = fn() -> io::Result<Output>;
        let taken: Answer = || Ok(output(0, "", ""));
        let refused: Answer = || Ok(output(1, "", "not now\n"));
        let unanswered: Answer = || Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        for (answer, key, counts) in [
            (taken, Key::Up, true),
            (taken, Key::Escape, false),
            (refused, Key::Up, false),
            (unanswered, Key::Up, true),
        ] {
            let (session, _rx, _calls) = tmux_terminal_where(answer);
            let pressed = finish(session.control_write(ControlInput::Keys {
                keys: vec![key],
                app_cursor: false,
            }));
            let since = session.since_enter();
            assert_eq!(since.typed.is_some(), counts, "{pressed:?}");
            session.kill();
        }
    }

    #[test]
    fn copy_mode_refuses_every_kind_of_ctl_write_without_typing() {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let route = TmuxInputRoute::new("muxel_p_1", true, move |args: &[String], _| {
            seen.lock().push((args.to_vec(), None));
            Ok(match args[0].as_str() {
                "list-panes" => output(0, AGENT_PANES, ""),
                "if-shell" => output(0, "SSH startup text: muxel-ctl-pane-in-mode\n", ""),
                _ => output(0, "", ""),
            })
        });
        let input = TmuxInput::new(route, Arc::default());
        for write in [
            ControlInput::Paste("prompt".into()),
            ControlInput::Submit,
            ControlInput::SubmitKey,
            ControlInput::Keys {
                keys: vec![Key::Enter],
                app_cursor: false,
            },
        ] {
            let error = deliver(&input, write).unwrap_err();
            assert!(matches!(error, ControlWriteError::InMode(_)), "{error:?}");
            assert!(!error.may_have_typed());
        }
        assert!(calls.lock().iter().all(|(args, _)| matches!(
            args[0].as_str(),
            "list-panes" | "if-shell" | "display-message"
        )));
    }

    /// A remote shell's startup files print before tmux does, and ssh carries both
    /// on stdout. Master tolerated this, so a legacy host must keep accepting writes.
    #[test]
    fn legacy_checks_read_tmuxs_answer_after_ssh_startup_output() {
        const STARTUP: &str = "Welcome to the host\n\nLast login: never\n";
        let panes = AGENT_PANES.replace("3.4", "2.1");
        let in_mode = Arc::new(AtomicBool::new(false));
        let write_fails = Arc::new(AtomicBool::new(false));
        let route = {
            let (in_mode, write_fails) = (in_mode.clone(), write_fails.clone());
            TmuxInputRoute::new("muxel_p_1", true, move |args: &[String], _| {
                let answer = |stdout: &str| output(0, &format!("{STARTUP}{stdout}"), "");
                Ok(match args[0].as_str() {
                    "list-panes" => answer(&panes),
                    "display-message" if args.last().unwrap() == "#{pane_in_mode}" => {
                        answer(if in_mode.load(Ordering::Acquire) {
                            "1\n"
                        } else {
                            "0\n"
                        })
                    }
                    "display-message" if args.last().unwrap() == "#{pane_id}" => answer("%7\n"),
                    "load-buffer" if write_fails.load(Ordering::Acquire) => {
                        output(1, STARTUP, "no buffer\n")
                    }
                    _ => answer(""),
                })
            })
        };
        let input = TmuxInput::new(route, Arc::default());
        deliver(&input, ControlInput::Paste("accepted".into()))
            .expect("startup output failed a write master accepted");
        deliver(&input, ControlInput::Submit).unwrap();

        in_mode.store(true, Ordering::Release);
        let error = deliver(&input, ControlInput::Paste("refused".into())).unwrap_err();
        assert!(matches!(error, ControlWriteError::InMode(_)), "{error:?}");
        in_mode.store(false, Ordering::Release);

        // The pane is still there, so this failure isn't "the pane is gone".
        write_fails.store(true, Ordering::Release);
        let error = deliver(&input, ControlInput::Paste("failed".into())).unwrap_err();
        assert!(matches!(error, ControlWriteError::Refused(_)), "{error:?}");
    }

    #[test]
    fn mode_guard_uses_the_server_version_and_keeps_legacy_tmux_working() {
        for (version, atomic) in [
            ("2.0", false),
            ("2.1", false),
            ("", false),
            ("master", false),
            ("2.2", false),
            ("2.3", false),
            ("2.4", true),
            ("3.4", true),
        ] {
            let calls: Calls = Arc::default();
            let seen = calls.clone();
            let in_mode = Arc::new(AtomicBool::new(true));
            let mode = in_mode.clone();
            let panes = AGENT_PANES.replace("3.4", version);
            let route = TmuxInputRoute::new("muxel_p_1", true, move |args: &[String], _| {
                seen.lock().push((args.to_vec(), None));
                Ok(match args[0].as_str() {
                    "list-panes" => output(0, &panes, ""),
                    "display-message" if args.last().unwrap() == "#{pane_in_mode}" => output(
                        0,
                        if mode.load(Ordering::Acquire) {
                            "1"
                        } else {
                            "0"
                        },
                        "",
                    ),
                    "if-shell" if mode.load(Ordering::Acquire) => {
                        output(0, "muxel-ctl-pane-in-mode\n", "")
                    }
                    _ => output(0, "", ""),
                })
            });
            let input = TmuxInput::new(route, Arc::default());
            let error = deliver(&input, ControlInput::Paste("refused".into())).unwrap_err();
            assert!(
                matches!(error, ControlWriteError::InMode(_)),
                "{version}: {error:?}"
            );
            assert!(!error.may_have_typed());
            assert_eq!(
                commands(&calls).contains(&"if-shell".into()),
                atomic,
                "{version}"
            );
            assert!(
                !commands(&calls)
                    .iter()
                    .any(|command| matches!(command.as_str(), "load-buffer" | "send-keys"))
            );
            in_mode.store(false, Ordering::Release);
            deliver(&input, ControlInput::Paste("accepted".into())).unwrap();
            deliver(&input, ControlInput::Submit).unwrap();
            let calls = calls.lock();
            assert_eq!(
                calls
                    .iter()
                    .filter(|(args, _)| args[0] == "list-panes")
                    .count(),
                1,
                "lookup once: {version}"
            );
            assert!(
                calls
                    .iter()
                    .all(|(args, _)| args.last().is_none_or(|arg| arg != "#{version}")),
                "version must ride the existing lookup"
            );
            if !atomic {
                assert!(calls.iter().all(|(args, _)| args[0] != "if-shell"));
                for (i, (args, _)) in calls.iter().enumerate() {
                    if matches!(args[0].as_str(), "load-buffer" | "send-keys") {
                        assert_eq!(calls[i - 1].0.last().unwrap(), "#{pane_in_mode}");
                    }
                }
            }
        }
    }

    /// A submit tmux takes commits what the same submit written to the PTY
    /// does: a prompt's Enter is a prompt submission, which a first provider
    /// binding can take as its initial prompt, and a bare `keys enter` (which
    /// may pick a resume item) is a plain one.
    #[test]
    fn a_submit_through_tmux_records_what_a_direct_one_does() {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        for (input, prompt) in [
            (ControlInput::Submit, true),
            (ControlInput::SubmitKey, false),
        ] {
            let (tmux, _tmux_rx, _calls) = tmux_terminal(Arc::default());
            let (direct, _direct_rx) =
                TerminalSession::spawn(spec.clone(), 80, 24).expect("spawn PTY");
            for (session, how) in [(tmux, "through tmux"), (direct, "direct")] {
                assert_eq!(session.delivers_through_tmux(), how == "through tmux");
                finish(session.control_write(input.clone())).unwrap();
                assert!(session.has_submitted_turn(), "{input:?} {how}");
                session.process_output(b"\x1b]0;019f95d7-db31-7db0-904d-9e08330e0011 | Ready\x07");
                assert_eq!(session.binding_revision(), 1, "{input:?} {how}");
                assert_eq!(
                    session.initial_unbound_submission(),
                    prompt,
                    "{input:?} {how}"
                );
                session.kill();
            }
        }
    }

    #[test]
    fn a_tmux_submit_stays_pending_after_its_reply_is_dropped() {
        let (started, start) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        let route = TmuxInputRoute::new("muxel_p_1", true, move |args, _| {
            Ok(match admitted_args(args)[0].as_str() {
                "list-panes" => output(0, AGENT_PANES, ""),
                "send-keys" => {
                    started.send(()).unwrap();
                    released.lock().recv().unwrap();
                    output(0, "", "")
                }
                _ => output(0, "", ""),
            })
        });
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) =
            TerminalSession::spawn(spec.with_tmux_input(route), 80, 24).expect("spawn PTY");
        let write = session.control_write(ControlInput::Submit);
        start.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(session.pending_tmux_input());
        drop(write);
        assert_eq!(session.interrupt_pending_input(), 0);
        assert!(session.pending_tmux_input());
        assert!(!session.has_submitted_turn());
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while session.pending_tmux_input() {
            assert!(Instant::now() < deadline, "the tmux write never settled");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(session.has_submitted_turn());
        session.kill();
    }

    #[test]
    fn departure_finishes_the_in_flight_tmux_write_and_refuses_the_two_behind_it() {
        let (started, start) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        let writes = Arc::new(AtomicUsize::new(0));
        let writes_in_worker = writes.clone();
        let route = TmuxInputRoute::new("muxel_p_1", true, move |args, _| {
            Ok(match admitted_args(args)[0].as_str() {
                "list-panes" => output(0, AGENT_PANES, ""),
                "send-keys" => {
                    if writes_in_worker.fetch_add(1, Ordering::AcqRel) == 0 {
                        started.send(()).unwrap();
                        released.lock().recv().unwrap();
                    }
                    output(0, "", "")
                }
                _ => output(0, "", ""),
            })
        });
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) =
            TerminalSession::spawn(spec.with_tmux_input(route), 80, 24).expect("spawn PTY");
        let first = session.control_write(ControlInput::Submit);
        let in_flight = first.queued_progress().unwrap();
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = session.control_write_tracked(ControlInput::SubmitKey);
        let third = session.control_write(ControlInput::SubmitKey);
        assert_eq!(session.untracked_tmux_input_count(), 2);

        assert_eq!(session.interrupt_pending_input(), 1);
        assert_eq!(session.interrupt_pending_input(), 0);
        assert_eq!(in_flight.departure_result(), None);
        assert_eq!(
            second.queued_progress().unwrap().departure_result(),
            Some(Err(ControlWriteError::Departing)),
        );
        let refused = session.control_write(ControlInput::Submit);
        assert_eq!(refused.ready(), Some(Err(ControlWriteError::Departing)));

        // Reopening while the first write is still blocked admits new input
        // without resurrecting either cancelled job.
        session.resume_pending_input();
        let after_resume = session.control_write(ControlInput::Submit);
        release.send(()).unwrap();
        assert_eq!(finish(first), Ok(()));
        assert_eq!(in_flight.departure_result(), Some(Ok(())));
        assert!(session.has_submitted_turn());
        assert_eq!(finish(second), Err(ControlWriteError::Departing));
        assert_eq!(finish(third), Err(ControlWriteError::Departing));
        assert_eq!(finish(after_resume), Ok(()));
        assert_eq!(writes.load(Ordering::Acquire), 2);
        assert_eq!(session.untracked_tmux_input_count(), 0);
        session.kill();
    }

    #[test]
    fn a_tmux_fence_reports_failed_queued_input_and_a_retry_has_its_own_boundary() {
        let (started, start) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        let route = TmuxInputRoute::new("muxel_p_1", true, move |args, _| {
            Ok(match admitted_args(args)[0].as_str() {
                "list-panes" => output(0, AGENT_PANES, ""),
                "send-keys" => {
                    started.send(()).unwrap();
                    released.lock().recv().unwrap()
                }
                _ => output(0, "%7\n", ""),
            })
        });
        let gate = Arc::new(crate::session::InputGate::default());
        let input = TmuxInput::new(route, gate.clone());
        let epoch = gate.epoch();
        let first = input
            .deliver(ControlInput::Submit, epoch, None, false, || {})
            .unwrap();
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let (_, fence) = input.fence_after(|| gate.hold_departure());
        let fence = fence.unwrap();
        let refused = input.deliver(ControlInput::Submit, epoch, None, false, || {
            panic!("a held write must commit no admission facts");
        });
        assert!(matches!(refused, Err(ControlWriteError::Closed(_))));
        assert!(matches!(
            fence.try_recv(),
            Err(async_channel::TryRecvError::Empty)
        ));
        release.send(output(1, "", "delivery failed")).unwrap();
        assert!(matches!(finish(first), Err(ControlWriteError::Refused(_))));
        let error = fence.recv_blocking().unwrap().unwrap_err();
        assert!(error.to_string().contains("delivery failed"), "{error}");

        gate.release_departure();
        let second = input
            .deliver(ControlInput::Submit, epoch, None, false, || {})
            .unwrap();
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let cancelled = input
            .deliver(ControlInput::Submit, epoch, None, false, || {})
            .unwrap();
        gate.hold();
        gate.resume();
        let (_, retry) = input.fence_after(|| gate.hold_departure());
        let retry = retry.unwrap();
        assert!(matches!(
            retry.try_recv(),
            Err(async_channel::TryRecvError::Empty)
        ));
        release.send(output(0, "", "")).unwrap();
        finish(second).unwrap();
        assert!(matches!(
            finish(cancelled),
            Err(ControlWriteError::Closed(_))
        ));
        retry.recv_blocking().unwrap().unwrap();
    }

    #[test]
    fn a_tmux_worker_that_dies_fails_only_the_hold_with_outstanding_input() {
        let (started, start) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        let route = TmuxInputRoute::new("muxel_p_1", true, move |args, _| {
            if admitted_args(args)[0] == "list-panes" {
                return Ok(output(0, AGENT_PANES, ""));
            }
            started.send(()).unwrap();
            released.lock().recv().unwrap();
            panic!("fixture stops the worker inside a command");
        });
        let gate = Arc::new(crate::session::InputGate::default());
        let input = TmuxInput::new(route, gate.clone());
        let write = input
            .deliver(ControlInput::Submit, gate.epoch(), None, false, || {})
            .unwrap();
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let queued = input
            .deliver(ControlInput::Submit, gate.epoch(), None, false, || {})
            .unwrap();
        let (_, fence) = input.fence_after(|| gate.hold_departure());
        let fence = fence.unwrap();
        release.send(()).unwrap();
        assert!(fence.recv_blocking().is_err());
        assert!(matches!(finish(write), Err(ControlWriteError::Unknown(_))));
        assert!(matches!(finish(queued), Err(ControlWriteError::Unknown(_))));

        let deadline = Instant::now() + Duration::from_secs(5);
        while input.shared.dispatch.lock().worker_end.is_none() {
            assert!(
                Instant::now() < deadline,
                "the worker's exit was not recorded"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        gate.release_departure();
        let (_, retry) = input.fence_after(|| gate.hold_departure());
        assert!(
            retry.is_none_or(|fence| matches!(fence.recv_blocking(), Ok(Ok(())))),
            "an earlier worker exit blocked the next hold"
        );
        gate.release_departure();
        assert!(matches!(
            input.deliver(ControlInput::Submit, gate.epoch(), None, false, || {}),
            Err(ControlWriteError::Refused(_))
        ));
    }

    #[test]
    fn an_exited_pty_without_actor_input_does_not_block_a_tmux_fence() {
        let (started, start) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let released = Mutex::new(released);
        let route = TmuxInputRoute::new("muxel_p_1", true, move |args, _| {
            Ok(match admitted_args(args)[0].as_str() {
                "list-panes" => output(0, AGENT_PANES, ""),
                "send-keys" => {
                    started.send(()).unwrap();
                    released.lock().recv().unwrap();
                    output(0, "", "")
                }
                _ => output(0, "%7\n", ""),
            })
        });
        let spec = if cfg!(windows) {
            CommandSpec::program(
                "cmd.exe",
                ["/D", "/C", "exit", "0"].map(String::from).to_vec(),
            )
        } else {
            CommandSpec::program("/bin/sh", vec!["-c".into(), "exit 0".into()])
        };
        let (session, output) =
            TerminalSession::spawn(spec.with_tmux_input(route), 80, 24).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match output.try_recv() {
                Ok(PtyChunk::Exit { .. }) => break,
                Ok(PtyChunk::Output(_)) | Err(async_channel::TryRecvError::Empty) => {}
                Err(async_channel::TryRecvError::Closed) => panic!("fixture lost its exit event"),
            }
            assert!(Instant::now() < deadline, "the PTY child did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
        let write = session.control_write(ControlInput::Submit);
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut acked = std::pin::pin!(session.hold_for_departure().acked());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(acked.as_mut().poll(&mut cx).is_pending());
        release.send(()).unwrap();
        finish(write).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = loop {
            if let std::task::Poll::Ready(result) = acked.as_mut().poll(&mut cx) {
                break result;
            }
            assert!(Instant::now() < deadline, "the tmux fence did not settle");
            std::thread::sleep(Duration::from_millis(5));
        };
        result.unwrap();
    }

    /// Held for closing, a tmux client's pane takes no ctl input, and a write
    /// queued before the hold stays dead after Undo, as a PTY write does.
    #[test]
    fn a_close_hold_stops_ctl_input_through_tmux_and_queued_writes_stay_dead() {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let route = TmuxInputRoute::new(
            "muxel_p_1",
            true,
            move |args: &[String], stdin: Option<&[u8]>| {
                let args = admitted_args(args);
                seen.lock().push((args.to_vec(), stdin.map(<[u8]>::to_vec)));
                Ok(match args[0].as_str() {
                    "list-panes" => output(0, AGENT_PANES, ""),
                    // Each key press waits to be let through, so the writes
                    // behind it stay queued.
                    "send-keys" => {
                        let _ = released.lock().recv();
                        output(0, "", "")
                    }
                    _ => output(0, "", ""),
                })
            },
        );
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) =
            TerminalSession::spawn(spec.with_tmux_input(route), 80, 24).expect("spawn PTY");
        let pressing = session.control_write(ControlInput::Keys {
            keys: vec![Key::Enter],
            app_cursor: false,
        });
        let queued = session.control_write(ControlInput::Submit);
        let deadline = Instant::now() + Duration::from_secs(15);
        while !commands(&calls).contains(&"send-keys".to_string()) {
            assert!(Instant::now() < deadline, "the first press never ran");
            std::thread::sleep(Duration::from_millis(5));
        }

        session.hold_input();
        let held = session.control_write(ControlInput::Paste("held".into()));
        assert!(
            matches!(held.ready(), Some(Err(ControlWriteError::Closed(_)))),
            "{held:?}"
        );
        // Undo, then let the press in flight finish.
        session.resume_input();
        release.send(()).unwrap();
        finish(pressing).unwrap();
        let dead = finish(queued);
        assert!(
            matches!(dead, Err(ControlWriteError::Closed(_))),
            "{dead:?}"
        );
        assert!(!session.has_submitted_turn());

        // Input made after Undo goes through.
        release.send(()).unwrap();
        finish(session.control_write(ControlInput::Submit)).unwrap();
        assert!(session.has_submitted_turn());
        let typed: Vec<_> = commands(&calls)
            .into_iter()
            .filter(|command| command != "list-panes")
            .collect();
        assert_eq!(typed, ["send-keys", "send-keys"]);
        session.kill();
    }

    #[test]
    fn a_refused_paste_reports_failure_and_deletes_its_buffer() {
        let (route, calls) = route(|args| {
            Ok(match args[0].as_str() {
                "load-buffer" => output(1, "", "target pane has exited\n"),
                // The pane is still there.
                "display-message" => output(0, "%7\n", ""),
                _ => output(0, "", ""),
            })
        });
        let input = TmuxInput::new(route, Arc::default());
        let error = deliver(&input, ControlInput::Paste("x".into())).unwrap_err();
        assert_eq!(
            error,
            ControlWriteError::Refused("target pane has exited".into())
        );
        assert_eq!(
            commands(&calls),
            [
                "list-panes",
                "load-buffer",
                "delete-buffer",
                "display-message"
            ]
        );
        let calls = calls.lock();
        let buffer = &calls[1].0[2];
        assert_eq!(calls[2].0, ["delete-buffer", "-b", buffer.as_str()]);
        assert_eq!(
            calls[3].0,
            ["display-message", "-p", "-t", "%7", "#{pane_id}"]
        );
    }

    #[test]
    fn a_pinned_pane_that_has_gone_is_unresolved_and_never_replaced() {
        // Every command on the pane, its existence check included.
        let (route, calls) = route(|_| Ok(output(1, "", "can't find pane: %7\n")));
        let input = TmuxInput::new(route, Arc::default());
        for write in [
            ControlInput::Paste("x".into()),
            ControlInput::Submit,
            ControlInput::Keys {
                keys: vec![Key::Char('x')],
                app_cursor: false,
            },
        ] {
            let error = deliver(&input, write).unwrap_err();
            assert!(
                matches!(&error, ControlWriteError::Unresolved(why) if why.contains("tmux pane %7 is gone")),
                "{error:?}"
            );
            assert!(!error.may_have_typed());
        }
        assert_eq!(input.pinned_pane().as_deref(), Some("%7"));
        let lookups = commands(&calls)
            .iter()
            .filter(|command| *command == "list-panes")
            .count();
        assert_eq!(lookups, 1, "a pane that has gone is never looked up again");
    }

    #[test]
    fn an_unanswered_command_is_reported_as_unknown_not_refused() {
        let (route, _) = route(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")));
        let input = TmuxInput::new(route, Arc::default());
        let error = deliver(&input, ControlInput::Submit).unwrap_err();
        assert!(matches!(error, ControlWriteError::Unknown(_)), "{error:?}");
        assert!(error.may_have_typed());
    }

    #[test]
    fn a_pane_that_cant_be_found_is_refused_and_never_falls_back() {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let route = TmuxInputRoute::new(
            "muxel_p_1",
            true,
            move |args: &[String], stdin: Option<&[u8]>| {
                seen.lock().push((args.to_vec(), stdin.map(<[u8]>::to_vec)));
                // The agent's pane has gone; the user's split is left.
                Ok(output(0, "muxel_p_1:%9:0\n", ""))
            },
        );
        let input = TmuxInput::new(route, Arc::default());
        let error = deliver(&input, ControlInput::Paste("x".into())).unwrap_err();
        assert!(
            matches!(&error, ControlWriteError::Unresolved(why) if why.contains("created with has gone")),
            "{error:?}"
        );
        // Inside the backoff window: refused without running tmux.
        let error = deliver(&input, ControlInput::Submit).unwrap_err();
        assert!(
            matches!(&error, ControlWriteError::Unresolved(why) if why.contains("the next can run in 2 s")),
            "{error:?}"
        );
        assert_eq!(
            commands(&calls),
            ["list-panes"],
            "nothing is typed anywhere without the agent's pane"
        );
        assert_eq!(input.pinned_pane(), None);
    }

    /// The wait after each failed lookup in a row: two seconds, doubling, at
    /// most two minutes.
    #[test]
    fn pane_lookups_back_off_from_two_seconds_to_two_minutes() {
        let secs = |failures| PinBackoff::delay(failures).as_secs();
        let schedule: Vec<u64> = (0..=9).map(secs).collect();
        assert_eq!(schedule, [0, 2, 4, 8, 16, 32, 64, 120, 120, 120]);
        assert_eq!(secs(u32::MAX), 120);

        let t0 = Instant::now();
        let mut backoff = PinBackoff::default();
        assert_eq!(backoff.wait(t0), None, "the first lookup runs at once");
        backoff.failed(t0);
        assert_eq!(backoff.wait(t0), Some(Duration::from_secs(2)));
        assert_eq!(
            backoff.wait(t0 + Duration::from_millis(500)),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(backoff.wait(t0 + Duration::from_secs(2)), None);
        backoff.failed(t0 + Duration::from_secs(2));
        assert_eq!(
            backoff.wait(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(4))
        );
    }

    /// A pane that can't be found runs one lookup per backoff window however
    /// often writes come, and once found is never looked up again.
    #[test]
    fn writes_inside_the_backoff_window_run_no_tmux() {
        let lookups = Arc::new(AtomicUsize::new(0));
        let found = Arc::new(AtomicBool::new(false));
        let route = {
            let (lookups, found) = (lookups.clone(), found.clone());
            TmuxInputRoute::new("muxel_p_1", true, move |args: &[String], _| {
                assert_eq!(args[0], "list-panes");
                lookups.fetch_add(1, Ordering::SeqCst);
                Ok(if found.load(Ordering::SeqCst) {
                    output(0, AGENT_PANES, "")
                } else {
                    output(
                        1,
                        "",
                        "ssh: connect to host h port 22: Connection refused\n",
                    )
                })
            })
        };
        let shared = Shared {
            pin: Mutex::new(None),
            backoff: Mutex::new(PinBackoff::default()),
            closed: AtomicBool::new(false),
            gate: Arc::default(),
            pending: AtomicUsize::new(0),
            untracked: AtomicUsize::new(0),
            dispatch: Mutex::default(),
            completed: Default::default(),
        };
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        // A write every second; lookups run only at 0, 2, 6, 14 and 30 s.
        let mut ran_at = Vec::new();
        for second in 0..=30 {
            let before = lookups.load(Ordering::SeqCst);
            let error = pinned_pane(&route, &shared, at(second)).unwrap_err();
            assert!(
                matches!(error, ControlWriteError::Unresolved(_)),
                "{error:?}"
            );
            if lookups.load(Ordering::SeqCst) > before {
                ran_at.push(second);
            }
        }
        assert_eq!(ran_at, [0, 2, 6, 14, 30]);

        found.store(true, Ordering::SeqCst);
        assert!(
            pinned_pane(&route, &shared, at(31)).is_err(),
            "still waiting"
        );
        assert_eq!(pinned_pane(&route, &shared, at(62)).unwrap().id, "%7");
        assert_eq!(pinned_pane(&route, &shared, at(63)).unwrap().id, "%7");
        assert_eq!(lookups.load(Ordering::SeqCst), 6);
    }
}

/// ctl input through a real tmux, to an agent pane behind an attached client,
/// on a throwaway socket no muxel profile uses. No shell grant exists at this
/// level: these writes are what an agent pane gets with the grant off. Skipped
/// where tmux isn't installed; CI installs it. Nothing here runs
/// `capture-pane`: what the client shows is read from its own terminal.
#[cfg(all(test, unix))]
mod real_tmux_tests {
    use super::tests::finish;
    use super::{ControlInput, ControlWriteError, TmuxInputRoute};
    use crate::session::{CommandSpec, PtyChunk, PtyReceiver, TerminalSession};
    use muxel_core::{control::Key, tmux};
    use std::{
        io::{self, Write as _},
        path::{Path, PathBuf},
        process::{Command, Output, Stdio},
        sync::Arc,
        time::{Duration, Instant},
    };

    /// A recorder pane: `sh RECORDER <file> <label> <mode>`. With mode
    /// `bracketed` it asks for bracketed paste, as agents' editors do. It takes
    /// its terminal raw so every byte arrives as sent, says `<label> ready`
    /// (tmux reads a pane's output in order, so its paste mode is set once that
    /// shows in the client) and records every byte in `<file>`.
    const RECORDER: &str = "[ \"$3\" = bracketed ] && printf '\\033[?2004h'\nstty raw -echo\nprintf '%s ready\\r\\n' \"$2\"\nexec cat > \"$1\"\n";

    #[derive(Clone, Copy)]
    enum Mode {
        Bracketed,
        Plain,
    }

    impl Mode {
        fn arg(self) -> &'static str {
            match self {
                Self::Bracketed => "bracketed",
                Self::Plain => "plain",
            }
        }
    }

    fn tmux_command(socket: &str) -> Command {
        let mut tmux = Command::new("tmux");
        tmux.args(["-L", socket, "-f", "/dev/null"])
            .env_remove("TMUX");
        tmux
    }

    /// What muxel's runner does for a local pane, without its deadline.
    fn run(socket: &str, args: &[String], stdin: Option<&[u8]>) -> io::Result<Output> {
        let mut child = tmux_command(socket)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(data) = stdin {
            // As there, tmux's answer decides: it can refuse and exit without reading this.
            let _ = child.stdin.take().unwrap().write_all(data);
        }
        child.wait_with_output()
    }

    /// A terminal running `tmux new-session -A` for `name`: it creates the
    /// session with the agent recorder as its program, or attaches to it.
    fn client(socket: &str, name: &str, launch: &[String]) -> (Arc<TerminalSession>, PtyReceiver) {
        client_with_guard(socket, name, launch, false)
    }

    fn client_with_guard(
        socket: &str,
        name: &str,
        launch: &[String],
        legacy: bool,
    ) -> (Arc<TerminalSession>, PtyReceiver) {
        let mut args: Vec<String> = ["-L", socket, "-f", "/dev/null"].map(String::from).into();
        args.extend(["new-session", "-A", "-s", name, "--"].map(String::from));
        args.extend(tmux::control_pane_program(&launch[0], &launch[1..]));
        let route_socket = socket.to_string();
        let route =
            TmuxInputRoute::new(name, true, move |args: &[String], stdin: Option<&[u8]>| {
                let mut args = args.to_vec();
                if legacy && args[0] == "list-panes" {
                    // Exercise the real mode-query/write path on the installed
                    // server without requiring an unsafe historical binary.
                    let format = args.last_mut().unwrap();
                    *format = format.replace("#{version}", "2.1");
                }
                run(&route_socket, &args, stdin)
            });
        let mut spec = CommandSpec::program("tmux", args).with_tmux_input(route);
        spec.env_remove.push("TMUX".into());
        TerminalSession::spawn(spec, 80, 24).expect("spawn tmux client")
    }

    struct Agent {
        socket: String,
        name: String,
        dir: PathBuf,
        script: PathBuf,
        recv: PathBuf,
        launch: Vec<String>,
        session: Arc<TerminalSession>,
        rx: PtyReceiver,
    }

    /// Another client terminal on the agent's session, as after muxel
    /// restarts or reconnects.
    struct Client {
        session: Arc<TerminalSession>,
        _rx: PtyReceiver,
    }

    impl Drop for Client {
        fn drop(&mut self) {
            self.session.kill();
        }
    }

    impl Agent {
        /// A tmux client in a terminal, attached to a session whose one pane
        /// runs an agent that asks for bracketed paste. No ctl write has looked
        /// up its pane yet.
        fn start() -> Option<Self> {
            Self::start_as(Mode::Bracketed)
        }

        fn start_as(mode: Mode) -> Option<Self> {
            Self::start_with_guard(mode, false)
        }

        fn start_with_guard(mode: Mode, legacy: bool) -> Option<Self> {
            let Ok(version) = Command::new("tmux").arg("-V").output() else {
                eprintln!("tmux is not installed; skipping");
                return None;
            };
            let id = uuid::Uuid::new_v4().simple().to_string();
            let socket = format!("mxltest-{id}");
            let dir = std::env::temp_dir().join(format!("muxel-ctl-tmux-{id}"));
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("recorder.sh");
            std::fs::write(&script, RECORDER).unwrap();
            let recv = dir.join("agent.bin");
            let name = format!("muxel_ctl_{}", &id[..8]);
            let launch: Vec<String> = vec![
                "sh".into(),
                script.display().to_string(),
                recv.display().to_string(),
                "agent".into(),
                mode.arg().into(),
            ];
            let (session, rx) = client_with_guard(&socket, &name, &launch, legacy);
            let agent = Self {
                socket,
                name,
                dir,
                script,
                recv,
                launch,
                session,
                rx,
            };
            agent.until("the client attached to the agent", |agent| {
                agent.recv.exists()
                    && agent.shows("agent ready")
                    && agent.format("#{session_attached}") == "1"
            });
            assert!(agent.session.delivers_through_tmux());
            assert_eq!(agent.session.tmux_input_pane(), None);
            eprintln!(
                "real {}: {} attached",
                String::from_utf8_lossy(&version.stdout).trim(),
                agent.name
            );
            Some(agent)
        }

        /// Whether the client's terminal shows `text`: what tmux drew there.
        fn shows(&self, text: &str) -> bool {
            self.session.recent_text(50).contains(text)
        }

        fn tmux(&self, args: &[&str]) -> Output {
            let out = tmux_command(&self.socket)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "tmux {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            out
        }

        fn target(&self) -> String {
            format!("={}:", self.name)
        }

        /// `format` for the session's active pane.
        fn format(&self, format: &str) -> String {
            let out = tmux_command(&self.socket)
                .args(["display-message", "-p", "-t", &self.target(), format])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        }

        fn windows(&self) -> usize {
            let out = self.tmux(&["list-windows", "-t", &self.target(), "-F", "#{window_id}"]);
            String::from_utf8_lossy(&out.stdout).lines().count()
        }

        fn buffers(&self) -> String {
            let out = tmux_command(&self.socket)
                .args(["list-buffers", "-F", "#{buffer_name}"])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        /// Run another recorder in a new pane made by `command` (such as
        /// `new-window`) with it as the pane's program, as a user would, and
        /// wait until it is ready; returns the file it records into.
        fn open(&self, command: &str, label: &str, mode: Mode) -> PathBuf {
            let recv = self.dir.join(format!("{label}.bin"));
            let (target, script, file) = (
                self.target(),
                self.script.display().to_string(),
                recv.display().to_string(),
            );
            self.tmux(&[
                command,
                "-t",
                &target,
                "sh",
                &script,
                &file,
                label,
                mode.arg(),
            ]);
            self.until(&format!("the {label} was ready"), |agent| {
                recv.exists() && agent.shows(&format!("{label} ready"))
            });
            recv
        }

        /// Split the window with no command, as a user's split runs their
        /// shell (here a recorder set as the default shell): the new pane has
        /// no start command, and is active.
        fn split_shell(&self, label: &str) -> PathBuf {
            let recv = self.dir.join(format!("{label}.bin"));
            let shell = self.dir.join(format!("{label}.sh"));
            // A shell writes it. If this process did, a child that another test just
            // forked could still have it open, and Linux won't run a file that is open
            // for writing.
            let written = std::process::Command::new("/bin/sh")
                .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"", "sh"])
                .arg(&shell)
                .arg(format!(
                    "#!/bin/sh\nexec sh '{}' '{}' '{label}' plain\n",
                    self.script.display(),
                    recv.display()
                ))
                .status()
                .unwrap();
            assert!(written.success());
            self.tmux(&[
                "set-option",
                "-g",
                "default-shell",
                &shell.display().to_string(),
            ]);
            self.tmux(&["split-window", "-t", &self.target()]);
            self.until(&format!("the {label} was ready"), |agent| {
                recv.exists() && agent.shows(&format!("{label} ready"))
            });
            assert_eq!(
                self.format("#{pane_start_command}"),
                "",
                "a split without a command has no start command"
            );
            recv
        }

        fn split_default_command(&self, label: &str) -> PathBuf {
            let recv = self.dir.join(format!("{label}.bin"));
            let command = format!(
                "sh {} {} {} plain",
                muxel_core::ssh::sh_quote(&self.script.display().to_string()),
                muxel_core::ssh::sh_quote(&recv.display().to_string()),
                muxel_core::ssh::sh_quote(label)
            );
            self.tmux(&[
                "set-option",
                "-t",
                &self.target(),
                "default-command",
                &command,
            ]);
            self.tmux(&["split-window", "-t", &self.target()]);
            self.until("the default-command split was ready", |agent| {
                recv.exists() && agent.shows(&format!("{label} ready"))
            });
            assert!(!self.format("#{pane_start_command}").is_empty());
            recv
        }

        /// A second client terminal attached to the same session.
        fn attach_again(&self) -> Client {
            let (session, rx) = client(&self.socket, &self.name, &self.launch);
            self.until("the second client attached", |agent| {
                agent.format("#{session_attached}") == "2"
            });
            Client { session, _rx: rx }
        }

        fn write(&self, input: ControlInput) -> Result<(), ControlWriteError> {
            finish(self.session.control_write(input))
        }

        fn keys(&self, keys: &[Key]) -> Result<(), ControlWriteError> {
            self.write(ControlInput::Keys {
                keys: keys.to_vec(),
                app_cursor: false,
            })
        }

        fn received(&self) -> Vec<u8> {
            read(&self.recv)
        }

        /// Pump the client's output into its terminal, as muxel's does, until
        /// `ready`, or fail the test.
        fn until(&self, what: &str, ready: impl Fn(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                while let Ok(chunk) = self.rx.try_recv() {
                    if let PtyChunk::Output(bytes) = chunk {
                        self.session.process_output(&bytes);
                    }
                }
                if ready(self) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting until {what}; the agent got {:?}",
                    String::from_utf8_lossy(&self.received())
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn until_received(&self, expected: &[u8]) {
            let what = format!("the agent got {:?}", String::from_utf8_lossy(expected));
            self.until(&what, |agent| agent.received() == expected);
        }

        /// What the client terminal's own paste mode is now, for the log: muxel
        /// sees only this, never the agent pane's.
        fn log_client_mode(&self, when: &str) {
            eprintln!(
                "{when}: the client terminal's bracketed paste is {}",
                if self.session.is_bracketed_paste() {
                    "on"
                } else {
                    "off"
                }
            );
        }
    }

    impl Drop for Agent {
        fn drop(&mut self) {
            let path =
                Some(self.format("#{socket_path}")).filter(|path| path.ends_with(&self.socket));
            let _ = tmux_command(&self.socket).arg("kill-server").output();
            self.session.kill();
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn read(path: &Path) -> Vec<u8> {
        std::fs::read(path).unwrap_or_default()
    }

    /// ctl `keys ctrl-b c` is the prefix and "new window" to the client, but
    /// to the pane it is two bytes; and an extended-key encoding of ctrl-b
    /// (`esc [ 9 8 ; 5 u`), which a tmux client decodes back into the prefix,
    /// is bytes too.
    #[test]
    fn ctl_keys_reach_the_agent_as_bytes_and_open_no_window() {
        let Some(agent) = Agent::start() else { return };
        assert_eq!(agent.windows(), 1);
        agent.keys(&[Key::Ctrl('b'), Key::Char('c')]).unwrap();
        agent.until_received(b"\x02c");
        assert_eq!(agent.windows(), 1, "ctrl-b c opened a tmux window");

        let extended = [
            Key::Escape,
            Key::Char('['),
            Key::Char('9'),
            Key::Char('8'),
            Key::Char(';'),
            Key::Char('5'),
            Key::Char('u'),
            Key::Char('c'),
        ];
        agent.keys(&extended).unwrap();
        agent.until_received(b"\x02c\x1b[98;5uc");
        assert_eq!(agent.windows(), 1, "esc [ 9 8 ; 5 u c opened a tmux window");

        // Characters outside ASCII arrive as their UTF-8 bytes, unbracketed.
        agent
            .keys(&[Key::Char('é'), Key::Char('✓'), Key::Char('x')])
            .unwrap();
        agent.until_received("\x02c\x1b[98;5ucé✓x".as_bytes());

        // The same two bytes typed into the client do open one: the old path.
        agent.session.write_input(b"\x02c");
        agent.until("the client opened a window", |agent| agent.windows() == 2);
    }

    #[test]
    fn a_user_root_binding_in_ctl_text_does_not_fire() {
        let Some(agent) = Agent::start() else { return };
        agent.tmux(&["bind-key", "-n", "@", "new-window"]);
        agent.write(ControlInput::Paste("a@b".into())).unwrap();
        agent.keys(&[Key::Char('@')]).unwrap();
        agent.until_received(b"\x1b[200~a@b\x1b[201~@");
        assert_eq!(agent.windows(), 1, "the user's `bind -n @` fired");

        agent.session.write_input(b"@");
        agent.until("the client ran the binding", |agent| agent.windows() == 2);
    }

    #[test]
    fn a_multi_line_unicode_prompt_arrives_as_one_paste_and_enter_submits_once() {
        let Some(agent) = Agent::start() else { return };
        let prompt = "first line \u{2713} \u{e9}\nsecond \u{2014} \u{65e5}\u{672c}; $HOME `id` 'q' \"d\" \\\r\n\tthird\x1b[31m end";
        agent.write(ControlInput::Paste(prompt.into())).unwrap();
        agent.write(ControlInput::Submit).unwrap();
        let mut expected = b"\x1b[200~".to_vec();
        expected.extend(
            prompt
                .replace('\x1b', "")
                .replace("\r\n", "\r")
                .replace('\n', "\r")
                .as_bytes(),
        );
        expected.extend(b"\x1b[201~\r");
        agent.until_received(&expected);
        let buffers = agent.buffers();
        assert!(
            !buffers.contains("muxel-ctl-"),
            "the paste left its buffer: {buffers}"
        );
        // Nothing more arrives: one paste, one Enter.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(agent.received(), expected);
    }

    #[test]
    fn copy_mode_preserves_the_users_view_and_refuses_input_until_they_leave() {
        for legacy in [false, true] {
            let Some(agent) = Agent::start_with_guard(Mode::Bracketed, legacy) else {
                return;
            };
            let pane = agent.format("#{pane_id}");
            agent.tmux(&["copy-mode", "-t", &pane]);
            assert_eq!(agent.format("#{pane_in_mode}"), "1");
            for write in [
                ControlInput::Paste("no".into()),
                ControlInput::Submit,
                ControlInput::Keys {
                    keys: vec![Key::Enter],
                    app_cursor: false,
                },
            ] {
                let error = agent.write(write).unwrap_err();
                assert!(matches!(error, ControlWriteError::InMode(_)), "{error:?}");
                assert!(!error.may_have_typed());
                assert_eq!(agent.format("#{pane_in_mode}"), "1");
            }
            assert!(agent.received().is_empty());
            agent.tmux(&["send-keys", "-t", &pane, "-X", "cancel"]);
            agent.write(ControlInput::Paste("yes".into())).unwrap();
            agent.write(ControlInput::Submit).unwrap();
            agent.until_received(b"\x1b[200~yes\x1b[201~\r");
        }
    }

    /// In a browser the wheel scrolls back, and what is typed next is for the agent. Whoever
    /// started copy mode with its own keys goes on in it.
    #[test]
    fn a_viewer_that_scrolled_back_types_to_the_agent() {
        let Some(agent) = Agent::start() else { return };
        agent.tmux(&["set-option", "-g", "mouse", "on"]);
        let lines: String = (1..=300).map(|n| format!("row {n}\r\n")).collect();
        std::fs::write(agent.format("#{pane_tty}"), lines).unwrap();
        agent.until("the rows were there", |agent| agent.shows("row 300"));
        agent.until("the mouse was on", |agent| agent.session.mouse_reporting());
        let mode = |agent: &Agent| agent.format("#{pane_in_mode}");
        for _ in 0..10 {
            agent.session.viewer_moused(b"\x1b[<64;5;5M");
        }
        agent.until("it scrolled back", |agent| {
            agent.format("#{scroll_position}") == "45" && agent.shows("[45/")
        });
        agent.session.viewer_typed("yes").unwrap();
        agent.until_received(b"yes");
        assert_eq!(mode(&agent), "0");

        let pane = agent.format("#{pane_id}");
        agent.tmux(&["copy-mode", "-t", &pane]);
        agent.until("copy mode showed", |agent| agent.shows("[0/"));
        agent.session.viewer_typed("k").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(mode(&agent), "1");
        assert_eq!(agent.received(), b"yes");
    }

    /// `switch-client` leaves the agent's session with no client, and another session's question
    /// on muxel's screen. When the agent's pane is moved to that session, too, it has a client
    /// again, and the question still isn't the agent's.
    #[test]
    fn a_choice_isnt_typed_while_the_client_is_in_another_session() {
        let Some(agent) = Agent::start() else { return };
        let own = agent.format("#{session_id}");
        let answer = |key| {
            agent.write(ControlInput::Answer {
                keys: vec![Key::Char(key)],
                session: Some(own.clone()),
            })
        };
        answer('1').unwrap();
        agent.until_received(b"1");
        let pane = agent.format("#{pane_id}");
        let other = format!("{}_other", agent.name);
        agent.tmux(&["new-session", "-d", "-s", &other, "sleep 60"]);
        let client = agent.tmux(&["list-clients", "-F", "#{client_name}"]).stdout;
        let client = String::from_utf8(client).unwrap();
        let switch = |session: &str| {
            let to = format!("={session}");
            agent.tmux(&["switch-client", "-c", client.trim(), "-t", &to]);
        };
        switch(&other);
        agent.until("the client left", |agent| {
            agent.format("#{session_attached}") == "0"
        });
        let refused = answer('2').unwrap_err();
        assert!(
            matches!(refused, ControlWriteError::Refused(_)),
            "{refused}"
        );
        // `ctl keys` presses what it was told to, whatever is on the screen.
        agent.keys(&[Key::Char('3')]).unwrap();
        agent.until_received(b"13");
        switch(&agent.name);
        agent.until("the client came back", |agent| {
            agent.format("#{session_attached}") == "1"
        });
        answer('4').unwrap();
        agent.until_received(b"134");

        // Its session goes on without the pane.
        agent.tmux(&["new-window", "-d", "-t", &agent.target(), "sleep 60"]);
        switch(&other);
        let behind = format!("={other}:behind");
        let into = format!("={other}:");
        agent.tmux(&["new-window", "-d", "-n", "behind", "-t", &into, "sleep 60"]);
        agent.tmux(&["join-pane", "-d", "-s", &pane, "-t", &behind]);
        let now = agent.tmux(&["display-message", "-p", "-t", &pane, "#{session_attached}"]);
        assert_eq!(String::from_utf8(now.stdout).unwrap().trim(), "1");
        let refused = answer('5').unwrap_err();
        assert!(
            matches!(refused, ControlWriteError::Refused(_)),
            "{refused}"
        );
        agent.keys(&[Key::Char('6')]).unwrap();
        agent.until_received(b"1346");
    }

    #[test]
    fn the_creation_record_survives_a_moved_pane_and_a_default_command_split() {
        let Some(agent) = Agent::start() else { return };
        let pane = agent.format("#{pane_id}");
        // The production launch wrapper records this before exec-ing the agent.
        assert_eq!(agent.format("#{@muxel_control_pane}"), pane);
        let split = agent.split_default_command("split");
        let other = format!("{}_other", agent.name);
        agent.tmux(&["new-session", "-d", "-s", &other, "sleep 60"]);
        agent.tmux(&["join-pane", "-d", "-s", &pane, "-t", &format!("={other}:")]);
        agent.write(ControlInput::Paste("moved".into())).unwrap();
        agent.write(ControlInput::Submit).unwrap();
        agent.until_received(b"\x1b[200~moved\x1b[201~\r");
        assert_eq!(agent.session.tmux_input_pane(), Some(pane));
        assert!(read(&split).is_empty());
    }

    /// The agent's pane asked for bracketed paste and the user's active pane
    /// didn't. tmux brackets a `-p` paste only for a pane that asked, and muxel
    /// can't see which did, so a prompt holding the bracket's own end sequence
    /// must still arrive as one paste.
    #[test]
    fn a_bracketed_agent_gets_one_whole_paste_while_an_unbracketed_pane_is_active() {
        let Some(agent) = Agent::start_as(Mode::Bracketed) else {
            return;
        };
        let split = agent.open("split-window", "split", Mode::Plain);
        agent.log_client_mode("an unbracketed split active");
        agent
            .write(ControlInput::Paste("one\x1b[201~two\r\nthree\nfour".into()))
            .unwrap();
        agent.write(ControlInput::Submit).unwrap();
        let expected = b"\x1b[200~one[201~two\rthree\rfour\x1b[201~\r";
        agent.until_received(expected);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(agent.received(), expected);
        assert!(read(&split).is_empty(), "{:?}", read(&split));
    }

    /// The reverse: the agent's pane didn't ask for bracketed paste and the
    /// user's active pane did. The agent gets the prompt as typed lines, each
    /// break a CR, the key Enter sends, and no ESC to start a sequence.
    #[test]
    fn an_unbracketed_agent_gets_typed_lines_while_a_bracketed_pane_is_active() {
        let Some(agent) = Agent::start_as(Mode::Plain) else {
            return;
        };
        let split = agent.open("split-window", "split", Mode::Bracketed);
        agent.log_client_mode("a bracketed split active");
        agent
            .write(ControlInput::Paste("one\r\ntwo\nthree\x1b[1m end".into()))
            .unwrap();
        agent.write(ControlInput::Submit).unwrap();
        let expected = b"one\rtwo\rthree[1m end\r";
        agent.until_received(expected);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(agent.received(), expected);
        assert!(read(&split).is_empty(), "{:?}", read(&split));
    }

    /// The user splits the agent's window and leaves their shell active; then
    /// the first ctl write, and the first from a client attached later (muxel
    /// restarted or reconnected), both find the agent's pane.
    #[test]
    fn the_agents_pane_is_found_whichever_pane_the_user_left_active() {
        let Some(agent) = Agent::start() else { return };
        // A session created before pane recording was introduced.
        agent.tmux(&[
            "set-option",
            "-u",
            "-t",
            &agent.target(),
            "@muxel_control_pane",
        ]);
        let agent_pane = agent.format("#{pane_id}");
        let shell = agent.split_shell("shell");
        assert_ne!(
            agent.format("#{pane_id}"),
            agent_pane,
            "the shell is active"
        );

        agent.write(ControlInput::Paste("first".into())).unwrap();
        agent.until_received(b"\x1b[200~first\x1b[201~");
        assert_eq!(agent.session.tmux_input_pane(), Some(agent_pane.clone()));

        let again = agent.attach_again();
        assert_eq!(again.session.tmux_input_pane(), None);
        finish(
            again
                .session
                .control_write(ControlInput::Paste("again".into())),
        )
        .unwrap();
        finish(again.session.control_write(ControlInput::Submit)).unwrap();
        agent.until_received(b"\x1b[200~first\x1b[201~\x1b[200~again\x1b[201~\r");
        assert_eq!(again.session.tmux_input_pane(), Some(agent_pane));
        assert!(read(&shell).is_empty(), "{:?}", read(&shell));
    }

    #[test]
    fn a_pane_can_tell_whether_its_launch_made_its_session() {
        let Some(agent) = Agent::start() else { return };
        assert_eq!(agent.session.made_its_tmux_session(), Some(true));
        std::thread::sleep(Duration::from_secs(4)); // tmux counts in seconds
        // A pane started again whose client is still on its way to the host.
        let on_its_way = |name: &str| {
            let socket = agent.socket.clone();
            let run = move |args: &[String], stdin: Option<&[u8]>| run(&socket, args, stdin);
            let route = TmuxInputRoute::new(name, true, run);
            let spec = CommandSpec::program("sleep", vec!["60".into()]).with_tmux_input(route);
            let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn sleep");
            let made = session.made_its_tmux_session();
            session.kill();
            made
        };
        assert_eq!(on_its_way(&agent.name), Some(false));
        assert_eq!(on_its_way("not-made-yet"), None);
        let again = agent.attach_again();
        assert_eq!(again.session.made_its_tmux_session(), Some(false));
    }

    #[test]
    fn ctl_input_stays_on_the_agents_pane_after_the_user_opens_a_window_and_a_split() {
        let Some(agent) = Agent::start() else { return };
        agent.write(ControlInput::Paste("first".into())).unwrap();
        agent.until_received(b"\x1b[200~first\x1b[201~");
        let pinned = agent.session.tmux_input_pane().unwrap();
        let window = agent.open("new-window", "window", Mode::Bracketed);
        let split = agent.open("split-window", "split", Mode::Bracketed);
        assert_ne!(
            agent.format("#{pane_id}"),
            pinned,
            "the split is active now"
        );
        agent
            .write(ControlInput::Paste("to the agent".into()))
            .unwrap();
        agent.write(ControlInput::Submit).unwrap();
        agent.until_received(b"\x1b[200~first\x1b[201~\x1b[200~to the agent\x1b[201~\r");
        assert_eq!(agent.session.tmux_input_pane(), Some(pinned));
        assert!(read(&window).is_empty() && read(&split).is_empty());
    }

    #[test]
    fn a_vanished_pane_fails_delivery_and_nothing_is_typed_anywhere() {
        let Some(agent) = Agent::start() else { return };
        agent.write(ControlInput::Paste("first".into())).unwrap();
        agent.until_received(b"\x1b[200~first\x1b[201~");
        let pinned = agent.session.tmux_input_pane().unwrap();
        // The session, and its client, live on in another window.
        let window = agent.open("new-window", "window", Mode::Bracketed);
        agent.tmux(&["kill-pane", "-t", &pinned]);

        for write in [
            ControlInput::Paste("lost".into()),
            ControlInput::Submit,
            ControlInput::Keys {
                keys: vec![Key::Char('x')],
                app_cursor: false,
            },
        ] {
            let failed = agent.write(write);
            assert!(
                matches!(&failed, Err(ControlWriteError::Unresolved(why)) if why.contains(&pinned)),
                "{failed:?}"
            );
        }
        let buffers = agent.buffers();
        assert!(
            !buffers.contains("muxel-ctl-"),
            "the failed paste left its buffer: {buffers}"
        );
        // The pane is never looked up again for whatever is active now.
        assert_eq!(agent.session.tmux_input_pane(), Some(pinned));
        std::thread::sleep(Duration::from_millis(300));
        assert!(read(&window).is_empty(), "{:?}", read(&window));
    }

    /// The agent's pane has gone before any ctl write and only the user's
    /// shell is left: no pane is found, nothing is typed, and the next lookup
    /// waits out its backoff.
    #[test]
    fn with_the_agents_pane_gone_the_users_shell_is_never_found() {
        let Some(agent) = Agent::start() else { return };
        agent.tmux(&[
            "set-option",
            "-u",
            "-t",
            &agent.target(),
            "@muxel_control_pane",
        ]);
        let agent_pane = agent.format("#{pane_id}");
        let shell = agent.split_shell("shell");
        agent.tmux(&["kill-pane", "-t", &agent_pane]);

        let failed = agent.write(ControlInput::Paste("lost".into()));
        assert!(
            matches!(&failed, Err(ControlWriteError::Unresolved(why)) if why.contains("created with has gone")),
            "{failed:?}"
        );
        let failed = agent.write(ControlInput::Submit);
        assert!(
            matches!(&failed, Err(ControlWriteError::Unresolved(why)) if why.contains("the next can run in")),
            "{failed:?}"
        );
        assert_eq!(agent.session.tmux_input_pane(), None);
        std::thread::sleep(Duration::from_millis(300));
        assert!(read(&shell).is_empty(), "{:?}", read(&shell));
    }
}
