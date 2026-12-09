//! Run records: typed scenarios, a validated state machine and its SQLite persistence.
//!
//! The daemon, not the UI, owns these transitions. Every change is written to the `runs`
//! table and to the event journal in the same transaction.

use std::io;
use std::str::FromStr;

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::storage::{row_to_event, sql_error, sqlite_u64, unix_timestamp};
use crate::{Event, sanitize_log_message, work_items};

pub const MAX_LIST_RUNS: usize = 50;
pub const RECOVERED_REASON: &str = "daemon exited before recording the outcome; not retried";
/// Journal event carrying one chunk of agent output.
pub const OUTPUT_EVENT: &str = "run_output";
/// Journal event recording how many bytes of a stream were drained but not stored.
pub const OUTPUT_TRUNCATED_EVENT: &str = "run_output_truncated";
/// Normalized agent events. Agent messages stay `run_output`; the rest is below.
pub const TOOL_CALL_EVENT: &str = "run_tool_call";
pub const ERROR_EVENT: &str = "run_error";
/// A tool call that needed a permission decision, and how it was decided.
pub const PERMISSION_EVENT: &str = "run_permission";
/// How many structured events were dropped after the per-run budget.
pub const EVENTS_TRUNCATED_EVENT: &str = "run_events_truncated";
const MAX_STREAM_LINES: u64 = 100_000;
const MAX_FLOOD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SILENT_MS: u64 = 60_000;
const MAX_TREE_DEPTH: u64 = 8;

/// A closed set of fake-agent behaviours. The protocol never carries a program path or
/// free-form arguments, so a client cannot turn this into arbitrary command execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "name", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scenario {
    Stream {
        lines: u64,
    },
    Flood {
        bytes: u64,
    },
    Silent {
        ms: u64,
    },
    Tree {
        depth: u64,
    },
    Crash {
        code: u8,
    },
    Hang,
    /// Writes a marker file into its current directory and prints that directory.
    Touch,
}

impl Scenario {
    pub fn validate(&self) -> io::Result<()> {
        let (name, value, max) = match *self {
            Self::Stream { lines } => ("stream lines", lines, MAX_STREAM_LINES),
            Self::Flood { bytes } => ("flood bytes", bytes, MAX_FLOOD_BYTES),
            Self::Silent { ms } => ("silent ms", ms, MAX_SILENT_MS),
            Self::Tree { depth } => ("tree depth", depth, MAX_TREE_DEPTH),
            Self::Crash { .. } | Self::Hang | Self::Touch => return Ok(()),
        };
        if value > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name} must be at most {max}"),
            ));
        }
        Ok(())
    }

    /// Command-line arguments understood by the `fake-agent` binary.
    pub fn args(&self) -> Vec<String> {
        match *self {
            Self::Stream { lines } => vec!["stream".into(), lines.to_string()],
            Self::Flood { bytes } => vec!["flood".into(), bytes.to_string()],
            Self::Silent { ms } => vec!["silent".into(), ms.to_string()],
            Self::Tree { depth } => vec!["tree".into(), depth.to_string()],
            Self::Crash { code } => vec!["crash".into(), code.to_string()],
            Self::Hang => vec!["hang".into()],
            Self::Touch => vec!["touch".into()],
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Starting,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Starting,
                Self::Running | Self::Failed | Self::Cancelled
            ) | (
                Self::Running,
                Self::Succeeded | Self::Failed | Self::Cancelled
            )
        )
    }
}

impl FromStr for RunState {
    type Err = io::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value {
            "starting" => Self::Starting,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown run state in SQLite",
                ));
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    pub id: u64,
    pub state: RunState,
    pub scenario: Scenario,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    /// Project the run was started for; `None` for a run in the daemon's own directory.
    #[serde(default)]
    pub project_id: Option<u64>,
    /// Branch created for the run's isolated worktree.
    #[serde(default)]
    pub branch: Option<String>,
    /// Absolute path of the run's isolated worktree.
    #[serde(default)]
    pub worktree_path: Option<String>,
    /// Commit the worktree was created from.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// What happened to the worktree's changes; `None` until the run's worktree is settled.
    #[serde(default)]
    pub result: Option<RunResult>,
    /// Work item this run was started for.
    #[serde(default)]
    pub work_item_id: Option<u64>,
}

/// Outcome of preserving a run's work.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RunResult {
    /// The run's branch holds the work. `files` is bounded; `total_files` is not.
    Kept {
        files: Vec<String>,
        total_files: u64,
    },
    /// Nothing changed: worktree and branch were removed.
    NoChanges,
    /// The work could not be committed: worktree and branch were left untouched.
    Preserved { error: String },
    /// The user discarded the kept branch.
    Discarded,
}

/// Facts recorded together with a state transition.
#[derive(Debug, Clone, Default)]
pub struct RunUpdate {
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
}

// The partial unique index lets SQLite itself refuse a second active run (zero duplicates).
pub(crate) const SCHEMA: &str = "CREATE TABLE runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        state TEXT NOT NULL CHECK (state IN
            ('starting', 'running', 'succeeded', 'failed', 'cancelled')),
        scenario_json TEXT NOT NULL,
        pid INTEGER,
        exit_code INTEGER,
        reason TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX one_active_run ON runs((1)) WHERE state IN ('starting', 'running');";

/// With a `work_item` the item moves to `running` in the same transaction.
pub(crate) fn start(
    connection: &mut Connection,
    scenario: &Scenario,
    work_item: Option<u64>,
) -> io::Result<Run> {
    scenario.validate()?;
    let now = to_sql(unix_timestamp())?;
    let scenario_json = serde_json::to_string(scenario).map_err(io::Error::other)?;
    let transaction = connection.transaction().map_err(sql_error)?;
    match transaction.execute(
        "INSERT INTO runs (state, scenario_json, created_at, updated_at)
         VALUES ('starting', ?1, ?2, ?2)",
        params![scenario_json, now],
    ) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a run is already active",
            ));
        }
        Err(error) => return Err(sql_error(error)),
    }
    let id = u64::try_from(transaction.last_insert_rowid())
        .map_err(|_| io::Error::other("SQLite returned a negative run id"))?;
    journal(&transaction, id, RunState::Starting, now)?;
    if let Some(work_item) = work_item {
        work_items::begin_run(&transaction, work_item, id, now)?;
    }
    let run = read(&transaction, id)?.ok_or_else(|| io::Error::other("new run vanished"))?;
    transaction.commit().map_err(sql_error)?;
    Ok(run)
}

/// Records the isolated worktree a run uses, before the agent is spawned.
pub(crate) fn set_worktree(
    connection: &Connection,
    id: u64,
    project_id: u64,
    branch: &str,
    worktree_path: &str,
    base_commit: &str,
) -> io::Result<()> {
    let changed = connection
        .execute(
            "UPDATE runs SET project_id = ?1, branch = ?2, worktree_path = ?3, base_commit = ?4
                 WHERE id = ?5",
            params![
                to_sql(project_id)?,
                branch,
                worktree_path,
                base_commit,
                to_sql(id)?
            ],
        )
        .map_err(sql_error)?;
    if changed == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "run not found"));
    }
    Ok(())
}

pub(crate) fn set_result(connection: &Connection, id: u64, result: &RunResult) -> io::Result<()> {
    let json = serde_json::to_string(result).map_err(io::Error::other)?;
    let changed = connection
        .execute(
            "UPDATE runs SET result_json = ?1 WHERE id = ?2",
            params![json, to_sql(id)?],
        )
        .map_err(sql_error)?;
    if changed == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "run not found"));
    }
    Ok(())
}

pub(crate) fn transition(
    connection: &mut Connection,
    id: u64,
    next: RunState,
    update: RunUpdate,
) -> io::Result<Run> {
    let now = to_sql(unix_timestamp())?;
    let transaction = connection.transaction().map_err(sql_error)?;
    let current = read(&transaction, id)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "run not found"))?;
    if !current.state.can_transition_to(next) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "run {id} cannot go from {} to {}",
                current.state.as_str(),
                next.as_str()
            ),
        ));
    }
    let reason = update.reason.map(|reason| sanitize_log_message(&reason));
    transaction
        .execute(
            "UPDATE runs SET state = ?1, pid = COALESCE(?2, pid), exit_code = ?3,
                 reason = ?4, updated_at = ?5 WHERE id = ?6",
            params![
                next.as_str(),
                update.pid,
                update.exit_code,
                reason,
                now,
                to_sql(id)?
            ],
        )
        .map_err(sql_error)?;
    journal(&transaction, id, next, now)?;
    if !next.is_active() {
        work_items::end_run(&transaction, id, now)?;
    }
    let run = read(&transaction, id)?.ok_or_else(|| io::Error::other("run vanished"))?;
    transaction.commit().map_err(sql_error)?;
    Ok(run)
}

/// Closes the run a previous daemon left active. Call only at startup, as the single instance.
///
/// Nothing is relaunched: the agent may already have had effects. No process is killed by pid
/// either, since pids are reused; the kill-on-close job ended the tree when the daemon died.
pub(crate) fn recover(connection: &mut Connection) -> io::Result<Option<Run>> {
    let orphan: Option<i64> = connection
        .query_row(
            "SELECT id FROM runs WHERE state IN ('starting', 'running')",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(id) = orphan else { return Ok(None) };
    let id = u64::try_from(id).map_err(|_| io::Error::other("negative run id in SQLite"))?;
    let update = RunUpdate {
        reason: Some(RECOVERED_REASON.to_owned()),
        ..RunUpdate::default()
    };
    transition(connection, id, RunState::Failed, update).map(Some)
}

pub(crate) fn get(connection: &Connection, id: u64) -> io::Result<Option<Run>> {
    read(connection, id)
}

/// Newest first.
pub(crate) fn list(connection: &Connection, limit: usize) -> io::Result<Vec<Run>> {
    if limit == 0 || limit > MAX_LIST_RUNS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("run list limit must be between 1 and {MAX_LIST_RUNS}"),
        ));
    }
    let mut statement = connection
        .prepare(&format!("{SELECT} ORDER BY id DESC LIMIT ?1"))
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![limit as i64], row_to_run)
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

// ponytail: scans the journal after the cursor; add a run_id column and index if it grows large.
pub(crate) fn output(
    connection: &Connection,
    id: u64,
    after: u64,
    limit: usize,
) -> io::Result<Vec<Event>> {
    let mut statement = connection
        .prepare(
            "SELECT seq, event_type, payload_json, created_at FROM events
             WHERE seq > ?1 AND event_type IN (?2, ?3, ?6, ?7, ?8, ?9)
                 AND json_extract(payload_json, '$.run_id') = ?4
             ORDER BY seq LIMIT ?5",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![
                to_sql(after)?,
                OUTPUT_EVENT,
                OUTPUT_TRUNCATED_EVENT,
                to_sql(id)?,
                limit as i64,
                TOOL_CALL_EVENT,
                ERROR_EVENT,
                EVENTS_TRUNCATED_EVENT,
                PERMISSION_EVENT
            ],
            row_to_event,
        )
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

const SELECT: &str = "SELECT id, state, scenario_json, pid, exit_code, reason, created_at,
    updated_at, project_id, branch, worktree_path, base_commit, result_json,
    work_item_id FROM runs";

fn read(connection: &Connection, id: u64) -> io::Result<Option<Run>> {
    connection
        .query_row(
            &format!("{SELECT} WHERE id = ?1"),
            params![to_sql(id)?],
            row_to_run,
        )
        .optional()
        .map_err(sql_error)
}

fn row_to_run(row: &Row<'_>) -> rusqlite::Result<Run> {
    let conversion = |column, error: Box<dyn std::error::Error + Send + Sync>| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
    };
    let state: String = row.get(1)?;
    let scenario_json: String = row.get(2)?;
    let pid: Option<i64> = row.get(3)?;
    Ok(Run {
        id: sqlite_u64(row.get(0)?, 0)?,
        state: RunState::from_str(&state).map_err(|error| conversion(1, Box::new(error)))?,
        scenario: serde_json::from_str(&scenario_json)
            .map_err(|error| conversion(2, Box::new(error)))?,
        pid: pid
            .map(u32::try_from)
            .transpose()
            .map_err(|error| conversion(3, Box::new(error)))?,
        exit_code: row.get(4)?,
        reason: row.get(5)?,
        created_at: sqlite_u64(row.get(6)?, 6)?,
        updated_at: sqlite_u64(row.get(7)?, 7)?,
        project_id: row
            .get::<_, Option<i64>>(8)?
            .map(|value| sqlite_u64(value, 8))
            .transpose()?,
        branch: row.get(9)?,
        worktree_path: row.get(10)?,
        base_commit: row.get(11)?,
        result: row
            .get::<_, Option<String>>(12)?
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|error| conversion(12, Box::new(error)))?,
        work_item_id: row
            .get::<_, Option<i64>>(13)?
            .map(|value| sqlite_u64(value, 13))
            .transpose()?,
    })
}

fn journal(connection: &Connection, id: u64, state: RunState, now: i64) -> io::Result<()> {
    let payload = serde_json::json!({ "run_id": id, "state": state });
    connection
        .execute(
            "INSERT INTO events (event_type, payload_json, created_at) VALUES ('run_state', ?1, ?2)",
            params![payload.to_string(), now],
        )
        .map(|_| ())
        .map_err(sql_error)
}

fn to_sql(value: u64) -> io::Result<i64> {
    i64::try_from(value).map_err(|_| io::Error::other("value exceeds SQLite INTEGER"))
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use rusqlite::Connection;

    use super::*;
    use crate::storage::{configure, migrate};

    const ALL: [RunState; 5] = [
        RunState::Starting,
        RunState::Running,
        RunState::Succeeded,
        RunState::Failed,
        RunState::Cancelled,
    ];

    fn database() -> Connection {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        migrate(&mut connection).unwrap();
        connection
    }

    fn silent() -> Scenario {
        Scenario::Silent { ms: 1 }
    }

    #[test]
    fn only_forward_transitions_are_allowed_and_terminal_states_are_final() {
        let allowed = [
            (RunState::Starting, RunState::Running),
            (RunState::Starting, RunState::Failed),
            (RunState::Starting, RunState::Cancelled),
            (RunState::Running, RunState::Succeeded),
            (RunState::Running, RunState::Failed),
            (RunState::Running, RunState::Cancelled),
        ];
        for from in ALL {
            for to in ALL {
                assert_eq!(
                    from.can_transition_to(to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
        assert!(RunState::Running.is_active() && !RunState::Failed.is_active());
    }

    #[test]
    fn scenarios_are_validated_and_map_to_agent_arguments() {
        assert_eq!(Scenario::Stream { lines: 3 }.args(), ["stream", "3"]);
        assert_eq!(Scenario::Hang.args(), ["hang"]);
        for bad in [
            Scenario::Stream {
                lines: MAX_STREAM_LINES + 1,
            },
            Scenario::Flood { bytes: u64::MAX },
            Scenario::Silent {
                ms: MAX_SILENT_MS + 1,
            },
            Scenario::Tree {
                depth: MAX_TREE_DEPTH + 1,
            },
        ] {
            assert_eq!(bad.validate().unwrap_err().kind(), ErrorKind::InvalidInput);
        }
        assert!(Scenario::Crash { code: 255 }.validate().is_ok());
    }

    #[test]
    fn run_output_lists_messages_tool_calls_and_errors_of_one_run_in_order() {
        let connection = database();
        let add = |kind: &str, payload: &str| {
            connection
                .execute(
                    "INSERT INTO events (event_type, payload_json, created_at) VALUES (?1, ?2, 1)",
                    params![kind, payload],
                )
                .unwrap();
        };
        add(
            OUTPUT_EVENT,
            r#"{"run_id":1,"stream":"stdout","text":"hi"}"#,
        );
        add(
            TOOL_CALL_EVENT,
            r#"{"run_id":1,"title":"Write","status":"pending","input":"{}"}"#,
        );
        add(
            OUTPUT_EVENT,
            r#"{"run_id":2,"stream":"stdout","text":"other run"}"#,
        );
        add("run_state", r#"{"run_id":1,"state":"running"}"#);
        add(ERROR_EVENT, r#"{"run_id":1,"message":"boom"}"#);
        add(
            EVENTS_TRUNCATED_EVENT,
            r#"{"run_id":1,"dropped_events":3,"dropped_bytes":9}"#,
        );
        let kinds = |after, limit| {
            output(&connection, 1, after, limit)
                .unwrap()
                .into_iter()
                .map(|event| (event.seq, event.event_type))
                .collect::<Vec<_>>()
        };
        let all = kinds(0, 10);
        assert_eq!(
            all.iter()
                .map(|(_, kind)| kind.as_str())
                .collect::<Vec<_>>(),
            [
                OUTPUT_EVENT,
                TOOL_CALL_EVENT,
                ERROR_EVENT,
                EVENTS_TRUNCATED_EVENT
            ]
        );
        // Paging by cursor continues exactly where it stopped.
        assert_eq!(kinds(all[1].0, 10), all[2..]);
        assert_eq!(kinds(0, 2), all[..2]);
    }

    #[test]
    fn run_output_includes_permission_events_of_that_run_only() {
        let mut connection = Connection::open_in_memory().unwrap();
        migrate(&mut connection).unwrap();
        for (run, kind) in [(1, PERMISSION_EVENT), (2, PERMISSION_EVENT)] {
            connection
                .execute(
                    "INSERT INTO events (event_type, payload_json, created_at) VALUES (?1, ?2, 1)",
                    params![kind, format!(r#"{{"run_id":{run},"decision":"pending"}}"#)],
                )
                .unwrap();
        }
        assert_eq!(output(&connection, 1, 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn a_second_active_run_is_refused_until_the_first_finishes() {
        let mut connection = database();
        let first = start(&mut connection, &silent(), None).unwrap();
        assert_eq!(first.state, RunState::Starting);
        assert_eq!(
            start(&mut connection, &silent(), None).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );

        let update = RunUpdate {
            pid: Some(42),
            ..RunUpdate::default()
        };
        let running = transition(&mut connection, first.id, RunState::Running, update).unwrap();
        assert_eq!(running.pid, Some(42));
        assert_eq!(
            start(&mut connection, &silent(), None).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );

        let update = RunUpdate {
            exit_code: Some(0),
            ..RunUpdate::default()
        };
        let done = transition(&mut connection, first.id, RunState::Succeeded, update).unwrap();
        assert_eq!((done.pid, done.exit_code), (Some(42), Some(0)));
        assert_eq!(
            start(&mut connection, &silent(), None).unwrap().id,
            first.id + 1
        );
    }

    #[test]
    fn invalid_and_unknown_transitions_change_nothing() {
        let mut connection = database();
        let run = start(&mut connection, &silent(), None).unwrap();
        transition(
            &mut connection,
            run.id,
            RunState::Failed,
            RunUpdate::default(),
        )
        .unwrap();
        let error = transition(
            &mut connection,
            run.id,
            RunState::Running,
            RunUpdate::default(),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            get(&connection, run.id).unwrap().unwrap().state,
            RunState::Failed
        );
        assert_eq!(
            transition(
                &mut connection,
                999,
                RunState::Running,
                RunUpdate::default()
            )
            .unwrap_err()
            .kind(),
            ErrorKind::NotFound
        );
        assert!(get(&connection, 999).unwrap().is_none());
    }

    #[test]
    fn every_transition_is_journaled_atomically() {
        let mut connection = database();
        let run = start(&mut connection, &silent(), None).unwrap();
        transition(
            &mut connection,
            run.id,
            RunState::Running,
            RunUpdate::default(),
        )
        .unwrap();
        let journaled: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM events WHERE event_type = 'run_state'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(journaled, 2);

        connection
            .execute_batch(
                "CREATE TRIGGER reject_events BEFORE INSERT ON events
                 BEGIN SELECT RAISE(ABORT, 'forced journal failure'); END;",
            )
            .unwrap();
        assert!(
            transition(
                &mut connection,
                run.id,
                RunState::Succeeded,
                RunUpdate::default()
            )
            .is_err()
        );
        assert_eq!(
            get(&connection, run.id).unwrap().unwrap().state,
            RunState::Running
        );
    }

    #[test]
    fn recovery_closes_an_orphan_once_and_frees_the_slot() {
        let mut connection = database();
        assert!(recover(&mut connection).unwrap().is_none());
        for running in [false, true] {
            let run = start(&mut connection, &silent(), None).unwrap();
            if running {
                let update = RunUpdate::default();
                transition(&mut connection, run.id, RunState::Running, update).unwrap();
            }
            let recovered = recover(&mut connection).unwrap().unwrap();
            assert_eq!((recovered.id, recovered.state), (run.id, RunState::Failed));
            assert_eq!(recovered.reason.as_deref(), Some(RECOVERED_REASON));
            assert!(recover(&mut connection).unwrap().is_none());
        }
    }

    #[test]
    fn list_is_newest_first_and_bounded() {
        let mut connection = database();
        for _ in 0..3 {
            let run = start(&mut connection, &silent(), None).unwrap();
            transition(
                &mut connection,
                run.id,
                RunState::Failed,
                RunUpdate::default(),
            )
            .unwrap();
        }
        let ids: Vec<_> = list(&connection, 2)
            .unwrap()
            .iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(ids, [3, 2]);
        assert!(list(&connection, 0).is_err());
        assert!(list(&connection, MAX_LIST_RUNS + 1).is_err());
    }
}
