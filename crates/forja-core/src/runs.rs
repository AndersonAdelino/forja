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
/// Retention removed this run's output and tool calls; says how many events and bytes.
pub const COMPACTED_EVENT: &str = "run_output_compacted";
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

/// What executed a run. Recorded with the run, never inferred from other fields.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    /// The fake agent, driven by a [`Scenario`]. Default for records from before schema v11.
    #[default]
    Fake,
    /// An OpenCode agent over ACP. Has no scenario.
    #[serde(rename = "opencode")]
    OpenCode,
}

impl Runtime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fake => "fake",
            Self::OpenCode => "opencode",
        }
    }
}

impl FromStr for Runtime {
    type Err = io::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "fake" => Ok(Self::Fake),
            "opencode" => Ok(Self::OpenCode),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown run runtime in SQLite",
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    pub id: u64,
    pub state: RunState,
    /// The fake agent's scenario; `None` for agent runs (runtime "opencode").
    #[serde(default)]
    pub scenario: Option<Scenario>,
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
    /// Absent in records from before schema v11, which were all fake runs on the wire.
    #[serde(default)]
    pub runtime: Runtime,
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

/// Schema v11: the runtime is recorded. Runs from before are backfilled from the only marks
/// an agent run left: a work item, or the zero-length silent scenario the desktop sent as a
/// placeholder. Their placeholder scenario becomes JSON `null`, as new agent runs store it.
pub(crate) const SCHEMA_V11: &str = "ALTER TABLE runs ADD COLUMN runtime TEXT NOT NULL
        DEFAULT 'fake' CHECK (runtime IN ('fake', 'opencode'));
    UPDATE runs SET runtime = 'opencode', scenario_json = 'null'
        WHERE work_item_id IS NOT NULL
           OR (json_valid(scenario_json)
               AND json_extract(scenario_json, '$.name') = 'silent'
               AND json_extract(scenario_json, '$.ms') = 0);";

/// A fake run has a `scenario`; `None` starts an agent run (runtime "opencode"). With a
/// `work_item` the item moves to `running` in the same transaction.
pub(crate) fn start(
    connection: &mut Connection,
    scenario: Option<&Scenario>,
    work_item: Option<u64>,
) -> io::Result<Run> {
    let runtime = match scenario {
        Some(scenario) => {
            scenario.validate()?;
            Runtime::Fake
        }
        None => Runtime::OpenCode,
    };
    let now = to_sql(unix_timestamp())?;
    // An agent run stores JSON `null`: the column predates agents and stays NOT NULL.
    let scenario_json = serde_json::to_string(&scenario).map_err(io::Error::other)?;
    let transaction = connection.transaction().map_err(sql_error)?;
    match transaction.execute(
        "INSERT INTO runs (state, scenario_json, created_at, updated_at, runtime)
         VALUES ('starting', ?1, ?2, ?2, ?3)",
        params![scenario_json, now, runtime.as_str()],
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

/// The run an event belongs to. Queries must use this exact expression to hit the index.
/// `json_valid` first: one malformed payload must not fail every write to the journal.
pub(crate) const RUN_ID: &str =
    "(CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.run_id') END)";

/// Schema v9: run events by run, in sequence order.
pub(crate) fn events_index() -> String {
    format!("CREATE INDEX events_by_run ON events({RUN_ID}, seq);")
}

pub(crate) fn output(
    connection: &Connection,
    id: u64,
    after: u64,
    limit: usize,
) -> io::Result<Vec<Event>> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT seq, event_type, payload_json, created_at FROM events
             WHERE {RUN_ID} = ?4 AND seq > ?1 AND event_type IN (?2, ?3, ?6, ?7, ?8, ?9, ?10)
             ORDER BY seq LIMIT ?5"
        ))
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
                PERMISSION_EVENT,
                COMPACTED_EVENT
            ],
            row_to_event,
        )
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

/// What one compaction removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Compaction {
    pub runs: u64,
    pub events: u64,
    pub bytes: u64,
}

/// Finished runs whose transcript may go: not active, and not part of a work item that is
/// running or waiting for review. A deleted work item counts as none. Oldest first.
const COMPACTABLE: &str = "SELECT id, updated_at FROM runs
    WHERE state NOT IN ('starting', 'running')
      AND (work_item_id IS NULL OR work_item_id NOT IN
          (SELECT id FROM work_items WHERE state IN ('running', 'review')))
    ORDER BY id";

/// Deletes the output and tool-call events of compactable runs last updated before `cutoff`
/// (unix seconds), and then of the oldest ones while the journal holds more than `max_bytes`
/// of payload. Errors, permission decisions, state changes and the run records stay; each
/// compacted run gets one [`COMPACTED_EVENT`] saying how much went. Sequence numbers are never
/// reused (AUTOINCREMENT), so replay by cursor stays correct across the gaps.
// ponytail: visits every finished run and sums the whole journal per call; fine at startup and
// once per run end, revisit if the runs table reaches the hundreds of thousands.
pub(crate) fn compact(
    connection: &mut Connection,
    cutoff: u64,
    max_bytes: u64,
) -> io::Result<Compaction> {
    let now = to_sql(unix_timestamp())?;
    let clamp = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    let (cutoff, max_bytes) = (clamp(cutoff), clamp(max_bytes));
    let transaction = connection.transaction().map_err(sql_error)?;
    let candidates = {
        let mut statement = transaction.prepare(COMPACTABLE).map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(sql_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?
    };
    let mut total: i64 = transaction
        .query_row(
            "SELECT COALESCE(SUM(length(payload_json)), 0) FROM events",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let kinds = format!(
        "event_type IN ('{OUTPUT_EVENT}', '{OUTPUT_TRUNCATED_EVENT}', '{TOOL_CALL_EVENT}')"
    );
    let mut done = Compaction::default();
    for (id, updated_at) in candidates {
        if updated_at >= cutoff && total <= max_bytes {
            continue;
        }
        let (events, bytes): (i64, i64) = transaction
            .query_row(
                &format!(
                    "SELECT COUNT(*), COALESCE(SUM(length(payload_json)), 0) FROM events
                     WHERE {RUN_ID} = ?1 AND {kinds}"
                ),
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        if events == 0 {
            continue;
        }
        transaction
            .execute(
                &format!("DELETE FROM events WHERE {RUN_ID} = ?1 AND {kinds}"),
                params![id],
            )
            .map_err(sql_error)?;
        let note =
            serde_json::json!({ "run_id": id, "dropped_events": events, "dropped_bytes": bytes });
        transaction
            .execute(
                "INSERT INTO events (event_type, payload_json, created_at) VALUES (?1, ?2, ?3)",
                params![COMPACTED_EVENT, note.to_string(), now],
            )
            .map_err(sql_error)?;
        total -= bytes;
        done.runs += 1;
        done.events += events.unsigned_abs();
        done.bytes += bytes.unsigned_abs();
    }
    transaction.commit().map_err(sql_error)?;
    Ok(done)
}

/// Kept results the human may clean up: finished runs whose work item was accepted or
/// rejected, or that never had one. A run whose work item was deleted is not included: nobody
/// reviewed it. Oldest first.
const CLEANABLE: &str = "state NOT IN ('starting', 'running')
    AND json_extract(result_json, '$.status') = 'kept'
    AND (work_item_id IS NULL OR work_item_id IN
        (SELECT id FROM work_items WHERE state IN ('accepted', 'rejected')))";

pub(crate) fn cleanable(connection: &Connection, limit: usize) -> io::Result<Vec<Run>> {
    if limit == 0 || limit > MAX_LIST_RUNS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("run list limit must be between 1 and {MAX_LIST_RUNS}"),
        ));
    }
    let mut statement = connection
        .prepare(&format!("{SELECT} WHERE {CLEANABLE} ORDER BY id LIMIT ?1"))
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![limit as i64], row_to_run)
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

pub(crate) fn is_cleanable(connection: &Connection, id: u64) -> io::Result<bool> {
    connection
        .query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM runs WHERE id = ?1 AND {CLEANABLE})"),
            params![to_sql(id)?],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

const SELECT: &str = "SELECT id, state, scenario_json, pid, exit_code, reason, created_at,
    updated_at, project_id, branch, worktree_path, base_commit, result_json,
    work_item_id, runtime FROM runs";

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
    let runtime: String = row.get(14)?;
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
        runtime: Runtime::from_str(&runtime).map_err(|error| conversion(14, Box::new(error)))?,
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
        let first = start(&mut connection, Some(&silent()), None).unwrap();
        assert_eq!(first.state, RunState::Starting);
        assert_eq!(
            start(&mut connection, Some(&silent()), None)
                .unwrap_err()
                .kind(),
            ErrorKind::AlreadyExists
        );

        let update = RunUpdate {
            pid: Some(42),
            ..RunUpdate::default()
        };
        let running = transition(&mut connection, first.id, RunState::Running, update).unwrap();
        assert_eq!(running.pid, Some(42));
        assert_eq!(
            start(&mut connection, Some(&silent()), None)
                .unwrap_err()
                .kind(),
            ErrorKind::AlreadyExists
        );

        let update = RunUpdate {
            exit_code: Some(0),
            ..RunUpdate::default()
        };
        let done = transition(&mut connection, first.id, RunState::Succeeded, update).unwrap();
        assert_eq!((done.pid, done.exit_code), (Some(42), Some(0)));
        assert_eq!(
            start(&mut connection, Some(&silent()), None).unwrap().id,
            first.id + 1
        );
    }

    #[test]
    fn invalid_and_unknown_transitions_change_nothing() {
        let mut connection = database();
        let run = start(&mut connection, Some(&silent()), None).unwrap();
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
    fn each_run_records_its_runtime_and_agent_runs_have_no_scenario() {
        let mut connection = database();
        let fake = start(&mut connection, Some(&silent()), None).unwrap();
        assert_eq!(
            (fake.runtime, fake.scenario),
            (Runtime::Fake, Some(silent()))
        );
        transition(
            &mut connection,
            fake.id,
            RunState::Failed,
            RunUpdate::default(),
        )
        .unwrap();
        let agent = start(&mut connection, None, None).unwrap();
        assert_eq!((agent.runtime, agent.scenario), (Runtime::OpenCode, None));
        let json = serde_json::to_string(&agent).unwrap();
        assert!(json.contains(r#""runtime":"opencode""#), "{json}");
        assert_eq!(serde_json::from_str::<Run>(&json).unwrap(), agent);
    }

    #[test]
    fn every_transition_is_journaled_atomically() {
        let mut connection = database();
        let run = start(&mut connection, Some(&silent()), None).unwrap();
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
            let run = start(&mut connection, Some(&silent()), None).unwrap();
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
            let run = start(&mut connection, Some(&silent()), None).unwrap();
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

    #[test]
    fn only_reviewed_or_task_less_kept_results_are_cleanable() {
        let connection = database();
        connection
            .execute_batch(
                "INSERT INTO projects (name, path, created_at) VALUES ('p', 'C:\\p', 1);
                 INSERT INTO employees (project_id, name, role_id, role_version, created_at)
                     VALUES (1, 'Ada', 'full-stack', 1, 1);
                 INSERT INTO work_items (employee_id, title, description, state, created_at,
                         updated_at)
                     VALUES (1, 'a', '', 'review', 1, 1), (1, 'b', '', 'accepted', 1, 1),
                            (1, 'c', '', 'rejected', 1, 1), (1, 'd', '', 'running', 1, 1);",
            )
            .unwrap();
        let kept = r#"{"status":"kept","files":[],"total_files":1}"#;
        // (state, result, work item): no item, review, accepted, rejected, running item,
        // deleted item, active run, nothing kept, discarded.
        let runs = [
            ("succeeded", Some(kept), None),
            ("succeeded", Some(kept), Some(1)),
            ("failed", Some(kept), Some(2)),
            ("cancelled", Some(kept), Some(3)),
            ("succeeded", Some(kept), Some(4)),
            ("succeeded", Some(kept), Some(99)),
            ("running", Some(kept), None),
            ("succeeded", Some(r#"{"status":"no_changes"}"#), None),
            ("succeeded", Some(r#"{"status":"discarded"}"#), None),
            ("failed", None, None),
        ];
        for (state, result, item) in runs {
            connection
                .execute(
                    "INSERT INTO runs (state, scenario_json, created_at, updated_at, result_json,
                         work_item_id) VALUES (?1, '{\"name\":\"hang\"}', 1, 1, ?2, ?3)",
                    params![state, result, item],
                )
                .unwrap();
        }
        let ids: Vec<u64> = cleanable(&connection, 50)
            .unwrap()
            .iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(ids, [1, 3, 4]);
        for id in 1..=11 {
            assert_eq!(is_cleanable(&connection, id).unwrap(), ids.contains(&id));
        }
        assert!(cleanable(&connection, 0).is_err());
    }
}
