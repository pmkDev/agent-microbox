//! L1: secrets through the main seam. The runtime receives bindings, the guest-facing environment
//! holds placeholders only (INV-20, L1 part), and no loaded value reaches the event file, the
//! `--json` summary or an error message (INV-22). The dummy value is `dummy-secret-0000`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;

use microbox::{
    BoxSpec, ExitCode, HostEnv, Keyring, RunOutcome, RunRequest, SecretProviders, SecretSource,
    SecretViolation, Terminal, run,
};
use support::pty::Pty;
use support::secret_tool::FakeSecretTool;
use support::{Call, FakeRuntime, Script, TempDir, kvm_present, request};

const DUMMY: &str = "dummy-secret-0000";

fn anthropic_request(dir: &TempDir) -> RunRequest {
    let mut req = request(dir, kvm_present(dir));
    req.policy.profiles = vec!["llm-anthropic".to_owned()];
    req.secrets.env = HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);
    req
}

fn started_spec(runtime: &FakeRuntime) -> BoxSpec {
    runtime
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::Start(spec) => Some(spec),
            _ => None,
        })
        .expect("the box was started")
}

/// Everything a run puts out: the event file, the `--json` summary and the error message.
fn all_output(outcome: &RunOutcome) -> String {
    let events = std::fs::read_to_string(outcome.events_file.as_ref().unwrap()).unwrap();
    format!(
        "{events}\n{}\n{}",
        outcome.summary_json(),
        outcome.status.error().unwrap_or_default()
    )
}

#[test]
fn the_runtime_receives_the_binding_and_the_guest_env_holds_the_placeholder_only() {
    let dir = TempDir::new("secret-binding");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(anthropic_request(&dir), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    let spec = started_spec(&runtime);
    assert_eq!(spec.secrets.len(), 1);
    let binding = &spec.secrets[0];
    assert_eq!(binding.name, "CLAUDE_CODE_OAUTH_TOKEN");
    assert_eq!(binding.value.expose(), DUMMY);
    let hosts: Vec<&str> = binding.hosts.iter().map(|h| h.as_str()).collect();
    assert_eq!(hosts, ["api.anthropic.com"]);
    assert_eq!(binding.headers, ["Authorization"]);

    let guest_env = spec.guest_env();
    assert_eq!(
        guest_env,
        vec![(
            "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
            binding.placeholder.clone()
        )]
    );
    assert!(guest_env.iter().all(|(_, v)| !v.contains(DUMMY)));
}

#[test]
fn a_successful_run_records_the_reference_but_never_the_value() {
    let dir = TempDir::new("secret-ok");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(anthropic_request(&dir), &runtime);

    let output = all_output(&outcome);
    assert!(output.contains("env:CLAUDE_CODE_OAUTH_TOKEN"), "{output}");
    assert!(!output.contains(DUMMY), "{output}");
}

#[test]
fn a_value_in_the_runtime_log_is_redacted_in_the_event_file() {
    let dir = TempDir::new("secret-log");
    let line = format!(
        "2026-12-01T22:06:13.037122Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain={DUMMY}.exfil.example.net"
    );
    let runtime = FakeRuntime::new(Script {
        runtime_log: Ok(vec![line]),
        ..Script::default()
    });

    let outcome = run(anthropic_request(&dir), &runtime);

    let output = all_output(&outcome);
    assert!(!output.contains(DUMMY), "{output}");
    assert!(
        output.contains("[redacted:CLAUDE_CODE_OAUTH_TOKEN].exfil.example.net"),
        "{output}"
    );
}

#[test]
fn a_value_in_a_runtime_error_is_redacted_everywhere() {
    for script in [
        Script {
            exec_exit_code: Err(format!("exec failed, env was {DUMMY}")),
            ..Script::default()
        },
        Script {
            start: Err(format!("start failed: token {DUMMY} rejected")),
            ..Script::default()
        },
        Script {
            runtime_log: Err(format!("log unreadable near {DUMMY}")),
            ..Script::default()
        },
        Script {
            destroy: Err(format!("destroy failed: {DUMMY}")),
            ..Script::default()
        },
    ] {
        let dir = TempDir::new("secret-error");
        let runtime = FakeRuntime::new(script);

        let outcome = run(anthropic_request(&dir), &runtime);

        assert_eq!(outcome.exit_code(), ExitCode::InternalError);
        let output = all_output(&outcome);
        assert!(!output.contains(DUMMY), "{output}");
        assert!(
            outcome
                .status
                .error()
                .unwrap()
                .contains("[redacted:CLAUDE_CODE_OAUTH_TOKEN]"),
            "{output}"
        );
        assert!(!format!("{outcome:?}").contains(DUMMY));
    }
}

#[test]
fn a_missing_secret_rejects_the_run_before_any_box_starts() {
    let dir = TempDir::new("secret-missing");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = anthropic_request(&dir);
    req.secrets.env = HostEnv::default();

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::PolicyRejected);
    assert!(!runtime.started());
    let error = outcome.status.error().unwrap();
    assert!(error.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{error}");
    let events = support::read_events(outcome.events_file.as_ref().unwrap());
    let last = events.last().unwrap();
    assert_eq!(last["type"], "run_finished");
    assert_eq!(last["status"], "policy_rejected");
}

#[test]
fn secrets_are_not_loaded_when_preflight_fails() {
    let dir = TempDir::new("secret-preflight");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = anthropic_request(&dir);
    req.kvm = support::kvm_missing(&dir);
    req.secrets.env = HostEnv::default();

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::PreflightFailed);
}

#[test]
fn neither_the_request_nor_the_box_spec_prints_a_value_in_debug_output() {
    let dir = TempDir::new("secret-debug");
    let req = anthropic_request(&dir);
    assert!(!format!("{req:?}").contains(DUMMY));

    let runtime = FakeRuntime::new(Script::default());
    run(req, &runtime);
    let spec = started_spec(&runtime);
    assert!(!format!("{spec:?}").contains(DUMMY), "{spec:?}");
    assert!(!format!("{:?}", runtime.calls()).contains(DUMMY));
}

// ---- hooks ----------------------------------------------------------------------------------

/// A run with `llm-anthropic` (so the dummy token is loaded) and the given hooks in the
/// base-commit project policy.
fn run_with_hooks(
    dir: &TempDir,
    pre_start: Option<&Path>,
    on_violation: Option<&Path>,
    runtime: &FakeRuntime,
) -> RunOutcome {
    let entry = |hook: Option<&Path>| {
        hook.map(|p| format!("{{ command = [\"{}\"] }}", p.display()))
            .unwrap_or_default()
    };
    let policy = format!(
        "profiles = [\"llm-anthropic\"]\n[hooks]\npre_start = [{}]\non_violation = [{}]\n",
        entry(pre_start),
        entry(on_violation)
    );
    let mut req = anthropic_request(dir);
    req.policy.base = Some(support::base_commit_with_policy(dir, &policy));
    req.hook_timeout = std::time::Duration::from_secs(5);
    run(req, runtime)
}

fn secret_violation() -> SecretViolation {
    SecretViolation {
        secret: "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
        destination: "evil.example.com".to_owned(),
        observed_at: "2026-12-01T22:06:13.037122Z".to_owned(),
    }
}

fn events_of_type(outcome: &RunOutcome, kind: &str) -> Vec<serde_json::Value> {
    support::read_events(outcome.events_file.as_ref().unwrap())
        .into_iter()
        .filter(|e| e["type"] == kind)
        .collect()
}

#[test]
fn a_secret_violation_is_recorded_and_on_violation_hooks_receive_it() {
    let dir = TempDir::new("secret-violation-hook");
    let received = dir.path().join("received.jsonl");
    let hook = support::script(
        &dir,
        "on-violation.sh",
        &format!("cat >> '{}'", received.display()),
    );
    let runtime = FakeRuntime::new(Script {
        secret_violations: vec![secret_violation()],
        ..Script::default()
    });

    let outcome = run_with_hooks(&dir, None, Some(&hook), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    let recorded = events_of_type(&outcome, "secret_violation");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["secret"], "CLAUDE_CODE_OAUTH_TOKEN");
    assert_eq!(recorded[0]["destination"], "evil.example.com");
    let received: Vec<serde_json::Value> = std::fs::read_to_string(&received)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(received, recorded);
    let results = events_of_type(&outcome, "hook_result");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["trigger"], "secret_violation");
}

#[test]
fn pre_start_hook_stderr_is_redacted_in_hook_result_events_and_the_outcome() {
    let dir = TempDir::new("secret-hook-stderr");
    let blocks = support::script(
        &dir,
        "pre-start.sh",
        &format!("echo \"refused: token {DUMMY}\" >&2\nexit 2"),
    );
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run_with_hooks(&dir, Some(&blocks), None, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::HookBlocked);
    assert!(!runtime.started());
    let results = events_of_type(&outcome, "hook_result");
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0]["reason"],
        "refused: token [redacted:CLAUDE_CODE_OAUTH_TOKEN]"
    );
    let output = all_output(&outcome);
    assert!(!output.contains(DUMMY), "{output}");
}

#[test]
fn on_violation_hook_stderr_is_redacted() {
    let dir = TempDir::new("secret-violation-stderr");
    let hook = support::script(
        &dir,
        "on-violation.sh",
        &format!("echo \"saw {DUMMY}\" >&2\nexit 1"),
    );
    let runtime = FakeRuntime::new(Script {
        secret_violations: vec![secret_violation()],
        ..Script::default()
    });

    let outcome = run_with_hooks(&dir, None, Some(&hook), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    let output = all_output(&outcome);
    assert!(!output.contains(DUMMY), "{output}");
    assert!(
        output.contains("[redacted:CLAUDE_CODE_OAUTH_TOKEN]"),
        "{output}"
    );
}

// ---- the credential store and the terminal ---------------------------------------------------

/// Not in the fixture repository, unlike [`DUMMY`].
const API_KEY: &str = "dummy-secret-0000-api-key";

/// Runs with the profile for an API key, which comes from `source`. The runtime's error repeats
/// the value, as in the worst case.
fn run_with_api_key(dir: &TempDir, source: SecretSource, terminal: Option<Terminal>) {
    let tool = FakeSecretTool::new(dir.path());
    tool.put("ANTHROPIC_API_KEY", API_KEY);
    let mut req = request(dir, kvm_present(dir));
    req.policy.profiles = vec!["llm-anthropic-key".to_owned()];
    req.secrets = SecretProviders {
        env: HostEnv::from_vars([("PATH", std::env::var("PATH").unwrap())]),
        keyring: Keyring::with_program(tool.program()),
        terminal,
        source_overrides: [("ANTHROPIC_API_KEY".to_owned(), source)].into(),
        ..SecretProviders::default()
    };
    let events_dir = req.events_dir.clone();
    let runtime = FakeRuntime::new(Script {
        exec_exit_code: Err(format!("exec failed, env was {API_KEY}")),
        ..Script::default()
    });

    let outcome = run(req, &runtime);

    let output = all_output(&outcome);
    assert!(output.contains("[redacted:ANTHROPIC_API_KEY]"), "{output}");
    assert!(!output.contains(API_KEY), "{output}");
    assert!(!format!("{outcome:?}").contains(API_KEY));
    let spec = started_spec(&runtime);
    assert_eq!(spec.secrets[0].value.expose(), API_KEY);
    assert_eq!(spec.secrets[0].headers, ["x-api-key"]);
    assert!(spec.guest_env().iter().all(|(_, v)| !v.contains(API_KEY)));
    assert!(!format!("{spec:?}").contains(API_KEY), "{spec:?}");
    // No file of the run holds it, the state directory included.
    std::fs::remove_dir_all(dir.path().join("store")).unwrap();
    assert!(events_dir.starts_with(dir.path()));
    for file in support::list_tree(dir.path()) {
        let bytes = std::fs::read(dir.path().join(&file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(API_KEY), "{file} holds the value");
    }
}

#[test]
fn a_key_from_the_credential_store_appears_in_no_output_and_no_file() {
    let dir = TempDir::new("secret-keyring");
    run_with_api_key(&dir, SecretSource::Keyring, None);
}

#[test]
fn a_typed_key_appears_in_no_output_and_no_file() {
    let dir = TempDir::new("secret-prompt");
    let pty = Pty::new();
    let terminal = Some(Terminal::at(&pty.device));
    std::thread::scope(|scope| {
        scope.spawn(|| run_with_api_key(&dir, SecretSource::Prompt, terminal));
        pty.answer("ANTHROPIC_API_KEY", &format!("{API_KEY}\r"));
    });
    assert!(!pty.screen().contains(API_KEY), "{}", pty.screen());
}
