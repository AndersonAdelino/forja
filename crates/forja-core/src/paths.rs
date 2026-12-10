//! Pure path-safety helpers for project folders and per-run worktrees.
//!
//! Nothing here creates or deletes anything; callers decide what to do with a
//! validated path. Windows is the target platform.

use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::{fs, io};

use crate::AppPaths;

/// Why a path was refused.
#[derive(Debug)]
pub enum PathError {
    NotAbsolute,
    /// `\\?\`, `\\.\`, UNC or other non-drive prefix.
    UnsupportedPrefix,
    /// `.` or `..` component.
    RelativeComponent,
    ReservedName,
    TrailingDotOrSpace,
    AlternateStream,
    /// A symlink, junction or other reparse point.
    ReparsePoint,
    NotFound,
    NotDirectory,
    OutsideBase,
    Io(io::Error),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAbsolute => "path must be absolute",
            Self::UnsupportedPrefix => "device, verbatim and network paths are not allowed",
            Self::RelativeComponent => "path must not contain '.' or '..'",
            Self::ReservedName => "path contains a reserved Windows device name",
            Self::TrailingDotOrSpace => "path component ends with a dot or space",
            Self::AlternateStream => "path contains an alternate data stream",
            Self::ReparsePoint => "path crosses a symlink or junction",
            Self::NotFound => "path does not exist",
            Self::NotDirectory => "path is not a directory",
            Self::OutsideBase => "path is outside the allowed folder",
            Self::Io(_) => "path could not be inspected",
        })
    }
}

impl std::error::Error for PathError {}

fn is_reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.is_symlink()
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

fn check_name(name: &std::ffi::OsStr) -> Result<(), PathError> {
    let name = name.to_string_lossy();
    if name.contains(':') {
        Err(PathError::AlternateStream)
    } else if name.ends_with('.') || name.ends_with(' ') {
        Err(PathError::TrailingDotOrSpace)
    } else if is_reserved(&name) {
        Err(PathError::ReservedName)
    } else {
        Ok(())
    }
}

/// Accepts only an existing, absolute, plain-drive directory with no reparse point
/// in any component. Returns the canonical path without the `\\?\` prefix.
pub fn validate_project_path(path: &Path) -> Result<PathBuf, PathError> {
    if !path.is_absolute() {
        return Err(PathError::NotAbsolute);
    }
    // Syntax first, so a bad name is reported even when the folder does not exist.
    for component in path.components() {
        match component {
            Component::Prefix(p) if matches!(p.kind(), Prefix::Disk(_)) => {}
            Component::Prefix(_) => return Err(PathError::UnsupportedPrefix),
            Component::RootDir => {}
            Component::CurDir | Component::ParentDir => return Err(PathError::RelativeComponent),
            Component::Normal(name) => check_name(name)?,
        }
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        if let Component::Normal(_) = component {
            let meta = fs::symlink_metadata(&current).map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => PathError::NotFound,
                _ => PathError::Io(e),
            })?;
            if is_reparse(&meta) {
                return Err(PathError::ReparsePoint);
            }
        }
    }
    if !fs::metadata(path).map_err(PathError::Io)?.is_dir() {
        return Err(PathError::NotDirectory);
    }
    let canonical = fs::canonicalize(path).map_err(PathError::Io)?;
    let text = canonical.to_string_lossy();
    // ponytail: only the `\\?\C:\` form is normalized; `\\?\UNC\` is refused.
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => Ok(PathBuf::from(rest)),
        Some(_) => Err(PathError::UnsupportedPrefix),
        None => Ok(canonical),
    }
}

/// `<base>/run-<id>`, built only from the numeric id.
pub fn worktree_path(base: &Path, run_id: u64) -> PathBuf {
    base.join(format!("run-{run_id}"))
}

/// Lexically normalizes an absolute path into (lowercase key, original) parts.
fn normalize(path: &Path) -> Result<Vec<(String, OsString)>, PathError> {
    if !path.is_absolute() {
        return Err(PathError::NotAbsolute);
    }
    let mut parts: Vec<(String, OsString)> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => {
                let drive = match p.kind() {
                    Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                        format!("{}:", char::from(d).to_ascii_lowercase())
                    }
                    _ => p.as_os_str().to_string_lossy().to_lowercase(),
                };
                parts.push((drive, p.as_os_str().to_owned()));
            }
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() <= 1 {
                    return Err(PathError::OutsideBase);
                }
                parts.pop();
            }
            // ponytail: Unicode lowercase approximates NTFS case folding.
            Component::Normal(n) => parts.push((n.to_string_lossy().to_lowercase(), n.to_owned())),
        }
    }
    Ok(parts)
}

/// Returns `candidate` normalized if it is strictly inside `base`.
///
/// Defeats `..`, case differences, mixed separators and any existing reparse point
/// below `base`. Does not require `candidate` to exist. 8.3 short names are not expanded.
pub fn ensure_inside(base: &Path, candidate: &Path) -> Result<PathBuf, PathError> {
    let base_parts = normalize(base)?;
    let cand_parts = normalize(candidate)?;
    if cand_parts.len() <= base_parts.len()
        || cand_parts.iter().zip(&base_parts).any(|(c, b)| c.0 != b.0)
    {
        return Err(PathError::OutsideBase);
    }
    let mut result = PathBuf::new();
    for (index, (_, original)) in cand_parts.iter().enumerate() {
        result.push(original);
        if index == 0 {
            result.push(std::path::MAIN_SEPARATOR_STR);
        }
        if index >= base_parts.len() {
            match fs::symlink_metadata(&result) {
                Ok(meta) if is_reparse(&meta) => return Err(PathError::ReparsePoint),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(PathError::Io(e)),
            }
        }
    }
    Ok(result)
}

impl AppPaths {
    /// Parent folder of every per-run worktree; cleanup must stay inside it.
    pub fn worktrees_dir(&self) -> PathBuf {
        self.root().join("worktrees")
    }

    /// Fresh, temporary checkouts of results that project checks run in (FOR-43).
    pub fn checks_dir(&self) -> PathBuf {
        self.root().join("checks")
    }

    /// Database copies taken before a schema migration.
    pub fn backups_dir(&self) -> PathBuf {
        self.root().join("backups")
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Canonical temp dir, removed on drop (tests remove junctions first).
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "forja-paths-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            let c = fs::canonicalize(&dir).unwrap();
            Self(PathBuf::from(
                c.to_string_lossy().trim_start_matches(r"\\?\"),
            ))
        }
        fn p(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn junction(link: &Path, target: &Path) {
        let out = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J failed: {out:?}");
    }

    #[test]
    fn accepts_plain_directory_without_verbatim_prefix() {
        let t = Tmp::new();
        fs::create_dir(t.p("proj")).unwrap();
        let ok = validate_project_path(&t.p("proj")).unwrap();
        assert!(!ok.to_string_lossy().starts_with(r"\\"));
        assert!(ok.is_dir());
    }

    #[test]
    fn rejects_missing_file_and_relative() {
        let t = Tmp::new();
        fs::write(t.p("f.txt"), b"x").unwrap();
        assert!(matches!(
            validate_project_path(&t.p("nope")),
            Err(PathError::NotFound)
        ));
        assert!(matches!(
            validate_project_path(&t.p("f.txt")),
            Err(PathError::NotDirectory)
        ));
        assert!(matches!(
            validate_project_path(Path::new("proj")),
            Err(PathError::NotAbsolute)
        ));
        assert!(matches!(
            validate_project_path(Path::new(r"C:proj")),
            Err(PathError::NotAbsolute)
        ));
        assert!(matches!(
            validate_project_path(&t.p("a").join("..")),
            Err(PathError::RelativeComponent)
        ));
    }

    #[test]
    fn rejects_verbatim_device_and_unc() {
        for raw in [
            r"\\?\C:\Windows",
            r"\\.\C:\Windows",
            r"\\server\share\dir",
            r"\\?\UNC\server\share",
        ] {
            assert!(
                matches!(
                    validate_project_path(Path::new(raw)),
                    Err(PathError::UnsupportedPrefix)
                ),
                "{raw}"
            );
        }
    }

    #[test]
    fn rejects_reserved_names_with_and_without_extension() {
        let t = Tmp::new();
        for name in [
            "con", "PRN", "Aux", "nul", "nul.txt", "COM1", "com9.log", "LPT3", "lpt1.x",
        ] {
            assert!(
                matches!(
                    validate_project_path(&t.p(name)),
                    Err(PathError::ReservedName)
                ),
                "{name}"
            );
        }
        // Near misses are valid names (refused here only because they do not exist).
        for name in ["console", "COM0", "COM10", "nulx"] {
            assert!(
                matches!(validate_project_path(&t.p(name)), Err(PathError::NotFound)),
                "{name}"
            );
        }
    }

    #[test]
    fn rejects_trailing_dot_space_and_streams() {
        let t = Tmp::new();
        for name in ["proj.", "proj "] {
            assert!(
                matches!(
                    validate_project_path(&t.p(name)),
                    Err(PathError::TrailingDotOrSpace)
                ),
                "{name:?}"
            );
        }
        fs::create_dir(t.p("proj")).unwrap();
        assert!(matches!(
            validate_project_path(&t.p("proj:stream")),
            Err(PathError::AlternateStream)
        ));
        assert!(matches!(
            validate_project_path(&t.p("proj::$DATA")),
            Err(PathError::AlternateStream)
        ));
    }

    #[test]
    fn rejects_junction_as_leaf_and_as_ancestor() {
        let t = Tmp::new();
        fs::create_dir_all(t.p("real/inner")).unwrap();
        junction(&t.p("link"), &t.p("real"));
        let leaf = validate_project_path(&t.p("link"));
        let ancestor = validate_project_path(&t.p("link").join("inner"));
        fs::remove_dir(t.p("link")).unwrap();
        assert!(matches!(leaf, Err(PathError::ReparsePoint)));
        assert!(matches!(ancestor, Err(PathError::ReparsePoint)));
    }

    #[test]
    fn rejects_symlink_when_privileged() {
        let t = Tmp::new();
        fs::create_dir(t.p("real")).unwrap();
        match std::os::windows::fs::symlink_dir(t.p("real"), t.p("sym")) {
            Ok(()) => {
                let r = validate_project_path(&t.p("sym"));
                fs::remove_dir(t.p("sym")).unwrap();
                assert!(matches!(r, Err(PathError::ReparsePoint)));
            }
            Err(e) => eprintln!("SKIPPED symlink test: cannot create symlink ({e})"),
        }
    }

    #[test]
    fn worktree_path_uses_only_the_number() {
        assert_eq!(
            worktree_path(Path::new(r"C:\w"), 42),
            PathBuf::from(r"C:\w\run-42")
        );
        assert_eq!(
            worktree_path(Path::new(r"C:\w"), u64::MAX),
            PathBuf::from(r"C:\w\run-18446744073709551615")
        );
    }

    #[test]
    fn worktrees_dir_is_under_data_dir() {
        let a = AppPaths::at(r"C:\data");
        assert_eq!(a.worktrees_dir(), PathBuf::from(r"C:\data\worktrees"));
    }

    #[test]
    fn ensure_inside_accepts_children_including_missing_ones() {
        let t = Tmp::new();
        let w = t.p("wt");
        fs::create_dir(&w).unwrap();
        assert_eq!(
            ensure_inside(&w, &w.join("run-1")).unwrap(),
            w.join("run-1")
        );
        let mixed =
            PathBuf::from(w.to_string_lossy().to_uppercase().replace('\\', "/") + "/Run-2/./x");
        assert!(ensure_inside(&w, &mixed).is_ok());
        let verbatim = PathBuf::from(format!(r"\\?\{}", w.join("run-3").display()));
        assert!(ensure_inside(&w, &verbatim).is_ok());
    }

    #[test]
    fn ensure_inside_rejects_escapes() {
        let t = Tmp::new();
        let w = t.p("wt");
        fs::create_dir(&w).unwrap();
        let cases = [
            w.clone(),
            w.join("run-1").join("..").join(".."),
            w.join("..").join("other"),
            t.p("wt-evil").join("run-1"),
            t.p("other"),
            PathBuf::from(r"C:\"),
            PathBuf::from("run-1"),
        ];
        for c in cases {
            assert!(ensure_inside(&w, &c).is_err(), "{}", c.display());
        }
        let forward = PathBuf::from(w.to_string_lossy().replace('\\', "/") + "/../x");
        assert!(matches!(
            ensure_inside(&w, &forward),
            Err(PathError::OutsideBase)
        ));
    }

    #[test]
    fn ensure_inside_rejects_junction_pointing_outside() {
        let t = Tmp::new();
        let w = t.p("wt");
        fs::create_dir_all(&w).unwrap();
        fs::create_dir_all(t.p("outside/victim")).unwrap();
        junction(&w.join("run-9"), &t.p("outside"));
        let r = ensure_inside(&w, &w.join("run-9").join("victim"));
        let r2 = ensure_inside(&w, &w.join("run-9"));
        fs::remove_dir(w.join("run-9")).unwrap();
        assert!(matches!(r, Err(PathError::ReparsePoint)));
        assert!(matches!(r2, Err(PathError::ReparsePoint)));
        assert!(t.p("outside/victim").is_dir());
    }
}
