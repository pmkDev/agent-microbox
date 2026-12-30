//! L1 checks of `.github/workflows/l2.yml` as three required checks (ticket #45): `contract`,
//! `run-l2` and `binary-l2` report on every pull request. Each passes when its boxes ran and
//! passed, or when a look at the changed files found nothing but text and images. Every doubt
//! runs the boxes. The script that looks is run against real git merges, and the script that
//! judges against every combination of results.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;

// This file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{Repo, block, field, read, run_script, workflows_that_report_as};

const WORKFLOW: &str = ".github/workflows/l2.yml";
const CHANGES_SCRIPT: &str = ".github/scripts/box-changes.sh";

/// Required check and the job that boots its boxes.
const CHECKS: [(&str, &str); 3] = [
    ("contract", "contract-boxes"),
    ("run-l2", "run-l2-boxes"),
    ("binary-l2", "binary-l2-boxes"),
];

/// Whether this checkout needs the boxes: the `boxes` output of the look at the changed files.
fn boxes(repo: &Repo, event: &str, base: &str) -> String {
    repo.output(CHANGES_SCRIPT, "boxes", event, base)
}

/// The same for a pull request into `main` that changes `files`.
fn boxes_for(files: &[&str]) -> String {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| {
        for file in files {
            r.write(file, "changed\n");
        }
    });
    boxes(&repo, "pull_request", "main")
}

const FILES: &[&str] = &[
    "README.md",
    "docs/limits.md",
    "docs/old.md",
    "crates/microbox/src/lib.rs",
];

#[test]
fn a_pull_request_on_text_images_and_templates_only_needs_no_box() {
    for files in [
        &["README.md"][..],
        &["AGENTS.md", "docs/limits.md", "docs/adr/0015-new.md"],
        &[
            "docs/a.gif",
            "docs/a.jpeg",
            "docs/a.jpg",
            "docs/a.png",
            "docs/a.svg",
            "docs/a.webp",
        ],
        &["docs/a name with spaces.md"],
        &["docs/pull_request_template.md"],
        &["LICENSE"],
        &[".github/FUNDING.yml"],
        &[".github/pull_request_template.md"],
        &[".github/PULL_REQUEST_TEMPLATE.md"],
        &[".github/PULL_REQUEST_TEMPLATE/release.md"],
        &[
            ".github/ISSUE_TEMPLATE/bug.md",
            ".github/ISSUE_TEMPLATE/bug.yml",
            ".github/ISSUE_TEMPLATE/config.yml",
        ],
    ] {
        assert_eq!(boxes_for(files), "false", "{files:?}");
    }
}

#[test]
fn any_other_file_needs_the_boxes_also_next_to_text() {
    for file in [
        "crates/microbox/src/lib.rs",
        "Cargo.lock",
        ".gitignore",
        ".gitattributes",
        // Compiled in, or read by a test.
        "profiles/offline.toml",
        "images/image-digests.json",
        "docs/architecture.md",
        "docs/configuration.md",
        "docs/install.md",
        // Text elsewhere can be part of an image, a fixture or a task.
        "images/README.md",
        "crates/microbox/README.md",
        "tests/fixtures/runtime-log/microsandbox-0.8.7/README.md",
        "tests/l3/fixtures/off-by-one/repo/README.md",
        "tests/l3/tasks/off-by-one.toml",
        ".claude/skills/README.md",
        // CI itself.
        ".github/CODEOWNERS",
        ".github/workflows/l2.yml",
        ".github/scripts/box-changes.sh",
        // Named almost like text.
        "logo.png",
        "docs/a.md.sh",
        "docs/amd",
        "docs/script.sh",
        "docs/a\n.sh",
        "mydocs/a.md",
        "README.md/a.sh",
        "LICENSE.sh",
        "LICENSE/a.sh",
        "crates/LICENSE",
        ".github/release.md",
        ".github/ISSUE_TEMPLATE/form.py",
        ".github/ISSUE_TEMPLATE/nested/bug.md",
        ".github/PULL_REQUEST_TEMPLATE/release.yml",
        "nested/.github/FUNDING.yml",
    ] {
        let repo = Repo::new(&["docs/limits.md"]);
        repo.pull_request(|r| {
            r.write(file, "changed\n");
            r.write("docs/limits.md", "changed\n");
        });
        assert_eq!(boxes(&repo, "pull_request", "main"), "true", "{file:?}");
    }
}

#[test]
fn a_file_moved_between_code_and_text_or_deleted_needs_the_boxes() {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.git(&["mv", "crates/microbox/src/lib.rs", "docs/lib.md"]));
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "to text");

    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.git(&["mv", "docs/old.md", "crates/microbox/src/old.rs"]));
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "to code");

    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.git(&["rm", "--quiet", "crates/microbox/src/lib.rs"]));
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "deleted");

    // Text moved and deleted is still text.
    let repo = Repo::new(FILES);
    repo.pull_request(|r| {
        r.git(&["mv", "docs/old.md", "docs/new.md"]);
        r.git(&["rm", "--quiet", "README.md"]);
    });
    assert_eq!(boxes(&repo, "pull_request", "main"), "false", "text");
}

#[test]
fn a_link_or_a_submodule_named_like_text_needs_the_boxes() {
    for file in ["docs/link.md", "LICENSE", "docs/limits.md"] {
        let repo = Repo::new(FILES);
        repo.pull_request(|r| {
            let path = r.work().join(file);
            let _ = std::fs::remove_file(&path);
            symlink("crates/microbox/src/lib.rs", path).unwrap();
        });
        assert_eq!(boxes(&repo, "pull_request", "main"), "true", "link {file}");
    }

    // Back from a link to a file: what the link pointed to is no longer read.
    let repo = Repo::new(&["docs/limits.md"]);
    symlink("limits.md", repo.work().join("docs/link.md")).unwrap();
    repo.commit("a link");
    repo.pull_request(|r| {
        std::fs::remove_file(r.work().join("docs/link.md")).unwrap();
        r.write("docs/link.md", "changed\n");
    });
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "unlink");

    let repo = Repo::new(FILES);
    repo.pull_request(|r| {
        let object = "0123456789012345678901234567890123456789";
        r.git(&["checkout", "--quiet", "-b", "submodule"]);
        r.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{object},docs/module.md"),
        ]);
        r.git(&["commit", "--quiet", "-m", "submodule"]);
        // `pull_request` commits what the working tree holds: an empty directory is kept as is.
        std::fs::create_dir_all(r.work().join("docs/module.md")).unwrap();
        r.git(&["branch", "--force", "change", "submodule"]);
        r.git(&["checkout", "--quiet", "change"]);
    });
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "submodule");
}

#[test]
fn a_moved_submodule_that_gitmodules_hides_from_the_diff_needs_the_boxes() {
    let point_at = |r: &Repo, object: &str| {
        // An empty directory: `git add --all` keeps the submodule as it is in the index.
        std::fs::create_dir_all(r.work().join("vendor")).unwrap();
        let entry = format!("160000,{object},vendor");
        r.git(&["update-index", "--add", "--cacheinfo", &entry]);
    };
    let repo = Repo::new(FILES);
    repo.write(
        ".gitmodules",
        "[submodule \"vendor\"]\n\tpath = vendor\n\turl = ./vendor\n\tignore = all\n",
    );
    point_at(&repo, "0123456789012345678901234567890123456789");
    repo.commit("a submodule");
    repo.pull_request(|r| {
        point_at(r, "9876543210987654321098765432109876543210");
        r.write("README.md", "changed\n");
    });
    assert_eq!(boxes(&repo, "pull_request", "main"), "true");
}

#[test]
fn text_that_becomes_executable_is_still_text() {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| {
        let path = r.work().join("README.md");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    assert_eq!(boxes(&repo, "pull_request", "main"), "false");
}

#[test]
fn every_event_but_a_pull_request_into_main_needs_the_boxes() {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.write("README.md", "changed\n"));
    assert_eq!(boxes(&repo, "pull_request", "main"), "false");
    for (event, base) in [
        ("push", ""),
        ("push", "main"),
        ("workflow_dispatch", ""),
        ("pull_request_target", "main"),
        ("", ""),
        // Pointed at main later, it would keep its checks and bring the base's changes along.
        ("pull_request", "change"),
        ("pull_request", "main2"),
        ("pull_request", ""),
    ] {
        assert_eq!(boxes(&repo, event, base), "true", "{event:?} into {base:?}");
    }
}

#[test]
fn a_checkout_that_does_not_show_the_change_needs_the_boxes() {
    // Not a merge commit: the diff to the first parent would only be the last commit's.
    let repo = Repo::new(FILES);
    repo.write("README.md", "changed\n");
    repo.commit("on top");
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "no merge");

    // No changed file at all.
    let repo = Repo::new(FILES);
    repo.pull_request(|_| {});
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "empty");

    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.write("README.md", "changed\n"));
    let shallow = repo.shallow();
    assert_eq!(boxes(&shallow, "pull_request", "main"), "true", "shallow");

    // git itself fails half way: the changed directory's old tree is missing.
    let tree = Command::new("git")
        .arg("-C")
        .arg(repo.work())
        .args(["rev-parse", "HEAD^1^{tree}"])
        .output()
        .unwrap();
    let tree = String::from_utf8(tree.stdout).unwrap();
    let (dir, file) = tree.trim().split_at(2);
    std::fs::remove_file(repo.work().join(".git/objects").join(dir).join(file)).unwrap();
    assert_eq!(boxes(&repo, "pull_request", "main"), "true", "broken");
}

#[test]
fn a_check_passes_only_for_a_good_run_or_a_justified_skip() {
    const RESULTS: [&str; 4] = ["success", "failure", "cancelled", "skipped"];
    for (check, run_job) in CHECKS {
        let gate = workflow_support::job(WORKFLOW, check);
        let lines: Vec<&str> = gate.iter().map(String::as_str).collect();
        let env: Vec<&str> = block(&lines, "        env:")
            .iter()
            .map(|l| l.trim())
            .collect();
        assert_eq!(
            env,
            [
                "CHANGES: ${{ needs.l2-changes.result }}",
                "BOXES: ${{ needs.l2-changes.outputs.boxes }}",
                &format!("RUN: ${{{{ needs.{run_job}.result }}}}"),
            ]
        );
        let script = run_script(&gate);
        for changes in RESULTS {
            for boxes in ["true", "false", ""] {
                for run in RESULTS {
                    let passes = match run {
                        "success" => true,
                        // Only because the change is nothing but text and images.
                        "skipped" => changes == "success" && boxes == "false",
                        _ => false,
                    };
                    // GitHub's default shell for `run`.
                    let done = Command::new("bash")
                        .args(["-e", "-c", &script])
                        .env_clear()
                        .env("CHANGES", changes)
                        .env("BOXES", boxes)
                        .env("RUN", run)
                        .output()
                        .unwrap();
                    assert_eq!(
                        done.status.success(),
                        passes,
                        "{check}: changes {changes}, boxes {boxes:?}, run {run}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_check_always_reports_on_a_pull_request() {
    let workflow = read(WORKFLOW);
    let lines: Vec<&str> = workflow.lines().collect();
    // No filter: a pull request without these checks would wait for them forever.
    assert_eq!(block(&lines, "  pull_request:"), Vec::<&str>::new());
    assert_eq!(block(&lines, "  push:"), ["    branches: [main]"]);

    for (check, run_job) in CHECKS {
        let gate = workflow_support::job(WORKFLOW, check);
        // `always()`: a skipped required check counts as passed.
        assert_eq!(field(&gate, "if").unwrap(), "always()", "{check}");
        assert_eq!(
            field(&gate, "needs").unwrap(),
            format!("[l2-changes, {run_job}]")
        );
        // The ruleset knows the check by the job's id.
        assert_eq!(field(&gate, "name"), None, "{check}");
        assert_eq!(field(&gate, "permissions").unwrap(), "{}", "{check}");
        assert_eq!(workflows_that_report_as(check), ["l2.yml"], "{check}");
    }
}

#[test]
fn any_doubt_about_the_changed_files_runs_the_boxes() {
    let changes = workflow_support::job(WORKFLOW, "l2-changes");
    for line in [
        "fetch-depth: 2",
        &format!("run: sh {CHANGES_SCRIPT}"),
        "boxes: ${{ steps.changes.outputs.boxes }}",
    ] {
        assert!(changes.iter().any(|l| l.trim() == line), "{line}");
    }
    let lines: Vec<&str> = changes.iter().map(String::as_str).collect();
    assert_eq!(block(&lines, "    permissions:"), ["      contents: read"]);

    for (_, run_job) in CHECKS {
        let run = workflow_support::job(WORKFLOW, run_job);
        assert_eq!(field(&run, "needs").unwrap(), "l2-changes", "{run_job}");
        // Only a plain `false` skips, and `!cancelled()` keeps GitHub from adding `success()`,
        // which would skip the boxes when the look at the changes failed.
        assert_eq!(
            field(&run, "if").unwrap(),
            "\"!cancelled() && needs.l2-changes.outputs.boxes != 'false'\"",
            "{run_job}"
        );
    }
}

#[test]
fn a_box_run_without_kvm_fails() {
    for (_, run_job) in CHECKS {
        let run = workflow_support::job(WORKFLOW, run_job);
        let steps: Vec<&String> = run.iter().filter(|l| l.starts_with("      - ")).collect();
        // Right after the checkout, unconditionally.
        assert_eq!(
            steps[1], "      - name: \"Enable KVM for the runner user (INV-01: no KVM, no box)\"",
            "{run_job}"
        );
        let start = run.iter().position(|l| l == steps[1]).unwrap();
        assert_eq!(run[start + 1], "        run: |", "{run_job}");
        assert!(
            run[start + 3].contains("test -e /dev/kvm || {") && run[start + 3].contains("exit 1"),
            "{run_job}"
        );
    }
    assert!(!read(WORKFLOW).contains("continue-on-error"));
}
