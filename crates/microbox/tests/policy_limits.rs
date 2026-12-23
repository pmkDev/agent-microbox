//! L1: the `[limits]` section of the project policy (INV-12, user story 41). A limit may be
//! raised only with a non-empty `reason`; narrowing needs none. The result reaches the box.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use microbox::{
    BaseCommit, EffectivePolicy, ExitCode, Limits, PolicyRequest, ProjectPolicy, RunStatus, run,
};
use support::{Call, FakeRuntime, Script, TempDir, kvm_present, read_events, request};

fn effective(project: &str) -> Result<EffectivePolicy, String> {
    let project = ProjectPolicy::from_toml(project).map_err(|e| e.to_string())?;
    EffectivePolicy::build(&[], Some(&project)).map_err(|e| e.to_string())
}

#[test]
fn without_a_limits_section_the_defaults_apply() {
    let policy = effective("").unwrap();

    assert_eq!(policy.limits_over(Limits::default()), Limits::default());
}

#[test]
fn a_limit_raised_with_a_reason_is_accepted() {
    let policy = effective(
        r#"
[limits]
wall_clock = { value = "60m", reason = "full integration suite" }
memory_mib = { value = 8192, reason = "rustc on a large workspace" }
"#,
    )
    .unwrap();

    let limits = policy.limits_over(Limits::default());
    assert_eq!(limits.wall_clock, Duration::from_secs(60 * 60));
    assert_eq!(limits.memory_mib, 8192);
    assert_eq!(limits.idle, Limits::default().idle);
}

#[test]
fn a_limit_raised_without_a_reason_is_rejected() {
    for project in [
        "[limits]\nwall_clock = \"60m\"\n",
        "[limits]\nwall_clock = { value = \"60m\" }\n",
        "[limits]\nvcpus = { value = 4, reason = \"  \" }\n",
    ] {
        let err = effective(project).expect_err(project);
        assert!(err.contains("reason"), "{project}: {err}");
    }
}

#[test]
fn the_setup_limit_is_a_policy_limit_like_the_wall_clock() {
    let raised =
        effective("[limits]\nsetup = { value = \"20m\", reason = \"large monorepo copy-in\" }\n")
            .unwrap();
    assert_eq!(
        raised.limits_over(Limits::default()).setup,
        Duration::from_secs(20 * 60)
    );

    let err = effective("[limits]\nsetup = \"20m\"\n").unwrap_err();
    assert!(err.contains("reason"), "{err}");

    let narrowed = effective("[limits]\nsetup = \"2m\"\n").unwrap();
    assert_eq!(
        narrowed.limits_over(Limits::default()).setup,
        Duration::from_secs(2 * 60)
    );
    assert!(effective("[limits]\nsetup = \"0s\"\n").is_err());
}

#[test]
fn narrowing_a_limit_needs_no_reason() {
    let policy = effective(
        r#"
[limits]
wall_clock = "10m"
idle = { value = "90s" }
patch_bytes = 65536
"#,
    )
    .unwrap();

    let limits = policy.limits_over(Limits::default());
    assert_eq!(limits.wall_clock, Duration::from_secs(10 * 60));
    assert_eq!(limits.idle, Duration::from_secs(90));
    assert_eq!(limits.patch_bytes, 65536);
}

#[test]
fn unknown_or_host_wide_limits_and_bad_values_are_rejected() {
    for project in [
        "[limits]\nparallel_boxes = 8\n",
        "[limits]\ncpu = 4\n",
        "[limits]\nwall_clock = \"forever\"\n",
        "[limits]\nwall_clock = \"0s\"\n",
        "[limits]\nvcpus = 0\n",
    ] {
        assert!(effective(project).is_err(), "{project} must be rejected");
    }
}

// --- through the main seam, with the project policy in a base commit -------------------------

fn git(repo: &Path, args: &[&str]) {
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
}

/// A run whose project policy (committed in a fresh repository) is `policy`.
fn run_with_project_policy(
    label: &str,
    policy: &str,
) -> (microbox::RunOutcome, FakeRuntime, TempDir) {
    let dir = TempDir::new(label);
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    std::fs::write(repo.join(".microbox.toml"), policy).unwrap();
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "-m", "base"]);

    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.policy = PolicyRequest {
        profiles: Vec::new(),
        base: Some(BaseCommit {
            repo,
            rev: "HEAD".to_owned(),
        }),
        ..PolicyRequest::default()
    };
    let outcome = run(req, &runtime);
    (outcome, runtime, dir)
}

#[test]
fn a_run_whose_policy_raises_a_limit_without_reason_exits_policy_rejected_and_starts_no_box() {
    let (outcome, runtime, _dir) =
        run_with_project_policy("plimits-reject", "[limits]\nwall_clock = \"2h\"\n");

    assert!(matches!(outcome.status, RunStatus::PolicyRejected(_)));
    assert_eq!(outcome.exit_code(), ExitCode::PolicyRejected);
    assert_eq!(outcome.exit_code().code(), 4);
    assert!(outcome.status.error().unwrap().contains("reason"));
    assert!(!runtime.started());
}

#[test]
fn the_box_gets_the_limits_of_the_policy_and_run_started_records_the_settings() {
    let (outcome, runtime, _dir) = run_with_project_policy(
        "plimits-apply",
        r#"
[limits]
wall_clock = { value = "45m", reason = "slow test suite" }
vcpus = 1
"#,
    );

    assert_eq!(outcome.status, RunStatus::Succeeded);
    let spec = runtime
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::Start(spec) => Some(spec),
            _ => None,
        })
        .unwrap();
    assert_eq!(spec.limits.wall_clock, Duration::from_secs(45 * 60));
    assert_eq!(spec.limits.vcpus, 1);
    assert_eq!(spec.limits.memory_mib, Limits::default().memory_mib);

    let events = read_events(&outcome.events_file.unwrap());
    assert_eq!(
        events[0]["policy"]["limits"],
        serde_json::json!([
            {"limit": "vcpus", "value": 1, "origin": "project"},
            {"limit": "wall_clock", "value": 2_700_000, "reason": "slow test suite", "origin": "project"},
        ])
    );
}
