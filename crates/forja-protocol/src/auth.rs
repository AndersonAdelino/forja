use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

use forja_core::AppPaths;

use crate::security::restrict_file_to_current_user;

const TOKEN_BYTES: usize = 32;
const TOKEN_HEX_BYTES: usize = TOKEN_BYTES * 2;

#[derive(Clone)]
pub struct AuthToken([u8; TOKEN_BYTES]);

impl AuthToken {
    pub fn generate() -> io::Result<Self> {
        let mut bytes = [0_u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        Ok(Self(bytes))
    }

    /// Loads the existing token or atomically creates a user-only token file.
    pub fn load_or_create(paths: &AppPaths) -> io::Result<Self> {
        paths.ensure_root()?;
        match Self::load(paths) {
            Ok(token) => return Ok(token),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        let token = Self::generate()?;
        let path = paths.token_path();
        // Readers must never observe a partial token: build the file privately, then rename.
        // The single-instance daemon mutex means only one creator runs at a time.
        let temp = path.with_extension("tmp");
        let written = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&temp)?;
            restrict_file_to_current_user(&temp)?;
            file.write_all(token.to_hex().as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp, &path)
        })();
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        Ok(token)
    }

    pub fn load(paths: &AppPaths) -> io::Result<Self> {
        let file = File::open(paths.token_path())?;
        let mut bytes = Vec::with_capacity(TOKEN_HEX_BYTES + 1);
        file.take((TOKEN_HEX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() != TOKEN_HEX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC token file has an invalid length",
            ));
        }
        let encoded = std::str::from_utf8(&bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC token file is not ASCII hexadecimal",
            )
        })?;
        let token = Self::from_hex(encoded)?;
        bytes.fill(0);
        Ok(token)
    }

    pub fn from_hex(encoded: &str) -> io::Result<Self> {
        if encoded.len() != TOKEN_HEX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPC token must be 64 hexadecimal characters",
            ));
        }
        let mut bytes = [0_u8; TOKEN_BYTES];
        for (index, output) in bytes.iter_mut().enumerate() {
            let high = decode_hex(encoded.as_bytes()[index * 2])?;
            let low = decode_hex(encoded.as_bytes()[index * 2 + 1])?;
            *output = (high << 4) | low;
        }
        Ok(Self(bytes))
    }

    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut output = String::with_capacity(TOKEN_HEX_BYTES);
        for byte in self.0 {
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        output
    }

    pub(crate) fn verify(&self, presented: &str) -> bool {
        let Ok(other) = Self::from_hex(presented) else {
            return false;
        };
        self.0
            .iter()
            .zip(other.0.iter())
            .fold(0_u8, |difference, (left, right)| {
                difference | (left ^ right)
            })
            == 0
    }
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AuthToken([redacted])")
    }
}

fn decode_hex(byte: u8) -> io::Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPC token contains a non-hexadecimal character",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use forja_core::AppPaths;

    use super::AuthToken;

    #[test]
    fn token_is_persistent_and_debug_is_redacted() {
        let directory = TestDirectory::new();
        let paths = AppPaths::at(directory.path());
        let created = AuthToken::load_or_create(&paths).unwrap();
        let loaded = AuthToken::load(&paths).unwrap();
        assert!(created.verify(&loaded.to_hex()));
        assert!(!format!("{created:?}").contains(&created.to_hex()));
        assert_eq!(std::fs::metadata(paths.token_path()).unwrap().len(), 64);
    }

    #[test]
    fn token_verification_rejects_wrong_and_malformed_values() {
        let token = AuthToken::generate().unwrap();
        let other = AuthToken::generate().unwrap();
        assert!(token.verify(&token.to_hex()));
        assert!(!token.verify(&other.to_hex()));
        assert!(!token.verify("not-a-token"));
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("forja-token-test-{}-{unique}", std::process::id()));
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
