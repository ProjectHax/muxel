//! Launch-local input cancellation and bounded OSC 133 shell evidence.

use muxel_core::prompt_marks::{BUSY_MARK, IDLE_MARK, PromptToken, TOKEN_LEN};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(windows)]
use std::time::Instant;

#[derive(Default)]
pub(crate) struct InputGate(AtomicU64);

const CLOSE: u64 = 1;
const DEPARTURE: u64 = 2;
const EPOCH_SHIFT: u32 = 2;

impl InputGate {
    pub fn epoch(&self) -> u64 {
        self.0.load(Ordering::Acquire) >> EPOCH_SHIFT
    }

    pub fn accepts(&self, epoch: u64) -> bool {
        self.0.load(Ordering::Acquire) == epoch << EPOCH_SHIFT
    }

    /// Departure closes admission while already-admitted writes drain.
    pub fn current(&self, epoch: u64) -> bool {
        self.epoch() == epoch
    }

    pub fn hold(&self) {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                Some(state.wrapping_add(1 << EPOCH_SHIFT) | CLOSE)
            })
            .expect("input gate update always succeeds");
    }

    pub fn resume(&self) {
        self.0.fetch_and(!CLOSE, Ordering::AcqRel);
    }

    pub fn hold_departure(&self) {
        self.0.fetch_or(DEPARTURE, Ordering::AcqRel);
    }

    pub fn release_departure(&self) {
        self.0.fetch_and(!DEPARTURE, Ordering::AcqRel);
    }
}

/// A coherent prompt observation and revision for close admission and expiry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellCloseReading {
    pub idle: bool,
    pub marks: u64,
    pub(super) prompt_expected: bool,
    #[cfg(windows)]
    pub(crate) observed: Option<Instant>,
    #[cfg(windows)]
    pub(super) revision: u64,
    pub(super) busy: bool,
    pub(super) command_started: bool,
}

#[derive(Default)]
pub(super) struct ShellPrompt {
    state: Mutex<PromptState>,
    token: Option<PromptToken>,
    read: AtomicU64,
}

#[derive(Default)]
struct PromptState {
    reading: ShellCloseReading,
    partial: bool,
    typed: bool,
    cancel: bool,
    follow: bool,
    read_at_input: u64,
}

impl PromptState {
    fn current_reading(&self) -> ShellCloseReading {
        ShellCloseReading {
            idle: self.reading.idle && !self.partial,
            prompt_expected: self.reading.prompt_expected || self.partial,
            ..self.reading
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub read: u64,
    pub read_at_input: u64,
    pub follow: bool,
}

impl ShellPrompt {
    pub fn new(token: Option<PromptToken>) -> Self {
        Self {
            token,
            state: Mutex::new(PromptState {
                reading: ShellCloseReading {
                    prompt_expected: token.is_some(),
                    ..ShellCloseReading::default()
                },
                ..PromptState::default()
            }),
            ..Self::default()
        }
    }

    pub fn at_prompt(&self) -> bool {
        self.reading().idle
    }

    pub fn reading(&self) -> ShellCloseReading {
        self.state.lock().current_reading()
    }

    pub fn screen_reading(&self) -> (ShellCloseReading, Progress, bool) {
        let state = self.state.lock();
        let progress = Progress {
            read: self.read.load(Ordering::Acquire),
            read_at_input: state.read_at_input,
            follow: state.follow,
        };
        (state.current_reading(), progress, state.typed)
    }

    pub fn progress(&self) -> Progress {
        self.screen_reading().1
    }

    /// Queue input and record its boundary without racing an output mark.
    /// `send` must queue bytes without doing PTY I/O.
    pub fn write(
        &self,
        bytes: &[u8],
        send: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        self.write_input(Some(bytes), send)
    }

    pub fn write_pointer(&self, send: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
        self.write_input(None, send)
    }

    fn write_input(
        &self,
        bytes: Option<&[u8]>,
        send: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if bytes.is_some_and(<[u8]>::is_empty) {
            return send();
        }
        let mut state = self.state.lock();
        let read = self.read.load(Ordering::Acquire);
        send()?;
        state.follow = false;
        state.read_at_input = read;
        Self::record_observation(&mut state.reading);
        if let Some(bytes) = bytes {
            let enter = if bytes.starts_with(b"\x1b[200~") && bytes.ends_with(b"\x1b[201~") {
                None
            } else {
                bytes
                    .iter()
                    .rposition(|&byte| matches!(byte, b'\r' | b'\n'))
            };
            if enter.is_some() {
                // The shell can run the command before C arrives, or skip
                // C entirely. Submission at a marked prompt is enough.
                state.reading.command_started |= state.reading.idle || state.reading.busy;
                state.reading.idle = false;
                state.reading.busy = false;
            }
            let tail = &bytes[enter.map_or(0, |end| end + 1)..];
            state.typed = !tail.is_empty();
            state.cancel = tail.last() == Some(&0x03);
        }
        Ok(())
    }

    #[cfg(test)]
    fn submitted(&self, bytes: &[u8]) {
        self.write(bytes, || Ok(())).unwrap();
    }

    fn mark(&self, state: &mut PromptState, mark: Mark) {
        let wrapped = self.token.is_some();
        let prompt = mark.prompt(wrapped);
        state.reading.marks = state.reading.marks.wrapping_add(1);
        state.reading.prompt_expected |= mark != Mark::Other;
        state.reading.idle = prompt && mark != Mark::WrappedBusy;
        if !wrapped || prompt || mark == Mark::Command {
            state.reading.busy = mark == Mark::WrappedBusy;
        }
        if mark == Mark::Command || prompt || (mark == Mark::CommandEnd && !wrapped) {
            state.reading.command_started = mark == Mark::Command;
        }
        if prompt && state.cancel {
            state.typed = false;
            state.cancel = false;
        }
        if mark.end(wrapped) {
            state.follow = !state.typed;
        }
        Self::record_observation(&mut state.reading);
    }

    fn record_observation(_reading: &mut ShellCloseReading) {
        #[cfg(windows)]
        {
            _reading.observed = Some(Instant::now());
            _reading.revision = _reading.revision.wrapping_add(1);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    PromptStart,
    PromptEnd,
    WrappedIdle,
    WrappedBusy,
    Command,
    CommandEnd,
    Other,
}

impl Mark {
    fn prompt(self, wrapped: bool) -> bool {
        self.end(wrapped) || (!wrapped && self == Self::PromptStart)
    }

    pub fn end(self, wrapped: bool) -> bool {
        matches!(self, Self::WrappedIdle | Self::WrappedBusy)
            || (!wrapped && self == Self::PromptEnd)
    }
}

const OSC_133: &[u8] = b"133;";
const MARK_PREFIX_LEN: usize = TOKEN_LEN
    + if BUSY_MARK.len() > IDLE_MARK.len() {
        BUSY_MARK.len()
    } else {
        IDLE_MARK.len()
    };

#[derive(Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc {
        prefix: [u8; MARK_PREFIX_LEN],
        len: usize,
        escaped: bool,
    },
    String {
        escaped: bool,
    },
}

/// Keeps only the bytes needed to recognize the wrapper's final prompt marks.
#[derive(Default)]
pub(super) struct ShellMarks {
    state: State,
}

impl ShellMarks {
    pub fn advance(&mut self, bytes: &[u8], prompt: &ShellPrompt) {
        prompt.read.fetch_add(bytes.len() as u64, Ordering::AcqRel);
        let was_partial = self.could_be_shell_mark();
        let mut state = None;
        self.scan(bytes, prompt.token.as_ref(), |_, mark| {
            prompt.mark(state.get_or_insert_with(|| prompt.state.lock()), mark);
        });
        let partial = self.could_be_shell_mark();
        if was_partial != partial {
            let state = state.get_or_insert_with(|| prompt.state.lock());
            state.partial = partial;
            ShellPrompt::record_observation(&mut state.reading);
        }
    }

    pub fn scan(
        &mut self,
        bytes: &[u8],
        token: Option<&PromptToken>,
        mut found: impl FnMut(usize, Mark),
    ) {
        let mut at = 0;
        while at < bytes.len() {
            if matches!(self.state, State::Ground) {
                let Some(skip) = bytes[at..].iter().position(|&byte| byte == 0x1b) else {
                    return;
                };
                at += skip;
            }
            let byte = bytes[at];
            let state = std::mem::take(&mut self.state);
            self.state = match state {
                State::Ground => {
                    if byte == 0x1b {
                        State::Escape
                    } else {
                        State::Ground
                    }
                }
                State::Escape => Self::escape(byte),
                State::String { escaped } => {
                    if matches!(byte, 0x18 | 0x1a) || (escaped && byte == b'\\') {
                        State::Ground
                    } else {
                        State::String {
                            escaped: byte == 0x1b,
                        }
                    }
                }
                State::Osc {
                    mut prefix,
                    mut len,
                    escaped,
                } => {
                    if matches!(byte, 0x18 | 0x1a) {
                        State::Ground
                    } else if (!escaped && byte == 0x07) || (escaped && byte == b'\\') {
                        if len >= 5 && prefix.starts_with(OSC_133) {
                            let valid = len == 5 || prefix[5] == b';';
                            let mark = if matches_token(&prefix, len, IDLE_MARK, token) {
                                Mark::WrappedIdle
                            } else if matches_token(&prefix, len, BUSY_MARK, token) {
                                Mark::WrappedBusy
                            } else if valid {
                                match prefix[4] {
                                    b'A' => Mark::PromptStart,
                                    b'B' => Mark::PromptEnd,
                                    b'C' => Mark::Command,
                                    b'D' => Mark::CommandEnd,
                                    _ => Mark::Other,
                                }
                            } else {
                                Mark::Other
                            };
                            found(at + 1, mark);
                        }
                        State::Ground
                    } else if escaped {
                        Self::escape(byte)
                    } else if byte == 0x1b {
                        State::Osc {
                            prefix,
                            len,
                            escaped: true,
                        }
                    } else {
                        if len < prefix.len() {
                            prefix[len] = byte;
                        }
                        len = len.saturating_add(1);
                        State::Osc {
                            prefix,
                            len,
                            escaped: false,
                        }
                    }
                }
            };
            at += 1;
        }
    }

    // The shell can have started work while only the start of C has
    // arrived. Even a lone ESC can still begin that mark.
    pub fn could_be_shell_mark(&self) -> bool {
        match &self.state {
            State::Escape => true,
            State::Osc {
                prefix,
                len,
                escaped,
            } => *escaped || OSC_133.starts_with(&prefix[..(*len).min(OSC_133.len())]),
            State::Ground | State::String { .. } => false,
        }
    }

    fn escape(byte: u8) -> State {
        match byte {
            b']' => State::Osc {
                prefix: [0; MARK_PREFIX_LEN],
                len: 0,
                escaped: false,
            },
            b'P' | b'X' | b'^' | b'_' => State::String { escaped: false },
            0x1b => State::Escape,
            // C0 controls execute without leaving VTE's Escape state.
            0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => State::Escape,
            _ => State::Ground,
        }
    }
}

fn matches_token(bytes: &[u8], len: usize, status: &str, token: Option<&PromptToken>) -> bool {
    token.is_some_and(|token| {
        len == status.len() + TOKEN_LEN
            && bytes.starts_with(status.as_bytes())
            && &bytes[status.len()..len] == token
    })
}

#[cfg(test)]
mod tests {
    use super::{InputGate, ShellMarks, ShellPrompt};

    const TEST_TOKEN: [u8; 32] = *b"0123456789abcdef0123456789abcdef";
    const TEST_IDLE: &[u8] = b"\x1b]133;B;muxel=idle;0123456789abcdef0123456789abcdef\x1b\\";
    const TEST_BUSY: &[u8] = b"\x1b]133;B;muxel=busy;0123456789abcdef0123456789abcdef\x07";

    #[test]
    fn hold_changes_the_epoch_and_resume_only_clears_the_hold() {
        let gate = InputGate::default();
        let queued = gate.epoch();
        assert!(gate.accepts(queued));
        gate.hold();
        assert!(!gate.accepts(queued));
        assert!(!gate.accepts(gate.epoch()));
        gate.resume();
        assert!(!gate.accepts(queued));
        assert!(gate.accepts(gate.epoch()));
    }

    #[test]
    fn departure_drains_its_epoch_and_releases_independently_of_close() {
        let gate = InputGate::default();
        let pending = gate.epoch();
        gate.hold_departure();
        assert!(gate.current(pending));
        assert!(!gate.accepts(pending));
        gate.hold();
        assert!(!gate.current(pending));
        gate.release_departure();
        assert!(!gate.accepts(gate.epoch()));
        gate.hold_departure();
        gate.resume();
        assert!(!gate.accepts(gate.epoch()));
        gate.release_departure();
        assert!(gate.accepts(gate.epoch()));
        assert!(!gate.current(pending));
    }

    #[test]
    fn windows_shell_without_osc133_asks() {
        let prompt = ShellPrompt::default();
        let mut marks = ShellMarks::default();
        marks.advance(b"PS C:\\> ", &prompt);
        assert!(!prompt.at_prompt());
    }

    #[test]
    fn shell_marks_survive_every_read_split_and_both_terminators() {
        for bytes in [b"\x1b]133;A\x07".as_slice(), b"\x1b]133;B;aid=1\x1b\\"] {
            for split in 0..=bytes.len() {
                let prompt = ShellPrompt::default();
                let mut marks = ShellMarks::default();
                marks.advance(&bytes[..split], &prompt);
                marks.advance(&bytes[split..], &prompt);
                assert!(prompt.at_prompt(), "split {split}");
                assert_eq!(prompt.reading().marks, 1, "one complete mark per split");
                prompt.submitted(b"command\r");
                assert!(!prompt.at_prompt());
                marks.advance(bytes, &prompt);
                assert!(prompt.at_prompt());
                marks.advance(b"\x1b]133;C\x07", &prompt);
                assert!(!prompt.at_prompt());
                marks.advance(bytes, &prompt);
                marks.advance(b"\x1b]133;D;0\x07", &prompt);
                assert!(!prompt.at_prompt());
            }
        }
    }

    #[test]
    fn wrapped_powershell_waits_for_its_final_mark_and_revokes_partial_command_start() {
        let prompt = ShellPrompt::new(Some(TEST_TOKEN));
        let mut marks = ShellMarks::default();
        marks.advance(b"\x1b]133;A\x1b\\PS> \x1b]133;B;aid=profile\x07", &prompt);
        assert!(
            !prompt.reading().idle,
            "a theme's end mark precedes the wrapper's checks"
        );
        marks.advance(TEST_BUSY, &prompt);
        assert!(
            !prompt.reading().idle,
            "the wrapper found work in the shell"
        );
        marks.advance(b"\x1b]133;A\x07\x1b]133;B\x07", &prompt);
        assert!(
            prompt.reading().busy,
            "theme marks cannot clear known background work"
        );

        marks.advance(&TEST_IDLE[..TEST_IDLE.len() - 1], &prompt);
        assert!(!prompt.reading().idle, "the wrapper's mark is incomplete");
        marks.advance(b"\\", &prompt);
        let ready = prompt.reading();
        assert!(ready.idle, "the wrapper finished its idle checks");
        assert!(!ready.busy);

        marks.advance(b"\x1b]133;C", &prompt);
        assert!(!prompt.reading().idle, "a command can start across reads");
        assert_eq!(prompt.reading().marks, ready.marks);
        marks.advance(b"\x07", &prompt);
        assert!(!prompt.reading().idle);
        assert_eq!(prompt.reading().marks, ready.marks + 1);
    }

    #[test]
    fn wrapped_powershell_accepts_only_this_launchs_token() {
        let prompt = ShellPrompt::new(Some(TEST_TOKEN));
        let mut marks = ShellMarks::default();
        for mark in [
            b"\x1b]133;B;muxel=idle\x07".as_slice(),
            b"\x1b]133;B;muxel=idle;0123456789abcdef0123456789abcdee\x07",
            b"\x1b]133;B;muxel=idle;0123456789abcdef0123456789abcdef;extra\x07",
        ] {
            marks.advance(mark, &prompt);
            assert!(!prompt.at_prompt(), "untrusted mark {mark:?}");
        }
        for split in 0..=TEST_IDLE.len() {
            marks.advance(&TEST_IDLE[..split], &prompt);
            marks.advance(&TEST_IDLE[split..], &prompt);
            assert!(
                prompt.at_prompt(),
                "this launch's idle mark split at {split}"
            );
            marks.advance(TEST_BUSY, &prompt);
            assert!(!prompt.at_prompt());
        }
    }

    #[test]
    fn wrapped_powershell_withdraws_idle_at_every_command_mark_prefix() {
        let command = b"\x1b]133;C\x1b\\";
        for split in 1..command.len() {
            let prompt = ShellPrompt::new(Some(TEST_TOKEN));
            let mut marks = ShellMarks::default();
            marks.advance(TEST_IDLE, &prompt);
            let ready = prompt.reading();
            assert!(ready.idle);

            marks.advance(&command[..split], &prompt);
            assert!(
                !prompt.at_prompt(),
                "pending command mark after {split} bytes"
            );
            assert_eq!(prompt.reading().marks, ready.marks);
            marks.advance(&command[split..], &prompt);
            assert!(!prompt.at_prompt());
            assert_eq!(prompt.reading().marks, ready.marks + 1);
        }
    }

    #[test]
    fn wrapped_powershell_restores_idle_when_a_partial_escape_is_unrelated() {
        let prompt = ShellPrompt::new(Some(TEST_TOKEN));
        let mut marks = ShellMarks::default();
        marks.advance(&[TEST_IDLE, b"\x1b]133;"].concat(), &prompt);
        assert!(!prompt.at_prompt());
        assert_eq!(prompt.reading().marks, 1);

        marks.advance(b"\x18", &prompt);
        assert!(
            prompt.at_prompt(),
            "cancelling OSC reveals the completed idle mark"
        );
        let ready = prompt.reading();
        marks.advance(b"\x1b", &prompt);
        assert!(!prompt.at_prompt());
        marks.advance(b"[?25h", &prompt);
        assert!(
            prompt.at_prompt(),
            "a cursor control does not end the prompt"
        );
        assert_eq!(prompt.reading().marks, ready.marks);
        #[cfg(windows)]
        assert_ne!(prompt.reading(), ready);

        marks.advance(b"\x1b]", &prompt);
        prompt.submitted(b"command\r");
        marks.advance(b"2;title\x07", &prompt);
        assert!(
            !prompt.at_prompt(),
            "an unrelated escape cannot undo an Enter"
        );
        assert!(prompt.reading().command_started);
    }

    #[test]
    fn submitting_input_and_withdrawing_idle_are_one_observation() {
        use std::sync::mpsc::{channel, sync_channel};

        const READY: &[u8] = b"\x1b]133;B\x07";
        let prompt = ShellPrompt::default();
        ShellMarks::default().advance(READY, &prompt);
        let before = prompt.reading();
        assert!(before.idle);

        let (tx, rx) = channel::<()>();
        drop(rx);
        let failure = prompt.write(b"\r", || tx.send(()).map_err(std::io::Error::other));
        assert!(failure.is_err());
        assert_eq!(
            prompt.reading(),
            before,
            "refused input must preserve prompt evidence"
        );

        let excluded = std::thread::scope(|scope| {
            let (queued, dequeue) = sync_channel(0);
            let (probed, checked) = sync_channel(0);
            let prompt = &prompt;
            scope.spawn(move || {
                dequeue.recv().unwrap();
                probed.send(prompt.state.try_lock().is_none()).unwrap();
                ShellMarks::default().advance(READY, prompt);
            });
            let mut excluded = false;
            prompt
                .write(b"\r", || {
                    queued.send(()).unwrap();
                    excluded = checked.recv().unwrap();
                    Ok(())
                })
                .unwrap();
            excluded
        });
        assert!(
            excluded,
            "the reader can run after queueing and before idle is withdrawn"
        );
        assert!(prompt.at_prompt(), "the reader's newer prompt must be kept");
        assert_eq!(prompt.reading().marks, before.marks + 1);
    }

    #[test]
    fn a_wrapped_submission_confirms_work_even_without_a_command_mark() {
        let prompt = ShellPrompt::new(Some(TEST_TOKEN));
        let mut marks = ShellMarks::default();
        marks.advance(TEST_IDLE, &prompt);
        // Newlines inside bracketed paste are text. Enter then sends the line.
        prompt.submitted(b"\x1b[200~a\nb\x1b[201~");
        assert!(!prompt.reading().command_started);
        prompt.submitted(b"\r");
        assert!(prompt.reading().command_started);
        marks.advance(b"\x1b]133;A\x07\x1b]133;B\x07", &prompt);
        assert!(
            prompt.reading().command_started,
            "a theme can draw before the wrapper completes"
        );
        marks.advance(TEST_IDLE, &prompt);
        assert!(!prompt.reading().command_started);
    }

    #[test]
    fn a_complete_command_mark_confirms_work_without_wrapper() {
        let prompt = ShellPrompt::default();
        let mut marks = ShellMarks::default();
        marks.advance(b"\x1b]133;B\x07", &prompt);
        marks.advance(b"\x1b]133;C", &prompt);
        assert!(!prompt.reading().command_started);
        marks.advance(b"\x07", &prompt);
        assert!(prompt.reading().command_started);
        marks.advance(b"\x1b]133;D;0\x07", &prompt);
        assert!(!prompt.reading().command_started);
    }

    #[test]
    fn a_missing_integrated_prompt_is_distinct_from_an_unmarked_shell() {
        let wrapped = ShellPrompt::new(Some(TEST_TOKEN));
        assert!(!wrapped.reading().idle);
        assert!(wrapped.reading().prompt_expected);

        let ordinary = ShellPrompt::default();
        let mut marks = ShellMarks::default();
        marks.advance(b"ordinary shell> ", &ordinary);
        assert!(!ordinary.reading().prompt_expected);
        marks.advance(b"\x1b]133;", &ordinary);
        assert_eq!(ordinary.reading().marks, 0);
        assert!(ordinary.reading().prompt_expected);
        marks.advance(b"\x18", &ordinary);
        assert!(!ordinary.reading().prompt_expected);
        marks.advance(b"\x1b]133;B\x07", &ordinary);
        let at_prompt = ordinary.reading();
        assert!(at_prompt.idle);
        marks.advance(b"\x1b]133;C", &ordinary);
        let partial = ordinary.reading();
        assert_eq!(partial.marks, at_prompt.marks);
        assert!(!partial.idle);
        assert!(partial.prompt_expected);
        marks.advance(b"\x07\x1b]133;D;0\x07", &ordinary);
        let between_prompts = ordinary.reading();
        assert!(!between_prompts.idle);
        assert!(!between_prompts.command_started);
        assert!(between_prompts.prompt_expected);
    }

    #[test]
    fn shell_marks_reject_lookalikes_cancellation_and_nested_strings() {
        for bytes in [
            b"\x1b]133;Afoo\x07".as_slice(),
            b"\x1b]133;Z\x07",
            b"\x1b]133;A\x18\x07",
            b"\x1b]133;A\x1a\x07",
            b"\x1b]133;A\x1b\x07",
            b"\x1b]1333;A\x07",
            b"\x1b]2;133;A\x07",
            b"133;A",
            b"\x1bP\x1b]133;A\x07\x1b\\",
            b"\x1b_\x1b]133;A\x07\x1b\\",
        ] {
            let prompt = ShellPrompt::default();
            let mut marks = ShellMarks::default();
            marks.advance(bytes, &prompt);
            assert!(!prompt.at_prompt(), "{bytes:?}");
        }
    }

    #[test]
    fn shell_prompt_observation_ignores_paint_synchronization_and_bounds_payloads() {
        let prompt = ShellPrompt::default();
        let mut marks = ShellMarks::default();
        marks.advance(b"\x1b[?2026h\x1b]133;A\x07", &prompt);
        assert!(prompt.at_prompt());
        prompt.submitted(b"draft");
        assert!(prompt.at_prompt());
        marks.advance(b"\x1b]133;C;", &prompt);
        for _ in 0..100_000 {
            marks.advance(b"x", &prompt);
        }
        marks.advance(b"\x07", &prompt);
        assert!(!prompt.at_prompt());
        marks.advance(b"\x1b]133;B\x1b\\\x1b[?2026l", &prompt);
        assert!(prompt.at_prompt());
        assert!(
            !ShellPrompt::default().at_prompt(),
            "a new launch has no shell evidence"
        );
    }
}
