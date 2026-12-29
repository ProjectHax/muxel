//! How many connections may be answered at once.

use muxel_core::web::source;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Places for everyone, and at most this many for each source, so that one that
/// holds on to its connections leaves some for the others.
const PLACES: usize = 256;
const PLACES_EACH: usize = 32;

pub(crate) struct Room {
    places: Arc<Semaphore>,
    taken: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

/// Held for as long as a connection is answered. A live one gives it back.
pub(crate) struct Place {
    _place: OwnedSemaphorePermit,
    taken: Arc<Mutex<HashMap<IpAddr, usize>>>,
    source: IpAddr,
}

impl Room {
    pub(crate) fn new() -> Self {
        Self {
            places: Arc::new(Semaphore::new(PLACES)),
            taken: Arc::default(),
        }
    }

    /// Wait for a place, before accepting who it is for.
    pub(crate) async fn free(&self) -> OwnedSemaphorePermit {
        let place = self.places.clone().acquire_owned().await;
        place.expect("the semaphore is never closed")
    }

    /// Give the place to `address`, unless it has its share already.
    pub(crate) fn give(&self, place: OwnedSemaphorePermit, address: IpAddr) -> Option<Place> {
        let source = source(address);
        let mut taken = self.taken.lock();
        let count = taken.entry(source).or_default();
        if *count >= PLACES_EACH {
            return None;
        }
        *count += 1;
        Some(Place {
            _place: place,
            taken: self.taken.clone(),
            source,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.taken.lock();
        if let Some(count) = taken.get_mut(&self.source) {
            *count -= 1;
            if *count == 0 {
                taken.remove(&self.source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PLACES_EACH, Room};

    #[test]
    fn nobody_can_take_every_place() {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        runtime.unwrap().block_on(async {
            let room = Room::new();
            let mut held = Vec::new();
            for at in 0..PLACES_EACH {
                let from = format!("127.0.0.{at}").parse().unwrap();
                held.extend(room.give(room.free().await, from));
            }
            assert_eq!(held.len(), PLACES_EACH);
            let here = "::1".parse().unwrap();
            assert!(room.give(room.free().await, here).is_none());
            let other = "10.0.0.9".parse().unwrap();
            assert!(room.give(room.free().await, other).is_some());
            held.pop();
            assert!(room.give(room.free().await, here).is_some());
            held.clear();
            assert!(room.taken.lock().is_empty());
        });
    }
}
