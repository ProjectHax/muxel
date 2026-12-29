//! Other viewers of a live terminal: the web panel shows the same session in a
//! browser, with an emulator of its own there.
//!
//! A viewer gets the screen first ([`crate::snapshot`]) and then what the
//! program prints, cut at one point of the output so that nothing is missing or
//! doubled. A viewer that falls behind loses what it hasn't taken and gets the
//! screen again; it never holds the terminal up.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use uuid::Uuid;

use crate::TerminalSession;

/// How much output may wait for one viewer.
const FEED_CAPACITY: usize = 1024 * 1024;
/// How much of an unfinished sequence is kept. Longer ones are strings, such as
/// a copied text, which a viewer can do without.
const UNFINISHED_CAPACITY: usize = 4096;

/// What a viewer is handed, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    /// Start over at this size: `bytes` draw the screen as it is now.
    Screen {
        cols: u16,
        rows: u16,
        bytes: Vec<u8>,
    },
    /// What the program printed since.
    Output(Arc<[u8]>),
}

/// A size that a viewer asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldSize {
    /// Which viewer, by whatever id its owner knows it.
    pub by: Uuid,
    pub cols: u16,
    pub rows: u16,
}

/// What a viewer's own terminal may send for the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseInput {
    /// Mouse reports, in either encoding.
    Report,
    /// Up and down keys, which the wheel turns into for some programs.
    Arrows,
}

impl MouseInput {
    /// Whether these turn the wheel back, in either encoding.
    pub(crate) fn turns_back(reports: &[u8]) -> bool {
        reports.starts_with(b"\x1b[<64;") || reports.starts_with(b"\x1b[M`")
    }

    /// `None` for anything else, even in part.
    pub(crate) fn parse(input: &[u8]) -> Option<Self> {
        fn report(input: &[u8]) -> Option<&[u8]> {
            let rest = input.strip_prefix(b"\x1b[")?;
            if let Some(coordinates) = rest.strip_prefix(b"M") {
                return coordinates.get(3..);
            }
            let rest = rest.strip_prefix(b"<")?;
            let end = rest.iter().position(|b| matches!(b, b'M' | b'm'))?;
            let mut numbers = rest[..end].split(|b| *b == b';');
            let number = |n: &[u8]| (1..=5).contains(&n.len()) && n.iter().all(u8::is_ascii_digit);
            let three = numbers.by_ref().take(3).filter(|n| number(n)).count() == 3;
            (three && numbers.next().is_none()).then(|| &rest[end + 1..])
        }
        fn arrow(input: &[u8]) -> Option<&[u8]> {
            let rest = input.strip_prefix(b"\x1b")?;
            let rest = rest.strip_prefix(b"[").or(rest.strip_prefix(b"O"))?;
            rest.strip_prefix(b"A").or(rest.strip_prefix(b"B"))
        }
        let all = |one: fn(&[u8]) -> Option<&[u8]>| {
            let mut rest = input;
            while !rest.is_empty() {
                rest = one(rest)?;
            }
            Some(())
        };
        if input.is_empty() {
            None
        } else if all(report).is_some() {
            Some(Self::Report)
        } else {
            all(arrow).map(|()| Self::Arrows)
        }
    }
}

#[derive(Default)]
struct Feed {
    events: VecDeque<ViewerEvent>,
    waiting: usize,
    /// The next event must be the screen: the viewer is new, fell behind, or the
    /// terminal changed in a way its output doesn't tell.
    needs_screen: bool,
    /// The viewer has taken everything and is waiting for that screen.
    asked: bool,
    scrollback: usize,
}

struct Slot {
    feed: Weak<Mutex<Feed>>,
    wake: async_channel::Sender<()>,
}

/// A session's viewers.
#[derive(Default)]
pub(crate) struct Viewers {
    state: Mutex<State>,
    count: Arc<AtomicUsize>,
    held_size: Mutex<Option<HeldSize>>,
}

#[derive(Default)]
struct State {
    slots: Vec<Slot>,
    unfinished: Unfinished,
}

impl Viewers {
    pub(crate) fn held_size(&self) -> Option<HeldSize> {
        *self.held_size.lock()
    }

    /// Whether that changes anything.
    pub(crate) fn hold_size(&self, size: Option<HeldSize>) -> bool {
        std::mem::replace(&mut *self.held_size.lock(), size) != size
    }

    pub(crate) fn any(&self) -> bool {
        self.count.load(Ordering::Relaxed) > 0
    }

    /// `bytes` have gone through the emulator. Called for all output, so that
    /// a viewer can join at any point of it.
    pub(crate) fn printed(&self, bytes: &[u8]) {
        let mut state = self.state.lock();
        state.unfinished.read(bytes);
        if state.slots.is_empty() {
            return;
        }
        let shared: Arc<[u8]> = bytes.into();
        state.slots.retain(|slot| {
            let Some(feed) = slot.feed.upgrade() else {
                return false;
            };
            let mut feed = feed.lock();
            if feed.needs_screen {
                return true;
            }
            if feed.waiting + shared.len() > FEED_CAPACITY {
                feed.start_over();
            } else {
                feed.waiting += shared.len();
                feed.events.push_back(ViewerEvent::Output(shared.clone()));
            }
            drop(feed);
            let _ = slot.wake.try_send(());
            true
        });
    }

    /// The terminal changed without printing anything: every viewer needs the
    /// screen again.
    pub(crate) fn changed(&self) {
        for slot in &self.state.lock().slots {
            if let Some(feed) = slot.feed.upgrade() {
                feed.lock().start_over();
                let _ = slot.wake.try_send(());
            }
        }
    }

    /// Whether a viewer is waiting for the screen.
    pub(crate) fn wanted(&self) -> bool {
        self.any()
            && self.state.lock().slots.iter().any(|slot| {
                slot.feed
                    .upgrade()
                    .is_some_and(|feed| feed.lock().wants_screen())
            })
    }

    /// Hand the screen to the viewers waiting for it. `write` gets how much
    /// history to include.
    pub(crate) fn serve(&self, cols: u16, rows: u16, mut write: impl FnMut(usize) -> Vec<u8>) {
        let state = self.state.lock();
        for slot in &state.slots {
            let Some(feed) = slot.feed.upgrade() else {
                continue;
            };
            let mut feed = feed.lock();
            if !feed.wants_screen() {
                continue;
            }
            let mut bytes = write(feed.scrollback);
            // The emulator has read these and is waiting for the rest.
            bytes.extend_from_slice(state.unfinished.bytes());
            feed.waiting = 0;
            feed.needs_screen = false;
            feed.asked = false;
            feed.events
                .push_back(ViewerEvent::Screen { cols, rows, bytes });
            drop(feed);
            let _ = slot.wake.try_send(());
        }
    }

    fn join(&self, scrollback: usize) -> (Arc<Mutex<Feed>>, async_channel::Receiver<()>) {
        let feed = Arc::new(Mutex::new(Feed {
            needs_screen: true,
            scrollback,
            ..Feed::default()
        }));
        let (wake, woken) = async_channel::bounded(1);
        self.state.lock().slots.push(Slot {
            feed: Arc::downgrade(&feed),
            wake,
        });
        self.count.fetch_add(1, Ordering::Relaxed);
        (feed, woken)
    }
}

impl Feed {
    fn wants_screen(&self) -> bool {
        self.needs_screen && self.asked
    }

    fn start_over(&mut self) {
        self.events.clear();
        self.waiting = 0;
        self.needs_screen = true;
    }
}

/// One viewer of a session. Dropping it leaves.
pub struct TerminalViewer {
    feed: Arc<Mutex<Feed>>,
    woken: async_channel::Receiver<()>,
    session: Weak<TerminalSession>,
    count: Arc<AtomicUsize>,
}

impl TerminalViewer {
    pub(crate) fn join(session: &Arc<TerminalSession>, scrollback: usize) -> Self {
        let viewers = session.viewers();
        let (feed, woken) = viewers.join(scrollback);
        Self {
            feed,
            woken,
            session: Arc::downgrade(session),
            count: viewers.count.clone(),
        }
    }

    /// The next event, or `None` once the session is gone. Runs on any executor.
    pub async fn next(&self) -> Option<ViewerEvent> {
        loop {
            if let Some(event) = self.take() {
                return Some(event);
            }
            // Not held while waiting: the last owner closes the PTY.
            self.session.upgrade()?.serve_viewers();
            if let Some(event) = self.take() {
                return Some(event);
            }
            self.woken.recv().await.ok()?;
        }
    }

    fn take(&self) -> Option<ViewerEvent> {
        let mut feed = self.feed.lock();
        let event = feed.events.pop_front();
        if let Some(ViewerEvent::Output(bytes)) = &event {
            feed.waiting -= bytes.len();
        }
        feed.asked = event.is_none();
        event
    }
}

impl Drop for TerminalViewer {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The end of the output so far that the emulator can't act on yet: the start of
/// an escape sequence or of a character. It follows vte 0.15's states.
#[derive(Default)]
pub(crate) struct Unfinished {
    state: Reading,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Reading {
    #[default]
    Text,
    Escape,
    EscapeIntermediate,
    Csi,
    /// OSC, DCS, SOS, PM or APC, by the character after the escape.
    Str(u8),
}

impl Unfinished {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn read(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            if self.state == Reading::Text {
                match rest.iter().position(|&byte| byte == 0x1b) {
                    Some(at) => {
                        self.bytes.clear();
                        self.enter(Reading::Escape);
                        self.bytes.push(0x1b);
                        rest = &rest[at + 1..];
                    }
                    None => {
                        self.text_end(rest);
                        return;
                    }
                }
                continue;
            }
            self.step(rest[0]);
            rest = &rest[1..];
        }
    }

    fn enter(&mut self, state: Reading) {
        self.state = state;
    }

    fn step(&mut self, byte: u8) {
        match byte {
            // Starts the next sequence from any state.
            0x1b => {
                self.bytes.clear();
                self.bytes.push(byte);
                return self.enter(Reading::Escape);
            }
            // CAN and SUB give a sequence up.
            0x18 | 0x1a => {
                self.bytes.clear();
                return self.enter(Reading::Text);
            }
            _ => {}
        }
        match self.state {
            Reading::Text => {}
            // Other controls take effect at once, inside the sequence.
            Reading::Escape | Reading::EscapeIntermediate | Reading::Csi if byte < 0x20 => {}
            Reading::Escape => {
                self.keep(byte);
                match byte {
                    0x20..=0x2f => self.enter(Reading::EscapeIntermediate),
                    b'[' => self.enter(Reading::Csi),
                    b']' | b'P' | b'X' | b'^' | b'_' => self.enter(Reading::Str(byte)),
                    0x30..=0x7e => self.finish(),
                    _ => {
                        self.bytes.pop();
                    }
                }
            }
            Reading::EscapeIntermediate => match byte {
                0x30..=0x7e => self.finish(),
                _ => self.keep(byte),
            },
            Reading::Csi => match byte {
                0x40..=0x7e => self.finish(),
                _ => self.keep(byte),
            },
            Reading::Str(b']') if byte == 0x07 => self.finish(),
            Reading::Str(b'P') if byte == 0x9c => self.finish(),
            Reading::Str(_) => {
                // Past the limit only its start is kept, which reads as a string
                // nobody knows.
                if self.bytes.len() >= UNFINISHED_CAPACITY {
                    self.bytes.truncate(2);
                }
                self.bytes.push(byte);
            }
        }
    }

    fn keep(&mut self, byte: u8) {
        if self.bytes.len() < UNFINISHED_CAPACITY {
            self.bytes.push(byte);
        }
    }

    fn finish(&mut self) {
        self.bytes.clear();
        self.enter(Reading::Text);
    }

    /// Keep the start of a character that `text`, which ends the output, cuts.
    fn text_end(&mut self, text: &[u8]) {
        // It can have started in the read before.
        let from = text.len().saturating_sub(3);
        if from > 0 || text.iter().any(|byte| !(0x80..0xc0).contains(byte)) {
            self.bytes.clear();
        }
        self.bytes.extend_from_slice(&text[from..]);
        let cut = match std::str::from_utf8(&self.bytes) {
            Ok(_) => self.bytes.len(),
            Err(_) => (0..self.bytes.len())
                .rev()
                .find(|&at| self.bytes[at] >= 0xc0)
                .filter(|&at| {
                    std::str::from_utf8(&self.bytes[at..])
                        .is_err_and(|error| error.valid_up_to() == 0 && error.error_len().is_none())
                })
                .unwrap_or(self.bytes.len()),
        };
        self.bytes.drain(..cut);
    }
}

#[cfg(test)]
#[path = "viewers_tests.rs"]
mod tests;
