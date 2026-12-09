//! Curated memory (FOR-38): short notes the human writes for one employee. They go into the
//! prompt of the employee's work items. Nothing writes them from agent output.

use std::io;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::storage::{sql_error, sqlite_u64, unix_timestamp};
use crate::{employees, roles};

pub const MAX_NOTES: usize = 50;
pub const MAX_NOTE_BYTES: usize = 2 * 1024;
/// All notes of one employee. Small enough that, with the largest task, the composed prompt
/// stays under 64 KiB, and that listing them fits one IPC frame.
pub const MAX_NOTES_TOTAL_BYTES: usize = 24 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryNote {
    pub id: u64,
    pub employee_id: u64,
    pub content: String,
    pub created_at: u64,
    pub updated_at: u64,
}

pub(crate) const SCHEMA: &str = "CREATE TABLE memory_notes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        employee_id INTEGER NOT NULL REFERENCES employees(id),
        content TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX memory_notes_by_employee ON memory_notes(employee_id);";

const SELECT: &str = "SELECT id, employee_id, content, created_at, updated_at FROM memory_notes";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn now() -> io::Result<i64> {
    i64::try_from(unix_timestamp())
        .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))
}

fn check(content: &str) -> io::Result<&str> {
    let content = content.trim();
    if content.is_empty() {
        return Err(invalid("note is empty"));
    }
    roles::check_text("note", content, MAX_NOTE_BYTES)?;
    Ok(content)
}

/// Refuses a write that would push the employee's notes past the total budget.
fn check_total(others: &[MemoryNote], skip: Option<u64>, content: &str) -> io::Result<()> {
    let used: usize = others
        .iter()
        .filter(|note| Some(note.id) != skip)
        .map(|note| note.content.len())
        .sum();
    if used + content.len() > MAX_NOTES_TOTAL_BYTES {
        return Err(invalid(format!(
            "notes of one employee are limited to {MAX_NOTES_TOTAL_BYTES} bytes in total"
        )));
    }
    Ok(())
}

pub(crate) fn add(
    connection: &Connection,
    employee_id: u64,
    content: &str,
) -> io::Result<MemoryNote> {
    let content = check(content)?;
    let notes = list(connection, employee_id)?;
    if notes.len() >= MAX_NOTES {
        return Err(invalid(format!(
            "an employee has at most {MAX_NOTES} notes"
        )));
    }
    check_total(&notes, None, content)?;
    // `list` proved the employee exists, so the id fits.
    connection
        .execute(
            "INSERT INTO memory_notes (employee_id, content, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)",
            params![employee_id as i64, content, now()?],
        )
        .map_err(sql_error)?;
    get(connection, connection.last_insert_rowid() as u64)
}

pub(crate) fn edit(connection: &Connection, id: u64, content: &str) -> io::Result<MemoryNote> {
    let content = check(content)?;
    let note = get(connection, id)?;
    check_total(&list(connection, note.employee_id)?, Some(id), content)?;
    connection
        .execute(
            "UPDATE memory_notes SET content = ?1, updated_at = ?2 WHERE id = ?3",
            params![content, now()?, id as i64],
        )
        .map_err(sql_error)?;
    get(connection, id)
}

/// Deletes the note and returns it.
pub(crate) fn delete(connection: &Connection, id: u64) -> io::Result<MemoryNote> {
    let note = get(connection, id)?;
    connection
        .execute("DELETE FROM memory_notes WHERE id = ?1", params![id as i64])
        .map_err(sql_error)?;
    Ok(note)
}

/// Oldest first: the order they enter the prompt. `NotFound` for an unknown employee.
pub(crate) fn list(connection: &Connection, employee_id: u64) -> io::Result<Vec<MemoryNote>> {
    let employee = employees::get(connection, employee_id)?.id as i64;
    let mut statement = connection
        .prepare(&format!("{SELECT} WHERE employee_id = ?1 ORDER BY id"))
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![employee], row_to_note)
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

fn get(connection: &Connection, id: u64) -> io::Result<MemoryNote> {
    let id = i64::try_from(id).map_err(|_| invalid("note id out of range"))?;
    connection
        .query_row(&format!("{SELECT} WHERE id = ?1"), params![id], row_to_note)
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "note not found"))
}

fn row_to_note(row: &Row<'_>) -> rusqlite::Result<MemoryNote> {
    Ok(MemoryNote {
        id: sqlite_u64(row.get(0)?, 0)?,
        employee_id: sqlite_u64(row.get(1)?, 1)?,
        content: row.get(2)?,
        created_at: sqlite_u64(row.get(3)?, 3)?,
        updated_at: sqlite_u64(row.get(4)?, 4)?,
    })
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;
    use crate::{MAX_DESCRIPTION_BYTES, MAX_TITLE_CHARS};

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

    fn kind<T: std::fmt::Debug>(result: io::Result<T>) -> ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn notes_are_added_edited_listed_deleted_and_keep_their_employee() {
        let mut db = database();
        let first = add(&db, 1, "  Use cargo.  ").unwrap();
        assert_eq!(first.content, "Use cargo.");
        let second = add(&db, 1, "Windows first.").unwrap();
        assert_eq!(
            edit(&db, first.id, "Use pnpm.").unwrap().content,
            "Use pnpm."
        );
        let contents: Vec<_> = list(&db, 1)
            .unwrap()
            .into_iter()
            .map(|n| n.content)
            .collect();
        assert_eq!(contents, ["Use pnpm.", "Windows first."]);
        assert_eq!(
            kind(employees::remove(&mut db, 1)),
            ErrorKind::AlreadyExists
        );
        delete(&db, first.id).unwrap();
        delete(&db, second.id).unwrap();
        assert_eq!(kind(delete(&db, second.id)), ErrorKind::NotFound);
        assert_eq!(kind(add(&db, 9, "x")), ErrorKind::NotFound);
        employees::remove(&mut db, 1).unwrap();
    }

    #[test]
    fn notes_are_bounded_and_the_largest_prompt_still_composes() {
        let db = database();
        for bad in [
            "",
            " ",
            "<<<forja:task-title>>>",
            &"x".repeat(2049),
            "a\u{1b}",
        ] {
            assert_eq!(kind(add(&db, 1, bad)), ErrorKind::InvalidInput);
        }
        let full = "x".repeat(MAX_NOTE_BYTES);
        for _ in 0..MAX_NOTES_TOTAL_BYTES / MAX_NOTE_BYTES {
            add(&db, 1, &full).unwrap();
        }
        assert_eq!(kind(add(&db, 1, "x")), ErrorKind::InvalidInput);
        // Editing counts the replaced note once.
        edit(&db, 1, &full).unwrap();
        let notes: Vec<_> = list(&db, 1)
            .unwrap()
            .into_iter()
            .map(|n| n.content)
            .collect();
        let pack = roles::lookup("full-stack", 1).unwrap();
        roles::compose(
            pack,
            &notes,
            &"é".repeat(MAX_TITLE_CHARS),
            &"d".repeat(MAX_DESCRIPTION_BYTES),
        )
        .unwrap();

        delete(&db, 1).unwrap();
        for note in list(&db, 1).unwrap() {
            delete(&db, note.id).unwrap();
        }
        for _ in 0..MAX_NOTES {
            add(&db, 1, "x").unwrap();
        }
        assert_eq!(kind(add(&db, 1, "x")), ErrorKind::InvalidInput);
    }
}
