//! Removes a run's git worktree when the run ends (FOR-22) and sweeps leftovers at startup
//! (FOR-23). One idempotent function serves both.
//!
//! The branch `forja/run-<id>` is deleted together with the worktree: agents (v0.0.4 included) have no way
//! to publish their commits, so nothing on that branch is preserved.
//!
//! Nothing outside `AppPaths::worktrees_dir()` is ever deleted: the path must be exactly
//! `<worktrees>/run-<id>` (checked by `ensure_inside`, which also refuses reparse points).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use forja_core::paths::{ensure_inside, worktree_path};
use forja_core::{AppPaths, MAX_LIST_PROJECTS, MAX_LIST_RUNS, StoreHandle};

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
}

impl Target {
    /// Off the async threads: git and file deletion block.
    pub(crate) async fn clean(self) -> Result<(), String> {
        tokio::task::spawn_blocking(move || clean(&self))
            .await
            .map_err(|error| error.to_string())?
    }
}

/// Idempotent. Retries because a just-killed agent may still hold files for a moment.
pub(crate) fn clean(target: &Target) -> Result<(), String> {
    let path = guard(target)?;
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            thread::sleep(RETRY_DELAY);
        }
        match remove(target, &path) {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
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

fn remove(target: &Target, path: &Path) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Some(repo) = &target.repo {
        let branch = format!("forja/run-{}", target.id);
        let steps = [
            git::worktree_remove(repo, path),
            git::branch_delete(repo, &branch),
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

/// Startup recovery, after `recover_runs()` and before serving IPC. Cleans the worktree of
/// every inactive run that still has one, removes `run-<n>` folders nobody owns, and prunes
/// stale git metadata. Anything else under the worktrees folder is left alone.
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
        let repo = match run.as_ref().and_then(|run| run.project_id) {
            Some(project) => store.get_project(project).await.ok().map(|p| p.path.into()),
            None => None,
        };
        let path = run
            .and_then(|run| run.worktree_path)
            .map_or_else(|| worktree_path(&base, id), PathBuf::from);
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let target = Target {
            base: base.clone(),
            repo,
            id,
            path,
        };
        match target.clean().await {
            Ok(()) => logger.info(&format!("removed leftover worktree of run {id}")),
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
    fn removes_worktree_and_branch_and_is_idempotent() {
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
        fs::write(path.join("dirty.txt"), "x").unwrap();

        let target = Target {
            base,
            repo: Some(repo.clone()),
            id: 7,
            path: path.clone(),
        };
        clean(&target).unwrap();
        clean(&target).unwrap();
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
            };
            assert!(clean(&target).unwrap_err().contains("refusing"));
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
        };
        clean(&target).unwrap();
        clean(&target).unwrap();
        assert!(!base.join("run-3").exists());
        assert!(base.join("keep-me").is_dir());
        let _ = fs::remove_dir_all(&root);
    }
}
