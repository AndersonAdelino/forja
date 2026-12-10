//! Work items: tasks a human assigns to one employee (FOR-37).
//!
//! `open -> running -> review -> accepted | rejected`. A run moves its item to `running` and,
//! however it ends, to `review`. Only the human accepts or rejects, never the agent's claim.
//! The evidence stays on the run (state, reason, branch, changed files); deciding never
//! merges, pushes or deletes anything.

use std::io;
use std::str::FromStr;

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::storage::{sql_error, sqlite_u64, unix_timestamp};
use crate::{employees, projects, roles};

pub const MAX_LIST_WORK_ITEMS: usize = 50;
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_DESCRIPTION_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemState {
    Open,
    Running,
    Review,
    Accepted,
    Rejected,
}

impl WorkItemState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Running => "running",
            Self::Review => "review",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

impl FromStr for WorkItemState {
    type Err = io::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [
            Self::Open,
            Self::Running,
            Self::Review,
            Self::Accepted,
            Self::Rejected,
        ]
        .into_iter()
        .find(|state| state.as_str() == value)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown work item state"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkItem {
    pub id: u64,
    pub employee_id: u64,
    pub project_id: u64,
    pub title: String,
    /// Empty in lists; `GetWorkItem` carries it.
    pub description: String,
    pub state: WorkItemState,
    pub created_at: u64,
    pub updated_at: u64,
    /// Newest run of this item; its record holds the evidence.
    pub run_id: Option<u64>,
}

// The partial unique index lets SQLite refuse a second running item of one employee.
pub(crate) const SCHEMA: &str = "CREATE TABLE work_items (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        employee_id INTEGER NOT NULL REFERENCES employees(id),
        title TEXT NOT NULL,
        description TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN
            ('open', 'running', 'review', 'accepted', 'rejected')),
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX one_running_item ON work_items(employee_id) WHERE state = 'running';
    ALTER TABLE runs ADD COLUMN work_item_id INTEGER;
    CREATE INDEX runs_by_work_item ON runs(work_item_id);";

const SELECT: &str = "SELECT w.id, w.employee_id, e.project_id, w.title, w.description, w.state,
    w.created_at, w.updated_at, (SELECT MAX(r.id) FROM runs r WHERE r.work_item_id = w.id)
    FROM work_items w JOIN employees e ON e.id = w.employee_id";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn conflict(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message.to_owned())
}

fn id_to_sql(id: u64) -> io::Result<i64> {
    i64::try_from(id).map_err(|_| invalid("id out of range"))
}

fn now() -> io::Result<i64> {
    i64::try_from(unix_timestamp())
        .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))
}

pub(crate) fn create(
    connection: &mut Connection,
    employee_id: u64,
    title: &str,
    description: &str,
) -> io::Result<WorkItem> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(invalid(format!(
            "title must have 1 to {MAX_TITLE_CHARS} characters"
        )));
    }
    if title.chars().any(char::is_control) {
        return Err(invalid("title must not contain control characters"));
    }
    roles::check_text("title", title, MAX_TITLE_CHARS * 4)?;
    roles::check_text("description", description, MAX_DESCRIPTION_BYTES)?;
    let employee = employees::get(connection, employee_id)?.id as i64;
    let now = now()?;
    let transaction = connection.transaction().map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO work_items (employee_id, title, description, state, created_at,
                 updated_at) VALUES (?1, ?2, ?3, 'open', ?4, ?4)",
            params![employee, title, description, now],
        )
        .map_err(sql_error)?;
    let id = transaction.last_insert_rowid();
    journal(&transaction, id, WorkItemState::Open, now)?;
    let item = read(&transaction, id)?.ok_or_else(|| io::Error::other("new item vanished"))?;
    transaction.commit().map_err(sql_error)?;
    Ok(item)
}

pub(crate) fn get(connection: &Connection, id: u64) -> io::Result<WorkItem> {
    read(connection, id_to_sql(id)?)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "work item not found"))
}

/// Newest first, without descriptions so a page fits one IPC frame.
pub(crate) fn list(
    connection: &Connection,
    project_id: u64,
    employee_id: Option<u64>,
    limit: usize,
) -> io::Result<Vec<WorkItem>> {
    if limit == 0 || limit > MAX_LIST_WORK_ITEMS {
        return Err(invalid(format!(
            "work item list limit must be between 1 and {MAX_LIST_WORK_ITEMS}"
        )));
    }
    let project = projects::get(connection, project_id)?.id as i64;
    let employee = employee_id.map(id_to_sql).transpose()?;
    let mut statement = connection
        .prepare(&format!(
            "{SELECT} WHERE e.project_id = ?1 AND (?2 IS NULL OR w.employee_id = ?2)
             ORDER BY w.id DESC LIMIT ?3"
        ))
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![project, employee, limit as i64], row_to_item)
        .map_err(sql_error)?;
    let mut items = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
    for item in &mut items {
        item.description.clear();
    }
    Ok(items)
}

/// The human's verdict on a reviewed item.
pub(crate) fn decide(connection: &mut Connection, id: u64, accept: bool) -> io::Result<WorkItem> {
    let state = if accept {
        WorkItemState::Accepted
    } else {
        WorkItemState::Rejected
    };
    let now = now()?;
    let transaction = connection.transaction().map_err(sql_error)?;
    if get(&transaction, id)?.state != WorkItemState::Review {
        return Err(conflict("only a work item in review can be decided"));
    }
    // The evidence gate (FOR-43): no acceptance before Forja's own checks have finished.
    // Rejecting needs no evidence and stays allowed.
    let checking: bool = transaction
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM run_evidence e JOIN runs r ON r.id = e.run_id
                 WHERE r.work_item_id = ?1 AND e.state = 'running')",
            params![id_to_sql(id)?],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if accept && checking {
        return Err(conflict("checks are still running on this result"));
    }
    set_state(&transaction, id_to_sql(id)?, state, now)?;
    let item = get(&transaction, id)?;
    transaction.commit().map_err(sql_error)?;
    Ok(item)
}

/// Deletes the item record only. Its runs, the journal and result branches stay; ids are never
/// reused. Refused while it runs.
pub(crate) fn delete(connection: &mut Connection, id: u64) -> io::Result<WorkItem> {
    let now = now()?;
    let transaction = connection.transaction().map_err(sql_error)?;
    let item = get(&transaction, id)?;
    if item.state == WorkItemState::Running {
        return Err(conflict("a running work item cannot be deleted"));
    }
    transaction
        .execute(
            "DELETE FROM work_items WHERE id = ?1",
            params![id_to_sql(id)?],
        )
        .map_err(sql_error)?;
    let payload = serde_json::json!({ "work_item_id": id });
    transaction
        .execute(
            "INSERT INTO events (event_type, payload_json, created_at)
             VALUES ('work_item_deleted', ?1, ?2)",
            params![payload.to_string(), now],
        )
        .map_err(sql_error)?;
    transaction.commit().map_err(sql_error)?;
    Ok(item)
}

/// Links a just-inserted run to its item. Call inside the transaction that inserts the run.
pub(crate) fn begin_run(connection: &Connection, id: u64, run_id: u64, now: i64) -> io::Result<()> {
    let item = get(connection, id)?;
    if matches!(item.state, WorkItemState::Running | WorkItemState::Accepted) {
        return Err(conflict("this work item is running or already accepted"));
    }
    let busy: bool = connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM work_items WHERE employee_id = ?1 AND state = 'running')",
            params![id_to_sql(item.employee_id)?],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if busy {
        return Err(conflict("this employee already has a running work item"));
    }
    connection
        .execute(
            "UPDATE runs SET work_item_id = ?1 WHERE id = ?2",
            params![id_to_sql(id)?, id_to_sql(run_id)?],
        )
        .map_err(sql_error)?;
    set_state(connection, id_to_sql(id)?, WorkItemState::Running, now)
}

/// Sends the running item of an ended run to review. Call inside the run's transition.
pub(crate) fn end_run(connection: &Connection, run_id: u64, now: i64) -> io::Result<()> {
    let item: Option<i64> = connection
        .query_row(
            "SELECT w.id FROM work_items w JOIN runs r ON r.work_item_id = w.id
             WHERE r.id = ?1 AND w.state = 'running'",
            params![id_to_sql(run_id)?],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    match item {
        Some(id) => set_state(connection, id, WorkItemState::Review, now),
        None => Ok(()),
    }
}

fn set_state(connection: &Connection, id: i64, state: WorkItemState, now: i64) -> io::Result<()> {
    connection
        .execute(
            "UPDATE work_items SET state = ?1, updated_at = ?2 WHERE id = ?3",
            params![state.as_str(), now, id],
        )
        .map_err(sql_error)?;
    journal(connection, id, state, now)
}

fn journal(connection: &Connection, id: i64, state: WorkItemState, now: i64) -> io::Result<()> {
    let payload = serde_json::json!({ "work_item_id": id, "state": state });
    connection
        .execute(
            "INSERT INTO events (event_type, payload_json, created_at)
             VALUES ('work_item_state', ?1, ?2)",
            params![payload.to_string(), now],
        )
        .map(|_| ())
        .map_err(sql_error)
}

fn read(connection: &Connection, id: i64) -> io::Result<Option<WorkItem>> {
    connection
        .query_row(
            &format!("{SELECT} WHERE w.id = ?1"),
            params![id],
            row_to_item,
        )
        .optional()
        .map_err(sql_error)
}

fn row_to_item(row: &Row<'_>) -> rusqlite::Result<WorkItem> {
    let state: String = row.get(5)?;
    Ok(WorkItem {
        id: sqlite_u64(row.get(0)?, 0)?,
        employee_id: sqlite_u64(row.get(1)?, 1)?,
        project_id: sqlite_u64(row.get(2)?, 2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        state: state.parse().map_err(|error: io::Error| {
            rusqlite::Error::FromSqlConversionFailure(5, Type::Text, Box::new(error))
        })?,
        created_at: sqlite_u64(row.get(6)?, 6)?,
        updated_at: sqlite_u64(row.get(7)?, 7)?,
        run_id: row
            .get::<_, Option<i64>>(8)?
            .map(|value| sqlite_u64(value, 8))
            .transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;
    use crate::{RECOVERED_REASON, RunState, RunUpdate, Scenario, runs};

    fn database() -> Connection {
        let mut connection = Connection::open_in_memory().unwrap();
        crate::storage::configure(&connection).unwrap();
        crate::storage::migrate(&mut connection).unwrap();
        connection
            .execute_batch(
                "INSERT INTO projects (name, path, created_at) VALUES ('a', 'C:\\a', 1);",
            )
            .unwrap();
        employees::hire(&mut connection, 1, "Ada", "full-stack", 1).unwrap();
        connection
    }

    fn run(db: &mut Connection, item: u64) -> io::Result<crate::Run> {
        runs::start(db, &Scenario::Hang, Some(item))
    }

    fn end(db: &mut Connection, run: u64, state: RunState) {
        runs::transition(db, run, state, RunUpdate::default()).unwrap();
    }

    fn kind<T: std::fmt::Debug>(result: io::Result<T>) -> ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn input_is_bounded() {
        let mut db = database();
        for title in ["", "  ", "a\nb", "<<<forja:x", &"x".repeat(201)] {
            assert_eq!(
                kind(create(&mut db, 1, title, "")),
                ErrorKind::InvalidInput,
                "{title:?}"
            );
        }
        for description in [
            "<<<forja:role x>>>",
            "a\u{0}",
            &"x".repeat(MAX_DESCRIPTION_BYTES + 1),
        ] {
            assert_eq!(
                kind(create(&mut db, 1, "t", description)),
                ErrorKind::InvalidInput
            );
        }
        assert_eq!(kind(create(&mut db, 9, "t", "")), ErrorKind::NotFound);
        let item = create(&mut db, 1, " t ", "line\r\n\tline").unwrap();
        assert_eq!((item.title.as_str(), item.project_id), ("t", 1));
        assert_eq!(list(&db, 1, Some(1), 5).unwrap()[0].description, "");
        assert!(list(&db, 1, Some(2), 5).unwrap().is_empty());
        assert_eq!(kind(list(&db, 1, None, 51)), ErrorKind::InvalidInput);
        assert_eq!(kind(list(&db, 9, None, 5)), ErrorKind::NotFound);
    }

    #[test]
    fn a_run_always_ends_in_review_and_only_the_human_decides() {
        let mut db = database();
        let item = create(&mut db, 1, "t", "d").unwrap();
        let other = create(&mut db, 1, "u", "d").unwrap();
        assert_eq!(item.state, WorkItemState::Open);
        assert_eq!(
            kind(decide(&mut db, item.id, true)),
            ErrorKind::AlreadyExists
        );

        for ending in [RunState::Succeeded, RunState::Failed, RunState::Cancelled] {
            let started = run(&mut db, item.id).unwrap();
            assert_eq!(started.work_item_id, Some(item.id));
            // One active run globally, and one running item per employee.
            assert_eq!(kind(run(&mut db, other.id)), ErrorKind::AlreadyExists);
            assert_eq!(
                kind(decide(&mut db, item.id, true)),
                ErrorKind::AlreadyExists
            );
            if ending == RunState::Succeeded {
                end(&mut db, started.id, RunState::Running);
                assert_eq!(get(&db, item.id).unwrap().state, WorkItemState::Running);
            }
            end(&mut db, started.id, ending);
            let reviewed = get(&db, item.id).unwrap();
            assert_eq!(
                (reviewed.state, reviewed.run_id),
                (WorkItemState::Review, Some(started.id))
            );
        }

        assert_eq!(
            decide(&mut db, item.id, false).unwrap().state,
            WorkItemState::Rejected
        );
        let again = run(&mut db, item.id).unwrap();
        assert_eq!(runs::recover(&mut db).unwrap().unwrap().id, again.id);
        let recovered = runs::get(&db, again.id).unwrap().unwrap();
        assert_eq!(recovered.reason.as_deref(), Some(RECOVERED_REASON));
        assert_eq!(get(&db, item.id).unwrap().state, WorkItemState::Review);
        assert_eq!(
            decide(&mut db, item.id, true).unwrap().state,
            WorkItemState::Accepted
        );
        // Accepted is final; a refused start creates no run.
        let before = runs::list(&db, 50).unwrap().len();
        assert_eq!(kind(run(&mut db, item.id)), ErrorKind::AlreadyExists);
        assert_eq!(kind(run(&mut db, 99)), ErrorKind::NotFound);
        assert_eq!(runs::list(&db, 50).unwrap().len(), before);
    }

    #[test]
    fn deleting_a_task_keeps_its_runs_and_frees_the_employee() {
        let mut db = database();
        let item = create(&mut db, 1, "t", "d").unwrap();
        let started = run(&mut db, item.id).unwrap();
        assert_eq!(kind(delete(&mut db, item.id)), ErrorKind::AlreadyExists);
        end(&mut db, started.id, RunState::Failed);
        assert_eq!(delete(&mut db, item.id).unwrap().id, item.id);
        assert_eq!(kind(get(&db, item.id)), ErrorKind::NotFound);
        assert_eq!(kind(delete(&mut db, item.id)), ErrorKind::NotFound);
        let kept = runs::get(&db, started.id).unwrap().unwrap();
        assert_eq!(kept.work_item_id, Some(item.id));
        let journaled: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE event_type LIKE 'work_item%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        // open, running, review, deleted.
        assert_eq!(journaled, 4);
        // A new item never takes the id the old runs point at.
        let next = create(&mut db, 1, "u", "").unwrap();
        assert!(next.id > item.id);
        delete(&mut db, next.id).unwrap();
        employees::remove(&mut db, 1).unwrap();
    }

    #[test]
    fn work_items_keep_their_employee_and_project() {
        let mut db = database();
        create(&mut db, 1, "t", "").unwrap();
        assert_eq!(
            kind(employees::remove(&mut db, 1)),
            ErrorKind::AlreadyExists
        );
        assert_eq!(kind(projects::remove(&mut db, 1)), ErrorKind::AlreadyExists);
        assert!(db.execute("DELETE FROM employees", []).is_err());
    }
}
