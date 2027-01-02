//! L1 with real git: runs on one repository start and end at the same time, in separate
//! processes as with separate `microbox` commands, and every one of them gets its workspace.
//!
//! `git worktree` commands in one repository can collide. Git leaves only a very short time for
//! it, so a plain stress test fails now and then instead of reliably. Here a `git` first on
//! `PATH` stays in one such moment a little longer and then runs the real git, which meets the
//! same state, and fails with the same error, as without the delay.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use microbox::Workspace;
use support::{TempDir, fixture_repo, git, list_tree, worktree_count, write_executable};

/// The lock file in the repository, as `docs/architecture.md` documents it.
const LOCK: &str = ".git/microbox-worktrees.lock";

/// Set in a worker process: the directory of the test that started it.
const WORKER_DIR: &str = "MICROBOX_TEST_WORKER_DIR";

/// The test directory, if this process is a worker.
fn worker_dir() -> Option<PathBuf> {
    std::env::var_os(WORKER_DIR).map(PathBuf::from)
}

/// Puts a `git` into `<dir>/bin` that runs the shell lines `before_add` before the real
/// `git worktree add`. They find the repository's `.git/worktrees` in `$worktrees` and the
/// real git in `$git`.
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
            "#!/bin/sh\ngit='{}'\nworktrees='{}'\ncase \" $* \" in *' worktree add '*)\n{before_add}\n  ;;\nesac\nexec \"$git\" \"$@\"\n",
            real_git.trim(),
            dir.path().join("repo/.git/worktrees").display(),
        ),
    );
}

/// Runs the test `name` of this file once more in a process of its own, as a worker on `dir`.
fn spawn_worker(name: &str, dir: &TempDir) -> Child {
    worker_command(name, dir).spawn().unwrap()
}

fn worker_command(name: &str, dir: &TempDir) -> Command {
    let path = format!(
        "{}:{}",
        dir.path().join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture"])
        .env(WORKER_DIR, dir.path())
        .env("PATH", path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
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

/// Four workers of the test `name` create five workspaces each at the same time, while every
/// `git worktree add` leaves a half-written entry behind for a moment.
fn assert_all_start(name: &str, dir: &TempDir) {
    // An `add` writes its entry file by file, and every other `add` reads all entries.
    delay_worktree_add(
        dir,
        r#"  half="$worktrees/half-$$"
  mkdir -p "$half" && echo /nonexistent/.git > "$half/gitdir" && : > "$half/commondir"
  sleep 0.05
  rm -rf "$half""#,
    );
    assert_succeeded((0..4).map(|_| spawn_worker(name, dir)).collect());
    assert_eq!(worktree_count(&dir.path().join("repo")), 1);
}

/// What each of those workers does.
fn start_and_end_five_runs(dir: &Path) {
    let workspaces: Vec<_> = (0..5).map(|round| create(dir, round)).collect();
    for workspace in workspaces {
        workspace.remove().unwrap();
    }
}

#[test]
fn runs_that_start_at_the_same_time_all_get_their_workspace() {
    if let Some(dir) = worker_dir() {
        return start_and_end_five_runs(&dir);
    }
    let dir = TempDir::new("pw-start");
    fixture_repo(&dir);

    assert_all_start(
        "runs_that_start_at_the_same_time_all_get_their_workspace",
        &dir,
    );
}

/// In a repository two users share, the lock file belongs to whoever came first and the other
/// may only read it. (Root may write every file, so as root this proves no more than the test
/// above.)
#[test]
fn runs_that_may_only_read_the_lock_file_take_turns_too() {
    if let Some(dir) = worker_dir() {
        return start_and_end_five_runs(&dir);
    }
    let dir = TempDir::new("pw-shared");
    let repo = fixture_repo(&dir);
    let lock = repo.join(LOCK);
    std::fs::write(&lock, "").unwrap();
    std::fs::set_permissions(&lock, Permissions::from_mode(0o444)).unwrap();

    assert_all_start("runs_that_may_only_read_the_lock_file_take_turns_too", &dir);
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

const RUN_ID: &str = "20261224T081855Z-c23353ff942a102d";

/// Leaves the entry `name` in `.git/worktrees` as a `git worktree add` killed midway does.
fn plant_half_written_entry(repo: &Path, name: &str) -> PathBuf {
    let half = repo.join(".git/worktrees").join(name);
    std::fs::create_dir_all(&half).unwrap();
    std::fs::write(half.join("locked"), "initializing").unwrap();
    std::fs::write(half.join("gitdir"), "/nonexistent/wt/.git\n").unwrap();
    std::fs::write(half.join("commondir"), "").unwrap();
    half
}

/// A run killed together with its git (a host out of memory, a stopped service) can leave an
/// entry that git never finished. Every later `git worktree add` fails on it, and
/// `git worktree prune` keeps it, because git marks an unfinished entry as locked.
#[test]
fn an_entry_a_killed_run_left_half_written_does_not_block_later_runs() {
    let dir = TempDir::new("pw-half");
    let repo = fixture_repo(&dir);
    let half = plant_half_written_entry(&repo, RUN_ID);

    create(dir.path(), 0).remove().unwrap();

    assert!(!half.exists());
}

#[test]
fn a_half_written_entry_that_is_not_a_runs_is_left_alone() {
    let dir = TempDir::new("pw-foreign");
    let repo = fixture_repo(&dir);
    let foreign = plant_half_written_entry(&repo, "feature-branch");

    // Git refuses to work beside it, as it does for the user's own commands.
    assert!(Workspace::create(&repo, "HEAD", &dir.path().join("wt")).is_err());

    assert_eq!(list_tree(&foreign), ["commondir", "gitdir", "locked"]);
}

#[test]
fn the_entry_of_a_run_under_way_is_left_alone() {
    let dir = TempDir::new("pw-live");
    let repo = fixture_repo(&dir);
    let live = Workspace::create(&repo, "HEAD", &dir.path().join(RUN_ID)).unwrap();

    create(dir.path(), 0).remove().unwrap();

    assert_eq!(git(live.path(), &["status", "--porcelain"]), "");
    assert_eq!(worktree_count(&repo), 2);
}

/// Git can neither list nor remove worktrees beside a half-written entry that is not ours. The
/// run's directory is deleted all the same, and its result is not lost.
#[test]
fn a_foreign_half_written_entry_does_not_cost_a_run_its_result() {
    let dir = TempDir::new("pw-foreign-late");
    let repo = fixture_repo(&dir);
    let path = dir.path().join(RUN_ID);
    let live = Workspace::create(&repo, "HEAD", &path).unwrap();
    plant_half_written_entry(&repo, "feature-branch");

    live.remove().unwrap();

    assert!(!path.exists());
}

/// `git reset --hard` in a directory without its `.git` link would find the repository further
/// up and throw the user's uncommitted work there away.
#[test]
fn a_worktree_that_lost_its_git_link_never_resets_the_repository_above_it() {
    if let Some(dir) = worker_dir() {
        let repo = dir.join("repo");
        assert!(Workspace::create(&repo, "HEAD", &repo.join("inner")).is_err());
        return;
    }
    let dir = TempDir::new("pw-above");
    let repo = fixture_repo(&dir);
    delay_worktree_add(
        &dir,
        &format!(
            "  \"$git\" \"$@\" && rm '{}'\n  exit",
            repo.join("inner/.git").display()
        ),
    );

    assert_succeeded(vec![spawn_worker(
        "a_worktree_that_lost_its_git_link_never_resets_the_repository_above_it",
        &dir,
    )]);

    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "uncommitted edit\n"
    );
}

/// Creates and removes a workspace of the repository in `dir`; fails if that takes long.
fn assert_a_run_works_at_once(dir: &TempDir, case: &str) {
    let (done, finished) = std::sync::mpsc::channel();
    let path = dir.path().to_path_buf();
    std::thread::spawn(move || {
        create(&path, 0).remove().unwrap();
        done.send(()).unwrap();
    });
    if let Err(e) = finished.recv_timeout(Duration::from_secs(5)) {
        panic!("{case}: the run failed or hangs: {e}");
    }
}

/// The lock only keeps runs from colliding. Whatever is wrong with it, a run is no worse off
/// than without it.
#[test]
fn a_lock_that_cannot_be_opened_costs_no_run_its_workspace() {
    let outside = TempDir::new("pw-outside");
    let target = outside.path().join("target");
    for case in ["unreadable file", "directory", "FIFO", "dangling symlink"] {
        let dir = TempDir::new("pw-unusable");
        let lock = fixture_repo(&dir).join(LOCK);
        match case {
            "unreadable file" => {
                std::fs::write(&lock, "").unwrap();
                std::fs::set_permissions(&lock, Permissions::from_mode(0o000)).unwrap();
            }
            "directory" => std::fs::create_dir(&lock).unwrap(),
            "FIFO" => {
                let made = Command::new("mkfifo").arg(&lock).status().unwrap();
                assert!(made.success());
            }
            _ => std::os::unix::fs::symlink(&target, &lock).unwrap(),
        }

        assert_a_run_works_at_once(&dir, case);
    }
    assert!(!target.exists(), "the symlink was followed");
}

#[test]
fn a_file_system_without_locks_costs_no_run_its_workspace() {
    if let Some(dir) = worker_dir() {
        create(&dir, 0).remove().unwrap();
        return;
    }
    let dir = TempDir::new("pw-noflock");
    fixture_repo(&dir);
    // A `flock` that fails as on such a file system. `cc` is there: it links this test.
    let source = dir.path().join("flock.c");
    let library = dir.path().join("flock.so");
    std::fs::write(
        &source,
        "#include <errno.h>\nint flock(int fd, int op) { (void)fd; (void)op; errno = EOPNOTSUPP; return -1; }\n",
    )
    .unwrap();
    let built = Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .args([&library, &source])
        .status()
        .unwrap();
    assert!(built.success());

    let worker = worker_command(
        "a_file_system_without_locks_costs_no_run_its_workspace",
        &dir,
    )
    .env("LD_PRELOAD", &library)
    .spawn()
    .unwrap();

    assert_succeeded(vec![worker]);
}

#[test]
fn a_collision_without_the_lock_names_the_missing_lock() {
    let dir = TempDir::new("pw-named");
    let repo = fixture_repo(&dir);
    std::fs::create_dir(repo.join(LOCK)).unwrap();
    plant_half_written_entry(&repo, RUN_ID);

    let error = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap_err();

    let error = error.to_string();
    assert!(error.contains("commondir"), "{error}");
    assert!(error.contains("microbox-worktrees.lock"), "{error}");
}

/// Starts a run on the repository in `dir` and waits until it has created `<dir>/stuck`.
fn run_until_stuck(name: &str, dir: &TempDir) -> Child {
    let run = spawn_worker(name, dir);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !dir.path().join("stuck").exists() {
        assert!(Instant::now() < deadline, "the run never got stuck");
        std::thread::sleep(Duration::from_millis(10));
    }
    run
}

/// The same for a run that is stuck in `git worktree add`.
fn run_until_stuck_in_worktree_add(name: &str, dir: &TempDir) -> Child {
    delay_worktree_add(
        dir,
        &format!(
            "  : > '{}'\n  exec sleep 60",
            dir.path().join("stuck").display()
        ),
    );
    run_until_stuck(name, dir)
}

fn kill(mut run: Child) {
    assert!(run.try_wait().unwrap().is_none(), "the run is not stuck");
    run.kill().unwrap();
    run.wait().unwrap();
}

#[test]
fn a_killed_run_does_not_make_later_runs_wait() {
    if let Some(dir) = worker_dir() {
        create(&dir, 0);
        return;
    }
    let dir = TempDir::new("pw-killed");
    fixture_repo(&dir);
    kill(run_until_stuck_in_worktree_add(
        "a_killed_run_does_not_make_later_runs_wait",
        &dir,
    ));

    let started = Instant::now();
    create(dir.path(), 0).remove().unwrap();

    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_run_that_hangs_does_not_cost_another_run_its_workspace() {
    if let Some(dir) = worker_dir() {
        create(&dir, 0);
        return;
    }
    let dir = TempDir::new("pw-hung");
    fixture_repo(&dir);
    let hung = run_until_stuck_in_worktree_add(
        "a_run_that_hangs_does_not_cost_another_run_its_workspace",
        &dir,
    );

    let started = Instant::now();
    let workspace = create(dir.path(), 0);

    // Well below the 60 s after which the run no longer hangs.
    assert!(started.elapsed() < Duration::from_secs(30));
    kill(hung);
    workspace.remove().unwrap();
}

/// Checking out a large repository takes long. Another run waits neither for that nor for
/// anything a run does once its worktree exists.
#[test]
fn runs_do_not_wait_for_each_others_checkout() {
    if let Some(dir) = worker_dir() {
        create(&dir, 0);
        return;
    }
    let dir = TempDir::new("pw-checkout");
    let repo = fixture_repo(&dir);
    std::fs::write(repo.join(".gitattributes"), "* filter=slow\n").unwrap();
    git(&repo, &["add", ".gitattributes"]);
    git(&repo, &["commit", "-q", "-m", "slow checkout"]);
    // Only the first checkout is slow.
    let filter = format!(
        "if mkdir '{}' 2>/dev/null; then exec sleep 60; else cat; fi",
        dir.path().join("stuck").display()
    );
    git(&repo, &["config", "filter.slow.smudge", &filter]);
    let slow = run_until_stuck("runs_do_not_wait_for_each_others_checkout", &dir);

    let started = Instant::now();
    let workspace = create(dir.path(), 0);

    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("README.md")).unwrap(),
        "base readme\n"
    );
    kill(slow);
}
