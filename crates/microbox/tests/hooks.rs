//! L1: the hook protocol through the main seam `run()` (INV-13). Hooks are small shell scripts in
//! a temp dir, configured in a project policy committed to a base commit.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;
use std::time::Duration;

use microbox::{ExitCode, RunOutcome, RunStatus, run};
use serde_json::{Value, json};
use support::{
    FakeRuntime, Script, TempDir, base_commit_with_policy, fixture_repo, kvm_present, read_events,
    request, script, worktree_count,
};

/// Runs with a project policy that configures `pre_start` and `on_violation` hooks.
fn run_with_hooks(
    dir: &TempDir,
    pre_start: &[&Path],
    on_violation: &[&Path],
    runtime: &FakeRuntime,
) -> RunOutcome {
    let list = |hooks: &[&Path]| {
        hooks
            .iter()
            .map(|p| format!("{{ command = [\"{}\"] }}", p.display()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let policy = format!(
        "[hooks]\npre_start = [{}]\non_violation = [{}]\n",
        list(pre_start),
        list(on_violation)
    );
    let mut req = request(dir, kvm_present(dir));
    req.policy.base = Some(base_commit_with_policy(dir, &policy));
    req.hook_timeout = Duration::from_millis(500);
    run(req, runtime)
}

fn events_of_type(outcome: &RunOutcome, kind: &str) -> Vec<Value> {
    read_events(outcome.events_file.as_ref().unwrap())
        .into_iter()
        .filter(|e| e["type"] == kind)
        .collect()
}

#[test]
fn a_pre_start_hook_receives_run_started_on_stdin_and_exit_0_continues() {
    let dir = TempDir::new("hook-continue");
    let stdin_copy = dir.path().join("stdin.json");
    let hook = script(
        &dir,
        "pre-start.sh",
        &format!("cat > '{}'\nexit 0", stdin_copy.display()),
    );
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(&dir, &[&hook], &[], &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(runtime.started());
    let received: Value =
        serde_json::from_str(&std::fs::read_to_string(&stdin_copy).unwrap()).unwrap();
    assert_eq!(received, events_of_type(&outcome, "run_started")[0]);
    let results = events_of_type(&outcome, "hook_result");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["hook"], "pre-start");
    assert_eq!(results[0]["command"], json!([hook.display().to_string()]));
    assert_eq!(results[0]["trigger"], "run_started");
    assert_eq!(results[0]["result"], "continue");
    assert_eq!(results[0]["exit_code"], 0);
}

#[test]
fn a_pre_start_hook_exiting_2_blocks_the_start_with_the_reason_from_stderr() {
    let dir = TempDir::new("hook-block");
    let hook = script(
        &dir,
        "pre-start.sh",
        "echo 'task touches release files' >&2\nexit 2",
    );
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(&dir, &[&hook], &[], &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::HookBlocked);
    assert_eq!(outcome.exit_code().code(), 8);
    assert!(!runtime.started());
    let error = outcome.status.error().unwrap();
    assert!(error.contains("task touches release files"), "{error}");
    // The status names the configured hook: its argv list and where it comes from.
    match &outcome.status {
        RunStatus::HookBlocked { hook: blocked, .. } => {
            assert_eq!(blocked.command(), [hook.display().to_string()]);
            assert_eq!(blocked.origin(), "project");
        }
        other => panic!("expected hook_blocked, got {other:?}"),
    }
    let results = events_of_type(&outcome, "hook_result");
    assert_eq!(results[0]["result"], "block");
    assert_eq!(results[0]["exit_code"], 2);
    assert_eq!(results[0]["reason"], "task touches release files");
    let finished = &events_of_type(&outcome, "run_finished")[0];
    assert_eq!(finished["status"], "hook_blocked");
    assert_eq!(finished["exit_code"], 8);
    assert_eq!(outcome.patch_file, None);
}

#[test]
fn a_blocked_start_leaves_no_workspace_and_no_tracked_box_behind() {
    let dir = TempDir::new("hook-block-cleanup");
    let hook = script(&dir, "pre-start.sh", "exit 2");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(&dir, &[&hook], &[], &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::HookBlocked);
    // Only the main worktree of the fixture repository is left.
    assert_eq!(worktree_count(&fixture_repo(&dir)), 1);
    assert!(
        microbox::running_boxes(&dir.path().join("state"))
            .unwrap()
            .is_empty()
    );
    // The parallel slot is free again: the next run starts its box.
    let next = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.hook_timeout = Duration::from_millis(500);
    assert_eq!(run(req, &next).status, RunStatus::Succeeded);
    assert!(next.started());
}

/// A `pre-start` hook that does not exit 0 or 2 blocks the start (fail closed, INV-13).
fn assert_fails_closed(dir: &TempDir, hook: &Path, result: &str) -> Value {
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(dir, &[hook], &[], &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::HookBlocked, "{hook:?}");
    assert!(!runtime.started(), "{hook:?}: box started");
    let results = events_of_type(&outcome, "hook_result");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["result"], result);
    results[0].clone()
}

#[test]
fn a_pre_start_hook_exiting_with_another_code_blocks_the_start() {
    for code in [1, 3, 127] {
        let dir = TempDir::new("hook-exit");
        let hook = script(&dir, "exit.sh", &format!("exit {code}"));
        let result = assert_fails_closed(&dir, &hook, "failed");
        assert_eq!(result["exit_code"], code);
    }
}

#[test]
fn a_pre_start_hook_killed_by_a_signal_blocks_the_start() {
    let dir = TempDir::new("hook-signal");
    let hook = script(&dir, "signal.sh", "kill -9 $$");
    let result = assert_fails_closed(&dir, &hook, "failed");
    assert!(result.get("exit_code").is_none());
}

#[test]
fn a_pre_start_hook_that_cannot_be_spawned_blocks_the_start() {
    let dir = TempDir::new("hook-missing");
    let missing = dir.path().join("no-such-hook");
    assert_fails_closed(&dir, &missing, "failed");

    let dir = TempDir::new("hook-not-executable");
    let not_executable = dir.path().join("not-executable.sh");
    std::fs::write(&not_executable, "#!/bin/sh\nexit 0\n").unwrap();
    assert_fails_closed(&dir, &not_executable, "failed");
}

#[test]
fn a_pre_start_hook_that_times_out_is_killed_and_blocks_the_start() {
    let dir = TempDir::new("hook-timeout");
    let hook = script(&dir, "slow.sh", "exec sleep 30");
    let started = std::time::Instant::now();

    let result = assert_fails_closed(&dir, &hook, "timeout");

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert!(result.get("exit_code").is_none());
}

#[test]
fn a_pre_start_hook_that_ignores_its_input_still_continues_on_exit_0() {
    let dir = TempDir::new("hook-noread");
    let hook = script(&dir, "noread.sh", "exit 0");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(&dir, &[&hook], &[], &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
}

#[test]
fn pre_start_hooks_run_in_order_and_the_first_block_stops_the_rest() {
    let dir = TempDir::new("hook-order");
    let marker = dir.path().join("third-ran");
    let first = script(&dir, "first.sh", "exit 0");
    let second = script(&dir, "second.sh", "echo no >&2\nexit 2");
    let third = script(&dir, "third.sh", &format!("touch '{}'", marker.display()));
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(&dir, &[&first, &second, &third], &[], &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::HookBlocked);
    assert!(!marker.exists());
    let results: Vec<_> = events_of_type(&outcome, "hook_result")
        .iter()
        .map(|r| r["result"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(results, ["continue", "block"]);
}

#[test]
fn a_hook_inherits_no_environment_besides_path_and_home() {
    let dir = TempDir::new("hook-env");
    let env_copy = dir.path().join("env.txt");
    let hook = script(&dir, "env.sh", &format!("env > '{}'", env_copy.display()));
    let runtime = FakeRuntime::new(Script::default());
    // The test process has more variables (cargo sets CARGO_*), none of which may reach the hook.
    assert!(std::env::vars_os().count() > 2);

    let outcome = run_with_hooks(&dir, &[&hook], &[], &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    let text = std::fs::read_to_string(&env_copy).unwrap();
    for name in text
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
    {
        // PWD, SHLVL and `_` are set by the shell running the script itself.
        assert!(
            ["PATH", "HOME", "PWD", "SHLVL", "_"].contains(&name),
            "hook saw `{name}`"
        );
    }
}

const DNS_DENIED: &str = "2026-12-01T22:06:13.037122Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=secretdata-4f2a.exfil.example.net";
const TCP_DENIED: &str = "2026-12-01T21:56:41.590679Z DEBUG microsandbox_network::engine::tcp::proxy: TCP egress denied by domain policy dst=169.254.169.254:80 source=\"cache\"";
const TLS_ALLOWED: &str = "2026-12-01T22:06:13.121607Z DEBUG microsandbox_network::engine::tls::proxy: TLS intercept sni=example.org dst=104.20.26.136:443 guest_dst=104.20.26.136:443";

fn runtime_with_log(lines: &[&str]) -> FakeRuntime {
    FakeRuntime::new(Script {
        runtime_log: Ok(lines.iter().map(|l| (*l).to_owned()).collect()),
        ..Script::default()
    })
}

#[test]
fn an_on_violation_hook_receives_each_denial_event_on_stdin() {
    let dir = TempDir::new("hook-violation");
    let received = dir.path().join("received.jsonl");
    let hook = script(
        &dir,
        "on-violation.sh",
        &format!("cat >> '{}'", received.display()),
    );
    let runtime = runtime_with_log(&[DNS_DENIED, TLS_ALLOWED, TCP_DENIED]);

    let outcome = run_with_hooks(&dir, &[], &[&hook], &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    let received: Vec<Value> = std::fs::read_to_string(&received)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(received.len(), 2);
    assert_eq!(received, events_of_type(&outcome, "denial"));
    let results = events_of_type(&outcome, "hook_result");
    assert_eq!(results.len(), 2);
    for result in &results {
        assert_eq!(result["hook"], "on-violation");
        assert_eq!(result["trigger"], "denial");
        assert_eq!(result["result"], "continue");
    }
}

#[test]
fn an_on_violation_hook_can_never_block_or_fail_the_run() {
    let dir = TempDir::new("hook-violation-fail");
    let blocks = script(&dir, "blocks.sh", "echo stop >&2\nexit 2");
    let fails = script(&dir, "fails.sh", "exit 1");
    let slow = script(&dir, "slow.sh", "exec sleep 30");
    let missing = dir.path().join("no-such-hook");
    let runtime = runtime_with_log(&[DNS_DENIED]);

    let outcome = run_with_hooks(&dir, &[], &[&blocks, &fails, &slow, &missing], &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(runtime.destroyed());
    let results: Vec<_> = events_of_type(&outcome, "hook_result")
        .iter()
        .map(|r| r["result"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(results, ["block", "failed", "timeout", "failed"]);
}

#[test]
fn on_violation_hooks_are_not_run_without_a_violation() {
    let dir = TempDir::new("hook-no-violation");
    let marker = dir.path().join("ran");
    let hook = script(
        &dir,
        "on-violation.sh",
        &format!("touch '{}'", marker.display()),
    );
    let runtime = runtime_with_log(&[TLS_ALLOWED]);

    let outcome = run_with_hooks(&dir, &[], &[&hook], &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(!marker.exists());
    assert!(events_of_type(&outcome, "hook_result").is_empty());
}

#[test]
fn a_hook_added_to_the_working_tree_policy_is_never_run() {
    let dir = TempDir::new("hook-worktree");
    let marker = dir.path().join("planted-hook-ran");
    let planted = script(&dir, "planted.sh", &format!("touch '{}'", marker.display()));
    let base = base_commit_with_policy(&dir, "profiles = [\"offline\"]\n");
    let edited = format!(
        "profiles = [\"offline\"]\n[hooks]\npre_start = [ {{ command = [\"{}\"] }} ]\n",
        planted.display()
    );
    std::fs::write(base.repo.join(microbox::PROJECT_POLICY_FILE), edited).unwrap();
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.policy.base = Some(base);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(!marker.exists(), "a working-tree hook ran on the host");
    assert!(events_of_type(&outcome, "hook_result").is_empty());
}
