//! Operations that muxel can still type for. The last owner removes the entry.
//! A confirmed exit closes admission and interrupts each owner at its next write.

use crate::workflow_engine::Ticket;
use muxel_core::control::Response;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PendingKind {
    CtlSend,
    CtlKeys,
    AutoContinue,
    WorkflowFix(Ticket),
    Dictation,
    Upload,
    WakeSweep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingEntry {
    pub kind: PendingKind,
    pub pane: Option<Uuid>,
}

struct Caller {
    reply: mpsc::Sender<Response>,
    interrupted: Box<dyn FnOnce() -> Response + Send>,
    written: Option<async_channel::Receiver<()>>,
}

struct Live {
    entry: PendingEntry,
    interrupted: Arc<AtomicBool>,
    caller: Option<Caller>,
}

#[derive(Default)]
struct Registry {
    next: u64,
    live: BTreeMap<u64, Live>,
    departing: bool,
    reply_writes: Vec<async_channel::Receiver<()>>,
}

#[derive(Default, Clone)]
pub(super) struct PendingInputs(Arc<Mutex<Registry>>);

#[derive(Debug)]
pub(super) struct Departing;

impl PendingInputs {
    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn begin(
        &self,
        kind: PendingKind,
        pane: Option<Uuid>,
    ) -> Result<PendingInput, Departing> {
        let mut registry = self.registry();
        if registry.departing {
            return Err(Departing);
        }
        let interrupted = Arc::new(AtomicBool::new(false));
        let id = registry.next;
        registry.next += 1;
        registry.live.insert(
            id,
            Live {
                entry: PendingEntry { kind, pane },
                interrupted: interrupted.clone(),
                caller: None,
            },
        );
        Ok(PendingInput(Arc::new(Registration {
            inputs: self.clone(),
            id,
            interrupted,
        })))
    }

    pub(super) fn pending(&self) -> Vec<PendingEntry> {
        self.registry()
            .live
            .values()
            .filter(|op| !op.interrupted.load(Ordering::Acquire))
            .map(|op| op.entry)
            .collect()
    }

    pub(super) fn departing(&self) -> bool {
        self.registry().departing
    }

    /// A restart gave up. New operations can be admitted, while every
    /// interrupted operation retains its own cancellation flag.
    pub(super) fn resume(&self) {
        self.registry().departing = false;
    }

    /// Interrupt the dictations and nothing else. No caller waits for one.
    pub(super) fn interrupt_dictation(&self) {
        for op in self.registry().live.values() {
            if op.entry.kind == PendingKind::Dictation {
                op.interrupted.store(true, Ordering::Release);
            }
        }
    }

    pub(super) fn depart(&self) -> Vec<PendingEntry> {
        let mut registry = self.registry();
        registry.departing = true;
        let Registry {
            live, reply_writes, ..
        } = &mut *registry;
        live.values_mut()
            .filter_map(|op| {
                if op.interrupted.swap(true, Ordering::AcqRel) {
                    return None;
                }
                if let Some(caller) = op.caller.take()
                    && caller.reply.send((caller.interrupted)()).is_ok()
                {
                    reply_writes.extend(caller.written);
                }
                Some(op.entry)
            })
            .collect()
    }

    /// An explicit Quit lets the connection worker finish its bounded socket
    /// write before calling GPUI's quit, independently of the terminal job.
    pub(super) fn writing_replies(&self) -> bool {
        let mut registry = self.registry();
        registry.reply_writes.retain(|written| !written.is_closed());
        !registry.reply_writes.is_empty()
    }

    /// Connection workers that received a cancellation reply. Shutdown keeps
    /// them alive through their socket write, independently of terminal input.
    pub(super) fn take_reply_writes(&self) -> Vec<async_channel::Receiver<()>> {
        std::mem::take(&mut self.registry().reply_writes)
    }
}

struct Registration {
    inputs: PendingInputs,
    id: u64,
    interrupted: Arc<AtomicBool>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.inputs.registry().live.remove(&self.id);
    }
}

#[derive(Clone)]
#[must_use]
pub(super) struct PendingInput(Arc<Registration>);

impl PendingInput {
    pub(super) fn interrupted(&self) -> bool {
        self.0.interrupted.load(Ordering::Acquire)
    }

    /// Whether the caller has stopped waiting: its connection has been answered, as
    /// when the reply took too long.
    pub(super) fn caller_gone(&self) -> bool {
        let registry = self.0.inputs.registry();
        let op = registry.live.get(&self.0.id);
        op.and_then(|op| op.caller.as_ref()?.written.as_ref())
            .is_some_and(|written| written.is_closed())
    }

    pub(super) fn attach_caller(
        &self,
        reply: mpsc::Sender<Response>,
        written: Option<async_channel::Receiver<()>>,
        interrupted: Response,
    ) {
        let mut registry = self.0.inputs.registry();
        let op = registry.live.get_mut(&self.0.id).expect("held input");
        op.caller = Some(Caller {
            reply,
            interrupted: Box::new(move || interrupted),
            written,
        });
    }

    /// The caller, to be answered by what this input becomes. `None` once it's
    /// interrupted, which has answered the caller, or the caller has gone.
    pub(super) fn take_caller(
        &self,
    ) -> Option<(mpsc::Sender<Response>, Option<async_channel::Receiver<()>>)> {
        let mut registry = self.0.inputs.registry();
        let caller = registry.live.get_mut(&self.0.id)?.caller.take()?;
        let gone = caller.written.as_ref().is_some_and(|w| w.is_closed());
        (!gone).then_some((caller.reply, caller.written))
    }

    /// Set the answer a departure owes after the write just admitted. Quit
    /// can stop the event loop before the operation's next timer wakes.
    pub(super) fn on_interrupt(&self, response: impl FnOnce() -> Response) {
        let mut registry = self.0.inputs.registry();
        if let Some(caller) = registry
            .live
            .get_mut(&self.0.id)
            .and_then(|op| op.caller.as_mut())
        {
            let response = response();
            caller.interrupted = Box::new(move || response);
        }
    }

    /// Read the outcome of a queued write when departure is confirmed.
    pub(super) fn on_interrupt_with(&self, response: impl FnOnce() -> Response + Send + 'static) {
        let mut registry = self.0.inputs.registry();
        if let Some(caller) = registry
            .live
            .get_mut(&self.0.id)
            .and_then(|op| op.caller.as_mut())
        {
            caller.interrupted = Box::new(response);
        }
    }

    pub(super) fn answer(&self, response: Response) {
        let mut registry = self.0.inputs.registry();
        if let Some(caller) = registry
            .live
            .get_mut(&self.0.id)
            .and_then(|op| op.caller.take())
        {
            let _ = caller.reply.send(response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PendingEntry, PendingInputs, PendingKind};
    use uuid::Uuid;

    #[test]
    fn app_input_registrations_remain_until_the_final_guard_drops() {
        let inputs = PendingInputs::default();
        let pane = Uuid::new_v4();
        for (kind, pane) in [
            (PendingKind::Dictation, None),
            (PendingKind::Upload, Some(pane)),
            (PendingKind::WakeSweep, None),
        ] {
            let input = inputs.begin(kind, pane).unwrap();
            let worker = input.clone();
            drop(input);
            assert_eq!(inputs.pending(), [PendingEntry { kind, pane }]);
            drop(worker);
            assert!(inputs.pending().is_empty(), "{kind:?} outlived its guard");
        }
    }
}
