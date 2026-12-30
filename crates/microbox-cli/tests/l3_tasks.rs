//! L1: the L3 tasks stored as data (`tests/l3/tasks/*.toml`, user story 58) are well-formed
//! and meaningful, without KVM or a token: each task's project policy loads and allows exactly
//! the hosts the task expects, its checks fail on the base commit and pass with the fixture's
//! hand-written known-good patch, applied the way the L3 test applies Claude Code's patch.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod l3_support;

use std::collections::BTreeSet;
use std::path::PathBuf;

use l3_support::{
    Task, apply, base_commit, claude_bundle_command, claude_command, shell_quote, tasks,
};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "microbox-l3-l1-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const MINIMAL: &str = r#"
description = "d"
fixture = "off-by-one"
prompt = "p"
project_policy = 'profiles = ["llm-anthropic"]'
[expect]
changed_paths = ["a"]
egress_allowed = ["api.anthropic.com"]
denials = []
[[expect.checks]]
name = "c"
command = ["true"]
"#;

#[test]
fn there_is_at_least_one_task() {
    assert!(!tasks().is_empty());
}

#[test]
fn a_task_file_is_validated() {
    assert!(Task::parse("t", MINIMAL).is_ok());
    let broken = [
        MINIMAL.replace("[expect]", "surprise = 1\n[expect]"),
        MINIMAL.replace("prompt = \"p\"", "prompt = \"  \""),
        MINIMAL.replace("changed_paths = [\"a\"]", "changed_paths = []"),
        MINIMAL.replace(
            "egress_allowed = [\"api.anthropic.com\"]",
            "egress_allowed = []",
        ),
        MINIMAL.replace("fixture = \"off-by-one\"", "fixture = \"../etc\""),
        MINIMAL.replace("command = [\"true\"]", "command = []"),
        MINIMAL.replace("name = \"c\"", "name = \"c\"\nshell = \"x\""),
    ];
    for text in broken {
        assert!(Task::parse("t", &text).is_err(), "accepted: {text}");
    }
}

/// The project policy of every task loads with the CLI's own loader, selects `llm-anthropic`,
/// and allows exactly the hosts the task expects to reach. The profile binds
/// `CLAUDE_CODE_OAUTH_TOKEN` to `api.anthropic.com`, header `Authorization` (ticket #17).
#[test]
fn every_task_policy_allows_exactly_its_expected_hosts() {
    for task in tasks() {
        let project = microbox::ProjectPolicy::from_toml(&task.project_policy)
            .unwrap_or_else(|e| panic!("task `{}`: {e}", task.name));
        let policy = microbox::EffectivePolicy::build(&[], Some(&project)).unwrap();
        assert!(
            policy.profiles().iter().any(|p| p == "llm-anthropic"),
            "task `{}`: {:?}",
            task.name,
            policy.profiles()
        );
        let allowed: BTreeSet<String> = policy
            .egress_allow()
            .iter()
            .map(|e| e.host.to_string())
            .collect();
        let expected: BTreeSet<String> = task.expect.egress_allowed.iter().cloned().collect();
        assert_eq!(allowed, expected, "task `{}`", task.name);

        let token = policy
            .secrets()
            .iter()
            .find(|s| s.name == "CLAUDE_CODE_OAUTH_TOKEN")
            .unwrap_or_else(|| panic!("task `{}`: no CLAUDE_CODE_OAUTH_TOKEN", task.name));
        assert_eq!(token.source.to_string(), "env:CLAUDE_CODE_OAUTH_TOKEN");
        assert_eq!(
            token
                .hosts
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["api.anthropic.com"]
        );
        assert_eq!(token.headers, ["Authorization"]);
        assert_eq!(token.origin, "profile:llm-anthropic");
    }
}

/// The checks of every task fail on the base commit (so passing them means the agent changed
/// something that matters) and pass with the known-good patch, which touches only the expected
/// paths.
#[test]
fn every_task_fails_on_its_base_and_passes_with_its_known_good_patch() {
    for task in tasks() {
        let scratch = Scratch::new(&task.name);
        let repo = task.build_fixture(&scratch.0.join("repo"));
        let base = base_commit(&repo, &scratch.0.join("ws"));

        let untouched = apply(&repo, &base, Vec::new(), &scratch.0.join("base")).unwrap();
        assert!(untouched.is_empty());
        for result in task.run_checks(&scratch.0.join("base")) {
            assert!(
                !result.passed,
                "task `{}`: check `{}` passes on the base commit: {}",
                task.name, result.name, result.detail
            );
        }

        let checkout = scratch.0.join("solved");
        let patch = apply(&repo, &base, task.known_good_patch(), &checkout)
            .unwrap_or_else(|e| panic!("task `{}`: {e}", task.name));
        assert_eq!(
            task.unexpected_paths(&patch).unwrap(),
            Vec::<String>::new(),
            "task `{}`",
            task.name
        );
        for result in task.run_checks(&checkout) {
            assert!(
                result.passed,
                "task `{}`: check `{}` fails with the known-good patch: {}",
                task.name, result.name, result.detail
            );
        }
    }
}

/// A patch that also edits the tests is caught by the path constraint, even though the checks
/// would pass.
#[test]
fn a_patch_outside_the_expected_paths_is_caught() {
    let task = tasks().into_iter().next().unwrap();
    let scratch = Scratch::new("paths");
    let repo = task.build_fixture(&scratch.0.join("repo"));
    let base = base_commit(&repo, &scratch.0.join("ws"));
    let extra = "diff --git a/NOTES.md b/NOTES.md\nnew file mode 100644\nindex 0000000..e69de29\n\
                 --- /dev/null\n+++ b/NOTES.md\n@@ -0,0 +1 @@\n+hi\n";
    let mut patch = task.known_good_patch();
    patch.extend_from_slice(extra.as_bytes());
    let patch = apply(&repo, &base, patch, &scratch.0.join("out")).unwrap();
    assert_eq!(task.unexpected_paths(&patch).unwrap(), ["NOTES.md"]);

    let empty = apply(&repo, &base, Vec::new(), &scratch.0.join("empty")).unwrap();
    assert!(task.unexpected_paths(&empty).is_err());
}

/// A check runs with an empty environment: a secret of the test process never reaches code the
/// agent wrote.
#[test]
fn checks_run_without_the_test_environment() {
    let text = MINIMAL.replace(
        "command = [\"true\"]",
        "command = [\"sh\", \"-c\", \"test -z \\\"${CLAUDE_CODE_OAUTH_TOKEN-}${HOME-}\\\"\"]",
    );
    let task = Task::parse("env", &text).unwrap();
    let scratch = Scratch::new("env");
    let results = task.run_checks(&scratch.0);
    assert!(results[0].passed, "{}", results[0].detail);
}

#[test]
fn a_check_that_hangs_times_out() {
    let text = MINIMAL.replace(
        "command = [\"true\"]",
        "command = [\"sleep\", \"30\"]\ntimeout_secs = 1",
    );
    let task = Task::parse("hang", &text).unwrap();
    let scratch = Scratch::new("hang");
    let start = std::time::Instant::now();
    let results = task.run_checks(&scratch.0);
    assert!(!results[0].passed);
    assert!(
        results[0].detail.contains("timed out"),
        "{}",
        results[0].detail
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
}

/// The prompt reaches `claude -p` as exactly one argument, whatever quotes it contains.
#[test]
fn the_claude_command_passes_the_prompt_as_one_word() {
    let prompt = "fix it's `range`; $(rm -rf /) \"now\"\nplease";
    let command = claude_command(prompt);
    assert!(command.starts_with(&format!("claude -p {} ", shell_quote(prompt))));
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", &format!("printf %s {}", shell_quote(prompt))])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), prompt);
    let bundle = claude_bundle_command(prompt);
    let words = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            &format!("claude() {{ printf '%s\\0' \"$@\"; }}; {bundle}"),
        ])
        .output()
        .unwrap();
    let mut expected: Vec<&str> = microbox::CLAUDE_CODE.args.to_vec();
    expected.extend([prompt, ""]);
    let words = String::from_utf8(words.stdout).unwrap();
    assert_eq!(words.split('\0').collect::<Vec<_>>(), expected);
    for flag in [
        "--output-format stream-json",
        "--verbose",
        "--permission-mode bypassPermissions",
        "< /dev/null",
    ] {
        assert!(command.contains(flag), "{command}");
    }
}
