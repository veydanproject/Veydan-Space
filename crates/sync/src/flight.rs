// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Several objects of a storage in flight at once, as the carry of a vault
//! ([`crate::carry`]) and the read of every log ([`crate::Engine::read_every_log`])
//! take them (internal/pq-plan.md §11, row 234; internal/cloud-recovery.md
//! 14.3, «Несколько объектов разом», «Память»). One at a time, a request of
//! vstore over HTTPS was about a second of waiting with the network idle: an
//! object read and written took about 2 s, a vault of 2.4 GB over an hour.
//!
//! What is in flight is bounded twice: by [`IN_FLIGHT`] objects and by
//! [`IN_FLIGHT_BYTES`] of their size in the storage ([`Flow`]). The size of
//! an object is known once it is read, so one not read yet counts as the
//! largest of the last objects read (the largest an object may be before
//! any): small objects, which wait on requests, go eight at a time; large
//! ones, which fill the network, one or two; and on a link of 2 Mbit/s or
//! more the bytes in flight cross it within the time of one request. The
//! bound by bytes holds while no object is larger than that guess; the bound
//! by count always does: eight objects of at most 64 MiB.

use crate::large_files::MAX_CHUNK_SIZE;
use crate::storage::Storage;
use crate::Result;
use futures_util::stream::{FuturesOrdered, StreamExt};
use std::collections::VecDeque;

/// The most objects in flight at once.
pub(crate) const IN_FLIGHT: usize = 8;

/// The most bytes in flight, by the size of each object in the storage; one
/// object goes whatever its size. Two chunks of 8 MiB with their envelopes
/// fit: 16 MiB cross a link of 2 Mbit/s within the time of one request of
/// the app (90 s), in whichever direction they go.
pub(crate) const IN_FLIGHT_BYTES: u64 = (16 << 20) + (64 << 10);

/// What the objects in flight hold, by their size in the storage.
#[derive(Debug, Default)]
pub(crate) struct Flow {
    /// The bytes counted for the objects in flight.
    held: u64,
    /// The sizes of the last objects read, at most [`IN_FLIGHT`], the
    /// newest last.
    recent: VecDeque<u64>,
}

impl Flow {
    /// What an object not read yet counts as: the largest of the last
    /// objects read; before any, the largest an object of a vault may be
    /// (a chunk of a large file; vstore takes none larger).
    pub(crate) fn guess(&self) -> u64 {
        self.recent.iter().copied().max().unwrap_or(MAX_CHUNK_SIZE)
    }

    /// Whether one more object may start while `in_flight` are going.
    pub(crate) fn room(&self, in_flight: usize) -> bool {
        in_flight == 0
            || (in_flight < IN_FLIGHT && self.held.saturating_add(self.guess()) <= IN_FLIGHT_BYTES)
    }

    /// An object starts, to be read: what it is counted as until it is.
    pub(crate) fn start(&mut self) -> u64 {
        self.hold(self.guess())
    }

    /// An object goes on, `size` bytes of it held: what it is counted as.
    pub(crate) fn hold(&mut self, size: u64) -> u64 {
        self.held = self.held.saturating_add(size);
        size
    }

    /// An object came back: what it was counted as is no longer held.
    pub(crate) fn end(&mut self, counted: u64) {
        self.held = self.held.saturating_sub(counted);
    }

    /// An object of `size` bytes was read.
    pub(crate) fn read(&mut self, size: u64) {
        if self.recent.len() == IN_FLIGHT {
            self.recent.pop_front();
        }
        self.recent.push_back(size);
    }
}

/// Reads the `keys` of `storage` several at once ([`Flow`]) and hands each,
/// with its item, to `each` in the order of `keys`, as soon as it and every
/// key before it are read; `None` is a key that is not there. The first
/// error, of the storage or of `each`, ends it: nothing after it is handed
/// on, and what is in flight is dropped (a read changes nothing).
pub(crate) async fn read_in_order<T: Send>(
    storage: &dyn Storage,
    keys: Vec<(String, T)>,
    mut each: impl FnMut(String, T, Option<Vec<u8>>) -> Result<()>,
) -> Result<()> {
    let mut keys = keys.into_iter();
    let mut flow = Flow::default();
    let mut flight = FuturesOrdered::new();
    loop {
        while flow.room(flight.len()) {
            let Some((key, item)) = keys.next() else {
                break;
            };
            let counted = flow.start();
            flight.push_back(async move {
                let got = storage.get(&key).await;
                (key, item, counted, got)
            });
        }
        let Some((key, item, counted, got)) = flight.next().await else {
            return Ok(());
        };
        flow.end(counted);
        let got = got?;
        if let Some(bytes) = &got {
            flow.read(bytes.len() as u64);
        }
        each(key, item, got)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn the_first_object_goes_alone_then_small_ones_go_eight_at_a_time() {
        let mut flow = Flow::default();
        assert!(flow.room(0));
        let first = flow.start();
        assert_eq!(first, MAX_CHUNK_SIZE);
        assert!(
            !flow.room(1),
            "an object of unknown size may be the largest"
        );
        flow.end(first);
        flow.read(MIB);
        let mut going = Vec::new();
        while flow.room(going.len()) {
            going.push(flow.start());
        }
        assert_eq!(going.len(), IN_FLIGHT);
    }

    #[test]
    fn large_objects_go_two_or_one_at_a_time_and_the_guess_forgets() {
        let mut flow = Flow::default();
        flow.read(8 * MIB + 41);
        let mut going = Vec::new();
        while flow.room(going.len()) {
            going.push(flow.start());
        }
        assert_eq!(going.len(), 2, "two chunks of 8 MiB with their envelopes");
        flow.read(40 * MIB);
        assert!(!flow.room(1));
        for counted in going {
            flow.end(counted);
        }
        assert!(flow.room(0), "one object goes whatever its size");
        // The large one leaves the guess after as many small ones as may
        // be in flight.
        for _ in 0..IN_FLIGHT {
            flow.read(MIB);
        }
        assert_eq!(flow.guess(), MIB);
    }
}
