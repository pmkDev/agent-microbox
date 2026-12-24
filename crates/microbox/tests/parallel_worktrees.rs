//! L1 with real git: runs on one repository start and end at the same time, in separate
//! processes as with separate `microbox` commands, and every one of them gets its workspace.
//!
//! `git worktree` commands in one repository can collide. Git leaves only a very short time for
//! it, so a plain stress test fails now and then instead of reliably. Here a `git` first on
//! `PATH` stays in one such moment a little longer and then runs the real git, which meets the
//! same state, and fails with the same error, as without the delay.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use microbox::Workspace;
use support::{TempDir, fixture_repo, worktree_count, write_executable};

/// Set in a worker process: the directory of the test that started it.
const WORKER_DIR: &str = "MICROBOX_TEST_WORKER_DIR";

/// The test directory, if this process is a worker.
fn worker_dir() -> Option<PathBuf> {
    std::env::var_os(WORKER_DIR).map(PathBuf::from)
}

/// Puts a `git` into `<dir>/bin` that runs the shell lines `before_add` before the real
/// `git worktree add`. They find the repository's `.git/worktrees` in `$worktrees`.
fn delay_worktree_add(dir: &TempDir, before_add: &str) {
    let found = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real_git = String::from_utf8(found.stdout).unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_executable(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\ncase \" $* \" in *' worktree add '*)\n  worktrees='{}'\n{before_add}\n  ;;\nesac\nexec '{}' \"$@\"\n",
            dir.path().join("repo/.git/worktrees").display(),
            real_git.trim()
        ),
    );
}

/// Runs the test `name` of this file once more in a process of its own, as a worker on `dir`.
fn spawn_worker(name: &str, dir: &TempDir) -> Child {
    let path = format!(
        "{}:{}",
        dir.path().join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(WORKER_DIR, dir.path())
        .env("PATH", path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Waits for `workers` and fails with what the failed ones printed.
fn assert_succeeded(workers: Vec<Child>) {
    let failed: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.wait_with_output().unwrap())
        .filter(|out| !out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stderr).into_owned())
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Creates a workspace of the repository in `dir`, named after this process and `round`.
fn create(dir: &Path, round: usize) -> Workspace {
    let path = dir.join(format!("wt-{}-{round}", std::process::id()));
    Workspace::create(&dir.join("repo"), "HEAD", &path)
        .unwrap_or_else(|e| panic!("round {round}: cannot create the workspace: {e}"))
}

#[test]
fn runs_that_start_at_the_same_time_all_get_their_workspace() {
    if let Some(dir) = worker_dir() {
        let workspaces: Vec<_> = (0..5).map(|round| create(&dir, round)).collect();
        for workspace in workspaces {
            workspace.remove().unwrap();
        }
        return;
    }
    let dir = TempDir::new("pw-start");
    let repo = fixture_repo(&dir);
    // An `add` writes its entry file by file, and every other `add` reads all entries.
    delay_worktree_add(
        &dir,
        r#"  half="$worktrees/half-$$"
  mkdir -p "$half" && echo /nonexistent/.git > "$half/gitdir" && : > "$half/commondir"
  sleep 0.05
  rm -rf "$half""#,
    );

    let name = "runs_that_start_at_the_same_time_all_get_their_workspace";
    assert_succeeded((0..4).map(|_| spawn_worker(name, &dir)).collect());

    assert_eq!(worktree_count(&repo), 1);
}

#[test]
fn a_run_that_ends_does_not_break_one_that_starts() {
    if let Some(dir) = worker_dir() {
        for round in 0..20 {
            create(&dir, round).remove().unwrap();
        }
        return;
    }
    let dir = TempDir::new("pw-end");
    let repo = fixture_repo(&dir);
    // An `add` creates `.git/worktrees`, then its entry in it. In between, a `remove` or
    // `prune` that finds the directory empty deletes it.
    delay_worktree_add(
        &dir,
        r#"  mkdir -p "$worktrees"
  sleep 0.05
  mkdir "$worktrees/entry-$$" || exit 128
  rmdir "$worktrees/entry-$$""#,
    );

    // The runs that start are the worker's; the ones that end are this process's, without delay.
    let mut starting = spawn_worker("a_run_that_ends_does_not_break_one_that_starts", &dir);
    let mut round = 0;
    while starting.try_wait().unwrap().is_none() {
        create(dir.path(), round).remove().unwrap();
        round += 1;
    }

    assert_succeeded(vec![starting]);
    assert_eq!(worktree_count(&repo), 1);
}

/// A run killed together with its git (a host out of memory, a stopped service) can leave an
/// entry that git never finished. Every later `git worktree add` fails on it, and
/// `git worktree prune` keeps it, because git marks an unfinished entry as locked.
#[test]
fn an_entry_a_killed_run_left_half_written_does_not_block_later_runs() {
    let dir = TempDir::new("pw-half");
    let repo = fixture_repo(&dir);
    let worktrees = repo.join(".git/worktrees");
    let half = worktrees.join("20261224T081855Z-c23353ff942a102d");
    std::fs::create_dir_all(&half).unwrap();
    std::fs::write(half.join("locked"), "initializing").unwrap();
    std::fs::write(half.join("gitdir"), "/nonexistent/wt/.git\n").unwrap();
    std::fs::write(half.join("commondir"), "").unwrap();

    create(dir.path(), 0).remove().unwrap();

    assert!(!half.exists());
}
