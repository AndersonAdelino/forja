//! Bounded capture of an agent's stdout and stderr into the event journal.
//!
//! Pipes (no PTY) are read by the runtime; `Journal` writes each batch is written through the SQLite
//! thread's bounded queue, so a slow disk fills the pipe and slows the agent instead of
//! growing daemon memory. Past the per-run budget output is drained and counted, not stored.

use std::sync::atomic::{AtomicU64, Ordering};

use forja_core::{OUTPUT_EVENT, OUTPUT_TRUNCATED_EVENT, StoreHandle};
use tokio::runtime::Handle;

/// Read size, and therefore the usual upper bound of one event's text.
pub(crate) const MAX_EVENT_BYTES: usize = 4096;
pub(crate) const MAX_RUN_OUTPUT_BYTES: u64 = 1024 * 1024;
const MAX_RUN_OUTPUT_EVENTS: u64 = 2000;
const BATCH_EVENTS: usize = 16;

/// Shared by the stdout and stderr readers of one run.
#[derive(Default)]
struct Budget {
    bytes: AtomicU64,
    events: AtomicU64,
}

impl Budget {
    fn admit(&self, length: usize) -> bool {
        let length = length as u64;
        if self.events.fetch_add(1, Ordering::Relaxed) >= MAX_RUN_OUTPUT_EVENTS {
            return false;
        }
        self.bytes.fetch_add(length, Ordering::Relaxed) + length <= MAX_RUN_OUTPUT_BYTES
    }
}

/// Journals a run's `Message` events: one consumer for both streams, so the budget is shared.
/// Blocking: call it from a thread, not from the async runtime.
pub(crate) struct Journal {
    run_id: u64,
    store: StoreHandle,
    runtime: Handle,
    budget: Budget,
    batch: Vec<(String, String)>,
    /// Dropped bytes per stream: [stdout, stderr].
    dropped: [u64; 2],
    storing: bool,
}

impl Journal {
    pub(crate) fn new(run_id: u64, store: StoreHandle, runtime: Handle) -> Self {
        Self {
            run_id,
            store,
            runtime,
            budget: Budget::default(),
            batch: Vec::new(),
            dropped: [0; 2],
            storing: true,
        }
    }

    pub(crate) fn message(&mut self, stream: &'static str, text: String) {
        if self.storing && self.budget.admit(text.len()) {
            let payload = serde_json::json!({
                "run_id": self.run_id,
                "stream": stream,
                "text": text,
            });
            self.batch
                .push((OUTPUT_EVENT.to_owned(), payload.to_string()));
        } else {
            self.dropped[usize::from(stream == "stderr")] += text.len() as u64;
        }
        if self.batch.len() >= BATCH_EVENTS {
            self.flush();
        }
    }

    /// Writes what is batched. Called whenever the event queue runs dry, which keeps the
    /// first-output latency low.
    pub(crate) fn flush(&mut self) {
        if !self.storing || self.batch.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.batch);
        if self
            .runtime
            .block_on(self.store.append_events(batch))
            .is_err()
        {
            self.storing = false;
        }
    }

    /// Flushes and records how much output was not stored.
    pub(crate) fn finish(&mut self) {
        self.flush();
        for (stream, dropped) in ["stdout", "stderr"].into_iter().zip(self.dropped) {
            if dropped > 0 {
                let payload = serde_json::json!({
                    "run_id": self.run_id,
                    "stream": stream,
                    "dropped_bytes": dropped,
                });
                self.batch
                    .push((OUTPUT_TRUNCATED_EVENT.to_owned(), payload.to_string()));
            }
        }
        self.storing = true;
        self.flush();
    }
}

/// Splits `bytes` into storable text and an incomplete UTF-8 tail to prepend to the next read.
/// Invalid bytes become U+FFFD, so one event can exceed `MAX_EVENT_BYTES` by at most 3x.
pub(crate) fn decode(bytes: &[u8]) -> (String, Vec<u8>) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), Vec::new()),
        Err(error) if error.error_len().is_none() => {
            let (valid, tail) = bytes.split_at(error.valid_up_to());
            (String::from_utf8_lossy(valid).into_owned(), tail.to_vec())
        }
        Err(_) => (String::from_utf8_lossy(bytes).into_owned(), Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multibyte_character_split_across_reads_is_kept_whole() {
        let bytes = "aé".as_bytes(); // 61 C3 A9
        let (text, tail) = decode(&bytes[..2]);
        assert_eq!((text.as_str(), tail.as_slice()), ("a", &[0xC3][..]));
        let mut next = tail;
        next.push(bytes[2]);
        assert_eq!(decode(&next), ("é".to_owned(), Vec::new()));
    }

    #[test]
    fn invalid_bytes_are_replaced_not_dropped() {
        let (text, tail) = decode(b"a\xFFb");
        assert_eq!(text, "a\u{FFFD}b");
        assert!(tail.is_empty());
    }

    #[test]
    fn the_budget_stops_admitting_at_the_byte_and_event_limits() {
        let bytes = Budget::default();
        assert!(bytes.admit(MAX_RUN_OUTPUT_BYTES as usize));
        assert!(!bytes.admit(1));

        let events = Budget::default();
        for _ in 0..MAX_RUN_OUTPUT_EVENTS {
            assert!(events.admit(1));
        }
        assert!(!events.admit(1));
    }
}
