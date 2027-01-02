//! L1 with real git: runs on one repository start and end at the same time, and every one of them
//! gets its workspace. A checkout is a git directory of its own, so runs share nothing that they
//! write, and the repository stays as it was.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::Workspace;
use support::{TempDir, fixture_repo, list_tree};

#[test]
fn runs_that_start_and_end_at_the_same_time_all_get_their_workspace() {
    let dir = TempDir::new("pc-start");
    let repo = fixture_repo(&dir);
    let before = list_tree(&repo.join(".git"));

    std::thread::scope(|threads| {
        for run in 0..4 {
            let (dir, repo) = (dir.path(), &repo);
            threads.spawn(move || {
                for round in 0..10 {
                    let path = dir.join(format!("wt-{run}-{round}"));
                    let workspace = Workspace::create(repo, "HEAD", &path).unwrap();
                    workspace.remove().unwrap();
                }
            });
        }
    });

    assert_eq!(list_tree(&repo.join(".git")), before);
}

/// What killed runs of older releases, or a killed `git worktree add` of the user, can leave.
#[test]
fn an_unfinished_entry_in_the_repository_does_not_matter() {
    let dir = TempDir::new("pc-half");
    let repo = fixture_repo(&dir);
    let half = repo.join(".git/worktrees/20261224T081855Z-c23353ff942a102d");
    std::fs::create_dir_all(&half).unwrap();
    std::fs::write(half.join("locked"), "initializing").unwrap();
    std::fs::write(half.join("gitdir"), "/nonexistent/wt/.git\n").unwrap();
    std::fs::write(half.join("commondir"), "").unwrap();

    let workspace = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();

    assert_eq!(
        std::fs::read_to_string(workspace.path().join("README.md")).unwrap(),
        "base readme\n"
    );
    assert_eq!(list_tree(&half), ["commondir", "gitdir", "locked"]);
}
