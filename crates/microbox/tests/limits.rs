//! L1: limits (INV-40). Default limits reach the runtime; the host enforces wall-clock and idle
//! limits by destroying the box. Time limits are tiny here so the tests run in milliseconds.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::{Duration, Instant};

use microbox::{BaseCommit, BoxSpec, ExitCode, LimitKind, Limits, PolicyRequest, RunStatus, run};
use support::{
    Call, ExecMode, FakeRuntime, Script, SetupHang, TempDir, fixture_repo, git, kvm_present,
    read_events, request, worktree_count,
};

const VALID_PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 422c2b7..0f7bc76 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
 a
-b
+c
";

#[test]
fn a_limit_hit_collects_no_patch_reads_the_log_before_destroy_and_removes_the_workspace() {
    let dir = TempDir::new("limits-ws");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        patch: Ok(VALID_PATCH.as_bytes().to_vec()),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);
    let repo = req.workspace.base.repo.clone();
    let worktrees = req.workspace.worktrees_dir.clone();

    let outcome = run(req, &runtime);

    assert_eq!(
        outcome.status,
        RunStatus::LimitReached(LimitKind::WallClock)
    );
    assert_eq!(outcome.patch_file, None);
    let calls = runtime.calls();
    assert!(
        !calls.iter().any(|c| matches!(c, Call::CollectPatch { .. })),
        "{calls:?}"
    );
    let log = calls.iter().position(|c| *c == Call::RuntimeLog).unwrap();
    let destroy = calls
        .iter()
        .position(|c| matches!(c, Call::Destroy(_)))
        .unwrap();
    assert!(log < destroy, "{calls:?}");
    assert_eq!(
        worktree_count(&repo),
        1,
        "the run's worktree is still registered"
    );
    assert!(!worktrees.join(outcome.run_id.as_str()).exists());
}

#[test]
fn a_policy_lowered_patch_limit_rejects_a_patch_the_default_accepts() {
    // The same patch passes under the default 1 MiB limit ...
    let dir = TempDir::new("limits-patch-default");
    let runtime = FakeRuntime::new(Script {
        patch: Ok(VALID_PATCH.as_bytes().to_vec()),
        ..Script::default()
    });
    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);
    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(outcome.patch_file.is_some());

    // ... and is rejected once the project policy narrows `patch_bytes` below its size.
    let dir = TempDir::new("limits-patch-policy");
    let repo = fixture_repo(&dir);
    std::fs::write(repo.join(".microbox.toml"), "[limits]\npatch_bytes = 64\n").unwrap();
    git(&repo, &["add", ".microbox.toml"]);
    git(&repo, &["commit", "-q", "-m", "narrow the patch limit"]);
    let runtime = FakeRuntime::new(Script {
        patch: Ok(VALID_PATCH.as_bytes().to_vec()),
        ..Script::default()
    });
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

    assert!(VALID_PATCH.len() > 64);
    assert!(
        matches!(outcome.status, RunStatus::PatchRejected(_)),
        "{:?}",
        outcome.status
    );
    assert_eq!(outcome.exit_code(), ExitCode::PatchRejected);
    assert_eq!(outcome.patch_file, None);
    assert!(
        runtime
            .calls()
            .contains(&Call::CollectPatch { limit_bytes: 64 })
    );
    let rejected: Vec<_> = read_events(outcome.events_file.as_ref().unwrap())
        .into_iter()
        .filter(|e| e["type"] == "patch_rejected")
        .collect();
    assert_eq!(rejected[0]["violations"][0]["reason"], "too_large");
}

fn started_spec(runtime: &FakeRuntime) -> BoxSpec {
    runtime
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::Start(spec) => Some(spec),
            _ => None,
        })
        .unwrap()
}

#[test]
fn the_default_limits_are_the_ones_from_the_spec() {
    // Spec "Limits defaults": 2 vCPU, 4 GB RAM, 5 GB box disk, 30 min wall clock, 5 min idle,
    // 10 MB/s egress, 1 MB patch, 2 parallel boxes per host.
    let limits = Limits::default();
    assert_eq!(limits.vcpus, 2);
    assert_eq!(limits.memory_mib, 4 * 1024);
    assert_eq!(limits.disk_mib, 5 * 1024);
    assert_eq!(limits.wall_clock, Duration::from_secs(30 * 60));
    assert_eq!(limits.idle, Duration::from_secs(5 * 60));
    assert_eq!(limits.egress_bytes_per_sec, 10 * 1024 * 1024);
    assert_eq!(limits.patch_bytes, 1024 * 1024);
    assert_eq!(limits.parallel_boxes, 2);
}

#[test]
fn the_box_is_started_with_the_requests_limits() {
    let dir = TempDir::new("limits-spec");
    let runtime = FakeRuntime::new(Script::default());

    run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(started_spec(&runtime).limits, Limits::default());
}

#[test]
fn a_hanging_agent_hits_the_wall_clock_limit_and_the_box_is_destroyed() {
    let dir = TempDir::new("limits-wall");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(100);
    req.limits.idle = Duration::from_secs(60);

    let begin = Instant::now();
    let outcome = run(req, &runtime);

    assert_eq!(
        outcome.status,
        RunStatus::LimitReached(LimitKind::WallClock)
    );
    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert_eq!(outcome.exit_code().code(), 5);
    assert!(runtime.destroyed());
    assert!(begin.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_silent_agent_hits_the_idle_limit_and_the_box_is_destroyed() {
    let dir = TempDir::new("limits-idle");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_secs(60);
    req.limits.idle = Duration::from_millis(100);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::LimitReached(LimitKind::Idle));
    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert!(runtime.destroyed());
}

#[test]
fn activity_keeps_an_agent_alive_past_the_idle_limit() {
    let dir = TempDir::new("limits-busy");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::BusyFor {
            every: Duration::from_millis(10),
            total: Duration::from_millis(600),
        },
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.idle = Duration::from_millis(300);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
}

#[test]
fn hitting_a_limit_writes_limit_reached_before_run_finished() {
    let dir = TempDir::new("limits-event");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);

    let outcome = run(req, &runtime);

    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        [
            "run_started",
            "image_verified",
            "workspace_created",
            "limit_reached",
            "run_finished"
        ]
    );
    assert_eq!(events[3]["limit"], "wall_clock");
    assert_eq!(events[3]["limit_ms"], 50);
    assert_eq!(events[4]["status"], "limit_reached");
    assert_eq!(events[4]["exit_code"], 5);
}

#[test]
fn on_a_limit_the_runtime_log_is_read_before_the_box_is_destroyed() {
    let dir = TempDir::new("limits-log");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    let calls = runtime.calls();
    let log = calls.iter().position(|c| *c == Call::RuntimeLog).unwrap();
    let destroy = calls
        .iter()
        .position(|c| matches!(c, Call::Destroy(_)))
        .unwrap();
    assert!(log < destroy, "{calls:?}");
    assert_eq!(calls.iter().filter(|c| **c == Call::RuntimeLog).count(), 1);
}

#[test]
fn a_limit_hit_whose_box_cannot_be_destroyed_is_an_internal_error() {
    let dir = TempDir::new("limits-nodestroy");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::BusyFor {
            every: Duration::from_millis(10),
            total: Duration::from_millis(300),
        },
        destroy: Err("vm still running".to_owned()),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);

    let outcome = run(req, &runtime);

    // A box that may still exist outweighs the limit (INV-23).
    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("vm still running"));
}

// --- setup limit (#24): box start, image scan and copy-in are bounded on the host ------------

#[test]
fn the_default_setup_limit_is_ten_minutes() {
    assert_eq!(Limits::default().setup, Duration::from_secs(10 * 60));
}

/// Asserts the run ended on the setup limit: exit 5, a `limit_reached` event naming `setup`,
/// the agent never ran, the log was read before the box was destroyed, no patch, no worktree.
fn assert_setup_limit(
    runtime: &FakeRuntime,
    outcome: &microbox::RunOutcome,
    worktrees: &std::path::Path,
) {
    assert_eq!(outcome.status, RunStatus::LimitReached(LimitKind::Setup));
    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert_eq!(outcome.patch_file, None);
    let calls = runtime.calls();
    assert!(
        !calls.iter().any(|c| matches!(c, Call::Exec(_))),
        "{calls:?}"
    );
    let destroy = calls
        .iter()
        .position(|c| matches!(c, Call::Destroy(_)))
        .expect("box destroyed");
    let log = calls.iter().position(|c| *c == Call::RuntimeLog).unwrap();
    assert!(log < destroy, "{calls:?}");
    let events = read_events(outcome.events_file.as_ref().unwrap());
    let limit: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "limit_reached")
        .collect();
    assert_eq!(limit.len(), 1, "{events:?}");
    assert_eq!(limit[0]["limit"], "setup");
    assert_eq!(limit[0]["limit_ms"], 100);
    assert_eq!(events.last().unwrap()["type"], "run_finished");
    assert!(!worktrees.join(outcome.run_id.as_str()).exists());
}

#[test]
fn a_copy_in_that_hangs_hits_the_setup_limit_and_the_box_is_destroyed() {
    let dir = TempDir::new("limits-setup-copy");
    let runtime = FakeRuntime::new(Script {
        setup_hang: Some(SetupHang::CopyIn),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.setup = Duration::from_millis(100);
    let worktrees = req.workspace.worktrees_dir.clone();

    let begin = Instant::now();
    let outcome = run(req, &runtime);

    assert_setup_limit(&runtime, &outcome, &worktrees);
    assert!(begin.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_hanging_image_scan_hits_the_setup_limit_and_nothing_is_copied_in() {
    let dir = TempDir::new("limits-setup-scan");
    let runtime = FakeRuntime::new(Script {
        setup_hang: Some(SetupHang::LoginState),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.setup = Duration::from_millis(100);
    let worktrees = req.workspace.worktrees_dir.clone();

    let outcome = run(req, &runtime);

    assert_setup_limit(&runtime, &outcome, &worktrees);
    assert!(!runtime.calls().contains(&Call::CopyIn));
}

#[test]
fn a_box_start_that_overruns_the_setup_limit_is_destroyed_before_anything_goes_in() {
    let dir = TempDir::new("limits-setup-start");
    let runtime = FakeRuntime::new(Script {
        start_delay: Duration::from_millis(300),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.setup = Duration::from_millis(100);
    let worktrees = req.workspace.worktrees_dir.clone();

    let outcome = run(req, &runtime);

    assert_setup_limit(&runtime, &outcome, &worktrees);
    let calls = runtime.calls();
    assert!(!calls.contains(&Call::LoginState), "{calls:?}");
    assert!(!calls.contains(&Call::CopyIn), "{calls:?}");
}

#[test]
fn setup_time_is_not_charged_to_the_wall_clock() {
    let dir = TempDir::new("limits-setup-wall");
    let runtime = FakeRuntime::new(Script {
        start_delay: Duration::from_millis(300),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.setup = Duration::from_secs(60);
    req.limits.wall_clock = Duration::from_millis(200);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
}
