//! Bounded capture of an agent's stdout and stderr into the event journal.
//!
//! Pipes (no PTY) are read by the runtime; `Journal` writes each batch is written through the SQLite
//! thread's bounded queue, so a slow disk fills the pipe and slows the agent instead of
//! growing daemon memory. Past the per-run budget output is drained and counted, not stored.

use std::sync::atomic::{AtomicU64, Ordering};

use forja_core::{
    ERROR_EVENT, EVENTS_TRUNCATED_EVENT, OUTPUT_EVENT, OUTPUT_TRUNCATED_EVENT, PERMISSION_EVENT,
    StoreHandle, TOOL_CALL_EVENT,
};
use tokio::runtime::Handle;

/// Read size, and therefore the usual upper bound of one event's text.
pub(crate) const MAX_EVENT_BYTES: usize = 4096;
pub(crate) const MAX_RUN_OUTPUT_BYTES: u64 = 1024 * 1024;
const MAX_RUN_OUTPUT_EVENTS: u64 = 2000;
const BATCH_EVENTS: usize = 16;
/// Longest stored tool title, tool data or error message.
const MAX_FIELD_BYTES: usize = 2048;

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
    /// Tool calls and errors: a separate budget, so chatty output cannot starve them.
    structured: Budget,
    /// Structured events and bytes that were not stored.
    structured_dropped: (u64, u64),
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
            structured: Budget::default(),
            structured_dropped: (0, 0),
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

    pub(crate) fn tool_call(&mut self, title: &str, status: &str, input: &str) {
        let payload = serde_json::json!({
            "run_id": self.run_id,
            "title": clean(title),
            "status": clean(status),
            "input": clean(input),
        });
        self.structured(TOOL_CALL_EVENT, payload);
    }

    /// One `run_permission` event: bounded and redacted like every structured event.
    pub(crate) fn permission(&mut self, note: &crate::runtime::PermissionNote) {
        let payload = serde_json::json!({
            "run_id": self.run_id,
            "request_id": clean(&note.request_id),
            "title": clean(&note.title),
            "kind": clean(&note.kind),
            "paths": note.paths.iter().map(|path| clean(path)).collect::<Vec<_>>(),
            "options": note.options.iter().map(|option| serde_json::json!({
                "id": clean(&option.id), "kind": clean(&option.kind)})).collect::<Vec<_>>(),
            "decision": note.decision,
            "source": clean(&note.source),
        });
        self.structured(PERMISSION_EVENT, payload);
    }

    pub(crate) fn error(&mut self, message: &str) {
        let payload = serde_json::json!({"run_id": self.run_id, "message": clean(message)});
        self.structured(ERROR_EVENT, payload);
    }

    fn structured(&mut self, kind: &str, payload: serde_json::Value) {
        let payload = payload.to_string();
        if self.storing && self.structured.admit(payload.len()) {
            self.batch.push((kind.to_owned(), payload));
        } else {
            self.structured_dropped.0 += 1;
            self.structured_dropped.1 += payload.len() as u64;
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
        let (events, bytes) = self.structured_dropped;
        if events > 0 {
            let payload = serde_json::json!({
                "run_id": self.run_id,
                "dropped_events": events,
                "dropped_bytes": bytes,
            });
            self.batch
                .push((EVENTS_TRUNCATED_EVENT.to_owned(), payload.to_string()));
        }
        self.storing = true;
        self.flush();
    }
}

/// Bounds a stored field and masks anything that looks like a credential.
fn clean(text: &str) -> String {
    let mut end = MAX_FIELD_BYTES.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    redact(&text[..end])
}

const SENSITIVE_KEYS: [&str; 10] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "authorization",
    "credential",
    "bearer",
];
const TOKEN_PREFIXES: [&str; 8] = [
    "sk-",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "xox",
    "AKIA",
    "AIza",
];
const MASK: &str = "[redacted]";

/// Masks `key: value` / `key=value` / `"key":"value"` pairs with a sensitive key, `Bearer`
/// credentials and well-known token shapes. Best effort: it cannot know a secret it does not
/// recognize, which is why tool data is also bounded.
// ponytail: pattern based; a secret scanner with entropy checks if real runs leak in practice.
pub(crate) fn redact(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let value_end = |from: usize| {
        bytes[from..]
            .iter()
            .position(|b| b.is_ascii_whitespace() || b"\"',;}&".contains(b))
            .map_or(bytes.len(), |at| from + at)
    };
    let mut masked: Vec<(usize, usize)> = Vec::new();
    for key in SENSITIVE_KEYS {
        let mut from = 0;
        while let Some(at) = lower[from..].find(key) {
            let after = from + at + key.len();
            from = after;
            let separator = bytes[after..]
                .iter()
                .take_while(|b| b" \t\"':=".contains(b))
                .count();
            let pair = bytes[after..after + separator]
                .iter()
                .any(|b| b":=".contains(b));
            if separator > 0 && (pair || key == "bearer") {
                let (start, end) = (after + separator, value_end(after + separator));
                if end > start {
                    masked.push((start, end));
                }
            }
        }
    }
    // Token shapes anywhere: a known prefix at a word start with a long body.
    let is_body = |b: u8| b.is_ascii_alphanumeric() || b"_-.".contains(&b);
    let mut start = 0;
    while start < bytes.len() {
        if is_body(bytes[start]) && (start == 0 || !is_body(bytes[start - 1])) {
            let end = start + bytes[start..].iter().take_while(|b| is_body(**b)).count();
            if end - start >= 20 && TOKEN_PREFIXES.iter().any(|p| text[start..].starts_with(p)) {
                masked.push((start, end));
            }
            start = end;
        } else {
            start += 1;
        }
    }
    masked.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (start, end) in masked {
        // Overlapping ranges merge: the longer one must not be dropped.
        if start < done {
            done = done.max(end);
            continue;
        }
        out.push_str(&text[done..start]);
        out.push_str(MASK);
        done = end;
    }
    out.push_str(&text[done..]);
    out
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
    fn credentials_are_masked_and_ordinary_text_is_not() {
        let text = r#"{"path":"a.txt","api_key":"abc123","Authorization":"Bearer xyz"} password=hunter2 sk-abcdefghijklmnopqrstuv the token usage is fine"#;
        let out = redact(text);
        for secret in ["abc123", "xyz", "hunter2", "sk-abcdef"] {
            assert!(!out.contains(secret), "{out}");
        }
        assert!(
            out.contains("a.txt") && out.contains("token usage is fine"),
            "{out}"
        );
        assert_eq!(redact("héllo wörld"), "héllo wörld");
        // A token shape inside a longer secret value must not leave the rest in clear.
        let out = redact("password=sk-abcdefghijklmnopqrstuvwx+tailofthesecret next");
        assert!(!out.contains("tailofthesecret"), "{out}");
        assert!(out.ends_with(" next"), "{out}");
    }

    #[test]
    fn structured_fields_are_bounded_on_a_char_boundary() {
        assert!(clean(&"é".repeat(MAX_FIELD_BYTES)).len() <= MAX_FIELD_BYTES);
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
