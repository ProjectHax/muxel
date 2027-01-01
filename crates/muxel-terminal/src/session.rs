//! A single terminal session: a PTY child process plus the `alacritty_terminal`
//! emulator state that interprets its output.
//!
//! Threading model: a dedicated OS thread blocks reading the PTY and ships
//! bytes over an async channel. The GPUI thread drains that channel and feeds
//! the bytes through the VTE `Processor` into the `Term` (see `process_output`),
//! so the `Term` is only ever touched from the GPUI thread.

use crate::colors::TerminalPalette;
use crate::cut_screen::{self, CutScreen};
use crate::keymap::{KeyModifiers, key_to_bytes};
use crate::listener::{
    EvidenceRead, LifecycleEvidence, MuxelListener, SharedWriter, TmuxTitles, session_thread_field,
    thread_names,
};
use crate::profile;
use crate::program_status::{
    Event as ProgramStatusEvent, Observer, ProgramStatusSnapshot, ThreadKey,
};
use crate::pty_spawn::spawn_on_pty;
use crate::replies::{GridSize, ImmediateReplies, Replies, ReplyPeer};
use crate::viewers::{HeldSize, MouseInput, TerminalViewer, Viewers};
use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{
    ClipboardType, Config as TermConfig, Osc52, Term, TermDamage, TermMode,
};
use alacritty_terminal::vte::ansi::Processor;
use anyhow::{Context as _, Result};
use muxel_core::pane_work::{LaunchWork, ShellFacts};
use muxel_core::path_paste::{PastePathError, PasteShell};
use muxel_core::recoverable_close::{PromptLine, ShellReading};
use muxel_core::tmux::{PaneArea, PanePlace};
use parking_lot::{Condvar, Mutex};
#[cfg(unix)]
use portable_pty::Child;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

#[path = "input_hold.rs"]
mod input_hold;
pub(crate) use input_hold::InputGate;
pub use input_hold::ShellCloseReading;
use input_hold::{ShellMarks, ShellPrompt};

#[path = "prompt_line.rs"]
mod prompt_line;
use prompt_line::PromptEnd;

/// One close pass shares a fresh process snapshot across its shell panes.
/// Use a new check at expiry; it must not retain the admission snapshot.
#[derive(Default)]
pub struct ShellCloseCheck {
    departure: Option<(Uuid, Option<bool>)>,
    #[cfg(windows)]
    processes: std::cell::OnceCell<Option<crate::shell_process::Snapshot>>,
    #[cfg(windows)]
    expiry: Option<ExpiryShellReadings>,
    #[cfg(test)]
    after_child_probe: Option<fn(&TerminalSession, Option<bool>)>,
}

#[cfg(windows)]
struct ExpiryShellReadings {
    started: Option<Instant>,
    readings: std::collections::HashMap<Uuid, (ShellCloseReading, Option<bool>)>,
}

#[cfg(windows)]
const MAX_EXPIRY_SNAPSHOT_AGE: Duration = Duration::from_millis(100);

#[cfg(windows)]
impl ExpiryShellReadings {
    fn children(&self, id: Uuid, current: ShellCloseReading, now: Instant) -> Option<bool> {
        // A child can start without a mark. Bound the age from the beginning
        // of the walk, including time spent waiting to return to the UI.
        let started = self.started?;
        let &(sampled, children) = self.readings.get(&id)?;
        (sampled == current && now.saturating_duration_since(started) <= MAX_EXPIRY_SNAPSHOT_AGE)
            .then_some(children)
            .flatten()
    }
}

#[cfg(windows)]
#[test]
fn expiry_reading_requires_a_fresh_snapshot_of_the_same_launch_and_prompt() {
    let id = Uuid::new_v4();
    let started = Instant::now();
    let prompt = ShellCloseReading {
        idle: true,
        marks: 2,
        observed: Some(started),
        revision: 1,
        ..ShellCloseReading::default()
    };
    let mut expiry = ExpiryShellReadings {
        started: Some(started),
        readings: [(id, (prompt, Some(true)))].into(),
    };
    assert_eq!(
        expiry.children(id, prompt, started + Duration::from_millis(100)),
        Some(true)
    );
    assert_eq!(
        expiry.children(id, prompt, started + Duration::from_millis(101)),
        None
    );
    assert_eq!(expiry.children(Uuid::new_v4(), prompt, started), None);
    assert_eq!(
        expiry.children(id, ShellCloseReading { marks: 3, ..prompt }, started),
        None
    );
    assert_eq!(
        expiry.children(
            id,
            ShellCloseReading {
                revision: 2,
                ..prompt
            },
            started
        ),
        None
    );
    expiry.readings.insert(id, (prompt, Some(false)));
    assert_eq!(expiry.children(id, prompt, started), Some(false));
    expiry.started = None;
    assert_eq!(expiry.children(id, prompt, started), None);
}

#[cfg(all(windows, test))]
fn close_probe_cmd() -> (Arc<TerminalSession>, PtyReceiver) {
    TerminalSession::spawn(
        CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()]),
        80,
        24,
    )
    .expect("spawn a shell for the process probe")
}

#[cfg(windows)]
#[test]
fn close_admission_reuses_an_older_snapshot_that_covers_the_prompt() {
    let (session, _output) = close_probe_cmd();
    let pid = session.child_pid.expect("shell pid");
    let check = ShellCloseCheck {
        processes: std::cell::OnceCell::from(Some(
            crate::shell_process::Snapshot::without_children_for_test(
                Instant::now() - Duration::from_millis(101),
                pid,
            ),
        )),
        ..ShellCloseCheck::default()
    };
    assert_eq!(session.shell_close_facts(&check, false).child, Some(false));
    ShellMarks::default().advance(b"\x1b]133;A\x07\x1b]133;B\x07", &session.shell_prompt);
    assert!(session.shell_at_prompt());
    assert_eq!(session.shell_close_facts(&check, false).child, None);
}

#[cfg(windows)]
#[test]
fn a_command_mark_during_the_foreground_probe_blocks_expiry() {
    let (session, _output) = close_probe_cmd();
    ShellMarks::default().advance(b"\x1b]133;A\x07\x1b]133;B\x07", &session.shell_prompt);
    let check = ShellCloseCheck {
        expiry: Some(ExpiryShellReadings {
            started: Some(Instant::now()),
            readings: [(session.id, (session.shell_prompt.reading(), Some(false)))].into(),
        }),
        ..ShellCloseCheck::default()
    };
    assert_command_mark_during_foreground_probe(&session, check);
}

#[cfg(all(test, any(windows, unix)))]
fn assert_command_mark_during_foreground_probe(
    session: &TerminalSession,
    mut check: ShellCloseCheck,
) {
    assert!(session.shell_at_prompt());
    check.after_child_probe = Some(|session, child| {
        assert_eq!(child, Some(false), "the process probe saw an idle shell");
        ShellMarks::default().advance(b"\x1b]133;C\x07", &session.shell_prompt);
    });
    let facts = session.shell_close_facts(&check, true);
    assert!(facts.command_started);
    assert!(!facts.reading.at_prompt);
    assert_eq!(facts.child, None);
}

#[cfg(any(unix, test))]
fn unix_foreground_children<Group: Eq>(
    shell_group: Group,
    mut foreground: impl FnMut() -> Option<Group>,
    inspect_shell: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    if foreground()? != shell_group {
        return Some(true);
    }
    let child = inspect_shell();
    if foreground()? != shell_group {
        return Some(true);
    }
    child
}

#[test]
fn unix_foreground_work_takes_precedence_over_shell_identity() {
    assert_eq!(
        unix_foreground_children(
            10,
            || Some(20),
            || panic!("foreign group needs no identity")
        ),
        Some(true)
    );
    let mut groups = [Some(10), Some(20)].into_iter();
    assert_eq!(
        unix_foreground_children(10, || groups.next().flatten(), || Some(false)),
        Some(true)
    );
    let mut groups = [Some(10), None].into_iter();
    assert_eq!(
        unix_foreground_children(10, || groups.next().flatten(), || Some(false)),
        None
    );
}

impl ShellCloseCheck {
    /// A synchronous departure read never starts a process check. Carry the
    /// admission answer only for the launch that supplied it.
    pub fn at_departure(launch: Uuid, child: Option<bool>) -> Self {
        Self {
            departure: Some((launch, child)),
            #[cfg(windows)]
            processes: std::cell::OnceCell::new(),
            #[cfg(windows)]
            expiry: None,
            #[cfg(test)]
            after_child_probe: None,
        }
    }

    /// Collect Windows process and identity evidence on the background executor.
    /// Returned expiry checks cannot start a walk, even for an unsampled pane.
    /// An empty batch performs no I/O.
    pub fn at_expiry(
        #[cfg_attr(not(windows), allow(unused_variables))] sessions: &[Arc<TerminalSession>],
    ) -> Self {
        #[cfg(windows)]
        {
            let check = Self::default();
            let readings = sessions
                .iter()
                .map(|session| {
                    let reading = session.shell_prompt.reading();
                    (
                        session.id,
                        (reading, check.windows_children(session, reading)),
                    )
                })
                .collect();
            let started = check
                .processes
                .into_inner()
                .flatten()
                .map(|snapshot| snapshot.started());
            Self {
                expiry: Some(ExpiryShellReadings { started, readings }),
                ..Self::default()
            }
        }
        #[cfg(not(windows))]
        {
            Self::default()
        }
    }

    #[cfg(windows)]
    fn windows_children(
        &self,
        session: &TerminalSession,
        reading: ShellCloseReading,
    ) -> Option<bool> {
        let (pid, creation) = session.child_pid.zip(session.child_started)?;
        let snapshot = self
            .processes
            .get_or_init(crate::shell_process::Snapshot::read)
            .as_ref()?;
        // Admission shares a walk across the close batch. It must cover the
        // observed prompt, but only expiry bounds the age of that walk.
        if reading
            .observed
            .is_some_and(|observed| observed > snapshot.started())
        {
            return None;
        }
        let children = snapshot.has_children(pid, creation, session.selected_git_image.as_deref());
        (session.shell_prompt.reading() == reading)
            .then_some(children)
            .flatten()
    }
}

#[cfg(all(test, unix))]
#[path = "unix_shell_idle_tests.rs"]
mod unix_shell_idle_tests;

#[cfg(all(test, windows))]
#[path = "windows_shell_close_tests.rs"]
mod windows_shell_close_tests;

struct TermScreen<'a> {
    term: &'a Term<MuxelListener>,
    held: bool,
}

impl<'a> TermScreen<'a> {
    fn new(term: &'a Term<MuxelListener>, processor: &Processor) -> Self {
        Self {
            term,
            held: processor.sync_timeout().sync_timeout().is_some(),
        }
    }
}

impl prompt_line::Screen for TermScreen<'_> {
    fn cursor(&self) -> (i64, usize) {
        let grid = self.term.grid();
        let point = grid.cursor.point;
        (
            grid.history_size() as i64 + i64::from(point.line.0),
            point.column.0,
        )
    }

    fn columns(&self) -> usize {
        self.term.grid().columns()
    }

    fn rows(&self) -> i64 {
        let grid = self.term.grid();
        (grid.history_size() + grid.screen_lines()) as i64
    }

    fn cell(&self, row: i64, column: usize) -> char {
        use alacritty_terminal::index::{Column, Line};
        let grid = self.term.grid();
        grid[Line((row - grid.history_size() as i64) as i32)][Column(column)].c
    }

    fn alternate(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    fn held(&self) -> bool {
        self.held
    }
}

type SharedChildKiller = Arc<Mutex<Box<dyn ChildKiller + Send + Sync>>>;

/// Identity and timestamp attached to one PTY read while profiling is enabled.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PtyReadTiming {
    pub(crate) sequence: u64,
    pub(crate) read_at_us: u64,
}

/// An item produced by the PTY reader thread.
pub enum PtyChunk {
    /// Raw bytes read from the PTY.
    Output(Vec<u8>),
    /// The child exited (or the PTY closed).
    Exit {
        /// Exit code, when the OS reported one within the harvest window.
        ///
        /// Beware: `portable_pty` reports a *signalled* child as `code = 1`
        /// (`ExitStatus::code()` is `None` for a signal, and it falls back to
        /// 1), so this alone cannot distinguish `exit(1)` from "killed". Read
        /// it together with `signal`.
        code: Option<i32>,
        /// The signal name that killed the child (`"Hangup"`, `"Killed"`, …),
        /// when it died on one. This is the field that says *who* ended the
        /// process: a `Hangup` means its PTY master closed, while `Killed`
        /// means something sent SIGKILL.
        signal: Option<String>,
        /// Set when the session ended on a PTY read *error* rather than a clean
        /// EOF — the child may not have exited at all (kept for diagnostics).
        read_error: Option<String>,
    },
}

/// Maximum terminal output retained between the PTY reader and its consumer.
///
/// This matches the UI drain budget; a drain can exceed it by one read. Once
/// a pane reaches the limit, its reader blocks and lets PTY backpressure reach
/// the child.
pub const PTY_OUTPUT_QUEUE_BYTE_CAPACITY: usize = 256 * 1024;

/// Maximum number of output/exit envelopes retained for one terminal.
pub const PTY_OUTPUT_QUEUE_CHUNK_CAPACITY: usize = 64;

/// The rows at the top of a client where tmux's copy mode can say how far back it is.
const COPY_MODE_ROWS: usize = 3;
/// How often the wheel is turned at most to get to the end of tmux's history.
const MAX_TURNS: usize = 1000;
const PTY_READ_BUFFER_BYTES: usize = 64 * 1024;
const _: () = assert!(PTY_READ_BUFFER_BYTES <= PTY_OUTPUT_QUEUE_BYTE_CAPACITY);

/// A point-in-time view of one terminal's output queue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PtyOutputQueueStats {
    /// Output bytes admitted by the reader but not yet received by the consumer.
    pub queued_bytes: usize,
    /// Output or exit envelopes admitted but not yet received.
    pub queued_chunks: usize,
    /// Largest observed value of [`Self::queued_bytes`].
    pub high_water_bytes: usize,
    /// Largest observed value of [`Self::queued_chunks`].
    pub high_water_chunks: usize,
}

/// Largest occupancy a queue reached since the profiler last sampled it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct OutputQueuePeak {
    pub bytes: usize,
    pub chunks: usize,
}

#[derive(Default)]
struct OutputQueueCounters {
    queued_bytes: usize,
    queued_chunks: usize,
    high_water_bytes: usize,
    high_water_chunks: usize,
    /// Peak occupancy since the last [`OutputQueueState::take_profile_peak`],
    /// recorded at admission so a prompt receive cannot hide it.
    profile_peak: OutputQueuePeak,
    receiver_closed: bool,
    /// The owning session was dropped: the reader must never wait for space
    /// again (see [`OutputQueueState::close_session`]).
    session_closed: bool,
    /// The Unix reader's poller, notified when the receiver or the session
    /// closes to wake a reader parked in its wait while the PTY is silent.
    #[cfg(unix)]
    reader_wake: Option<Arc<polling::Poller>>,
}

/// Wake the Unix reader once its stream has closed (the caller has just marked
/// it so, under the same lock, so the woken reader sees it).
///
/// This is a poller notification rather than closing a pipe on purpose. macOS
/// has no `pipe2`, so a pipe is created first and only then marked
/// close-on-exec, and a process another thread spawns in between inherits it.
/// muxel spawns from many threads (git, ssh, other panes' shells), and a child
/// holding the write end would keep this reader asleep after its pane closed,
/// until that unrelated child exited. A notification is no descriptor at all on
/// macOS (kqueue's `EVFILT_USER`) and an eventfd created close-on-exec in one
/// step on Linux.
#[cfg(unix)]
fn wake_reader(counters: &mut OutputQueueCounters) {
    if let Some(poller) = counters.reader_wake.take() {
        let _ = poller.notify();
    }
}

struct OutputQueueState {
    counters: Mutex<OutputQueueCounters>,
    space_available: Condvar,
    byte_capacity: usize,
    chunk_capacity: usize,
    /// Kept here because the session, its receiver and its reader already
    /// share this state for teardown.
    #[cfg(unix)]
    child_hangup: ChildHangup,
    #[cfg(all(test, unix))]
    force_child_exit: AtomicBool,
}

/// Muxel's one SIGHUP to a Unix child. [`TerminalSession::kill`], the
/// session's Drop and the reader (once its stream ends) each ask for it; the
/// first sends it and the others skip it. A program still saving after a
/// SIGHUP may treat a second one as an order to quit at once, or may have
/// restored the default action while it saves, so a repeat would cut that
/// work short. The reader's SIGKILL deadline counts from the claim, which is
/// stamped just before that SIGHUP is sent.
#[cfg(unix)]
#[derive(Default)]
struct ChildHangup {
    sent_at: Mutex<Option<Instant>>,
}

#[cfg(unix)]
impl ChildHangup {
    /// True only for the first caller, which must then send the SIGHUP.
    fn claim(&self) -> bool {
        let mut sent_at = self.sent_at.lock();
        if sent_at.is_some() {
            return false;
        }
        *sent_at = Some(Instant::now());
        true
    }

    fn sent_at(&self) -> Option<Instant> {
        *self.sent_at.lock()
    }
}

impl OutputQueueState {
    fn has_room(&self, counters: &OutputQueueCounters, bytes: usize) -> bool {
        let bytes_fit = if bytes > self.byte_capacity {
            // An oversized read enters only an empty queue.
            counters.queued_bytes == 0
        } else {
            counters.queued_bytes + bytes <= self.byte_capacity
        };
        bytes_fit && counters.queued_chunks < self.chunk_capacity
    }

    /// Wait for room, then account for `bytes`. False when the receiver is
    /// gone, or when the session is gone and the queue is full: after the
    /// session drops, the stream ends rather than wait on a consumer that may
    /// never drain while the platform PTY closes.
    fn admit(&self, bytes: usize) -> bool {
        let mut counters = self.counters.lock();
        loop {
            if counters.receiver_closed {
                return false;
            }
            if self.has_room(&counters, bytes) {
                break;
            }
            if counters.session_closed {
                return false;
            }
            self.space_available.wait(&mut counters);
        }
        counters.queued_bytes += bytes;
        counters.queued_chunks += 1;
        counters.high_water_bytes = counters.high_water_bytes.max(counters.queued_bytes);
        counters.high_water_chunks = counters.high_water_chunks.max(counters.queued_chunks);
        counters.profile_peak.bytes = counters.profile_peak.bytes.max(counters.queued_bytes);
        counters.profile_peak.chunks = counters.profile_peak.chunks.max(counters.queued_chunks);
        true
    }

    fn release(&self, bytes: usize) {
        let mut counters = self.counters.lock();
        if counters.receiver_closed {
            return;
        }
        counters.queued_bytes = counters
            .queued_bytes
            .checked_sub(bytes)
            .expect("released more PTY output bytes than the queue retained");
        counters.queued_chunks = counters
            .queued_chunks
            .checked_sub(1)
            .expect("released an event from an empty PTY output queue");
        self.space_available.notify_one();
    }

    fn close_receiver(&self) {
        let mut counters = self.counters.lock();
        counters.receiver_closed = true;
        counters.queued_bytes = 0;
        counters.queued_chunks = 0;
        #[cfg(unix)]
        wake_reader(&mut counters);
        self.space_available.notify_all();
    }

    /// Called when the owning session drops, before it closes the platform
    /// PTY. Before Windows 11 24H2, `ClosePseudoConsole` waits until its
    /// pending output is drained, so a reader parked here on a receiver that
    /// outlives the session (and may never drain) would stall the caller.
    /// Waking it lets the reader end the stream and drain the PTY itself.
    /// On Unix it also wakes a reader parked in `poll`: a descendant that
    /// ignores SIGHUP can hold the PTY open and silent, so no EOF would come.
    fn close_session(&self) {
        let mut counters = self.counters.lock();
        counters.session_closed = true;
        #[cfg(unix)]
        wake_reader(&mut counters);
        self.space_available.notify_all();
    }

    #[cfg(all(test, unix))]
    fn force_child_exit_for_test(&self) {
        self.force_child_exit.store(true, Ordering::Release);
        self.close_session();
    }

    /// Hand the queue the reader's poller, to notify when the stream closes. A
    /// stream already closed is notified at once, so the reader's first wait
    /// returns.
    #[cfg(unix)]
    fn install_reader_wake(&self, poller: Arc<polling::Poller>) {
        let mut counters = self.counters.lock();
        if counters.receiver_closed || counters.session_closed {
            let _ = poller.notify();
        } else {
            counters.reader_wake = Some(poller);
        }
    }

    /// The reader has stopped waiting, so its poller has no further use; a
    /// receiver kept after the stream ends must not keep it alive.
    #[cfg(unix)]
    fn release_reader_wake(&self) {
        self.counters.lock().reader_wake = None;
    }

    /// Whether the receiver or the session has gone, ending the stream.
    #[cfg(unix)]
    fn is_closed(&self) -> bool {
        let counters = self.counters.lock();
        counters.receiver_closed || counters.session_closed
    }

    fn take_profile_peak(&self) -> OutputQueuePeak {
        let mut counters = self.counters.lock();
        let current = OutputQueuePeak {
            bytes: counters.queued_bytes,
            chunks: counters.queued_chunks,
        };
        std::mem::replace(&mut counters.profile_peak, current)
    }

    fn stats(&self) -> PtyOutputQueueStats {
        let counters = self.counters.lock();
        PtyOutputQueueStats {
            queued_bytes: counters.queued_bytes,
            queued_chunks: counters.queued_chunks,
            high_water_bytes: counters.high_water_bytes,
            high_water_chunks: counters.high_water_chunks,
        }
    }
}

/// Resolve the monitor-thread spawn result. A failed spawn must release a
/// reader blocked on queue admission before closing the Windows pseudoconsole.
#[cfg(windows)]
fn monitor_spawn_result<T>(
    result: std::io::Result<T>,
    output_queue: &OutputQueueState,
    cleanup: impl FnOnce(),
) -> std::io::Result<T> {
    match result {
        Ok(handle) => Ok(handle),
        Err(error) => {
            output_queue.close_session();
            cleanup();
            Err(error)
        }
    }
}

pub(crate) trait OutputQueueItem {
    fn output_bytes(&self) -> usize;
}

impl OutputQueueItem for PtyChunk {
    fn output_bytes(&self) -> usize {
        match self {
            Self::Output(bytes) => bytes.len(),
            Self::Exit { .. } => 0,
        }
    }
}

struct OutputQueueSender<T> {
    tx: async_channel::Sender<T>,
    state: Arc<OutputQueueState>,
}

impl<T: OutputQueueItem> OutputQueueSender<T> {
    fn send_blocking(&self, item: T) -> bool {
        let bytes = item.output_bytes();
        if !self.state.admit(bytes) {
            return false;
        }
        if self.tx.send_blocking(item).is_err() {
            self.state.release(bytes);
            return false;
        }
        true
    }
}

struct OutputQueueReceiverInner<T> {
    rx: async_channel::Receiver<T>,
    state: Arc<OutputQueueState>,
}

impl<T> Drop for OutputQueueReceiverInner<T> {
    fn drop(&mut self) {
        self.rx.close();
        self.state.close_receiver();
    }
}

pub(crate) struct OutputQueueReceiver<T> {
    inner: Arc<OutputQueueReceiverInner<T>>,
}

impl<T> Clone for OutputQueueReceiver<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T: OutputQueueItem> OutputQueueReceiver<T> {
    pub(crate) async fn recv(&self) -> Result<T, async_channel::RecvError> {
        let item = self.inner.rx.recv().await?;
        self.inner.state.release(item.output_bytes());
        Ok(item)
    }

    pub(crate) fn recv_blocking(&self) -> Result<T, async_channel::RecvError> {
        let item = self.inner.rx.recv_blocking()?;
        self.inner.state.release(item.output_bytes());
        Ok(item)
    }

    pub(crate) fn try_recv(&self) -> Result<T, async_channel::TryRecvError> {
        let item = self.inner.rx.try_recv()?;
        self.inner.state.release(item.output_bytes());
        Ok(item)
    }

    pub(crate) fn stats(&self) -> PtyOutputQueueStats {
        self.inner.state.stats()
    }

    /// Peak occupancy since the previous call, for the opt-in profiler.
    pub(crate) fn take_profile_peak(&self) -> OutputQueuePeak {
        self.inner.state.take_profile_peak()
    }
}

fn output_queue<T>(
    byte_capacity: usize,
    chunk_capacity: usize,
) -> (OutputQueueSender<T>, OutputQueueReceiver<T>) {
    assert!(byte_capacity > 0);
    assert!(chunk_capacity > 0);
    let (tx, rx) = async_channel::unbounded();
    let state = Arc::new(OutputQueueState {
        counters: Mutex::new(OutputQueueCounters::default()),
        space_available: Condvar::new(),
        byte_capacity,
        chunk_capacity,
        #[cfg(unix)]
        child_hangup: ChildHangup::default(),
        #[cfg(all(test, unix))]
        force_child_exit: AtomicBool::new(false),
    });
    (
        OutputQueueSender {
            tx,
            state: state.clone(),
        },
        OutputQueueReceiver {
            inner: Arc::new(OutputQueueReceiverInner { rx, state }),
        },
    )
}

/// Receiver for a terminal's bounded output stream.
///
/// Clones compete for events from the same queue; they do not broadcast them.
/// Dropping the last clone ends delivery and wakes queue admission. Unix also
/// wakes a blocked reader; Windows can remain blocked until output or PTY close.
///
/// While the session lives and a receiver keeps draining, every terminal byte
/// arrives, in order, with Exit last. Only teardown loses output: dropping the
/// last receiver ends delivery even while the session lives, and dropping the
/// session ends it as described below.
///
/// A receiver may outlive its [`TerminalSession`]. Events already queued stay
/// receivable, but once the session is gone the reader never waits: not for
/// queue space, and on Unix not for more PTY output. On Unix it stops reading
/// at once, discarding output it has not read even when the queue has room;
/// on Windows it reads until the pseudoconsole closes, delivering while the
/// queue has room. Output that does not fit ends the stream without Exit;
/// otherwise Exit follows if the queue has room for it. Either way the
/// receiver then reports `Closed`.
///
/// On Unix muxel sends the child one SIGHUP, from [`TerminalSession::kill`],
/// the session's Drop or the reader once teardown stops it, whichever comes
/// first. If the reader was still reading when teardown stopped it, it
/// SIGKILLs a child still running five seconds (`CHILD_HANGUP_GRACE`) after
/// that SIGHUP was claimed; the stream does not wait for that. A child that
/// had already closed its PTY handles, so the reader saw EOF or a read error
/// first, is not force-killed, as before. Muxel cannot promise the child those
/// five seconds: the kernel sends its own hangup when the last PTY master
/// closes, which is outside muxel's control.
pub struct PtyReceiver {
    inner: OutputQueueReceiver<PtyChunk>,
}

impl Clone for PtyReceiver {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl std::fmt::Debug for PtyReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyReceiver")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl PtyReceiver {
    /// Wait asynchronously for the next output or exit event.
    pub async fn recv(&self) -> Result<PtyChunk, async_channel::RecvError> {
        self.inner.recv().await
    }

    /// Wait synchronously for the next output or exit event.
    pub fn recv_blocking(&self) -> Result<PtyChunk, async_channel::RecvError> {
        self.inner.recv_blocking()
    }

    /// Receive the next event immediately, if one is ready.
    pub fn try_recv(&self) -> Result<PtyChunk, async_channel::TryRecvError> {
        self.inner.try_recv()
    }

    /// Return current and high-water queue occupancy.
    pub fn stats(&self) -> PtyOutputQueueStats {
        self.inner.stats()
    }
}

/// Internal reader envelope. It preserves the exact public [`PtyChunk`] shape
/// while carrying when each read arrived, and opt-in profiling timing, from the
/// PTY reader to the GPUI drain path.
pub(crate) enum ProfiledPtyChunk {
    Output {
        bytes: Vec<u8>,
        timing: Option<PtyReadTiming>,
        /// When the reader received these bytes. Lifecycle evidence they carry
        /// is stamped with this, not with when the drain parses them.
        read_at: SystemTime,
    },
    Exit {
        code: Option<i32>,
        signal: Option<String>,
        read_error: Option<String>,
    },
}

/// PTY output drained for one parse, with when the reader received each chunk.
#[derive(Default)]
pub(crate) struct PtyOutput {
    bytes: Vec<u8>,
    /// For each chunk in order: where it ends in `bytes`, and when it was read.
    reads: Vec<(usize, SystemTime)>,
}

impl PtyOutput {
    pub(crate) fn push(&mut self, bytes: &[u8], read_at: SystemTime) {
        self.bytes.extend_from_slice(bytes);
        self.reads.push((self.bytes.len(), read_at));
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn chunks(&self) -> impl Iterator<Item = (&[u8], SystemTime)> {
        let mut start = 0;
        self.reads.iter().map(move |&(end, read_at)| {
            let chunk = &self.bytes[start..end];
            start = end;
            (chunk, read_at)
        })
    }
}

impl OutputQueueItem for ProfiledPtyChunk {
    fn output_bytes(&self) -> usize {
        match self {
            Self::Output { bytes, .. } => bytes.len(),
            Self::Exit { .. } => 0,
        }
    }
}

pub(crate) type ProfiledPtyReceiver = OutputQueueReceiver<ProfiledPtyChunk>;

enum PtyChunkSender {
    Public(OutputQueueSender<PtyChunk>),
    Profiled(OutputQueueSender<ProfiledPtyChunk>),
}

impl PtyChunkSender {
    fn queue_state(&self) -> Arc<OutputQueueState> {
        match self {
            Self::Public(tx) => tx.state.clone(),
            Self::Profiled(tx) => tx.state.clone(),
        }
    }

    fn carries_timing(&self) -> bool {
        matches!(self, Self::Profiled(_))
    }

    fn send_output(
        &self,
        bytes: Vec<u8>,
        timing: Option<PtyReadTiming>,
        read_at: SystemTime,
    ) -> bool {
        match self {
            Self::Public(tx) => tx.send_blocking(PtyChunk::Output(bytes)),
            Self::Profiled(tx) => tx.send_blocking(ProfiledPtyChunk::Output {
                bytes,
                timing,
                read_at,
            }),
        }
    }

    fn send_exit(&self, code: Option<i32>, signal: Option<String>, read_error: Option<String>) {
        match self {
            Self::Public(tx) => {
                tx.send_blocking(PtyChunk::Exit {
                    code,
                    signal,
                    read_error,
                });
            }
            Self::Profiled(tx) => {
                tx.send_blocking(ProfiledPtyChunk::Exit {
                    code,
                    signal,
                    read_error,
                });
            }
        }
    }
}

/// What muxel knows at spawn about the provider conversation a launch opens.
/// A scheduled loop owns the conversation its first submitted turn went to
/// only when that conversation was known before the turn (see
/// [`TerminalSession::first_submission_binding`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LaunchBinding {
    /// The provider names its conversation once it runs, as a fresh Codex
    /// launch mints its own thread and publishes it in its title. The first
    /// UUID title begins the launch's first binding.
    #[default]
    Unknown,
    /// The launch opens a known conversation: one muxel pinned with a session
    /// flag (`--session-id`, `--resume`; its id here), or the one a program
    /// that reports no id of its own is in. The launch begins in that binding,
    /// and its first UUID title names it unless it names another pinned id.
    Known(Option<String>),
}

/// Reads a pane's title from outside its PTY. A tmux client forwards none of
/// the titles its pane's program sets unless `set-titles` is on, and one that muxel
/// has it forward proves nothing, so a tmux-wrapped pane's title is read through tmux.
#[derive(Clone)]
pub struct TitleSource(Arc<dyn Fn() -> Option<String> + Send + Sync>);

impl TitleSource {
    /// `read` blocks (it may run a process); it is only ever called from a
    /// background thread, and must bound its own time.
    pub fn new(read: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    pub fn read(&self) -> Option<String> {
        (self.0)()
    }
}

impl std::fmt::Debug for TitleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TitleSource(..)")
    }
}

/// Working directory and OS on a remote SSH host, used to resolve remote file
/// links in terminal output without touching the local filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCwd {
    pub path: String,
    pub os: muxel_core::RemoteOs,
}

/// Background check for whether a resolved remote path exists as a regular file
/// on the pane's SSH host (`Some(true)` = file exists, `Some(false)` = missing
/// or non-file, `None` = SSH unreachable). Injected by the app crate so
/// `muxel-terminal` stays free of SSH I/O.
type RemoteFileProbeFn = dyn Fn(&str) -> Option<bool> + Send + Sync;

#[derive(Clone)]
pub struct RemoteFileProbe {
    check: Arc<RemoteFileProbeFn>,
}

impl RemoteFileProbe {
    pub fn new(check: impl Fn(&str) -> Option<bool> + Send + Sync + 'static) -> Self {
        Self {
            check: Arc::new(check),
        }
    }
}

impl std::fmt::Debug for RemoteFileProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemoteFileProbe(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteFileCheck {
    Exists,
    Absent,
    Pending,
}

pub(crate) enum RemoteProbeWaiter {
    Ready,
    Pending(async_channel::Receiver<()>),
}

impl RemoteProbeWaiter {
    pub(crate) async fn wait(self) {
        if let Self::Pending(rx) = self {
            let _ = rx.recv().await;
        }
    }
}

const REMOTE_PROBE_HIT_TTL: Duration = Duration::from_secs(30);
const REMOTE_PROBE_MISS_TTL: Duration = Duration::from_secs(10);
const REMOTE_PROBE_ERR_TTL: Duration = Duration::from_secs(3);
const REMOTE_PROBE_MAX_IN_FLIGHT: usize = 4;
const REMOTE_PROBE_MAX_ENTRIES: usize = 256;

#[derive(Default)]
struct RemoteProbeCache {
    entries: std::collections::HashMap<String, (Option<bool>, Instant)>,
    in_flight: std::collections::HashSet<String>,
    waiter: Option<async_channel::Sender<()>>,
    pending_refresh: bool,
}

impl RemoteProbeCache {
    fn entry_fresh(result: Option<bool>, checked_at: Instant, now: Instant) -> bool {
        let ttl = match result {
            Some(true) => REMOTE_PROBE_HIT_TTL,
            Some(false) => REMOTE_PROBE_MISS_TTL,
            None => REMOTE_PROBE_ERR_TTL,
        };
        now.saturating_duration_since(checked_at) < ttl
    }

    fn record(&mut self, path: String, result: Option<bool>, now: Instant) {
        self.in_flight.remove(&path);
        if self.entries.len() >= REMOTE_PROBE_MAX_ENTRIES {
            self.entries
                .retain(|_, (res, at)| Self::entry_fresh(*res, *at, now));
            if self.entries.len() >= REMOTE_PROBE_MAX_ENTRIES
                && let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(path, (result, now));
        if let Some(tx) = self.waiter.take() {
            let _ = tx.try_send(());
        }
    }
}

/// What to run in a terminal.
#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub program: String,
    /// A genuine default shell can establish a Unix prompt by foreground
    /// ownership. An explicitly named program needs prompt marks.
    pub default_shell: bool,
    /// Syntax for file arguments at launch, retained across transport wrappers.
    pub paste_shell: PasteShell,
    /// Already resolved literal target. Never repeat PATH/PATHEXT lookup or use
    /// a batch interpreter at the final spawn boundary.
    pub literal_argv: bool,
    /// False for outside-created panes: a failed approved program must surface
    /// its launch error instead of installing a writable default shell.
    pub allow_shell_fallback: bool,
    /// Logical agent program when `program` is a transport/wrapper such as ssh
    /// or tmux. Lifecycle title parsing keys off this, not the local child name.
    pub status_program: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// Remote working directory and OS for SSH panes (never used as a local PTY cwd).
    pub remote_cwd: Option<RemoteCwd>,
    /// Background existence probe for remote file paths in SSH panes.
    pub remote_file_probe: Option<RemoteFileProbe>,
    pub env: Vec<(String, String)>,
    /// Credential for the initial direct program. Muxel drops it from the
    /// launch spec after spawning and never copies it to a fallback.
    pub task_launch_token: Option<muxel_core::control::TaskLaunchToken>,
    /// Variables the child must not have, whether muxel's own environment or
    /// `env` has them.
    pub env_remove: Vec<String>,
    /// Text to type into the terminal shortly after start (system-prompt
    /// "type-in" injection). Handled by the view, not the session.
    pub startup_input: Option<String>,
    /// An admitted Codex or Antigravity task, consumed at native spawn.
    pub startup_argument: Option<String>,
    /// Runtime lease for the first task created through outside control.
    pub startup_turn: Option<muxel_core::control::StartupTurnOwner>,
    /// Where that task's startup reads the provider's title when the PTY can't
    /// see it (a tmux-wrapped pane). Unused by any other automation.
    pub title_source: Option<TitleSource>,
    /// Set when this command is a tmux client: outside-control input then goes
    /// to its tmux pane through tmux, never through the client. See
    /// [`crate::control_input`].
    pub tmux_input: Option<crate::TmuxInputRoute>,
    /// The tmux session this is a client of, when muxel has tmux pass on its agent's titles
    /// ([`muxel_core::tmux::agent_title_args`]). Another session's are dropped then.
    pub titles_of: Option<String>,
    /// Shift+Tab presses to send at startup before typing (runner auto mode).
    pub auto_mode_presses: u8,
    /// The pane may have run before. An agent that its tmux session still runs has had
    /// what muxel types at startup, and gets none of it again.
    pub relaunched: bool,
    /// Press Enter to submit after typing `startup_input` (false = leave it in
    /// the input unsubmitted).
    pub submit: bool,
    /// On-screen strings that mean the agent is actively working (e.g. its
    /// spinner footer). Empty → fall back to the output-activity heuristic.
    pub working_markers: Vec<String>,
    /// On-screen strings that mean the agent is blocked on the user (e.g. a
    /// permission/approval prompt). Empty → no marker-based blocked detection.
    pub blocked_markers: Vec<String>,
    /// Fixed delay (ms) after the agent's first output before startup automation
    /// types into it. 0 = auto (wait for output to go quiet instead).
    pub startup_delay_ms: u32,
    /// Whether the view forwards macOS draft shortcuts after this command starts.
    pub forward_macos_agent_edit_keys: bool,
    /// The provider conversation this launch opens, if muxel knows it.
    pub binding: LaunchBinding,
    /// Whether the command actually resumes an existing provider conversation.
    pub launch_resumed: bool,
    /// Most memory, in bytes, each process in the pane's local tree may
    /// commit (Windows; see [`crate::pane_job`]). `None` = no limit.
    pub memory_limit: Option<u64>,
    /// Argv that starts the program on Unix, put in front of it once the program
    /// has been found: Linux's `systemd-run --user --scope … --` (see
    /// `muxel_core::pane_scope`), which execs it in a scope of its own. The pane
    /// still records the program itself as what it launched. Left off when the
    /// program can't be found, so that failure reads as it always has.
    pub launch_prefix: Vec<String>,
}

impl CommandSpec {
    /// Run the user's default shell. On Windows that's PowerShell (`cmd.exe` is
    /// available as a separate preset); elsewhere it's `$SHELL`.
    pub fn shell() -> Self {
        #[cfg(windows)]
        let program = "powershell.exe".to_string();
        #[cfg(not(windows))]
        let program = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
        Self {
            paste_shell: PasteShell::for_program(Some(&program), PasteShell::default()),
            program,
            default_shell: true,
            literal_argv: false,
            status_program: None,
            allow_shell_fallback: true,
            args: Vec::new(),
            cwd: None,
            remote_cwd: None,
            remote_file_probe: None,
            env: Vec::new(),
            task_launch_token: None,
            env_remove: Vec::new(),
            startup_input: None,
            startup_argument: None,
            auto_mode_presses: 0,
            relaunched: false,
            startup_turn: None,
            title_source: None,
            tmux_input: None,
            titles_of: None,
            submit: true,
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            binding: LaunchBinding::Unknown,
            launch_resumed: false,
            memory_limit: None,
            launch_prefix: Vec::new(),
        }
    }

    /// Run an arbitrary program with arguments.
    pub fn program(program: impl Into<String>, args: Vec<String>) -> Self {
        let program = program.into();
        Self {
            paste_shell: PasteShell::for_program(Some(&program), PasteShell::default()),
            status_program: Some(program.clone()),
            program,
            default_shell: false,
            literal_argv: false,
            args,
            allow_shell_fallback: true,
            cwd: None,
            remote_cwd: None,
            remote_file_probe: None,
            env: Vec::new(),
            task_launch_token: None,
            env_remove: Vec::new(),
            startup_input: None,
            startup_argument: None,
            auto_mode_presses: 0,
            relaunched: false,
            startup_turn: None,
            title_source: None,
            tmux_input: None,
            titles_of: None,
            submit: true,
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            binding: LaunchBinding::Unknown,
            launch_resumed: false,
            memory_limit: None,
            launch_prefix: Vec::new(),
        }
    }

    pub fn literal(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            literal_argv: true,
            submit: false,
            allow_shell_fallback: false,
            ..Self::program(program, args)
        }
    }

    fn program_for_spawn(&self) -> Result<String> {
        if self.literal_argv {
            validate_literal_program(&self.program)?;
            Ok(self.program.clone())
        } else {
            Ok(resolve_program_for_spawn(&self.program))
        }
    }

    fn classify_launch_work(&self, resolved_program: &str) -> LaunchWork {
        // A packaged launcher may resolve to an executable with a different
        // name. Status still belongs to the logical agent the pane launched.
        let logical_program = self.status_program.as_deref().unwrap_or(&self.program);
        if muxel_core::is_known_agent_program(Some(logical_program)) {
            return LaunchWork::Agent;
        }
        if self.tmux_input.is_some() {
            return LaunchWork::Client;
        }
        match LaunchWork::for_command(Some(resolved_program), &self.args) {
            LaunchWork::Shell if self.default_shell => LaunchWork::DefaultShell,
            work => work,
        }
    }

    /// Set the working/blocked status markers.
    pub fn with_markers(mut self, working: Vec<String>, blocked: Vec<String>) -> Self {
        self.working_markers = working;
        self.blocked_markers = blocked;
        self
    }

    pub fn with_status_program(mut self, program: Option<String>) -> Self {
        self.status_program = program;
        self
    }

    pub fn with_paste_shell(mut self, shell: PasteShell) -> Self {
        self.paste_shell = shell;
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_remote_cwd(mut self, path: impl Into<String>, os: muxel_core::RemoteOs) -> Self {
        let path = path.into();
        if !path.is_empty() {
            self.remote_cwd = Some(RemoteCwd { path, os });
        }
        self
    }

    pub fn with_remote_file_probe(mut self, probe: RemoteFileProbe) -> Self {
        self.remote_file_probe = Some(probe);
        self
    }

    fn materialize_startup_argument(
        &mut self,
        _resolved_program: &str,
        builder: &mut CommandBuilder,
    ) -> Result<bool> {
        let (Some(task), Some(owner)) = (self.startup_argument.take(), &self.startup_turn) else {
            return Ok(false);
        };
        #[cfg(windows)]
        if is_windows_batch_program(_resolved_program) {
            owner.fail(muxel_core::control::StartupFailure::UnsupportedProvider);
            return Ok(false);
        }
        let argv = builder.get_argv_mut();
        let (position, arguments) = if self.runs_codex() {
            // After `--`, a task that starts with a dash or names a
            // subcommand is still Codex's prompt.
            (argv.len(), vec!["--".into(), task.into()])
        } else {
            // The native program's original args are the suffix, even when a
            // launch prefix added a separate delimiter before that program.
            let first_arg = argv.len() - self.args.len();
            let position = argv[first_arg..]
                .iter()
                .position(|arg| arg == "--")
                .map_or(argv.len(), |position| first_arg + position);
            (
                position,
                vec![format!("--prompt-interactive={task}").into()],
            )
        };
        if !owner.argument_admitted() {
            return Err(StartupLaunchCancelled.into());
        }
        argv.splice(position..position, arguments);
        Ok(true)
    }

    fn runs_codex(&self) -> bool {
        muxel_core::is_codex_program(self.status_program.as_deref().unwrap_or(&self.program))
    }

    /// Codex takes a task typed as well as launched with, so one that this
    /// launch can't carry in its command line is typed. So is one with a control
    /// character, which the typing checks for.
    pub(crate) fn type_task_unfit_for_argv(&mut self) {
        let Some(task) = self
            .startup_argument
            .as_deref()
            .filter(|_| self.runs_codex())
        else {
            return;
        };
        let unfit = |ch: char| ch.is_control() && !matches!(ch, '\t' | '\n');
        if task.contains(unfit) || !self.command_line_carries(task) {
            self.startup_input = self.startup_argument.take();
        }
    }

    /// A batch file has its arguments parsed again by cmd.exe.
    #[cfg(windows)]
    fn command_line_carries(&self, task: &str) -> bool {
        let Ok(program) = self.program_for_spawn() else {
            return false;
        };
        let units = command_line_units(
            std::iter::once(program.as_str())
                .chain(self.args.iter().map(String::as_str))
                .chain([task]),
        );
        // A program not found here is looked up again as it spawns, and may turn
        // out to be a batch file.
        let path = std::path::Path::new(&program);
        let found = path.components().count() > 1 && path.is_file();
        found && !is_windows_batch_program(&program) && units <= MAX_COMMAND_UNITS
    }

    /// Linux refuses a single argument of 128 KiB, counting its NUL.
    #[cfg(not(windows))]
    fn command_line_carries(&self, task: &str) -> bool {
        task.len() < 128 * 1024
    }

    /// The PTY error can contain the entire command line, which can hold a task
    /// or a system prompt. On Windows the system's own reason follows it.
    fn spawn_command_error(
        error: anyhow::Error,
        program: &str,
        task_in_argv: bool,
    ) -> anyhow::Error {
        let shown = error.to_string();
        let quotes_command_line = shown.starts_with("CreateProcessW `");
        let reason = quotes_command_line
            .then(|| shown.rsplit_once("` failed: "))
            .flatten()
            .map_or(String::new(), |(_, reason)| format!(": {reason}"));
        if task_in_argv {
            anyhow::anyhow!("could not spawn the agent with its initial task{reason}")
        } else if quotes_command_line {
            anyhow::anyhow!("could not spawn `{program}`{reason}")
        } else if shown.starts_with("invalid encoding for command line argument") {
            anyhow::anyhow!("could not spawn `{program}`: an argument contains NUL")
        } else {
            error.context("spawn command")
        }
    }

    pub fn with_startup_input(mut self, input: impl Into<String>) -> Self {
        self.startup_input = Some(input.into());
        self
    }

    pub fn with_auto_mode(mut self, presses: u8) -> Self {
        self.auto_mode_presses = presses;
        self
    }

    pub fn with_submit(mut self, submit: bool) -> Self {
        self.submit = submit;
        self
    }

    pub fn with_startup_delay(mut self, ms: u32) -> Self {
        self.startup_delay_ms = ms;
        self
    }

    pub fn with_binding(mut self, binding: LaunchBinding) -> Self {
        self.binding = binding;
        self
    }

    pub fn with_launch_resumed(mut self, resumed: bool) -> Self {
        self.launch_resumed = resumed;
        self
    }

    pub fn with_title_source(mut self, source: TitleSource) -> Self {
        self.title_source = Some(source);
        self
    }

    pub fn with_tmux_input(mut self, route: crate::TmuxInputRoute) -> Self {
        self.tmux_input = Some(route);
        self
    }

    pub fn with_titles_of(mut self, session: Option<String>) -> Self {
        self.titles_of = session;
        self
    }

    pub fn with_memory_limit(mut self, bytes: Option<u64>) -> Self {
        self.memory_limit = bytes;
        self
    }

    /// See [`Self::launch_prefix`]. Empty runs the program directly.
    pub fn with_launch_prefix(mut self, prefix: Vec<String>) -> Self {
        self.launch_prefix = prefix;
        self
    }
}

/// The fewest columns a terminal gets, however narrow its pane: a wide character
/// takes two. With one, the emulator would rewrap it forever, a new row each time.
const MIN_COLS: u16 = alacritty_terminal::term::MIN_COLUMNS as u16;

/// The most columns and rows a viewer can ask for.
const MAX_HELD: (u16, u16) = (1000, 500);

/// How long the requested size must hold steady before we actually resize. A
/// pane close / divider drag produces a burst of size changes; coalescing them
/// into one resize avoids repeated SIGWINCHes that make TUIs redraw (and can
/// leave duplicated static output, e.g. a reprinted banner).
const RESIZE_SETTLE: Duration = Duration::from_millis(60);

/// How long Windows' console holds back a new size at most. It first asks where
/// the cursor is, and tells the program nothing until it has the answer.
const RESIZE_QUESTION: Duration = Duration::from_millis(500);

/// Sentinel for `mouse_pressed_button` meaning "no button press is outstanding".
const NO_MOUSE_PRESS: u8 = u8::MAX;

/// Xterm button code for motion without an encodable button.
pub(crate) const NO_BUTTON_CODE: u8 = 3;

/// `Write` adapter that queues bytes to the dedicated PTY writer thread.
/// `write` never blocks (unbounded channel); byte order is preserved. Errors
/// once input closes or the worker exits, mirroring a broken pipe. Profiling
/// timestamps are omitted entirely when the profiler is off.
struct QueuedWrite {
    bytes: Vec<u8>,
    queued_at: Option<Instant>,
    /// Protocol query replies have no actor epoch and keep flowing while held.
    actor: Option<ActorWrite>,
}

impl QueuedWrite {
    fn admitted(&self, gate: &InputGate) -> bool {
        self.actor
            .as_ref()
            .is_none_or(|write| gate.current(write.epoch))
    }

    fn accounted_for(&mut self) {
        if let Some(write) = &mut self.actor {
            write.accounted = true;
        }
    }
}

/// Distinguishes a normally exited PTY from one that lost actor input.
#[derive(Default)]
struct ActorWrites {
    outstanding: AtomicUsize,
    lost: AtomicUsize,
}

impl ActorWrites {
    fn begin(self: &Arc<Self>, epoch: u64) -> ActorWrite {
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        ActorWrite {
            writes: self.clone(),
            epoch,
            accounted: false,
        }
    }

    fn loss_generation(&self) -> usize {
        self.lost.load(Ordering::Acquire)
    }

    fn accounted_for_since(&self, generation: usize) -> bool {
        self.outstanding.load(Ordering::Acquire) == 0 && self.loss_generation() == generation
    }
}

struct ActorWrite {
    writes: Arc<ActorWrites>,
    epoch: u64,
    accounted: bool,
}

impl Drop for ActorWrite {
    fn drop(&mut self) {
        if !self.accounted {
            self.writes.lost.fetch_add(1, Ordering::AcqRel);
        }
        self.writes.outstanding.fetch_sub(1, Ordering::AcqRel);
    }
}

enum PtyInput {
    Write(QueuedWrite),
    Fence(async_channel::Sender<()>),
    Stop,
}

fn fence_pty(
    writer: &SharedWriter,
    gate: &InputGate,
    queue: &std::sync::mpsc::Sender<PtyInput>,
    actor_writes: &ActorWrites,
) -> (async_channel::Receiver<()>, usize) {
    let (done, acked) = async_channel::bounded(1);
    // Actor writes check admission and queue under this same lock.
    let _writer = writer.lock();
    let loss_at_hold = actor_writes.loss_generation();
    gate.hold_departure();
    let _ = queue.send(PtyInput::Fence(done));
    (acked, loss_at_hold)
}

/// Acknowledges the input queued on both routes before a departure hold.
/// Dropping this waiter leaves the hold in effect until explicitly released.
pub struct InputFence {
    pty: async_channel::Receiver<()>,
    input_closed: Arc<AtomicBool>,
    actor_writes: Arc<ActorWrites>,
    loss_at_hold: usize,
    tmux: Option<async_channel::Receiver<std::io::Result<()>>>,
}

impl InputFence {
    /// Wait for both writers. A child that already exited can still have a
    /// tmux route that needs to drain. Only actor input outstanding or lost
    /// during this hold makes a closed PTY fail its fence.
    pub async fn acked(self) -> std::io::Result<()> {
        let pty = self.pty.recv().await.or_else(|_| {
            if self.input_closed.load(Ordering::Acquire)
                && self.actor_writes.accounted_for_since(self.loss_at_hold)
            {
                return Ok(());
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the terminal's PTY writer stopped before acknowledging its queued input",
            ))
        });
        let tmux = match self.tmux {
            Some(acked) => acked.recv().await.unwrap_or_else(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "the terminal's tmux input worker stopped before acknowledging its queued input",
                ))
            }),
            None => Ok(()),
        };
        pty.and(tmux)
    }
}

#[cfg(test)]
mod input_hold_queue_tests {
    use super::{
        ActorWrites, ChannelWriter, InputGate, PtyInput, SharedWriter, fence_pty, write_queued,
    };
    use parking_lot::Mutex;
    use std::io::{self, Write};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn queued_ctl_writes_die_with_the_close_even_after_undo() {
        let gate = Arc::new(InputGate::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let mut actor = ChannelWriter {
            tx: tx.clone(),
            profile: false,
            closed: Arc::new(AtomicBool::new(false)),
            actor: Some((gate.clone(), Arc::default())),
        };
        let mut protocol = ChannelWriter {
            tx,
            profile: false,
            closed: actor.closed.clone(),
            actor: None,
        };
        actor.write_all(b"queued keys").unwrap();
        actor.write_all(b"\r").unwrap();
        gate.hold();
        assert!(actor.write_all(b"held").is_err());
        protocol.write_all(b"\x1b[0n").unwrap();
        gate.resume();
        actor.write_all(b"new input").unwrap();
        let accepted: Vec<_> = rx
            .try_iter()
            .filter_map(|input| match input {
                PtyInput::Write(write) => Some(write),
                _ => None,
            })
            .filter(|write| write.admitted(&gate))
            .map(|write| write.bytes)
            .collect();
        assert_eq!(accepted, [b"\x1b[0n".to_vec(), b"new input".to_vec()]);
    }

    #[test]
    fn a_pty_fence_drains_prior_actor_input_and_allows_protocol_replies() {
        struct PacedPipe {
            written: mpsc::Sender<Vec<u8>>,
            permit: mpsc::Receiver<()>,
        }
        impl Write for PacedPipe {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.written.send(bytes.to_vec()).unwrap();
                self.permit.recv().map_err(|_| io::ErrorKind::BrokenPipe)?;
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let gate = Arc::new(InputGate::default());
        let closed = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let writes = Arc::new(ActorWrites::default());
        let actor: SharedWriter = Arc::new(Mutex::new(Box::new(ChannelWriter {
            tx: tx.clone(),
            profile: false,
            closed: closed.clone(),
            actor: Some((gate.clone(), writes.clone())),
        })));
        let mut protocol = ChannelWriter {
            tx: tx.clone(),
            profile: false,
            closed: closed.clone(),
            actor: None,
        };
        let (written, seen) = mpsc::channel();
        let (permit, allowed) = mpsc::channel();
        let worker_gate = gate.clone();
        let worker = std::thread::spawn(move || {
            let pipe = PacedPipe {
                written,
                permit: allowed,
            };
            write_queued(pipe, rx, &worker_gate, &closed, None);
        });
        let wait_for_write = |bytes: &[u8]| {
            assert_eq!(seen.recv_timeout(Duration::from_secs(5)).unwrap(), bytes);
        };

        actor.lock().write_all(b"queued").unwrap();
        let (abandoned, _) = fence_pty(&actor, &gate, &tx, &writes);
        wait_for_write(b"queued");
        assert_eq!(
            abandoned.try_recv(),
            Err(async_channel::TryRecvError::Empty)
        );
        assert_eq!(
            actor.lock().write_all(b"blocked").unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
        );
        protocol.write_all(b"\x1b[0n").unwrap();

        drop(abandoned);
        gate.release_departure();
        actor.lock().write_all(b"next attempt").unwrap();
        let (retry, _) = fence_pty(&actor, &gate, &tx, &writes);
        permit.send(()).unwrap();
        wait_for_write(b"\x1b[0n");
        permit.send(()).unwrap();
        wait_for_write(b"next attempt");
        assert_eq!(retry.try_recv(), Err(async_channel::TryRecvError::Empty));
        permit.send(()).unwrap();
        assert!(tx.send(PtyInput::Stop).is_ok());
        worker.join().unwrap();
        assert_eq!(retry.try_recv(), Ok(()));
    }

    #[test]
    fn a_pty_writer_that_fails_before_the_fence_cannot_acknowledge_it() {
        struct FailsFlush;
        impl Write for FailsFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let gate = Arc::new(InputGate::default());
        let closed = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let writes = Arc::<ActorWrites>::default();
        let actor: SharedWriter = Arc::new(Mutex::new(Box::new(ChannelWriter {
            tx: tx.clone(),
            profile: false,
            closed: closed.clone(),
            actor: Some((gate.clone(), writes.clone())),
        })));
        actor.lock().write_all(b"queued").unwrap();
        let (fenced, loss_at_hold) = fence_pty(&actor, &gate, &tx, &writes);
        assert!(tx.send(PtyInput::Stop).is_ok());
        write_queued(FailsFlush, rx, &gate, &closed, None);
        assert_eq!(fenced.try_recv(), Err(async_channel::TryRecvError::Closed));
        assert!(
            !writes.accounted_for_since(loss_at_hold),
            "the failed actor write stays unaccounted"
        );
    }
}

fn queue_delay_excluding_profiler(
    queued_at: Instant,
    dequeued_at: Instant,
    profiler_interval: Option<(Instant, Instant)>,
) -> Duration {
    let raw = dequeued_at.saturating_duration_since(queued_at);
    let Some((profile_started, profile_finished)) = profiler_interval else {
        return raw;
    };
    let overlap_started = queued_at.max(profile_started);
    let overlap_finished = dequeued_at.min(profile_finished);
    raw.saturating_sub(overlap_finished.saturating_duration_since(overlap_started))
}

fn write_queued(
    mut pipe: impl Write,
    input: std::sync::mpsc::Receiver<PtyInput>,
    gate: &InputGate,
    closed: &AtomicBool,
    profile_writes: Option<Uuid>,
) {
    let mut prior_profiler_interval = None;
    while let Ok(input) = input.recv() {
        if closed.load(Ordering::Acquire) {
            break;
        }
        let mut write = match input {
            PtyInput::Write(write) => write,
            PtyInput::Fence(done) => {
                let _ = done.try_send(());
                continue;
            }
            PtyInput::Stop => break,
        };
        let queue_delay = write.queued_at.map(|queued_at| {
            queue_delay_excluding_profiler(queued_at, Instant::now(), prior_profiler_interval)
        });
        let write_started = write.queued_at.map(|_| Instant::now());
        if !write.admitted(gate) {
            // A close or Undo intentionally invalidated this actor epoch.
            write.accounted_for();
            continue;
        }
        let result = pipe.write_all(&write.bytes).and_then(|_| pipe.flush());
        if let (Some(instance_id), Some(queue_delay), Some(write_started)) =
            (profile_writes, queue_delay, write_started)
        {
            let profile_started = Instant::now();
            crate::profile::pty_write(
                instance_id,
                write.bytes.len(),
                queue_delay,
                write_started.elapsed(),
            );
            prior_profiler_interval = Some((profile_started, Instant::now()));
        }
        if result.is_err() {
            // Dropping the receiver also drops unanswered fences. The caller
            // cannot tell how much of a failed write reached the child.
            break;
        }
        write.accounted_for();
    }
}

struct ChannelWriter {
    tx: std::sync::mpsc::Sender<PtyInput>,
    profile: bool,
    closed: Arc<AtomicBool>,
    actor: Option<(Arc<InputGate>, Arc<ActorWrites>)>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.closed.load(Ordering::Acquire) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pty child exited",
            ));
        }
        let actor = if let Some((gate, writes)) = &self.actor {
            let epoch = gate.epoch();
            if !gate.accepts(epoch) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "terminal input is held",
                ));
            }
            Some(writes.begin(epoch))
        } else {
            None
        };
        let write = QueuedWrite {
            bytes: buf.to_vec(),
            queued_at: self.profile.then(Instant::now),
            actor,
        };
        if let Err(std::sync::mpsc::SendError(PtyInput::Write(mut write))) =
            self.tx.send(PtyInput::Write(write))
        {
            // A write the queue refused was never admitted.
            write.accounted_for();
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pty writer gone",
            ));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Closing ConPTY must happen off the UI thread while its reader is draining.
/// Taking ownership under the lock, then dropping outside it, also prevents
/// a resize from waiting on ClosePseudoConsole's output flush.
struct SessionMaster {
    inner: Mutex<Option<Box<dyn MasterPty + Send>>>,
}

impl SessionMaster {
    #[cfg(windows)]
    fn close(&self) {
        let master = self.inner.lock().take();
        drop(master);
    }
}

#[cfg(not(windows))]
type SessionChild = Box<dyn portable_pty::Child + Send + Sync>;

#[cfg(windows)]
struct SessionChild {
    exit: std::sync::mpsc::Receiver<std::io::Result<portable_pty::ExitStatus>>,
    killer: SharedChildKiller,
}

#[cfg(windows)]
impl SessionChild {
    fn kill(&mut self) -> std::io::Result<()> {
        self.killer.lock().kill()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        match self.exit.try_recv() {
            Ok(result) => result.map(Some),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(std::io::Error::other(
                "PTY child monitor ended without an exit status",
            )),
        }
    }
}

/// Debounce state for resizing: the last-applied size, the size currently being
/// requested, and when that request first appeared.
struct ResizeState {
    applied: (u16, u16),
    target: (u16, u16),
    since: Instant,
    applied_at: Option<Instant>,
    /// What the applied size cuts off the alternate screen.
    cut: Option<CutScreen>,
}

/// The part of `whole`, the screen's rows and columns, that `area` covers. muxel's screen is
/// smaller for a moment while it shrinks.
fn cut(area: PaneArea, (rows, cols): (Range<usize>, Range<usize>)) -> (Range<usize>, Range<usize>) {
    let within =
        |start: usize, len: usize, end: usize| start.min(end)..start.saturating_add(len).min(end);
    (
        within(area.top, area.height, rows.end),
        within(area.left, area.width, cols.end),
    )
}

fn last_rows_text(grid: &Grid<Cell>, max_lines: usize) -> String {
    let screen = grid.screen_lines() as i32;
    let first = (screen - max_lines as i32).max(-(grid.history_size() as i32));
    rows_text(grid, first..screen, 0..grid.columns())
}

fn rows_text(grid: &Grid<Cell>, lines: Range<i32>, cols: Range<usize>) -> String {
    use alacritty_terminal::index::{Column, Line};
    let mut out = String::new();
    for line in lines {
        let row = &grid[Line(line)];
        let mut text = String::with_capacity(cols.len());
        for col in cols.clone() {
            let cell = &row[Column(col)];
            // The second half of a wide glyph is a placeholder, not a space.
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            text.push(cell.c);
            if let Some(combining) = cell.zerowidth() {
                text.extend(combining);
            }
        }
        let wrapped = !cols.is_empty()
            && cols.end == grid.columns()
            && row[Column(cols.end - 1)].flags.contains(Flags::WRAPLINE);
        if wrapped {
            out.push_str(&text);
        } else {
            out.push_str(text.trim_end());
            out.push('\n');
        }
    }
    out
}

fn draft_after_input(previous: bool, submission_pending: bool, has_bytes: bool) -> bool {
    if !has_bytes {
        previous
    } else {
        !submission_pending
    }
}

/// The input word (see `TerminalSession::input_state`) after one non-empty
/// write. The revision always advances. Typed input latches the draft, or
/// clears it when it carries a submission (`Some(true)`); a mouse or wheel
/// report (`None`) is input but not text, so the draft stays as it was.
fn next_input_state(state: u64, submitted: Option<bool>) -> u64 {
    let revision = (state >> 1).wrapping_add(1) & (u64::MAX >> 1);
    let previous_draft = state & 1 != 0;
    let draft = submitted.map_or(previous_draft, |submitted| {
        draft_after_input(previous_draft, submitted, true)
    });
    (revision << 1) | u64::from(draft)
}

/// Classification of keyboard input while startup automation is pending.
pub(crate) enum StartupKey {
    /// Enter (confirms the current option on a card).
    Answer,
    /// Single ASCII digit choosing a numbered option on a card.
    Digit(u8),
    /// `y` / `Y` approving a `y/n` card.
    Yes,
    /// Card navigation (arrows, Tab/Shift+Tab, Home/End, PageUp/PageDown, Space).
    Navigate,
    /// Any other key (typed text, Esc/Ctrl+C cancel, Ctrl+R, Backspace, paste):
    /// takes over the keyboard from startup.
    Text,
}

impl StartupKey {
    fn from_bytes(bytes: &[u8]) -> Self {
        match bytes {
            b"\r" => Self::Answer,
            [digit] if digit.is_ascii_digit() => Self::Digit(*digit),
            b"y" | b"Y" => Self::Yes,
            b"\t" | b" " | b"\x1b[A" | b"\x1b[B" | b"\x1b[C" | b"\x1b[D" | b"\x1bOA"
            | b"\x1bOB" | b"\x1bOC" | b"\x1bOD" | b"\x1b[Z" | b"\x1b[H" | b"\x1b[F" | b"\x1bOH"
            | b"\x1bOF" | b"\x1b[1~" | b"\x1b[4~" | b"\x1b[5~" | b"\x1b[6~" => Self::Navigate,
            _ => Self::Text,
        }
    }
}

/// See [`crate::send_check::SinceEnter`].
#[derive(Clone, Copy, Default)]
struct InputSinceEnter {
    /// Input revision at the last key or paste. Pointer reports leave it alone.
    key_rev: u64,
    typed: Option<Instant>,
    pasted: Option<Instant>,
    /// See [`TerminalSession::unsent_text`].
    text: bool,
}

/// Whether keys written to a program put text in its input box, as characters and pastes
/// do. Tab, the arrows and shortcuts don't.
fn puts_in_text(data: &[u8]) -> bool {
    data.starts_with(b"\x1b[200~")
        || data
            .first()
            .is_some_and(|byte| *byte >= b' ' && *byte != 0x7f)
}

/// A clickable link the pointer is ctrl-hovering: a span of columns on one
/// buffer line (negative = history, so the underline scrolls with the content)
/// plus the URI a click would open.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HoveredLink {
    /// Buffer line (alacritty `Line` coordinate; negative = scrollback).
    pub line: i32,
    /// Column span `[start, end)` on that line.
    pub start: usize,
    pub end: usize,
    /// What a click opens: an `http(s)://` URL or a `file://` URI.
    pub url: String,
    /// Visible text of the link in the terminal (unwrapped across lines).
    pub text: String,
}

/// Last known pointer position inside the terminal grid (for re-hit-testing when
/// Ctrl/Cmd is pressed without a mouse move).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PointerHit {
    /// Position relative to the terminal origin, in pixels.
    pub local_x: f32,
    pub local_y: f32,
    pub cell_width: f32,
    pub line_height: f32,
    pub cols: u16,
    pub rows: u16,
}

/// Read times for controls whose VTE callback can arrive in a later PTY read.
/// This only finds boundaries; VTE still decides whether bytes form an event.
#[derive(Default)]
struct OutputReadClock {
    osc_since: Option<SystemTime>,
    escape_at: Option<SystemTime>,
    sync_since: Option<SystemTime>,
    next_sync_since: Option<SystemTime>,
    sync_prefix_len: usize,
    sync_prefix_at: Option<SystemTime>,
}

enum OutputBoundary {
    Plain,
    ExecutedControl,
    SyncStart(SystemTime),
    SyncEnd,
}

impl OutputReadClock {
    fn unbuffered_at(&self, read_at: SystemTime) -> SystemTime {
        [self.osc_since, self.escape_at]
            .into_iter()
            .flatten()
            .fold(read_at, SystemTime::min)
    }

    fn effective_at(&self, read_at: SystemTime) -> SystemTime {
        let unbuffered = self.unbuffered_at(read_at);
        self.sync_since.map_or(unbuffered, |at| at.min(unbuffered))
    }

    fn executed_control_at(&self, read_at: SystemTime) -> SystemTime {
        self.sync_since.map_or(read_at, |at| at.min(read_at))
    }

    /// Split after an OSC ends, an Escape-state C0 executes, or DEC 2026
    /// changes frames so the next event in the same read gets its own origin.
    fn scan(&mut self, byte: u8, read_at: SystemTime) -> Option<OutputBoundary> {
        let mut boundary = None;
        if self.osc_since.is_some() {
            match byte {
                0x07 | 0x18 | 0x1a => {
                    self.osc_since = None;
                    boundary = Some(OutputBoundary::Plain);
                }
                0x1b => {
                    self.osc_since = None;
                    self.escape_at = Some(read_at);
                    boundary = Some(OutputBoundary::Plain);
                }
                _ => {}
            }
        } else if let Some(escape_at) = self.escape_at {
            // vte 0.15's Escape state: these C0 bytes execute without leaving
            // it; ESC, DEL, and high bytes are ignored; CAN/SUB abort it.
            match byte {
                b']' => {
                    self.escape_at = None;
                    self.osc_since = Some(escape_at);
                }
                0x18 | 0x1a => {
                    self.escape_at = None;
                    boundary = Some(OutputBoundary::ExecutedControl);
                }
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => {
                    boundary = Some(OutputBoundary::ExecutedControl);
                }
                0x1b | 0x7f..=0xff => {}
                _ => {
                    self.escape_at = None;
                    boundary = Some(OutputBoundary::Plain);
                }
            }
        } else if byte == 0x1b {
            self.escape_at = Some(read_at);
        }

        const PREFIX: &[u8] = b"\x1b[?2026";
        if self.sync_prefix_len == 0 {
            if byte == 0x1b {
                self.sync_prefix_len = 1;
                self.sync_prefix_at = Some(read_at);
            }
        } else if self.sync_prefix_len < PREFIX.len() && byte == PREFIX[self.sync_prefix_len] {
            self.sync_prefix_len += 1;
        } else if self.sync_prefix_len == PREFIX.len() && matches!(byte, b'h' | b'l') {
            let started = self.sync_prefix_at.take().unwrap_or(read_at);
            self.sync_prefix_len = 0;
            boundary = Some(if byte == b'h' {
                OutputBoundary::SyncStart(started)
            } else {
                OutputBoundary::SyncEnd
            });
        } else {
            self.sync_prefix_len = usize::from(byte == 0x1b);
            self.sync_prefix_at = (byte == 0x1b).then_some(read_at);
        }
        boundary
    }

    fn after_segment(
        &mut self,
        boundary: Option<OutputBoundary>,
        active: bool,
        read_at: SystemTime,
    ) {
        match boundary {
            Some(OutputBoundary::SyncStart(started)) if active => {
                if self.sync_since.is_some() {
                    self.next_sync_since.get_or_insert(started);
                } else {
                    self.sync_since = Some(started);
                }
            }
            Some(OutputBoundary::SyncEnd) if active => {
                if let Some(started) = self.next_sync_since.take() {
                    self.sync_since = Some(started);
                }
            }
            _ => {}
        }
        if !active {
            self.sync_since = None;
            self.next_sync_since = None;
        } else if self.sync_since.is_none() {
            // VTE can also end a frame at its buffer limit.
            self.sync_since = Some(read_at);
        }
    }
}

pub struct TerminalSession {
    pub id: Uuid,
    launched_at: SystemTime,
    /// The same moment, before its program was started, for how long ago that is.
    launched: Instant,
    launch_resumed: bool,
    launch_work: LaunchWork,
    term: Arc<Mutex<Term<MuxelListener>>>,
    processor: Mutex<Processor>,
    prompt_end: Mutex<PromptEnd>,
    program_status_observer: Mutex<Observer>,
    program_status_generation: AtomicU64,
    /// Lets the throughput benchmark compare the drain with and without the
    /// OSC 7501 observer on one session.
    #[cfg(test)]
    observe_program_status_for_bench: AtomicBool,
    read_clock: Mutex<OutputReadClock>,
    writer: SharedWriter,
    /// The same queue for what nobody typed: a hold on input doesn't stop it.
    reply_writer: SharedWriter,
    output_queue: Arc<OutputQueueState>,
    // `MasterPty` is Send but not Sync. Access is rare (settled resize and a
    // Unix foreground-process query), so a mutex lets a fully spawned session
    // move from the launch worker to the UI thread without weakening safety.
    master: Arc<SessionMaster>,
    /// On Windows a separate waiter observes process exit and closes ConPTY;
    /// on Unix the reader harvests the child status after EOF.
    killer: SharedChildKiller,
    input_closed: Arc<AtomicBool>,
    actor_writes: Arc<ActorWrites>,
    input_gate: Arc<InputGate>,
    shell_prompt: Arc<ShellPrompt>,
    input_stop: std::sync::mpsc::Sender<PtyInput>,
    /// The PTY child's pid (the shell/agent), captured at spawn. Compared against
    /// the terminal's foreground process group to tell whether the child is idle
    /// at its prompt vs. running a foreground command (see `is_idle_foreground`).
    /// Only read on Unix (`tcgetpgrp`); kept on all platforms for spawn symmetry.
    #[cfg_attr(not(unix), allow(dead_code))]
    child_pid: Option<u32>,
    #[cfg(windows)]
    child_started: Option<u64>,
    #[cfg(windows)]
    selected_git_image: Option<std::path::PathBuf>,
    /// `exec` can replace the shell without changing its pid or foreground group.
    #[cfg(unix)]
    child_identity: Option<crate::process_tree_unix::ProcessIdentity>,
    title: Arc<Mutex<Option<String>>>,
    evidence: Arc<Mutex<LifecycleEvidence>>,
    /// Current root OSC 7501 report from this PTY launch. Child-id records do
    /// not drive pane status; a provider binding switch clears the root.
    program_status: Arc<Mutex<ProgramStatusSnapshot>>,
    title_generation: Arc<AtomicU64>,
    title_changed_at: Arc<Mutex<Option<Instant>>>,
    session_id_hint: Arc<Mutex<Option<String>>>,
    codex_sessions: Option<std::path::PathBuf>,
    bell: Arc<AtomicBool>,
    bell_after_text: Arc<AtomicBool>,
    /// OSC-52 copies parsed from output, pending pickup by the view (which owns
    /// the gpui context a clipboard write needs).
    clipboard_store: Arc<Mutex<Vec<(ClipboardType, String)>>>,
    /// Suppresses synthetic `Event::Title`/`Event::ResetTitle` from
    /// `Term::set_options` during config updates (such as default cursor shape).
    suppress_title_events: Arc<AtomicBool>,
    /// Currently configured default cursor shape pushed into `TermConfig`.
    default_cursor_shape: Mutex<alacritty_terminal::vte::ansi::CursorShape>,
    /// Active IME composition (preedit) text, held locally until committed or cancelled.
    ime_preedit: Mutex<Option<ImePreedit>>,
    /// The palette color queries are answered from (see `replies`); kept
    /// current with the app theme via [`Self::set_palette`].
    palette: Arc<Mutex<TerminalPalette>>,
    /// True while a left-drag text selection started in this terminal.
    selecting: AtomicBool,
    /// The mouse button (0/1/2) whose *press* we last forwarded to a mouse-
    /// reporting app, or `NO_MOUSE_PRESS` for none. Lets the release always be
    /// sent (even if the pointer left the pane or Shift is now held) so the app
    /// isn't stranded with a phantom held button.
    mouse_pressed_button: AtomicU8,
    /// Sub-line scroll-wheel remainder, carried across wheel events.
    scroll_accum: Mutex<f32>,
    /// While dragging the scrollbar thumb: the grab offset within the thumb.
    scrollbar_drag: Mutex<Option<f32>>,
    /// Resize debounce state (skips redundant resizes + coalesces bursts).
    resize: Mutex<ResizeState>,
    /// Whoever else shows this terminal; see [`crate::viewers`].
    viewers: Viewers,
    /// Holds a signal once its output shouldn't wait; see [`Self::read_now`].
    read_signal: (async_channel::Sender<()>, async_channel::Receiver<()>),
    /// What the reader thread reports for `CSI 18 t`; see [`GridSize`].
    grid_size: Arc<GridSize>,
    /// A resize away and back still invalidates a controller's input-frame proof.
    resize_revision: AtomicU64,
    /// Active search needle (lowercased not required — matching is ASCII-insensitive).
    /// Empty = no search; the element highlights matches of this each paint.
    search: Mutex<Vec<char>>,
    /// Remote handling for file/image uploads. See [`crate::LocalPaste`].
    local_paste: Mutex<Option<crate::LocalPasteHandler>>,
    path_paste_error: Mutex<Option<crate::PathPasteErrorHandler>>,
    text_paste_error: Mutex<Option<crate::TextPasteErrorHandler>>,
    paste_shell: PasteShell,
    pub(crate) control_paste: crate::control_paste::ControlPaste,
    /// The local working directory the child was spawned in — the base for
    /// resolving relative file paths on ctrl+click. Remote panes run `ssh`
    /// locally with no cwd set and resolve remote paths via `remote_cwd`.
    cwd: Option<std::path::PathBuf>,
    /// For remote SSH panes: the working directory and OS on the remote host.
    remote_cwd: Option<RemoteCwd>,
    /// Background probe for verifying candidate remote file paths over SSH.
    remote_file_probe: Option<RemoteFileProbe>,
    /// Cached remote file-existence probe results and hover refresh state.
    remote_probes: Arc<Mutex<RemoteProbeCache>>,
    /// The repository of `cwd` on a known code host, read on first use: what
    /// `#12` links to.
    issue_repo: std::sync::OnceLock<crate::git_remote::IssueRepoLookup>,
    /// Whether `Ctrl`/`Cmd` link-hover is currently active over this terminal
    /// (used so a pending background issue-repo lookup only refreshes the hover
    /// underline if the pointer is still holding the modifier over the grid).
    hover_modifiers_active: AtomicBool,
    /// Ensures at most one foreground waiter is spawned to refresh hover when
    /// the session's background issue-repo lookup finishes.
    issue_hover_wait_spawned: AtomicBool,
    /// The link span under a ctrl+hover, if any; the element paints an underline
    /// over it and shows a pointing-hand cursor (mirrors the `search` pattern).
    hovered_link: Mutex<Option<HoveredLink>>,
    /// Latest pointer position over this terminal (for Ctrl-down re-hit-test).
    pointer_hit: Mutex<Option<PointerHit>>,
    /// Set when a right-click immediately copied an active selection, so the
    /// wrapping context menu stays closed on that click, and the program isn't told of it.
    right_click_copied: AtomicBool,
    /// When output was last processed (for idle/status detection). A batch
    /// that only repainted a status bar (`redraws_only_a_status_bar`) doesn't
    /// count.
    last_output: Mutex<Instant>,
    /// Whether the child has produced any output yet (vs. still starting up).
    output_seen: AtomicBool,
    /// Whether the view holds a batch back before parsing it.
    output_held: AtomicBool,
    /// Why startup automation gave its task up, until the app reports it.
    pub(crate) task_not_started: Mutex<Option<crate::startup::TaskNotStarted>>,
    /// Whether this terminal currently has keyboard focus (UI thread + drain).
    focused: AtomicBool,
    /// Set once Muxel deliberately submits a turn with Enter, for this whole
    /// launch. Startup title activity alone is not evidence that a turn
    /// completed. The runtime reducer uses the submission recorded in
    /// `evidence` instead, which counts only within its provider binding.
    turn_submitted: AtomicBool,
    /// When the user last sent this terminal input themselves (see
    /// [`Self::mark_user_input`]), as opposed to text muxel typed on its own.
    last_user_input: Mutex<Option<Instant>>,
    /// Somebody at a viewer has turned the wheel back, and typed nothing since.
    viewer_scrolled: AtomicBool,
    submission_pending: AtomicBool,
    /// The input revision and a conservative draft bit in one atomic word, so
    /// a reader never sees one write's revision paired with another write's
    /// draft bit. The low bit is the draft flag; the remaining bits are the
    /// revision, advanced for each input write (see [`Self::input_snapshot`]).
    input_state: AtomicU64,
    /// Revision of local input attempts that withhold a control send's first Enter.
    prompt_input_rev: AtomicU64,
    /// Input since the last Enter, for ctl's check before a send.
    since_enter: Mutex<InputSinceEnter>,
    /// Coalesced wakeup for the view's runtime reducer. Capacity one makes a
    /// burst of keys/resizes one reconciliation request instead of an event log.
    runtime_trigger: async_channel::Sender<()>,
    runtime_events: async_channel::Receiver<()>,
    /// Bumped whenever pixels that depend on the grid/selection/scroll/search
    /// would change. [`crate::element`] skips the full cell walk when this matches
    /// the last painted generation (draw-list replay).
    content_gen: AtomicU64,
    /// Last built draw list for this session (main-thread only via the GPUI paint
    /// path). Invalid when [`Self::content_gen`] advances or paint metrics change.
    paint_list: Mutex<Option<PaintDrawList>>,
    /// Accumulated grid damage since the last paint (from alacritty `TermDamage`).
    pending_damage: Mutex<ContentDamage>,
    /// Deadline through which PTY output is treated as an interactive response
    /// to recent input. A TUI usually redraws rather than literally echoing the
    /// typed byte, so correlating one input with the next output batch is wrong
    /// when agent output is already queued.
    interactive_until: Mutex<Option<Instant>>,
    /// The tmux route for outside-control input, when this terminal's program
    /// is a tmux client (see [`crate::control_input`]).
    tmux_input: Option<crate::control_input::TmuxInput>,
    tmux_titles: Option<Arc<TmuxTitles>>,
    pending_startup: Arc<crate::startup::InputState>,
    pub(crate) startup_keyboard: std::sync::OnceLock<crate::view::StartupKeyboard>,
    /// The job this pane's local process tree runs in, when it has a memory
    /// limit (see [`crate::pane_job`]). Dropped after the child is killed;
    /// processes still in it keep running.
    #[cfg(windows)]
    pane_job: Option<crate::pane_job::PaneJob>,
    _reader: JoinHandle<()>,
    #[cfg(all(test, windows))]
    _monitor: JoinHandle<()>,
}

/// Viewport damage since the last paint, derived from alacritty's damage tracker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ContentDamage {
    /// Entire viewport must be rebuilt (scroll, resize, clear, alt-screen, …).
    #[default]
    Full,
    /// Only these **visual** line indices (0 = top of viewport) changed.
    Partial(Vec<i32>),
}

impl ContentDamage {
    pub(crate) fn merge(&mut self, other: ContentDamage) {
        match (&mut *self, other) {
            (ContentDamage::Full, _) => {}
            (_, ContentDamage::Full) => *self = ContentDamage::Full,
            (ContentDamage::Partial(a), ContentDamage::Partial(b)) => {
                for line in b {
                    if !a.contains(&line) {
                        a.push(line);
                    }
                }
                a.sort_unstable();
            }
        }
    }

    /// Whether a partial rebuild is worthwhile (not almost-full).
    pub(crate) fn prefer_partial_rebuild(&self, screen_lines: usize) -> Option<&[i32]> {
        match self {
            ContentDamage::Full => None,
            ContentDamage::Partial(lines)
                if !lines.is_empty() && lines.len() * 2 < screen_lines.max(1) =>
            {
                Some(lines.as_slice())
            }
            ContentDamage::Partial(_) => None,
        }
    }
}

/// Layout metrics that must match for a draw-list replay to be valid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaintMetrics {
    pub cell_w: f32,
    pub line_h: f32,
    pub font_size: f32,
    pub cols: u16,
    pub rows: u16,
    pub bg: [f32; 4],
}

/// Active IME composition (preedit) text, held locally until the IME commits
/// it via `replace_text_in_range` or cancels it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImePreedit {
    pub text: String,
    /// Caret / highlight range inside `text` in UTF-16 code units, if reported.
    pub selected_range: Option<std::ops::Range<usize>>,
}

/// One text run ready to paint. After the first full paint, [`Self::shaped`]
/// holds the gpui layout so sibling-pane replays skip `shape_line`.
#[derive(Clone, Debug)]
pub(crate) struct CachedRun {
    pub start_line: i32,
    pub start_col: i32,
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub color: [f32; 4],
    pub underline: bool,
    pub wavy: bool,
    pub strike: bool,
    /// True when this run is a single double-width cell (`Flags::WIDE_CHAR`),
    /// shaped without a 1-cell `force_width` override.
    pub wide: bool,
    /// Populated during paint (needs the window text system). Replay uses this
    /// and skips re-shaping.
    pub shaped: Option<gpui::ShapedLine>,
}

impl PaintMetrics {
    /// Whether shaped glyph layouts built under these metrics are reusable under
    /// `other`: same font geometry. Grid size / background may differ — shaping
    /// doesn't depend on them.
    pub(crate) fn same_font(&self, other: &Self) -> bool {
        self.cell_w == other.cell_w
            && self.line_h == other.line_h
            && self.font_size == other.font_size
    }
}

/// Batched background / selection / search rect.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CachedRect {
    pub line: i32,
    pub start_col: i32,
    pub num_cells: usize,
    pub color: [f32; 4],
}

/// Full-grid draw list produced by a full paint walk; reused on subsequent paints
/// while [`TerminalSession::content_gen`] is unchanged.
#[derive(Clone, Debug)]
pub(crate) struct PaintDrawList {
    pub content_gen: u64,
    pub metrics: PaintMetrics,
    pub runs: Vec<CachedRun>,
    pub bg_rects: Vec<CachedRect>,
    pub sel_rects: Vec<CachedRect>,
    pub search_rects: Vec<CachedRect>,
}

impl TerminalSession {
    pub fn launch_resumed(&self) -> bool {
        self.launch_resumed
    }

    pub fn launch_work(&self) -> LaunchWork {
        self.launch_work
    }

    pub fn launched_at(&self) -> SystemTime {
        self.launched_at
    }

    pub fn first_submission_at(&self) -> Option<SystemTime> {
        self.evidence.lock().first_submission_at()
    }

    /// Spawn a PTY running `spec` at the given initial grid size. Returns the
    /// session plus the receiver the UI drains for output/exit events.
    pub fn spawn(spec: CommandSpec, cols: u16, rows: u16) -> Result<(Arc<Self>, PtyReceiver)> {
        let (tx, rx) = output_queue(
            PTY_OUTPUT_QUEUE_BYTE_CAPACITY,
            PTY_OUTPUT_QUEUE_CHUNK_CAPACITY,
        );
        let session = Self::spawn_inner(spec, cols, rows, None, PtyChunkSender::Public(tx))?;
        Ok((session, PtyReceiver { inner: rx }))
    }

    /// Spawn with phase timings attributed to one Muxel pane.
    pub fn spawn_profiled(
        spec: CommandSpec,
        cols: u16,
        rows: u16,
        instance_id: uuid::Uuid,
    ) -> Result<(Arc<Self>, PtyReceiver)> {
        let (tx, rx) = output_queue(
            PTY_OUTPUT_QUEUE_BYTE_CAPACITY,
            PTY_OUTPUT_QUEUE_CHUNK_CAPACITY,
        );
        let session = Self::spawn_inner(
            spec,
            cols,
            rows,
            Some(instance_id),
            PtyChunkSender::Public(tx),
        )?;
        Ok((session, PtyReceiver { inner: rx }))
    }

    pub(crate) fn spawn_internal(
        spec: CommandSpec,
        cols: u16,
        rows: u16,
        instance_id: Option<uuid::Uuid>,
    ) -> Result<(Arc<Self>, ProfiledPtyReceiver)> {
        let (tx, rx) = output_queue(
            PTY_OUTPUT_QUEUE_BYTE_CAPACITY,
            PTY_OUTPUT_QUEUE_CHUNK_CAPACITY,
        );
        let session =
            Self::spawn_inner(spec, cols, rows, instance_id, PtyChunkSender::Profiled(tx))?;
        Ok((session, rx))
    }

    fn spawn_inner(
        mut spec: CommandSpec,
        cols: u16,
        rows: u16,
        instance_id: Option<uuid::Uuid>,
        tx: PtyChunkSender,
    ) -> Result<Arc<Self>> {
        let launched_at = SystemTime::now();
        let launched = Instant::now();
        let cols = cols.max(MIN_COLS);
        let rows = rows.max(1);

        if instance_id.is_some() && crate::profile::is_enabled() {
            crate::profile::start();
        }

        let program_name = spec.program.clone();
        let pty_system = native_pty_system();
        let phase = std::time::Instant::now();
        let open_pty = || {
            let size = PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            crate::pty_spawn::open_pty(|| pty_system.openpty(size).context("open pty"))
        };
        let pair = open_pty()?;
        if let Some(instance_id) = instance_id {
            crate::profile::startup_event(
                instance_id,
                &program_name,
                "openpty",
                phase.elapsed(),
                0,
            );
        }

        // On Windows, resolve bare names like `codex` to a real CreateProcess
        // target (`codex.cmd` / `codex.exe`). npm installs an extension-less
        // `#!/bin/sh` shim *before* the `.cmd` wrapper; portable-pty's search
        // returns the shim first and CreateProcessW fails with
        // ERROR_BAD_EXE_FORMAT (193) "%1 is not a valid Win32 application".
        let phase = std::time::Instant::now();
        let program = spec.program_for_spawn()?;
        let control_paste = crate::control_paste::ControlPaste::for_launch(
            &spec.program,
            &spec.args,
            cfg!(windows),
        );
        let version = if control_paste != crate::control_paste::ControlPaste::Terminal
            && (!spec.literal_argv
                || control_paste == crate::control_paste::ControlPaste::WindowsCodexUnverified)
        {
            codex_control_version(&program)
        } else {
            None
        };
        let control_paste = crate::control_paste::ControlPaste::configure_launch(
            &spec.program,
            &mut spec.args,
            cfg!(windows),
            spec.literal_argv,
            version.as_deref().unwrap_or_default(),
        );
        if let Some(instance_id) = instance_id {
            crate::profile::startup_event(
                instance_id,
                &program_name,
                "program-resolution",
                phase.elapsed(),
                0,
            );
        }
        // Record the effective process before adding Muxel's own PowerShell
        // command, which only installs the prompt helper.
        let launch_work = spec.classify_launch_work(&program);
        // Append the helper only to an interactive Windows PowerShell.
        // Exact argv and scripted launches retain their original arguments.
        #[cfg(windows)]
        let prompt_token = if let Some(launch) =
            muxel_core::prompt_marks::for_launch(&program, &spec.args, spec.literal_argv)
        {
            spec.args.extend(launch.args);
            Some(launch.token)
        } else {
            None
        };
        #[cfg(not(windows))]
        let prompt_token = None;
        let mut builder = command_builder_for_spawn(&program, &spec.args);
        // Remembered for resolving relative file paths on ctrl+click.
        let cwd = spec.cwd.as_ref().map(std::path::PathBuf::from);
        if let Some(cwd) = &spec.cwd {
            builder.cwd(cwd);
        }
        // When muxel itself runs from an AppImage, its process environment
        // carries the AppImage runtime's leakage — APPDIR/APPIMAGE/ARGV0/OWD, a
        // `MAKE` pointing back at the AppImage, and AppImage-mount entries in
        // PATH/LD_LIBRARY_PATH. Strip it so spawned shells/agents/build tools get
        // a clean system environment (otherwise e.g. cmake caches `$(MAKE)` as the
        // AppImage and `make` relaunches muxel instead of building).
        sanitize_appimage_env(&mut builder);
        ensure_utf8_locale(&mut builder);
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        // Apply preset overrides, then filter settings owned by the parent.
        apply_spec_env(&mut builder, &spec);
        // These are private transport slots, not preset-overridable child env.
        // Reapply them after preset env so a collision cannot replace the batch
        // program or argv that Muxel resolved.
        apply_windows_batch_runner_env(&mut builder, &program, &spec.args);

        // Use the PTY's PATH/cwd resolution before a startup command can exec
        // something else; that replacement must not become the trusted image.
        #[cfg(unix)]
        let expected_executable = builder
            .as_command()
            .ok()
            .and_then(|command| std::fs::canonicalize(command.get_program()).ok());
        // Only a program that was found gets started through the prefix; the
        // prefix execs it, so the PID and the executable it ends up running are
        // the program's own.
        #[cfg(unix)]
        if !spec.launch_prefix.is_empty() && expected_executable.is_some() {
            let argv = builder.get_argv_mut();
            let prefix = spec.launch_prefix.iter().map(std::ffi::OsString::from);
            argv.splice(0..0, prefix);
        }
        // The job is created before the child so the child starts inside it.
        #[cfg(windows)]
        let pane_job = spec
            .memory_limit
            .and_then(|limit| match crate::pane_job::PaneJob::create(limit) {
                Ok(job) => Some(job),
                Err(err) => {
                    log::warn!(
                        "pane memory limit: couldn't create the job object, starting `{program_name}` without a limit: {err}"
                    );
                    None
                }
            });
        #[cfg(windows)]
        if let Some(job) = &pane_job {
            builder.set_job_object(job.spawn_handle());
        }

        let phase = std::time::Instant::now();
        let task_in_argv = spec.materialize_startup_argument(&program, &mut builder)?;
        let codex_sessions = (task_in_argv && spec.runs_codex())
            .then(|| codex_sessions_dir(&builder))
            .flatten();
        // The retry is for a program that never started, so only one gets the task.
        let spawned = {
            let _quiet = ProgramSpawn::begin();
            spawn_on_pty(pair, builder, open_pty)
        };
        if task_in_argv && let Some(owner) = &spec.startup_turn {
            owner.argument_finished(spawned.as_ref().ok().map(|_| {
                SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64
            }));
        }
        let (pair, child) = spawned.map_err(|error| {
            let error = CommandSpec::spawn_command_error(error, &program_name, task_in_argv);
            log::error!("starting `{program_name}` failed: {error:#}");
            error
        })?;
        // portable-pty retries without a job Windows refused; only a child
        // really inside it is limited.
        #[cfg(windows)]
        let pane_job = pane_job.filter(|job| {
            let inside = child.as_raw_handle().is_some_and(|process| job.contains(process));
            if !inside {
                log::warn!(
                    "pane memory limit: Windows refused the job object, `{program_name}` runs without a limit"
                );
            }
            inside
        });
        if let Some(instance_id) = instance_id {
            crate::profile::startup_event(
                instance_id,
                &program_name,
                "child-spawn",
                phase.elapsed(),
                0,
            );
        }
        let setup_started = std::time::Instant::now();
        let child_pid = child.process_id();
        #[cfg(windows)]
        let child_started = child_pid.and_then(crate::shell_process::started);
        #[cfg(windows)]
        let selected_git_image = child_pid.and_then(|pid| {
            crate::shell_process::selected_git_image(std::path::Path::new(&program), pid)
        });
        #[cfg(unix)]
        let child_identity =
            child_pid
                .zip(expected_executable.as_deref())
                .and_then(|(pid, expected)| {
                    crate::process_tree_unix::ProcessIdentity::capture(pid, expected)
                });
        let killer = Arc::new(Mutex::new(child.clone_killer()));
        let reader = pair.master.try_clone_reader().context("clone pty reader")?;
        let reader_wake = ReaderWake::new(&*pair.master, &tx.queue_state())?;
        // PTY writes go through a dedicated thread — NEVER synchronously from
        // the caller. When a busy agent stops draining stdin (e.g. an Ink TUI
        // deep in its render debounce under key-repeat), conhost stops reading
        // the ConPTY input pipe and `write_all` BLOCKS until the agent catches
        // up — which it only does once input pauses. Written directly from the
        // UI thread, that stall froze the entire window for seconds mid-hold
        // (no draws, no presents, no input processing), unfreezing exactly at
        // key release. The writer thread absorbs the stall; callers (key
        // handler, mouse reports, the VTE listener's query replies) just queue
        // bytes. Windows Terminal threads its PTY input for the same reason.
        let pipe_writer = pair.master.take_writer().context("take pty writer")?;
        let profile_writes = instance_id.filter(|_| crate::profile::is_enabled());
        let (write_tx, write_rx) = std::sync::mpsc::channel();
        let input_closed = Arc::new(AtomicBool::new(false));
        let input_gate = Arc::new(InputGate::default());
        let actor_writes = Arc::new(ActorWrites::default());
        let worker_gate = input_gate.clone();
        let shell_prompt = Arc::new(ShellPrompt::new(prompt_token));
        let worker_closed = input_closed.clone();
        let writer_handle = std::thread::Builder::new()
            .name("muxel-pty-writer".to_string())
            .spawn(move || {
                write_queued(
                    pipe_writer,
                    write_rx,
                    &worker_gate,
                    &worker_closed,
                    profile_writes,
                );
            })
            .context("spawn pty writer thread")?;
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(ChannelWriter {
            tx: write_tx.clone(),
            profile: profile_writes.is_some(),
            closed: input_closed.clone(),
            actor: Some((input_gate.clone(), actor_writes.clone())),
        })));
        // The Windows slave shares ConPTY ownership with the master. Release
        // it before the monitor can close the console after a fast child exit.
        drop(pair.slave);
        let master = Arc::new(SessionMaster {
            inner: Mutex::new(Some(pair.master)),
        });

        #[cfg(windows)]
        let (exit_tx, exit_rx) = std::sync::mpsc::channel();
        #[cfg(windows)]
        let session_child = SessionChild {
            exit: exit_rx,
            killer: killer.clone(),
        };
        #[cfg(not(windows))]
        let session_child = child;

        let palette = Arc::new(Mutex::new(TerminalPalette::default()));
        let term_config = term_config();
        let reply_writer: SharedWriter = Arc::new(Mutex::new(Box::new(ChannelWriter {
            tx: write_tx.clone(),
            profile: profile_writes.is_some(),
            closed: input_closed.clone(),
            actor: None,
        })));
        let replies = Arc::new(Replies::new(reply_writer.clone()));
        let program_status = Arc::new(Mutex::new(ProgramStatusSnapshot::default()));
        if matches!(&spec.binding, LaunchBinding::Known(_)) {
            program_status.lock().adopt_binding(1);
        }
        let grid_size = Arc::new(GridSize::new(cols, rows));
        let immediate_replies = ImmediateReplies::new(
            replies.clone(),
            palette.clone(),
            grid_size.clone(),
            if spec.tmux_input.is_some() {
                ReplyPeer::TmuxClient
            } else {
                ReplyPeer::Program
            },
            &term_config,
        );
        let bell_after_text = immediate_replies.bell_after_text.clone();
        let output_queue = tx.queue_state();
        let profile_reads =
            tx.carries_timing() && instance_id.is_some() && crate::profile::is_enabled();
        let reader_handle = std::thread::Builder::new()
            .name("muxel-pty-reader".to_string())
            .spawn({
                let input_closed = input_closed.clone();
                let input_stop = write_tx.clone();
                let shell_prompt = shell_prompt.clone();
                move || {
                    read_loop(
                        reader,
                        reader_wake,
                        session_child,
                        tx,
                        immediate_replies,
                        profile_reads,
                        InputShutdown {
                            closed: input_closed,
                            stop: input_stop,
                            shell_prompt,
                        },
                    )
                }
            })
            .context("spawn reader thread")?;

        #[cfg(windows)]
        let monitor_handle = {
            let monitor_master = master.clone();
            let monitor_closed = input_closed.clone();
            let monitor_stop = write_tx.clone();
            let monitor = std::thread::Builder::new()
                .name("muxel-pty-child".to_string())
                .spawn(move || {
                    let mut child = child;
                    let status = child.wait();
                    monitor_closed.store(true, Ordering::Release);
                    let _ = monitor_stop.send(PtyInput::Stop);
                    // Publish before close: the reader emits Exit only after
                    // draining all output produced before the child died.
                    let _ = exit_tx.send(status);
                    cancel_finished_child_input(&writer_handle);
                    monitor_master.close();
                    let _ = writer_handle.join();
                });
            monitor_spawn_result(monitor, &output_queue, || {
                let _ = killer.lock().kill();
                input_closed.store(true, Ordering::Release);
                let _ = write_tx.send(PtyInput::Stop);
                master.close();
            })
            .context("spawn PTY child monitor")?
        };
        #[cfg(all(windows, not(test)))]
        drop(monitor_handle);
        #[cfg(not(windows))]
        drop(writer_handle);

        let title = Arc::new(Mutex::new(None));
        let evidence = Arc::new(Mutex::new(LifecycleEvidence::for_launch(&spec.binding)));
        let title_generation = Arc::new(AtomicU64::new(0));
        let title_changed_at = Arc::new(Mutex::new(None));
        let session_id_hint = Arc::new(Mutex::new(None));
        let bell = Arc::new(AtomicBool::new(false));
        let clipboard_store = Arc::new(Mutex::new(Vec::new()));
        let suppress_title_events = Arc::new(AtomicBool::new(false));
        let tmux_titles = spec.titles_of.clone().map(TmuxTitles::new).map(Arc::new);
        let listener = MuxelListener {
            replies,
            title: title.clone(),
            evidence: evidence.clone(),
            title_generation: title_generation.clone(),
            title_changed_at: title_changed_at.clone(),
            session_id_hint: session_id_hint.clone(),
            bell: bell.clone(),
            clipboard_store: clipboard_store.clone(),
            suppress_title_events: suppress_title_events.clone(),
            tmux_titles: tmux_titles.clone(),
        };

        let term = Term::new(
            term_config,
            &TermSize::new(cols as usize, rows as usize),
            listener,
        );

        let (runtime_trigger, runtime_events) = async_channel::bounded(1);

        let session = Arc::new(Self {
            id: Uuid::new_v4(),
            launched_at,
            launched,
            launch_resumed: spec.launch_resumed,
            launch_work,
            term: Arc::new(Mutex::new(term)),
            processor: Mutex::new(Processor::new()),
            prompt_end: Mutex::new(PromptEnd::new(prompt_token)),
            program_status_observer: Mutex::new(Observer::default()),
            program_status_generation: AtomicU64::new(0),
            #[cfg(test)]
            observe_program_status_for_bench: AtomicBool::new(true),
            read_clock: Mutex::new(OutputReadClock::default()),
            writer,
            reply_writer,
            master,
            output_queue,
            killer,
            input_closed,
            actor_writes,
            input_gate: input_gate.clone(),
            shell_prompt,
            input_stop: write_tx,
            child_pid,
            #[cfg(windows)]
            child_started,
            #[cfg(windows)]
            selected_git_image,
            #[cfg(unix)]
            child_identity,
            title,
            evidence,
            program_status,
            title_generation,
            title_changed_at,
            session_id_hint,
            codex_sessions,
            bell,
            bell_after_text,
            clipboard_store,
            suppress_title_events,
            default_cursor_shape: Mutex::new(alacritty_terminal::vte::ansi::CursorShape::Block),
            ime_preedit: Mutex::new(None),
            palette,
            selecting: AtomicBool::new(false),
            mouse_pressed_button: AtomicU8::new(NO_MOUSE_PRESS),
            scroll_accum: Mutex::new(0.0),
            scrollbar_drag: Mutex::new(None),
            grid_size,
            resize: Mutex::new(ResizeState {
                applied: (cols, rows),
                target: (cols, rows),
                since: Instant::now(),
                applied_at: None,
                cut: None,
            }),
            viewers: Viewers::default(),
            read_signal: async_channel::bounded(1),
            resize_revision: AtomicU64::new(0),
            search: Mutex::new(Vec::new()),
            local_paste: Mutex::new(None),
            path_paste_error: Mutex::new(None),
            text_paste_error: Mutex::new(None),
            paste_shell: spec.paste_shell,
            control_paste,
            cwd,
            remote_cwd: spec.remote_cwd.clone(),
            remote_file_probe: spec.remote_file_probe.clone(),
            remote_probes: Arc::new(Mutex::new(RemoteProbeCache::default())),
            issue_repo: std::sync::OnceLock::new(),
            hover_modifiers_active: AtomicBool::new(false),
            issue_hover_wait_spawned: AtomicBool::new(false),
            hovered_link: Mutex::new(None),
            pointer_hit: Mutex::new(None),
            right_click_copied: AtomicBool::new(false),
            last_output: Mutex::new(Instant::now()),
            output_seen: AtomicBool::new(false),
            output_held: AtomicBool::new(false),
            task_not_started: Mutex::new(None),
            focused: AtomicBool::new(false),
            turn_submitted: AtomicBool::new(false),
            last_user_input: Mutex::new(None),
            viewer_scrolled: AtomicBool::new(false),
            submission_pending: AtomicBool::new(false),
            input_state: AtomicU64::new(0),
            prompt_input_rev: AtomicU64::new(0),
            since_enter: Mutex::default(),
            runtime_trigger,
            runtime_events,
            content_gen: AtomicU64::new(1),
            paint_list: Mutex::new(None),
            pending_damage: Mutex::new(ContentDamage::Full),
            interactive_until: Mutex::new(None),
            // ctl input through tmux honours the same close hold.
            tmux_input: spec
                .tmux_input
                .clone()
                .map(|route| crate::control_input::TmuxInput::new(route, input_gate.clone())),
            tmux_titles,
            pending_startup: Arc::default(),
            startup_keyboard: std::sync::OnceLock::new(),
            #[cfg(windows)]
            pane_job,
            _reader: reader_handle,
            #[cfg(all(test, windows))]
            _monitor: monitor_handle,
        });

        if let Some(instance_id) = instance_id {
            crate::profile::startup_event(
                instance_id,
                &program_name,
                "pty-setup",
                setup_started.elapsed(),
                0,
            );
        }

        Ok(session)
    }

    /// Feed PTY output through the VTE parser into the terminal grid. Evidence
    /// uses this read time, or the opening read of a title or synchronized frame
    /// that began earlier. The view's drain uses the reader's timestamps.
    pub(crate) fn process_output(&self, data: &[u8]) {
        self.parse([(data, SystemTime::now())]);
    }

    /// Feed a drained batch through the parser chunk by chunk, so the evidence
    /// each chunk raises is stamped with when the reader received it. A batch
    /// can wait in the queue and the drain's coalescing delay, so its parse
    /// time can fall after a provider switch its bytes preceded.
    pub(crate) fn process_drained(&self, output: &PtyOutput) {
        self.parse(output.chunks());
        self.output_held.store(false, Ordering::Relaxed);
    }

    /// A way to print as this session's program, and the output for a view to read in
    /// place of what the program does print. Dropping the program's own output ends
    /// both.
    #[cfg(test)]
    pub(crate) fn test_output(&self) -> (impl Fn(&[u8]) + use<>, ProfiledPtyReceiver) {
        let state = self.output_queue.clone();
        let (tx, rx) = async_channel::unbounded();
        let program = PtyChunkSender::Profiled(OutputQueueSender {
            tx,
            state: state.clone(),
        });
        let print = move |bytes: &[u8]| {
            assert!(program.send_output(bytes.to_vec(), None, SystemTime::now()));
        };
        let output = OutputQueueReceiver {
            inner: Arc::new(OutputQueueReceiverInner { rx, state }),
        };
        (print, output)
    }

    pub(crate) fn hold_output(&self) {
        self.output_held.store(true, Ordering::Relaxed);
    }

    /// Whether output has arrived that the screen doesn't show yet: not parsed,
    /// or in a synchronized update that hasn't ended.
    pub fn output_unparsed(&self) -> bool {
        self.output_held.load(Ordering::Relaxed)
            || self.output_queue.stats().queued_chunks > 0
            || self.program_status_sync_deadline().is_some()
    }

    fn advance_timed_segment(
        &self,
        processor: &mut Processor,
        term: &mut Term<MuxelListener>,
        clock: &mut OutputReadClock,
        bytes: &[u8],
        effective_at: SystemTime,
        incoming_at: SystemTime,
    ) {
        // VTE 0.15 replays its synchronized buffer on capacity overflow, then
        // parses the incoming bytes in the same advance call. Give the replay
        // its old time and the new bytes their own time.
        const VTE_SYNC_BUFFER_SIZE: usize = 0x20_0000;
        let fresh = if processor.sync_timeout().sync_timeout().is_some()
            && processor.sync_bytes_count().saturating_add(bytes.len()) >= VTE_SYNC_BUFFER_SIZE - 1
        {
            self.evidence
                .lock()
                .begin_read(clock.sync_since.unwrap_or(effective_at));
            processor.stop_sync(term);
            clock.sync_since = None;
            clock.next_sync_since = None;
            self.evidence.lock().begin_read(incoming_at)
        } else {
            self.evidence.lock().begin_read(effective_at)
        };
        self.observe_program_status(bytes, fresh);
        let progress = self.shell_prompt.progress();
        let mut prompt_end = self.prompt_end.lock();
        let mut start = 0;
        for (end, stop) in prompt_end.stops_in(bytes, progress) {
            processor.advance(term, &bytes[start..end]);
            prompt_end.stopped(stop, progress, &TermScreen::new(term, processor));
            start = end;
        }
        processor.advance(term, &bytes[start..]);
        prompt_end.parsed(bytes.len());
    }

    fn settle_prompt_end(&self, term: &Term<MuxelListener>, processor: &Processor) {
        self.prompt_end.lock().settle(
            self.shell_prompt.progress(),
            &TermScreen::new(term, processor),
        );
    }

    /// Observe each timed segment before VTE can defer its title callbacks.
    /// Capacity replay has already separated the old frame from these bytes,
    /// so the observer and the listener receive the same attribution time.
    fn observe_program_status(&self, bytes: &[u8], fresh: bool) {
        #[cfg(test)]
        if !self
            .observe_program_status_for_bench
            .load(Ordering::Relaxed)
        {
            return;
        }
        let mut observer = self.program_status_observer.lock();
        let mut rest = bytes;
        loop {
            // Plain output, and escapes that can't start an OSC or a reset,
            // raise no event; skip them instead of feeding VTE byte by byte.
            rest = &rest[observer.inert_prefix(rest)..];
            let Some((&byte, tail)) = rest.split_first() else {
                break;
            };
            rest = tail;
            let generation = self.program_status_generation.load(Ordering::Acquire);
            let Some(event) = observer.advance_at(byte, fresh, generation) else {
                continue;
            };
            // One that muxel has tmux pass on starts with the session, so it names no thread.
            if !self.titles_are_passed_on()
                && let ProgramStatusEvent::Title(ref title) = event
                && let Some(thread) = session_thread_field(title)
                && let Some(key) = ThreadKey::from_field(thread)
            {
                let evidence = self.evidence.lock();
                let carry = evidence.can_carry_initial_working();
                let confirms_launch = !evidence.first_thread_switches(thread);
                drop(evidence);
                let mut status = self.program_status.lock();
                if fresh && self.program_status_generation.load(Ordering::Acquire) == generation {
                    status.observe_title(key, carry, confirms_launch);
                }
            }
            match event {
                ProgramStatusEvent::Report(report) => {
                    let mut status = self.program_status.lock();
                    if fresh && self.program_status_generation.load(Ordering::Acquire) == generation
                    {
                        if report.id.is_none() {
                            log::debug!(
                                "program status source=osc7501 report state={:?} kind={:?}",
                                report.state,
                                report.kind
                            );
                        }
                        status.apply(report);
                    }
                }
                ProgramStatusEvent::Reset => {
                    let mut status = self.program_status.lock();
                    if fresh && self.program_status_generation.load(Ordering::Acquire) == generation
                    {
                        status.clear();
                    }
                }
                ProgramStatusEvent::ShellPrompt => {
                    let mut status = self.program_status.lock();
                    if fresh && self.program_status_generation.load(Ordering::Acquire) == generation
                    {
                        status.shell_prompt();
                    }
                }
                ProgramStatusEvent::Query | ProgramStatusEvent::Title(_) => {}
            }
        }
    }

    /// Collects alacritty damage for the next paint (partial row rebuild) and
    /// for paint-priority scheduling (recent interaction vs stream).
    fn parse<'a>(&self, chunks: impl IntoIterator<Item = (&'a [u8], SystemTime)>) {
        let mut term = self.term.lock();
        let mut processor = self.processor.lock();
        let mut clock = self.read_clock.lock();
        let mut parsed = false;
        let cursor = term.grid().cursor.point;
        let cursor_row = term.grid()[cursor.line].clone();
        for (bytes, read_at) in chunks {
            if bytes.is_empty() {
                continue;
            }
            let mut start = 0;
            let mut effective_at = clock.effective_at(read_at);
            let mut unbuffered_at = clock.unbuffered_at(read_at);
            for (index, byte) in bytes.iter().copied().enumerate() {
                if let Some(boundary) = clock.scan(byte, read_at) {
                    if matches!(boundary, OutputBoundary::ExecutedControl) {
                        if start < index {
                            self.advance_timed_segment(
                                &mut processor,
                                &mut term,
                                &mut clock,
                                &bytes[start..index],
                                effective_at,
                                unbuffered_at,
                            );
                            clock.after_segment(
                                None,
                                processor.sync_timeout().sync_timeout().is_some(),
                                read_at,
                            );
                        }
                        let control_at = clock.executed_control_at(read_at);
                        self.advance_timed_segment(
                            &mut processor,
                            &mut term,
                            &mut clock,
                            &bytes[index..=index],
                            control_at,
                            read_at,
                        );
                    } else {
                        self.advance_timed_segment(
                            &mut processor,
                            &mut term,
                            &mut clock,
                            &bytes[start..=index],
                            effective_at,
                            unbuffered_at,
                        );
                    }
                    clock.after_segment(
                        Some(boundary),
                        processor.sync_timeout().sync_timeout().is_some(),
                        read_at,
                    );
                    start = index + 1;
                    effective_at = clock.effective_at(read_at);
                    unbuffered_at = clock.unbuffered_at(read_at);
                }
            }
            if start < bytes.len() {
                self.advance_timed_segment(
                    &mut processor,
                    &mut term,
                    &mut clock,
                    &bytes[start..],
                    effective_at,
                    unbuffered_at,
                );
                clock.after_segment(
                    None,
                    processor.sync_timeout().sync_timeout().is_some(),
                    read_at,
                );
            }
            self.viewers.printed(bytes);
            parsed = true;
        }
        // Expiry without another read uses the same original frame time.
        parsed |= self.flush_expired_sync_locked(&mut term, &mut processor, &mut clock);
        if parsed {
            self.settle_prompt_end(&term, &processor);
        }
        self.evidence.lock().end_read();
        let mut status_bar_only = false;
        if parsed {
            let screen = term.screen_lines() as i32;
            let cursor_kept = term.grid().display_offset() == 0
                && term.grid().cursor.point == cursor
                && term.grid()[cursor.line] == cursor_row;
            let dmg = match term.damage() {
                TermDamage::Full => ContentDamage::Full,
                TermDamage::Partial(iter) => {
                    // alacritty's iterator yields viewport-oriented line indices
                    // when display_offset is applied; clamp to the visible grid.
                    let mut lines: Vec<i32> = iter
                        .map(|b| b.line as i32)
                        .filter(|&l| l >= 0 && l < screen)
                        .collect();
                    lines.sort_unstable();
                    lines.dedup();
                    if lines.is_empty() {
                        ContentDamage::Full
                    } else {
                        ContentDamage::Partial(lines)
                    }
                }
            };
            term.reset_damage();
            if cursor_kept && let ContentDamage::Partial(lines) = &dmg {
                status_bar_only = redraws_only_a_status_bar(lines, screen, cursor.line.0);
            }
            // Do not call bump_content() here — it marks Full damage and would
            // erase the partial lines we just collected.
            self.pending_damage.lock().merge(dmg);
            self.content_gen.fetch_add(1, Ordering::Relaxed);
            self.serve_viewers_locked(&mut term, &processor);
        }
        // tmux redraws its status bar in every pane when its clock ticks;
        // that's not the program doing anything, so an idle shell stays idle.
        if !status_bar_only {
            *self.last_output.lock() = Instant::now();
        }
        self.output_seen.store(true, Ordering::Relaxed);
    }

    /// Show this terminal somewhere else as well, starting with its screen and up
    /// to `scrollback` rows of history. Its output is read without delay for as
    /// long as the viewer is kept.
    pub fn attach_viewer(self: &Arc<Self>, scrollback: usize) -> TerminalViewer {
        let viewer = TerminalViewer::join(self, scrollback);
        let _ = self.read_signal.0.try_send(());
        viewer
    }

    /// Press a key for somebody at a viewer. `false` if no terminal has such a key.
    pub fn viewer_pressed(&self, key: &str, mods: &KeyModifiers) -> std::io::Result<bool> {
        let typed = (key.chars().count() == 1).then_some(key);
        match key_to_bytes(key, typed, mods, self.is_app_cursor_mode()) {
            Some(bytes) => self.viewer_wrote(&bytes).map(|()| true),
            None => Ok(false),
        }
    }

    /// Type characters for somebody at a viewer.
    pub fn viewer_typed(&self, text: &str) -> std::io::Result<()> {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.viewer_wrote(text.as_bytes())
    }

    fn viewer_wrote(&self, bytes: &[u8]) -> std::io::Result<()> {
        self.viewer_types();
        if crate::view::is_submission_input(bytes) {
            self.mark_turn_submitted();
        }
        self.try_write_input(bytes)
    }

    pub fn viewer_pasted(&self, text: &str) -> std::io::Result<()> {
        self.viewer_types();
        self.try_paste(text)
    }

    /// Paste where files are, as [`Self::paste_path_strings`] does.
    pub fn viewer_pasted_paths(&self, paths: &[&str]) -> Result<(), PastePathError> {
        self.viewer_types();
        self.paste_path_strings(paths)
    }

    /// Pass on what a viewer's own terminal made of the mouse. Its idea of whether
    /// the program wants that is a little old, and a report that comes too late
    /// would be typed into whatever runs now.
    pub fn viewer_moused(&self, report: &[u8]) {
        let wanted = match MouseInput::parse(report) {
            Some(MouseInput::Report) => self.mouse_reporting(),
            // The wheel in a full-screen program that doesn't know the mouse.
            Some(MouseInput::Arrows) => {
                let wheel = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
                let sends_keys = self.term.lock().mode().contains(wheel);
                if sends_keys && self.check_input_gate().is_ok() {
                    self.note_keyboard_input(StartupKey::Navigate);
                }
                sends_keys
            }
            None => false,
        };
        if wanted {
            if MouseInput::turns_back(report) {
                self.viewer_scrolled.store(true, Ordering::Relaxed);
            }
            self.viewer_is_here();
            self.write_pointer(report, true);
        }
    }

    /// What somebody at a viewer types is for the program, as in any terminal that they had
    /// scrolled back. In tmux it would move about in copy mode, which their wheel started.
    fn viewer_types(&self) {
        self.clear_selection();
        self.viewer_is_here();
        if !self.viewer_scrolled.swap(false, Ordering::Relaxed) {
            return;
        }
        let place = {
            let term = self.term.lock();
            let mode = *term.mode();
            if !mode.contains(TermMode::ALT_SCREEN) || !mode.intersects(TermMode::MOUSE_MODE) {
                return;
            }
            let cols = term.columns();
            // Below tmux's bar, if that is at the top.
            (0..term.screen_lines().min(COPY_MODE_ROWS)).find_map(|row| {
                let cells = &term.grid()[alacritty_terminal::index::Line(row as i32)];
                let text: String = (0..cols)
                    .map(|col| cells[alacritty_terminal::index::Column(col)].c)
                    .collect();
                let back = muxel_core::tmux::copy_mode_position(&text, cols)?;
                Some((back, row, cols, mode.contains(TermMode::SGR_MOUSE)))
            })
        };
        if let Some((back, row, cols, sgr)) = place {
            let mut turns = Vec::new();
            // At its end, the wheel leaves copy mode. A turn is five rows, unless somebody
            // changed that, and tmux ignores the ones that are too many.
            for _ in 0..(back + 1).min(MAX_TURNS) {
                push_wheel_report(&mut turns, false, cols - 1, row, sgr);
            }
            self.write_pointer(&turns, true);
        }
    }

    /// Somebody at a viewer is as present as somebody at the pane, and keeps the
    /// size they chose.
    fn viewer_is_here(&self) {
        *self.last_user_input.lock() = Some(Instant::now());
    }

    pub(crate) fn viewers(&self) -> &Viewers {
        &self.viewers
    }

    /// Whether someone is looking at this terminal from outside its pane.
    pub(crate) fn is_watched(&self) -> bool {
        self.viewers.any()
    }

    /// Give the viewers that are waiting for the screen the one there is now.
    pub(crate) fn serve_viewers(&self) {
        if self.viewers.wanted() {
            let mut term = self.term.lock();
            let processor = self.processor.lock();
            self.serve_viewers_locked(&mut term, &processor);
        }
    }

    fn serve_viewers_locked(&self, term: &mut Term<MuxelListener>, processor: &Processor) {
        // A synchronized update that hasn't ended is read, but not on the screen.
        if processor.sync_timeout().sync_timeout().is_some() || !self.viewers.wanted() {
            return;
        }
        let (cols, rows) = (term.columns() as u16, term.screen_lines() as u16);
        self.viewers.serve(cols, rows, |scrollback| {
            crate::snapshot::write_screen(term, scrollback)
        });
    }

    /// Take accumulated damage for the next paint.
    pub(crate) fn take_pending_damage(&self) -> ContentDamage {
        std::mem::replace(
            &mut *self.pending_damage.lock(),
            ContentDamage::Partial(Vec::new()),
        )
    }

    /// Peek damage without clearing (tests). Unix-only with its caller module.
    #[cfg(all(test, unix))]
    pub(crate) fn pending_damage_for_test(&self) -> ContentDamage {
        self.pending_damage.lock().clone()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn clear_pending_damage_for_test(&self) {
        *self.pending_damage.lock() = ContentDamage::Partial(Vec::new());
        // Don't touch content_gen — tests only care about damage merge.
    }

    /// Keep terminal output responsive briefly after user input. This is an
    /// interaction window, not echo detection: full-screen TUIs redraw in
    /// response to keys and streaming output may already be queued.
    fn mark_interactive(&self) {
        const INTERACTION_WINDOW: Duration = Duration::from_millis(75);
        *self.interactive_until.lock() = Some(Instant::now() + INTERACTION_WINDOW);
    }

    /// Whether output should use the interactive paint cadence.
    pub(crate) fn is_interactive(&self) -> bool {
        self.interactive_until
            .lock()
            .is_some_and(|deadline| Instant::now() < deadline)
    }

    /// Current content generation — advances on any grid/selection/scroll/search
    /// change that should invalidate the cached draw list.
    pub(crate) fn content_generation(&self) -> u64 {
        self.content_gen.load(Ordering::Relaxed)
    }

    /// Invalidate the paint draw-list cache (grid-facing content changed).
    pub(crate) fn bump_content(&self) {
        self.content_gen.fetch_add(1, Ordering::Relaxed);
        // Selection / search / scroll paths bump without going through
        // process_output's damage collector — treat as full viewport.
        self.pending_damage.lock().merge(ContentDamage::Full);
    }

    /// Store a freshly built draw list after a full paint walk.
    pub(crate) fn store_paint_list(&self, list: PaintDrawList) {
        *self.paint_list.lock() = Some(list);
    }

    /// Take the previous draw list (for shape retention across content_gen bumps).
    pub(crate) fn take_paint_list(&self) -> Option<PaintDrawList> {
        self.paint_list.lock().take()
    }

    /// Run `f` with the cached draw list when it matches `content_gen` + `metrics`.
    /// Returns `true` if the cache hit (so the caller can skip a full rebuild).
    pub(crate) fn with_paint_list_if_valid(
        &self,
        content_gen: u64,
        metrics: PaintMetrics,
        f: impl FnOnce(&PaintDrawList),
    ) -> bool {
        let guard = self.paint_list.lock();
        if let Some(list) = guard
            .as_ref()
            .filter(|l| l.content_gen == content_gen && l.metrics == metrics)
        {
            f(list);
            true
        } else {
            false
        }
    }

    /// Whether the latest paint drew the screen as it is now. For app tests,
    /// which can't see the generation the paint path checks.
    #[doc(hidden)]
    pub fn painted_current_screen(&self) -> bool {
        let current = self.content_generation();
        self.paint_list
            .lock()
            .as_ref()
            .is_some_and(|list| list.content_gen == current)
    }

    /// Whether the program has set a mode that one which only prints and asks
    /// leaves alone. tmux sets some first thing, its agent's bracketed paste too.
    /// A console can keep some of them from muxel ([`Self::console_may_hide_modes`]).
    pub fn has_set_modes(&self) -> bool {
        let modes = TermMode::ALT_SCREEN
            | TermMode::APP_CURSOR
            | TermMode::APP_KEYPAD
            | TermMode::BRACKETED_PASTE;
        self.term.lock().mode().intersects(modes)
    }

    /// Whether the console that panes open in may keep modes a program sets to
    /// itself. Windows' own can: Windows Server 2022's keeps the alternate screen, and
    /// Windows 10's, going by its source, the cursor key and keypad modes too. None is
    /// known to keep bracketed paste. The one in muxel's releases passes them on.
    pub fn console_may_hide_modes() -> bool {
        #[cfg(windows)]
        {
            portable_pty::win::uses_system_console()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Whether the child has produced any output yet.
    pub fn has_output(&self) -> bool {
        self.output_seen.load(Ordering::Relaxed)
    }

    /// Return current and high-water reader-to-consumer queue occupancy.
    pub fn output_queue_stats(&self) -> PtyOutputQueueStats {
        self.output_queue.stats()
    }

    /// Write bytes to the PTY (user input, pastes, key sequences). Any input
    /// jumps the viewport back to the bottom, so typing while scrolled up in the
    /// history snaps you to the live prompt.
    pub fn write_input(&self, data: &[u8]) {
        let _ = self.try_write_input(data);
    }

    /// [`Self::write_input`], saying whether the bytes could be handed to the
    /// PTY. An error means the terminal's writer is gone (its program exited and
    /// a write has already failed); `Ok` only means the bytes were queued.
    pub fn try_write_input(&self, data: &[u8]) -> std::io::Result<()> {
        self.check_input_gate()?;
        if !data.is_empty() {
            self.note_keyboard_input(StartupKey::from_bytes(data));
        }
        self.try_write_typed(data, puts_in_text(data))
    }

    /// Startup's own mode keys and Enter don't take the keyboard away from it.
    pub(crate) fn write_startup_key(&self, data: &[u8]) {
        let _ = self.try_write_typed(data, false);
    }

    fn note_keyboard_input(&self, key: StartupKey) {
        if self.pending_startup_input()
            && let Some(keyboard) = self.startup_keyboard.get()
        {
            keyboard.note_input(self, key);
        }
    }

    /// A paste can be encoded as key records beginning with Esc. Recognize its
    /// text before encoding so it still counts as a draft.
    fn try_write_typed(&self, data: &[u8], text: bool) -> std::io::Result<()> {
        let mut writer = self.writer.lock();
        self.check_input_gate()?;
        // A local edit withholds ctl's delayed Enter even if the PTY refuses
        // it. The departure fence separately tracks bytes the writer accepted.
        self.admit_input(!data.is_empty(), |since| {
            if data != b"\x1b" {
                since.typed = Some(Instant::now());
            }
            since.text |= text;
        });
        self.shell_prompt.write(data, || {
            writer.write_all(data)?;
            writer.flush()
        })
    }

    /// Refuse actor input while the terminal is held.
    fn check_input_gate(&self) -> std::io::Result<()> {
        if self.accepts_input_epoch(self.input_epoch()) {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "terminal input is held",
            ))
        }
    }

    /// Record every key. For tmux the worker records what landed later.
    fn admit_input(&self, nonempty: bool, edit: impl FnOnce(&mut InputSinceEnter)) {
        self.scroll_input_to_bottom();
        if nonempty {
            let submitted_enter = self.submission_pending.swap(false, Ordering::AcqRel);
            self.advance_input(Some(submitted_enter), true);
            if submitted_enter {
                *self.since_enter.lock() = InputSinceEnter::default();
                self.trigger_runtime();
            } else {
                let mut since = self.since_enter.lock();
                since.key_rev = self.input_rev();
                edit(&mut since);
            }
            self.mark_interactive();
        }
    }

    /// Admit a complete submission (Enter, or text ending in Enter) and commit
    /// its lifecycle facts together. Failed admission leaves the draft and
    /// submission evidence unchanged, with no marker for a later key to consume.
    /// Success means queued bytes, not confirmation that the child consumed them.
    pub fn try_submit_input(&self, data: &[u8]) -> std::io::Result<()> {
        // This API admits a known prompt after `paste_prompt` has checked
        // the pane and input revision. Generic keyboard Enter uses
        // `mark_turn_submitted` and cannot prove prompt intent.
        self.check_input_gate()?;
        if !data.is_empty() {
            self.note_keyboard_input(StartupKey::from_bytes(data));
        }
        self.try_submit(data, true)
    }

    /// [`Self::try_submit_input`], committing a prompt submission when `prompt`
    /// and a plain one otherwise.
    fn try_submit(&self, data: &[u8], prompt: bool) -> std::io::Result<()> {
        let mut writer = self.writer.lock();
        self.check_input_gate()?;
        self.scroll_input_to_bottom();
        // The child can react as soon as write_all publishes bytes. Keep the
        // input time before any resume hook it causes, but commit no facts
        // until writer admission succeeds.
        let submitted_at = SystemTime::now();
        self.submission_pending.store(false, Ordering::Release);
        self.shell_prompt.write(data, || {
            writer.write_all(data)?;
            writer.flush()
        })?;
        if !data.is_empty() {
            self.commit_submission(submitted_at, prompt);
        }
        Ok(())
    }

    /// The facts an admitted submission commits together. A `prompt` one
    /// follows a known prompt, as [`Self::mark_prompt_submitted`] records; any
    /// other is a bare Enter, as [`Self::mark_turn_submitted`] records.
    pub(crate) fn commit_submission(&self, submitted_at: SystemTime, prompt: bool) {
        {
            let mut evidence = self.evidence.lock();
            if prompt {
                evidence.record_prompt_submission(submitted_at);
            } else {
                evidence.record_submission(submitted_at);
            }
        }
        self.turn_submitted.store(true, Ordering::Relaxed);
        *self.since_enter.lock() = InputSinceEnter::default();
        self.advance_input(Some(true), true);
        self.mark_interactive();
        self.trigger_runtime();
    }

    /// Write outside-control (`muxel ctl`) input. A terminal whose program is a
    /// tmux client gets it at its agent's tmux pane through tmux, queued in order
    /// behind this terminal's earlier ctl writes; any other terminal gets the
    /// same PTY bytes as [`Self::try_paste`], [`Self::try_write_input`] and
    /// [`Self::try_submit_input`]. Either way the input revision and draft bit
    /// move as for a PTY write, and a submit's facts are committed only once it
    /// is admitted (for tmux, on the worker before reporting delivery).
    pub fn control_write(self: &Arc<Self>, input: crate::ControlInput) -> crate::ControlWrite {
        self.control_write_inner(input, false)
    }

    /// Write as part of an operation that is already listed as pending input.
    pub fn control_write_tracked(
        self: &Arc<Self>,
        input: crate::ControlInput,
    ) -> crate::ControlWrite {
        self.control_write_inner(input, true)
    }

    fn note_control_input(&self, input: &crate::ControlInput) {
        use crate::ControlInput;
        // Check the card at dispatch. It may be gone when tmux reports delivery.
        // ctl sends each press separately, except for a numbered answer
        // whose digits together choose one option.
        match input {
            ControlInput::Keys { keys, .. } if self.pending_startup_input() => {
                for key in keys {
                    self.note_keyboard_input(StartupKey::from_bytes(&key.bytes(false)));
                }
            }
            ControlInput::Answer { keys, .. } if !keys.is_empty() => {
                self.note_keyboard_input(StartupKey::Answer);
            }
            ControlInput::Paste(text) if !text.is_empty() => {
                self.note_keyboard_input(StartupKey::Text);
            }
            ControlInput::Submit | ControlInput::SubmitKey => {
                self.note_keyboard_input(StartupKey::Answer)
            }
            _ => {}
        }
    }

    fn control_write_inner(
        self: &Arc<Self>,
        input: crate::ControlInput,
        tracked: bool,
    ) -> crate::ControlWrite {
        use crate::control_input::Landing;
        use crate::{ControlInput, ControlWrite, ControlWriteError};
        let Some(tmux) = &self.tmux_input else {
            if let Err(error) = self.check_input_gate() {
                return ControlWrite::done(Err(ControlWriteError::Closed(error.to_string())));
            }
            let write_keys = |keys: &[muxel_core::control::Key], app_cursor| {
                let data: Vec<_> = keys.iter().flat_map(|key| key.bytes(app_cursor)).collect();
                self.try_write_typed(&data, puts_in_text(&data))
            };
            let written = match &input {
                ControlInput::Paste(text) => match self.control_paste.encode(text) {
                    Ok(Some(encoded)) => {
                        self.note_control_input(&input);
                        self.try_write_typed(encoded.as_bytes(), !text.is_empty())
                    }
                    Ok(None) => match self.prepare_paste(text) {
                        Ok(payload) => {
                            self.note_control_input(&input);
                            self.try_write_typed(&payload, !text.is_empty())
                        }
                        Err(error) => Err(error),
                    },
                    Err(why) => {
                        return ControlWrite::done(Err(ControlWriteError::InvalidInput(why)));
                    }
                },
                ControlInput::Keys { keys, app_cursor } => {
                    self.note_control_input(&input);
                    write_keys(keys, *app_cursor)
                }
                ControlInput::Answer { keys, .. } => {
                    self.note_control_input(&input);
                    write_keys(keys, false)
                }
                ControlInput::Submit => {
                    self.note_control_input(&input);
                    self.try_submit(b"\r", true)
                }
                ControlInput::SubmitKey => {
                    self.note_control_input(&input);
                    self.try_submit(b"\r", false)
                }
            };
            if written.is_ok() && matches!(input, ControlInput::Paste(_)) {
                self.paste_landed();
            }
            return ControlWrite::done(
                written.map_err(|error| ControlWriteError::Closed(error.to_string())),
            );
        };
        if let Err(error) = self.check_input_gate() {
            return ControlWrite::done(Err(ControlWriteError::Closed(error.to_string())));
        }
        self.note_control_input(&input);
        let epoch = self.input_epoch();
        let submitted = matches!(input, ControlInput::Submit | ControlInput::SubmitKey);
        let (nonempty, landing) = match &input {
            ControlInput::Paste(text) => (!text.is_empty(), Some(Landing::Paste)),
            ControlInput::Keys { keys, .. } | ControlInput::Answer { keys, .. } => {
                let typed = !matches!(keys[..], [] | [muxel_core::control::Key::Escape]);
                (!keys.is_empty(), typed.then_some(Landing::Keys))
            }
            ControlInput::Submit | ControlInput::SubmitKey => {
                let prompt = input == ControlInput::Submit;
                (true, Some(Landing::Submission(SystemTime::now(), prompt)))
            }
        };
        let landing = landing.map(|landing| (Arc::downgrade(self), landing));
        match tmux.deliver(input, epoch, landing, tracked, || {
            if submitted {
                self.scroll_input_to_bottom();
                self.submission_pending.store(false, Ordering::Release);
            } else {
                self.admit_input(nonempty, |_| {});
            }
        }) {
            Ok(write) => write,
            Err(error) => ControlWrite::done(Err(error)),
        }
    }

    /// A prompt ctl pasted is in the input box, or may be.
    pub(crate) fn paste_landed(&self) {
        let now = Some(Instant::now());
        let mut since = self.since_enter.lock();
        since.typed = now;
        since.pasted = now;
        since.text = true;
    }

    /// The last key revision (zero after submission) and whether a person
    /// took over before the paste. Submitting a prompt doesn't undo that.
    pub(crate) fn startup_input_state(&self) -> (u64, bool) {
        let taken = self.startup_keyboard.get().is_some_and(|keys| keys.taken());
        (self.since_enter.lock().key_rev, taken)
    }

    /// Whether text went in since the last Enter, for an agent whose input box muxel can't
    /// read. Text that was deleted again still counts. An answer to the agent's question
    /// doesn't, once the question is gone.
    pub fn unsent_text(&self) -> bool {
        self.since_enter.lock().text
    }

    /// The agent's question is gone. What was typed at it was the answer, Enter included,
    /// and a `draft` from before is still there.
    pub(crate) fn question_over(&self, draft: bool) {
        self.since_enter.lock().text = draft;
    }

    /// Keys ctl pressed went to the program, or may have.
    pub(crate) fn keys_landed(&self) {
        self.since_enter.lock().typed = Some(Instant::now());
    }

    /// The prompt ctl pasted last isn't in the input box any more.
    pub(crate) fn leftover_gone(&self) {
        self.since_enter.lock().pasted = None;
    }

    /// What went in since the last Enter.
    pub(crate) fn since_enter(&self) -> crate::send_check::SinceEnter {
        let since = *self.since_enter.lock();
        crate::send_check::SinceEnter {
            typed: since.typed.map(|at| at.elapsed()),
            pasted: since.pasted.map(|at| at.elapsed()),
            under_way: self.pending_tmux_input(),
            undrawn: self.output_unparsed(),
        }
    }

    pub(crate) fn begin_startup_input(&self) -> crate::startup::PendingInput {
        self.pending_startup.begin()
    }

    /// Whether startup automation can still make another write.
    pub fn pending_startup_input(&self) -> bool {
        self.pending_startup.pending()
    }

    /// Whether the tmux worker has input queued or in flight.
    pub fn pending_tmux_input(&self) -> bool {
        self.tmux_input
            .as_ref()
            .is_some_and(|tmux| tmux.has_pending())
    }

    /// Count tmux writes without a pending-input entry for their operation.
    pub fn untracked_tmux_input_count(&self) -> usize {
        self.tmux_input
            .as_ref()
            .map_or(0, |tmux| tmux.untracked_pending())
    }

    /// Stop startup automation and tmux writes that haven't started.
    /// Returns the number of standalone tmux jobs stopped before dispatch.
    pub fn interrupt_pending_input(&self) -> usize {
        self.suppress_startup();
        self.tmux_input.as_ref().map_or(0, |tmux| tmux.interrupt())
    }

    pub(crate) fn suppress_startup(&self) {
        self.pending_startup.interrupt();
    }

    /// Why startup gave its task up, once.
    pub fn take_task_not_started(&self) -> Option<crate::startup::TaskNotStarted> {
        self.task_not_started.lock().take()
    }

    /// Reopen tmux admission after an abandoned departure.
    pub fn resume_pending_input(&self) {
        if let Some(tmux) = &self.tmux_input {
            tmux.resume_departure();
        }
    }

    /// Whether outside-control input reaches this terminal through tmux.
    pub fn delivers_through_tmux(&self) -> bool {
        self.tmux_input.is_some()
    }

    /// Whether this launch made its tmux session and didn't find it running. `None`
    /// without an answer, as before the session is there. Blocking.
    pub(crate) fn made_its_tmux_session(&self) -> Option<bool> {
        self.tmux_input.as_ref()?.made_since(self.launched)
    }

    /// Whether muxel has tmux pass on the agent's titles, and one has come. The client can
    /// show another session, and then the last title of its own gets old. So such a title
    /// only tells what to show as the status: it proves nothing and names no conversation.
    pub fn titles_are_passed_on(&self) -> bool {
        self.tmux_titles
            .as_ref()
            .is_some_and(|titles| titles.known())
    }

    /// tmux's number (`$3`) for the session this is a client of, once a title has told it.
    /// It stays through a rename, and no other session gets it from the same tmux. When that
    /// tmux ends, so does this client, and the next one learns its number anew.
    pub fn tmux_session_id(&self) -> Option<&str> {
        self.tmux_titles.as_ref()?.id()
    }

    /// Where this screen shows the agent, when it is a client of tmux and tmux has told it.
    pub(crate) fn agent_place(&self) -> PanePlace {
        self.tmux_titles
            .as_ref()
            .map(|titles| titles.place())
            .unwrap_or_default()
    }

    /// Whether what muxel types by itself reaches the agent. In tmux another window, a split
    /// or copy mode can have the keyboard, and nothing is typed then. Where tmux hasn't told,
    /// it is.
    pub fn keys_reach_agent(&self) -> bool {
        match self.agent_place() {
            PanePlace::Here(area) => area.focused,
            PanePlace::Away | PanePlace::Gone => false,
            PanePlace::Unknown => true,
        }
    }

    /// Whether tmux told that the agent has ended, or that its pane went to another session.
    pub fn agent_is_gone(&self) -> bool {
        self.agent_place() == PanePlace::Gone
    }

    /// Whether nothing but the agent is on the screen that muxel reads: without tmux, or while
    /// tmux tells where the agent's pane is.
    pub fn shows_only_the_agent(&self) -> bool {
        !self.delivers_through_tmux() || matches!(self.agent_place(), PanePlace::Here(_))
    }

    /// Whether tmux told that the agent's session has a pane that isn't the agent's. Closing
    /// this terminal can end the session, and with it whatever runs there.
    pub fn has_other_tmux_panes(&self) -> bool {
        self.tmux_titles
            .as_ref()
            .is_some_and(|titles| titles.other_panes())
    }

    pub fn task_tmux_target(&self) -> Option<&Arc<crate::TmuxTaskTarget>> {
        self.tmux_input.as_ref()?.task_target()
    }

    /// The tmux pane id outside-control input goes to, once found.
    pub fn tmux_input_pane(&self) -> Option<String> {
        self.tmux_input.as_ref()?.pinned_pane()
    }

    fn scroll_input_to_bottom(&self) {
        self.set_display_offset(0);
    }

    fn scrolled(&self, returned_to_bottom: bool) {
        self.bump_content();
        // A reply may have finished in scrollback with no more output to
        // wake the status reader once the live prompt is visible again.
        if returned_to_bottom {
            self.trigger_runtime();
        }
    }

    /// Input revision for keys, pastes, and pointer reports sent by this terminal.
    /// Input from another client of the same tmux session is not counted.
    pub fn input_rev(&self) -> u64 {
        self.input_snapshot().0
    }

    /// Input attempts since launch, excluding reported motion with no button held.
    pub fn prompt_input_rev(&self) -> u64 {
        self.prompt_input_rev.load(Ordering::Relaxed)
    }

    /// Hide-time cancellation: old queued input stays invalid after Undo.
    pub fn hold_input(&self) {
        self.input_gate.hold();
        self.submission_pending.store(false, Ordering::Release);
    }

    pub fn resume_input(&self) {
        self.input_gate.resume();
    }

    /// Refuse further actor input and fence what both writers already accepted.
    /// Terminal protocol replies can continue to reach the PTY.
    pub fn hold_for_departure(&self) -> InputFence {
        let hold = || {
            fence_pty(
                &self.writer,
                &self.input_gate,
                &self.input_stop,
                &self.actor_writes,
            )
        };
        let ((pty, loss_at_hold), tmux) = match &self.tmux_input {
            Some(tmux) => tmux.fence_after(hold),
            None => (hold(), None),
        };
        InputFence {
            pty,
            input_closed: self.input_closed.clone(),
            actor_writes: self.actor_writes.clone(),
            loss_at_hold,
            tmux,
        }
    }

    /// Undo the departure hold while preserving any close hold.
    pub fn release_departure(&self) {
        self.input_gate.release_departure();
    }

    pub fn input_epoch(&self) -> u64 {
        self.input_gate.epoch()
    }

    pub fn accepts_input_epoch(&self, epoch: u64) -> bool {
        self.input_gate.accepts(epoch)
    }

    /// Launch-local OSC 133 evidence says the shell is at an idle prompt.
    /// Wrapped PowerShell waits for its own end mark, after its busy checks.
    pub fn shell_at_prompt(&self) -> bool {
        self.shell_prompt.at_prompt()
    }

    /// Pair Windows prompt revisions with a fresh child-process snapshot.
    /// Reread marks after the walk so a changed prompt invalidates it.
    /// Unix keeps its existing prompt/foreground-group interpretation.
    pub fn shell_close_reading(&self) -> ShellCloseReading {
        self.shell_close_reading_in(&ShellCloseCheck::default())
    }

    /// A launch-local view of the marked prompt, its line, and confirmed
    /// child/foreground activity. Only a direct Unix default shell may use
    /// its foreground ownership as a substitute for a prompt mark.
    pub fn shell_close_facts(
        &self,
        check: &ShellCloseCheck,
        prompt_by_foreground: bool,
    ) -> ShellFacts {
        let before = self.shell_prompt.reading();
        let child = self.close_children(check, before);
        #[cfg(test)]
        if let Some(after_probe) = check.after_child_probe {
            after_probe(self, child);
        }
        let term = self.term.lock();
        let processor = self.processor.lock();
        let (marked, progress, typed) = self.shell_prompt.screen_reading();
        let prompt_end = self.prompt_end.lock();
        let screen = TermScreen::new(&term, &processor);
        let line = prompt_end.line(progress, &screen).unwrap_or_else(|| {
            if screen.held
                || term.mode().contains(TermMode::ALT_SCREEN)
                || !prompt_end.caught_up(progress)
            {
                PromptLine::Unchecked
            } else if typed {
                PromptLine::Text
            } else {
                PromptLine::Empty
            }
        });
        ShellFacts {
            reading: ShellReading {
                at_prompt: marked.idle || marked.busy,
                prompt_expected: marked.prompt_expected,
                busy: marked.busy,
                line,
                marks: marked.marks,
            },
            child: if before == marked { child } else { None },
            command_started: marked.command_started,
            prompt_by_foreground: cfg!(unix) && prompt_by_foreground && self.tmux_input.is_none(),
        }
    }

    fn close_children(
        &self,
        check: &ShellCloseCheck,
        #[cfg_attr(not(windows), allow(unused_variables))] reading: ShellCloseReading,
    ) -> Option<bool> {
        if let Some((launch, child)) = check.departure {
            return (self.id == launch).then_some(child).flatten();
        }
        #[cfg(windows)]
        if let Some(expiry) = &check.expiry {
            expiry.children(self.id, reading, Instant::now())
        } else {
            check.windows_children(self, reading)
        }
        #[cfg(unix)]
        {
            self.unix_shell_children()
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
    }

    /// Whether expiry can need a Windows process read for this session.
    pub fn needs_expiry_snapshot(&self) -> bool {
        #[cfg(windows)]
        {
            !matches!(self.launch_work, LaunchWork::Agent | LaunchWork::Job)
                && self.child_pid.zip(self.child_started).is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn shell_close_reading_in(
        &self,
        #[cfg_attr(not(windows), allow(unused_variables))] check: &ShellCloseCheck,
    ) -> ShellCloseReading {
        #[cfg(windows)]
        {
            let mut reading = self.shell_prompt.reading();
            reading.idle = reading.idle && self.close_children(check, reading) == Some(false);
            reading
        }
        #[cfg(not(windows))]
        {
            self.shell_prompt.reading()
        }
    }

    /// [`Self::write_input`] for input the user produced themselves — a key typed
    /// into the pane — so it counts as someone being at this machine.
    pub fn write_user_input(&self, data: &[u8]) {
        self.mark_user_input();
        self.write_input(data);
    }

    /// Note that the user just sent this terminal input themselves: a key, a
    /// paste, a drop, or a click or scroll the program receives. Runners, snippets,
    /// auto-continue and outside control type on their own and never mark it.
    pub fn mark_user_input(&self) {
        *self.last_user_input.lock() = Some(Instant::now());
        self.release_size();
    }

    /// Send pastes that name this machine's files — a clipboard image, copied or
    /// dropped files — to `handler` rather than directly into the PTY, for panes
    /// running on another host that cannot read this machine's files/clipboard.
    pub fn set_local_paste_handler(&self, handler: Option<crate::LocalPasteHandler>) {
        *self.local_paste.lock() = handler;
    }

    pub(crate) fn local_paste_handler(&self) -> Option<crate::LocalPasteHandler> {
        self.local_paste.lock().clone()
    }

    /// Only local refusals cross into the app; valid files/images keep their
    /// synchronous input order relative to the next key.
    pub fn set_path_paste_error_handler(&self, handler: Option<crate::PathPasteErrorHandler>) {
        *self.path_paste_error.lock() = handler;
    }

    pub(crate) fn path_paste_error_handler(&self) -> Option<crate::PathPasteErrorHandler> {
        self.path_paste_error.lock().clone()
    }

    /// Report a refused clipboard text paste on the UI thread.
    pub fn set_text_paste_error_handler(&self, handler: Option<crate::TextPasteErrorHandler>) {
        *self.text_paste_error.lock() = handler;
    }

    pub(crate) fn text_paste_error_handler(&self) -> Option<crate::TextPasteErrorHandler> {
        self.text_paste_error.lock().clone()
    }

    /// When the user last sent this terminal input themselves, if ever.
    pub fn last_user_input(&self) -> Option<Instant> {
        *self.last_user_input.lock()
    }

    fn advance_input(&self, submitted: Option<bool>, affects_prompt: bool) {
        if affects_prompt {
            self.prompt_input_rev.fetch_add(1, Ordering::Relaxed);
        }
        let _ = self
            .input_state
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |state| {
                Some(next_input_state(state, submitted))
            });
    }

    /// Announce that the next input write submits a turn. Call it just before
    /// writing the Enter (or the text ending in one).
    pub fn mark_turn_submitted(&self) {
        if !self.accepts_input_epoch(self.input_epoch()) {
            return;
        }
        let submitted_at = SystemTime::now();
        self.evidence.lock().record_submission(submitted_at);
        self.turn_submitted.store(true, Ordering::Relaxed);
        self.submission_pending.store(true, Ordering::Release);
    }

    /// Explicit prompt submission from a path that supplied the prompt text.
    /// Keyboard Enter alone can select a resume item, even after arrow input.
    pub fn mark_prompt_submitted(&self) {
        if !self.accepts_input_epoch(self.input_epoch()) {
            return;
        }
        let submitted_at = SystemTime::now();
        let mut evidence = self.evidence.lock();
        evidence.record_prompt_submission(submitted_at);
        self.turn_submitted.store(true, Ordering::Relaxed);
        self.submission_pending.store(true, Ordering::Release);
    }

    /// The agent began the turn it was launched with. Nothing was typed for it,
    /// so the input revision and the draft bit stay as they are.
    pub(crate) fn mark_argument_submitted(&self) {
        self.evidence
            .lock()
            .record_prompt_submission(SystemTime::now());
        self.turn_submitted.store(true, Ordering::Relaxed);
        self.trigger_runtime();
    }

    /// Whether any turn was submitted in this launch, in any conversation.
    pub fn has_submitted_turn(&self) -> bool {
        self.turn_submitted.load(Ordering::Relaxed)
    }

    /// Conversation observed before this launch's first submitted turn. None
    /// means no turn was submitted or its recipient was unknown. A later
    /// identity or submission never establishes or transfers that ownership.
    pub fn first_submission_binding(&self) -> Option<u64> {
        self.evidence.lock().first_submission_binding()
    }

    pub(crate) fn initial_unbound_submission(&self) -> bool {
        self.evidence.lock().initial_unbound_submission()
    }

    /// The input revision and draft bit. Ordinary non-empty input writes (keys,
    /// pastes, mouse and wheel reports) advance the revision before writer
    /// admission; fallible submissions commit it after successful admission.
    /// Focus reports and the terminal's own replies to the program don't count.
    /// The draft bit is set
    /// by typed input and cleared by a submission.
    pub fn input_snapshot(&self) -> (u64, bool) {
        let state = self.input_state.load(Ordering::Relaxed);
        (state >> 1, state & 1 != 0)
    }

    #[cfg(test)]
    pub(crate) fn runtime_evidence(&self, cursor: Option<u64>) -> EvidenceRead {
        self.runtime_evidence_at(cursor, SystemTime::now())
    }

    /// Lifecycle evidence for the runtime reducer at wall-clock time `now`:
    /// title edges after `cursor` (`None`: from the current binding's start)
    /// and whether a turn was submitted in the current binding.
    pub(crate) fn runtime_evidence_at(&self, cursor: Option<u64>, now: SystemTime) -> EvidenceRead {
        self.evidence.lock().read_at(cursor, now)
    }

    /// Coalesced lifecycle invalidations for the runtime reducer. Receivers
    /// share this queue; a consumer must reconcile the latest session facts.
    pub fn runtime_events(&self) -> async_channel::Receiver<()> {
        self.runtime_events.clone()
    }

    fn trigger_runtime(&self) {
        let _ = self.runtime_trigger.try_send(());
    }

    /// Paste text into the PTY, honoring bracketed-paste mode (so the program
    /// receives it as a paste, not as typed keystrokes). Shared by the keyboard
    /// shortcut and the mouse copy/paste modes.
    pub fn paste(&self, text: &str) {
        let _ = self.try_paste(text);
    }

    /// Paste text and report admission to the PTY writer. Success does not
    /// confirm that the child consumed the text.
    pub fn try_paste(&self, text: &str) -> std::io::Result<()> {
        self.check_input_gate()?;
        let payload = self.prepare_paste(text)?;
        if !text.is_empty() {
            self.note_keyboard_input(StartupKey::Text);
        }
        self.try_write_typed(&payload, !text.is_empty())
    }

    pub(crate) fn write_paste(&self, text: &str) -> std::io::Result<()> {
        let payload = self.prepare_paste(text)?;
        self.try_write_typed(&payload, !text.is_empty())
    }

    fn prepare_paste(&self, text: &str) -> std::io::Result<Vec<u8>> {
        if let Some(encoded) = self
            .control_paste
            .clipboard(text)
            .map_err(|why| std::io::Error::new(std::io::ErrorKind::InvalidInput, why))?
        {
            return Ok(encoded.into_bytes());
        }
        let payload = if self.is_bracketed_paste() {
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        Ok(payload.into_bytes())
    }

    /// Paste filesystem paths into the PTY (drag-drop / clipboard files).
    ///
    /// Validate the complete batch before writing. Refused filenames never
    /// produce partial input; callers show the error to the user.
    pub fn paste_paths(&self, paths: &[std::path::PathBuf]) -> Result<(), PastePathError> {
        let paths = paths
            .iter()
            .map(|path| path.to_str().ok_or(PastePathError::NonUnicode))
            .collect::<Result<Vec<_>, _>>()?;
        self.paste_path_strings(&paths)
    }

    /// Remote uploads use the same launch target and validation as local files.
    pub fn paste_path_strings(&self, paths: &[&str]) -> Result<(), PastePathError> {
        let text = muxel_core::path_paste::format_paths(self.paste_shell, paths)?;
        if !text.is_empty() {
            self.try_paste(&text)
                .map_err(|_| PastePathError::InputRefused)?;
        }
        Ok(())
    }

    /// Forwarded pointer input preserves the draft latch and scroll position.
    fn write_pointer(&self, data: &[u8], affects_prompt: bool) {
        let mut writer = self.writer.lock();
        if self.check_input_gate().is_err() {
            return;
        }
        if !data.is_empty() {
            self.advance_input(None, affects_prompt);
            let _ = self.shell_prompt.write_pointer(|| {
                writer.write_all(data)?;
                writer.flush()
            });
        }
    }

    /// Write bytes to the PTY without touching the scroll position (used for
    /// non-input writes like focus reports). Like a reply, they also go out while
    /// input is held, as after a close that can be undone.
    fn write_raw(&self, data: &[u8]) {
        let mut writer = self.reply_writer.lock();
        let _ = writer.write_all(data).and_then(|()| writer.flush());
    }

    /// Scroll the viewport by a mouse-wheel delta. `delta_y` is the pixel delta
    /// (positive = up / into scrollback); sub-line remainders are accumulated
    /// across events for smooth trackpad scrolling. `col`/`row` are the 0-based
    /// cell under the pointer, used only when the wheel is forwarded as a mouse
    /// report.
    ///
    /// The notches are dispatched the same three ways every terminal uses: if the
    /// app enabled mouse reporting (opencode, grok, vim-with-mouse) the wheel is
    /// forwarded as a mouse event so the app scrolls itself; on the alternate
    /// screen with alternate-scroll and no mouse reporting (e.g. plain `less`) it
    /// is emulated with cursor-key presses; otherwise it moves through our own
    /// scrollback locally.
    ///
    /// Returns whether anything changed (so the caller can request a repaint).
    pub fn scroll_wheel(&self, delta_y: f32, line_height: f32, col: usize, row: usize) -> bool {
        if line_height <= 0.0 {
            return false;
        }
        let lines = {
            let mut acc = self.scroll_accum.lock();
            *acc += delta_y;
            let lines = (*acc / line_height) as i32;
            if lines != 0 {
                *acc -= lines as f32 * line_height;
            }
            lines
        };
        if lines == 0 {
            return false;
        }
        // Only a person turns the wheel, whichever way it is dispatched below.
        self.mark_user_input();

        // Decide what the wheel means, reading every relevant mode under one lock.
        enum Wheel {
            Scrolled { returned_to_bottom: bool },
            MouseReport { sgr: bool },
            Arrows { app_cursor: bool },
        }
        let action = {
            let mut term = self.term.lock();
            let mode = term.mode();
            if mode.intersects(TermMode::MOUSE_MODE) {
                Wheel::MouseReport {
                    sgr: mode.contains(TermMode::SGR_MOUSE),
                }
            } else if mode.contains(TermMode::ALT_SCREEN)
                && mode.contains(TermMode::ALTERNATE_SCROLL)
            {
                Wheel::Arrows {
                    app_cursor: mode.contains(TermMode::APP_CURSOR),
                }
            } else {
                let in_history = term.grid().display_offset() != 0;
                term.scroll_display(Scroll::Delta(lines));
                Wheel::Scrolled {
                    returned_to_bottom: in_history && term.grid().display_offset() == 0,
                }
            }
        };

        let count = lines.unsigned_abs().min(100) as usize;
        match action {
            Wheel::Scrolled { returned_to_bottom } => self.scrolled(returned_to_bottom),
            Wheel::MouseReport { sgr } => {
                let mut buf = Vec::with_capacity(count * 16);
                for _ in 0..count {
                    push_wheel_report(&mut buf, lines > 0, col, row, sgr);
                }
                self.write_pointer(&buf, true);
            }
            Wheel::Arrows { app_cursor } => {
                // Alternate scroll sends actual keys to the program.
                if self.check_input_gate().is_ok() {
                    self.note_keyboard_input(StartupKey::Navigate);
                }
                let seq: &[u8] = match (lines > 0, app_cursor) {
                    (true, true) => b"\x1bOA", // scroll up → Up arrow
                    (true, false) => b"\x1b[A",
                    (false, true) => b"\x1bOB", // scroll down → Down arrow
                    (false, false) => b"\x1b[B",
                };
                for _ in 0..count {
                    self.write_pointer(seq, true);
                }
            }
        }
        true
    }

    /// The grid size currently applied to the PTY, `(cols, rows)`.
    ///
    /// Worth persisting: a pane that respawns at the size it last had opens its
    /// program *already* at the right size, so nothing has to resize after the first
    /// paint. That matters most for a `tmux attach`, where the session's program has
    /// long since drawn its UI — it repaints only when something prompts it to, so a
    /// late resize leaves the first frame visibly mis-spaced until the user types.
    pub fn size(&self) -> (u16, u16) {
        self.resize.lock().applied
    }

    pub(crate) fn resize_revision(&self) -> u64 {
        self.resize_revision.load(Ordering::Relaxed)
    }

    /// Receives a signal when this terminal gets a new size or the keyboard, from this
    /// call on.
    pub(crate) fn read_now(&self) -> &async_channel::Receiver<()> {
        let _ = self.read_signal.1.try_recv();
        &self.read_signal.1
    }

    /// Whether the console may be waiting for an answer about a new size.
    pub(crate) fn just_resized(&self) -> bool {
        let applied_at = self.resize.lock().applied_at;
        applied_at.is_some_and(|at| at.elapsed() < RESIZE_QUESTION)
    }

    /// Resize the PTY and emulator grid, **debounced**: the requested size must
    /// hold steady for [`RESIZE_SETTLE`] before it's applied, so a burst of
    /// changes from a pane close / divider drag collapses into one resize (one
    /// SIGWINCH) instead of many. Returns `true` while a resize is still
    /// settling — the caller should schedule another frame for *this* view
    /// (`request_animation_frame`, not `window.refresh`) so the pending resize
    /// lands without invalidating every cached terminal.
    #[must_use]
    pub fn resize(&self, cols: u16, rows: u16) -> bool {
        let (cols, rows) = match self.held_size() {
            Some(held) => (held.cols, held.rows),
            None => (cols.max(MIN_COLS), rows.max(1)),
        };
        let mut st = self.resize.lock();
        if st.applied == (cols, rows) {
            st.target = (cols, rows); // drops a size that didn't last
            return false; // already at this size
        }
        if st.target != (cols, rows) {
            self.resize_revision.fetch_add(1, Ordering::Relaxed);
            // New target: start (or restart) the settle window.
            st.target = (cols, rows);
            st.since = Instant::now();
            return true;
        }
        if st.since.elapsed() < RESIZE_SETTLE {
            return true; // same target, still settling
        }
        self.apply_size(&mut st, cols, rows);
        false
    }

    /// Give the PTY (SIGWINCH) and the grid this size together.
    fn apply_size(&self, st: &mut ResizeState, cols: u16, rows: u16) {
        self.grid_size.set(cols, rows);
        if let Some(master) = self.master.inner.lock().as_ref()
            && let Err(error) = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
        {
            log::warn!("could not resize the PTY to {cols}x{rows}: {error:#}");
        }
        let mut term = self.term.lock();
        cut_screen::resize(&mut term, &mut st.cut, cols as usize, rows as usize);
        self.settle_prompt_end(&term, &self.processor.lock());
        drop(term);
        // Another emulator would wrap the lines its own way.
        self.viewers.changed();
        st.applied = (cols, rows);
        st.applied_at = Some(Instant::now());
        let _ = self.read_signal.0.try_send(());
        self.resize_revision.fetch_add(1, Ordering::Relaxed);
        self.bump_content();
        self.trigger_runtime();
    }

    /// Give the terminal the size that a viewer asked for, whatever its pane has
    /// room for, until someone uses it in the pane.
    pub fn hold_size(&self, by: Uuid, cols: u16, rows: u16) {
        let cols = cols.clamp(MIN_COLS, MAX_HELD.0);
        let rows = rows.clamp(1, MAX_HELD.1);
        self.viewers.hold_size(Some(HeldSize { by, cols, rows }));
        let mut st = self.resize.lock();
        st.target = (cols, rows);
        if st.applied != (cols, rows) {
            self.apply_size(&mut st, cols, rows);
        }
    }

    /// The size a viewer asked for, while it lasts.
    pub fn held_size(&self) -> Option<HeldSize> {
        self.viewers.held_size()
    }

    /// Let the pane decide the size again, from its next paint on.
    pub fn release_size(&self) {
        if self.viewers.hold_size(None) {
            self.bump_content();
            self.trigger_runtime();
        }
    }

    #[cfg(test)]
    pub(crate) fn apply_test_resize(&self, cols: u16, rows: u16) {
        assert!(self.resize(cols, rows), "expected a new resize target");
        self.resize.lock().since = Instant::now() - RESIZE_SETTLE;
        assert!(!self.resize(cols, rows), "resize must apply after settling");
    }

    /// Clear the scrollback history (keeps the current screen) and snap the view
    /// to the bottom.
    pub fn clear_scrollback(&self) {
        let mut term = self.term.lock();
        let in_history = term.grid().display_offset() != 0;
        term.grid_mut().clear_history();
        term.scroll_display(Scroll::Bottom);
        self.settle_prompt_end(&term, &self.processor.lock());
        drop(term);
        self.viewers.changed();
        self.scrolled(in_history);
    }

    /// Set the search needle the element highlights (empty string clears it).
    pub fn set_search(&self, needle: &str) {
        let chars: Vec<char> = needle.chars().collect();
        let mut cur = self.search.lock();
        if *cur == chars {
            return;
        }
        *cur = chars;
        drop(cur);
        self.bump_content();
    }

    /// The current search needle (chars), for the element to highlight.
    pub(crate) fn search_needle(&self) -> Vec<char> {
        self.search.lock().clone()
    }

    /// The local working directory the child was spawned in, if any.
    pub fn cwd(&self) -> Option<&std::path::Path> {
        self.cwd.as_deref()
    }

    /// The remote working directory and OS for an SSH pane, if any.
    pub fn remote_cwd(&self) -> Option<&RemoteCwd> {
        self.remote_cwd.as_ref()
    }

    /// Check whether `path` is known to exist as a regular file on the remote
    /// host. Never blocks: returns `Exists`/`Absent` from the TTL cache, or
    /// schedules a background probe (when `allow_probe` is true) and returns
    /// `Pending`.
    pub(crate) fn check_remote_file(
        &self,
        path: &str,
        allow_probe: bool,
        executor: &gpui::BackgroundExecutor,
    ) -> RemoteFileCheck {
        let now = Instant::now();
        let mut cache = self.remote_probes.lock();
        if let Some(&(result, checked_at)) = cache.entries.get(path)
            && RemoteProbeCache::entry_fresh(result, checked_at, now)
        {
            return if result == Some(true) {
                RemoteFileCheck::Exists
            } else {
                RemoteFileCheck::Absent
            };
        }
        if !allow_probe {
            return RemoteFileCheck::Absent;
        }
        let Some(probe) = self.remote_file_probe.clone() else {
            return RemoteFileCheck::Absent;
        };
        if cache.in_flight.contains(path) {
            cache.pending_refresh = true;
            return RemoteFileCheck::Pending;
        }
        if cache.in_flight.len() >= REMOTE_PROBE_MAX_IN_FLIGHT {
            cache.pending_refresh = true;
            return RemoteFileCheck::Pending;
        }
        let target = path.to_string();
        cache.in_flight.insert(target.clone());
        cache.pending_refresh = true;
        drop(cache);

        let probes = self.remote_probes.clone();
        executor
            .spawn(async move {
                let result = (probe.check)(&target);
                probes.lock().record(target, result, Instant::now());
            })
            .detach();
        RemoteFileCheck::Pending
    }

    /// Claim a single-shot waiter to refresh hover when a remote file probe
    /// finishes (or immediately if it already finished before this call).
    pub(crate) fn take_remote_probe_waiter(&self) -> Option<RemoteProbeWaiter> {
        let mut cache = self.remote_probes.lock();
        if !cache.pending_refresh {
            return None;
        }
        cache.pending_refresh = false;
        if cache.in_flight.is_empty() {
            return Some(RemoteProbeWaiter::Ready);
        }
        let (tx, rx) = async_channel::bounded(1);
        cache.waiter = Some(tx);
        Some(RemoteProbeWaiter::Pending(rx))
    }

    /// Run (or read from cache) a background existence check for a fast
    /// `Ctrl`/`Cmd`+click on an uncached remote file path candidate.
    pub(crate) fn probe_remote_file_for_click(
        &self,
        path: String,
        executor: &gpui::BackgroundExecutor,
    ) -> Option<gpui::Task<bool>> {
        let now = Instant::now();
        {
            let cache = self.remote_probes.lock();
            if let Some(&(result, checked_at)) = cache.entries.get(&path)
                && RemoteProbeCache::entry_fresh(result, checked_at, now)
            {
                return (result == Some(true)).then(|| executor.spawn(async { true }));
            }
        }
        let probe = self.remote_file_probe.clone()?;
        let probes = self.remote_probes.clone();
        Some(executor.spawn(async move {
            let result = (probe.check)(&path);
            probes.lock().record(path, result, Instant::now());
            result == Some(true)
        }))
    }

    /// Start discovery once, on the background executor. Both successful and
    /// absent results stay for the session's life; changed remotes take effect
    /// in the next session.
    pub fn load_issue_repo(
        &self,
        executor: &gpui::BackgroundExecutor,
    ) -> &crate::git_remote::IssueRepoLookup {
        self.issue_repo
            .get_or_init(|| crate::git_remote::IssueRepoLookup::new(self.cwd.clone(), executor))
    }

    /// The completed repository lookup, without doing any filesystem work.
    /// Pending lookups and remote panes have no issue source yet.
    pub fn issue_repo(&self) -> Option<&crate::git_remote::IssueRepo> {
        self.issue_repo.get()?.repo()
    }

    /// Where issue links in this session's output come from.
    pub fn issue_sources(&self) -> Vec<crate::links::IssueSource<'_>> {
        self.issue_repo()
            .map(crate::links::IssueSource::Repo)
            .into_iter()
            .collect()
    }

    pub(crate) fn set_hover_modifiers_active(&self, active: bool) {
        self.hover_modifiers_active.store(active, Ordering::Relaxed);
    }

    pub(crate) fn hover_modifiers_active(&self) -> bool {
        self.hover_modifiers_active.load(Ordering::Relaxed)
    }

    /// Refresh once after a hover misses. The lookup can finish between the
    /// hit test and this call, in which case `wait()` returns immediately.
    pub(crate) fn take_issue_hover_lookup(&self) -> Option<crate::git_remote::IssueRepoLookup> {
        let lookup = self.issue_repo.get()?;
        self.issue_hover_wait_spawned
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(lookup.clone())
    }

    /// The ctrl-hovered link span, if any (painted as an underline).
    pub(crate) fn hovered_link(&self) -> Option<HoveredLink> {
        self.hovered_link.lock().clone()
    }

    /// Replace the hovered-link state; returns whether it actually changed (so
    /// callers only repaint on transitions, not every mouse move).
    pub(crate) fn set_hovered_link(&self, link: Option<HoveredLink>) -> bool {
        let mut cur = self.hovered_link.lock();
        if *cur == link {
            return false;
        }
        *cur = link;
        // Link underline is painted live outside the draw-list cache — no gen bump.
        true
    }

    /// Remember the last pointer position over the grid (updated on every move).
    pub(crate) fn set_pointer_hit(&self, hit: Option<PointerHit>) {
        *self.pointer_hit.lock() = hit;
    }

    pub(crate) fn pointer_hit(&self) -> Option<PointerHit> {
        *self.pointer_hit.lock()
    }

    pub(crate) fn set_right_click_copied(&self, copied: bool) {
        self.right_click_copied.store(copied, Ordering::SeqCst);
    }

    pub(crate) fn right_click_copied(&self) -> bool {
        self.right_click_copied.load(Ordering::SeqCst)
    }

    pub(crate) fn take_right_click_copied(&self) -> bool {
        self.right_click_copied.swap(false, Ordering::SeqCst)
    }

    /// Buffer-line indices (negative = history) containing `needle`
    /// (case-insensitive), oldest to newest. Coordinates match the element's
    /// `grid[Line(n)]`, so [`Self::scroll_to_line`] brings one into view.
    pub fn search_match_lines(&self, needle: &str) -> Vec<i32> {
        use alacritty_terminal::index::{Column, Line, Point as GridPoint};
        let needle: Vec<char> = needle.chars().collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let term = self.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let screen = grid.screen_lines() as i32;
        let hist = grid.history_size() as i32;
        let mut out = Vec::new();
        for line in -hist..screen {
            let chars: Vec<char> = (0..cols)
                .map(|c| {
                    grid[GridPoint {
                        line: Line(line),
                        column: Column(c),
                    }]
                    .c
                })
                .collect();
            if crate::search::line_contains(&chars, &needle) {
                out.push(line);
            }
        }
        out
    }

    /// Scroll so buffer `line` (negative = history) is at/near the top of view.
    pub fn scroll_to_line(&self, line: i32) {
        self.set_display_offset((-line).max(0) as usize);
    }

    /// Live `(history_size, display_offset, screen_lines)` — used to lay out the
    /// scrollbar.
    pub fn grid_metrics(&self) -> (usize, usize, usize) {
        let term = self.term.lock();
        let grid = term.grid();
        (
            grid.history_size(),
            grid.display_offset(),
            grid.screen_lines(),
        )
    }

    /// Scroll so exactly `target` history lines sit above the viewport (clamped
    /// to the available history). Drives the draggable scrollbar.
    pub fn set_display_offset(&self, target: usize) {
        let mut term = self.term.lock();
        let target = target.min(term.grid().history_size());
        let cur = term.grid().display_offset();
        let delta = target as i32 - cur as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            drop(term);
            self.scrolled(target == 0);
        }
    }

    pub(crate) fn scrollbar_drag_start(&self, grab: f32) {
        *self.scrollbar_drag.lock() = Some(grab);
    }
    pub(crate) fn scrollbar_drag_end(&self) {
        *self.scrollbar_drag.lock() = None;
    }
    /// The grab offset within the thumb while a scrollbar drag is in progress.
    pub(crate) fn scrollbar_grab(&self) -> Option<f32> {
        *self.scrollbar_drag.lock()
    }

    /// Read the terminal grid for rendering.
    pub(crate) fn with_term<R>(&self, f: impl FnOnce(&Term<MuxelListener>) -> R) -> R {
        let term = self.term.lock();
        f(&term)
    }

    /// Whether the program currently wants its cursor drawn (DECTCEM, `CSI ?25h`
    /// / `?25l`). A TUI hides it while it redraws and shows it again after, so
    /// this flips constantly mid-frame — see the cursor-hide defer in `view.rs`.
    pub(crate) fn cursor_visible(&self) -> bool {
        self.with_term(|term| term.mode().contains(TermMode::SHOW_CURSOR))
    }

    /// Cursor position metadata for the profiler. Terminal contents stay out of
    /// profiler state and logs.
    pub(crate) fn cursor_position(&self) -> (usize, i32) {
        self.with_term(|term| {
            let cursor = term.grid().cursor.point;
            (cursor.column.0, cursor.line.0)
        })
    }

    /// Update the emulator's default cursor shape (from user settings).
    /// Programs that sent DECSCUSR (`CSI Ps SP q`) keep their explicit shape
    /// until they reset with `CSI 0 SP q`.
    pub(crate) fn set_default_cursor_shape(
        &self,
        shape: alacritty_terminal::vte::ansi::CursorShape,
    ) {
        let mut default = self.default_cursor_shape.lock();
        if *default == shape {
            return;
        }
        *default = shape;
        let mut term = self.term.lock();
        self.suppress_title_events.store(true, Ordering::Relaxed);
        term.set_options(term_config_with_cursor(shape));
        term.reset_damage();
        self.suppress_title_events.store(false, Ordering::Relaxed);
    }

    /// Snapshot of the active IME preedit (composing) text, if any.
    pub(crate) fn ime_preedit(&self) -> Option<ImePreedit> {
        self.ime_preedit.lock().clone()
    }

    /// Whether the user is in the middle of a word with an input method.
    pub fn is_composing(&self) -> bool {
        self.ime_preedit.lock().is_some()
    }

    /// Update the active IME preedit text. An empty string clears it.
    /// Returns `true` if the preedit state changed.
    pub fn set_ime_preedit(
        &self,
        text: String,
        selected_range: Option<std::ops::Range<usize>>,
    ) -> bool {
        if text.is_empty() {
            return self.clear_ime_preedit();
        }
        let next = Some(ImePreedit {
            text,
            selected_range,
        });
        let mut slot = self.ime_preedit.lock();
        if *slot == next {
            return false;
        }
        *slot = next;
        true
    }

    /// Clear any active IME preedit text. Returns `true` if one was cleared.
    pub(crate) fn clear_ime_preedit(&self) -> bool {
        self.ime_preedit.lock().take().is_some()
    }

    #[cfg(test)]
    pub(crate) fn cursor_style(&self) -> alacritty_terminal::vte::ansi::CursorStyle {
        self.with_term(|term| term.cursor_style())
    }

    #[cfg(test)]
    pub(crate) fn title_generation(&self) -> u64 {
        self.title_generation.load(Ordering::Relaxed)
    }

    /// The visible screen as text (one row per line, newline-separated). Used for
    /// marker-based agent-status detection (e.g. scanning for "esc to interrupt").
    pub(crate) fn visible_text(&self) -> String {
        self.startup_screen().text
    }

    /// Capture input geometry and modes with the same grid generation. In tmux that's the
    /// agent's own pane, and nothing while tmux shows something else there.
    pub(crate) fn startup_screen(&self) -> crate::startup::Screen {
        self.capture_screen(|_| ())
    }

    /// [`Self::startup_screen`], with the text its program drew dim told apart.
    pub(crate) fn send_screen(&self) -> crate::send_check::SendScreen {
        self.send_screen_in(Self::console_may_hide_modes())
    }

    /// [`Self::send_screen`] in a console that may hide modes, or in one that doesn't.
    pub(crate) fn send_screen_in(&self, may_hide_modes: bool) -> crate::send_check::SendScreen {
        use alacritty_terminal::term::cell::Flags;
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let (mut undimmed, mut row) = (String::new(), 0);
        let mut styled = Vec::new();
        let mut screen = self.capture_screen(|cell| {
            let Some(cell) = cell else {
                undimmed.push('\n');
                row += 1;
                return;
            };
            let dim = cell.flags.contains(Flags::DIM);
            undimmed.push(if dim { ' ' } else { cell.c });
            let plain = !dim
                && cell.fg == Color::Named(NamedColor::Foreground)
                && cell.bg == Color::Named(NamedColor::Background);
            if !plain && styled.last() != Some(&row) {
                styled.push(row);
            }
        });
        // A console that hid this mode would have every direct unforced send refused. The
        // box around the cursor has to be proof enough there. Through tmux on Windows, keep
        // the exception as well so a visible draft stays readable if an older tmux drops
        // paste mode while an editor is open.
        screen.bracketed_paste |= may_hide_modes || (cfg!(windows) && self.delivers_through_tmux());
        crate::send_check::SendScreen {
            screen,
            undimmed,
            styled,
        }
    }

    /// Capture the screen, showing `each` cell in reading order and `None` at
    /// the end of a row.
    fn capture_screen(
        &self,
        mut each: impl FnMut(Option<&alacritty_terminal::term::cell::Cell>),
    ) -> crate::startup::Screen {
        use alacritty_terminal::index::{Column, Line, Point as GridPoint};
        self.with_term(|term| {
            let grid = term.grid();
            let whole = (0..grid.screen_lines(), 0..grid.columns());
            let (rows, cols) = match self.agent_place() {
                PanePlace::Here(area) => cut(area, whole),
                PanePlace::Away | PanePlace::Gone => (0..0, 0..0),
                PanePlace::Unknown => whole,
            };
            let mut s = String::with_capacity(rows.len() * (cols.len() + 1));
            for row in rows.clone() {
                for col in cols.clone() {
                    let cell = &grid[GridPoint {
                        line: Line(row as i32),
                        column: Column(col),
                    }];
                    s.push(cell.c);
                    each(Some(cell));
                }
                s.push('\n');
                each(None);
            }
            // A split has the cursor while it has the focus.
            let cursor = usize::try_from(grid.cursor.point.line.0)
                .ok()
                .map(|row| (row, grid.cursor.point.column.0))
                .filter(|(row, col)| rows.contains(row) && cols.contains(col))
                .map(|(row, col)| (row - rows.start, col - cols.start));
            crate::startup::Screen {
                text: s,
                cursor_column: cursor.map_or(0, |(_, col)| col),
                cursor_row: cursor.map_or(-1, |(row, _)| row as i32),
                cursor_visible: cursor.is_some() && term.mode().contains(TermMode::SHOW_CURSOR),
                // tmux has the mode of the pane with the focus here.
                bracketed_paste: cursor.is_none()
                    || term.mode().contains(TermMode::BRACKETED_PASTE),
            }
        })
    }

    /// The last `max_lines` rows of the buffer — scrollback as well as screen — as
    /// text, with soft-wrapped rows rejoined into the lines they were written as.
    /// Used by read-aloud, whose reply has often scrolled off the top of the screen.
    /// In tmux, which keeps the scrollback to itself, those of the agent's own pane.
    pub(crate) fn recent_text(&self, max_lines: usize) -> String {
        self.with_term(|term| {
            let grid = term.grid();
            match self.agent_place() {
                PanePlace::Here(area) => {
                    let (rows, cols) = cut(area, (0..grid.screen_lines(), 0..grid.columns()));
                    let first = rows.start.max(rows.end.saturating_sub(max_lines));
                    rows_text(grid, first as i32..rows.end as i32, cols)
                }
                PanePlace::Away | PanePlace::Gone => String::new(),
                PanePlace::Unknown => last_rows_text(grid, max_lines),
            }
        })
    }

    /// The same as the user sees it: in tmux also what is beside the agent or in front of it.
    pub(crate) fn client_text(&self, max_lines: usize) -> String {
        self.with_term(|term| last_rows_text(term.grid(), max_lines))
    }

    /// Whether the user sees nothing at all here, also no other tmux window.
    pub(crate) fn is_blank(&self) -> bool {
        self.with_term(|term| {
            let grid = term.grid();
            last_rows_text(grid, grid.screen_lines()).trim().is_empty()
        })
    }

    /// Mutate the terminal (e.g. to update the text selection).
    pub(crate) fn with_term_mut<R>(&self, f: impl FnOnce(&mut Term<MuxelListener>) -> R) -> R {
        let mut term = self.term.lock();
        let out = f(&mut term);
        drop(term);
        // Selection / other visual mutations go through here.
        self.bump_content();
        out
    }

    /// The currently-selected text, if any.
    pub fn selection_to_string(&self) -> Option<String> {
        self.term.lock().selection_to_string()
    }

    /// Clear any active text selection. Returns whether there was one (so the
    /// caller can skip a repaint when nothing visually changed).
    pub fn clear_selection(&self) -> bool {
        let mut term = self.term.lock();
        let had = term.selection.is_some();
        term.selection = None;
        drop(term);
        if had {
            self.bump_content();
        }
        had
    }

    pub(crate) fn start_selecting(&self) {
        self.selecting.store(true, Ordering::Relaxed);
    }
    pub(crate) fn stop_selecting(&self) {
        self.selecting.store(false, Ordering::Relaxed);
    }
    pub(crate) fn is_selecting(&self) -> bool {
        self.selecting.load(Ordering::Relaxed)
    }

    /// Whether the app has enabled DECCKM (application cursor keys).
    pub fn is_app_cursor_mode(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether the app has enabled bracketed paste mode.
    pub fn is_bracketed_paste(&self) -> bool {
        self.term.lock().mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Report a focus change to the PTY (CSI I / CSI O), but only if the running
    /// program requested focus reporting (DECSET 1004). Lets agents like Claude
    /// know whether their pane is the one the user is looking at.
    pub fn report_focus(&self, focused: bool) {
        self.focused.store(focused, Ordering::Relaxed);
        if focused {
            let _ = self.read_signal.0.try_send(());
        }
        if self.term.lock().mode().contains(TermMode::FOCUS_IN_OUT) {
            // Raw write: a focus report must not yank the viewport to the bottom
            // (e.g. clicking a scrolled-up pane to read its history).
            self.write_raw(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// Whether the UI currently treats this terminal as focused (for paint/drain budget).
    pub fn is_focused(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }

    /// The most recent OSC title, if any.
    pub fn title(&self) -> Option<String> {
        self.title.lock().clone()
    }

    /// Feed PTY bytes through the production parser from the developer title
    /// probe. Product code should let `TerminalView` drain output instead.
    #[doc(hidden)]
    pub fn process_probe_output(&self, data: &[u8]) {
        self.process_output(data);
    }

    /// Latest OSC title plus its change generation. Unlike [`Self::title`], this
    /// lets lifecycle consumers observe a ResetTitle or a repeated title event.
    pub fn title_snapshot(&self) -> (u64, Option<String>) {
        (
            self.title_generation.load(Ordering::Relaxed),
            self.title.lock().clone(),
        )
    }

    /// [`Self::title_snapshot`] as proof of what the agent did, which one that muxel has tmux
    /// pass on is not ([`Self::titles_are_passed_on`]).
    pub(crate) fn title_as_proof(&self) -> (u64, Option<String>) {
        if self.titles_are_passed_on() {
            return (0, None);
        }
        self.title_snapshot()
    }

    /// Age of the latest title event. Title-derived lifecycle claims must expire
    /// rather than treating a cached spinner frame as permanent Working.
    pub fn title_age(&self) -> Option<Duration> {
        self.title_changed_at.lock().as_ref().map(Instant::elapsed)
    }

    #[cfg(test)]
    pub(crate) fn set_title_age_for_test(&self, age: Duration) {
        *self.title_changed_at.lock() = Some(Instant::now() - age);
    }

    /// The running TUI switched provider conversations at some instant in
    /// `[from, to]` (one instant when the report carries its own time), as
    /// reported out of band: a session hook's record or a registry row, read on
    /// a later tick. Its clock can't be ordered exactly against PTY output, so
    /// a new binding begins with an ambiguity window around the switch. The
    /// current title stays as level state unless it was read before the switch
    /// could have happened (the next OSC title repopulates it), and the bell is
    /// cleared. Output read inside the window forms no completion edge and
    /// rings no bell; the reducer waits for evidence read after it.
    pub fn provider_switched(&self, from: SystemTime, to: SystemTime) {
        self.provider_switched_at(from, to, SystemTime::now());
    }

    pub(crate) fn provider_switched_at(
        &self,
        from: SystemTime,
        to: SystemTime,
        learned_at: SystemTime,
    ) {
        // A sequence begun before this boundary cannot become a new binding's
        // report just because its terminator arrives in a later PTY read.
        self.program_status_generation
            .fetch_add(1, Ordering::AcqRel);
        let evidence = &mut *self.evidence.lock();
        let switch = evidence.switch_binding(from, to, learned_at);
        self.program_status
            .lock()
            .adopt_binding(evidence.binding_rev());
        if switch.bell {
            self.bell.store(false, Ordering::Relaxed);
        }
        if switch.title && self.title.lock().take().is_some() {
            self.title_generation.fetch_add(1, Ordering::Relaxed);
            *self.title_changed_at.lock() = Some(Instant::now());
        }
        // The reducer's screen facts reset with the binding; a new content
        // generation makes it recapture them.
        self.bump_content();
        self.trigger_runtime();
    }

    /// Latest provider-owned OSC session hint retained across ordinary title
    /// changes. Muxel resolves and validates it before adopting the identity.
    pub fn session_id_hint(&self) -> Option<String> {
        self.session_id_hint.lock().clone()
    }

    /// Where the Codex that this launch gave a task keeps its conversations.
    pub(crate) fn codex_sessions(&self) -> Option<&std::path::Path> {
        self.codex_sessions.as_deref()
    }

    /// Whether the program is in conversation `id`, by its title, which for Codex
    /// names the thread it has open. `None` when the title names no thread, or
    /// is only about to name this one. A title naming another thread counts at
    /// once, also while a synchronized update still holds it back from
    /// [`Self::title`]: the program-status observer has read it by then.
    pub fn title_in_conversation(&self, id: &str) -> Option<bool> {
        let title = self.title.lock().clone();
        let titled = thread_names(id, title.as_deref().and_then(session_thread_field)?);
        let observed = self.program_status.lock().in_conversation(id)?;
        (titled || !observed).then_some(titled && observed)
    }

    /// Revision of the provider conversation bound to this live PTY launch.
    pub fn binding_revision(&self) -> u64 {
        self.evidence.lock().binding_rev()
    }

    /// Whether the program has been in no conversation since its launch but the one
    /// it's in, so that nothing on its screen is from another.
    pub fn in_first_conversation(&self) -> bool {
        self.evidence.lock().in_first_conversation()
    }

    /// Whether confirmation still observes the conversation that received its paste.
    pub fn prompt_binding_is_current(&self, captured: u64) -> bool {
        self.evidence.lock().prompt_binding_is_current(captured)
    }

    /// The embedder owns vte's synchronized-update timeout. The view uses this
    /// deadline to revisit a title/report held by a BSU without more PTY bytes.
    pub(crate) fn program_status_sync_deadline(&self) -> Option<Instant> {
        self.processor.lock().sync_timeout().sync_timeout()
    }

    fn flush_expired_sync_locked(
        &self,
        term: &mut Term<MuxelListener>,
        processor: &mut Processor,
        clock: &mut OutputReadClock,
    ) -> bool {
        let Some(deadline) = processor.sync_timeout().sync_timeout() else {
            return false;
        };
        if Instant::now() < deadline {
            return false;
        }
        self.evidence
            .lock()
            .begin_read(clock.effective_at(SystemTime::now()));
        processor.stop_sync(term);
        clock.sync_since = None;
        clock.next_sync_since = None;
        self.evidence.lock().end_read();
        profile::sync_expired();
        true
    }

    fn flush_expired_program_status_sync(&self) {
        let mut term = self.term.lock();
        let mut processor = self.processor.lock();
        let mut clock = self.read_clock.lock();
        if self.flush_expired_sync_locked(&mut term, &mut processor, &mut clock) {
            self.settle_prompt_end(&term, &processor);
            self.serve_viewers_locked(&mut term, &processor);
            self.bump_content();
            self.trigger_runtime();
        }
    }

    /// The program's latest root OSC 7501 report as `(revision, progress,
    /// msg)`: the revision changes with every report, so a caller can tell a
    /// new report from one it has seen.
    pub fn program_progress(&self) -> Option<(u64, Option<u8>, Option<String>)> {
        let snapshot = self.program_status_snapshot();
        let root = snapshot.root?;
        Some((
            snapshot.revision,
            root.progress,
            root.msg.as_deref().map(str::to_string),
        ))
    }

    pub(crate) fn program_status_snapshot(&self) -> ProgramStatusSnapshot {
        self.flush_expired_program_status_sync();
        // A synchronized update may have supplied a new UUID title while VTE
        // still holds its callback. The observer is then ahead of #91.
        // The listener takes hint before evidence for a title callback. Keep
        // that order here when recovering from an over-budget title.
        let hint_thread = self
            .session_id_hint
            .lock()
            .as_deref()
            .and_then(session_thread_field)
            .and_then(ThreadKey::from_field);
        let binding_rev = self.evidence.lock().binding_rev();
        let mut status = self.program_status.lock();
        if status.binding_revision > binding_rev {
            return status.launch_facts();
        }
        if status.binding_revision < binding_rev {
            // An overlong title can be rejected by the observer's OSC budget
            // while alacritty still emits it. The listener proves a newer
            // binding; retire old PSP facts and accept later fresh reports.
            status.recover_binding(binding_rev, hint_thread);
        }
        status.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_program_status(&self, wire: &[u8]) {
        self.process_output(wire);
        self.trigger_runtime();
    }

    /// PID of the process attached directly to this PTY. On Windows agent
    /// launchers may insert a PowerShell/cmd wrapper; provider processes remain
    /// descendants of this PID.
    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// Whether Windows still associates this PID with the exact child we launched.
    pub fn owns_windows_child_pid(&self) -> bool {
        #[cfg(windows)]
        {
            self.child_pid
                .zip(self.child_started)
                .is_some_and(|(pid, started)| crate::shell_process::started(pid) == Some(started))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// The per-process memory limit, in bytes, this pane's local processes
    /// actually run under. `None` when the pane has none: none was asked for,
    /// or Windows couldn't apply it (logged at launch), or not on Windows.
    #[cfg(windows)]
    pub fn memory_limit(&self) -> Option<u64> {
        self.pane_job
            .as_ref()
            .map(crate::pane_job::PaneJob::limit_bytes)
    }

    #[cfg(not(windows))]
    pub fn memory_limit(&self) -> Option<u64> {
        None
    }

    /// Processes in this pane that reached its memory limit since the last
    /// call, once each is ready to report (see [`crate::MemoryLimitHit`]).
    /// Windows reports these on a best-effort basis, so one can be missing.
    #[cfg(windows)]
    pub fn take_memory_limit_hits(&self) -> Vec<crate::MemoryLimitHit> {
        self.pane_job
            .as_ref()
            .map(|job| job.take_hits(Instant::now()))
            .unwrap_or_default()
    }

    #[cfg(not(windows))]
    pub fn take_memory_limit_hits(&self) -> Vec<crate::MemoryLimitHit> {
        Vec::new()
    }

    #[cfg(all(test, windows))]
    pub(crate) fn pane_job(&self) -> Option<&crate::pane_job::PaneJob> {
        self.pane_job.as_ref()
    }

    /// Drain the OSC-52 copies parsed since the last call. The view lands them
    /// on the system clipboard (this crate has no gpui context of its own here).
    pub(crate) fn take_clipboard_stores(&self) -> Vec<(ClipboardType, String)> {
        std::mem::take(&mut *self.clipboard_store.lock())
    }

    /// Replace the palette color queries are answered from — pushed by the view
    /// whenever the app theme (re)applies, so answers track what's painted.
    pub(crate) fn set_palette(&self, palette: TerminalPalette) {
        *self.palette.lock() = palette;
        self.bump_content();
    }

    /// Consume the "bell rang" edge.
    pub fn take_bell(&self) -> bool {
        self.bell.swap(false, Ordering::Relaxed)
    }

    /// Whether the bell has rung (non-consuming).
    pub fn has_bell(&self) -> bool {
        self.bell.load(Ordering::Relaxed)
    }

    /// A latched notification may survive later work. Read the PTY evidence
    /// even when the pane is hidden and the UI drain is behind.
    pub fn bell_is_current(&self) -> bool {
        self.has_bell() && self.bell_after_text.load(Ordering::Acquire)
    }

    /// Clear the bell (e.g. once the user focuses the pane).
    pub fn clear_bell(&self) {
        self.bell.store(false, Ordering::Relaxed);
        self.trigger_runtime();
    }

    #[cfg(test)]
    pub(crate) fn set_idle_for_test(&self, idle: Duration) {
        *self.last_output.lock() = Instant::now() - idle;
    }

    /// Time since output was last processed (for idle detection), not counting
    /// status bar repaints.
    pub fn idle_for(&self) -> Duration {
        self.last_output.lock().elapsed()
    }

    /// Whether the child owns the foreground group, has no children in its own
    /// session and still runs its original executable or another interactive
    /// shell it exec'd into. Background jobs and other
    /// executable changes keep the pane busy even if its prompt marks remain.
    /// A child in a session of its own, on a terminal of its own, such as
    /// zsh's zpty worker, doesn't count. Used to skip the close confirmation
    /// for an untouched shell pane.
    ///
    /// `false` when it can't be determined — no foreground group, an unknown child
    /// pid, an unverified executable, a failed child lookup, or no `tcgetpgrp`
    /// — so callers stay safe and confirm as usual.
    pub fn is_idle_foreground(&self) -> bool {
        #[cfg(unix)]
        {
            self.unix_shell_children() == Some(false)
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    #[cfg(unix)]
    fn unix_shell_children(&self) -> Option<bool> {
        let pid = self.child_pid?;
        let foreground = || {
            self.master
                .inner
                .lock()
                .as_ref()?
                .process_group_leader()
                .filter(|&group| group > 0)
        };
        unix_foreground_children(pid as libc::pid_t, foreground, || {
            if self.child_identity.as_ref()?.is_shell(pid)? {
                crate::process_tree_unix::shell_has_session_children(pid)
            } else {
                Some(true)
            }
        })
    }

    /// Kill the child process. On Unix this sends SIGHUP, at most once per
    /// child: a later `kill`, the session's Drop and the reader skip theirs.
    pub fn kill(&self) {
        #[cfg(unix)]
        if self.output_queue.child_hangup.claim() {
            let _ = self.killer.lock().kill();
        }
        #[cfg(not(unix))]
        let _ = self.killer.lock().kill();
    }

    /// Whether the child enabled any mouse-reporting mode (clicks / drag / motion).
    /// When true, left-clicks should be forwarded as mouse reports instead of
    /// starting a local text selection (unless Shift is held).
    pub fn mouse_reporting(&self) -> bool {
        self.term.lock().mode().intersects(TermMode::MOUSE_MODE)
    }

    /// Whether motion events should be reported (any-event or cell-motion / drag).
    pub fn mouse_motion_reporting(&self) -> bool {
        self.term
            .lock()
            .mode()
            .intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG)
    }

    /// Send a mouse button press/release at 0-based cell (`col`, `row`).
    /// `button`: 0 left, 1 middle, 2 right.
    #[allow(clippy::too_many_arguments)]
    pub fn report_mouse_button(
        &self,
        col: usize,
        row: usize,
        button: u8,
        pressed: bool,
        shift: bool,
        alt: bool,
        control: bool,
    ) {
        let sgr = self.term.lock().mode().contains(TermMode::SGR_MOUSE);
        let mods = (if shift { 4 } else { 0 })
            + (if alt { 8 } else { 0 })
            + (if control { 16 } else { 0 });
        let mut buf = Vec::with_capacity(24);
        push_mouse_report(&mut buf, button + mods, col, row, pressed, sgr);
        self.mark_user_input();
        self.write_pointer(&buf, true);
        // Remember an outstanding press so the matching release is guaranteed.
        self.mouse_pressed_button.store(
            if pressed { button } else { NO_MOUSE_PRESS },
            Ordering::Relaxed,
        );
    }

    /// The button (0/1/2) whose press was forwarded and not yet released, if any.
    /// The mouse-up handler uses this to always send the release.
    pub fn mouse_press_pending(&self) -> Option<u8> {
        match self.mouse_pressed_button.load(Ordering::Relaxed) {
            NO_MOUSE_PRESS => None,
            b => Some(b),
        }
    }

    /// Send a mouse motion event. `button` is None for hover or the held button's
    /// terminal code (0/1/2 for left/middle/right, 3 for an unencoded button).
    #[allow(clippy::too_many_arguments)]
    pub fn report_mouse_motion(
        &self,
        col: usize,
        row: usize,
        button: Option<u8>,
        shift: bool,
        alt: bool,
        control: bool,
    ) {
        let (sgr, base) = {
            let term = self.term.lock();
            let mode = term.mode();
            if !mode.intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG) {
                return;
            }
            // Drag-only mode reports motion with an encodable button.
            let code = button.unwrap_or(NO_BUTTON_CODE);
            if mode.contains(TermMode::MOUSE_DRAG)
                && !mode.contains(TermMode::MOUSE_MOTION)
                && code == NO_BUTTON_CODE
            {
                return;
            }
            let sgr = mode.contains(TermMode::SGR_MOUSE);
            (sgr, 32 + code)
        };
        let mods = (if shift { 4 } else { 0 })
            + (if alt { 8 } else { 0 })
            + (if control { 16 } else { 0 });
        let mut buf = Vec::with_capacity(24);
        // Motion is always "press" encoding in SGR (`M`).
        push_mouse_report(&mut buf, base + mods, col, row, true, sgr);
        self.mark_user_input();
        self.write_pointer(&buf, button.is_some());
    }
}

/// Whether a batch of output only redrew a status bar: it changed the screen's
/// top or bottom row and nothing else, while the cursor and its own row were
/// left as they were. `damaged` is the batch's damaged rows, which always
/// include `cursor_line`. That is how tmux (or screen) repaints its status line
/// when the clock moves, so the batch says nothing about the program running
/// inside.
fn redraws_only_a_status_bar(damaged: &[i32], screen_lines: i32, cursor_line: i32) -> bool {
    let mut others = damaged
        .iter()
        .filter(|&&line| line != cursor_line)
        .peekable();
    others.peek().is_some() && others.all(|&line| line == 0 || line == screen_lines - 1)
}

/// Append one mouse-wheel report — button 64 (scroll up) / 65 (scroll down) — at
/// the 0-based cell (`col`, `row`), in SGR (1006) or legacy X10 encoding. Wheel
/// events are press-only (no release), so the SGR form always ends in `M`.
fn push_wheel_report(buf: &mut Vec<u8>, up: bool, col: usize, row: usize, sgr: bool) {
    let cb = if up { 64 } else { 65 };
    push_mouse_report(buf, cb, col, row, true, sgr);
}

/// Encode one mouse event at 0-based (`col`, `row`) with SGR or X10 encoding.
fn push_mouse_report(
    buf: &mut Vec<u8>,
    button: u8,
    col: usize,
    row: usize,
    pressed: bool,
    sgr: bool,
) {
    if sgr {
        // ESC [ < Cb ; Cx ; Cy M/m   (1-based coordinates)
        let c = if pressed { 'M' } else { 'm' };
        buf.extend_from_slice(format!("\x1b[<{};{};{}{c}", button, col + 1, row + 1).as_bytes());
    } else {
        // ESC [ M  Cb+32  Cx+32  Cy+32   (1-based coords, classic 223-cell ceiling)
        // Release uses button 3 in normal encoding.
        let cb = if pressed { button } else { 3 };
        let enc = |v: usize| -> u8 { ((v + 1).min(223) + 32) as u8 };
        buf.extend_from_slice(&[0x1b, b'[', b'M', cb.saturating_add(32), enc(col), enc(row)]);
    }
}

/// The `--version` output of the Codex a launch runs, from
/// [`crate::codex_version`]: asked once per executable, on its own thread.
#[cfg(windows)]
fn codex_control_version(program: &str) -> Option<String> {
    let program = literal_program_for_spawn(program).ok()?;
    crate::codex_version::version(
        std::path::Path::new(&program),
        crate::codex_version::LAUNCH_WAIT,
    )
}

#[cfg(not(windows))]
fn codex_control_version(_program: &str) -> Option<String> {
    None
}

/// Resolve a literal launch without permitting a batch interpreter to reparse
/// argv. Windows npm Codex wrappers resolve to their packaged native executable.
pub fn literal_program_for_spawn(program: &str) -> anyhow::Result<String> {
    #[cfg(windows)]
    let path = std::path::Path::new(program);
    #[cfg(windows)]
    let resolved = if path.is_file()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com"))
    {
        program.to_string()
    } else {
        resolve_program_for_spawn(program)
    };
    #[cfg(not(windows))]
    let resolved = resolve_program_for_spawn(program);
    #[cfg(windows)]
    let resolved = {
        // Resolution can return a relative PATH entry. Persist an absolute target
        // so neither the PTY cwd nor a later PATH change can choose another file.
        let path = std::path::absolute(&resolved)?;
        path.to_string_lossy().into_owned()
    };
    validate_literal_program(&resolved)?;
    Ok(resolved)
}

fn validate_literal_program(program: &str) -> Result<()> {
    #[cfg(windows)]
    {
        anyhow::ensure!(
            !is_windows_batch_program(program),
            "literal argv cannot run Windows batch script '{program}'; choose its native executable or use --preset"
        );
        let path = std::path::Path::new(program);
        anyhow::ensure!(
            path.is_absolute() && path.is_file(),
            "literal executable '{program}' must be an existing absolute native executable"
        );
    }
    #[cfg(not(windows))]
    let _ = program;
    Ok(())
}

/// Resolve `program` to a path CreateProcess can launch on Windows.
///
/// portable-pty's PATH search prefers an extension-less file over PATHEXT
/// (`.exe`/`.cmd`). npm puts a Unix `#!/bin/sh` shim at that name, so agents
/// like Codex fail with os error 193 ("%1 is not a valid Win32 application").
/// Prefer PATHEXT matches and skip shebang scripts; leave non-Windows alone.
pub fn resolve_program_for_spawn(program: &str) -> String {
    #[cfg(not(windows))]
    {
        program.to_string()
    }
    #[cfg(windows)]
    {
        resolve_program_for_spawn_windows(program)
    }
}

/// What a Windows batch file's runner refuses in an argument (`BATCH_RUNNER`).
pub const BATCH_SYNTAX: [char; 9] = ['"', '%', '&', '|', '<', '>', '^', '\r', '\n'];

/// CreateProcessW takes 32,767 UTF-16 units in all; the rest is left for what
/// muxel adds as it spawns.
#[cfg(windows)]
const MAX_COMMAND_UNITS: usize = 31_000;

/// The length of a Windows command line, estimated on the high side: quoting
/// can double a quote or a backslash.
#[cfg(windows)]
fn command_line_units<'a>(args: impl Iterator<Item = &'a str>) -> usize {
    args.map(|arg| {
        let doubled = arg.bytes().filter(|byte| b"\"\\".contains(byte)).count();
        arg.encode_utf16().count() + doubled + 3
    })
    .sum()
}

/// Why Windows can't start a program with the arguments it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMisfit {
    /// It is a batch file, and an argument holds [`BATCH_SYNTAX`].
    BatchSyntax,
    /// It is a batch file, whose whole command line cmd.exe limits to 8,191.
    BatchLength,
    Length,
}

/// How complete the arguments given to [`launch_misfit`] are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchArgs {
    /// Before the pane exists: muxel adds a few more as it starts.
    Planned,
    Final,
}

/// Whether starting `program` with `args` is sure to fail. Never, elsewhere
/// than on Windows: the limits there are far above what a pane is given.
pub fn launch_misfit(program: &str, args: &[String], stage: LaunchArgs) -> Option<LaunchMisfit> {
    #[cfg(windows)]
    {
        let program = resolve_program_for_spawn(program);
        let units = command_line_units(
            std::iter::once(program.as_str()).chain(args.iter().map(String::as_str)),
        );
        if !is_windows_batch_program(&program) {
            return (units > MAX_COMMAND_UNITS).then_some(LaunchMisfit::Length);
        }
        // npm's shim builds a second command line, with the longer path of the
        // script it runs, so a planned launch leaves room for that as well.
        let limit = match stage {
            LaunchArgs::Planned => 7_000,
            LaunchArgs::Final => 8_100,
        };
        if args.iter().any(|arg| arg.contains(BATCH_SYNTAX)) {
            Some(LaunchMisfit::BatchSyntax)
        } else {
            (units > limit).then_some(LaunchMisfit::BatchLength)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (program, args, stage);
        None
    }
}

/// Hook configuration contains JSON and must never cross cmd.exe reparsing.
pub fn muse_config_supported(program: &str) -> bool {
    #[cfg(windows)]
    {
        !is_windows_batch_program(&resolve_program_for_spawn(program))
    }
    #[cfg(not(windows))]
    {
        let _ = program;
        true
    }
}

thread_local! {
    static SPAWNING_PROGRAM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether `target` is logging while this thread starts a program. On Windows
/// the PTY library logs the whole command line when that fails, with any task or
/// system prompt in it; muxel logs the reason itself.
pub fn log_quotes_command_line(target: &str) -> bool {
    target == "portable_pty::win::psuedocon" && SPAWNING_PROGRAM.get()
}

struct ProgramSpawn;

impl ProgramSpawn {
    fn begin() -> Self {
        SPAWNING_PROGRAM.set(true);
        Self
    }
}

impl Drop for ProgramSpawn {
    fn drop(&mut self) {
        SPAWNING_PROGRAM.set(false);
    }
}

/// Where a Codex started by `builder` keeps its conversations.
fn codex_sessions_dir(builder: &CommandBuilder) -> Option<std::path::PathBuf> {
    let var = |name: &str| builder.get_env(name).filter(|value| !value.is_empty());
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let codex_home = match var("CODEX_HOME") {
        Some(moved) => std::path::PathBuf::from(moved),
        None => std::path::Path::new(var(home)?).join(".codex"),
    };
    Some(codex_home.join("sessions"))
}

#[derive(Debug)]
pub(crate) struct StartupLaunchCancelled;

impl std::fmt::Display for StartupLaunchCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("startup prompt cancelled before launching the child")
    }
}

impl std::error::Error for StartupLaunchCancelled {}

fn command_builder_for_spawn(program: &str, args: &[String]) -> CommandBuilder {
    #[cfg(not(windows))]
    {
        let mut builder = CommandBuilder::new(program);
        for arg in args {
            builder.arg(arg);
        }
        builder
    }
    #[cfg(windows)]
    {
        if !is_windows_batch_program(program) {
            let mut builder = CommandBuilder::new(program);
            for arg in args {
                builder.arg(arg);
            }
            return builder;
        }

        // CreateProcess cannot execute batch files, and cmd.exe reparses a
        // reconstructed command string (`%*`, quotes, and metacharacters).
        // Keep the public PATH target, but move each original argv token
        // through child-only environment slots. Batch files still require a
        // final cmd.exe parse, so reject metacharacters that cmd can reinterpret
        // instead of silently launching a different command.
        const BATCH_RUNNER: &str = concat!(
            "$program = $env:MUXEL_BATCH_PROGRAM; ",
            "$argv = @(for ($i = 0; $i -lt [int]$env:MUXEL_BATCH_ARG_COUNT; $i++) { ",
            "$value = [Environment]::GetEnvironmentVariable(('MUXEL_BATCH_ARG_' + $i)); ",
            "if ($null -eq $value) { '' } else { $value } }); ",
            "$unsafe = [char[]]'\"%&|<>^' + [char[]]([char]13,[char]10); ",
            "if ($argv | Where-Object { $_.IndexOfAny($unsafe) -ge 0 }) { ",
            "[Console]::Error.WriteLine('muxel: batch-file arguments contain characters cmd.exe can reinterpret'); exit 2 }; ",
            "Remove-Item Env:MUXEL_BATCH_PROGRAM,Env:MUXEL_BATCH_ARG_COUNT -ErrorAction SilentlyContinue; ",
            "for ($i = 0; $i -lt $argv.Count; $i++) { ",
            "Remove-Item ('Env:MUXEL_BATCH_ARG_' + $i) -ErrorAction SilentlyContinue }; ",
            "$invoke_argv = @($argv | ForEach-Object { ",
            "if ($_.Length -eq 0) { '\"\"' } else { $_ } }); ",
            "& $program @invoke_argv; ",
            "if ($null -eq $LASTEXITCODE) { exit 1 }; exit $LASTEXITCODE"
        );
        let encoded_runner = {
            use base64::Engine;
            let bytes = BATCH_RUNNER
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>();
            base64::engine::general_purpose::STANDARD.encode(bytes)
        };
        let mut builder = CommandBuilder::new("powershell.exe");
        builder.arg("-NoLogo");
        builder.arg("-NoProfile");
        builder.arg("-NonInteractive");
        builder.arg("-EncodedCommand");
        builder.arg(encoded_runner);
        apply_windows_batch_runner_env(&mut builder, program, args);
        builder
    }
}

#[cfg(windows)]
fn is_windows_batch_program(program: &str) -> bool {
    std::path::Path::new(program)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn apply_windows_batch_runner_env(builder: &mut CommandBuilder, program: &str, args: &[String]) {
    #[cfg(not(windows))]
    let _ = (builder, program, args);
    #[cfg(windows)]
    if is_windows_batch_program(program) {
        builder.env("MUXEL_BATCH_PROGRAM", program);
        builder.env("MUXEL_BATCH_ARG_COUNT", args.len().to_string());
        for (index, arg) in args.iter().enumerate() {
            builder.env(format!("MUXEL_BATCH_ARG_{index}"), arg);
        }
    }
}

#[cfg(windows)]
fn resolve_program_for_spawn_windows(program: &str) -> String {
    use std::path::{Path, PathBuf};

    fn prefer_packaged_codex(path: PathBuf) -> PathBuf {
        if path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("muse"))
            && is_windows_batch_program(&path.to_string_lossy())
            && let Some(parent) = path.parent()
            && let Ok(version) = std::fs::read_to_string(parent.join(".muse-version"))
            && let Some(name) = muxel_core::muse::native_binary_name(version.trim())
        {
            let native = parent.join(name);
            if native.is_file() {
                return native;
            }
        }
        let is_codex_batch = path
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("codex"))
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat")
                });
        if !is_codex_batch {
            return path;
        }
        let Some(npm_bin) = path.parent() else {
            return path;
        };
        let (package, target) = if cfg!(target_arch = "aarch64") {
            ("codex-win32-arm64", "aarch64-pc-windows-msvc")
        } else {
            ("codex-win32-x64", "x86_64-pc-windows-msvc")
        };
        let root = npm_bin.join("node_modules").join("@openai").join("codex");
        [
            root.join("node_modules")
                .join("@openai")
                .join(package)
                .join("vendor")
                .join(target)
                .join("bin")
                .join("codex.exe"),
            root.join("vendor")
                .join(target)
                .join("bin")
                .join("codex.exe"),
        ]
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or(path)
    }

    fn is_shebang(path: &Path) -> bool {
        use std::io::Read;
        let mut f = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let mut buf = [0u8; 2];
        matches!(f.read(&mut buf), Ok(2) if &buf == b"#!")
    }

    fn is_spawnable(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        // CreateProcess runs .exe/.com and host scripts for .cmd/.bat.
        // Extension-less npm shims are `#!/bin/sh` and are not.
        match path.extension().and_then(|e| e.to_str()).map(|e| {
            e.eq_ignore_ascii_case("exe")
                || e.eq_ignore_ascii_case("com")
                || e.eq_ignore_ascii_case("cmd")
                || e.eq_ignore_ascii_case("bat")
        }) {
            Some(true) => true,
            _ => !is_shebang(path),
        }
    }

    fn pathexts() -> Vec<String> {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| e.trim_start_matches('.').to_string())
            .collect()
    }

    fn try_with_exts(base: PathBuf, exts: &[String]) -> Option<PathBuf> {
        for ext in exts {
            let mut candidate = base.as_os_str().to_owned();
            candidate.push(".");
            candidate.push(ext);
            let cand = PathBuf::from(candidate);
            if is_spawnable(&cand) {
                return Some(prefer_packaged_codex(cand));
            }
        }
        if is_spawnable(&base) {
            return Some(prefer_packaged_codex(base));
        }
        None
    }

    let path = Path::new(program);
    // Absolute or relative path with a separator: prefer a spawnable sibling.
    if program.contains('\\') || program.contains('/') {
        let exts = pathexts();
        if let Some(p) = try_with_exts(path.to_path_buf(), &exts) {
            return p.to_string_lossy().into_owned();
        }
        return program.to_string();
    }

    // Bare name: search PATH, PATHEXT before bare (opposite of portable-pty).
    let exts = pathexts();
    let search_native_codex = program.eq_ignore_ascii_case("codex");
    let mut codex_batch_fallback = None;
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if let Some(p) = try_with_exts(dir.join(program), &exts) {
                if search_native_codex && is_windows_batch_program(&p.to_string_lossy()) {
                    codex_batch_fallback.get_or_insert(p);
                    continue;
                }
                return p.to_string_lossy().into_owned();
            }
        }
    }
    if let Some(path) = codex_batch_fallback {
        return path.to_string_lossy().into_owned();
    }
    program.to_string()
}

/// Give the child a UTF-8 locale when it would otherwise inherit none.
///
/// A GUI app gets no locale from the OS session — on macOS `launchctl getenv LANG`
/// is empty — so children of a Finder-launched muxel see no `LANG`/`LC_ALL`/
/// `LC_CTYPE` and fall back to ASCII. tmux is the visible casualty: its client
/// rewrites every non-ASCII cell as `_`. Only fills a gap; a locale the user has
/// actually set is never touched. See `muxel_core::locale`.
///
/// Unix only: Windows has no locale environment variables (the console is driven
/// by code pages), and tmux doesn't run there.
#[cfg(unix)]
fn ensure_utf8_locale(builder: &mut CommandBuilder) {
    let var = |k: &str| std::env::var(k).ok();
    if muxel_core::locale::needs_utf8_locale(
        var("LC_ALL").as_deref(),
        var("LC_CTYPE").as_deref(),
        var("LANG").as_deref(),
    ) {
        builder.env("LANG", muxel_core::locale::FALLBACK_UTF8_LOCALE);
    }
}

#[cfg(not(unix))]
fn ensure_utf8_locale(_builder: &mut CommandBuilder) {}

/// `spec`'s variables on top of what `builder` already has (muxel's own
/// environment and its defaults), then without `spec.env_remove` or the parent
/// muxel's profiler settings. Removals cover both inherited and configured env.
fn apply_spec_env(builder: &mut CommandBuilder, spec: &CommandSpec) {
    use muxel_core::control::TASK_LAUNCH_TOKEN_ENV;
    builder.env_remove(muxel_core::child_env::CLAUDE_JOB_DIR_ENV);
    for (k, v) in &spec.env {
        if !k.eq_ignore_ascii_case(TASK_LAUNCH_TOKEN_ENV) {
            builder.env(k, v);
        }
    }
    for k in &spec.env_remove {
        builder.env_remove(k);
    }
    builder.env_remove(TASK_LAUNCH_TOKEN_ENV);
    if let Some(token) = &spec.task_launch_token {
        builder.env(TASK_LAUNCH_TOKEN_ENV, &token.0);
    }
    // Profiler settings belong to the parent muxel, even when a preset repeats
    // them. Apply last so no configured override can leak them into a pane.
    let keys = muxel_core::child_env::profiler_env_keys(
        std::env::vars_os()
            .map(|(key, _)| key)
            .chain(
                builder
                    .iter_full_env_as_str()
                    .map(|(key, _)| OsString::from(key)),
            )
            .chain(spec.env.iter().map(|(key, _)| OsString::from(key))),
    );
    for key in keys {
        builder.env_remove(key);
    }
}

/// Strip an AppImage runtime's environment leakage from a child command, so a
/// shell/agent muxel spawns gets a clean system environment. No-op unless muxel
/// itself is running from an AppImage (`$APPIMAGE` set).
fn sanitize_appimage_env(builder: &mut CommandBuilder) {
    let (drop, overrides) = inherited_appimage_env_fixups();
    for k in drop {
        builder.env_remove(&k);
    }
    for (k, v) in overrides {
        builder.env(&k, &v);
    }
}

/// Apply the same cleanup when a tmux launch helper starts a program without
/// muxel-terminal owning the PTY.
pub fn sanitize_appimage_command_env(command: &mut std::process::Command) {
    let (drop, overrides) = inherited_appimage_env_fixups();
    for key in drop {
        command.env_remove(key);
    }
    command.envs(overrides);
}

fn inherited_appimage_env_fixups() -> (Vec<OsString>, Vec<(OsString, OsString)>) {
    let Some(appimage) = std::env::var_os("APPIMAGE") else {
        return (Vec::new(), Vec::new());
    };
    let appdir = std::env::var_os("APPDIR").unwrap_or_default();
    let vars: Vec<_> = std::env::vars_os().collect();
    appimage_env_fixups(&vars, &appimage, &appdir)
}

/// Pure half of [`sanitize_appimage_env`]: given the current environment plus the
/// AppImage's binary path and mount dir, return the env keys to DROP and the
/// `(key, cleaned-value)` pairs to OVERRIDE.
///
/// - `APPDIR`/`APPIMAGE`/`ARGV0`/`OWD` (the runtime markers) are dropped.
/// - colon-separated search paths have their AppImage-mount (`$APPDIR/…`) entries
///   stripped (dropped if nothing's left).
/// - any other variable whose value is the AppImage binary or points into the
///   mount (e.g. a poisoned `MAKE`) is dropped.
/// - a selected profile root is authoritative application context, not runtime
///   leakage, even when it shares the mount's path prefix.
fn appimage_env_fixups(
    vars: &[(OsString, OsString)],
    appimage: &OsStr,
    appdir: &OsStr,
) -> (Vec<OsString>, Vec<(OsString, OsString)>) {
    const MARKERS: [&str; 4] = ["APPDIR", "APPIMAGE", "ARGV0", "OWD"];
    const PATH_LISTS: [&str; 5] = [
        "PATH",
        "LD_LIBRARY_PATH",
        "PYTHONPATH",
        "PERLLIB",
        "XDG_DATA_DIRS",
    ];
    let in_mount =
        |value: &[u8]| !appdir.is_empty() && value.starts_with(appdir.as_encoded_bytes());
    let mut drop = Vec::new();
    let mut overrides = Vec::new();
    for (k, v) in vars {
        let profile_root = k.to_str().is_some_and(|key| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case("MUXEL_USER_DATA_DIR")
            } else {
                key == "MUXEL_USER_DATA_DIR"
            }
        });
        if profile_root && !v.is_empty() {
            continue;
        }
        if k.to_str().is_some_and(|key| MARKERS.contains(&key)) {
            drop.push(k.clone());
        } else if k.to_str().is_some_and(|key| PATH_LISTS.contains(&key)) {
            let kept: Vec<&[u8]> = v
                .as_encoded_bytes()
                .split(|byte| *byte == b':')
                .filter(|entry| !entry.is_empty() && !in_mount(entry))
                .collect();
            let orig = v
                .as_encoded_bytes()
                .split(|byte| *byte == b':')
                .filter(|entry| !entry.is_empty())
                .count();
            if kept.len() != orig {
                if kept.is_empty() {
                    drop.push(k.clone());
                } else {
                    let mut cleaned = OsString::new();
                    for (index, entry) in kept.into_iter().enumerate() {
                        if index > 0 {
                            cleaned.push(":");
                        }
                        // SAFETY: these bytes came from this process's OsStr
                        // encoding and were split only at ASCII ':'. ASCII is
                        // self-synchronizing in that encoding, so each segment
                        // remains a valid encoded OsStr, including non-Unicode.
                        cleaned.push(unsafe { OsStr::from_encoded_bytes_unchecked(entry) });
                    }
                    overrides.push((k.clone(), cleaned));
                }
            }
        } else if v == appimage || in_mount(v.as_encoded_bytes()) {
            drop.push(k.clone());
        }
    }
    (drop, overrides)
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.input_closed.store(true, Ordering::Release);
        let _ = self.input_stop.send(PtyInput::Stop);
        // Release a reader parked on a full output queue before the `master`
        // field drops and closes the platform PTY; a receiver that outlives
        // the session must not hold that close hostage.
        self.output_queue.close_session();
        // Best-effort: kill the child so the reader thread sees EOF and exits.
        // On Unix, skip it if muxel already sent this child its SIGHUP.
        #[cfg(unix)]
        if self.output_queue.child_hangup.claim() {
            let _ = self.killer.lock().kill();
        }
        #[cfg(not(unix))]
        let _ = self.killer.lock().kill();
    }
}

/// The emulator config every session's `Term` runs with. The reader thread's
/// reply parser is built from it too, so both agree on which queries are
/// answered at all.
pub(crate) fn term_config() -> TermConfig {
    // Allow OSC-52 *reads* through — they get an empty reply (see `replies`)
    // instead of alacritty's default silent deny, so probing TUIs don't hang.
    TermConfig {
        osc52: Osc52::CopyPaste,
        ..TermConfig::default()
    }
}

fn term_config_with_cursor(shape: alacritty_terminal::vte::ansi::CursorShape) -> TermConfig {
    let mut config = term_config();
    config.default_cursor_style = alacritty_terminal::vte::ansi::CursorStyle {
        shape,
        blinking: false,
    };
    config
}

#[cfg(windows)]
fn cancel_finished_child_input(writer: &JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::CancelSynchronousIo;

    // Check repeatedly because a writer admitted just before process exit can
    // enter WriteFile after the first cancellation. Never join on the UI thread.
    for _ in 0..20 {
        if writer.is_finished() {
            break;
        }
        let _ = unsafe { CancelSynchronousIo(HANDLE(writer.as_raw_handle() as isize)) };
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Lets teardown wake a PTY reader parked on a silent child.
///
/// On Unix the reader waits on the PTY with a poller the output queue also
/// holds; dropping the last receiver or the session notifies it (see
/// [`wake_reader`]), which wakes the wait with no PTY bytes. Without it, a descendant
/// that ignores SIGHUP can keep the slave open and silent after its pane
/// closes, pinning the reader thread, its PTY descriptors and the unreaped
/// child until the descendant writes or exits. The wait goes through the
/// `polling` crate (epoll on Linux, kqueue on macOS) rather than `poll(2)`,
/// which macOS does not support on devices such as PTYs. Windows needs no
/// wake: dropping the session closes the pseudoconsole, which ends the
/// reader's pipe.
struct ReaderWake {
    #[cfg(unix)]
    pty: std::os::fd::OwnedFd,
    #[cfg(unix)]
    queue: Arc<OutputQueueState>,
    #[cfg(unix)]
    poller: Arc<polling::Poller>,
}

/// Pause between attempts when the wait itself fails on a Unix PTY reader.
#[cfg(unix)]
const READER_POLL_RETRY: Duration = Duration::from_millis(50);

/// Poller key for the reader's PTY.
#[cfg(unix)]
const READER_PTY_KEY: usize = 0;

impl ReaderWake {
    #[cfg(unix)]
    fn new(master: &dyn MasterPty, queue: &Arc<OutputQueueState>) -> Result<Self> {
        use polling::{Event, PollMode, Poller};
        let fd = master.as_raw_fd().context("pty master has no descriptor")?;
        // SAFETY: `master` owns `fd` and outlives this call. The clone is a
        // separate descriptor for the same PTY, owned by the reader thread.
        let pty = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }
            .try_clone_to_owned()
            .context("clone pty descriptor for polling")?;
        let poller = Arc::new(Poller::new().context("create pty reader poller")?);
        // SAFETY: the PTY descriptor lives in this struct, whose Drop deletes
        // it from the poller before it closes. Level mode reports the PTY on
        // every wait while it has output, with no re-arming.
        unsafe { poller.add_with_mode(&pty, Event::readable(READER_PTY_KEY), PollMode::Level) }
            .context("watch pty descriptor")?;
        queue.install_reader_wake(poller.clone());
        Ok(Self {
            pty,
            queue: queue.clone(),
            poller,
        })
    }

    #[cfg(not(unix))]
    fn new(_master: &dyn MasterPty, _queue: &OutputQueueState) -> Result<Self> {
        Ok(Self {})
    }

    /// Wait until the PTY has output, EOF, or an error to read. False once
    /// the last receiver or the session has dropped, even with output pending.
    ///
    /// The queue's notification (see [`wake_reader`]) wakes the wait with no
    /// events, so every wake checks whether the stream has closed. Falling
    /// through to the read would block where teardown cannot wake it, so a
    /// failed wait is retried after a short pause, checking between attempts
    /// whether the stream has closed.
    #[cfg(unix)]
    fn wait_for_output(&self) -> bool {
        let mut events = polling::Events::new();
        let mut warned = false;
        loop {
            if self.queue.is_closed() {
                return false;
            }
            events.clear();
            match self.poller.wait(&mut events, None) {
                Ok(_) => {
                    if self.queue.is_closed() {
                        return false;
                    }
                    if events.iter().any(|event| event.key == READER_PTY_KEY) {
                        return true;
                    }
                    // A notification that raced a reopen, or a spurious wake:
                    // check again and wait.
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    if self.queue.is_closed() {
                        return false;
                    }
                    if !warned {
                        log::warn!("pty reader wait failed (retrying): {error}");
                        warned = true;
                    }
                    std::thread::sleep(READER_POLL_RETRY);
                }
            }
        }
    }

    #[cfg(not(unix))]
    fn wait_for_output(&self) -> bool {
        true
    }
}

#[cfg(unix)]
impl Drop for ReaderWake {
    fn drop(&mut self) {
        let _ = self.poller.delete(&self.pty);
    }
}

/// How long the reader waits, from the claim of muxel's one SIGHUP to a Unix
/// child (see [`ChildHangup`]), before SIGKILLing a child still running. It
/// applies only when teardown stops a reader that is still reading; a child
/// that already closed its PTY handles, so the reader saw EOF or a read error,
/// is not force-killed. The grace allows a SIGHUP handler time to save before
/// muxel escalates. It cannot guarantee that time: the kernel sends its own
/// hangup when the last PTY master closes.
#[cfg(unix)]
const CHILD_HANGUP_GRACE: Duration = Duration::from_secs(5);

/// The reader's Unix child, hung up with a SIGKILL deadline.
///
/// portable-pty's `Child::kill` sends SIGHUP but escalates to SIGKILL after
/// about 200 ms, cutting off a HUP handler that needs longer. This sends both
/// signals itself with libc, to the child's own pid, and only while
/// `try_wait` reports the child unreaped: until this thread reaps it, the pid
/// cannot belong to another process. The SIGHUP goes through the queue's
/// [`ChildHangup`], so the child gets it once, from whoever asks first.
#[cfg(unix)]
struct HangupChild {
    child: Box<dyn Child + Send + Sync>,
    queue: Arc<OutputQueueState>,
    hung_up: bool,
}

#[cfg(unix)]
impl HangupChild {
    fn new(child: Box<dyn Child + Send + Sync>, queue: Arc<OutputQueueState>) -> Self {
        Self {
            child,
            queue,
            hung_up: false,
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        self.child.try_wait()
    }

    /// Hang the child up: send SIGHUP unless muxel already has, and arm the
    /// SIGKILL deadline.
    fn hang_up(&mut self) {
        if !self.hung_up {
            self.hung_up = true;
            if self.queue.child_hangup.claim() {
                self.signal(libc::SIGHUP);
            }
        }
    }

    /// After a hangup, wait until [`CHILD_HANGUP_GRACE`] has passed since
    /// muxel's SIGHUP was claimed, then SIGKILL a child still running. The
    /// caller still reaps it. Without a `hang_up` (the reader ended on EOF or
    /// a read error) it arms nothing.
    fn finish_hangup(&mut self) {
        #[cfg(test)]
        if self.queue.force_child_exit.load(Ordering::Acquire) {
            self.signal(libc::SIGKILL);
            return;
        }
        if !self.hung_up {
            return;
        }
        let Some(sent_at) = self.queue.child_hangup.sent_at() else {
            return;
        };
        let deadline = sent_at + CHILD_HANGUP_GRACE;
        while Instant::now() < deadline {
            #[cfg(test)]
            if self.queue.force_child_exit.load(Ordering::Acquire) {
                self.signal(libc::SIGKILL);
                return;
            }
            match self.child.try_wait() {
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                _ => return,
            }
        }
        self.signal(libc::SIGKILL);
    }

    fn signal(&mut self, signal: libc::c_int) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        let Some(pid) = self.child.process_id() else {
            return;
        };
        // SAFETY: `kill` takes plain integers; the pid is our unreaped child.
        unsafe {
            libc::kill(pid as libc::pid_t, signal);
        }
    }
}

/// Shared input state handed to the reader. Ending its stream stops input
/// before reaping the child; OSC 133 evidence is observed before UI admission.
struct InputShutdown {
    closed: Arc<AtomicBool>,
    stop: std::sync::mpsc::Sender<PtyInput>,
    shell_prompt: Arc<ShellPrompt>,
}

/// Drain PTY output before publishing Exit. Windows gets child status from a
/// separate waiter: a live ConPTY can keep its output pipe open after every
/// client process exits, so waiting for EOF before waiting for the child hangs.
/// Unix owns its child and wakes on queue teardown, then reaps it after EOF.
fn read_loop(
    mut reader: Box<dyn Read + Send>,
    wake: ReaderWake,
    #[cfg_attr(unix, allow(unused_mut))] mut child: SessionChild,
    tx: PtyChunkSender,
    mut immediate_replies: ImmediateReplies,
    profile_reads: bool,
    input_shutdown: InputShutdown,
) {
    #[cfg(unix)]
    let mut child = HangupChild::new(child, tx.queue_state());
    let mut buf = [0u8; PTY_READ_BUFFER_BYTES];
    let mut shell_marks = ShellMarks::default();
    // Only a clean EOF or a real error ends the session. EINTR is a signal
    // interruption, not an exit — retrying it keeps a healthy pane from being
    // torn down. Any other error is recorded so the app can log/show it.
    let mut read_error: Option<String> = None;
    let mut ui_gone = false;
    let mut read_sequence = 0u64;
    loop {
        if !wake.wait_for_output() {
            // The last receiver or the session dropped. Nothing will render
            // more output, and a silent descendant may hold the PTY open with
            // no EOF to come, so stop reading now. Ending the stream does not
            // end the child: it gets muxel's SIGHUP here unless `kill` or the
            // session's Drop already sent it, and SIGKILL only once
            // CHILD_HANGUP_GRACE has passed since then, after the PTY is
            // released below. Exit is still offered: a receiver kept past its
            // session sees the stream end instead of waiting on it. (Only Unix
            // gets here.)
            #[cfg(unix)]
            child.hang_up();
            #[cfg(not(unix))]
            let _ = child.kill();
            break;
        }
        match reader.read(&mut buf) {
            Ok(0) => break, // EOF → every slave fd closed; child is (probably) gone
            Ok(n) => {
                let read_at = SystemTime::now();
                if ui_gone {
                    // Keep the PTY output pipe moving while owned teardown kills
                    // the child and closes ConPTY. ClosePseudoConsole may wait
                    // on an undrained pipe on Windows; discarded bytes need no
                    // allocation, parsing, timing, or UI delivery.
                    continue;
                }
                let timing = profile_reads.then(|| {
                    read_sequence = read_sequence.wrapping_add(1).max(1);
                    profile::pty_read(n, read_sequence)
                });
                // Before the bytes reach the UI: replies that wait on the UI's
                // drain can miss the asker's window and be read as typing.
                immediate_replies.advance(&buf[..n]);
                shell_marks.advance(&buf[..n], &input_shutdown.shell_prompt);
                if !tx.send_output(buf[..n].to_vec(), timing, read_at) {
                    // The stream has ended: the receiver dropped, or the
                    // session dropped while the receiver was behind. Stop the
                    // child, then keep draining on Windows until EOF so ConPTY
                    // teardown cannot block on a full output pipe. Unix PTYs
                    // must release the reader immediately: a HUP-ignoring
                    // descendant can otherwise hold the slave open forever.
                    // There the child is hung up with a SIGKILL deadline, as
                    // on the wake path above.
                    ui_gone = true;
                    #[cfg(unix)]
                    {
                        child.hang_up();
                        break;
                    }
                    #[cfg(not(unix))]
                    let _ = child.kill();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if !ui_gone {
                    log::warn!("pty read failed (treating as session end): {e}");
                    read_error = Some(format!("{:?}: {e}", e.kind()));
                }
                break;
            }
        }
    }
    input_shutdown.closed.store(true, Ordering::Release);
    let _ = input_shutdown.stop.send(PtyInput::Stop);
    // The reader's master-fd dups are no longer needed; free them before the
    // (potentially long) reap below so closed sessions don't hold PTYs open.
    drop(reader);
    #[cfg(unix)]
    {
        drop(wake);
        tx.queue_state().release_reader_wake();
        // The immediate-reply writer keeps the PTY writer thread, and its master
        // descriptor, alive after the session drops. Release it before the
        // SIGKILL deadline can hold this thread for seconds.
        drop(immediate_replies);
    }
    // Fast bounded poll for the exit status, so a prompt exit reports its code
    // with the Exit event. None after the window means the code is unknown *so
    // far* (e.g. the PTY closed before the process finished dying).
    let mut code = None;
    let mut signal = None;
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(status)) => {
                // A signalled child has no exit code of its own; portable_pty
                // substitutes 1. Keep the signal name so the app can tell a
                // real `exit(1)` from a SIGHUP/SIGKILL — without it every
                // killed pane is indistinguishable from a crashed one.
                code = Some(status.exit_code() as i32);
                signal = status.signal().map(str::to_string);
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break,
        }
    }
    if !ui_gone {
        tx.send_exit(code, signal.clone(), read_error);
    }
    // End the stream now, so the receiver reports `Closed` after its last
    // event even while the reap below is still waiting.
    drop(tx);
    // A hung-up child still running after the window above is SIGKILLed once
    // CHILD_HANGUP_GRACE has passed since muxel's SIGHUP; this thread holds no
    // PTY descriptor or stream end while it waits.
    #[cfg(unix)]
    if code.is_none() {
        child.finish_hangup();
    }
    // Keep waiting until the child is actually reaped. A child that outlives
    // its PTY (daemonized, or slow to die after a kill) parks this thread at a
    // 1s cadence instead of leaving a permanent zombie when it finally exits;
    // the thread costs nothing while sleeping and dies with the process.
    if code.is_none() {
        while let Ok(None) = child.try_wait() {
            #[cfg(all(test, unix))]
            if child.queue.force_child_exit.load(Ordering::Acquire) {
                child.signal(libc::SIGKILL);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

// Real-PTY tests are Unix-only, like the `tests` module below. A Windows
// fixture that exits on the first keystroke (`cmd.exe /C "pause"`) deadlocks
// the suite: once the child is gone, further writes to the ConPTY never
// return, so `stream_then_type_stress` hung until the 6 h CI timeout. The
// pure paint-priority logic is covered cross-platform in `view.rs` tests.
#[cfg(all(test, unix))]
mod content_damage_tests {
    use super::{CommandSpec, ContentDamage, TerminalSession};
    use std::time::{Duration, Instant};

    fn spawn_quiet() -> std::sync::Arc<TerminalSession> {
        let spec = CommandSpec::program("/bin/cat", vec![]);
        TerminalSession::spawn(spec, 80, 24).expect("spawn").0
    }

    /// Printable output records damage; interaction priority survives queued
    /// stream batches until its deadline.
    #[test]
    fn process_output_records_damage_during_interaction() {
        let session = spawn_quiet();
        let _ = session.take_pending_damage();
        session.clear_pending_damage_for_test();

        session.write_input(b"x");
        assert!(session.is_interactive());
        session.process_output(b"hello");
        assert!(session.is_interactive());

        match session.pending_damage_for_test() {
            ContentDamage::Full => {}
            ContentDamage::Partial(lines) => {
                assert!(!lines.is_empty());
                assert!(lines.iter().all(|&l| (0..24).contains(&l)));
            }
        }
        session.kill();
    }

    /// Stream + type: output batches do not consume recent-input priority.
    #[test]
    fn stream_then_type_stress() {
        let session = spawn_quiet();
        let _ = session.take_pending_damage();
        session.clear_pending_damage_for_test();

        // Agent stream: big ANSI-ish dumps outside an interaction window.
        let chunk = b"\x1b[32mline of agent output that is fairly long\x1b[0m\r\n".repeat(40);
        for _ in 0..20 {
            session.process_output(&chunk);
            assert!(!session.is_interactive());
        }
        // Damage should be Full or a non-empty Partial after scroll/stream.
        match session.take_pending_damage() {
            ContentDamage::Full => {}
            ContentDamage::Partial(lines) => assert!(!lines.is_empty()),
        }

        // Every nearby output batch remains interactive instead of the first
        // queued stream batch consuming a one-shot flag.
        for _ in 0..30 {
            session.write_input(b"x");
            session.process_output(b"x");
            assert!(session.is_interactive());
            session.process_output(&chunk[..200.min(chunk.len())]);
            assert!(session.is_interactive());
        }
        *session.interactive_until.lock() = Some(Instant::now() - Duration::from_millis(1));
        assert!(!session.is_interactive());
        session.kill();
    }

    /// Open descriptors in this process. `/dev/fd` on macOS, `/proc/self/fd` on
    /// Linux; both list one entry per open descriptor.
    fn open_fds() -> usize {
        let dir = if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
    }

    /// Poll until the process is holding at most `limit` descriptors, or
    /// `budget` runs out; returns the last count seen.
    fn settle_fds(limit: usize, budget: Duration) -> usize {
        let deadline = Instant::now() + budget;
        let mut open = open_fds();
        while open > limit && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
            open = open_fds();
        }
        open
    }

    /// Descriptor use must not grow with the number of spawned-and-dropped
    /// sessions.
    ///
    /// A live session costs five or six: the PTY master, the reader thread's
    /// dup, its polling dup and poller (on Linux with the poller's eventfd),
    /// and the writer thread's dup. The thread-owned ones are only released when
    /// those threads exit, which happens because dropping the session kills the child
    /// (reader sees EOF) and drops the writer channel's `Sender`. Anything that
    /// keeps an `Arc<TerminalSession>` alive past its pane therefore leaks
    /// descriptors until the process hits EMFILE — which is exactly what a
    /// window-lifetime focus subscription capturing the session used to do (see
    /// `TerminalView::new_with_focus_observer`).
    ///
    /// Deliberately one session at a time, settling between rounds: PTYs are a
    /// system-wide resource (`kern.tty.ptmx_max` is 511 on macOS) that the rest
    /// of this parallel suite is also drawing on, so a batch of live PTYs would
    /// starve its neighbours. `SLACK` absorbs their descriptors instead; a leak
    /// holds 2 per round and so can never settle back under it. The per-round
    /// budget is short (threads unwind in milliseconds) so a leaking build fails
    /// promptly; the generous one is spent once, on the final reading.
    #[test]
    fn dropped_sessions_do_not_accumulate_descriptors() {
        const ROUNDS: usize = 12;
        const SLACK: usize = 12;
        const PER_ROUND: Duration = Duration::from_secs(2);
        const FINAL: Duration = Duration::from_secs(15);

        let baseline = open_fds();
        for _ in 0..ROUNDS {
            drop(spawn_quiet());
            settle_fds(baseline + SLACK, PER_ROUND);
        }
        let open = settle_fds(baseline + SLACK, FINAL);
        assert!(
            open <= baseline + SLACK,
            "{ROUNDS} spawned-and-dropped sessions leaked descriptors: \
             {baseline} open before, {open} after"
        );
    }

    /// tmux's status bar on row 24 with the clock at `time`, drawn the way
    /// tmux 3.4 does: from the cursor's row by `\r\n` when it's just above,
    /// else by position, then the cursor put back after the shell's prompt.
    fn tmux_status(time: &str, via_newline: bool) -> String {
        let to_bar = if via_newline { "\r\n" } else { "\x1b[24;1H" };
        format!(
            "\x1b[?25l\x1b[30m\x1b[42m{to_bar}[muxel_demo0:zsh* \"user@host:~\" {time} 03-Nov-26\x1b(B\x1b[m\x1b[?12l\x1b[?25h\x1b[23;14H"
        )
    }

    /// A shell idle at its prompt on row 23, under tmux's bar.
    fn idle_shell_under_tmux() -> std::sync::Arc<TerminalSession> {
        let session = spawn_quiet();
        session.process_output(b"\x1b[2J\x1b[23;1Huser@host:~$ ");
        session.process_output(tmux_status("14:50", false).as_bytes());
        session.set_idle_for_test(Duration::from_secs(6));
        session
    }

    /// tmux repaints its status bar in every pane when the minute turns. That
    /// isn't the shell producing output, so it stays idle (and so out of the
    /// activity fallback's Working).
    #[test]
    fn a_tmux_clock_tick_leaves_an_idle_shell_idle() {
        for via_newline in [false, true] {
            let session = idle_shell_under_tmux();
            let content = session.content_generation();
            session.process_output(tmux_status("14:51", via_newline).as_bytes());
            assert!(
                session.idle_for() >= Duration::from_secs(5),
                "via_newline={via_newline}: {:?}",
                session.idle_for()
            );
            assert_ne!(session.content_generation(), content, "still repainted");
        }
    }

    #[test]
    fn output_from_the_shell_itself_still_counts() {
        for output in [
            // A command's output moves the cursor.
            "ls\r\nCargo.toml\r\nuser@host:~$ ",
            // A progress bar redrawn in place on the cursor's row.
            "\r[#####     ] 50%",
            // A row away from the edges, with the cursor put back.
            "\x1b7\x1b[5;1Hhello\x1b8",
        ] {
            let session = idle_shell_under_tmux();
            session.process_output(output.as_bytes());
            assert!(
                session.idle_for() < Duration::from_secs(1),
                "{output:?}: {:?}",
                session.idle_for()
            );
        }
    }
}

#[cfg(test)]
mod status_bar_redraw_tests {
    use super::redraws_only_a_status_bar;

    #[test]
    fn only_an_edge_row_away_from_the_cursor_is_a_status_bar() {
        // A bottom bar, or a top one, with the cursor's row untouched.
        assert!(redraws_only_a_status_bar(&[22, 23], 24, 22));
        assert!(redraws_only_a_status_bar(&[0, 22], 24, 22));
        // Nothing but the cursor's own row.
        assert!(!redraws_only_a_status_bar(&[22], 24, 22));
        // A row in the middle changed too.
        assert!(!redraws_only_a_status_bar(&[10, 22, 23], 24, 22));
        // The bottom row is where the cursor is: that's the program's own line.
        assert!(!redraws_only_a_status_bar(&[23], 24, 23));
    }
}

#[cfg(test)]
mod wheel_report_tests {
    use super::{
        CommandSpec, PtyChunk, TerminalSession, appimage_env_fixups, apply_spec_env,
        command_builder_for_spawn, push_mouse_report, push_wheel_report,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn a_removed_variable_is_gone_whether_inherited_or_set() {
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut spec = CommandSpec::program("x", Vec::new());
        spec.env = vec![pair("MUXEL_TEST_SET", "set"), pair("MUXEL_TEST_KEEP", "1")];
        spec.env_remove = vec!["MUXEL_TEST_SET".into(), "PATH".into()];
        // A builder starts from this process's environment, which has PATH.
        let mut builder = portable_pty::CommandBuilder::new("x");
        assert!(builder.get_env("PATH").is_some());
        apply_spec_env(&mut builder, &spec);
        assert_eq!(builder.get_env("PATH"), None);
        assert_eq!(builder.get_env("MUXEL_TEST_SET"), None);
        assert_eq!(builder.get_env("MUXEL_TEST_KEEP"), Some("1".as_ref()));
    }

    #[test]
    fn pane_environment_drops_parent_profiler_settings() {
        let profilers = [
            "MUXEL_PROFILE_FUTURE",
            "MUXEL_PROFILE",
            "MUXEL_PROFILE_TERMINAL",
            "MUXEL_PROFILE_UI",
            "MUXEL_PROFILE_LOG",
            "MUXEL_PROFILE_UI_LOG",
            "MUXEL_PROFILE_STDERR",
            "MUXEL_PROFILE_CHAINS",
        ];
        let context = ["MUXEL_INSTANCE_ID", "MUXEL_USER_DATA_DIR", "MUXEL_CONTROL"];
        let mut builder = portable_pty::CommandBuilder::new("unused");
        let mut spec = CommandSpec::program("unused", Vec::new());
        for key in profilers.iter().chain(context.iter()) {
            builder.env(key, "inherited");
            spec.env.push((key.to_string(), "configured".to_string()));
        }
        apply_spec_env(&mut builder, &spec);
        for key in profilers {
            assert_eq!(builder.get_env(key), None, "profiler leaked: {key}");
        }
        for key in context {
            assert_eq!(builder.get_env(key), Some("configured".as_ref()));
        }
    }

    /// A muxel started from a Claude background session has its folder in the
    /// environment. A pane's own Claude isn't in that session.
    #[test]
    fn pane_environment_drops_an_inherited_claude_background_session() {
        let key = muxel_core::child_env::CLAUDE_JOB_DIR_ENV;
        let mut builder = portable_pty::CommandBuilder::new("unused");
        builder.env(key, "inherited");
        apply_spec_env(&mut builder, &CommandSpec::program("unused", Vec::new()));
        assert_eq!(builder.get_env(key), None);
    }

    #[test]
    fn task_launch_token_cannot_come_from_inherited_or_configured_environment() {
        use muxel_core::control::TASK_LAUNCH_TOKEN_ENV as KEY;
        let lower = KEY.to_ascii_lowercase();
        let mut spec = CommandSpec::program("tmux", vec!["new-session".into()]);
        spec.env = vec![(lower.clone(), "fixture-configured-value".into())];
        let mut builder = command_builder_for_spawn(&spec.program, &spec.args);
        builder.env(KEY, "fixture-inherited-value");
        apply_spec_env(&mut builder, &spec);
        assert!(builder.get_env(KEY).is_none());
        assert!(builder.get_env(lower).is_none());
    }

    #[test]
    fn task_launch_token_reaches_direct_child_environment_without_argv() {
        use muxel_core::control::{TASK_LAUNCH_TOKEN_ENV, TaskLaunchToken};

        let fake = "fixture-direct-task-token";
        let mut spec = CommandSpec::program("fake-agent", vec!["--fixture".into()]);
        spec.task_launch_token = Some(TaskLaunchToken(fake.into()));
        let mut builder = command_builder_for_spawn(&spec.program, &spec.args);
        apply_spec_env(&mut builder, &spec);
        assert_eq!(builder.get_env(TASK_LAUNCH_TOKEN_ENV), Some(fake.as_ref()));
        assert!(
            !builder
                .get_argv()
                .iter()
                .any(|arg| arg.to_string_lossy().contains(fake))
        );
        assert!(!format!("{spec:?}").contains(fake));
    }

    #[test]
    fn appimage_env_fixups_strip_leakage_keep_the_rest() {
        let appimage = "/home/u/Apps/muxel-linux-x86_64.AppImage";
        let appdir = "/tmp/.mount_muxelXYZ";
        let s = |k: &str, v: &str| (k.into(), v.into());
        let vars = vec![
            s("APPIMAGE", appimage),
            s("APPDIR", appdir),
            s("ARGV0", appimage),
            s("OWD", "/home/u"),
            s("MAKE", appimage), // poisoned scalar
            s("PATH", &format!("{appdir}/usr/bin:/usr/bin:/bin")), // partly poisoned
            s("LD_LIBRARY_PATH", &format!("{appdir}/usr/lib")), // wholly poisoned
            s("HOME", "/home/u"), // keep
            s("EDITOR", "vim"),  // keep
            s("muxel_user_data_dir", &format!("{appdir}/profile")),
        ];
        let (drop, overrides) = appimage_env_fixups(&vars, appimage.as_ref(), appdir.as_ref());

        for k in [
            "APPIMAGE",
            "APPDIR",
            "ARGV0",
            "OWD",
            "MAKE",
            "LD_LIBRARY_PATH",
        ] {
            assert!(drop.contains(&k.into()), "should drop {k}");
        }
        // PATH keeps only the system entries.
        assert_eq!(
            overrides
                .iter()
                .find(|(k, _)| k == "PATH")
                .map(|(_, v)| v.as_os_str()),
            Some("/usr/bin:/bin".as_ref())
        );
        // Untouched, legitimate vars stay.
        for k in ["HOME", "EDITOR"] {
            assert!(!drop.contains(&k.into()));
            assert!(!overrides.iter().any(|(o, _)| o == k));
        }
        // This spelling is the authoritative root only on Windows.
        assert_eq!(drop.contains(&"muxel_user_data_dir".into()), !cfg!(windows));
    }

    #[cfg(any(windows, unix))]
    fn non_unicode_os_string() -> std::ffi::OsString {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt as _;
            std::ffi::OsString::from_wide(&[b'x' as u16, 0xd800])
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            std::ffi::OsString::from_vec(vec![b'x', 0xff])
        }
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn appimage_fixups_preserve_non_unicode_keys_values_and_path_segments() {
        use std::ffi::OsString;
        let raw = non_unicode_os_string();
        let mut mount = OsString::from("/tmp/.mount_");
        mount.push(&raw);
        let mut poisoned = mount.clone();
        poisoned.push("/bin");
        let mut kept = OsString::from("/outside/");
        kept.push(&raw);
        let mut path = poisoned.clone();
        path.push(":");
        path.push(&kept);
        path.push(":/bin");
        let mut expected_path = kept.clone();
        expected_path.push(":/bin");
        let image = OsString::from("/opt/muxel.AppImage");
        let vars = vec![
            ("APPIMAGE".into(), image.clone()),
            ("APPDIR".into(), mount.clone()),
            ("PATH".into(), path),
            ("MAKE".into(), poisoned),
            ("MUXEL_USER_DATA_DIR".into(), kept.clone()),
            (raw.clone(), raw.clone()),
        ];
        let mut builder = portable_pty::CommandBuilder::new("unused");
        for (key, value) in &vars {
            builder.env(key, value);
        }
        let (drop, overrides) = appimage_env_fixups(&vars, &image, &mount);
        for key in drop {
            builder.env_remove(key);
        }
        for (key, value) in overrides {
            builder.env(key, value);
        }
        for key in ["APPIMAGE", "APPDIR", "MAKE"] {
            assert!(builder.get_env(key).is_none());
        }
        assert_eq!(builder.get_env("PATH"), Some(expected_path.as_os_str()));
        assert_eq!(
            builder.get_env("MUXEL_USER_DATA_DIR"),
            Some(kept.as_os_str())
        );
        assert_eq!(builder.get_env(&raw), Some(raw.as_os_str()));
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn appimage_selected_roots_survive_actual_pty_construction() {
        let temp = std::env::temp_dir();
        let scratch = temp.join(format!("muxel-appimage-profile-{}", uuid::Uuid::new_v4()));
        assert_eq!(scratch.parent(), Some(temp.as_path()));
        std::fs::create_dir(&scratch).unwrap();
        let mount = scratch.join("muxel-app");
        std::fs::create_dir(&mount).unwrap();
        let keys = if cfg!(windows) {
            vec![
                "MUXEL_USER_DATA_DIR",
                "muxel_user_data_dir",
                "MuXeL_UsEr_DaTa_DiR",
            ]
        } else {
            vec!["MUXEL_USER_DATA_DIR"]
        };
        let mut failures = Vec::new();
        for case in [
            "outside",
            "inside",
            "prefix-sibling",
            "non-unicode",
            "unselected",
        ] {
            let root = appimage_test_root(&scratch, case);
            if let Some(root) = &root {
                assert!(root.is_absolute());
                if case == "non-unicode" {
                    assert!(root.to_str().is_none());
                } else {
                    std::fs::create_dir_all(root).unwrap();
                    // Both inside and prefix-sibling roots are valid writable
                    // fixture directories, not an assumption about mount modes.
                    std::fs::write(root.join("writable-profile-marker"), "fixture").unwrap();
                }
            }
            for key in &keys {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command
                    .args([
                        "--exact",
                        "session::wheel_report_tests::appimage_profile_root_child_probe",
                        "--nocapture",
                    ])
                    .env("MUXEL_APPIMAGE_PROBE_STAGE", "launch")
                    .env("MUXEL_APPIMAGE_TEST_SCRATCH", &scratch)
                    .env("MUXEL_APPIMAGE_TEST_CASE", case)
                    .env_remove("MUXEL_USER_DATA_DIR")
                    .env("APPIMAGE", scratch.join("muxel.AppImage"))
                    .env("APPDIR", &mount);
                if let Some(root) = &root {
                    command.env(key, root);
                }
                let output = command.output().unwrap();
                println!(
                    "APPIMAGE_PROFILE_CASE={case} KEY={key} PASSED={}",
                    output.status.success()
                );
                if !output.status.success() {
                    failures.push(format!(
                        "case={case}, key={key}: {}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
            }
        }
        assert_eq!(scratch.parent(), Some(temp.as_path()));
        std::fs::remove_dir_all(&scratch).unwrap();
        assert!(!scratch.exists());
        println!("APPIMAGE_PROFILE_FIXTURE_CLEANED={}", scratch.display());
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[cfg(any(windows, unix))]
    fn appimage_test_root(scratch: &std::path::Path, case: &str) -> Option<std::path::PathBuf> {
        match case {
            "outside" => Some(scratch.join("outside-profile")),
            "inside" => Some(scratch.join("muxel-app").join("profile")),
            "prefix-sibling" => Some(scratch.join("muxel-app-profile")),
            "non-unicode" => Some(scratch.join(non_unicode_os_string())),
            "unselected" => None,
            _ => panic!("unknown AppImage fixture case"),
        }
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn appimage_profile_root_child_probe() {
        let Ok(stage) = std::env::var("MUXEL_APPIMAGE_PROBE_STAGE") else {
            return;
        };
        let scratch = std::env::var_os("MUXEL_APPIMAGE_TEST_SCRATCH").unwrap();
        let case = std::env::var("MUXEL_APPIMAGE_TEST_CASE").unwrap();
        let root = appimage_test_root(std::path::Path::new(&scratch), &case)
            .map(std::path::PathBuf::into_os_string);
        assert_eq!(
            std::env::var_os("MUXEL_USER_DATA_DIR"),
            root,
            "exact selected root must survive {stage}: {case}"
        );
        if stage == "observe" {
            assert!(std::env::var_os("APPIMAGE").is_none());
            assert!(std::env::var_os("APPDIR").is_none());
            println!("APPIMAGE_PROFILE_ROOT_CHILD_OK");
            return;
        }
        let mut spec = CommandSpec::program(
            std::env::current_exe().unwrap().to_str().unwrap(),
            vec![
                "--exact".into(),
                "session::wheel_report_tests::appimage_profile_root_child_probe".into(),
                "--nocapture".into(),
            ],
        );
        spec.env
            .push(("MUXEL_APPIMAGE_PROBE_STAGE".into(), "observe".into()));
        let (_session, rx) = TerminalSession::spawn(spec, 100, 30).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut output = Vec::new();
        loop {
            assert!(
                Instant::now() < deadline,
                "child timed out: {}",
                String::from_utf8_lossy(&output)
            );
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => output.extend(bytes),
                Ok(PtyChunk::Exit {
                    code, read_error, ..
                }) => {
                    assert_eq!(code, Some(0), "{}", String::from_utf8_lossy(&output));
                    assert!(read_error.is_none());
                    assert!(
                        String::from_utf8_lossy(&output).contains("APPIMAGE_PROFILE_ROOT_CHILD_OK")
                    );
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    #[test]
    fn sgr_encoding() {
        let mut b = Vec::new();
        push_wheel_report(&mut b, true, 0, 0, true);
        assert_eq!(b, b"\x1b[<64;1;1M"); // wheel up at top-left cell
        b.clear();
        push_wheel_report(&mut b, false, 4, 9, true);
        assert_eq!(b, b"\x1b[<65;5;10M"); // wheel down at col 5, row 10 (1-based)
    }

    #[test]
    fn legacy_encoding() {
        let mut b = Vec::new();
        push_wheel_report(&mut b, true, 0, 0, false);
        // ESC [ M, button 64+32=96, then (col+1)+32 and (row+1)+32.
        assert_eq!(b, &[0x1b, b'[', b'M', 96, 33, 33]);
        b.clear();
        push_wheel_report(&mut b, false, 1, 2, false);
        assert_eq!(b, &[0x1b, b'[', b'M', 97, 34, 35]);
    }

    #[test]
    fn sgr_button_press_release() {
        let mut b = Vec::new();
        push_mouse_report(&mut b, 0, 2, 3, true, true);
        assert_eq!(b, b"\x1b[<0;3;4M");
        b.clear();
        push_mouse_report(&mut b, 0, 2, 3, false, true);
        assert_eq!(b, b"\x1b[<0;3;4m");
    }

    #[test]
    fn legacy_button_release_uses_code_3() {
        let mut b = Vec::new();
        push_mouse_report(&mut b, 0, 0, 0, false, false);
        // ESC [ M, release button 3+32=35, cell (1,1) → 33,33
        assert_eq!(b, &[0x1b, b'[', b'M', 35, 33, 33]);
    }
}

#[cfg(test)]
mod ctl_resize_tests {
    use super::{CommandSpec, RESIZE_SETTLE, TerminalSession};
    use std::{thread, time::Duration};

    #[test]
    fn ctl_retry_frame_is_invalidated_by_resize_requests_and_application() {
        let (session, _rx) = TerminalSession::spawn(idle_program(), 80, 24).expect("spawn PTY");
        let initial = session.resize_revision();
        let pending = session.resize(81, 24);
        let requested = session.resize_revision();
        let still_pending = session.resize(81, 24);
        let repeated = session.resize_revision();
        thread::sleep(RESIZE_SETTLE + Duration::from_millis(10));
        let applied = session.resize(81, 24);
        let after_apply = session.resize_revision();
        let away_again = session.resize(80, 24);
        let after_away = session.resize_revision();
        session.kill();
        assert!(pending && still_pending && away_again);
        assert!(!applied);
        assert!(requested > initial);
        assert_eq!(
            requested, repeated,
            "identical pending requests do not redraw"
        );
        assert!(after_apply > requested && after_away > after_apply);
    }

    fn idle_program() -> CommandSpec {
        if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        }
    }

    #[test]
    fn rows_are_whole_again_after_a_dip_the_program_missed() {
        let (session, _rx) = TerminalSession::spawn(idle_program(), 80, 24).expect("spawn PTY");
        let row = |line: usize| format!("row {line} {} end", "=".repeat(60));
        let drawn: String = (1..=24)
            .map(|line| format!("\x1b[{line};1H{}", row(line)))
            .collect();
        session.process_output(format!("\x1b[?1049h{drawn}").as_bytes());
        let before = session.visible_text();
        assert!(before.contains(&row(24)));
        for (cols, rows) in [(40, 24), (80, 12), (40, 12)] {
            session.apply_test_resize(cols, rows);
            let smaller = session.visible_text();
            session.apply_test_resize(80, 24);
            let after = session.visible_text();
            if (&smaller, &after) == (&before, &before) || after != before {
                session.kill();
                panic!("{cols}x{rows} and back:\n{after}");
            }
        }
        session.kill();
    }

    #[test]
    fn a_size_that_didnt_last_has_to_settle_again() {
        let (session, _rx) = TerminalSession::spawn(idle_program(), 80, 24).expect("spawn PTY");
        let first = session.resize(40, 24);
        let back = session.resize(80, 24);
        thread::sleep(RESIZE_SETTLE + Duration::from_millis(10));
        let again = session.resize(40, 24);
        session.kill();
        assert!(first && !back);
        assert!(again, "a size asked for just now was applied at once");
    }
}

#[cfg(test)]
mod profiler_transport_tests {
    use super::*;

    #[test]
    fn public_output_variant_keeps_tuple_shape() {
        let output = PtyChunk::Output(vec![1, 2, 3]);
        match output {
            PtyChunk::Output(bytes) => assert_eq!(bytes, [1, 2, 3]),
            PtyChunk::Exit { .. } => panic!("expected output"),
        }
    }

    #[test]
    fn private_output_envelope_keeps_reader_timing_with_bytes() {
        let (tx, rx) = output_queue(16, 1);
        let sender = PtyChunkSender::Profiled(tx);
        let timing = PtyReadTiming {
            sequence: 7,
            read_at_us: 11,
        };
        let read_at = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
        assert!(sender.send_output(vec![4, 5], Some(timing), read_at));
        match rx.try_recv().expect("profiled output") {
            ProfiledPtyChunk::Output {
                bytes,
                timing: Some(received),
                read_at: received_at,
            } => {
                assert_eq!(bytes, [4, 5]);
                assert_eq!(received.sequence, timing.sequence);
                assert_eq!(received.read_at_us, timing.read_at_us);
                assert_eq!(received_at, read_at);
            }
            _ => panic!("expected timed output"),
        }
    }

    #[test]
    fn output_queue_blocks_at_byte_limit_and_preserves_order() {
        let (tx, rx) = output_queue::<PtyChunk>(5, 2);
        assert!(tx.send_blocking(PtyChunk::Output(vec![1, 2, 3])));
        assert!(tx.send_blocking(PtyChunk::Output(vec![4, 5])));
        assert_eq!(
            rx.stats(),
            PtyOutputQueueStats {
                queued_bytes: 5,
                queued_chunks: 2,
                high_water_bytes: 5,
                high_water_chunks: 2,
            }
        );

        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let sender = std::thread::spawn(move || {
            started_tx.send(()).expect("report sender start");
            assert!(tx.send_blocking(PtyChunk::Output(vec![6])));
            assert!(tx.send_blocking(PtyChunk::Exit {
                code: Some(0),
                signal: None,
                read_error: None,
            }));
            done_tx.send(()).expect("report sender completion");
        });
        started_rx.recv().expect("sender started");
        assert!(
            done_rx.recv_timeout(Duration::from_millis(20)).is_err(),
            "sender passed a full queue"
        );

        let mut output = Vec::new();
        loop {
            match rx.recv_blocking().expect("queued event") {
                PtyChunk::Output(bytes) => output.extend(bytes),
                PtyChunk::Exit { code, .. } => {
                    assert_eq!(code, Some(0));
                    break;
                }
            }
        }
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("sender should resume as the receiver drains");
        sender.join().expect("sender thread");
        assert_eq!(output, [1, 2, 3, 4, 5, 6]);
        let stats = rx.stats();
        assert_eq!(stats.queued_bytes, 0);
        assert_eq!(stats.queued_chunks, 0);
        assert_eq!(stats.high_water_bytes, 5);
        assert_eq!(stats.high_water_chunks, 2);
    }

    #[test]
    fn fragmented_stream_is_byte_exact_through_repeated_backpressure() {
        let expected: Vec<u8> = (0..128 * 1024).map(|index| (index % 251) as u8).collect();
        let producer_bytes = expected.clone();
        let (tx, rx) = output_queue::<PtyChunk>(1024, 8);
        let producer = std::thread::spawn(move || {
            let fragment_sizes = [1, 2, 7, 63, 511, 1024];
            let mut offset = 0;
            let mut fragment = 0;
            while offset < producer_bytes.len() {
                let end = (offset + fragment_sizes[fragment % fragment_sizes.len()])
                    .min(producer_bytes.len());
                assert!(tx.send_blocking(PtyChunk::Output(producer_bytes[offset..end].to_vec())));
                offset = end;
                fragment += 1;
            }
            assert!(tx.send_blocking(PtyChunk::Exit {
                code: Some(0),
                signal: None,
                read_error: None,
            }));
        });

        let mut actual = Vec::with_capacity(expected.len());
        while let PtyChunk::Output(bytes) = rx.recv_blocking().expect("fragmented event") {
            actual.extend(bytes);
        }
        producer.join().expect("fragment producer");
        assert_eq!(actual, expected);
        assert!(rx.stats().high_water_bytes <= 1024);
        assert!(rx.stats().high_water_chunks <= 8);
    }

    #[test]
    fn dropping_receiver_cancels_a_blocked_sender() {
        let (tx, rx) = output_queue::<PtyChunk>(4, 1);
        let state = tx.state.clone();
        assert!(tx.send_blocking(PtyChunk::Output(vec![1, 2, 3, 4])));
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let sender = std::thread::spawn(move || {
            started_tx.send(()).expect("report sender start");
            done_tx
                .send(tx.send_blocking(PtyChunk::Output(vec![5])))
                .expect("report sender completion");
        });

        started_rx.recv().expect("sender started");
        drop(rx);
        assert!(
            !done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("receiver drop should wake the sender")
        );
        sender.join().expect("sender thread");
        let stats = state.stats();
        assert_eq!(stats.queued_bytes, 0);
        assert_eq!(stats.queued_chunks, 0);
    }

    #[test]
    fn closing_the_session_ends_a_blocked_send_without_the_receiver() {
        let (tx, rx) = output_queue::<PtyChunk>(4, 1);
        let state = tx.state.clone();
        assert!(tx.send_blocking(PtyChunk::Output(vec![1, 2, 3, 4])));
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let sender = std::thread::spawn(move || {
            started_tx.send(()).expect("report sender start");
            done_tx
                .send(tx.send_blocking(PtyChunk::Output(vec![5])))
                .expect("report sender completion");
            tx
        });

        started_rx.recv().expect("sender started");
        assert!(
            done_rx.recv_timeout(Duration::from_millis(20)).is_err(),
            "sender passed a full queue"
        );
        state.close_session();
        assert!(
            !done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("session close should wake the sender")
        );
        let tx = sender.join().expect("sender thread");

        // What was queued stays receivable, and a send that fits is still
        // admitted: the stream continues while the consumer keeps up.
        assert!(matches!(
            rx.try_recv(),
            Ok(PtyChunk::Output(bytes)) if bytes == [1, 2, 3, 4]
        ));
        assert!(tx.send_blocking(PtyChunk::Exit {
            code: Some(0),
            signal: None,
            read_error: None,
        }));
        assert!(matches!(rx.try_recv(), Ok(PtyChunk::Exit { .. })));
    }

    #[cfg(windows)]
    #[test]
    fn monitor_spawn_failure_closes_queue_before_console_cleanup() {
        let (tx, rx) = output_queue::<PtyChunk>(4, 1);
        let state = tx.state.clone();
        assert!(tx.send_blocking(PtyChunk::Output(vec![1, 2, 3, 4])));

        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let sender = std::thread::spawn(move || {
            started_tx.send(()).expect("report sender start");
            let sent = tx.send_blocking(PtyChunk::Output(vec![5]));
            done_tx.send(sent).expect("report sender completion");
        });
        started_rx.recv().expect("sender started");
        assert!(
            done_rx.recv_timeout(Duration::from_millis(20)).is_err(),
            "sender must be blocked by the full queue"
        );

        let mut close_saw_reader_finished = false;
        let result = monitor_spawn_result::<()>(
            Err(std::io::Error::other("injected monitor spawn failure")),
            &state,
            || {
                // Model ClosePseudoConsole waiting for the reader to drain.
                close_saw_reader_finished =
                    matches!(done_rx.recv_timeout(Duration::from_secs(1)), Ok(false));
            },
        );

        // Always release and join before assertions, so a broken ordering
        // reports a test failure without leaving the sender parked.
        state.close_session();
        sender.join().expect("blocked sender must be joined");

        let error = result.expect_err("injected spawn failure must be returned");
        assert_eq!(error.to_string(), "injected monitor spawn failure");
        assert!(
            close_saw_reader_finished,
            "queue shutdown must unblock the reader before console close"
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(PtyChunk::Output(bytes)) if bytes == [1, 2, 3, 4]
        ));
    }

    #[cfg(windows)]
    #[test]
    fn successful_monitor_spawn_does_not_close_queue_or_run_cleanup() {
        let (tx, rx) = output_queue::<PtyChunk>(4, 1);
        let state = tx.state.clone();
        let cleanup_called = std::sync::atomic::AtomicBool::new(false);
        let result = monitor_spawn_result(Ok(7), &state, || {
            cleanup_called.store(true, Ordering::Release);
        });
        assert_eq!(result.unwrap(), 7);
        assert!(!cleanup_called.load(Ordering::Acquire));
        assert!(!state.counters.lock().session_closed);
        assert!(tx.send_blocking(PtyChunk::Output(vec![1])));
        assert!(matches!(rx.try_recv(), Ok(PtyChunk::Output(bytes)) if bytes == [1]));
    }

    #[test]
    fn profile_peak_survives_a_prompt_receive() {
        let (tx, rx) = output_queue::<PtyChunk>(16, 4);
        assert!(tx.send_blocking(PtyChunk::Output(vec![0; 5])));
        assert!(tx.send_blocking(PtyChunk::Output(vec![0; 3])));
        // The drain receives before it samples, as the view's drain loop does.
        assert!(matches!(rx.try_recv(), Ok(PtyChunk::Output(bytes)) if bytes.len() == 5));
        assert!(matches!(rx.try_recv(), Ok(PtyChunk::Output(bytes)) if bytes.len() == 3));
        assert_eq!(
            rx.take_profile_peak(),
            OutputQueuePeak {
                bytes: 8,
                chunks: 2
            }
        );

        // Each sample restarts from the occupancy at the time it was taken.
        assert_eq!(rx.take_profile_peak(), OutputQueuePeak::default());
        assert!(tx.send_blocking(PtyChunk::Output(vec![0; 2])));
        let one_queued = OutputQueuePeak {
            bytes: 2,
            chunks: 1,
        };
        assert_eq!(rx.take_profile_peak(), one_queued);
        assert_eq!(rx.take_profile_peak(), one_queued);
    }

    #[test]
    fn oversized_item_waits_for_an_empty_queue_instead_of_panicking() {
        let (tx, rx) = output_queue::<PtyChunk>(4, 2);
        assert!(tx.send_blocking(PtyChunk::Output(vec![1])));
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let sender = std::thread::spawn(move || {
            started_tx.send(()).expect("report sender start");
            done_tx
                .send(tx.send_blocking(PtyChunk::Output(vec![2; 5])))
                .expect("report oversized send");
        });
        started_rx.recv().expect("sender started");
        assert!(done_rx.recv_timeout(Duration::from_millis(20)).is_err());
        assert!(matches!(
            rx.recv_blocking(),
            Ok(PtyChunk::Output(bytes)) if bytes == [1]
        ));
        assert!(
            done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("oversized item should enter an empty queue")
        );
        sender.join().expect("sender thread");
        assert_eq!(rx.stats().queued_bytes, 5);
    }

    #[test]
    fn fifty_pane_model_has_a_fixed_aggregate_bound() {
        const PANES: usize = 50;
        let mut queues = Vec::with_capacity(PANES);
        for _ in 0..PANES {
            let (tx, rx) = output_queue::<PtyChunk>(
                PTY_OUTPUT_QUEUE_BYTE_CAPACITY,
                PTY_OUTPUT_QUEUE_CHUNK_CAPACITY,
            );
            for _ in 0..4 {
                assert!(tx.send_blocking(PtyChunk::Output(vec![0; 64 * 1024])));
            }
            queues.push((tx, rx));
        }

        let queued_bytes: usize = queues.iter().map(|(_, rx)| rx.stats().queued_bytes).sum();
        assert_eq!(queued_bytes, PANES * PTY_OUTPUT_QUEUE_BYTE_CAPACITY);
        assert!(queues.iter().all(|(_, rx)| {
            let stats = rx.stats();
            stats.queued_bytes == PTY_OUTPUT_QUEUE_BYTE_CAPACITY
                && stats.queued_chunks <= PTY_OUTPUT_QUEUE_CHUNK_CAPACITY
        }));
    }

    #[test]
    fn writer_queue_delay_excludes_prior_profiler_work() {
        let base = Instant::now();
        let profile_started = base + Duration::from_millis(10);
        let profile_finished = base + Duration::from_millis(15);
        let dequeued = base + Duration::from_millis(20);

        assert_eq!(
            queue_delay_excluding_profiler(
                base,
                dequeued,
                Some((profile_started, profile_finished)),
            ),
            Duration::from_millis(15)
        );
        assert_eq!(
            queue_delay_excluding_profiler(
                base + Duration::from_millis(12),
                dequeued,
                Some((profile_started, profile_finished)),
            ),
            Duration::from_millis(5)
        );
    }
}

#[cfg(all(test, windows))]
mod windows_child_exit_tests {
    use super::{CommandSpec, PtyChunk, TerminalSession};
    use std::io::Write;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn spawn(script: &str) -> (Arc<TerminalSession>, super::PtyReceiver) {
        let powershell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        TerminalSession::spawn(
            CommandSpec::program(
                powershell.to_string_lossy(),
                vec!["-NoProfile".into(), "-Command".into(), script.into()],
            ),
            80,
            24,
        )
        .expect("spawn isolated PowerShell fixture")
    }

    fn wait_ready(session: &TerminalSession, rx: &super::PtyReceiver) {
        wait_output(session, rx, "FIXTURE_READY", Duration::from_secs(10));
    }

    fn wait_output(
        session: &TerminalSession,
        rx: &super::PtyReceiver,
        marker: &str,
        timeout: Duration,
    ) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let mut output = Vec::new();
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    session.process_output(&bytes);
                    // A streaming fixture can scroll its marker off the screen
                    // in the read that brings it, so the output gathered so far
                    // counts too: the new bytes, and enough before them to catch
                    // a marker split between reads.
                    let from = output.len().saturating_sub(marker.len() - 1);
                    output.extend_from_slice(&bytes);
                    if session.visible_text().contains(marker)
                        || output[from..]
                            .windows(marker.len())
                            .any(|window| window == marker.as_bytes())
                    {
                        return output;
                    }
                }
                Ok(PtyChunk::Exit { .. }) => panic!("fixture exited before becoming ready"),
                Err(async_channel::TryRecvError::Closed) => panic!("fixture reader closed"),
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        panic!(
            "fixture did not produce {marker}: input_closed={}, reader_finished={}, monitor_finished={}, output={:?}",
            session
                .input_closed
                .load(std::sync::atomic::Ordering::Acquire),
            session._reader.is_finished(),
            session._monitor.is_finished(),
            String::from_utf8_lossy(&output),
        );
    }

    /// A streaming fixture's first read can carry its marker and more than a
    /// screen of output after it, so the marker has scrolled away before the
    /// wait looks at the screen. The marker can also be split between reads.
    #[test]
    fn a_marker_that_scrolls_away_in_its_own_read_is_still_found() {
        let (session, _output) = spawn("Start-Sleep -Seconds 60");
        let screenful = vec![b'X'; 80 * 30];
        let screenful = screenful.as_slice();
        for reads in [
            vec![[b"FIXTURE_READY\r\n".as_slice(), screenful].concat()],
            vec![
                b"FIXTURE_".to_vec(),
                [b"READY\r\n".as_slice(), screenful].concat(),
            ],
        ] {
            let (tx, rx) = super::output_queue(1 << 20, 16);
            for bytes in reads {
                assert!(tx.send_blocking(PtyChunk::Output(bytes)));
            }
            let rx = super::PtyReceiver { inner: rx };
            wait_output(&session, &rx, "FIXTURE_READY", Duration::from_secs(1));
        }
        session.kill();
    }

    #[test]
    fn refused_second_file_writes_no_partial_input_to_the_pty() {
        let (session, rx) = spawn(
            "[Console]::WriteLine('FIXTURE_READY'); $line=[Console]::ReadLine(); [Console]::WriteLine('RECORDED:'+ $line); exit 0",
        );
        wait_ready(&session, &rx);
        let paths = [
            std::path::PathBuf::from("C:\\safe.txt"),
            std::path::PathBuf::from("C:\\tmp\\bad\nname.txt"),
        ];
        assert_eq!(
            session.paste_paths(&paths),
            Err(muxel_core::path_paste::PastePathError::InvalidPath)
        );
        use std::os::windows::ffi::OsStringExt;
        let non_unicode = [
            std::path::PathBuf::from("C:\\safe.txt"),
            std::path::PathBuf::from(std::ffi::OsString::from_wide(&[0xd800])),
        ];
        assert_eq!(
            session.paste_paths(&non_unicode),
            Err(muxel_core::path_paste::PastePathError::NonUnicode)
        );
        session.write_input(b"SENTINEL\r");
        let (code, output) = wait_exit(&session, &rx);
        assert_eq!(code, Some(0));
        let output = String::from_utf8_lossy(&output);
        assert!(output.contains("RECORDED:SENTINEL"), "{output}");
        assert!(!output.contains("safe.txt"), "{output}");
    }

    #[test]
    fn valid_file_paste_precedes_the_next_key_in_the_pty() {
        let (session, rx) = spawn(
            "[Console]::WriteLine('FIXTURE_READY'); $line=[Console]::ReadLine(); [Console]::WriteLine('RECORDED:'+ $line); exit 0",
        );
        wait_ready(&session, &rx);
        session
            .paste_paths(&[std::path::PathBuf::from("C:\\tmp\\report (1).pdf")])
            .unwrap();
        session.write_input(b"SENTINEL\r");
        let (code, output) = wait_exit(&session, &rx);
        assert_eq!(code, Some(0));
        let output = String::from_utf8_lossy(&output);
        assert!(
            output.contains("RECORDED: 'C:\\tmp\\report (1).pdf' SENTINEL"),
            "{output}"
        );
    }

    fn wait_exit(session: &TerminalSession, rx: &super::PtyReceiver) -> (Option<i32>, Vec<u8>) {
        wait_exit_with_timeout(session, rx, Duration::from_secs(10))
    }

    fn wait_exit_with_timeout(
        session: &TerminalSession,
        rx: &super::PtyReceiver,
        shutdown_timeout: Duration,
    ) -> (Option<i32>, Vec<u8>) {
        let shutdown_deadline = Instant::now() + shutdown_timeout;
        let mut exit_deadline = None;
        let mut output = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    // Feed the parser as the GUI does, including terminal replies.
                    session.process_output(&bytes);
                    output.extend_from_slice(&bytes);
                }
                Ok(PtyChunk::Exit {
                    code,
                    signal,
                    read_error,
                }) => {
                    assert_eq!(signal, None);
                    assert_eq!(read_error, None);
                    assert!(
                        session
                            .input_closed
                            .load(std::sync::atomic::Ordering::Acquire)
                    );
                    assert!(session.writer.lock().write_all(b"AFTER_EXIT").is_err());
                    return (code, output);
                }
                Err(async_channel::TryRecvError::Closed) => panic!("reader closed without Exit"),
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            // Both the process monitor and the reader can close input. Exit
            // follows final output and status collection, so give its delivery
            // a separate bounded window after input shutdown.
            let input_closed = session
                .input_closed
                .load(std::sync::atomic::Ordering::Acquire);
            let deadline = if input_closed {
                *exit_deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(10))
            } else {
                shutdown_deadline
            };
            assert!(
                Instant::now() < deadline,
                "child exit was not reported: input_closed={input_closed}, reader_finished={}, monitor_finished={}, output={:?}",
                session._reader.is_finished(),
                session._monitor.is_finished(),
                String::from_utf8_lossy(&output),
            );
        }
    }

    #[test]
    fn natural_exit_is_reported_while_session_is_still_alive() {
        for code in [0, 7] {
            let (session, rx) = spawn(&format!(
                "[Console]::WriteLine('FINAL_OUTPUT'); exit {code}"
            ));
            let (reported, output) = wait_exit(&session, &rx);
            assert_eq!(reported, Some(code));
            assert!(output.windows(12).any(|bytes| bytes == b"FINAL_OUTPUT"));
            assert!(!matches!(
                rx.try_recv(),
                Ok(PtyChunk::Output(_)) | Ok(PtyChunk::Exit { .. })
            ));
        }
    }

    #[test]
    fn startup_and_exit_need_no_ui_parser_or_cursor_reply() {
        let (session, rx) = spawn("[Console]::WriteLine('FINAL_OUTPUT'); exit 7");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();
        let mut reported = false;
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => output.extend_from_slice(&bytes),
                Ok(PtyChunk::Exit {
                    code, read_error, ..
                }) => {
                    assert_eq!(code, Some(7));
                    assert_eq!(read_error, None);
                    reported = true;
                    break;
                }
                Err(async_channel::TryRecvError::Closed) => panic!("reader closed without Exit"),
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(5))
                }
            }
        }
        assert!(reported, "startup must not wait for a UI cursor reply");
        assert!(output.windows(12).any(|bytes| bytes == b"FINAL_OUTPUT"));
        assert!(!output.windows(4).any(|bytes| bytes == b"\x1b[6n"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !session._reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            session._reader.is_finished(),
            "exit must finish the reader, not just its event"
        );
        while !session._monitor.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            session._monitor.is_finished(),
            "child monitor and writer did not finish"
        );
    }

    #[test]
    fn killed_before_any_ui_drain_finishes_without_a_cursor_reply() {
        let (session, rx) = spawn("Start-Sleep -Seconds 60");
        session.kill();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut exited = false;
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    assert!(!bytes.windows(4).any(|bytes| bytes == b"\x1b[6n"));
                }
                Ok(PtyChunk::Exit { code, .. }) => {
                    assert!(code.is_some());
                    exited = true;
                    break;
                }
                Err(async_channel::TryRecvError::Closed) => panic!("closed without Exit"),
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(5))
                }
            }
        }
        assert!(exited);
        while (!session._reader.is_finished() || !session._monitor.is_finished())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(session._reader.is_finished());
        assert!(session._monitor.is_finished());
    }

    #[test]
    fn receiver_drop_stops_a_streaming_child_before_the_session_drops() {
        let (session, rx) = spawn(
            "[Console]::WriteLine('FIXTURE_READY'); while ($true) { [Console]::Write(('X' * 4096)) }",
        );
        wait_ready(&session, &rx);
        drop(rx);

        let deadline = Instant::now() + Duration::from_secs(10);
        while (!session._reader.is_finished() || !session._monitor.is_finished())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(session._reader.is_finished());
        assert!(session._monitor.is_finished());
        assert!(
            session
                .input_closed
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    #[test]
    fn output_is_drained_before_exit_after_a_large_final_write() {
        let (session, rx) =
            spawn("[Console]::Write(('X' * 262144)); [Console]::WriteLine('FINAL_OUTPUT'); exit 7");
        let (code, output) = wait_exit(&session, &rx);
        assert_eq!(code, Some(7));
        assert!(
            output.len() > 65536,
            "fixture must span more than one reader batch"
        );
        assert!(output.windows(12).any(|bytes| bytes == b"FINAL_OUTPUT"));
    }

    #[test]
    fn an_exited_child_with_lost_queued_keys_does_not_block_later_departures() {
        let (session, rx) = spawn("[Console]::WriteLine('FIXTURE_READY'); Start-Sleep -Seconds 60");
        wait_ready(&session, &rx);
        session
            .writer
            .lock()
            .write_all(&vec![b'x'; 2 * 1024 * 1024])
            .unwrap();
        // The child deliberately never reads stdin: this is much larger than
        // its pipe buffer and lets the worker enter a blocking WriteFile.
        std::thread::sleep(Duration::from_millis(100));
        session.try_write_input(b"queued keys\r").unwrap();
        let interrupted = session.hold_for_departure();
        session.kill();
        let (code, _) = wait_exit(&session, &rx);
        assert!(code.is_some());

        let mut acked = std::pin::pin!(interrupted.acked());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let deadline = Instant::now() + Duration::from_secs(10);
        let result = loop {
            if let std::task::Poll::Ready(result) = acked.as_mut().poll(&mut cx) {
                break result;
            }
            assert!(Instant::now() < deadline, "the PTY writer didn't finish");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        assert_ne!(session.actor_writes.loss_generation(), 0);

        // The exited pane remains open. Its lost keys were before the next hold.
        session.release_departure();
        let mut retry = std::pin::pin!(session.hold_for_departure().acked());
        assert!(matches!(
            retry.as_mut().poll(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));
    }

    #[test]
    fn a_live_child_still_receives_input_and_resizes() {
        let (session, rx) = spawn(
            "[Console]::WriteLine('FIXTURE_READY'); while ([Console]::WindowWidth -ne 101) { Start-Sleep -Milliseconds 5 }; [Console]::WriteLine(('WIDTH_' + [Console]::WindowWidth)); $line = [Console]::ReadLine(); [Console]::WriteLine(('INPUT_' + $line)); exit 0",
        );
        // These are wall-clock scheduling backstops for real PowerShell/ConPTY
        // work on loaded CI; readiness comes from the child's output below.
        let process_timeout = Duration::from_secs(30);
        wait_output(&session, &rx, "FIXTURE_READY", process_timeout);
        assert!(session.resize(101, 24));
        let resize_deadline = Instant::now() + process_timeout;
        while session.resize(101, 24) {
            assert!(Instant::now() < resize_deadline, "resize did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!session.resize(101, 24));
        let mut output = wait_output(&session, &rx, "WIDTH_101", process_timeout);
        session.write_input(b"finish\r");
        let (code, final_output) = wait_exit_with_timeout(&session, &rx, process_timeout);
        output.extend_from_slice(&final_output);
        assert_eq!(code, Some(0));
        assert!(output.windows(9).any(|bytes| bytes == b"WIDTH_101"));
        assert!(output.windows(12).any(|bytes| bytes == b"INPUT_finish"));
    }
}

#[cfg(test)]
mod bounded_output_pty_tests {
    use super::*;
    use std::io::Write;

    const FIXTURE_ENV: &str = "MUXEL_PTY_OUTPUT_FIXTURE_CHILD";
    const START_MARKER: &[u8] = b"<MUXEL-PTY-OUTPUT-START>";
    const END_MARKER: &[u8] = b"<MUXEL-PTY-OUTPUT-END>";
    const RECORD_PREFIX: &[u8] = b"MUXEL_REC:";

    fn fixture_payload() -> Vec<u8> {
        let motif = b"ascii|\xc2\xb5|\xe4\xb8\xad|0123456789abcdef0123456789abcdef|\r\n";
        let mut payload = Vec::with_capacity(384 * 1024);
        let mut sequence = 0u32;
        while payload.len() < 384 * 1024 {
            payload.extend_from_slice(format!("MUXEL_REC:{sequence:08x}|").as_bytes());
            payload.extend_from_slice(motif);
            sequence = sequence.wrapping_add(1);
        }
        payload
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn record_sequences(output: &[u8]) -> Vec<u32> {
        let mut sequences = Vec::new();
        let mut offset = 0;
        while let Some(relative) = find_bytes(&output[offset..], RECORD_PREFIX) {
            let record = offset + relative + RECORD_PREFIX.len();
            let Some(hex) = output.get(record..record + 8) else {
                break;
            };
            if output.get(record + 8) == Some(&b'|') && hex.iter().all(u8::is_ascii_hexdigit) {
                let hex = std::str::from_utf8(hex).expect("ASCII fixture sequence");
                sequences.push(u32::from_str_radix(hex, 16).expect("hex fixture sequence"));
            }
            offset = record + 8;
        }
        sequences
    }

    fn spawn_fixture_to_start() -> (Arc<TerminalSession>, PtyReceiver, Vec<u8>) {
        let test_exe = std::env::current_exe().expect("resolve current test executable");
        let mut spec = CommandSpec::program(
            test_exe.to_string_lossy(),
            vec![
                "bounded_output_pty_tests::real_pty_fixture_child".to_string(),
                "--nocapture".to_string(),
                "--test-threads=1".to_string(),
            ],
        );
        spec.env.push((FIXTURE_ENV.to_string(), "1".to_string()));
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn PTY fixture");

        // ConPTY asks for the cursor position while attaching some console
        // programs. Complete that handshake, then stop draining as soon as the
        // fixture marker arrives so the payload itself can saturate the queue.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();
        while find_bytes(&output, START_MARKER).is_none() {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                        session.write_input(b"\x1b[1;1R");
                    }
                    output.extend(bytes);
                }
                Ok(PtyChunk::Exit { read_error, .. }) => {
                    panic!("fixture exited before its start marker: {read_error:?}")
                }
                Err(async_channel::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "fixture did not reach its start marker"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("fixture transport closed before its start marker")
                }
            }
        }
        (session, rx, output)
    }

    fn wait_for_saturation(rx: &PtyReceiver) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let stats = rx.stats();
            if stats.queued_chunks == PTY_OUTPUT_QUEUE_CHUNK_CAPACITY
                || stats.queued_bytes
                    >= PTY_OUTPUT_QUEUE_BYTE_CAPACITY.saturating_sub(PTY_READ_BUFFER_BYTES)
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "fixture did not saturate bounded transport: {stats:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The parent test starts this exact test binary inside a real platform
    /// PTY. Normal test discovery takes the no-op branch.
    #[test]
    fn real_pty_fixture_child() {
        if std::env::var_os(FIXTURE_ENV).is_none() {
            return;
        }

        let payload = fixture_payload();
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(START_MARKER).expect("write start marker");
        // Some older ConPTY hosts can inject repaint sequences between writes.
        // Keep each record token in one write so decoration cannot split the
        // sequence number, while deliberately fragmenting early record bodies
        // to retain coverage for arbitrary UTF-8/output chunk boundaries.
        const RECORD_TOKEN_BYTES: usize = RECORD_PREFIX.len() + 8 + 1;
        const FRAGMENTED_RECORDS: usize = 32;
        let fragment_sizes = [1, 2, 7, 63];
        let mut offset = 0;
        for record in payload
            .split_inclusive(|byte| *byte == b'\n')
            .take(FRAGMENTED_RECORDS)
        {
            assert!(record.len() >= RECORD_TOKEN_BYTES);
            stdout
                .write_all(&record[..RECORD_TOKEN_BYTES])
                .expect("write atomic fixture token");
            let mut body_offset = RECORD_TOKEN_BYTES;
            let mut fragment = 0;
            while body_offset < record.len() {
                let end = (body_offset + fragment_sizes[fragment % fragment_sizes.len()])
                    .min(record.len());
                stdout
                    .write_all(&record[body_offset..end])
                    .expect("write fixture body fragment");
                body_offset = end;
                fragment += 1;
            }
            offset += record.len();
        }
        stdout
            .write_all(&payload[offset..])
            .expect("write fixture payload tail");
        stdout.write_all(END_MARKER).expect("write end marker");
        stdout.flush().expect("flush fixture output");
    }

    #[test]
    fn real_pty_saturation_preserves_records_and_exit_order() {
        let (session, rx, mut transport_output) = spawn_fixture_to_start();
        // Only the Windows branch below takes the session out early.
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut session = Some(session);
        wait_for_saturation(&rx);

        let saturated = rx.stats();
        assert!(saturated.queued_bytes <= PTY_OUTPUT_QUEUE_BYTE_CAPACITY);
        assert!(saturated.queued_chunks <= PTY_OUTPUT_QUEUE_CHUNK_CAPACITY);

        let receive_deadline = Instant::now() + Duration::from_secs(20);
        let mut saw_exit = false;
        let mut teardown_requested = false;
        while Instant::now() < receive_deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    if bytes.windows(4).any(|window| window == b"\x1b[6n")
                        && let Some(session) = &session
                    {
                        session.write_input(b"\x1b[1;1R");
                    }
                    transport_output.extend(bytes);
                    if !teardown_requested && find_bytes(&transport_output, END_MARKER).is_some() {
                        // ConPTY may retain the console host after the test body
                        // has finished. Owned teardown must still cancel it and
                        // deliver Exit after every preceding output byte.
                        #[cfg(windows)]
                        drop(session.take());
                        teardown_requested = true;
                    }
                }
                Ok(PtyChunk::Exit { .. }) => {
                    saw_exit = true;
                    break;
                }
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(async_channel::TryRecvError::Closed) => break,
            }
        }
        assert!(
            saw_exit,
            "fixture exit was not delivered after its output: bytes={}, end_marker={}, stats={:?}",
            transport_output.len(),
            find_bytes(&transport_output, END_MARKER).is_some(),
            rx.stats()
        );

        let payload_start = find_bytes(&transport_output, START_MARKER)
            .map(|index| index + START_MARKER.len())
            .expect("start marker in PTY output");
        let payload_end = find_bytes(&transport_output[payload_start..], END_MARKER)
            .map(|index| payload_start + index)
            .expect("end marker in PTY output");
        let expected_sequences = record_sequences(&fixture_payload());
        let actual_sequences = record_sequences(&transport_output[payload_start..payload_end]);
        assert_eq!(
            actual_sequences, expected_sequences,
            "PTY transport lost, duplicated, or reordered fixture records"
        );

        let drained = rx.stats();
        assert_eq!(drained.queued_bytes, 0);
        assert_eq!(drained.queued_chunks, 0);
        assert!(drained.high_water_bytes <= PTY_OUTPUT_QUEUE_BYTE_CAPACITY);
        assert!(drained.high_water_chunks <= PTY_OUTPUT_QUEUE_CHUNK_CAPACITY);
    }

    #[test]
    fn saturated_real_pty_teardown_returns_promptly() {
        let (session, rx, _output) = spawn_fixture_to_start();
        wait_for_saturation(&rx);

        let started = Instant::now();
        drop(rx);
        drop(session);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "dropping a saturated PTY blocked its owner"
        );
    }

    /// Whether the reader thread has finished and dropped its sender.
    fn wait_for_reader_release(rx: &PtyReceiver, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while rx.inner.inner.rx.sender_count() > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    #[cfg(windows)]
    fn process_is_running(pid: u32) -> bool {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
            fn WaitForSingleObject(handle: *mut std::ffi::c_void, millis: u32) -> u32;
            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        }
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const WAIT_TIMEOUT: u32 = 0x0000_0102;

        // SAFETY: OpenProcess takes plain values and returns null on failure.
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return false;
        }
        // SAFETY: `handle` is a live process handle opened with SYNCHRONIZE
        // above, and it is closed exactly once here.
        unsafe {
            let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
            CloseHandle(handle);
            running
        }
    }

    /// Before Windows 11 24H2, `ClosePseudoConsole` waits until the console's
    /// pending output is drained; from 24H2 on it returns at once, so timing
    /// alone proves nothing on a current host. Dropping the session first must
    /// release a reader parked on a full queue whose receiver is still held
    /// and never drained, so that the reader drains the PTY to EOF itself.
    #[test]
    fn saturated_real_pty_session_first_teardown_releases_reader() {
        let (session, rx, _output) = spawn_fixture_to_start();
        wait_for_saturation(&rx);
        // The queue holds at most 256 KiB of the fixture's 384 KiB payload, so
        // the fixture is still blocked writing the rest into the console.
        #[cfg(windows)]
        assert!(
            process_is_running(session.child_pid.expect("fixture pid")),
            "the fixture finished before teardown, leaving no output pending"
        );

        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let teardown = std::thread::spawn(move || {
            let started = Instant::now();
            drop(session);
            let elapsed = started.elapsed();
            let _ = done_tx.send(elapsed);
        });
        let elapsed = done_rx.recv_timeout(Duration::from_secs(2));
        let released = wait_for_reader_release(&rx, Duration::from_secs(5));
        let held = rx.stats();
        // Also release a failed run cleanly: receiver closure wakes the
        // backpressured reader, allowing the teardown thread to finish.
        drop(rx);
        teardown.join().expect("session teardown thread panicked");
        let elapsed = elapsed.expect("dropping the session first blocked on a saturated PTY");
        assert!(
            elapsed < Duration::from_secs(2),
            "dropping a saturated PTY session blocked before its receiver"
        );
        assert!(
            released,
            "the reader stayed parked on its full queue after the session dropped: {held:?}"
        );
    }

    #[cfg(windows)]
    fn process_handle_count() -> u32 {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn GetProcessHandleCount(process: *mut std::ffi::c_void, handle_count: *mut u32)
            -> i32;
        }

        let mut count = 0;
        // SAFETY: GetCurrentProcess returns the current process pseudo-handle;
        // `count` remains live and writable for the duration of the call.
        let succeeded = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        assert_ne!(succeeded, 0, "GetProcessHandleCount failed");
        count
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "controlled resource-plateau trial; run alone with --test-threads=1"]
    fn repeated_real_pty_saturation_plateaus_process_handles() {
        const ROUNDS: usize = 12;
        const HANDLE_SLACK: u32 = 4;

        // Warm process-global ConPTY/test machinery before taking the baseline.
        real_pty_saturation_preserves_records_and_exit_order();
        saturated_real_pty_teardown_returns_promptly();
        saturated_real_pty_session_first_teardown_releases_reader();
        let baseline = process_handle_count();
        for _ in 0..ROUNDS {
            real_pty_saturation_preserves_records_and_exit_order();
            saturated_real_pty_teardown_returns_promptly();
            saturated_real_pty_session_first_teardown_releases_reader();
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut handles = process_handle_count();
        while handles > baseline + HANDLE_SLACK && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
            handles = process_handle_count();
        }
        assert!(
            handles <= baseline + HANDLE_SLACK,
            "{ROUNDS} real-PTY saturation/teardown rounds retained process handles: baseline={baseline}, final={handles}"
        );
        eprintln!("real-PTY handle plateau: rounds={ROUNDS}, baseline={baseline}, final={handles}");
    }
}

// Windows PATH resolution for npm shims (CreateProcess cannot run #!/bin/sh).
#[cfg(all(test, windows))]
mod windows_spawn_resolve {
    use super::{
        CommandSpec, LaunchWork, PtyChunk, TerminalSession, literal_program_for_spawn,
        resolve_program_for_spawn_windows,
    };
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn literal_launch_refuses_batch_scripts_before_spawning() {
        for extension in ["cmd", "bat"] {
            let path = std::env::temp_dir().join(format!(
                "muxel-literal-{}.{}",
                uuid::Uuid::new_v4(),
                extension
            ));
            std::fs::write(&path, "@echo off\r\n").unwrap();
            let error = literal_program_for_spawn(path.to_str().unwrap())
                .unwrap_err()
                .to_string();
            assert!(error.contains(path.to_str().unwrap()), "{error}");
            assert!(
                error.contains("native executable") && error.contains("--preset"),
                "{error}"
            );
            let spec = CommandSpec::literal(path.display().to_string(), vec![]);
            assert!(
                spec.program_for_spawn().is_err(),
                "final boundary allowed batch target"
            );
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn literal_executable_is_resolved_once_even_with_a_batch_sidecar() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("muxel-native-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("tool.exe");
        std::fs::write(&exe, b"native fixture").unwrap();
        std::fs::write(dir.join("tool.exe.cmd"), b"@echo off\r\n").unwrap();
        let resolved = literal_program_for_spawn(exe.to_str().unwrap()).unwrap();
        assert_eq!(std::path::Path::new(&resolved), exe);
        let spec = CommandSpec::literal(&resolved, vec!["brief".into()]);
        // Exercise the same final-boundary method used by TerminalSession::spawn.
        // The ordinary resolver would prefer tool.exe.cmd on its second lookup.
        assert_eq!(spec.program_for_spawn().unwrap(), resolved);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Invoked as a child of the real ConPTY launch test below. The libtest `--`
    // separator accepts arbitrary filter tokens, letting this executable itself
    // capture the original argv without a shell or another tool dependency.
    #[test]
    fn literal_argv_fixture() {
        let Ok(path) = std::env::var("MUXEL_TEST_ARGV_CAPTURE") else {
            return;
        };
        let args: Vec<_> = std::env::args()
            .skip_while(|arg| arg != "--")
            .skip(1)
            .collect();
        std::fs::write(path, serde_json::to_vec(&args).unwrap()).unwrap();
    }

    #[test]
    fn native_pty_preserves_literal_argv() {
        let _guard = ENV_LOCK.lock().unwrap();
        let capture =
            std::env::temp_dir().join(format!("muxel-argv-{}.json", uuid::Uuid::new_v4()));
        let payload: Vec<String> = [
            "a brief with spaces",
            "say \"hello\"",
            "",
            "--",
            "--background",
            "ampersand & pipe | percent % caret ^",
            "unicode 🦀",
            "trailing\\",
            "white space\\\\",
            "backslashes\\\\\"quote",
            "line one\nline two",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let mut args: Vec<String> = [
            "--exact",
            "session::windows_spawn_resolve::literal_argv_fixture",
            "--nocapture",
            "--",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        args.extend(payload.clone());
        let program =
            literal_program_for_spawn(std::env::current_exe().unwrap().to_str().unwrap()).unwrap();
        let mut spec = CommandSpec::literal(program, args);
        spec.env.push((
            "MUXEL_TEST_ARGV_CAPTURE".into(),
            capture.display().to_string(),
        ));
        let (session, rx) =
            TerminalSession::spawn(spec, 80, 24).expect("spawn native argv fixture");
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut received: Option<Vec<String>> = None;
        while Instant::now() < deadline {
            // ConPTY can keep its output pipe open after the child writes its
            // result. The contract here is argv delivery, not pipe teardown.
            if let Ok(bytes) = std::fs::read(&capture)
                && let Ok(args) = serde_json::from_slice(&bytes)
            {
                received = Some(args);
                break;
            }
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                        session.write_input(b"\x1b[1;1R");
                    }
                }
                Ok(PtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => {
                    break;
                }
                Err(async_channel::TryRecvError::Empty) => {}
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        session.kill();
        drop(_guard);
        let received = received
            .or_else(|| {
                std::fs::read(&capture)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            })
            .expect("native child captured argv");
        std::fs::remove_file(capture).unwrap();
        assert_eq!(received, payload);
    }

    #[test]
    fn prefers_cmd_over_shebang_shim() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("muxel-spawn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shim = dir.join("fakeagent");
        {
            let mut f = std::fs::File::create(&shim).unwrap();
            writeln!(f, "#!/bin/sh").unwrap();
            writeln!(f, "echo hi").unwrap();
        }
        let cmd = dir.join("fakeagent.cmd");
        {
            let mut f = std::fs::File::create(&cmd).unwrap();
            writeln!(f, "@echo off").unwrap();
        }

        let prev = std::env::var_os("PATH");
        let prev_pathext = std::env::var_os("PATHEXT");
        let mut path = dir.as_os_str().to_owned();
        path.push(";");
        if let Some(p) = &prev {
            path.push(p);
        }
        // SAFETY: single-threaded unit test; PATH restored before return.
        unsafe {
            std::env::set_var("PATH", &path);
            std::env::set_var("PATHEXT", ".COM;.EXE;.BAT;.CMD");
        }

        let resolved = resolve_program_for_spawn_windows("fakeagent");
        assert!(
            resolved.to_ascii_lowercase().ends_with("fakeagent.cmd"),
            "expected .cmd, got {resolved}"
        );

        unsafe {
            match prev {
                Some(p) => std::env::set_var("PATH", p),
                None => std::env::remove_var("PATH"),
            }
            match prev_pathext {
                Some(p) => std::env::set_var("PATHEXT", p),
                None => std::env::remove_var("PATHEXT"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_cmd_prefers_its_packaged_native_executable() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("muxel-codex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (package, target) = if cfg!(target_arch = "aarch64") {
            ("codex-win32-arm64", "aarch64-pc-windows-msvc")
        } else {
            ("codex-win32-x64", "x86_64-pc-windows-msvc")
        };
        let native = dir
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("node_modules")
            .join("@openai")
            .join(package)
            .join("vendor")
            .join(target)
            .join("bin")
            .join("codex.exe");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        std::fs::write(dir.join("codex.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(&native, b"fixture").unwrap();

        let prev = std::env::var_os("PATH");
        let prev_pathext = std::env::var_os("PATHEXT");
        unsafe {
            std::env::set_var("PATH", &dir);
            std::env::set_var("PATHEXT", ".COM;.EXE;.BAT;.CMD");
        }
        let resolved = resolve_program_for_spawn_windows("codex");
        let literal = literal_program_for_spawn("codex")
            .expect("packaged native Codex supports literal argv");
        unsafe {
            match prev {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
            match prev_pathext {
                Some(value) => std::env::set_var("PATHEXT", value),
                None => std::env::remove_var("PATHEXT"),
            }
        }

        assert_eq!(std::path::PathBuf::from(resolved), native);
        assert_eq!(std::path::PathBuf::from(literal), native);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_runner_preserves_argument_boundaries_and_empty_positions() {
        let dir = std::env::temp_dir().join(format!("muxel-batch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let command = dir.join("echo-one.cmd");
        std::fs::write(&command, "@echo off\r\necho ARGS=[%~1][%~2][%~3]\r\n").unwrap();
        let spec = CommandSpec::program(
            command.to_string_lossy(),
            vec![
                "Reply with exactly OK".to_string(),
                String::new(),
                "--version".to_string(),
            ],
        );
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn batch fixture");
        const EXPECTED: &[u8] = b"ARGS=[Reply with exactly OK][][--version]";
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut output = Vec::new();
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                        session.write_input(b"\x1b[1;1R");
                    }
                    output.extend(bytes);
                    if output
                        .windows(EXPECTED.len())
                        .any(|window| window == EXPECTED)
                    {
                        break;
                    }
                }
                Ok(PtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => break,
                Err(async_channel::TryRecvError::Empty) => {}
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = String::from_utf8_lossy(&output);
        assert!(
            output
                .as_bytes()
                .windows(EXPECTED.len())
                .any(|window| window == EXPECTED),
            "batch runner changed argument boundaries: {output:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn muse_windows_shim_resolves_only_its_selected_native_binary() {
        let dir = std::env::temp_dir().join(format!("muxel-muse-resolve-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let shim = dir.join("muse.cmd");
        let native = dir.join("muse-bin-1.4.8-R6256.1.exe");
        std::fs::write(&shim, "@exit /b 0").unwrap();
        std::fs::write(dir.join(".muse-version"), "1.4.8-R6256.1\n").unwrap();
        std::fs::write(&native, []).unwrap();
        let spec = CommandSpec::program(shim.to_str().unwrap(), vec![]);
        let resolved = spec.program_for_spawn().unwrap();
        assert_eq!(resolved, native.to_string_lossy());
        assert_eq!(spec.classify_launch_work(&resolved), LaunchWork::Agent);
        let spec = spec.with_status_program(None);
        assert_eq!(spec.classify_launch_work(&resolved), LaunchWork::Agent);
        std::fs::write(dir.join(".muse-version"), "../other").unwrap();
        assert_eq!(
            resolve_program_for_spawn_windows(shim.to_str().unwrap()),
            shim.to_string_lossy()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Manual installed-tool smoke test for the full PTY launch path. Ignored in
    /// CI because Codex is not a repo dependency; run it on Windows when changing
    /// npm shim resolution or launch-time instructions.
    #[test]
    #[ignore = "requires an installed npm Codex CLI"]
    fn installed_codex_accepts_instruction_argv_through_pty() {
        let resolved = resolve_program_for_spawn_windows("codex");
        assert!(
            resolved.to_ascii_lowercase().ends_with("codex.exe"),
            "installed Codex did not resolve to its packaged native executable: {resolved}"
        );
        let instruction = muxel_core::codex_developer_instructions_override(
            "Use [name](file:///D:/dev/project/file.rs#L12C4); keep <targets> exact.",
        );
        let spec = CommandSpec::program(
            "codex",
            vec!["--config".to_string(), instruction, "--version".to_string()],
        );
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn Codex");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                        session.write_input(b"\x1b[1;1R");
                    }
                    output.extend(bytes);
                }
                Ok(PtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => break,
                Err(async_channel::TryRecvError::Empty) => {}
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = String::from_utf8_lossy(&output);
        assert!(
            output.contains("codex-cli"),
            "Codex did not reach its public CLI: {output:?}"
        );
    }
}

#[cfg(test)]
mod runtime_fact_tests {
    use super::{
        CommandSpec, PtyOutput, RESIZE_SETTLE, TerminalSession, draft_after_input, next_input_state,
    };
    use crate::listener::SWITCH_SLACK;
    use async_channel::TryRecvError;
    use parking_lot::Mutex;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant, SystemTime};

    #[test]
    fn draft_state_changes_only_for_admitted_input_or_submission() {
        assert!(!draft_after_input(false, false, false));
        assert!(draft_after_input(false, false, true));
        assert!(!draft_after_input(true, true, true));
        assert!(draft_after_input(true, false, true));
    }

    #[test]
    fn every_input_write_advances_the_revision_and_only_text_moves_the_draft() {
        let state = |rev: u64, draft: bool| (rev << 1) | u64::from(draft);
        assert_eq!(
            next_input_state(state(4, false), Some(false)),
            state(5, true)
        );
        assert_eq!(
            next_input_state(state(4, true), Some(true)),
            state(5, false)
        );
        // A mouse or wheel report leaves the draft as it was.
        assert_eq!(next_input_state(state(4, true), None), state(5, true));
        assert_eq!(next_input_state(state(4, false), None), state(5, false));
    }

    #[test]
    fn runtime_invalidations_are_bounded_and_input_facts_are_atomic() {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);

        let (session, _output) = TerminalSession::spawn(spec, 80, 24).expect("spawn fixture");
        let events = session.runtime_events();

        session.write_input(b"x");
        assert_eq!(session.input_snapshot(), (1, true));
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

        // A soft newline is ordinary draft input; the view deliberately does
        // not mark it as a turn submission.
        session.write_input(b"\x1b\r");
        assert_eq!(session.input_snapshot(), (2, true));

        session.mark_turn_submitted();
        session.write_input(b"\r");
        assert_eq!(session.input_snapshot(), (3, false));
        assert_eq!(events.try_recv(), Ok(()));
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

        // Read long before the provider switched; then the switch is reported.
        let now = SystemTime::now();
        let mut stale = PtyOutput::default();
        stale.push(b"\x1b]0;stale title\x07\x07", now - Duration::from_secs(10));
        session.process_drained(&stale);
        assert!(session.has_bell());
        session.provider_switched(now, now);
        // The retired conversation's bell goes with its title.
        assert!(!session.has_bell());
        assert_eq!(session.title(), None);
        let read = session.runtime_evidence(None);
        assert!(read.titles.is_empty());
        assert!(!read.overflowed);
        assert!(!read.submitted);
        assert_eq!(events.try_recv(), Ok(()));
        session.clear_bell();
        assert_eq!(events.try_recv(), Ok(()));

        assert!(session.resize(81, 24));
        std::thread::sleep(RESIZE_SETTLE + Duration::from_millis(10));
        assert!(!session.resize(81, 24));
        assert_eq!(events.try_recv(), Ok(()));
        session.kill();
    }

    #[test]
    fn capacity_replay_keeps_new_title_and_bell_on_their_fresh_read() {
        const FILL: usize = 0x20_0000 - 2;
        for title_event in [true, false] {
            let session = fixture();
            let first = uuid::Uuid::new_v4();
            let next = uuid::Uuid::new_v4();
            session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());

            let old = SystemTime::now() - Duration::from_secs(10);
            let mut frame = b"\x1b[?2026h".to_vec();
            frame.resize(frame.len() + FILL, 0);
            let mut output = PtyOutput::default();
            output.push(&frame, old);
            session.process_drained(&output);
            assert_eq!(session.processor.lock().sync_bytes_count(), FILL);

            let hook = SystemTime::now();
            session.provider_switched(hook, hook);
            let switched = session.binding_revision();
            let fresh = hook + SWITCH_SLACK + Duration::from_secs(1);
            let mut output = PtyOutput::default();
            if title_event {
                output.push(format!("\x1b]0;{next} | Ready\x07").as_bytes(), fresh);
            } else {
                output.push(b"\x07", fresh);
            }
            session.process_drained(&output);
            if title_event {
                assert!(
                    session.binding_revision() > switched,
                    "a fresh UUID title must bind after capacity replay"
                );
                assert!(
                    session
                        .session_id_hint()
                        .unwrap()
                        .starts_with(&next.to_string())
                );
            } else {
                assert!(
                    session.has_bell(),
                    "a fresh bell must survive capacity replay"
                );
            }
            session.kill();
        }
    }

    #[test]
    fn capacity_replay_preserves_an_osc_that_started_in_the_old_frame() {
        const FILL: usize = 0x20_0000 - 2;
        let session = fixture();
        let first = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        let fresh = uuid::Uuid::new_v4();
        session.process_probe_output(format!("\x1b]0;{first} | Working\x07").as_bytes());

        let old = SystemTime::now() - Duration::from_secs(10);
        let prefix = format!("\x1b]0;{stale} | Ready");
        let mut frame = b"\x1b[?2026h".to_vec();
        frame.resize(frame.len() + FILL - prefix.len(), 0);
        frame.extend_from_slice(prefix.as_bytes());
        let mut output = PtyOutput::default();
        output.push(&frame, old);
        session.process_drained(&output);
        assert_eq!(session.processor.lock().sync_bytes_count(), FILL);

        let hook = SystemTime::now();
        session.provider_switched(hook, hook);
        let switched = session.binding_revision();
        let fresh_at = hook + SWITCH_SLACK + Duration::from_secs(1);
        let mut output = PtyOutput::default();
        output.push(b"\x07", fresh_at);
        session.process_drained(&output);
        assert_eq!(session.binding_revision(), switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&first.to_string())
        );

        let mut output = PtyOutput::default();
        output.push(format!("\x1b]0;{fresh} | Ready\x07").as_bytes(), fresh_at);
        session.process_drained(&output);
        assert!(session.binding_revision() > switched);
        assert!(
            session
                .session_id_hint()
                .unwrap()
                .starts_with(&fresh.to_string())
        );
        session.kill();
    }

    #[test]
    fn fresh_program_reports_survive_capacity_replay_of_an_old_frame() {
        const FILL: usize = 0x20_0000 - 2;
        for ending in [b"\x07".as_slice(), b"\x1b\\", b"\x1b"] {
            let session = fixture();
            let first = uuid::Uuid::new_v4();
            session.process_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
            let old = SystemTime::now() - Duration::from_secs(10);
            let mut frame = b"\x1b[?2026h".to_vec();
            frame.resize(frame.len() + FILL, 0);
            let mut output = PtyOutput::default();
            output.push(&frame, old);
            session.process_drained(&output);
            assert_eq!(session.processor.lock().sync_bytes_count(), FILL);
            assert!(
                session
                    .processor
                    .lock()
                    .sync_timeout()
                    .sync_timeout()
                    .is_some()
            );

            let hook = SystemTime::now();
            session.provider_switched(hook, hook);
            let switched = session.binding_revision();
            let fresh = hook + SWITCH_SLACK + Duration::from_secs(1);
            let mut report = b"\x1b]7501;state=working".to_vec();
            report.extend_from_slice(ending);
            let mut output = PtyOutput::default();
            output.push(&report, fresh);
            session.process_drained(&output);
            if ending == b"\x1b" {
                assert_eq!(session.program_status_snapshot().root, None);
                let mut output = PtyOutput::default();
                output.push(b"\\", fresh);
                session.process_drained(&output);
            }
            assert_eq!(session.binding_revision(), switched);
            assert_eq!(
                session.program_status_snapshot().root.unwrap().state,
                crate::program_status::ProgramState::Working
            );
            session.kill();
        }
    }

    #[test]
    fn capacity_replay_cannot_refresh_an_old_partial_program_report() {
        const FILL: usize = 0x20_0000 - 2;
        for ending in [b"\x07".as_slice(), b"\x1b\\"] {
            let session = fixture();
            let first = uuid::Uuid::new_v4();
            session.process_output(format!("\x1b]0;{first} | Working\x07").as_bytes());
            let old = SystemTime::now() - Duration::from_secs(10);
            let prefix = b"\x1b]7501;state=done";
            let mut frame = b"\x1b[?2026h".to_vec();
            frame.resize(frame.len() + FILL - prefix.len(), 0);
            frame.extend_from_slice(prefix);
            let mut output = PtyOutput::default();
            output.push(&frame, old);
            session.process_drained(&output);
            assert_eq!(session.processor.lock().sync_bytes_count(), FILL);
            assert!(
                session
                    .processor
                    .lock()
                    .sync_timeout()
                    .sync_timeout()
                    .is_some()
            );

            let hook = SystemTime::now();
            session.provider_switched(hook, hook);
            let switched = session.binding_revision();
            let fresh = hook + SWITCH_SLACK + Duration::from_secs(1);
            let mut output = PtyOutput::default();
            output.push(ending, fresh);
            session.process_drained(&output);
            assert_eq!(session.binding_revision(), switched);
            assert_eq!(session.program_status_snapshot().root, None);
            let mut output = PtyOutput::default();
            output.push(b"\x1b]7501;state=working\x07", fresh);
            session.process_drained(&output);
            assert_eq!(
                session.program_status_snapshot().root.unwrap().state,
                crate::program_status::ProgramState::Working
            );
            session.kill();
        }
    }

    #[test]
    fn queued_and_cross_boundary_reports_cannot_restore_a_retired_binding() {
        let session = fixture();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(10);
        let mut first = PtyOutput::default();
        first.push(b"\x1b]7501;state=working\x07", old);
        session.process_drained(&first);
        assert!(session.program_status_snapshot().root.is_some());

        session.provider_switched_at(now, now, now);
        let mut queued = PtyOutput::default();
        queued.push(b"\x1b]7501;state=done\x07", old);
        session.process_drained(&queued);
        let snapshot = session.program_status_snapshot();
        assert_eq!(snapshot.root, None);
        assert_eq!(snapshot.explicit_completions, 0);

        let mut ambiguous_start = PtyOutput::default();
        ambiguous_start.push(b"\x1b]7501;state=done", now + Duration::from_secs(1));
        session.process_drained(&ambiguous_start);
        let mut fresh_end = PtyOutput::default();
        fresh_end.push(b"\x07", now + Duration::from_secs(10));
        session.process_drained(&fresh_end);
        assert_eq!(session.program_status_snapshot().root, None);

        // The first half of this frame is parsed before another switch; its
        // terminator arrives in a fresh read after the boundary.
        let before = now + Duration::from_secs(20);
        let mut partial = PtyOutput::default();
        partial.push(b"\x1b]7501;state=done", before);
        session.process_drained(&partial);
        session.provider_switched_at(before, before, before);
        let mut ending = PtyOutput::default();
        ending.push(b"\x07", before + Duration::from_secs(10));
        session.process_drained(&ending);
        assert_eq!(session.program_status_snapshot().root, None);

        let mut new = PtyOutput::default();
        new.push(
            b"\x1b]7501;state=working\x07",
            before + Duration::from_secs(11),
        );
        session.process_drained(&new);
        assert_eq!(
            session.program_status_snapshot().root.unwrap().state,
            crate::program_status::ProgramState::Working
        );
        session.kill();
    }

    #[test]
    fn failed_submission_admission_leaves_no_facts_or_pending_marker() {
        struct RefuseSubmission {
            on_flush: bool,
        }
        impl std::io::Write for RefuseSubmission {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.on_flush {
                    Ok(bytes.len())
                } else {
                    Err(std::io::ErrorKind::BrokenPipe.into())
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }

        for on_flush in [false, true] {
            let session = fixture();
            session.paste("prompt");
            let pasted = session.input_snapshot();
            let events = session.runtime_events();
            *session.writer.lock() = Box::new(RefuseSubmission { on_flush });
            assert!(session.try_submit_input(b"\r").is_err());
            assert_eq!(session.input_snapshot(), pasted);
            assert!(!session.has_submitted_turn());
            assert_eq!(session.first_submission_at(), None);
            assert!(!session.runtime_evidence(None).submitted);
            assert!(!session.submission_pending.load(Ordering::Acquire));
            assert!(events.is_empty());

            // A recovered writer must treat the next key as ordinary draft
            // input, and only the following successful Enter as a submission.
            *session.writer.lock() = Box::new(std::io::sink());
            session.try_write_input(b"x").unwrap();
            assert_eq!(session.input_snapshot(), (pasted.0 + 1, true));
            assert!(events.is_empty());
            session.try_submit_input(b"\r").unwrap();
            assert_eq!(session.input_snapshot(), (pasted.0 + 2, false));
            assert!(session.has_submitted_turn());
            assert!(session.first_submission_at().is_some());
            assert!(session.runtime_evidence(None).submitted);
            assert_eq!(events.try_recv(), Ok(()));
            session.kill();
        }
    }

    #[test]
    fn resume_selector_submission_keeps_its_pre_admission_timestamp() {
        struct HookDuringAdmission {
            hook_at: Arc<Mutex<Option<SystemTime>>>,
        }
        impl std::io::Write for HookDuringAdmission {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                assert_eq!(bytes, b"\r");
                // The writer has admitted Enter; the provider can publish its
                // resume hook before write_all/flush return to the caller.
                *self.hook_at.lock() = Some(SystemTime::now());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                let hook_at = self.hook_at.lock().expect("Enter admitted");
                // Establish a strict order even on a coarse wall clock. There
                // is no scheduling race or fixed sleep in the assertion.
                let deadline = Instant::now() + Duration::from_secs(1);
                while SystemTime::now() <= hook_at {
                    assert!(Instant::now() < deadline, "wall clock did not advance");
                    std::thread::yield_now();
                }
                Ok(())
            }
        }

        let session = fixture();
        session.paste("/resume replacement");
        let pasted = session.input_snapshot();
        let hook_at = Arc::new(Mutex::new(None));
        *session.writer.lock() = Box::new(HookDuringAdmission {
            hook_at: hook_at.clone(),
        });
        session.try_submit_input(b"\r").unwrap();
        let submitted = session.input_snapshot();
        let hook_at = hook_at.lock().expect("hook published during admission");
        let first_submission_at = session.first_submission_at().expect("Enter submitted");
        assert!(first_submission_at >= session.launched_at());
        assert!(first_submission_at <= hook_at);
        // Muxel learns of the hook after the writer returns. Its timestamp,
        // not the time the report was read, decides who received the Enter.
        session.provider_switched_at(hook_at, hook_at, SystemTime::now());
        let replacement_submitted = session.runtime_evidence(None).submitted;
        let launch_submitted = session.has_submitted_turn();

        // A later submission really does belong to the replacement.
        *session.writer.lock() = Box::new(std::io::sink());
        session.try_submit_input(b"\r").unwrap();
        assert_eq!(session.first_submission_at(), Some(first_submission_at));
        let later_submitted = session.runtime_evidence(None).submitted;
        session.kill();

        assert_eq!(submitted, (pasted.0 + 1, false));
        assert!(launch_submitted);
        assert!(
            !replacement_submitted,
            "the resume selector Enter must not arm the replacement conversation"
        );
        assert!(later_submitted, "a later Enter must still arm a turn");
    }

    fn fixture() -> std::sync::Arc<TerminalSession> {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        TerminalSession::spawn(spec, 80, 24)
            .expect("spawn fixture")
            .0
    }

    #[test]
    fn refused_pty_input_still_guards_a_delayed_enter_until_restart_holds_input() {
        let session = fixture();
        session.input_closed.store(true, Ordering::Release);
        let revisions = || (session.input_rev(), session.prompt_input_rev());
        assert!(session.try_write_input(b"x").is_err());
        assert_eq!(revisions(), (1, 1));
        session.process_probe_output(b"\x1b[?1003h");
        session.report_mouse_motion(1, 0, None, false, false, false);
        assert_eq!(revisions(), (2, 1), "hover permits the first Enter");
        session.report_mouse_button(1, 0, 0, true, false, false, false);
        assert_eq!(revisions(), (3, 2), "a press withholds Enter");

        let _fence = session.hold_for_departure();
        assert!(session.try_write_input(b"y").is_err());
        session.report_mouse_button(1, 0, 0, false, false, false, false);
        assert_eq!(revisions(), (3, 2), "Restart holds both input routes");
        session.kill();
    }

    #[test]
    fn a_paste_encoded_as_windows_codex_keys_is_still_a_draft() {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (mut session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn fixture");
        let inner = std::sync::Arc::get_mut(&mut session).expect("fresh session");
        inner.control_paste = crate::control_paste::ControlPaste::WindowsCodex;
        session.try_paste("half a prompt").unwrap();
        assert!(session.unsent_text());
        session.kill();
    }

    #[test]
    fn only_text_that_was_not_sent_is_unsent() {
        let session = fixture();
        let shortcuts = ["\t", "\x1b", "\x1b[A", "\x1b[Z", "\x7f", "\x1bv", "\x03"];
        for keys in shortcuts {
            session.write_input(keys.as_bytes());
            assert!(!session.unsent_text(), "{keys:?}");
        }
        for text in ["a", " ", "ü", "\x1b[200~pasted\x1b[201~"] {
            session.write_input(text.as_bytes());
            session.write_input(b"\x7f");
            assert!(session.unsent_text(), "{text:?}");
            session.mark_turn_submitted();
            session.write_input(b"\r");
            assert!(!session.unsent_text(), "{text:?} was sent");
        }
        session.kill();
    }

    #[test]
    fn pointer_reports_advance_the_input_revision_but_not_the_draft() {
        let session = fixture();
        session.write_input(b"x");
        let (typed, draft) = session.input_snapshot();
        assert!(draft);
        session.report_mouse_button(0, 0, 0, true, false, false, false);
        session.report_mouse_button(0, 0, 0, false, false, false, false);
        assert_eq!(session.input_snapshot(), (typed + 2, true));
        // A wheel turn that only scrolls muxel's own scrollback never reaches
        // the program.
        session.scroll_wheel(-40.0, 20.0, 0, 0);
        assert_eq!(session.input_snapshot(), (typed + 2, true));
        session.kill();
    }
}

// These tests spawn `/bin/sh` and `/bin/cat`, so they are Unix-only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line, Point as GridPoint};
    use std::time::{Duration, Instant};

    /// A dropped/pasted filename must be shell-quoted so it lands as an inert
    /// argument and can't run when the user hits Enter. Regression for the
    /// `{:?}` (Debug, not shell) quoting that left `$(…)`/backticks live.
    #[test]
    fn paste_paths_quoting_blocks_injection() {
        let quote_path_for_shell =
            |path: &str| muxel_core::path_paste::quote_path(PasteShell::Posix, path).unwrap();
        // Command-substitution payload → wrapped whole, nothing executes.
        assert_eq!(
            quote_path_for_shell("/tmp/$(touch pwned).txt"),
            "'/tmp/$(touch pwned).txt'"
        );
        // Backtick payload → likewise inert.
        assert_eq!(quote_path_for_shell("`id`.txt"), "'`id`.txt'");
        // Embedded single quote is escaped, not left to close the quote early.
        assert_eq!(quote_path_for_shell("a'b"), "'a'\\''b'");
        // Ordinary paths pass through unwrapped (sh_quote fast path).
        assert_eq!(quote_path_for_shell("/home/u/file.txt"), "/home/u/file.txt");
    }

    /// A forwarded mouse press must be remembered so the mouse-up handler can
    /// always emit the matching release (even if the pointer left the pane),
    /// and the release must clear it — otherwise the child app is left with a
    /// phantom held button.
    #[test]
    fn mouse_press_release_pairing() {
        let (session, _rx) =
            TerminalSession::spawn(CommandSpec::program("/bin/cat", vec![]), 80, 24)
                .expect("spawn");
        assert_eq!(session.mouse_press_pending(), None);
        session.report_mouse_button(3, 4, 0, true, false, false, false);
        assert_eq!(session.mouse_press_pending(), Some(0));
        session.report_mouse_button(3, 4, 0, false, false, false, false);
        assert_eq!(session.mouse_press_pending(), None);
    }

    /// A device-attributes query is answered by the PTY reader thread, without
    /// waiting for the UI to drain the output. A reply that waited could miss the
    /// asker's window: tmux then forwards it to the pane as typed keys, and a
    /// remote agent's prompt fills with `0;2501;1c`. Nothing here ever calls
    /// `process_output`, yet the child must still get its answer.
    #[test]
    fn device_attributes_are_answered_without_draining_output() {
        let out = std::env::temp_dir().join(format!("muxel-da-{}", Uuid::new_v4()));
        let script = format!(
            "stty raw -echo; printf '\\033[>c'; head -c 12 > '{}'",
            out.display()
        );
        let (session, rx) = TerminalSession::spawn(
            CommandSpec::program("/bin/sh", vec!["-c".into(), script]),
            80,
            24,
        )
        .expect("spawn");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.try_recv() {
                Ok(PtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => break,
                Ok(PtyChunk::Output(_)) | Err(async_channel::TryRecvError::Empty) => {}
            }
            if Instant::now() > deadline {
                session.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let reply = std::fs::read(&out).unwrap_or_default();
        let _ = std::fs::remove_file(&out);
        assert_eq!(String::from_utf8_lossy(&reply), "\x1b[>0;2501;1c");
    }

    #[test]
    fn program_status_answer_reaches_a_unix_child_before_da() {
        let out = std::env::temp_dir().join(format!("muxel-psp-{}", Uuid::new_v4()));
        let expected = format!("{}\x1b[?6c", crate::program_status::CAPABILITY_REPLY);
        let script = format!(
            "stty raw -echo; printf '\\033]7501;?\\033\\\\\\033[c'; head -c {} > '{}'",
            expected.len(),
            out.display()
        );
        let (session, rx) = TerminalSession::spawn(
            CommandSpec::program("/bin/sh", vec!["-c".into(), script]),
            80,
            24,
        )
        .expect("spawn");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.try_recv() {
                Ok(PtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => break,
                Ok(PtyChunk::Output(_)) | Err(async_channel::TryRecvError::Empty) => {}
            }
            if Instant::now() > deadline {
                session.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let reply = std::fs::read(&out).unwrap_or_default();
        let _ = std::fs::remove_file(&out);
        assert_eq!(reply, expected.as_bytes());
    }

    /// End-to-end check of the backend: spawn a process, drain its PTY output
    /// through the VTE parser, and confirm the text lands in the emulator grid.
    #[test]
    fn output_lands_in_grid() {
        let spec = CommandSpec::program("/bin/sh", vec!["-c".into(), "printf 'MUXEL_OK'".into()]);
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.recv_blocking() {
                Ok(PtyChunk::Output(bytes)) => session.process_output(&bytes),
                Ok(PtyChunk::Exit { .. }) => break,
                Err(_) => break,
            }
            if Instant::now() > deadline {
                break;
            }
        }

        let text = session.with_term(|term| {
            let grid = term.grid();
            let mut s = String::new();
            for row in 0..grid.screen_lines() {
                for col in 0..grid.columns() {
                    s.push(
                        grid[GridPoint {
                            line: Line(row as i32),
                            column: Column(col),
                        }]
                        .c,
                    );
                }
            }
            s
        });

        assert!(
            text.contains("MUXEL_OK"),
            "grid did not contain expected output; got: {:?}",
            text.trim()
        );
    }

    /// `visible_text()` returns the screen so status detection can scan it for
    /// markers like the Claude "esc to interrupt" working footer.
    #[test]
    fn visible_text_scans_screen_for_markers() {
        let spec = CommandSpec::program(
            "/bin/sh",
            vec!["-c".into(), "printf 'foo esc to interrupt bar'".into()],
        );
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.recv_blocking() {
                Ok(PtyChunk::Output(bytes)) => session.process_output(&bytes),
                Ok(PtyChunk::Exit { .. }) => break,
                Err(_) => break,
            }
            if Instant::now() > deadline {
                break;
            }
        }
        let screen = session.visible_text();
        assert!(
            screen.contains("esc to interrupt"),
            "visible_text should expose the marker; got: {:?}",
            screen.trim()
        );
        assert!(
            !screen.contains("❯ 1."),
            "no permission prompt was rendered"
        );
    }

    #[test]
    fn write_input_reaches_child() {
        // `cat` echoes stdin back; feed it a line and confirm it shows up.
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        session.write_input(b"hello-muxel\n");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while Instant::now() < deadline && !seen {
            match rx.recv_blocking() {
                Ok(PtyChunk::Output(bytes)) => {
                    session.process_output(&bytes);
                    let text = session.with_term(|term| {
                        let grid = term.grid();
                        let mut s = String::new();
                        for row in 0..grid.screen_lines() {
                            for col in 0..grid.columns() {
                                s.push(
                                    grid[GridPoint {
                                        line: Line(row as i32),
                                        column: Column(col),
                                    }]
                                    .c,
                                );
                            }
                        }
                        s
                    });
                    if text.contains("hello-muxel") {
                        seen = true;
                    }
                }
                Ok(PtyChunk::Exit { .. }) | Err(_) => break,
            }
        }
        session.kill();
        assert!(seen, "child did not echo written input back into the grid");
    }

    /// OSC-52 copy: the base64 payload is decoded by alacritty and queued for
    /// the view to land on the system clipboard.
    #[test]
    fn osc52_store_lands_in_pending_queue() {
        use alacritty_terminal::term::ClipboardType;
        let (session, _rx) =
            TerminalSession::spawn(CommandSpec::program("/bin/cat", vec![]), 80, 24)
                .expect("spawn");
        session.process_output(b"\x1b]52;c;aGVsbG8=\x07"); // base64("hello")
        let stores = session.take_clipboard_stores();
        assert_eq!(stores.len(), 1);
        assert_eq!(stores[0].0, ClipboardType::Clipboard);
        assert_eq!(stores[0].1, "hello");
        assert!(
            session.take_clipboard_stores().is_empty(),
            "drained on take"
        );
        session.kill();
    }

    /// `recent_text()` reaches into scrollback, rejoins soft-wrapped rows and skips
    /// the placeholder cell behind each wide glyph — read-aloud needs a reply that
    /// scrolled off the screen, as the lines the agent actually wrote.
    #[test]
    fn recent_text_reads_scrollback_and_rejoins_wraps() {
        let (session, _rx) =
            TerminalSession::spawn(CommandSpec::program("/bin/cat", vec![]), 20, 5).expect("spawn");
        session.process_output("0123456789ABCDEFGHIJKLMNOP\r\n".as_bytes());
        for i in 1..=8 {
            session.process_output(format!("line {i}\r\n").as_bytes());
        }
        session.process_output("日本 done\r\n".as_bytes());

        let all = session.recent_text(1000);
        assert!(
            all.contains("0123456789ABCDEFGHIJKLMNOP\n"),
            "wrapped row not rejoined / history not read: {all:?}"
        );
        assert!(all.contains("line 1\nline 2\n"), "{all:?}");
        assert!(
            all.contains("日本 done\n"),
            "wide-glyph spacer leaked: {all:?}"
        );
        // A small window is the bottom of the buffer, not the top.
        let tail = session.recent_text(3);
        assert!(!tail.contains("line 1"), "{tail:?}");
        assert!(tail.contains("日本 done"), "{tail:?}");
        session.kill();
    }

    /// Collect raw PTY bytes until `needle` shows up (the reply written to the
    /// child's stdin is echoed back by the tty/cat). Non-blocking receive with a
    /// hard deadline — `cat` never exits, so a blocking recv would hang the test
    /// binary forever if the reply never arrives.
    fn wait_for_reply(rx: &PtyReceiver, needle: &[u8]) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen: Vec<u8> = Vec::new();
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    seen.extend_from_slice(&bytes);
                    if seen.windows(needle.len()).any(|w| w == needle) {
                        return true;
                    }
                }
                Ok(PtyChunk::Exit { .. }) => return false,
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => return false,
            }
        }
        false
    }

    /// OSC-52 read probe: answered with a well-formed EMPTY reply — support is
    /// detectable, but the clipboard never leaks to the child. The query comes
    /// from the child, since the reader thread is what answers it. The needle is
    /// the reply as the tty echoes it, control chars in caret notation (`ESC` →
    /// `^[`, `BEL` → `^G`): nothing between `c;` and the terminator, and unlike
    /// the raw query the child printed.
    #[test]
    fn osc52_load_answers_empty() {
        let (session, rx) = TerminalSession::spawn(
            CommandSpec::program(
                "/bin/sh",
                vec!["-c".into(), "printf '\\033]52;c;?\\007'; exec cat".into()],
            ),
            80,
            24,
        )
        .expect("spawn");
        assert!(
            wait_for_reply(&rx, b"^[]52;c;^G"),
            "empty OSC-52 reply should reach the PTY"
        );
        session.kill();
    }

    #[cfg(unix)]
    #[test]
    fn uuid_title_tracks_session_switch_and_ignores_display_title() {
        let (session, _rx) =
            TerminalSession::spawn(CommandSpec::program("/bin/cat", vec![]), 80, 24)
                .expect("spawn");
        let id = "019f95d7-db31-7db0-904d-9e08330e0000";
        let resumed = "019f95d7-db31-7db0-904d-9e08330e0001";
        session.process_output(format!("\x1b]0;{id}\x07").as_bytes());
        session.process_output(b"\x1b]0;Review changes\x07");
        assert_eq!(session.title().as_deref(), Some("Review changes"));
        assert_eq!(session.session_id_hint().as_deref(), Some(id));
        session.process_output(format!("\x1b]0;{resumed}\x07").as_bytes());
        assert_eq!(session.session_id_hint().as_deref(), Some(resumed));
        session.kill();
    }

    /// The reader thread harvests the child's exit code after EOF, so the app
    /// can tell a clean exit from a crash.
    #[test]
    fn exit_code_is_reported() {
        let (_session, rx) = TerminalSession::spawn(
            CommandSpec::program("/bin/sh", vec!["-c".into(), "exit 7".into()]),
            80,
            24,
        )
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(
                Instant::now() < deadline,
                "no exit chunk within the deadline"
            );
            match rx.try_recv() {
                Ok(PtyChunk::Output(_)) => {}
                Ok(PtyChunk::Exit {
                    code,
                    signal,
                    read_error,
                }) => {
                    assert_eq!(code, Some(7));
                    assert_eq!(signal, None, "a normal exit carries no signal");
                    assert_eq!(read_error, None, "a normal exit is a clean EOF");
                    break;
                }
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("channel closed without an exit chunk")
                }
            }
        }
    }

    /// A signalled child reports `code = 1` (portable_pty substitutes 1 when the
    /// OS gives no exit code), which is indistinguishable from a real `exit(1)`
    /// unless the signal name comes with it. Dropping the signal is what left a
    /// pane full of dead agents looking exactly like four crashed ones.
    #[test]
    fn signal_is_reported_alongside_the_substituted_code() {
        let (_session, rx) = TerminalSession::spawn(
            // The shell SIGKILLs itself: no exit code, only a signal.
            CommandSpec::program("/bin/sh", vec!["-c".into(), "kill -9 $$".into()]),
            80,
            24,
        )
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(
                Instant::now() < deadline,
                "no exit chunk within the deadline"
            );
            match rx.try_recv() {
                Ok(PtyChunk::Output(_)) => {}
                Ok(PtyChunk::Exit { code, signal, .. }) => {
                    assert_eq!(
                        code,
                        Some(1),
                        "portable_pty substitutes 1 for a signalled child"
                    );
                    assert!(
                        signal.is_some(),
                        "the signal name must survive, or `code=1` is ambiguous"
                    );
                    break;
                }
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("channel closed without an exit chunk")
                }
            }
        }
    }

    /// Closing a pane drops the UI receiver, and the kill may land while output
    /// is still in flight. The reader must reap the child anyway — it used to
    /// bail out on the failed send without waiting, leaving a permanent zombie
    /// (and its exit code unharvested) for every close with pending output.
    #[cfg(target_os = "linux")]
    #[test]
    fn child_is_reaped_after_receiver_drop() {
        let (session, rx) =
            TerminalSession::spawn(CommandSpec::program("/bin/cat", vec![]), 80, 24)
                .expect("spawn");
        let pid = session.child_pid.expect("child pid");
        // UI gone first; then trigger output so the reader hits the dead channel.
        drop(rx);
        session.write_input(b"ping\n");
        std::thread::sleep(Duration::from_millis(100));
        session.kill();
        let proc_dir = format!("/proc/{pid}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if !std::path::Path::new(&proc_dir).exists() {
                return; // reaped — pid fully gone
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let stat = std::fs::read_to_string(format!("{proc_dir}/stat")).unwrap_or_default();
        panic!("child was never reaped; /proc stat: {stat:?}");
    }

    /// A shell whose background descendant ignores SIGHUP and keeps the PTY
    /// slave open without writing. Returns the shell's and descendant's pids.
    #[cfg(unix)]
    fn spawn_with_silent_descendant() -> (Arc<TerminalSession>, PtyReceiver, u32, libc::pid_t) {
        let script = "(trap '' HUP; exec sleep 30) & echo \"descendant:$!\"; wait";
        let (session, rx) = TerminalSession::spawn(
            CommandSpec::program("/bin/sh", vec!["-c".into(), script.into()]),
            80,
            24,
        )
        .expect("spawn");
        let shell = session.child_pid.expect("shell pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        let descendant = loop {
            let text = String::from_utf8_lossy(&seen);
            if let Some(rest) = text.split("descendant:").nth(1)
                && let Some(end) = rest.find(['\r', '\n'])
            {
                break rest[..end].parse().expect("descendant pid");
            }
            assert!(Instant::now() < deadline, "no descendant pid in {text:?}");
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => seen.extend(bytes),
                Ok(PtyChunk::Exit { .. }) => panic!("shell exited before the pane closed"),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        (session, rx, shell, descendant)
    }

    #[cfg(unix)]
    fn kill_descendant(descendant: libc::pid_t) {
        // SAFETY: `kill` takes plain values; this is the exact pid the shell
        // reported for the descendant this test started.
        unsafe { libc::kill(descendant, libc::SIGKILL) };
    }

    /// Whether `pid` has been reaped: signal 0 only probes for existence,
    /// and a zombie still answers until its parent waits on it.
    #[cfg(unix)]
    fn process_reaped(pid: u32) -> bool {
        // SAFETY: signal 0 delivers nothing; the pid is a child this test
        // started and the only thread reaping it is the session's reader.
        let missing = unsafe { libc::kill(pid as libc::pid_t, 0) } != 0;
        missing && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }

    /// A descendant that ignores SIGHUP can keep the PTY slave open, and
    /// silent, after its pane closes. Closing the pane must still wake the
    /// reader with no output arriving, so it reaps the shell rather than stay
    /// parked on the PTY until the descendant writes or exits.
    #[cfg(unix)]
    #[test]
    fn closed_pane_releases_reader_while_a_silent_descendant_holds_the_pty() {
        let (session, rx, shell, descendant) = spawn_with_silent_descendant();

        // Close the pane: receiver first, then the session (SIGHUP to the
        // shell). Only the reader reaps the shell, so a vanished pid means the
        // reader left the PTY although nothing more was written to it.
        drop(rx);
        drop(session);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !process_reaped(shell) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let reaped = process_reaped(shell);
        kill_descendant(descendant);
        assert!(
            reaped,
            "the reader stayed parked on a PTY held open by a silent descendant"
        );
    }

    /// The same descendant with the session dropped first and the receiver
    /// kept. The reader must stop waiting for output no terminal will render,
    /// reap the shell, and end the stream with Exit and then `Closed`, so a
    /// receiver that keeps draining is not left waiting on it.
    #[cfg(unix)]
    #[test]
    fn dropped_session_ends_the_stream_while_a_silent_descendant_holds_the_pty() {
        let (session, rx, shell, descendant) = spawn_with_silent_descendant();

        drop(session);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_exit = false;
        let closed = loop {
            match rx.try_recv() {
                Ok(PtyChunk::Output(_)) => {}
                Ok(PtyChunk::Exit { .. }) => saw_exit = true,
                Err(async_channel::TryRecvError::Closed) => break true,
                Err(async_channel::TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Empty) => break false,
            }
        };
        // The reader reaps before it sends Exit and closes the stream.
        let reaped = process_reaped(shell);
        kill_descendant(descendant);
        assert!(
            closed,
            "the stream stayed open after its session dropped (exit seen: {saw_exit})"
        );
        assert!(saw_exit, "the stream closed without Exit");
        assert!(reaped, "the shell was not reaped before the stream closed");
    }

    /// Spawn `sh -c script` with `$MUXEL_HUP_MARKER` naming a fresh marker
    /// file, and wait for the script to print `ready`.
    #[cfg(unix)]
    fn spawn_hangup_script(
        script: &str,
        label: &str,
    ) -> (Arc<TerminalSession>, PtyReceiver, std::path::PathBuf) {
        let marker =
            std::env::temp_dir().join(format!("muxel-hup-cleanup-{}-{label}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let mut spec = CommandSpec::program("/bin/sh", vec!["-c".into(), script.into()]);
        spec.env.push((
            "MUXEL_HUP_MARKER".into(),
            marker.to_string_lossy().into_owned(),
        ));
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        read_until(&rx, "ready");
        (session, rx, marker)
    }

    /// Read output until `needle` appears.
    #[cfg(unix)]
    fn read_until(rx: &PtyReceiver, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while !String::from_utf8_lossy(&seen).contains(needle) {
            assert!(Instant::now() < deadline, "no {needle:?} from the shell");
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => seen.extend(bytes),
                Ok(PtyChunk::Exit { .. }) => panic!("shell exited before {needle:?}"),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// A shell whose SIGHUP handler takes two seconds to "save" and then
    /// writes `saved` to a marker file before exiting. It ignores later HUPs:
    /// dropping the session closes the PTY master, and the kernel's own
    /// hangup that follows is outside muxel's control.
    #[cfg(unix)]
    fn spawn_with_slow_hangup_cleanup(
        order: &str,
    ) -> (Arc<TerminalSession>, PtyReceiver, std::path::PathBuf) {
        let script = "trap 'trap \"\" HUP; sleep 2; echo saved > \"$MUXEL_HUP_MARKER\"; exit 0' HUP; \
                      echo ready; while :; do sleep 0.1; done";
        spawn_hangup_script(script, order)
    }

    #[cfg(unix)]
    fn marker_saved(marker: &std::path::Path, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if std::fs::read_to_string(marker).is_ok_and(|text| text.trim() == "saved") {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Dropping the session ends the stream without waiting on the child,
    /// but the child keeps its SIGHUP cleanup: it is not SIGKILLed while its
    /// handler is still saving.
    #[cfg(unix)]
    #[test]
    fn dropped_session_leaves_the_child_its_hangup_cleanup() {
        // Own both paths before spawning, including a panic while waiting for
        // ready. The release file must outlive the child, even on failure.
        struct Fixture {
            marker: std::path::PathBuf,
            release: std::path::PathBuf,
            child_pid: Option<u32>,
            queue: Option<Arc<OutputQueueState>>,
            drop_signal: Option<std::sync::mpsc::Sender<()>>,
            drop_worker: Option<JoinHandle<()>>,
            reaped: bool,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                if !self.reaped {
                    let _ = std::fs::write(&self.release, "");
                    // Keep the reader as the sole owner of signalling and
                    // reaping. Closing the queue wakes it if the PTY is silent.
                    if let Some(queue) = &self.queue {
                        queue.force_child_exit_for_test();
                    }
                }
                if let Some(signal) = self.drop_signal.take() {
                    let _ = signal.send(());
                }
                if let Some(worker) = self.drop_worker.take() {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !worker.is_finished() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if worker.is_finished() {
                        let _ = worker.join();
                    }
                }
                if let Some(pid) = self.child_pid
                    && !self.reaped
                {
                    let deadline = Instant::now() + Duration::from_secs(4);
                    while !process_reaped(pid) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    self.reaped = process_reaped(pid);
                }
                if self.reaped || self.child_pid.is_none() {
                    let _ = std::fs::remove_file(&self.marker);
                    let _ = std::fs::remove_file(&self.release);
                }
            }
        }

        let marker =
            std::env::temp_dir().join(format!("muxel-hup-cleanup-{}-session", std::process::id()));
        let mut release = marker.clone().into_os_string();
        release.push(".release");
        let release = std::path::PathBuf::from(release);
        for path in [&marker, &release] {
            let _ = std::fs::remove_file(path);
            assert!(!path.exists(), "stale cleanup fixture: {path:?}");
        }
        let mut fixture = Fixture {
            marker,
            release,
            child_pid: None,
            queue: None,
            drop_signal: None,
            drop_worker: None,
            reaped: false,
        };

        // Hold cleanup until this observer has checked stream closure. A timed
        // save can finish while synchronous PTY destruction is still returning.
        let script = "trap 'trap \"\" HUP; sleep 2; \
                      while [ ! -f \"${MUXEL_HUP_MARKER}.release\" ]; do sleep 0.02; done; \
                      echo saved > \"$MUXEL_HUP_MARKER\"; exit 0' HUP; \
                      echo ready; while :; do sleep 0.1; done";
        let mut spec = CommandSpec::program("/bin/sh", vec!["-c".into(), script.into()]);
        spec.env.push((
            "MUXEL_HUP_MARKER".into(),
            fixture.marker.to_string_lossy().into_owned(),
        ));
        let (session, rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        let pid = session.child_pid.expect("fixture child pid");
        fixture.child_pid = Some(pid);
        fixture.queue = Some(session.output_queue.clone());
        let (drop_signal, drop_request) = std::sync::mpsc::channel();
        fixture.drop_signal = Some(drop_signal);
        // The worker owns the session before readiness can fail. The observer
        // never runs its destructor during a panic or a timeout.
        fixture.drop_worker = Some(std::thread::spawn(move || {
            let _ = drop_request.recv();
            drop(session);
        }));
        read_until(&rx, "ready");

        fixture.drop_signal.take().unwrap().send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let closed = loop {
            match rx.try_recv() {
                Ok(_) => {}
                Err(async_channel::TryRecvError::Closed) => break true,
                Err(async_channel::TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Empty) => break false,
            }
        };
        let saved_before_release = fixture.marker.exists();
        // Release even after a timeout. Keep the pre-release closure result:
        // cleanup completing afterward must not turn a failure into a pass.
        let released = std::fs::write(&fixture.release, "").is_ok();
        let saved = released && marker_saved(&fixture.marker, Duration::from_secs(4));
        let worker_deadline = Instant::now() + Duration::from_secs(3);
        while !fixture.drop_worker.as_ref().unwrap().is_finished()
            && Instant::now() < worker_deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let drop_result = if fixture.drop_worker.as_ref().unwrap().is_finished() {
            Some(fixture.drop_worker.take().unwrap().join())
        } else {
            None
        };
        let reap_deadline = Instant::now() + Duration::from_secs(3);
        while !process_reaped(pid) && Instant::now() < reap_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        fixture.reaped = process_reaped(pid);
        let reaped = fixture.reaped;
        drop(fixture);
        assert!(released, "could not release the child's cleanup");
        assert!(
            matches!(drop_result, Some(Ok(()))),
            "session destructor did not finish or panicked"
        );
        assert!(closed, "the stream stayed open after its session dropped");
        assert!(
            !saved_before_release,
            "the child's cleanup ran before the observer released it"
        );
        assert!(
            saved,
            "the child was killed before its SIGHUP handler finished"
        );
        assert!(reaped, "the child was not reaped after its cleanup");
    }

    /// Dropping the receiver first stops the reader and hangs up the child;
    /// the child still gets to finish its SIGHUP cleanup.
    #[cfg(unix)]
    #[test]
    fn dropped_receiver_leaves_the_child_its_hangup_cleanup() {
        let (session, rx, marker) = spawn_with_slow_hangup_cleanup("receiver");

        drop(rx);
        let saved = marker_saved(&marker, Duration::from_secs(4));
        drop(session);
        let _ = std::fs::remove_file(&marker);
        assert!(
            saved,
            "the child was killed before its SIGHUP handler finished"
        );
    }

    /// A pane close while another owner still holds the session (as the
    /// view's startup task can): `kill` sends SIGHUP, then the receiver drops
    /// and wakes the reader. The reader must not send a second SIGHUP. This
    /// child restores the default action while it saves, so a second HUP
    /// kills it before the marker is written.
    #[cfg(unix)]
    #[test]
    fn retained_session_close_sends_one_hangup() {
        let script = "trap 'trap - HUP; echo saving; sleep 1; echo saved > \"$MUXEL_HUP_MARKER\"; exit 0' HUP; \
                      echo ready; while :; do sleep 0.1; done";
        let (session, rx, marker) = spawn_hangup_script(script, "retained");

        session.kill();
        // Drop the receiver only once the handler is running, so a second
        // SIGHUP cannot merge with the first while it is still pending.
        read_until(&rx, "saving");
        drop(rx);
        let saved = marker_saved(&marker, Duration::from_secs(4));
        drop(session);
        let _ = std::fs::remove_file(&marker);
        assert!(saved, "a second SIGHUP cut the child's cleanup short");
    }

    /// Closing the stream wakes a reader parked in its wait through the poller
    /// itself, not by closing a descriptor. On macOS a wake pipe's write end
    /// could be inherited by a process another thread spawned while the pipe
    /// was being created (there is no `pipe2`), and the reader then slept
    /// through its pane's close until that unrelated process exited.
    #[cfg(unix)]
    #[test]
    fn closing_the_stream_wakes_a_waiting_reader() {
        for close in ["session", "receiver"] {
            let (tx, rx) = output_queue::<PtyChunk>(1024, 16);
            let state = tx.state.clone();
            let poller = Arc::new(polling::Poller::new().unwrap());
            state.install_reader_wake(poller.clone());
            let closer = {
                let state = state.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    match close {
                        "session" => state.close_session(),
                        _ => drop(rx),
                    }
                })
            };
            let started = Instant::now();
            let mut events = polling::Events::new();
            poller
                .wait(&mut events, Some(Duration::from_secs(5)))
                .unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "closing the {close} did not wake the reader"
            );
            closer.join().unwrap();
            assert!(state.is_closed(), "{close}");
            assert!(
                state.counters.lock().reader_wake.is_none(),
                "the queue kept the reader's poller after waking it ({close})"
            );
            drop(tx);
        }
    }

    /// A stream that closed before the reader's wake was installed still
    /// wakes the reader's first wait.
    #[cfg(unix)]
    #[test]
    fn a_stream_closed_before_the_reader_waits_still_wakes_it() {
        let (tx, _rx) = output_queue::<PtyChunk>(1024, 16);
        tx.state.close_session();
        let poller = Arc::new(polling::Poller::new().unwrap());
        tx.state.install_reader_wake(poller.clone());
        let started = Instant::now();
        let mut events = polling::Events::new();
        poller
            .wait(&mut events, Some(Duration::from_secs(5)))
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(tx.state.counters.lock().reader_wake.is_none());
    }

    /// A finished reader releases its wake, so a receiver kept after the
    /// stream ends does not keep the reader's poller alive.
    #[test]
    fn finished_reader_releases_its_wake() {
        let (_session, rx) = TerminalSession::spawn(
            CommandSpec::program("/bin/sh", vec!["-c".into(), "exit 0".into()]),
            80,
            24,
        )
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.try_recv() {
                Ok(PtyChunk::Exit { .. }) => break,
                Ok(PtyChunk::Output(_)) => {}
                Err(async_channel::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "no exit chunk within the deadline"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("channel closed without an exit chunk")
                }
            }
        }
        // The reader releases the wake before it sends Exit.
        assert!(
            rx.inner.inner.state.counters.lock().reader_wake.is_none(),
            "a finished reader left its wake installed"
        );
    }

    #[test]
    fn direct_child_reads_as_idle_foreground() {
        // The direct child (`cat`) is the terminal's foreground process group with
        // nothing running under it, so it reads as idle-foreground. (A shell running
        // a sub-command would put that command in a different group → false.)
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        // The kernel sets the foreground group as the child takes the pty; poll.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !session.is_idle_foreground() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            session.is_idle_foreground(),
            "the direct child should be the foreground process group"
        );
        session.kill();
    }
}

#[cfg(test)]
mod issue_hover_tests {
    use super::{CommandSpec, TerminalSession};
    use crate::element::LinkScope;
    use gpui::{TestAppContext, point, px};

    #[test]
    fn ordinary_hover_never_starts_a_git_lookup() {
        let cx = TestAppContext::single();
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        }
        .with_cwd(std::env::temp_dir().to_string_lossy());
        let (session, _output) = TerminalSession::spawn(spec, 40, 12).unwrap();
        session.process_probe_output(b"\x1b[2J\x1b[Hordinary #12");
        assert!(
            crate::element::link_at(
                &session,
                point(px(2.), px(2.)),
                px(8.),
                px(16.),
                40,
                12,
                LinkScope::WithIssues,
                &cx.background_executor
            )
            .is_none()
        );
        let started = session.issue_repo.get().is_some();
        session.kill();
        assert!(!started, "hovering an ordinary word reached Git discovery");
    }

    #[test]
    fn issue_hover_uses_only_background_git_results() {
        let cx = TestAppContext::single();
        let root = std::env::temp_dir().join(format!("muxel-issue-hover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".git/config"),
            "[remote \"origin\"]\n url = https://github.com/acme/widgets.git\n",
        )
        .unwrap();
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        }
        .with_cwd(root.to_string_lossy());
        let (session, _output) = TerminalSession::spawn(spec, 40, 12).unwrap();
        session.process_probe_output(b"\x1b[2J\x1b[H#12 https://example.com");
        let pending = crate::element::link_at(
            &session,
            point(px(2.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::WithIssues,
            &cx.background_executor,
        );
        let was_pending = pending.is_none();
        cx.run_until_parked();
        // Discovery finished between the first hit test and waiter registration.
        // The stationary pointer still needs exactly one refresh.
        let refresh = session.take_issue_hover_lookup();
        let duplicate = session.take_issue_hover_lookup();
        let ready = crate::element::link_at(
            &session,
            point(px(2.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::WithIssues,
            &cx.background_executor,
        );
        // Standard scope (middle-click / right-click) ignores `#12` while still
        // matching ordinary URLs.
        let standard_issue = crate::element::link_at(
            &session,
            point(px(2.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::Standard,
            &cx.background_executor,
        );
        let standard_url = crate::element::link_at(
            &session,
            point(px(40.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::Standard,
            &cx.background_executor,
        );
        session.kill();
        // The owned PTY may still have its working directory open on Windows.
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            was_pending,
            "issue hover read Git configuration synchronously"
        );
        assert!(
            refresh.is_some(),
            "completed lookup missed the hover refresh"
        );
        assert!(duplicate.is_none(), "hover refresh was claimed twice");
        assert_eq!(
            ready.map(|link| link.url),
            Some("https://github.com/acme/widgets/issues/12".into())
        );
        assert!(
            standard_issue.is_none(),
            "Standard link scope (middle/right click) must not match #12"
        );
        assert_eq!(
            standard_url.map(|link| link.url),
            Some("https://example.com".into())
        );
    }

    #[test]
    fn remote_pane_offers_no_issue_link() {
        let cx = TestAppContext::single();
        // Remote SSH panes spawn with no local `cwd` (`cwd: None`).
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _output) = TerminalSession::spawn(spec, 40, 12).unwrap();
        assert!(session.cwd().is_none());
        session.process_probe_output(b"\x1b[2J\x1b[H#12 acme/widgets#7");
        let _ = crate::element::link_at(
            &session,
            point(px(2.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::WithIssues,
            &cx.background_executor,
        );
        cx.run_until_parked();
        let bare = crate::element::link_at(
            &session,
            point(px(2.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::WithIssues,
            &cx.background_executor,
        );
        let qualified = crate::element::link_at(
            &session,
            point(px(48.), px(2.)),
            px(8.),
            px(16.),
            40,
            12,
            LinkScope::WithIssues,
            &cx.background_executor,
        );
        session.kill();
        assert!(bare.is_none(), "remote pane must not link bare #12");
        assert!(
            qualified.is_none(),
            "remote pane must not link owner/repo#7"
        );
    }
}

#[cfg(test)]
mod startup_tests {
    use super::{CommandSpec, StartupLaunchCancelled, TerminalSession, command_builder_for_spawn};
    use crate::startup::Guard;
    use std::{sync::atomic::Ordering, time::Duration};

    fn spawn() -> std::sync::Arc<TerminalSession> {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        TerminalSession::spawn(spec, 40, 12).expect("spawn").0
    }

    #[test]
    fn antigravity_startup_argument_is_literal_and_cannot_replay() {
        use muxel_core::control::{StartupTurn, StartupTurnState};
        let mut spec = CommandSpec::program(
            "agy",
            vec!["--mode".into(), "plan".into(), "--".into(), "tail".into()],
        );
        let task = "--first line\nwith \"quotes\" & | ^ %";
        let turn = StartupTurn::default();
        spec.startup_turn = turn.claim();
        spec.startup_argument = Some(task.into());
        let mut builder = command_builder_for_spawn("agy.exe", &spec.args);
        builder
            .get_argv_mut()
            .splice(0..0, ["wrapper".into(), "--".into()]);
        assert!(
            spec.materialize_startup_argument("agy.exe", &mut builder)
                .unwrap()
        );
        spec.startup_turn
            .as_ref()
            .unwrap()
            .argument_finished(Some(10));
        assert_eq!(
            builder
                .get_argv()
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>(),
            [
                "wrapper",
                "--",
                "agy.exe",
                "--mode",
                "plan",
                &format!("--prompt-interactive={task}"),
                "--",
                "tail"
            ]
        );
        assert_eq!(turn.state(), StartupTurnState::AwaitingAcceptance(10));
        assert!(
            !spec
                .materialize_startup_argument("agy.exe", &mut builder)
                .unwrap()
        );
        assert_eq!(builder.get_argv().len(), 8);

        let mut cancelled = CommandSpec::program("agy", Vec::new());
        let cancelled_turn = StartupTurn::default();
        cancelled.startup_turn = cancelled_turn.claim();
        cancelled.startup_argument = Some(task.into());
        assert!(
            cancelled
                .startup_turn
                .as_ref()
                .unwrap()
                .cancel_for_departure()
        );
        let mut builder = command_builder_for_spawn("agy.exe", &cancelled.args);
        let error = cancelled
            .materialize_startup_argument("agy.exe", &mut builder)
            .unwrap_err();
        assert!(error.is::<StartupLaunchCancelled>());
        assert_eq!(builder.get_argv().len(), 1);
    }

    #[test]
    fn codex_startup_argument_follows_every_option_as_one_literal_prompt() {
        use muxel_core::control::StartupTurn;
        for task in ["--first line\nwith \"quotes\" & | ^ %", "resume"] {
            let mut spec = CommandSpec::program("codex", vec!["--model".into(), "gpt-6".into()]);
            let turn = StartupTurn::default();
            spec.startup_turn = turn.claim();
            spec.startup_argument = Some(task.into());
            let mut builder = command_builder_for_spawn("codex.exe", &spec.args);
            assert!(
                spec.materialize_startup_argument("codex.exe", &mut builder)
                    .unwrap()
            );
            let argv = builder.get_argv();
            assert_eq!(argv[1..], ["--model", "gpt-6", "--", task]);
            assert!(spec.startup_argument.is_none());
        }
    }

    /// Each of these reaches Codex when it is typed, and could not start it as
    /// an argument.
    #[test]
    fn a_codex_task_its_command_line_cannot_carry_is_typed() {
        let typed = |program: &str, task: &str| {
            let mut spec =
                CommandSpec::program(program, Vec::new()).with_status_program(Some("codex".into()));
            spec.startup_argument = Some(task.into());
            spec.type_task_unfit_for_argv();
            assert!(spec.startup_argument.is_some() != spec.startup_input.is_some());
            spec.startup_input.is_some()
        };
        let codex = std::env::current_exe().unwrap();
        let codex = codex.to_str().unwrap();
        assert!(!typed(codex, "explain this repository"));
        assert!(!typed(codex, &"é".repeat(10_000)));
        assert!(typed(codex, &"x".repeat(128 * 1024)));
        assert!(!typed(codex, "a\tb\nc"));
        for task in ["a\0b", "a\x1b[31mb", "a\rb"] {
            assert!(typed(codex, task), "{task:?}");
        }
        #[cfg(windows)]
        {
            assert!(typed(
                "C:/no such folder/codex.cmd",
                "explain this repository"
            ));
            // The spawn looks further than muxel does, and may find a batch file.
            assert!(typed("no-such-codex", "explain this repository"));
            assert!(typed(codex, &"x".repeat(32_767)));
            assert!(typed(codex, &"\"".repeat(16_384)));
        }
    }

    #[test]
    fn a_spawn_failure_hides_the_task_and_keeps_the_reason() {
        let marker = "fake task marker for launch failure";
        for task_in_argv in [true, false] {
            for task in [
                format!("--prompt-interactive={marker}"),
                format!("-- \"{marker}` failed: {marker}\""),
            ] {
                let error = CommandSpec::spawn_command_error(
                    anyhow::anyhow!(
                        "CreateProcessW `{task}` in cwd `None` failed: Access is denied. (os error 5)"
                    ),
                    "agent.exe",
                    task_in_argv,
                );
                let shown = format!("{error:#}");
                assert!(shown.contains("spawn") && shown.contains("(os error 5)"));
                assert!(!shown.contains(marker), "the task is in {shown:?}");
            }
        }
        // Another failure can quote the task as well, and the task can look like
        // the words before the reason.
        let refused = format!("invalid encoding for \"x` failed: {marker}\"");
        let refused = CommandSpec::spawn_command_error(anyhow::anyhow!(refused), "a", true);
        assert!(!format!("{refused:#}").contains(marker));
        let refused = format!("invalid encoding for command line argument \"{marker}\\0\"");
        let refused = CommandSpec::spawn_command_error(anyhow::anyhow!(refused), "a", false);
        assert!(!format!("{refused:#}").contains(marker));
        // One that names only the program stays whole.
        let missing = anyhow::anyhow!("Unable to spawn a because it does not exist");
        let missing = CommandSpec::spawn_command_error(missing, "a", false);
        assert!(format!("{missing:#}").contains("does not exist"));
    }

    /// The error of a real failed launch, whose argument only the PTY library saw.
    #[cfg(windows)]
    #[test]
    fn a_failed_windows_launch_keeps_its_arguments_out_of_the_error() {
        let marker = "fake system prompt marker";
        let file =
            std::env::temp_dir().join(format!("muxel-not-a-program-{}.exe", uuid::Uuid::new_v4()));
        std::fs::write(&file, "not a program").unwrap();
        let spec = CommandSpec::program(file.to_str().unwrap(), vec![marker.into()]);
        let error = TerminalSession::spawn(spec, 80, 24)
            .err()
            .expect("no such format");
        std::fs::remove_file(&file).unwrap();
        let shown = format!("{error:#}");
        assert!(shown.contains("os error"), "{shown}");
        assert!(!shown.contains(marker), "{shown}");
        assert!(!super::log_quotes_command_line(
            "portable_pty::win::psuedocon"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn a_launch_windows_cannot_start_is_told_beforehand() {
        use super::{LaunchArgs, LaunchMisfit, launch_misfit};
        let shim = std::env::temp_dir().join(format!("muxel-shim-{}.cmd", uuid::Uuid::new_v4()));
        std::fs::write(&shim, "@exit /b 0").unwrap();
        let native = std::env::current_exe().unwrap();
        let misfit = |program: &std::path::Path, arg: &str, stage| {
            launch_misfit(program.to_str().unwrap(), &[arg.to_string()], stage)
        };
        for stage in [LaunchArgs::Planned, LaunchArgs::Final] {
            assert_eq!(misfit(&shim, "be terse, it's 'fine'", stage), None);
            for syntax in ["\"", "%", "&", "|", "<", ">", "^", "\n"] {
                assert_eq!(
                    misfit(&shim, syntax, stage),
                    Some(LaunchMisfit::BatchSyntax)
                );
                assert_eq!(misfit(&native, syntax, stage), None);
            }
            let long = "x".repeat(10_000);
            assert_eq!(misfit(&shim, &long, stage), Some(LaunchMisfit::BatchLength));
            assert_eq!(misfit(&native, &long, stage), None);
            let longer = "x".repeat(32_767);
            assert_eq!(misfit(&native, &longer, stage), Some(LaunchMisfit::Length));
        }
        let between = "x".repeat(7_500);
        assert!(misfit(&shim, &between, LaunchArgs::Planned).is_some());
        assert!(misfit(&shim, &between, LaunchArgs::Final).is_none());
        std::fs::remove_file(shim).unwrap();
    }

    #[test]
    fn quiet_control_output_waits_for_the_actual_claude_composer() {
        let session = spawn();
        session.process_probe_output(b"\x1b[2J\x1b[H");
        let mut guard = Guard::new(0, Some(Duration::from_secs(30)));
        assert!(session.has_output());
        assert!(
            !guard
                .ready(
                    Duration::from_millis(2500),
                    0,
                    session.startup_screen().claude_composer(true)
                )
                .unwrap()
        );
        let frame = format!(
            "\x1b[2J\x1b[HClaude Code\r\n{}\r\n❯ Try a task\r\n{}\r\nmode\x1b[3;3H\x1b[?25h\x1b[?2004h",
            "─".repeat(30),
            "─".repeat(30)
        );
        session.process_probe_output(frame.as_bytes());
        assert!(session.startup_screen().claude_composer(true));
        assert!(
            !guard
                .ready(
                    Duration::from_millis(7000),
                    0,
                    session.startup_screen().claude_composer(true)
                )
                .unwrap()
        );
        assert!(
            guard
                .ready(
                    Duration::from_millis(7100),
                    0,
                    session.startup_screen().claude_composer(true)
                )
                .unwrap()
        );
        session.process_probe_output(b"\x1b[3;3H/b12-ready\x1b[K");
        assert!(!session.startup_screen().claude_composer(true));
        assert!(session.startup_screen().claude_composer(false));
        session.kill();
    }

    #[test]
    fn failed_submit_admission_does_not_mark_a_turn_submitted() {
        let session = spawn();
        session.input_closed.store(true, Ordering::Release);
        assert!(session.try_submit_input(b"\r").is_err());
        assert!(!session.has_submitted_turn());
        session.kill();
    }
}

#[cfg(test)]
mod clipboard_refusal_tests {
    use super::{CommandSpec, TerminalSession};
    use crate::control_paste::ControlPaste;
    use gpui::{ClipboardItem, TestAppContext};
    use parking_lot::Mutex;
    use std::{
        io::{self, Write},
        sync::Arc,
    };

    pub(super) struct RecordingWriter(pub(super) Arc<Mutex<Vec<u8>>>);
    impl Write for RecordingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn clipboard_refusal_reports_error_without_any_write() {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(not(windows))]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let (mut session, _output) = TerminalSession::spawn(spec, 80, 24).unwrap();
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let inner = Arc::get_mut(&mut session).expect("fresh session is not shared yet");
        inner.control_paste = ControlPaste::WindowsCodex;
        inner.writer = Arc::new(Mutex::new(Box::new(RecordingWriter(bytes.clone()))));
        let errors = Arc::new(Mutex::new(Vec::new()));
        let captured = errors.clone();
        session.set_text_paste_error_handler(Some(Arc::new(move |error, _| {
            captured.lock().push(error)
        })));
        let mut cx = TestAppContext::single();
        cx.skip_drawing();
        for control in ['\0', '\u{8}', '\u{7f}', '\u{85}'] {
            cx.update(|cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(format!("prefix{control}suffix")));
                crate::paste_clipboard_into_session(&session, cx);
            });
        }
        let written = bytes.lock().clone();
        let refused = errors.lock().clone();
        session.kill();
        assert!(
            written.is_empty(),
            "none of a refused clipboard paste may reach the writer"
        );
        assert_eq!(
            refused.len(),
            4,
            "each refusal must reach the user-facing error handler"
        );
        assert!(refused[0].contains("U+0000"));
    }
}

#[cfg(test)]
mod narrow_pane_tests {
    use super::{CommandSpec, Dimensions, TerminalSession};

    /// With a single column, rewrapping the first row never ended.
    #[test]
    fn a_wide_character_always_fits() {
        let spec = || {
            if cfg!(windows) {
                CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
            } else {
                CommandSpec::program("/bin/cat", vec![])
            }
        };
        let columns = |session: &TerminalSession| session.term.lock().columns();
        let (session, _rx) = TerminalSession::spawn(spec(), 20, 5).expect("spawn");
        session.process_probe_output("漢字 and a🦀b\r\n".as_bytes());
        for cols in [3, 1, 20, 0] {
            session.apply_test_resize(cols, 5);
            assert_eq!(columns(&session), usize::from(cols.max(2)), "{cols}");
        }
        session.kill();
        let (session, _rx) = TerminalSession::spawn(spec(), 1, 5).expect("spawn");
        assert_eq!(columns(&session), 2);
        session.kill();
    }
}

#[cfg(test)]
mod focus_report_tests {
    use super::clipboard_refusal_tests::RecordingWriter;
    use super::{ChannelWriter, CommandSpec, PtyInput, TerminalSession};
    use crate::{TerminalLaunch, TerminalView};
    use gpui::{
        AppContext, Context, Entity, Focusable, InteractiveElement, IntoElement, ParentElement,
        Render, TestAppContext, Window, WindowHandle, div,
    };
    use parking_lot::Mutex;
    use std::{
        sync::{Arc, mpsc},
        time::Instant,
    };

    /// While it is starting, something else in the pane holds its keyboard.
    struct Pane {
        terminal: Entity<TerminalView>,
        starting: bool,
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if self.starting {
                let keyboard = self.terminal.read(cx).focus_handle(cx);
                div().track_focus(&keyboard).into_any_element()
            } else {
                self.terminal.clone().into_any_element()
            }
        }
    }

    #[test]
    fn a_program_hears_once_that_it_has_the_keyboard_when_its_terminal_shows() {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(not(windows))]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
        let mut cx = TestAppContext::single();
        let window = cx.add_window(|window, cx| {
            let id = uuid::Uuid::new_v4();
            let terminal = cx.new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx));
            Pane {
                terminal,
                starting: true,
            }
        });
        let session = window
            .update(&mut cx, |pane, _, cx| {
                pane.terminal.read(cx).session().clone()
            })
            .unwrap();
        let written = Arc::new(Mutex::new(Vec::new()));
        *session.reply_writer.lock() = Box::new(RecordingWriter(written.clone()));
        // The reports of getting the keyboard and of losing it. The terminal
        // answers what the program asks, too.
        let mut heard_after = |act: fn(&mut Pane, &mut Window, &mut Context<Pane>)| {
            window.update(&mut cx, act).unwrap();
            cx.run_until_parked();
            let written = std::mem::take(&mut *written.lock());
            let written = String::from_utf8_lossy(&written);
            ["\x1b[I", "\x1b[O"].map(|report| written.matches(report).count())
        };

        let starting = heard_after(|pane, window, cx| {
            let keyboard = pane.terminal.read(cx).focus_handle(cx);
            window.focus(&keyboard, cx);
            window.activate_window();
        });
        session.process_probe_output(b"\x1b[?1004hready");
        let shown = heard_after(|pane, _, cx| {
            pane.starting = false;
            cx.notify();
        });
        let drawn_again = heard_after(|_, _, cx| cx.notify());
        let left = heard_after(|_, window, cx| {
            let elsewhere = cx.focus_handle();
            window.focus(&elsewhere, cx);
        });
        session.kill();
        assert_eq!(
            [starting, shown, drawn_again, left],
            [[0, 0], [1, 0], [0, 0], [0, 1]]
        );
    }

    /// Shows the terminal, or nothing.
    struct Shows(Option<Entity<TerminalView>>);

    impl Render for Shows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().children(self.0.clone())
        }
    }

    /// Popped out, and docked again.
    #[test]
    fn a_program_hears_of_the_keyboard_in_whichever_window_shows_it() {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
        );
        #[cfg(not(windows))]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
        let mut cx = TestAppContext::single();
        let first = cx.add_window(|window, cx| {
            let id = uuid::Uuid::new_v4();
            Shows(Some(cx.new(|cx| {
                TerminalView::new(launch, id, Instant::now(), window, cx)
            })))
        });
        let second = cx.add_window(|_, _| Shows(None));
        let terminal = first
            .update(&mut cx, |shows, _, _| shows.0.clone().unwrap())
            .unwrap();
        let (session, keyboard) = terminal.read_with(&cx, |view, cx| {
            (view.session().clone(), view.focus_handle(cx))
        });
        session.process_probe_output(b"\x1b[?1004hready");
        let written = Arc::new(Mutex::new(Vec::new()));
        *session.reply_writer.lock() = Box::new(RecordingWriter(written.clone()));
        // What it was told last, and whether it was told anything.
        let told = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            let written = std::mem::take(&mut *written.lock());
            let written = String::from_utf8_lossy(&written).into_owned();
            let [got, lost] = ["\x1b[I", "\x1b[O"].map(|report| written.rfind(report));
            (got.is_some() || lost.is_some()).then_some(got > lost)
        };
        let focus = |cx: &mut TestAppContext, window: gpui::WindowHandle<Shows>| {
            window
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    window.focus(&keyboard, cx);
                })
                .unwrap();
        };
        focus(&mut cx, first);
        assert_eq!(told(&mut cx), Some(true));

        for [from, to] in [[first, second], [second, first]] {
            from.update(&mut cx, |shows, _, cx| {
                shows.0 = None;
                cx.notify();
            })
            .unwrap();
            cx.run_until_parked();
            to.update(&mut cx, |shows, _, cx| {
                shows.0 = Some(terminal.clone());
                cx.notify();
            })
            .unwrap();
            focus(&mut cx, to);
            told(&mut cx);
            assert!(session.is_focused(), "it has the keyboard there");
            // Something else in that window gets it, and gives it back.
            to.update(&mut cx, |_, window, cx| {
                let elsewhere = cx.focus_handle();
                window.focus(&elsewhere, cx);
            })
            .unwrap();
            assert_eq!(told(&mut cx), Some(false));
            focus(&mut cx, to);
            assert_eq!(told(&mut cx), Some(true));
        }
        session.kill();
    }

    /// A program whose pane is still starting and has the keyboard, and another
    /// window. The program asked for reports before it printed anything.
    struct Starting {
        pane: WindowHandle<Pane>,
        other: WindowHandle<Shows>,
        terminal: Entity<TerminalView>,
        session: Arc<TerminalSession>,
        queue: mpsc::Receiver<PtyInput>,
        // Dropped last: gpui panics if an app goes while something still holds a view.
        cx: TestAppContext,
    }

    impl Starting {
        fn new() -> Self {
            #[cfg(windows)]
            let spec = CommandSpec::program(
                "cmd.exe",
                vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
            );
            #[cfg(not(windows))]
            let spec = CommandSpec::program("/bin/cat", vec![]);
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let mut cx = TestAppContext::single();
            let other = cx.add_window(|_, _| Shows(None));
            let pane = cx.add_window(|window, cx| {
                let id = uuid::Uuid::new_v4();
                Pane {
                    terminal: cx
                        .new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx)),
                    starting: true,
                }
            });
            let terminal = pane
                .update(&mut cx, |pane, window, cx| {
                    window.focus(&pane.terminal.read(cx).focus_handle(cx), cx);
                    window.activate_window();
                    pane.terminal.clone()
                })
                .unwrap();
            let session = terminal.read_with(&cx, |view, _| view.session().clone());
            let (tx, queue) = mpsc::channel();
            let writer = |actor| {
                Box::new(ChannelWriter {
                    tx: tx.clone(),
                    profile: false,
                    closed: session.input_closed.clone(),
                    actor,
                })
            };
            *session.writer.lock() = writer(Some((
                session.input_gate.clone(),
                session.actor_writes.clone(),
            )));
            *session.reply_writer.lock() = writer(None);
            session.process_probe_output(b"\x1b[?1004h");
            let mut starting = Self {
                pane,
                other,
                terminal,
                session,
                queue,
                cx,
            };
            assert_eq!(starting.heard(), [0, 0]);
            starting
        }

        /// The reports of getting the keyboard and of losing it that got through to
        /// the program since the last call.
        fn heard(&mut self) -> [usize; 2] {
            self.cx.run_until_parked();
            let written: Vec<u8> = self
                .queue
                .try_iter()
                .filter_map(|input| match input {
                    PtyInput::Write(write) if write.admitted(&self.session.input_gate) => {
                        Some(write.bytes)
                    }
                    _ => None,
                })
                .flatten()
                .collect();
            let written = String::from_utf8_lossy(&written);
            ["\x1b[I", "\x1b[O"].map(|report| written.matches(report).count())
        }

        fn drawn(&mut self) {
            self.pane
                .update(&mut self.cx, |pane, _, cx| {
                    pane.starting = false;
                    cx.notify();
                })
                .unwrap();
        }

        fn close_its_window(&mut self) {
            self.pane
                .update(&mut self.cx, |_, window, _| window.remove_window())
                .unwrap();
        }

        fn drawn_in_the_other_window(&mut self, with_keyboard: bool) {
            let terminal = self.terminal.clone();
            self.other
                .update(&mut self.cx, |shows, window, cx| {
                    window.activate_window();
                    if with_keyboard {
                        window.focus(&terminal.read(cx).focus_handle(cx), cx);
                    }
                    shows.0 = Some(terminal);
                    cx.notify();
                })
                .unwrap();
        }
    }

    #[test]
    fn a_program_that_is_still_starting_hears_that_you_left() {
        let mut starting = Starting::new();
        starting
            .other
            .update(&mut starting.cx, |_, window, _| window.activate_window())
            .unwrap();
        let left = starting.heard();
        starting
            .pane
            .update(&mut starting.cx, |_, window, _| window.activate_window())
            .unwrap();
        let back = starting.heard();
        starting.drawn();
        let drawn = starting.heard();
        starting.session.kill();
        assert_eq!([left, back, drawn], [[0, 1], [0, 0], [1, 0]]);
    }

    #[test]
    fn a_program_isnt_told_of_a_keyboard_its_closed_window_had() {
        let mut starting = Starting::new();
        starting.close_its_window();
        let closed = starting.heard();
        starting.drawn_in_the_other_window(false);
        let drawn = starting.heard();
        starting.session.kill();
        assert_eq!([closed, drawn], [[0, 1], [0, 0]]);
    }

    /// Input is held from a close until its Undo.
    #[test]
    fn a_program_hears_that_its_window_closed_while_its_input_is_held() {
        let mut starting = Starting::new();
        starting.drawn();
        let drawn = starting.heard();
        starting.session.hold_input();
        starting.close_its_window();
        let closed = starting.heard();
        starting.session.resume_input();
        starting.drawn_in_the_other_window(true);
        let back = starting.heard();
        starting.session.kill();
        assert_eq!([drawn, closed, back], [[1, 0], [0, 1], [1, 0]]);
    }
}

#[cfg(test)]
mod input_rev_tests {
    use super::{CommandSpec, TermMode, TerminalSession};

    #[test]
    fn input_rev_counts_what_is_typed_after_a_paste() {
        let spec = if cfg!(windows) {
            CommandSpec::program("cmd.exe", vec!["/Q".into(), "/K".into()])
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        let before = session.input_rev();
        session.paste("a prompt");
        let pasted = session.input_rev();
        assert_eq!(pasted, before + 1);
        // Nothing written, and a focus report (not input): still unchanged. The
        // program asks for focus reports first, so the report is really sent.
        session.write_input(b"");
        session.process_probe_output(b"\x1b[?1004h");
        assert!(session.term.lock().mode().contains(TermMode::FOCUS_IN_OUT));
        session.report_focus(false);
        session.report_focus(true);
        // Cursor-position replies go straight to the writer, not user input.
        session.process_probe_output(b"\x1b[6n");
        assert_eq!(session.input_rev(), pasted);
        // A key typed after the paste: the prompt's Enter must now be withheld.
        session.write_input(b"x");
        assert_ne!(session.input_rev(), pasted);
        // A click is input too; a wheel turn that only scrolls muxel's own
        // scrollback never reaches the program, so it isn't.
        let typed = session.input_rev();
        session.report_mouse_button(0, 0, 0, true, false, false, false);
        session.report_mouse_button(0, 0, 0, false, false, false, false);
        assert_eq!(session.input_rev(), typed + 2);
        let clicked = session.input_rev();
        session.scroll_wheel(-40.0, 20.0, 0, 0);
        assert_eq!(session.input_rev(), clicked);
        // Mouse-mode wheel reports reach the child, as do alternate-screen
        // wheel turns translated to arrows. Both move the input revision.
        session.process_probe_output(b"\x1b[?1000h\x1b[?1006h");
        let prompt = session.prompt_input_rev();
        session.scroll_wheel(-40.0, 20.0, 0, 0);
        assert_ne!(session.input_rev(), clicked);
        assert_eq!(session.prompt_input_rev(), prompt + 1, "one wheel report");
        let wheeled = session.input_rev();
        let prompt = session.prompt_input_rev();
        session.process_probe_output(b"\x1b[?1000l\x1b[?1049h\x1b[?1007h");
        session.scroll_wheel(-40.0, 20.0, 0, 0);
        assert_ne!(session.input_rev(), wheeled);
        assert_eq!(session.prompt_input_rev(), prompt + 2, "two arrow keys");

        // A side button has no left/middle/right code. Its motion uses the
        // hover encoding in all-motion mode and sends nothing in drag-only mode.
        session.process_probe_output(b"\x1b[?1003h");
        let prompt = session.prompt_input_rev();
        let side_button = Some(super::NO_BUTTON_CODE);
        session.report_mouse_motion(1, 0, side_button, false, false, false);
        assert_eq!(session.prompt_input_rev(), prompt + 1);
        let reported = session.input_rev();
        session.process_probe_output(b"\x1b[?1003l\x1b[?1002h");
        session.report_mouse_motion(2, 0, side_button, false, false, false);
        assert_eq!(session.input_rev(), reported);
        session.kill();
    }
}

#[cfg(test)]
mod title_conversation_tests {
    use super::{CommandSpec, TerminalSession};

    #[test]
    fn a_title_names_its_conversation_until_another_thread_is_named() {
        let spec = if cfg!(windows) {
            CommandSpec::program(
                "cmd.exe",
                ["/d", "/q", "/c", "more"].map(String::from).to_vec(),
            )
        } else {
            CommandSpec::program("/bin/cat", vec![])
        };
        let (session, _rx) = TerminalSession::spawn(spec, 80, 24).expect("spawn");
        let a = "01a1543c-9700-7000-8000-00000000000a";
        let b = "01a1543c-9700-7000-8000-00000000000b";
        let c = "01a1543c-9700-7000-8111-11111111111c";
        let title = |text: &str| session.process_output(format!("\x1b]0;{text}\x07").as_bytes());
        let named = || [a, b, c].map(|id| session.title_in_conversation(id));
        let [yes, no] = [Some(true), Some(false)];

        assert_eq!(named(), [None; 3], "no title yet");
        title(&format!("{a} | Ready"));
        assert_eq!(named(), [yes, no, no]);
        title(&format!("[ ! ] Action Required | {b} | Ready"));
        assert_eq!(named(), [no, yes, no]);
        // Codex shortens the thread; enough is left to tell these two apart.
        title(&format!("{}... | Ready", &c[..29]));
        assert_eq!(named(), [no, no, yes]);
        // Without a thread in it, the title says nothing of the conversation.
        title("Codex");
        assert_eq!(named(), [None; 3]);

        // Inside a synchronized update the old title stays up, but the program
        // has already said that it's in another thread.
        title(&format!("{a} | Ready"));
        session.process_output(format!("\x1b[?2026h\x1b]0;{b} | Ready\x07").as_bytes());
        assert!(session.title().unwrap().contains(a));
        assert_eq!(named(), [no, None, no]);
        session.process_output(b"\x1b[?2026l");
        assert_eq!(named(), [no, yes, no]);
        session.kill();
    }
}

/// Drain throughput with and without the OSC 7501 observer. Benchmarks, so
/// ignored; run with `cargo test -p muxel-terminal --lib throughput_bench --
/// --ignored --nocapture --test-threads=1` (add `--release` for an optimized build).
#[cfg(test)]
mod throughput_bench {
    use super::{CommandSpec, PtyChunk, TerminalSession};
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    /// One PTY read (`PTY_READ_BUFFER_BYTES`).
    const CHUNK: usize = 64 << 10;
    const DRAIN_TOTAL: usize = 64 << 20;
    const DRAIN_RUNS: usize = 5;
    const PTY_TOTAL: usize = 4 << 20;
    const PTY_RUNS: usize = 3;
    const SENTINEL: &[u8] = b"MUXEL_BENCH_END";

    fn repeat_to(unit: &[u8], len: usize) -> Vec<u8> {
        unit.iter().copied().cycle().take(len).collect()
    }

    fn workloads(len: usize) -> Vec<(&'static str, Vec<u8>)> {
        let mut text = Vec::new();
        let mut colored = Vec::new();
        let mut tui = Vec::new();
        for n in 0..4096 {
            text.extend_from_slice(
                format!(
                    "{n:06} warning: unused variable `report` in crates/muxel-terminal/src/view.rs:{n}\r\n"
                )
                .as_bytes(),
            );
            colored.extend_from_slice(
                format!(
                    "\x1b[1m\x1b[32m   Compiling\x1b[0m muxel-terminal v0.3.3 (\x1b[4mD:/dev/muxel/crates/muxel-terminal\x1b[24m) \x1b[38;5;244m[{n}/4096]\x1b[39m\r\n"
                )
                .as_bytes(),
            );
            // A full-screen agent repaint: cursor moves and SGR every few words.
            let row = n % 40 + 1;
            tui.extend_from_slice(
                format!(
                    "\x1b[{row};1H\x1b[2K\x1b[38;2;110;110;110m│\x1b[0m \x1b[1m{n:05}\x1b[22m \x1b[38;2;200;160;80mReading\x1b[39m src/view.rs \x1b[2m(esc to interrupt)\x1b[22m"
                )
                .as_bytes(),
            );
        }
        vec![
            ("yes", repeat_to(b"y\r\n", len)),
            ("plain text", repeat_to(&text, len)),
            ("colored build log", repeat_to(&colored, len)),
            ("TUI repaint", repeat_to(&tui, len)),
        ]
    }

    fn mb_per_s(bytes: usize, elapsed: Duration) -> f64 {
        bytes as f64 / elapsed.as_secs_f64() / 1e6
    }

    fn summary(rates: &mut [f64]) -> (f64, f64, f64) {
        rates.sort_by(f64::total_cmp);
        (rates[0], rates[rates.len() / 2], rates[rates.len() - 1])
    }

    fn report(name: &str, off: &mut [f64], on: &mut [f64]) {
        let (off_min, off_median, off_max) = summary(off);
        let (on_min, on_median, on_max) = summary(on);
        println!(
            "{name:>18}: off {off_median:7.1} MB/s ({off_min:.1}-{off_max:.1}), on {on_median:7.1} MB/s ({on_min:.1}-{on_max:.1}), observer cost {:+.1}%",
            (off_median / on_median - 1.0) * 100.0
        );
    }

    fn quiet() -> CommandSpec {
        if cfg!(windows) {
            CommandSpec::program(
                "cmd.exe",
                vec!["/d".into(), "/q".into(), "/c".into(), "more".into()],
            )
        } else {
            CommandSpec::program("/bin/cat", vec![])
        }
    }

    fn drain(session: &TerminalSession, chunk: &[u8], observe: bool) -> f64 {
        session
            .observe_program_status_for_bench
            .store(observe, Ordering::Relaxed);
        let started = Instant::now();
        for _ in 0..DRAIN_TOTAL / chunk.len() {
            session.process_output(chunk);
        }
        mb_per_s(DRAIN_TOTAL, started.elapsed())
    }

    /// The UI drain alone: PTY-sized reads parsed into one session's grid.
    #[test]
    #[ignore = "benchmark"]
    fn observer_cost_in_the_drain() {
        let (session, _rx) = TerminalSession::spawn(quiet(), 120, 40).expect("spawn");
        println!(
            "drain: {} MiB per run in {} KiB reads, {DRAIN_RUNS} runs each, median (min-max)",
            DRAIN_TOTAL >> 20,
            CHUNK >> 10
        );
        for (name, chunk) in workloads(CHUNK) {
            drain(&session, &chunk, true); // fill the grid and scrollback first
            let (mut off, mut on) = (Vec::new(), Vec::new());
            for _ in 0..DRAIN_RUNS {
                off.push(drain(&session, &chunk, false));
                on.push(drain(&session, &chunk, true));
            }
            report(name, &mut off, &mut on);
        }
        session.kill();
    }

    fn cat(path: &Path) -> CommandSpec {
        if cfg!(windows) {
            let cmd = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("cmd.exe");
            CommandSpec::program(
                cmd.to_string_lossy(),
                ["/d", "/q", "/c", "type"]
                    .into_iter()
                    .map(String::from)
                    .chain([path.to_string_lossy().into_owned()])
                    .chain(["&", "echo", "MUXEL_BENCH_END"].map(String::from))
                    .collect(),
            )
        } else {
            CommandSpec::program(
                "/bin/sh",
                vec![
                    "-c".into(),
                    format!("cat '{}'; echo MUXEL_BENCH_END", path.display()),
                ],
            )
        }
    }

    /// Spawn to sentinel: the child writes the file through the platform PTY
    /// while this thread drains it like the view does.
    fn through_pty(path: &Path, observe: bool) -> (f64, usize) {
        let started = Instant::now();
        let (session, rx) = TerminalSession::spawn(cat(path), 120, 40).expect("spawn");
        session
            .observe_program_status_for_bench
            .store(observe, Ordering::Relaxed);
        let deadline = started + Duration::from_secs(300);
        let mut received = 0;
        let mut carry: Vec<u8> = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(PtyChunk::Output(bytes)) => {
                    session.process_output(&bytes);
                    received += bytes.len();
                    carry.extend_from_slice(&bytes[..bytes.len().min(SENTINEL.len())]);
                    let seen = carry.windows(SENTINEL.len()).any(|w| w == SENTINEL)
                        || bytes.windows(SENTINEL.len()).any(|w| w == SENTINEL);
                    if seen {
                        break;
                    }
                    carry.clear();
                    carry.extend_from_slice(&bytes[bytes.len().saturating_sub(SENTINEL.len())..]);
                }
                Ok(PtyChunk::Exit { .. }) | Err(async_channel::TryRecvError::Closed) => break,
                Err(async_channel::TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "no sentinel after 300 s");
                    std::thread::yield_now();
                }
            }
        }
        let rate = mb_per_s(PTY_TOTAL, started.elapsed());
        session.kill();
        (rate, received)
    }

    /// `cat`/`type` of a large file in a pane, end to end.
    #[test]
    #[ignore = "benchmark"]
    fn observer_cost_through_a_real_pty() {
        let dir = std::env::temp_dir().join(format!("muxel-bench-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        println!(
            "pty: {} MiB file per run, {PTY_RUNS} runs each, rate = file bytes / spawn-to-sentinel",
            PTY_TOTAL >> 20
        );
        for (name, content) in workloads(PTY_TOTAL).into_iter().take(3) {
            let path = dir.join(format!("{}.txt", name.replace(' ', "-")));
            std::fs::write(&path, &content).unwrap();
            let (mut off, mut on) = (Vec::new(), Vec::new());
            let mut received = 0;
            for _ in 0..PTY_RUNS {
                off.push(through_pty(&path, false).0);
                let (rate, bytes) = through_pty(&path, true);
                on.push(rate);
                received = bytes;
            }
            println!("{name:>18}: {received} bytes reached the drain");
            report(name, &mut off, &mut on);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
