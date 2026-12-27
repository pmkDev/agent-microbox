//! L1: no agent login state enters a box (INV-24). The workspace copy is scanned on the host
//! before any box starts; the image is scanned by the runtime right after start, before the
//! workspace is copied in and the agent runs. Either finding refuses the run with
//! `login_state_found` (exit 10) and a `login_state_found` event.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};

use microbox::{ExitCode, RunOutcome, RunStatus, run};
use serde_json::Value;
use support::{Call, FakeRuntime, Script, TempDir, git, kvm_present, read_events, request};

/// Commits `files` (path, content) on top of the fixture repository.
fn commit(dir: &TempDir, files: &[(&str, &str)]) {
    let repo = support::fixture_repo(dir);
    for (path, content) in files {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, content).unwrap();
        git(&repo, &["add", "-f", "--", path]);
    }
    git(&repo, &["commit", "-q", "-m", "with files"]);
}

/// Adds a linked worktree of `repo` at `path`.
fn linked_worktree(repo: &Path, path: &Path) -> PathBuf {
    let to = path.to_str().unwrap();
    git(repo, &["worktree", "add", "-q", "--detach", to]);
    path.to_path_buf()
}

fn run_with(dir: &TempDir, script: Script) -> (RunOutcome, FakeRuntime) {
    let runtime = FakeRuntime::new(script);
    let outcome = run(request(dir, kvm_present(dir)), &runtime);
    (outcome, runtime)
}

fn login_state_events(outcome: &RunOutcome) -> Vec<Value> {
    read_events(outcome.events_file.as_ref().unwrap())
        .into_iter()
        .filter(|e| e["type"] == "login_state_found")
        .collect()
}

fn assert_refused_in_workspace(dir: &TempDir, expected: &[&str]) {
    let (outcome, runtime) = run_with(dir, Script::default());
    assert_refused(dir, &outcome, &runtime, expected);
}

/// The run ended for login state at `expected` in the workspace, before a box started.
fn assert_refused(dir: &TempDir, outcome: &RunOutcome, runtime: &FakeRuntime, expected: &[&str]) {
    assert_eq!(outcome.exit_code(), ExitCode::LoginStateFound);
    assert_eq!(outcome.exit_code().code(), 10);
    assert!(
        matches!(&outcome.status, RunStatus::LoginStateFound { location, paths, .. }
            if location.as_str() == "workspace" && paths == expected),
        "{:?}",
        outcome.status
    );
    assert!(
        !runtime.started(),
        "a box started with login state in the workspace"
    );
    let events = login_state_events(outcome);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["location"], "workspace");
    assert_eq!(events[0]["paths"], serde_json::json!(expected));
    assert!(
        !dir.path()
            .join("worktrees")
            .join(outcome.run_id.as_str())
            .exists(),
        "the workspace was not removed"
    );
}

#[test]
fn a_committed_agent_credential_file_refuses_the_run_before_a_box_starts() {
    let dir = TempDir::new("ls-claude");
    commit(&dir, &[(".claude/.credentials.json", "{}\n")]);
    assert_refused_in_workspace(&dir, &[".claude/.credentials.json"]);
}

#[test]
fn login_state_is_found_in_any_directory_of_the_workspace() {
    let dir = TempDir::new("ls-nested");
    commit(
        &dir,
        &[
            ("home/dev/.codex/auth.json", "{}\n"),
            ("ci/.config/gh/hosts.yml", "x\n"),
            ("ci/.anthropic/key", "x\n"),
        ],
    );
    assert_refused_in_workspace(
        &dir,
        &[
            "ci/.anthropic/key",
            "ci/.config/gh/hosts.yml",
            "home/dev/.codex/auth.json",
        ],
    );
}

#[test]
fn a_claude_config_with_an_account_counts_as_login_state() {
    let dir = TempDir::new("ls-claude-json");
    commit(
        &dir,
        &[(
            ".claude.json",
            "{ \"oauthAccount\": { \"emailAddress\": \"x\" } }\n",
        )],
    );
    assert_refused_in_workspace(&dir, &[".claude.json"]);
}

#[test]
fn an_npmrc_with_a_registry_token_counts_as_login_state() {
    let dir = TempDir::new("ls-npmrc");
    commit(
        &dir,
        &[(".npmrc", "//registry.example/:_authToken=${NPM_TOKEN}\n")],
    );
    assert_refused_in_workspace(&dir, &[".npmrc"]);
}

#[test]
fn a_link_named_like_a_credential_file_counts_as_login_state() {
    let dir = TempDir::new("ls-link");
    let repo = support::fixture_repo(&dir);
    std::os::unix::fs::symlink("/nonexistent", repo.join(".netrc")).unwrap();
    git(&repo, &["add", "-f", "--", ".netrc"]);
    git(&repo, &["commit", "-q", "-m", "link"]);
    assert_refused_in_workspace(&dir, &[".netrc"]);
}

#[test]
fn a_credential_directory_as_the_repository_refuses_the_run() {
    // The worktree has another name than the repository it comes from.
    let dir = TempDir::new("ls-repo-name");
    commit(&dir, &[("credentials", "dummy-secret-0000\n")]);
    let mut req = request(&dir, kvm_present(&dir));
    let repo = dir.path().join(".aws");
    std::fs::rename(&req.workspace.base.repo, &repo).unwrap();
    std::os::unix::fs::symlink(&repo, dir.path().join("link")).unwrap();
    let bare = dir.path().join("bare/.aws");
    let (from, to) = (repo.to_str().unwrap(), bare.to_str().unwrap());
    git(dir.path(), &["clone", "-q", "--bare", from, to]);
    // The caller may also name a directory in the repository, or a link to it.
    for named in [
        repo.clone(),
        repo.join("src"),
        dir.path().join("link"),
        bare,
    ] {
        req.workspace.base.repo = named;
        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(req.clone(), &runtime);
        assert_refused(&dir, &outcome, &runtime, &["credentials"]);
    }
}

#[test]
fn a_credential_directory_named_by_its_git_directory_or_a_linked_worktree_refuses_the_run() {
    let dir = TempDir::new("ls-common-dir");
    commit(&dir, &[("credentials", "dummy-secret-0000\n")]);
    let mut req = request(&dir, kvm_present(&dir));
    let repo = dir.path().join(".aws");
    std::fs::rename(&req.workspace.base.repo, &repo).unwrap();
    let linked = linked_worktree(&repo, &dir.path().join("linked"));
    std::os::unix::fs::symlink(repo.join(".git"), dir.path().join("link")).unwrap();
    for named in [
        repo.join(".git"),
        repo.join(".git/objects"),
        dir.path().join("link"),
        linked.clone(),
        linked.join("src"),
    ] {
        req.workspace.base.repo = named;
        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(req.clone(), &runtime);
        assert_refused(&dir, &outcome, &runtime, &["credentials"]);
    }
}

#[test]
fn a_submodule_that_is_a_credential_directory_refuses_the_run_from_its_linked_worktree() {
    // The submodule has another name than its directory, so only its git configuration says where
    // its files belong.
    let dir = TempDir::new("ls-submodule");
    commit(&dir, &[("credentials", "dummy-secret-0000\n")]);
    let mut req = request(&dir, kvm_present(&dir));
    let outer = dir.path().join("outer");
    let source = req.workspace.base.repo.to_str().unwrap();
    git(dir.path(), &["init", "-q", outer.to_str().unwrap()]);
    let allow = "protocol.file.allow=always";
    git(
        &outer,
        &[
            "-c",
            allow,
            "submodule",
            "--quiet",
            "add",
            "--name",
            "plain",
            source,
            ".aws",
        ],
    );
    req.workspace.base.repo = linked_worktree(&outer.join(".aws"), &dir.path().join("linked"));
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);
    assert_refused(&dir, &outcome, &runtime, &["credentials"]);
}

#[test]
fn a_linked_worktree_that_is_a_credential_directory_refuses_the_run() {
    // Nothing in the path of the repository it belongs to says so.
    let dir = TempDir::new("ls-linked");
    commit(&dir, &[("credentials", "dummy-secret-0000\n")]);
    let mut req = request(&dir, kvm_present(&dir));
    req.workspace.base.repo =
        linked_worktree(&req.workspace.base.repo, &dir.path().join("home/.aws"));
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);
    assert_refused(&dir, &outcome, &runtime, &["credentials"]);
}

#[test]
fn an_ordinary_repository_runs_whichever_way_it_is_named() {
    // `credentials` is login state only in a directory `.aws`.
    let dir = TempDir::new("ls-ordinary");
    commit(&dir, &[("credentials", "how to log in\n")]);
    let mut req = request(&dir, kvm_present(&dir));
    let repo = req.workspace.base.repo.clone();
    let bare = dir.path().join("bare.git");
    let (from, to) = (repo.to_str().unwrap(), bare.to_str().unwrap());
    git(dir.path(), &["clone", "-q", "--bare", from, to]);
    for named in [
        repo.clone(),
        repo.join(".git"),
        linked_worktree(&repo, &dir.path().join("linked")),
        linked_worktree(&bare, &dir.path().join("linked-to-bare")),
        bare,
    ] {
        req.workspace.base.repo = named.clone();
        let outcome = run(req.clone(), &FakeRuntime::new(Script::default()));
        assert_eq!(
            outcome.status,
            RunStatus::Succeeded,
            "{}: {:?}",
            named.display(),
            outcome.status
        );
    }
}

#[test]
fn a_repository_below_a_directory_of_login_state_is_told_which_one() {
    // Every file is refused there, whatever it is called. Without the directory, a list of
    // ordinary source files says nothing about the reason.
    let dir = TempDir::new("ls-below");
    let mut req = request(&dir, kvm_present(&dir));
    let repo = dir.path().join(".config/anthropic/work");
    std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
    std::fs::rename(&req.workspace.base.repo, &repo).unwrap();
    let linked = linked_worktree(&repo, &dir.path().join("linked"));
    for named in [repo, linked] {
        req.workspace.base.repo = named;
        let outcome = run(req.clone(), &FakeRuntime::new(Script::default()));

        assert_eq!(outcome.exit_code(), ExitCode::LoginStateFound);
        let error = outcome.status.error().unwrap();
        assert!(
            error.contains("leads through `.config/anthropic`"),
            "{error}"
        );
    }
}

#[test]
fn configs_without_account_data_and_lookalike_names_are_fine() {
    let dir = TempDir::new("ls-clean");
    commit(
        &dir,
        &[
            (".claude.json", "{ \"theme\": \"dark\" }\n"),
            (".npmrc", "registry=https://registry.example/\n"),
            ("docs/.claude/settings.json", "{}\n"),
            ("credentials.json.md", "how to log in\n"),
        ],
    );

    let (outcome, _) = run_with(&dir, Script::default());

    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
    assert!(login_state_events(&outcome).is_empty());
}

#[test]
fn login_state_in_the_image_refuses_the_run_before_the_workspace_goes_in() {
    let dir = TempDir::new("ls-image");
    let (outcome, runtime) = run_with(
        &dir,
        Script {
            login_state: Ok(vec!["/root/.claude/.credentials.json".to_owned()]),
            ..Script::default()
        },
    );

    assert_eq!(outcome.exit_code(), ExitCode::LoginStateFound);
    assert!(
        matches!(&outcome.status, RunStatus::LoginStateFound { location, paths, .. }
            if location.as_str() == "image" && paths == &["/root/.claude/.credentials.json"]),
        "{:?}",
        outcome.status
    );
    let calls = runtime.calls();
    assert!(matches!(calls[0], Call::Start(_)));
    assert_eq!(calls[1], Call::LoginState);
    assert!(
        !calls.contains(&Call::CopyIn),
        "the workspace went into the box"
    );
    assert!(!calls.iter().any(|c| matches!(c, Call::Exec(_))));
    assert!(runtime.destroyed(), "the box was not destroyed");
    let events = login_state_events(&outcome);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["location"], "image");
}

#[test]
fn an_image_that_cannot_be_scanned_fails_the_run_closed() {
    let dir = TempDir::new("ls-image-err");
    let (outcome, runtime) = run_with(
        &dir,
        Script {
            login_state: Err("scan failed".to_owned()),
            ..Script::default()
        },
    );

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("scan failed"));
    assert!(!runtime.calls().contains(&Call::CopyIn));
    assert!(runtime.destroyed());
}

#[test]
fn the_login_state_rules_match_the_image_check_script() {
    // images/check-no-login-state.sh checks images at build time; the run checks the same
    // files and directories at run time.
    let script = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images/check-no-login-state.sh"),
    )
    .unwrap();
    for file in microbox::LOGIN_STATE_FILES {
        let escaped = file.replace('.', "\\.");
        assert!(script.contains(&escaped), "{file} not in the image check");
    }
    for dir in microbox::LOGIN_STATE_DIRS {
        let escaped = format!("{}/[^/]+", dir.replace('.', "\\."));
        assert!(script.contains(&escaped), "{dir}/ not in the image check");
    }
}
