use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use forja_core::sanitize_log_message;

pub(crate) struct Logger {
    file: Mutex<File>,
}

impl Logger {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            file: Mutex::new(file),
        })
    }

    pub(crate) fn info(&self, message: &str) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let message = sanitize_log_message(message);
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{timestamp} INFO {message}");
            let _ = file.flush();
        }
        println!("{message}");
    }
}
