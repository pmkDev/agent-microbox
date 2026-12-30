//! L3: Claude Code solves every task of `tests/l3/tasks` in a real box (user stories 57, 58).
//!
//! For each task: build the fixture repository with the task's `.microbox.toml` on its base
//! commit, run the real `microbox run --image microbox-claude --base HEAD --json` with Claude
//! Code headless (`l3_support::claude_command`), and apply the patch in a separate clean
//! checkout with hooks disabled (INV-33). Asserts: exit 0, a non-empty valid patch touching
//! only the expected paths, exactly the expected hosts reached, no unexpected denial, and no
//! secret value in the events, the summary, the patch, stdout, stderr or on disk (INV-22,
//! INV-23).
//!
//! Then the same again with the short form, `microbox claude <prompt> --json`. It brings Claude Code
//! as an agent bundle in `microbox-base` (INV-06).
//!
//! The task's checks run agent-written code on the host, so they are a separate test,
//! `l3_checks`, run in a CI step without the token: this process holds it in its environment.
//!
//! Needs KVM, microsandbox 0.8.7, `cosign` and `CLAUDE_CODE_OAUTH_TOKEN` (a Claude Code
//! `setup-token`) and fails without them. CI: `.github/workflows/l3.yml` (`e2e` environment,
//! `main` and manual dispatch only). `MICROBOX_L3_OUT` must name a directory: each task's
//! summary, events, patch and output go to `$MICROBOX_L3_OUT/<task>/`, those of the agent bundle
//! to `$MICROBOX_L3_OUT/<task>-agent-bundle/`.
//! Run: `cargo test -p microbox-cli --features l3 --test l3 -- --nocapture --test-threads=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[path = "l2_support/mod.rs"]
mod l2_support;
mod l3_support;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Output};

use l2_support::{Dir, events, grep_value, microbox_run, msb_home, of_type, report, summary};
use l3_support::{
    ClaudeCode, PATCH_FILE, Task, apply, artefact_dir, base_commit, claude_command, tasks,
};
use microbox::{BaseCommit, PolicyReview};

const IMAGE: &str = "microbox-claude";

/// The secret values the effective policy of `task` loads from the environment. Every one must
/// be set: an L3 run without its token proves nothing.
fn secret_values(task: &Task) -> Vec<(String, String)> {
    let project = microbox::ProjectPolicy::from_toml(&task.project_policy).unwrap();
    let policy = microbox::EffectivePolicy::build(&[], Some(&project)).unwrap();
    policy
        .secrets()
        .iter()
        .map(|s| match &s.source {
            microbox::SecretSource::Env { var } => {
                let value = std::env::var(var).unwrap_or_default();
                assert!(
                    !value.trim().is_empty(),
                    "task `{}`: {var} is not set; L3 needs the real secret",
                    task.name
                );
                (var.clone(), value)
            }
            other => panic!(
                "task `{}`: L3 reads secrets from env only: {other}",
                task.name
            ),
        })
        .collect()
}

/// Copies what the workflow uploads: the summary, the event file, the patch and the process
/// output, to [`artefact_dir`]. The workflow checks them for the token value before
/// the upload; `l3_checks` reads the patch from there.
fn keep_artefacts(task: &Task, claude: ClaudeCode, output: &Output) {
    let out = artefact_dir(task, claude);
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("summary.json"), &output.stdout).unwrap();
    std::fs::write(out.join("stderr.txt"), &output.stderr).unwrap();
    if let Ok(s) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
        for (key, name) in [("events_file", "events.jsonl"), ("patch_file", PATCH_FILE)] {
            if let Some(file) = s[key].as_str() {
                std::fs::copy(file, out.join(name)).unwrap();
            }
        }
    }
}

/// The real `microbox claude <prompt> --json`, which brings Claude Code as an agent bundle. Nobody
/// is asked in CI, so the yes to the task's project policy is given before, as a user would have
/// done on a terminal.
fn microbox_claude(dir: &Dir, repo: &Path, prompt: &str) -> Output {
    let head = BaseCommit {
        repo: repo.to_owned(),
        rev: "HEAD".to_owned(),
    };
    let review = PolicyReview::read(&head, &dir.state()).unwrap();
    review.unwrap().approve().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .current_dir(repo)
        .args(["claude", "--json"])
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .args(["--", prompt])
        // An API key on the machine would win over the token of this test.
        .env_remove("ANTHROPIC_API_KEY")
        .output()
        .unwrap();
    report(&["(microbox claude)"], output)
}

fn solve(task: &Task, claude: ClaudeCode) {
    println!(
        "=== L3 task `{}`, {claude:?}: {}",
        task.name, task.description
    );
    let secrets = secret_values(task);
    let dir = Dir::new(&format!("l3-{}", task.name));
    let repo = task.build_fixture(&dir.0.join("repo"));
    let output = match claude {
        ClaudeCode::Image => {
            let command = claude_command(&task.prompt);
            microbox_run(
                &dir,
                &repo,
                IMAGE,
                &["--task", &command, "--base", "HEAD"],
                &[],
            )
        }
        ClaudeCode::AgentBundle => microbox_claude(&dir, &repo, &task.prompt),
    };
    keep_artefacts(task, claude, &output);

    // No secret value anywhere the run wrote (INV-22, INV-23): checked first, so a leak is
    // reported even when the task failed.
    let patch_bytes = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .ok()
        .and_then(|s| s["patch_file"].as_str().map(std::fs::read))
        .transpose()
        .unwrap();
    for (var, value) in &secrets {
        for (what, bytes) in [
            ("stdout (the summary)", &output.stdout),
            ("stderr", &output.stderr),
        ] {
            assert!(
                !String::from_utf8_lossy(bytes).contains(value.as_str()),
                "the value of {var} is in {what}"
            );
        }
        if let Some(patch) = &patch_bytes {
            assert!(
                !String::from_utf8_lossy(patch).contains(value.as_str()),
                "the value of {var} is in the patch"
            );
        }
        let found = grep_value(value, &[&msb_home(), &dir.0]);
        assert!(found.is_empty(), "the value of {var} is on disk: {found}");
    }

    let summary = summary(&output, (0, "succeeded"));
    let events = events(&summary);

    // The effective policy is the base commit's: llm-anthropic, the token by reference.
    let started = of_type(&events, "run_started");
    assert_eq!(started.len(), 1);
    let policy = &started[0]["policy"];
    assert!(policy["project_policy"]["commit"].is_string(), "{policy}");
    assert_eq!(of_type(&events, "image_verified").len(), 1);
    let bundles = usize::from(claude == ClaudeCode::AgentBundle);
    assert_eq!(of_type(&events, "agent_bundle_copied").len(), bundles);

    // Egress: exactly the expected hosts were reached; nothing else was even attempted beyond
    // the denials the task tolerates.
    let allowed: BTreeSet<&str> = of_type(&events, "egress_allowed")
        .iter()
        .map(|e| e["destination"].as_str().unwrap())
        .collect();
    let expected: BTreeSet<&str> = task
        .expect
        .egress_allowed
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(allowed, expected, "egress_allowed destinations");
    let unexpected: BTreeSet<&str> = of_type(&events, "denial")
        .iter()
        .map(|e| e["destination"].as_str().unwrap())
        .filter(|d| !task.expect.denials.iter().any(|t| t == d))
        .collect();
    assert!(
        unexpected.is_empty(),
        "denied destinations the task does not list (does Claude Code need them?): {unexpected:?}"
    );
    assert!(of_type(&events, "secret_violation").is_empty());

    // A non-empty, valid patch that applies to the base commit in a clean checkout with hooks
    // disabled (git only: nothing the agent wrote runs here) and touches only the expected
    // paths. The checks run it later, in `l3_checks`, in a process without the token.
    let patch = patch_bytes.expect("a successful task yields a patch file");
    let base = base_commit(&repo, &dir.0.join("ws"));
    let patch = apply(&repo, &base, patch, &dir.0.join("review")).unwrap();
    let outside = task.unexpected_paths(&patch).unwrap();
    assert!(outside.is_empty(), "the patch touches {outside:?}");
}

#[test]
fn claude_code_solves_every_task_in_a_box() {
    l2_support::require_kvm();
    let tasks = tasks();
    assert!(!tasks.is_empty());
    for task in &tasks {
        for claude in ClaudeCode::ALL {
            solve(task, claude);
        }
    }
}
