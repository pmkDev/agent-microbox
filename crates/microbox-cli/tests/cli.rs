//! L1 smoke tests of the `microbox` binary: argument handling, exit codes and `--json`.
//!
//! L1 runs on hosts without usable KVM (the CI runner does not open `/dev/kvm` to its user, and
//! has no microsandbox runtime), so every `run` ends in preflight with `preflight_failed` and no
//! box starts. Runs that boot boxes are L2 (`crates/microbox-microsandbox/tests/run_l2.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../microbox/tests/support/quiet_git.rs"]
mod quiet_git;

use std::path::PathBuf;
use std::process::{Command, Output};

use quiet_git::quiet_git;

fn microbox(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(args)
        .output()
        .unwrap()
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("microbox-cli-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn run_with_json_prints_a_machine_readable_summary_and_exits_preflight_failed() {
    let dir = temp_dir("json");
    let events = dir.join("events");

    let out = microbox(&[
        "run",
        "--task",
        "echo hello",
        "--events-dir",
        events.to_str().unwrap(),
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let summary: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(summary["status"], "preflight_failed");
    assert_eq!(summary["exit_code"], 3);
    let events_file = PathBuf::from(summary["events_file"].as_str().unwrap());
    assert!(events_file.starts_with(&events), "{events_file:?}");
    assert!(events_file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_without_json_explains_the_failure_on_stderr() {
    let dir = temp_dir("human");

    let out = microbox(&[
        "run",
        "--task",
        "echo hello",
        "--events-dir",
        dir.to_str().unwrap(),
    ]);

    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("preflight failed"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_without_a_writable_event_file_is_an_internal_error_and_starts_nothing() {
    let dir = temp_dir("internal-error");
    // The events directory is a regular file: the event file cannot be created, which is
    // checked before anything else (so this needs no KVM).
    let events = dir.join("events");
    std::fs::write(&events, "not a directory\n").unwrap();

    let out = microbox(&[
        "run",
        "--task",
        "echo hello",
        "--events-dir",
        events.to_str().unwrap(),
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["status"], "internal_error");
    assert_eq!(summary["exit_code"], 1);
    assert!(summary["events_file"].is_null(), "{summary}");
    assert!(summary["patch_file"].is_null(), "{summary}");
    assert!(summary["error"].is_string(), "{summary}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_command_is_a_usage_error() {
    let out = microbox(&["frobnicate"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn an_unknown_option_is_a_usage_error() {
    let out = microbox(&["run", "--task", "x", "--no-kvm"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_malformed_secret_source_is_a_usage_error_that_does_not_echo_it() {
    for spec in [
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN=dummy-secret-0000",
    ] {
        let out = microbox(&["run", "--task", "x", "--secret-source", spec]);
        assert_eq!(out.status.code(), Some(2), "{spec}: {out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("--secret-source") || stderr.contains("source"),
            "{stderr}"
        );
        assert!(!stderr.contains("dummy-secret-0000"), "{stderr}");
    }
}

#[test]
fn an_unknown_profile_is_a_usage_error() {
    let out = microbox(&["run", "--task", "x", "--profile", "everything"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("unknown profile")
    );
}

#[test]
fn amp_forwarder_is_listed_in_the_help_and_selectable_with_profile() {
    let help = String::from_utf8(microbox(&["--help"]).stdout).unwrap();
    assert!(help.contains("amp-forwarder"), "{help}");

    let dir = temp_dir("amp-forwarder");
    let out = microbox(&[
        "run",
        "--task",
        "x",
        "--profile",
        "amp-forwarder",
        "--events-dir",
        dir.to_str().unwrap(),
        "--json",
    ]);

    // Accepted (not a usage error); the run ends in preflight, after `run_started`.
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let events = std::fs::read_to_string(summary["events_file"].as_str().unwrap()).unwrap();
    let started: serde_json::Value = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|event| event["type"] == "run_started")
        .expect("run_started");
    assert_eq!(
        started["policy"]["profiles"],
        serde_json::json!(["amp-forwarder"])
    );
    assert_eq!(started["policy"]["host_service"]["port"], 8443);
    assert_eq!(started["policy"]["egress_allow"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_toolchain_version_that_is_not_pinned_ends_the_run_and_names_the_available_ones() {
    let dir = temp_dir("toolchain");
    let events = dir.to_str().unwrap();

    let toolchain = ["--toolchain", "python@0.0.1", "--events-dir", events];
    let out = microbox(&[&["run", "--task", "x", "--json"], &toolchain[..]].concat());

    assert_eq!(out.status.code(), Some(11), "{out:?}");
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["status"], "toolchain_rejected");
    let error = summary["error"].as_str().unwrap();
    assert!(error.contains("`python@0.0.1`"), "{error}");
    assert!(error.contains("(available: "), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_toolchain_without_an_exact_version_or_named_twice_is_a_usage_error() {
    for toolchains in [
        &["--toolchain", "python"][..],
        &["--toolchain", "python@>=3.13"],
        &["--toolchain", "ghcr.io/a/b@sha256:00"],
        &[
            "--toolchain",
            "python@3.13.18",
            "--toolchain",
            "python@3.12.1",
        ],
        &["--toolchain"],
    ] {
        let out = microbox(&[&["run", "--task", "x"], toolchains].concat());
        assert_eq!(out.status.code(), Some(2), "{toolchains:?}: {out:?}");
    }
}

#[test]
fn a_packages_option_without_a_folder_or_given_twice_is_a_usage_error() {
    for packages in [
        &["--packages"][..],
        &["--packages", ""],
        &["--packages", "a", "--packages", "b"],
    ] {
        let out = microbox(&[&["run", "--task", "x"], packages].concat());
        assert_eq!(out.status.code(), Some(2), "{packages:?}: {out:?}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("`--packages`"), "{error}");
        assert!(!error.contains("unknown option"), "{error}");
    }
}

#[test]
fn a_base_that_is_not_a_commit_is_a_policy_rejection() {
    let dir = temp_dir("policy-rejected");

    let out = microbox(&[
        "run",
        "--task",
        "x",
        "--profile",
        "llm-anthropic",
        "--base",
        "no-such-branch-for-microbox-tests",
        "--events-dir",
        dir.to_str().unwrap(),
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["status"], "policy_rejected");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs `microbox` with `CI` set to `ci`, or removed.
fn microbox_ci(args: &[&str], ci: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_microbox"));
    command.args(args).env_remove("CI");
    if let Some(value) = ci {
        command.env("CI", value);
    }
    command.output().unwrap()
}

#[test]
fn a_dev_image_is_refused_when_ci_is_set() {
    let dir = temp_dir("dev-image-ci");

    let out = microbox_ci(
        &[
            "run",
            "--task",
            "x",
            "--dev-image",
            "microbox-claude:dev",
            "--events-dir",
            dir.to_str().unwrap(),
            "--json",
        ],
        Some("true"),
    );

    assert_eq!(out.status.code(), Some(9), "{out:?}");
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["status"], "image_rejected");
    assert!(
        summary["error"].as_str().unwrap().contains("CI"),
        "{summary}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dev_image_outside_ci_warns_loudly() {
    let dir = temp_dir("dev-image-warn");

    let out = microbox_ci(
        &[
            "run",
            "--task",
            "x",
            "--dev-image",
            "microbox-claude:dev",
            "--events-dir",
            dir.to_str().unwrap(),
        ],
        None,
    );

    // Without usable KVM the run itself ends at preflight.
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("WARNING"), "{stderr}");
    assert!(stderr.contains("microbox-claude:dev"), "{stderr}");
    assert!(stderr.contains("NOT verified"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn image_options_that_conflict_or_look_like_options_are_usage_errors() {
    for args in [
        &[
            "run",
            "--task",
            "x",
            "--image",
            "microbox-claude",
            "--dev-image",
            "a:dev",
        ][..],
        &["run", "--task", "x", "--dev-image", "--json"][..],
        &["run", "--task", "x", "--dev-image", ""][..],
        &["run", "--task", "x", "--image", ""][..],
    ] {
        let out = microbox_ci(args, None);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }
}

#[test]
fn run_without_a_task_is_a_usage_error() {
    let out = microbox(&["run"]);
    assert_eq!(out.status.code(), Some(2));
}

const EVENTS_RUN: &str = "20261201T221500Z-3f9a0c1d2e4b5a69";

/// An event file as a run writes it: two DNS denials of one name, one TCP denial, an allowed
/// connection.
fn write_event_file(dir: &std::path::Path) -> PathBuf {
    let envelope =
        format!(r#""schema_version":1,"run_id":"{EVENTS_RUN}","ts":"2026-12-01T22:15:00.123Z""#);
    let lines = [
        r#""type":"run_started","policy":{"profiles":["offline"],"project_policy":null,"egress_allow":[],"tls_interception":false}"#,
        r#""type":"denial","kind":"dns","destination":"example.com","observed_at":"2026-12-01T22:06:12.993331Z""#,
        r#""type":"denial","kind":"tcp","destination":"1.1.1.1","ip":"1.1.1.1","port":22,"observed_at":"2026-12-01T21:56:41.555609Z""#,
        r#""type":"denial","kind":"dns","destination":"example.com","observed_at":"2026-12-01T22:06:13.309610Z""#,
        r#""type":"egress_allowed","destination":"example.org","ip":"104.20.26.136","port":443,"observed_at":"2026-12-01T22:06:13.121607Z""#,
        r#""type":"run_finished","status":"succeeded","exit_code":0,"duration_ms":2"#,
    ];
    let text: String = lines
        .iter()
        .map(|body| format!("{{{envelope},{body}}}\n"))
        .collect();
    let file = dir.join(format!("{EVENTS_RUN}.jsonl"));
    std::fs::write(&file, text).unwrap();
    file
}

#[test]
fn events_with_json_filters_by_type_and_groups_denials_by_destination() {
    let dir = temp_dir("events-json");
    write_event_file(&dir);

    let out = microbox(&[
        "events",
        EVENTS_RUN,
        "--events-dir",
        dir.to_str().unwrap(),
        "--type",
        "denial",
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["run_id"], EVENTS_RUN);
    assert_eq!(report["events"].as_array().unwrap().len(), 3);
    assert_eq!(
        report["denials_by_destination"],
        serde_json::json!([
            {"destination": "example.com", "kinds": ["dns"], "count": 2},
            {"destination": "1.1.1.1", "kinds": ["tcp"], "count": 1},
        ])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_accepts_the_path_of_an_event_file_and_several_types() {
    let dir = temp_dir("events-path");
    let file = write_event_file(&dir);

    let out = microbox(&[
        "events",
        file.to_str().unwrap(),
        "--type",
        "egress_allowed",
        "--type",
        "run_finished",
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let types: Vec<&str> = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["egress_allowed", "run_finished"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_without_json_prints_the_denial_table() {
    let dir = temp_dir("events-human");
    write_event_file(&dir);

    let out = microbox(&["events", EVENTS_RUN, "--events-dir", dir.to_str().unwrap()]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("denials by destination"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_of_an_unknown_run_is_a_usage_error() {
    let dir = temp_dir("events-unknown");

    let out = microbox(&[
        "events",
        "no-such-run",
        "--events-dir",
        dir.to_str().unwrap(),
    ]);

    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_of_a_corrupt_event_file_is_an_internal_error() {
    let dir = temp_dir("events-corrupt");
    std::fs::write(dir.join(format!("{EVENTS_RUN}.jsonl")), "not json\n").unwrap();

    let out = microbox(&["events", EVENTS_RUN, "--events-dir", dir.to_str().unwrap()]);

    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_without_a_run_is_a_usage_error() {
    let out = microbox(&["events"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn stop_all_on_a_host_without_boxes_succeeds_and_reports_nothing_stopped() {
    let dir = temp_dir("stop-empty");

    let out = microbox(&[
        "stop",
        "--all",
        "--state-dir",
        dir.join("state").to_str().unwrap(),
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let summary: serde_json::Value =
        serde_json::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert_eq!(summary["stopped"], serde_json::json!([]));
    assert_eq!(summary["failed"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stop_without_all_is_a_usage_error() {
    let out = microbox(&["stop"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn help_exits_successfully() {
    let out = microbox(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("microbox run")
    );
}

#[test]
fn version_prints_the_version() {
    let out = microbox(&["--version"]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("microbox {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[test]
fn version_with_json_prints_one_object() {
    let out = microbox(&["--version", "--json"]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let version: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        version,
        serde_json::json!({"schema_version": 1, "version": env!("CARGO_PKG_VERSION")})
    );
}

#[test]
fn version_takes_no_other_argument_and_the_help_names_it() {
    let out = microbox(&["--version", "--verbose"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");

    let out = microbox(&["--version", "--json", "--verbose"]);
    json_error(&out, 2, "usage");

    let help = String::from_utf8(microbox(&["--help"]).stdout).unwrap();
    assert!(help.contains("microbox --version [--json]"), "{help}");
}

/// The one-line JSON error object `--json` prints when a command fails before it has a result
/// of its own (documented in docs/configuration.md, "Errors with `--json`").
fn json_error(out: &Output, code: i32, status: &str) -> serde_json::Value {
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    let stdout = String::from_utf8(out.stdout.clone()).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let error: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(error["schema_version"], 1, "{error}");
    assert_eq!(error["status"], status, "{error}");
    assert_eq!(error["exit_code"], code, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{error}"
    );
    error
}

#[test]
fn a_usage_error_with_json_prints_the_error_object() {
    for args in [
        &["run", "--json", "--no-such-option"][..],
        &["run", "--json"][..],
        &["stop", "--json"][..],
        &["events", "--json"][..],
        &["no-such-command", "--json"][..],
    ] {
        let out = microbox(args);
        let error = json_error(&out, 2, "usage");
        assert!(
            !String::from_utf8(out.stdout).unwrap().contains("Usage:"),
            "{args:?}: {error}"
        );
    }
}

#[test]
fn a_missing_state_dir_with_json_prints_the_error_object() {
    for args in [
        &["run", "--task", "echo hello", "--json"][..],
        &["stop", "--all", "--json"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_microbox"))
            .args(args)
            .env_remove("HOME")
            .env_remove("XDG_STATE_HOME")
            .output()
            .unwrap();
        let error = json_error(&out, 2, "usage");
        assert!(
            error["error"].as_str().unwrap().contains("state directory"),
            "{args:?}: {error}"
        );
    }
}

#[test]
fn events_errors_with_json_print_the_error_object() {
    let dir = temp_dir("events-json-errors");
    let unknown = microbox(&[
        "events",
        "no-such-run",
        "--events-dir",
        dir.to_str().unwrap(),
        "--json",
    ]);
    json_error(&unknown, 2, "usage");

    std::fs::write(dir.join(format!("{EVENTS_RUN}.jsonl")), "not json\n").unwrap();
    let corrupt = microbox(&[
        "events",
        EVENTS_RUN,
        "--events-dir",
        dir.to_str().unwrap(),
        "--json",
    ]);
    json_error(&corrupt, 1, "internal_error");

    // The event file is a directory: it exists but cannot be read.
    let unreadable = dir.join("unreadable");
    std::fs::create_dir_all(unreadable.join(format!("{EVENTS_RUN}.jsonl"))).unwrap();
    let out = microbox(&[
        "events",
        EVENTS_RUN,
        "--events-dir",
        unreadable.to_str().unwrap(),
        "--json",
    ]);
    json_error(&out, 1, "internal_error");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn store_options_that_make_no_sense_are_usage_errors() {
    for args in [
        &["run", "--task", "x", "--store"][..],
        &["run", "--task", "x", "--store", ""],
        &["run", "--task", "x", "--store", "a", "--store", "b"],
        // A dev image has no signature that a store could keep.
        &["run", "--task", "x", "--store", "a", "--dev-image", "local"],
        &["fetch", "--image", "microbox-claude"],
        &["fetch", "--store", "a"],
        &["fetch", "--store", "a", "--toolchain", "python"],
        &[
            "fetch",
            "--store",
            "a",
            "--image",
            "microbox-claude",
            "--base",
            "HEAD",
        ],
    ] {
        let out = microbox(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }
}

#[test]
fn fetch_names_the_pinned_images_and_toolchains_and_downloads_nothing_for_an_unknown_one() {
    let dir = temp_dir("fetch-unknown");
    let store = dir.join("store");
    for (unknown, code, status, known) in [
        (
            ["--image", "no-such-image"],
            9,
            "image_rejected",
            "microbox-claude",
        ),
        (
            ["--toolchain", "python@0.0.1"],
            11,
            "toolchain_rejected",
            "python@3",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_microbox"))
            .args(["fetch", "--json", "--image", "microbox-base"])
            .args(unknown)
            .arg("--store")
            .arg(&store)
            .output()
            .unwrap();
        let error = json_error(&out, code, status);
        assert!(error["error"].as_str().unwrap().contains(known), "{error}");
        assert!(!store.exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

const BRANCH_PATCH: &str = "\
diff --git a/README.md b/README.md
index 422c2b7..0f7bc76 100644
--- a/README.md
+++ b/README.md
@@ -1 +1 @@
-base
+changed
";

/// A repository without an identity of its own, below a home directory, and in it the record and
/// the patch of a run as `microbox run` writes them.
struct BranchFixture {
    dir: PathBuf,
    base: String,
}

impl BranchFixture {
    fn new(label: &str) -> Self {
        let dir = temp_dir(label);
        let mut fixture = Self {
            base: String::new(),
            dir,
        };
        std::fs::create_dir_all(fixture.repo().join(".microbox-runs")).unwrap();
        std::fs::create_dir(fixture.dir.join("home")).unwrap();
        fixture.git(&["init", "-q"]);
        std::fs::write(fixture.repo().join("README.md"), "base\n").unwrap();
        fixture.git(&["add", "README.md"]);
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
        fixture.git(&[&identity[..], &["commit", "-q", "-m", "base"]].concat());
        fixture.base = fixture.git(&["rev-parse", "HEAD"]);
        fixture.write_record(&fixture.repo().join(".git").canonicalize().unwrap());
        std::fs::write(
            fixture.results().join(format!("{EVENTS_RUN}.patch")),
            BRANCH_PATCH,
        )
        .unwrap();
        fixture
    }

    fn repo(&self) -> PathBuf {
        self.dir.join("repo")
    }

    /// Where `microbox run` writes without `--events-dir`.
    fn results(&self) -> PathBuf {
        self.repo().join(".microbox-runs")
    }

    fn write_record(&self, git_dir: &std::path::Path) {
        let envelope = format!(
            r#""schema_version":1,"run_id":"{EVENTS_RUN}","ts":"2026-12-01T22:15:00.123Z""#
        );
        let lines = [
            r#""type":"run_started","policy":{"profiles":["offline"]}"#.to_owned(),
            format!(
                r#""type":"workspace_created","repository":"{}","base_commit":"{}""#,
                git_dir.display(),
                self.base
            ),
            r#""type":"run_finished","status":"succeeded","exit_code":0,"duration_ms":2"#
                .to_owned(),
        ];
        let text: String = lines
            .iter()
            .map(|body| format!("{{{envelope},{body}}}\n"))
            .collect();
        std::fs::write(self.results().join(format!("{EVENTS_RUN}.jsonl")), text).unwrap();
    }

    fn set_global_identity(&self) {
        std::fs::write(
            self.dir.join("home/.gitconfig"),
            "[user]\n\tname = Ada Example\n\temail = ada@example.invalid\n",
        )
        .unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.at_home(quiet_git()).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn microbox(&self, args: &[&str]) -> Output {
        self.at_home(Command::new(env!("CARGO_BIN_EXE_microbox")))
            .args(args)
            .output()
            .unwrap()
    }

    fn at_home(&self, mut command: Command) -> Command {
        command
            .current_dir(self.repo())
            .env("HOME", self.dir.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        command
    }
}

impl Drop for BranchFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn branch_with_json_prints_what_it_made_with_the_users_global_identity() {
    let fixture = BranchFixture::new("branch-json");
    fixture.set_global_identity();

    let out = fixture.microbox(&["branch", EVENTS_RUN, "--json"]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let branch = format!("microbox/{EVENTS_RUN}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout).unwrap(),
        serde_json::json!({
            "schema_version": 1,
            "run_id": EVENTS_RUN,
            "branch": branch,
            "commit": fixture.git(&["rev-parse", &branch]),
            "base_commit": fixture.base,
            "author": "Ada Example <ada@example.invalid>",
            "signed": false,
            "files": ["README.md"],
        })
    );
    assert_eq!(
        fixture.git(&["show", &format!("{branch}:README.md")]),
        "changed"
    );
    assert_eq!(fixture.git(&["status", "--porcelain", "-uno"]), "");
}

#[test]
fn branch_takes_nothing_but_the_identity_from_the_users_git_config() {
    let fixture = BranchFixture::new("branch-user-config");
    fixture.set_global_identity();
    let home = fixture.dir.join("home");
    let template = home.join("template");
    std::fs::create_dir(&template).unwrap();
    let encoding = |name: &str| format!("[i18n]\n\tcommitEncoding = {name}\n");
    std::fs::write(template.join("config"), encoding("ISO-8859-2")).unwrap();
    let mut config = std::fs::read_to_string(home.join(".gitconfig")).unwrap();
    config.push_str(&encoding("ISO-8859-1"));
    config.push_str(&format!("[init]\n\ttemplateDir = {}\n", template.display()));
    std::fs::write(home.join(".gitconfig"), config).unwrap();

    let out = fixture.microbox(&["branch", EVENTS_RUN, "--json"]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let branch = format!("microbox/{EVENTS_RUN}");
    let header = "\nencoding ISO-8859-";
    let commit = fixture.git(&["cat-file", "commit", &branch]);
    assert!(!commit.contains(header), "{commit}");
    // Plain git does take them over.
    fixture.git(&["commit", "-q", "--allow-empty", "-m", "x"]);
    let commit = fixture.git(&["cat-file", "commit", "HEAD"]);
    assert!(commit.contains(&format!("{header}1")), "{commit}");
    fixture.git(&["init", "-q", "other"]);
    let other = std::fs::read_to_string(fixture.repo().join("other/.git/config")).unwrap();
    assert!(other.contains("ISO-8859-2"), "{other}");
}

#[test]
fn branch_without_json_says_what_it_made_and_that_it_is_not_signed() {
    let fixture = BranchFixture::new("branch-human");
    fixture.set_global_identity();

    let out = fixture.microbox(&["branch", EVENTS_RUN]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains(&format!("microbox/{EVENTS_RUN}")),
        "{stderr}"
    );
    assert!(stderr.contains("not signed"), "{stderr}");
    assert!(stderr.lines().all(|l| l.starts_with("microbox: ")));
}

#[test]
fn branch_without_a_git_identity_says_how_to_set_one() {
    let fixture = BranchFixture::new("branch-nobody");

    let out = fixture.microbox(&["branch", EVENTS_RUN, "--json"]);

    let error = json_error(&out, 14, "branch_refused");
    assert!(
        error["error"].as_str().unwrap().contains("user.email"),
        "{error}"
    );
    assert_eq!(fixture.git(&["branch", "--list", "microbox/*"]), "");
}

#[test]
fn branch_errors_have_their_exit_codes_and_json_objects() {
    let fixture = BranchFixture::new("branch-errors");
    fixture.set_global_identity();
    let other = "20261201T221500Z-0000000000000000";
    json_error(&fixture.microbox(&["branch", other, "--json"]), 2, "usage");
    let elsewhere = [
        "branch",
        EVENTS_RUN,
        "--events-dir",
        "/nonexistent",
        "--json",
    ];
    json_error(&fixture.microbox(&elsewhere), 2, "usage");

    let patch = fixture.results().join(format!("{EVENTS_RUN}.patch"));
    std::fs::write(&patch, "not a patch\n").unwrap();
    let out = fixture.microbox(&["branch", EVENTS_RUN, "--json"]);
    json_error(&out, 6, "patch_rejected");
    std::fs::write(&patch, BRANCH_PATCH).unwrap();

    fixture.write_record(std::path::Path::new("/somewhere/else/.git"));
    let out = fixture.microbox(&["branch", EVENTS_RUN, "--json"]);
    let error = json_error(&out, 14, "branch_refused");
    assert!(
        error["error"].as_str().unwrap().contains("/somewhere/else"),
        "{error}"
    );
}

#[test]
fn branch_takes_exactly_one_run_id() {
    for args in [
        &["branch"][..],
        &["branch", "../../etc/passwd"],
        &["branch", "HEAD"],
        &["branch", EVENTS_RUN, EVENTS_RUN],
        &["branch", EVENTS_RUN, "--force"],
        &["branch", EVENTS_RUN, "--events-dir"],
    ] {
        assert_eq!(microbox(args).status.code(), Some(2), "{args:?}");
    }
    let help = String::from_utf8(microbox(&["--help"]).stdout).unwrap();
    assert!(help.contains("microbox branch <run-id>"), "{help}");
}
