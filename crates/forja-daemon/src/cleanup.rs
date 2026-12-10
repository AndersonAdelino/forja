//! Settles a run's git worktree when the run ends (FOR-22) and sweeps leftovers at startup
//! (FOR-23). One idempotent path serves both.
//!
//! Work is never thrown away (FOR-34): changes are committed to `forja/run-<id>` and the
//! outcome is recorded *before* the worktree folder is removed. If that fails, the folder and
//! the branch stay. The branch is deleted only when the run changed nothing.
//!
//! Nothing outside `AppPaths::worktrees_dir()` is ever deleted: the path must be exactly
//! `<worktrees>/run-<id>` (checked by `ensure_inside`, which also refuses reparse points).

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use forja_core::paths::{ensure_inside, worktree_path};
use forja_core::{AppPaths, MAX_LIST_PROJECTS, MAX_LIST_RUNS, RunResult, StoreHandle};

use crate::git;
use crate::logging::Logger;

const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub(crate) struct Target {
    /// The Forja worktrees folder.
    pub base: PathBuf,
    /// The project's repository; `None` when the project is gone (git is then skipped).
    pub repo: Option<PathBuf>,
    pub id: u64,
    pub path: PathBuf,
    /// Commit the worktree started from, when known.
    pub base_commit: Option<String>,
}

impl Target {
    /// Preserves the work, records the outcome, then removes the folder. `Ok(Preserved)` means
    /// everything was left in place. Off the async threads: git and file deletion block.
    pub(crate) async fn settle(self, store: &StoreHandle) -> Result<RunResult, String> {
        let target = self.clone();
        let result = tokio::task::spawn_blocking(move || preserve(&target))
            .await
            .map_err(|error| error.to_string())??;
        // A folder nobody has a record of is still removed.
        match store.set_run_result(self.id, result.clone()).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(format!("could not record the result: {error}"));
            }
            _ => {}
        }
        if !matches!(result, RunResult::Preserved { .. }) {
            self.remove(result == RunResult::NoChanges).await?;
        }
        Ok(result)
    }

    async fn remove(self, delete_branch: bool) -> Result<(), String> {
        tokio::task::spawn_blocking(move || clean(&self, delete_branch))
            .await
            .map_err(|error| error.to_string())?
    }
}

/// Retries because a just-killed agent may still hold files for a moment.
fn retry<T>(mut work: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let mut result = work();
    for _ in 1..ATTEMPTS {
        if result.is_ok() {
            break;
        }
        thread::sleep(RETRY_DELAY);
        result = work();
    }
    result
}

/// Commits the work. `Err` only when the path is not this run's folder.
fn preserve(target: &Target) -> Result<RunResult, String> {
    let path = guard(target)?;
    let failed = |error: String| RunResult::Preserved {
        error: forja_core::sanitize_log_message(&error),
    };
    if fs::symlink_metadata(&path).is_err() {
        return Ok(failed("the worktree folder is missing".to_owned()));
    }
    let Some(repo) = &target.repo else {
        // Without the repository nothing can be committed, so a git worktree stays.
        return Ok(if fs::symlink_metadata(path.join(".git")).is_ok() {
            failed("the project of this worktree is unknown".to_owned())
        } else {
            RunResult::NoChanges
        });
    };
    let branch = git::run_branch(target.id);
    Ok(retry(|| {
        git::preserve(repo, &path, &branch, target.base_commit.as_deref())
            .map_err(|error| error.to_string())
    })
    .unwrap_or_else(failed))
}

/// Removes the folder (and the branch when asked). Idempotent.
fn clean(target: &Target, delete_branch: bool) -> Result<(), String> {
    let path = guard(target)?;
    retry(|| remove(target, &path, delete_branch))
}

/// The only directory this run may delete is `<base>/run-<id>`.
fn guard(target: &Target) -> Result<PathBuf, String> {
    let refuse = |why: String| format!("refusing to clean {}: {why}", target.path.display());
    let expected = ensure_inside(&target.base, &worktree_path(&target.base, target.id))
        .map_err(|error| refuse(error.to_string()))?;
    let path = ensure_inside(&target.base, &target.path).map_err(|e| refuse(e.to_string()))?;
    if !path
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy())
    {
        return Err(refuse("not this run's worktree folder".to_owned()));
    }
    Ok(path)
}

fn remove(target: &Target, path: &Path, delete_branch: bool) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Some(repo) = &target.repo {
        let steps = [
            git::worktree_remove(repo, path),
            if delete_branch {
                git::branch_delete(repo, &git::run_branch(target.id))
            } else {
                Ok(())
            },
            git::worktree_prune(repo),
        ];
        errors.extend(
            steps
                .into_iter()
                .filter_map(Result::err)
                .map(|e| e.to_string()),
        );
    }
    // Whatever git left behind (or everything, when there is no repository to ask).
    if fs::symlink_metadata(path).is_ok()
        && let Err(error) = fs::remove_dir_all(path)
    {
        errors.push(format!("could not delete {}: {error}", path.display()));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Startup recovery, after `recover_runs()` and before serving IPC. Settles the worktree of
/// every inactive run that still has one (preserving its changes), removes `run-<n>` folders
/// nobody owns that are not git worktrees, and prunes stale git metadata. Anything else under the worktrees folder is left alone.
pub(crate) async fn recover(store: &StoreHandle, paths: &AppPaths, logger: &Logger) {
    let base = paths.worktrees_dir();
    let mut ids = BTreeSet::new();
    // ponytail: only the newest MAX_LIST_RUNS runs are checked; older leftovers are still
    // found through their `run-<n>` folder. A branch whose folder is already gone is not.
    for run in store.list_runs(MAX_LIST_RUNS).await.unwrap_or_default() {
        if run.worktree_path.is_some() {
            ids.insert(run.id);
        }
    }
    for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(id) = name
            .strip_prefix("run-")
            .and_then(|n| n.parse::<u64>().ok())
            && name == format!("run-{id}")
        {
            ids.insert(id);
        }
    }

    for id in ids {
        let run = store.get_run(id).await.ok().flatten();
        if run.as_ref().is_some_and(|run| run.state.is_active()) {
            continue;
        }
        let project = run.as_ref().and_then(|run| run.project_id);
        let repo: Option<PathBuf> = match project {
            Some(project) => store.get_project(project).await.ok().map(|p| p.path.into()),
            None => None,
        };
        let path = run
            .as_ref()
            .and_then(|run| run.worktree_path.as_deref())
            .map_or_else(|| worktree_path(&base, id), PathBuf::from);
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let target = Target {
            base: base.clone(),
            repo,
            id,
            path,
            base_commit: run.as_ref().and_then(|run| run.base_commit.clone()),
        };
        let outcome = match run.and_then(|run| run.result) {
            // Left in place on purpose by an earlier attempt.
            Some(RunResult::Preserved { .. }) => continue,
            // The result is already safe; only the removal was interrupted. Re-reading a
            // half-deleted folder would record the deletions as work.
            Some(result) => {
                let delete_branch = result == RunResult::NoChanges;
                target.remove(delete_branch).await.map(|()| result)
            }
            // The project was removed: keep its worktree whatever is in it.
            None if project.is_some() && target.repo.is_none() => {
                let result = RunResult::Preserved {
                    error: "the project is no longer registered".to_owned(),
                };
                store
                    .set_run_result(id, result.clone())
                    .await
                    .map(|()| result)
                    .map_err(|error| error.to_string())
            }
            None => target.settle(store).await,
        };
        match outcome {
            Ok(RunResult::Preserved { error }) => {
                logger.info(&format!("kept the worktree of run {id}: {error}"));
            }
            Ok(_) => logger.info(&format!("removed leftover worktree of run {id}")),
            Err(error) => logger.info(&format!("leftover worktree of run {id}: {error}")),
        }
    }

    for project in store
        .list_projects(MAX_LIST_PROJECTS)
        .await
        .unwrap_or_default()
    {
        let repo = PathBuf::from(&project.path);
        let pruned = tokio::task::spawn_blocking(move || git::worktree_prune(&repo)).await;
        if let Ok(Err(error)) = pruned {
            logger.info(&format!(
                "git worktree prune for project {}: {error}",
                project.id
            ));
        }
    }
}

/// Transcripts of finished runs are kept this long (by the run's last update)...
const JOURNAL_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;
/// ...and older ones go first while the journal holds more payload than this.
const JOURNAL_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Journal retention: at startup and after every run. Never touches the active run or a work
/// item that runs or waits for review. Failures are logged, never fatal.
pub(crate) async fn compact_journal(store: &StoreHandle, logger: &Logger) {
    let cutoff = unix_now().saturating_sub(JOURNAL_MAX_AGE_SECS);
    match store.compact_journal(cutoff, JOURNAL_MAX_BYTES).await {
        Ok(done) if done.runs > 0 => logger.info(&format!(
            "journal retention: dropped {} events ({} bytes) of {} finished runs",
            done.events, done.bytes, done.runs
        )),
        Ok(_) => {}
        Err(error) => logger.info(&format!("journal retention failed: {error}")),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn scratch(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("forja-cleanup-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-C",
            ])
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn removes_an_unchanged_worktree_and_its_branch_and_is_idempotent() {
        let root = scratch("git");
        let (repo, base) = (root.join("repo"), root.join("worktrees"));
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&base).unwrap();
        git_ok(&repo, &["init", "-q"]);
        fs::write(repo.join("a.txt"), "a").unwrap();
        git_ok(&repo, &["add", "a.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        let path = worktree_path(&base, 7);
        git::worktree_add(&repo, &path, "forja/run-7", "HEAD").unwrap();

        let target = Target {
            base,
            repo: Some(repo.clone()),
            id: 7,
            path: path.clone(),
            base_commit: Some(git_ok(&repo, &["rev-parse", "HEAD"])),
        };
        assert_eq!(preserve(&target).unwrap(), RunResult::NoChanges);
        clean(&target, true).unwrap();
        clean(&target, true).unwrap();
        assert!(!path.exists());
        assert_eq!(git_ok(&repo, &["branch", "--list", "forja/*"]), "");
        assert_eq!(
            git_ok(&repo, &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_a_tampered_path_and_deletes_nothing_outside() {
        let root = scratch("tamper");
        let (base, outside) = (root.join("worktrees"), root.join("precious"));
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(base.join("keep-me")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("file.txt"), "x").unwrap();
        for path in [
            outside.clone(),
            base.join("keep-me"),
            base.join("run-1").join(".."),
            base.join("..").join("precious"),
            base.clone(),
        ] {
            let target = Target {
                base: base.clone(),
                repo: None,
                id: 1,
                path,
                base_commit: None,
            };
            assert!(preserve(&target).unwrap_err().contains("refusing"));
            assert!(clean(&target, true).unwrap_err().contains("refusing"));
        }
        assert!(outside.join("file.txt").is_file());
        assert!(base.join("keep-me").is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn without_a_repository_only_the_run_folder_goes() {
        let root = scratch("norepo");
        let base = root.join("worktrees");
        fs::create_dir_all(base.join("run-3").join("sub")).unwrap();
        fs::create_dir_all(base.join("keep-me")).unwrap();
        let target = Target {
            base: base.clone(),
            repo: None,
            id: 3,
            path: worktree_path(&base, 3),
            base_commit: None,
        };
        assert_eq!(preserve(&target).unwrap(), RunResult::NoChanges);
        clean(&target, true).unwrap();
        clean(&target, true).unwrap();
        assert!(!base.join("run-3").exists());
        assert!(base.join("keep-me").is_dir());
        let _ = fs::remove_dir_all(&root);
    }
}
