//! Bounded capture of an agent's stdout and stderr into the event journal.
//!
//! Pipes (no PTY) are read in blocking threads. Each batch is written through the SQLite
//! thread's bounded queue, so a slow disk fills the pipe and slows the agent instead of
//! growing daemon memory. Past the per-run budget output is drained and counted, not stored.

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use forja_core::{OUTPUT_EVENT, OUTPUT_TRUNCATED_EVENT, StoreHandle};
use tokio::runtime::Handle;

/// Read size, and therefore the usual upper bound of one event's text.
pub(crate) const MAX_EVENT_BYTES: usize = 4096;
pub(crate) const MAX_RUN_OUTPUT_BYTES: u64 = 1024 * 1024;
const MAX_RUN_OUTPUT_EVENTS: u64 = 2000;
const BATCH_EVENTS: usize = 16;

/// Shared by the stdout and stderr readers of one run.
#[derive(Default)]
pub(crate) struct Budget {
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

pub(crate) fn spawn_pump(
    pipe: impl Read + Send + 'static,
    stream: &'static str,
    run_id: u64,
    budget: Arc<Budget>,
    store: StoreHandle,
    runtime: Handle,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(format!("forja-{stream}"))
        .spawn(move || pump(pipe, stream, run_id, &budget, &store, &runtime))
}

fn pump(
    mut pipe: impl Read,
    stream: &str,
    run_id: u64,
    budget: &Budget,
    store: &StoreHandle,
    runtime: &Handle,
) {
    let mut buffer = [0_u8; MAX_EVENT_BYTES];
    let mut carry: Vec<u8> = Vec::new();
    let mut batch: Vec<(String, String)> = Vec::new();
    let mut dropped = 0_u64;
    let mut storing = true;

    let flush = |batch: &mut Vec<(String, String)>, storing: &mut bool| {
        if !*storing || batch.is_empty() {
            return;
        }
        if runtime
            .block_on(store.append_events(std::mem::take(batch)))
            .is_err()
        {
            *storing = false;
        }
    };

    loop {
        let start = carry.len();
        buffer[..start].copy_from_slice(&carry);
        carry.clear();
        let read = match pipe.read(&mut buffer[start..]) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let filled = start + read;
        let (text, tail) = decode(&buffer[..filled]);
        carry = tail;
        if !text.is_empty() {
            if storing && budget.admit(text.len()) {
                let payload = serde_json::json!({
                    "run_id": run_id,
                    "stream": stream,
                    "text": text,
                });
                batch.push((OUTPUT_EVENT.to_owned(), payload.to_string()));
            } else {
                dropped += text.len() as u64;
            }
        }
        // A full read suggests more data is waiting: batch it. A short read means the pipe is
        // drained, so write now and keep the first-output latency low.
        if batch.len() >= BATCH_EVENTS || filled < buffer.len() {
            flush(&mut batch, &mut storing);
        }
    }

    if !carry.is_empty() {
        dropped += carry.len() as u64;
    }
    flush(&mut batch, &mut storing);
    if dropped > 0 {
        let payload = serde_json::json!({
            "run_id": run_id,
            "stream": stream,
            "dropped_bytes": dropped,
        });
        batch.push((OUTPUT_TRUNCATED_EVENT.to_owned(), payload.to_string()));
        storing = true;
        flush(&mut batch, &mut storing);
    }
}

/// Splits `bytes` into storable text and an incomplete UTF-8 tail to prepend to the next read.
/// Invalid bytes become U+FFFD, so one event can exceed `MAX_EVENT_BYTES` by at most 3x.
fn decode(bytes: &[u8]) -> (String, Vec<u8>) {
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
