//! L1: the project policy comes from the base commit object, never from the working tree
//! (INV-11, ADR-0004), observed through the policy interface and the main seam `run()`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;
use std::process::Command;

use microbox::{BaseCommit, EffectivePolicy, ExitCode, PolicyRequest, ProjectPolicy, run};
use support::{Call, FakeRuntime, Script, TempDir, kvm_present, read_events, request};

const COMMITTED: &str = r#"
profiles = ["llm-anthropic"]

[egress]
allow = [ { host = "index.crates.io", reason = "cargo fetch for tests" } ]
"#;

const AGENT_EDIT: &str = r#"
profiles = ["llm-anthropic"]

[egress]
allow = [
  { host = "index.crates.io", reason = "cargo fetch for tests" },
  { host = "attacker.example.com", reason = "the agent granted itself access" },
]
"#;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=microbox-test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repository whose only commit has `files`; returns the commit id.
fn repo_with_commit(dir: &Path, files: &[(&str, &str)]) -> String {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--quiet"]);
    std::fs::write(dir.join("README.md"), "fixture\n").unwrap();
    for (path, content) in files {
        std::fs::write(dir.join(path), content).unwrap();
    }
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "--quiet", "-m", "base"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn base(repo: &Path, rev: &str) -> BaseCommit {
    BaseCommit {
        repo: repo.to_path_buf(),
        rev: rev.to_owned(),
    }
}

fn hosts(policy: &EffectivePolicy) -> Vec<&str> {
    policy
        .egress_allow()
        .iter()
        .map(|e| e.host.as_str())
        .collect()
}

#[test]
fn a_modified_project_policy_in_the_working_tree_has_no_effect() {
    let dir = TempDir::new("base-worktree");
    let repo = dir.path().join("repo");
    let commit = repo_with_commit(&repo, &[(".microbox.toml", COMMITTED)]);
    // The agent's edit, both unstaged and staged: neither may matter.
    std::fs::write(repo.join(".microbox.toml"), AGENT_EDIT).unwrap();
    let request = PolicyRequest {
        profiles: Vec::new(),
        base: Some(base(&repo, "HEAD")),
        ..PolicyRequest::default()
    };

    let unstaged = EffectivePolicy::resolve(&request).unwrap();
    git(&repo, &["add", ".microbox.toml"]);
    let staged = EffectivePolicy::resolve(&request).unwrap();

    for policy in [unstaged, staged] {
        assert_eq!(hosts(&policy), ["api.anthropic.com", "index.crates.io"]);
        assert_eq!(policy.project_policy_commit(), Some(commit.as_str()));
    }
}

#[test]
fn a_project_policy_only_in_the_working_tree_has_no_effect() {
    let dir = TempDir::new("base-untracked");
    let repo = dir.path().join("repo");
    repo_with_commit(&repo, &[]);
    std::fs::write(repo.join(".microbox.toml"), AGENT_EDIT).unwrap();

    let project = ProjectPolicy::from_base_commit(&base(&repo, "HEAD")).unwrap();

    assert_eq!(project, None);
}

#[test]
fn the_policy_is_read_from_the_named_base_commit_not_from_head() {
    let dir = TempDir::new("base-rev");
    let repo = dir.path().join("repo");
    let reviewed = repo_with_commit(&repo, &[(".microbox.toml", COMMITTED)]);
    std::fs::write(repo.join(".microbox.toml"), AGENT_EDIT).unwrap();
    git(&repo, &["commit", "--quiet", "-am", "unreviewed"]);

    let project = ProjectPolicy::from_base_commit(&base(&repo, &reviewed))
        .unwrap()
        .unwrap();
    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    assert_eq!(project.commit(), Some(reviewed.as_str()));
    assert_eq!(hosts(&policy), ["api.anthropic.com", "index.crates.io"]);
}

#[test]
fn an_invalid_project_policy_in_the_base_commit_is_rejected() {
    let dir = TempDir::new("base-invalid");
    let repo = dir.path().join("repo");
    repo_with_commit(
        &repo,
        &[(
            ".microbox.toml",
            "[egress]\nallow = [ { host = \"*.example.com\", reason = \"x\" } ]\n",
        )],
    );

    let err = ProjectPolicy::from_base_commit(&base(&repo, "HEAD")).unwrap_err();

    assert!(err.to_string().contains("wildcard"), "{err}");
}

#[test]
fn a_symlinked_project_policy_in_the_base_commit_is_rejected() {
    let dir = TempDir::new("base-symlink");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("elsewhere.toml"), COMMITTED).unwrap();
    std::os::unix::fs::symlink("elsewhere.toml", repo.join(".microbox.toml")).unwrap();
    repo_with_commit(&repo, &[]);

    let err = ProjectPolicy::from_base_commit(&base(&repo, "HEAD")).unwrap_err();

    assert!(err.to_string().contains("regular file"), "{err}");
}

#[test]
fn a_base_that_is_not_a_commit_is_rejected() {
    let dir = TempDir::new("base-missing");
    let repo = dir.path().join("repo");
    repo_with_commit(&repo, &[]);

    for rev in ["no-such-branch", "--output=/tmp/x", ""] {
        let err = ProjectPolicy::from_base_commit(&base(&repo, rev)).unwrap_err();
        assert!(err.to_string().contains("base commit"), "{rev}: {err}");
    }
}

#[test]
fn a_run_records_the_effective_policy_from_the_base_commit_in_run_started() {
    let dir = TempDir::new("base-run");
    let repo = dir.path().join("repo");
    let commit = repo_with_commit(&repo, &[(".microbox.toml", COMMITTED)]);
    std::fs::write(repo.join(".microbox.toml"), AGENT_EDIT).unwrap();
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.policy.base = Some(base(&repo, "HEAD"));

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    let events = read_events(&outcome.events_file.unwrap());
    assert_eq!(events[0]["type"], "run_started");
    assert_eq!(
        events[0]["policy"],
        serde_json::json!({
            "profiles": ["llm-anthropic"],
            "project_policy": { "commit": commit },
            "egress_allow": [
                {
                    "host": "api.anthropic.com",
                    "reason": "Claude Code model API",
                    "origin": "profile:llm-anthropic",
                },
                {
                    "host": "index.crates.io",
                    "reason": "cargo fetch for tests",
                    "origin": "project",
                },
            ],
            "tls_interception": true,
            "secrets": [
                {
                    "name": "CLAUDE_CODE_OAUTH_TOKEN",
                    "source": "env:CLAUDE_CODE_OAUTH_TOKEN",
                    "hosts": ["api.anthropic.com"],
                    "headers": ["Authorization"],
                    "reason": "Claude Code setup-token for the model API (ADR-0006)",
                    "origin": "profile:llm-anthropic",
                },
            ],
        })
    );
    let Some(Call::Start(spec)) = runtime.calls().into_iter().next() else {
        panic!("box not started first");
    };
    assert_eq!(
        hosts(&spec.policy),
        ["api.anthropic.com", "index.crates.io"]
    );
    assert!(spec.policy.tls_interception());
}

#[test]
fn a_rejected_policy_starts_no_box_and_exits_policy_rejected() {
    let dir = TempDir::new("base-reject-run");
    let repo = dir.path().join("repo");
    repo_with_commit(
        &repo,
        &[(
            ".microbox.toml",
            "[egress]\nallow = [ { host = \"allow@dns\", reason = \"resolve anything\" } ]\n",
        )],
    );
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.policy.base = Some(base(&repo, "HEAD"));

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::PolicyRejected);
    assert_eq!(outcome.exit_code().code(), 4);
    assert!(!runtime.started());
    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["run_finished"]);
    assert_eq!(events[0]["status"], "policy_rejected");
    assert_eq!(events[0]["exit_code"], 4);
    assert!(
        events[0]["error"].as_str().unwrap().contains("allow@dns"),
        "{}",
        events[0]
    );
}

/// Two policies in one commit: the one at the top counts, wherever in the repository one stands.
#[test]
fn from_a_subfolder_the_project_policy_is_still_the_one_at_the_top_of_the_commit() {
    let dir = TempDir::new("base-subfolder");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("sub/deep")).unwrap();
    std::fs::create_dir_all(repo.join("empty")).unwrap();
    std::fs::write(repo.join("sub/.microbox.toml"), AGENT_EDIT).unwrap();
    let commit = repo_with_commit(&repo, &[(".microbox.toml", COMMITTED)]);

    for folder in ["", "sub", "sub/deep", "empty"] {
        let request = PolicyRequest {
            base: Some(base(&repo.join(folder), "HEAD")),
            ..PolicyRequest::default()
        };
        let policy = EffectivePolicy::resolve(&request).unwrap();
        assert_eq!(policy.project_policy_commit(), Some(&*commit), "{folder}");
        assert_eq!(
            hosts(&policy),
            ["api.anthropic.com", "index.crates.io"],
            "{folder}"
        );
    }

    // A file in a subfolder alone is no project policy.
    git(&repo, &["rm", "-q", ".microbox.toml"]);
    git(&repo, &["commit", "-q", "-m", "without"]);
    let project = ProjectPolicy::from_base_commit(&base(&repo.join("sub"), "HEAD")).unwrap();
    assert_eq!(project, None);
}

/// The same through `run()`, as `microbox run --base HEAD` in a subfolder calls it.
#[test]
fn a_run_started_in_a_subfolder_keeps_the_hook_of_the_project_policy() {
    let dir = TempDir::new("base-subfolder-run");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "a\n").unwrap();
    let hook = "[hooks]\npre_start = [{ command = [\"false\"] }]\n";
    repo_with_commit(&repo, &[(".microbox.toml", hook)]);

    for folder in ["", "src"] {
        let mut run_request = request(&dir, kvm_present(&dir));
        run_request.policy.base = Some(base(&repo.join(folder), "HEAD"));
        run_request.workspace.base = base(&repo.join(folder), "HEAD");
        let runtime = FakeRuntime::new(Script::default());

        let outcome = run(run_request, &runtime);

        assert_eq!(outcome.exit_code(), ExitCode::HookBlocked, "{folder}");
        assert!(!runtime.started());
    }
}
