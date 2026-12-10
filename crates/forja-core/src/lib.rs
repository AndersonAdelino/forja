//! Shared foundation for the Genesis daemon and desktop application.

mod checks;
mod employees;
mod memory;
pub mod paths;
mod projects;
pub mod roles;
mod runs;
mod storage;
mod work_items;

pub use checks::{
    CheckResult, CheckSpec, CheckStatus, DiffFile, DiffStatus, EVIDENCE_EVENT, Evidence,
    EvidenceState, INTERRUPTED_REASON, MAX_CHECK_ARGS, MAX_CHECK_ARGS_BYTES, MAX_CHECK_NAME_CHARS,
    MAX_CHECK_OUTPUT_BYTES, MAX_CHECK_PROGRAM_BYTES, MAX_CHECKS, ResultDiff, secret_scan_spec,
    validate_checks,
};
pub use employees::{Employee, MAX_LIST_EMPLOYEES};
pub use memory::{MAX_NOTE_BYTES, MAX_NOTES, MAX_NOTES_TOTAL_BYTES, MemoryNote};
pub use projects::{MAX_LIST_PROJECTS, MAX_PROJECT_NAME_CHARS, Project};
pub use runs::{
    COMPACTED_EVENT, Compaction, ERROR_EVENT, EVENTS_TRUNCATED_EVENT, MAX_LIST_RUNS, OUTPUT_EVENT,
    OUTPUT_TRUNCATED_EVENT, PERMISSION_EVENT, RECOVERED_REASON, Run, RunResult, RunState,
    RunUpdate, Runtime, Scenario, TOOL_CALL_EVENT,
};
pub use storage::{DaemonStatus, Event, StatusRecord, Store, StoreHandle};
pub use work_items::{
    MAX_DESCRIPTION_BYTES, MAX_LIST_WORK_ITEMS, MAX_TITLE_CHARS, WorkItem, WorkItemState,
};

use std::path::{Path, PathBuf};
use std::{env, io};

/// Product version shared by the daemon and desktop application.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Filesystem locations owned by the current Forja user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    /// Resolves the per-user data directory without creating it.
    pub fn discover() -> io::Result<Self> {
        if let Some(root) = env::var_os("FORJA_DATA_DIR").filter(|value| !value.is_empty()) {
            return Ok(Self::at(root));
        }

        let local_app_data = env::var_os("LOCALAPPDATA").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "LOCALAPPDATA is not defined; set FORJA_DATA_DIR explicitly",
            )
        })?;
        Ok(Self::at(
            PathBuf::from(local_app_data).join("com.zenithon.forja"),
        ))
    }

    /// Uses an explicit data directory, primarily for embedding and tests.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { root: path.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn log_path(&self) -> PathBuf {
        self.root.join("forjad.log")
    }

    pub fn token_path(&self) -> PathBuf {
        self.root.join("ipc-token")
    }

    pub fn database_path(&self) -> PathBuf {
        self.root.join("forja.db")
    }

    pub fn ensure_root(&self) -> io::Result<()> {
        std::fs::create_dir_all(&self.root)
    }

    /// A stable, non-secret suffix for per-user Windows kernel objects.
    pub fn instance_key(&self) -> String {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in self.root.to_string_lossy().to_lowercase().bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }
}

/// Keeps log records single-line and bounded without persisting control characters.
pub fn sanitize_log_message(message: &str) -> String {
    const MAX_CHARS: usize = 512;

    message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(MAX_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{AppPaths, VERSION, sanitize_log_message};

    #[test]
    fn version_tracks_the_workspace_package() {
        assert_eq!(VERSION, "0.0.6");
    }

    #[test]
    fn explicit_paths_are_deterministic() {
        let paths = AppPaths::at(r"C:\Users\Example\AppData\Local\Forja");
        assert_eq!(
            paths.log_path(),
            PathBuf::from(r"C:\Users\Example\AppData\Local\Forja\forjad.log")
        );
        assert_eq!(paths.instance_key(), paths.instance_key());
        assert_eq!(paths.instance_key().len(), 16);
    }

    #[test]
    fn log_messages_are_bounded_and_single_line() {
        let input = format!("first\nsecond\u{0000}{}", "x".repeat(600));
        let sanitized = sanitize_log_message(&input);
        assert!(sanitized.starts_with("first second"));
        assert!(!sanitized.chars().any(char::is_control));
        assert_eq!(sanitized.chars().count(), 512);
    }
}
