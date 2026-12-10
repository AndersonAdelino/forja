use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use forja_core::sanitize_log_message;

/// Above this size the log moves to `forjad.log.1` (replacing the previous one) and starts
/// over, so the log never takes more than about twice this.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

pub(crate) struct Logger {
    path: PathBuf,
    max_bytes: u64,
    file: Mutex<(File, u64)>,
}

impl Logger {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Self::with_limit(path, MAX_LOG_BYTES)
    }

    fn with_limit(path: &Path, max_bytes: u64) -> io::Result<Self> {
        let file = append(path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path: path.to_owned(),
            max_bytes,
            file: Mutex::new((file, size)),
        })
    }

    pub(crate) fn info(&self, message: &str) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let message = sanitize_log_message(message);
        let line = format!("{timestamp} INFO {message}\n");
        if let Ok(mut guard) = self.file.lock() {
            let (file, size) = &mut *guard;
            if *size > 0 && *size + line.len() as u64 > self.max_bytes {
                // A failed rotation keeps appending to the current file: never lose a line.
                let rotated = path_with_suffix(&self.path, ".1");
                if fs::rename(&self.path, &rotated).is_ok()
                    && let Ok(fresh) = append(&self.path)
                {
                    *file = fresh;
                    *size = 0;
                }
            }
            if file.write_all(line.as_bytes()).is_ok() {
                *size += line.len() as u64;
            }
            let _ = file.flush();
        }
        println!("{message}");
    }
}

fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{Logger, path_with_suffix};

    #[test]
    fn the_log_rotates_into_one_older_file() {
        let directory = std::env::temp_dir().join(format!("forja-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("forjad.log");
        let older = path_with_suffix(&path, ".1");

        let logger = Logger::with_limit(&path, 100).unwrap();
        for n in 0..4 {
            logger.info(&format!("first batch {n} {}", "x".repeat(10)));
        }
        let first = fs::read_to_string(&path).unwrap();
        assert!(first.len() <= 100, "{}", first.len());
        assert!(older.exists(), "the full log moved aside");
        assert!(
            fs::read_to_string(&older)
                .unwrap()
                .contains("first batch 0")
        );

        // Reopening keeps counting from the file's size; a second rotation replaces `.1`.
        drop(logger);
        let logger = Logger::with_limit(&path, 100).unwrap();
        for n in 0..4 {
            logger.info(&format!("second batch {n} {}", "y".repeat(10)));
        }
        let older_text = fs::read_to_string(&older).unwrap();
        assert!(!older_text.contains("first batch 0"), "{older_text}");
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("second batch 3")
        );
        let files = fs::read_dir(&directory).unwrap().count();
        assert_eq!(files, 2, "only forjad.log and forjad.log.1");
        assert!(fs::metadata(&path).unwrap().len() <= 100);
        drop(logger);
        let _ = fs::remove_dir_all(&directory);
    }
}
