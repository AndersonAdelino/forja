//! Project records: local Git repositories the user registered.
//!
//! Removing a project only deletes its row; files on disk are never touched.

use std::io;
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::storage::{sql_error, sqlite_u64, unix_timestamp};

pub const MAX_LIST_PROJECTS: usize = 100;
pub const MAX_PROJECT_NAME_CHARS: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Project {
    pub id: u64,
    pub name: String,
    /// Absolute canonical path of the repository root.
    pub path: String,
    pub created_at: u64,
}

// NOCASE: Windows paths are case-insensitive, so `C:\Repo` and `c:\repo` are one project.
pub(crate) const SCHEMA: &str = "CREATE TABLE projects (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        path TEXT NOT NULL UNIQUE COLLATE NOCASE,
        created_at INTEGER NOT NULL
    );";

const SELECT: &str = "SELECT id, name, path, created_at FROM projects";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// Canonical absolute path of an existing Git repository directory.
fn validate_repository(path: &str) -> io::Result<PathBuf> {
    if path.trim().is_empty() || path.contains('\0') {
        return Err(invalid("project path is empty or malformed"));
    }
    // FOR-24: stricter checks (symlinks, reserved names, device paths) plug in here.
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| invalid(format!("project path is not accessible: {}", error.kind())))?;
    let canonical = strip_verbatim_prefix(canonical);
    if !canonical.is_dir() {
        return Err(invalid("project path is not a directory"));
    }
    // `.git` is a directory in a clone and a file in a worktree or submodule.
    if !canonical.join(".git").exists() {
        return Err(invalid("project path is not a Git repository"));
    }
    Ok(canonical)
}

/// `canonicalize` returns `\\?\C:\...` on Windows. Drop the prefix for plain drive paths only;
/// UNC (`\\?\UNC\...`) and paths too long for legacy APIs keep it.
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\';
        if drive && rest.len() < 260 {
            return PathBuf::from(rest);
        }
    }
    path
}

fn validate_name(name: &str) -> io::Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(invalid("project name must not be empty"));
    }
    if name.chars().count() > MAX_PROJECT_NAME_CHARS {
        return Err(invalid(format!(
            "project name must have at most {MAX_PROJECT_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid("project name must not contain control characters"));
    }
    Ok(name.to_owned())
}

pub(crate) fn add(
    connection: &mut Connection,
    path: &str,
    name: Option<&str>,
) -> io::Result<Project> {
    let canonical = validate_repository(path)?;
    let name = match name {
        Some(name) => validate_name(name)?,
        None => validate_name(
            &canonical
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )?,
    };
    let stored = canonical
        .to_str()
        .ok_or_else(|| invalid("project path is not valid UTF-8"))?;
    let now = i64::try_from(unix_timestamp())
        .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))?;
    match connection.execute(
        "INSERT INTO projects (name, path, created_at) VALUES (?1, ?2, ?3)",
        params![name, stored, now],
    ) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "project already registered",
            ));
        }
        Err(error) => return Err(sql_error(error)),
    }
    let id = connection.last_insert_rowid();
    read(connection, id)?.ok_or_else(|| io::Error::other("new project vanished"))
}

/// Newest first.
pub(crate) fn list(connection: &Connection, limit: usize) -> io::Result<Vec<Project>> {
    if limit == 0 || limit > MAX_LIST_PROJECTS {
        return Err(invalid(format!(
            "project list limit must be between 1 and {MAX_LIST_PROJECTS}"
        )));
    }
    let mut statement = connection
        .prepare(&format!("{SELECT} ORDER BY id DESC LIMIT ?1"))
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![limit as i64], row_to_project)
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

/// Deletes the row only and returns it.
pub(crate) fn remove(connection: &mut Connection, id: u64) -> io::Result<Project> {
    let id = i64::try_from(id).map_err(|_| invalid("project id out of range"))?;
    let transaction = connection.transaction().map_err(sql_error)?;
    let project = read(&transaction, id)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "project not found"))?;
    transaction
        .execute("DELETE FROM projects WHERE id = ?1", params![id])
        .map_err(sql_error)?;
    transaction.commit().map_err(sql_error)?;
    Ok(project)
}

fn read(connection: &Connection, id: i64) -> io::Result<Option<Project>> {
    connection
        .query_row(
            &format!("{SELECT} WHERE id = ?1"),
            params![id],
            row_to_project,
        )
        .optional()
        .map_err(sql_error)
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: sqlite_u64(row.get(0)?, 0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        created_at: sqlite_u64(row.get(3)?, 3)?,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::PathBuf;

    use rusqlite::Connection;

    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "forja-projects-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn repo(&self, name: &str) -> String {
            let dir = self.0.join(name);
            fs::create_dir_all(dir.join(".git")).unwrap();
            dir.to_string_lossy().into_owned()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn database() -> Connection {
        let mut connection = Connection::open_in_memory().unwrap();
        crate::storage::configure(&connection).unwrap();
        crate::storage::migrate(&mut connection).unwrap();
        connection
    }

    fn kind(result: io::Result<Project>) -> ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn add_list_and_remove_never_touch_the_directory() {
        let scratch = Scratch::new("crud");
        let mut db = database();
        let path = scratch.repo("alpha");
        let alpha = add(&mut db, &path, None).unwrap();
        assert_eq!(alpha.name, "alpha");
        assert!(!alpha.path.starts_with(r"\\?\"), "{}", alpha.path);
        let beta = add(&mut db, &scratch.repo("beta"), Some("  Custom  ")).unwrap();
        assert_eq!(beta.name, "Custom");

        let listed = list(&db, 10).unwrap();
        assert_eq!(
            listed.iter().map(|p| p.id).collect::<Vec<_>>(),
            [beta.id, alpha.id]
        );

        assert_eq!(remove(&mut db, alpha.id).unwrap(), alpha);
        assert_eq!(list(&db, 10).unwrap().len(), 1);
        assert!(PathBuf::from(&path).join(".git").exists());
        assert_eq!(
            remove(&mut db, alpha.id).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        // Re-adding after removal works.
        add(&mut db, &path, None).unwrap();
    }

    #[test]
    fn invalid_paths_names_and_duplicates_are_rejected() {
        let scratch = Scratch::new("invalid");
        let mut db = database();
        let plain = scratch.0.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let file = scratch.0.join("file.txt");
        fs::write(&file, "x").unwrap();
        let repo = scratch.repo("repo");

        let missing = scratch.0.join("missing");
        for bad in ["", "   ", missing.to_str().unwrap()] {
            assert_eq!(kind(add(&mut db, bad, None)), ErrorKind::InvalidInput);
        }
        assert_eq!(
            kind(add(&mut db, plain.to_str().unwrap(), None)),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            kind(add(&mut db, file.to_str().unwrap(), None)),
            ErrorKind::InvalidInput
        );
        for name in ["", "  ", "a\nb", "tab\there", &"x".repeat(101)] {
            assert_eq!(
                kind(add(&mut db, &repo, Some(name))),
                ErrorKind::InvalidInput,
                "{name:?}"
            );
        }
        assert!(list(&db, 10).unwrap().is_empty());

        add(&mut db, &repo, Some(&"x".repeat(100))).unwrap();
        assert_eq!(kind(add(&mut db, &repo, None)), ErrorKind::AlreadyExists);
        // A path spelled differently still resolves to the same project.
        let separator = std::path::MAIN_SEPARATOR;
        let alias = format!("{repo}{separator}..{separator}repo");
        assert_eq!(kind(add(&mut db, &alias, None)), ErrorKind::AlreadyExists);

        assert_eq!(list(&db, 0).unwrap_err().kind(), ErrorKind::InvalidInput);
        assert_eq!(
            list(&db, MAX_LIST_PROJECTS + 1).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_git_file_marks_a_worktree_or_submodule() {
        let scratch = Scratch::new("gitfile");
        let dir = scratch.0.join("linked");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".git"), "gitdir: elsewhere").unwrap();
        add(&mut database(), dir.to_str().unwrap(), None).unwrap();
    }

    #[test]
    fn only_plain_drive_verbatim_prefixes_are_stripped() {
        let strip = |text: &str| strip_verbatim_prefix(PathBuf::from(text));
        assert_eq!(strip(r"\\?\C:\work\repo"), PathBuf::from(r"C:\work\repo"));
        assert_eq!(
            strip(r"\\?\UNC\srv\share"),
            PathBuf::from(r"\\?\UNC\srv\share")
        );
        assert_eq!(strip(r"C:\work"), PathBuf::from(r"C:\work"));
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(strip(&long), PathBuf::from(&long));
    }
}
