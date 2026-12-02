//! L2 smoke tests of the real `microbox` process on a host with KVM, the microsandbox runtime
//! and `cosign`: one run per documented exit code that a run can end with there, each checked
//! through its `--json` summary and event file. Fails without KVM (INV-01).
//!
//! Exit codes covered elsewhere: 1 (`internal_error`), 2 (`usage`) and 3 (`preflight_failed`,
//! impossible on a KVM host with the pinned runtime) by the L1 binary tests in `tests/cli.rs`;
//! 6 (`patch_rejected`) by `tests/malicious_agent.rs`. CI: the `binary-l2` job of
//! `.github/workflows/l2.yml`.
//! Run: `cargo test -p microbox-cli --features l2 --test binary_l2 -- --test-threads=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
mod l2_support;

use std::process::Command;

use l2_support::{
    Dir, IMAGE, box_records, events, microbox_run, of_type, repo, summary, worktree_of,
};

/// A run in a fixture repository with `files` committed; `with_base` makes the run read the
/// project policy from the base commit (`--base HEAD`).
fn run_in(
    dir: &Dir,
    files: &[(&str, &str)],
    task: &str,
    image: &str,
    with_base: bool,
) -> (std::path::PathBuf, std::process::Output) {
    let repo = repo(dir, files);
    let mut args = vec!["--task", task];
    if with_base {
        args.extend(["--base", "HEAD"]);
    }
    let output = microbox_run(dir, &repo, image, &args, &[]);
    (repo, output)
}

#[test]
fn exit_0_success_hands_back_a_patch_and_events_and_stop_read_the_host() {
    let dir = Dir::new("exit-0");
    let (repo, output) = run_in(&dir, &[], "echo changed > README.md", IMAGE, false);
    let summary = summary(&output, (0, "succeeded"));

    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+changed"), "{patch}");
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "base readme\n"
    );
    assert!(!worktree_of(&summary).exists());
    assert!(box_records(&dir).is_empty());

    let events = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["events", summary["run_id"].as_str().unwrap()])
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(events.status.code(), Some(0), "{events:?}");
    let report: serde_json::Value = serde_json::from_slice(&events.stdout).unwrap();
    assert_eq!(report["run_id"], summary["run_id"]);

    let stop = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["stop", "--all", "--json"])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .output()
        .unwrap();
    assert_eq!(stop.status.code(), Some(0), "{stop:?}");
    let report: serde_json::Value = serde_json::from_slice(&stop.stdout).unwrap();
    assert_eq!(report["stopped"], serde_json::json!([]));
    assert_eq!(report["failed"], serde_json::json!([]));
}

#[test]
fn exit_4_policy_rejected_for_a_wildcard_in_the_project_policy() {
    let dir = Dir::new("exit-4");
    let policy = "[egress]\nallow = [{ host = \"*.example.org\", reason = \"wildcard\" }]\n";
    let (_, output) = run_in(&dir, &[(".microbox.toml", policy)], "true", IMAGE, true);
    let summary = summary(&output, (4, "policy_rejected"));
    let events = events(&summary);
    assert!(of_type(&events, "run_started").is_empty(), "{events:?}");
}

#[test]
fn exit_5_limit_reached_when_the_project_policy_narrows_the_wall_clock() {
    let dir = Dir::new("exit-5");
    let policy = "[limits]\nwall_clock = \"20s\"\n";
    let (_, output) = run_in(
        &dir,
        &[(".microbox.toml", policy)],
        "sleep 600",
        IMAGE,
        true,
    );
    let summary = summary(&output, (5, "limit_reached"));
    let events = events(&summary);
    let limit = of_type(&events, "limit_reached");
    assert_eq!(limit.len(), 1, "{events:?}");
    assert_eq!(limit[0]["limit"], "wall_clock");
    assert_eq!(limit[0]["limit_ms"], 20_000);
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_7_agent_failed_keeps_the_agent_exit_code_and_yields_no_patch() {
    let dir = Dir::new("exit-7");
    let (_, output) = run_in(&dir, &[], "echo x > README.md; exit 3", IMAGE, false);
    let summary = summary(&output, (7, "agent_failed"));
    assert!(
        summary["error"].as_str().unwrap().ends_with("code 3"),
        "{summary}"
    );
}

#[test]
fn exit_8_hook_blocked_when_a_pre_start_hook_fails() {
    let dir = Dir::new("exit-8");
    let policy = "[hooks]\npre_start = [{ command = [\"false\"] }]\n";
    let (_, output) = run_in(&dir, &[(".microbox.toml", policy)], "true", IMAGE, true);
    let summary = summary(&output, (8, "hook_blocked"));
    let events = events(&summary);
    let hooks = of_type(&events, "hook_result");
    assert_eq!(hooks.len(), 1, "{events:?}");
    assert_eq!(hooks[0]["hook"], "pre-start");
    assert_eq!(hooks[0]["result"], "failed");
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_9_image_rejected_for_an_image_without_a_pinned_digest() {
    let dir = Dir::new("exit-9");
    let (_, output) = run_in(&dir, &[], "true", "no-such-image", false);
    let summary = summary(&output, (9, "image_rejected"));
    let events = events(&summary);
    let rejected = of_type(&events, "image_rejected");
    assert_eq!(rejected.len(), 1, "{events:?}");
    assert_eq!(rejected[0]["image"], "no-such-image");
}

#[test]
fn exit_10_login_state_found_in_the_workspace() {
    let dir = Dir::new("exit-10");
    let (_, output) = run_in(
        &dir,
        &[(
            ".git-credentials",
            "https://user:dummy-secret-0000@example.invalid\n",
        )],
        "true",
        IMAGE,
        false,
    );
    let summary = summary(&output, (10, "login_state_found"));
    let events = events(&summary);
    let found = of_type(&events, "login_state_found");
    assert_eq!(found.len(), 1, "{events:?}");
    assert_eq!(found[0]["location"], "workspace");
    assert_eq!(found[0]["paths"], serde_json::json!([".git-credentials"]));
    assert!(box_records(&dir).is_empty());
}
