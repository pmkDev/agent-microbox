//! L3, second half: the expected outcome of every task, from the patch Claude Code produced in
//! the `l3` test (`$MICROBOX_L3_OUT/<task>/run.patch`), from the image and as an agent bundle.
//!
//! The checks run code the agent wrote, on the host. So this is its own test, run in a CI job
//! on a fresh runner that never had the model token (steps of one job share a runner, so a
//! separate step would not do): the `l3` process holds it in its environment, where code it
//! starts could read it from `/proc`. For each task: rebuild the fixture repository, apply the
//! patch in a clean checkout of the base commit with hooks disabled (INV-33), require that it
//! touches only the expected paths, then run the checks (empty environment, timeout).
//! Run: `MICROBOX_L3_OUT=<dir> cargo test -p microbox-cli --features l3 --test l3_checks`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod l3_support;

use l3_support::{ClaudeCode, PATCH_FILE, Task, apply, artefact_dir, base_commit, tasks};

/// Secrets of the `l3` step that must not be in this process.
const SECRET_VARS: &[&str] = &["CLAUDE_CODE_OAUTH_TOKEN"];

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn check(task: &Task, claude: ClaudeCode) {
    println!("=== L3 checks of task `{}`, {claude:?}", task.name);
    let patch_file = artefact_dir(task, claude).join(PATCH_FILE);
    let patch = std::fs::read(&patch_file).unwrap_or_else(|e| {
        panic!(
            "{}: {e} (did the `l3` test produce a patch?)",
            patch_file.display()
        )
    });
    let scratch = Scratch(std::env::temp_dir().join(format!(
        "microbox-l3-checks-{}-{claude:?}-{}",
        task.name,
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&scratch.0);
    let repo = task.build_fixture(&scratch.0.join("repo"));
    let base = base_commit(&repo, &scratch.0.join("ws"));
    let checkout = scratch.0.join("review");
    let patch = apply(&repo, &base, patch, &checkout).unwrap();
    let outside = task.unexpected_paths(&patch).unwrap();
    assert!(outside.is_empty(), "the patch touches {outside:?}");

    for result in task.run_checks(&checkout) {
        println!("check `{}`: {}", result.name, result.detail);
        assert!(result.passed, "check `{}` fails", result.name);
    }
}

#[test]
fn every_task_meets_its_expected_outcome() {
    for var in SECRET_VARS {
        assert!(
            std::env::var_os(var).is_none(),
            "{var} is set: the checks run agent-written code and must not run next to the token"
        );
    }
    let tasks = tasks();
    assert!(!tasks.is_empty());
    for task in &tasks {
        for claude in ClaudeCode::ALL {
            check(task, claude);
        }
    }
}
