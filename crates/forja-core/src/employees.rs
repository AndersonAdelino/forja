//! Employees: persistent identities of one project, each bound to a built-in role version.
//!
//! An employee is not a process, session or model; only this record exists.

use std::io;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::storage::{sql_error, sqlite_u64, unix_timestamp};
use crate::{projects, roles};

pub const MAX_LIST_EMPLOYEES: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Employee {
    pub id: u64,
    pub project_id: u64,
    pub name: String,
    pub role_id: String,
    pub role_version: u32,
    pub created_at: u64,
}

// No ON DELETE action: a project with employees cannot be deleted. NOCASE folds ASCII only,
// so `hire` also compares the full Unicode lowercase.
pub(crate) const SCHEMA: &str = "CREATE TABLE employees (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id INTEGER NOT NULL REFERENCES projects(id),
        name TEXT NOT NULL COLLATE NOCASE,
        role_id TEXT NOT NULL,
        role_version INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (project_id, name)
    );";

const SELECT: &str =
    "SELECT id, project_id, name, role_id, role_version, created_at FROM employees";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub(crate) fn hire(
    connection: &mut Connection,
    project_id: u64,
    name: &str,
    role_id: &str,
    role_version: u32,
) -> io::Result<Employee> {
    let name = projects::validate_name("employee", name)?;
    if roles::lookup(role_id, role_version).is_none() {
        return Err(invalid("unknown role or role version"));
    }
    let project_id = projects::get(connection, project_id)?.id as i64;
    // The single SQLite writer makes check-then-insert safe.
    let lower = name.to_lowercase();
    let mut statement = connection
        .prepare("SELECT name FROM employees WHERE project_id = ?1")
        .map_err(sql_error)?;
    let names = statement
        .query_map(params![project_id], |row| row.get::<_, String>(0))
        .map_err(sql_error)?;
    for existing in names {
        if existing.map_err(sql_error)?.to_lowercase() == lower {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "an employee with this name already exists in the project",
            ));
        }
    }
    let now = i64::try_from(unix_timestamp())
        .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))?;
    connection
        .execute(
            "INSERT INTO employees (project_id, name, role_id, role_version, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project_id, name, role_id, role_version, now],
        )
        .map_err(sql_error)?;
    let id = connection.last_insert_rowid();
    read(connection, id)?.ok_or_else(|| io::Error::other("new employee vanished"))
}

/// Newest first.
pub(crate) fn list(
    connection: &Connection,
    project_id: u64,
    limit: usize,
) -> io::Result<Vec<Employee>> {
    if limit == 0 || limit > MAX_LIST_EMPLOYEES {
        return Err(invalid(format!(
            "employee list limit must be between 1 and {MAX_LIST_EMPLOYEES}"
        )));
    }
    let project_id = projects::get(connection, project_id)?.id as i64;
    let mut statement = connection
        .prepare(&format!(
            "{SELECT} WHERE project_id = ?1 ORDER BY id DESC LIMIT ?2"
        ))
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![project_id, limit as i64], row_to_employee)
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

/// `NotFound` for an unknown id.
pub(crate) fn get(connection: &Connection, id: u64) -> io::Result<Employee> {
    let id = i64::try_from(id).map_err(|_| invalid("employee id out of range"))?;
    read(connection, id)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "employee not found"))
}

/// Deletes the record and returns it. Refused while it has work items or memory notes: neither
/// is ever dropped as a side effect.
pub(crate) fn remove(connection: &mut Connection, id: u64) -> io::Result<Employee> {
    let employee = get(connection, id)?;
    let id = employee.id as i64;
    let assigned: bool = connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM work_items WHERE employee_id = ?1)",
            params![id],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if assigned {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "employee has work items and cannot be removed",
        ));
    }
    let remembers: bool = connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM memory_notes WHERE employee_id = ?1)",
            params![id],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if remembers {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "employee has memory notes; delete them first",
        ));
    }
    connection
        .execute("DELETE FROM employees WHERE id = ?1", params![id])
        .map_err(sql_error)?;
    Ok(employee)
}

fn read(connection: &Connection, id: i64) -> io::Result<Option<Employee>> {
    connection
        .query_row(
            &format!("{SELECT} WHERE id = ?1"),
            params![id],
            row_to_employee,
        )
        .optional()
        .map_err(sql_error)
}

fn row_to_employee(row: &Row<'_>) -> rusqlite::Result<Employee> {
    Ok(Employee {
        id: sqlite_u64(row.get(0)?, 0)?,
        project_id: sqlite_u64(row.get(1)?, 1)?,
        name: row.get(2)?,
        role_id: row.get(3)?,
        role_version: row.get(4)?,
        created_at: sqlite_u64(row.get(5)?, 5)?,
    })
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    fn database() -> Connection {
        let mut connection = Connection::open_in_memory().unwrap();
        crate::storage::configure(&connection).unwrap();
        crate::storage::migrate(&mut connection).unwrap();
        connection
            .execute_batch(
                "INSERT INTO projects (name, path, created_at)
                     VALUES ('a', 'C:\\a', 1), ('b', 'C:\\b', 1);",
            )
            .unwrap();
        connection
    }

    fn add(db: &mut Connection, project: u64, name: &str) -> io::Result<Employee> {
        hire(db, project, name, "full-stack", 1)
    }

    #[test]
    fn names_are_validated_and_unique_per_project_ignoring_case() {
        let mut db = database();
        let jose = add(&mut db, 1, "  José  ").unwrap();
        assert_eq!(jose.name, "José");
        for taken in ["José", "JOSÉ", "josé "] {
            let error = add(&mut db, 1, taken).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{taken}");
        }
        add(&mut db, 2, "José").unwrap();
        for bad in ["", "  ", "a\nb", &"x".repeat(101)] {
            let error = add(&mut db, 1, bad).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput, "{bad:?}");
        }
        for (role, version) in [("qa", 1), ("full-stack", 2)] {
            let error = hire(&mut db, 1, "Ada", role, version).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
        }
        assert_eq!(
            add(&mut db, 9, "Ada").unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert_eq!(list(&db, 1, 10).unwrap(), [jose]);
    }

    #[test]
    fn a_project_with_employees_is_kept_until_they_are_removed() {
        let mut db = database();
        let ada = add(&mut db, 1, "Ada").unwrap();
        let bob = add(&mut db, 1, "Bob").unwrap();
        assert_eq!(list(&db, 1, 10).unwrap(), [bob.clone(), ada.clone()]);
        assert_eq!(
            projects::remove(&mut db, 1).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        // The foreign key backs the check up.
        assert!(db.execute("DELETE FROM projects WHERE id = 1", []).is_err());

        assert_eq!(remove(&mut db, ada.id).unwrap(), ada);
        assert_eq!(
            remove(&mut db, ada.id).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        remove(&mut db, bob.id).unwrap();
        projects::remove(&mut db, 1).unwrap();
        assert_eq!(list(&db, 1, 10).unwrap_err().kind(), ErrorKind::NotFound);
        assert_eq!(list(&db, 2, 0).unwrap_err().kind(), ErrorKind::InvalidInput);
    }
}
