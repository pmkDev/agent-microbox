//! L1 checks of `.github/workflows/images.yml` as a required check (ticket #38): the check
//! `images` reports on every pull request. It passes when the images were built and passed
//! their checks, or when a look at the changed files found that no image is affected. Every
//! doubt builds. The script that looks is run against real git merges.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::process::Command;

// This file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{
    Repo, block, field, read, run_script, workflows_that_report_as, workspace_root,
};

/// The `images` output of the look at the changed files, for this checkout.
fn images(repo: &Repo, event: &str, base: &str) -> String {
    repo.output(".github/scripts/image-changes.sh", "images", event, base)
}

const FILES: &[&str] = &[
    "README.md",
    "crates/microbox/src/lib.rs",
    "images/base/Dockerfile",
    ".github/workflows/images.yml",
    ".github/scripts/image-changes.sh",
];

#[test]
fn a_pull_request_that_touches_no_image_file_builds_nothing() {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| {
        r.write("README.md", "changed\n");
        r.write("crates/microbox/src/lib.rs", "changed\n");
    });
    assert_eq!(images(&repo, "pull_request", "main"), "false");
}

#[test]
fn a_pull_request_that_touches_an_image_file_builds() {
    for file in [
        "images/base/Dockerfile",
        "images/claude/new-file",
        "images/a name with spaces and ümlaut",
        "images/toolchains/python-3.13/Dockerfile",
        // Decides the line endings of the scripts in the images.
        ".gitattributes",
        // The exceptions of the scan.
        ".grype.yaml",
        ".github/workflows/images.yml",
        ".github/scripts/image-changes.sh",
    ] {
        let repo = Repo::new(FILES);
        repo.pull_request(|r| {
            r.write(file, "changed\n");
            r.write("README.md", "changed\n");
        });
        assert_eq!(images(&repo, "pull_request", "main"), "true", "{file}");
    }
}

#[test]
fn a_file_moved_out_of_or_deleted_from_the_images_builds() {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.git(&["mv", "images/base/Dockerfile", "Dockerfile"]));
    assert_eq!(images(&repo, "pull_request", "main"), "true", "moved");

    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.git(&["rm", "--quiet", "images/base/Dockerfile"]));
    assert_eq!(images(&repo, "pull_request", "main"), "true", "deleted");
}

#[test]
fn every_event_but_a_pull_request_into_main_builds() {
    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.write("README.md", "changed\n"));
    for (event, base) in [
        ("push", ""),
        ("workflow_dispatch", ""),
        ("", ""),
        // Pointed at main later, it would keep the check and bring the base's changes along.
        ("pull_request", "change"),
        ("pull_request", ""),
    ] {
        assert_eq!(
            images(&repo, event, base),
            "true",
            "{event:?} into {base:?}"
        );
    }
}

#[test]
fn a_checkout_that_does_not_show_the_change_builds() {
    // Not a merge commit: the diff to the first parent would only be the last commit's.
    let repo = Repo::new(FILES);
    repo.write("README.md", "changed\n");
    repo.commit("on top");
    assert_eq!(images(&repo, "pull_request", "main"), "true", "no merge");

    // A merge that changes no file at all.
    let repo = Repo::new(FILES);
    repo.pull_request(|_| {});
    assert_eq!(images(&repo, "pull_request", "main"), "true", "empty");

    // A shallow checkout without the merge's parents.
    let repo = Repo::new(FILES);
    repo.pull_request(|r| r.write("README.md", "changed\n"));
    assert_eq!(
        images(&repo.shallow(), "pull_request", "main"),
        "true",
        "shallow"
    );
}

const WORKFLOW: &str = ".github/workflows/images.yml";

fn job(id: &str) -> Vec<String> {
    workflow_support::job(WORKFLOW, id)
}

#[test]
fn the_check_passes_only_for_built_images_or_a_justified_skip() {
    let gate = job("images");
    let lines: Vec<&str> = gate.iter().map(String::as_str).collect();
    let script = run_script(&gate);
    let env: Vec<&str> = block(&lines, "        env:")
        .iter()
        .map(|l| l.trim())
        .collect();
    assert_eq!(
        env,
        [
            "CHANGES: ${{ needs.images-changes.result }}",
            "IMAGES: ${{ needs.images-changes.outputs.images }}",
            "BUILD: ${{ needs.build.result }}",
            "TOOLCHAINS: ${{ needs.toolchains.result }}",
            "PUBLISH: ${{ needs.publish.result }}",
            "PUBLISH_TOOLCHAINS: ${{ needs.publish-toolchains.result }}",
        ]
    );

    const RESULTS: [&str; 4] = ["success", "failure", "cancelled", "skipped"];
    // The results of `build`, `toolchains`, `publish` and `publish-toolchains`.
    let results = RESULTS.iter().flat_map(|a| {
        RESULTS.iter().flat_map(move |b| {
            RESULTS
                .iter()
                .flat_map(move |c| RESULTS.iter().map(move |d| [*a, *b, *c, *d]))
        })
    });
    for jobs in results {
        for changes in RESULTS {
            for images in ["true", "false", ""] {
                let passes = match jobs {
                    // All built and checked: on a pull request, or on main by publishing.
                    ["success", "success", "skipped", "skipped"]
                    | ["skipped", "skipped", "success", "success"] => true,
                    // None ran: only because no image is affected.
                    ["skipped", "skipped", "skipped", "skipped"] => {
                        changes == "success" && images == "false"
                    }
                    // A failed or cancelled build, only one of two, or a build on main.
                    _ => false,
                };
                // GitHub's default shell for `run`.
                let done = Command::new("bash")
                    .args(["-e", "-c", &script])
                    .env_clear()
                    .env("CHANGES", changes)
                    .env("IMAGES", images)
                    .env("BUILD", jobs[0])
                    .env("TOOLCHAINS", jobs[1])
                    .env("PUBLISH", jobs[2])
                    .env("PUBLISH_TOOLCHAINS", jobs[3])
                    .output()
                    .unwrap();
                assert_eq!(
                    done.status.success(),
                    passes,
                    "changes {changes}, images {images:?}, jobs {jobs:?}"
                );
            }
        }
    }
}

#[test]
fn the_check_always_reports_on_a_pull_request() {
    let workflow = read(WORKFLOW);
    let lines: Vec<&str> = workflow.lines().collect();
    // No filter: a pull request without this check would wait for it forever.
    assert_eq!(block(&lines, "  pull_request:"), Vec::<&str>::new());

    let gate = job("images");
    // `always()`: a skipped required check counts as passed.
    assert_eq!(field(&gate, "if").unwrap(), "always()");
    assert_eq!(
        field(&gate, "needs").unwrap(),
        "[images-changes, build, toolchains, publish, publish-toolchains]"
    );
    // The ruleset knows the check by the job's id.
    assert_eq!(field(&gate, "name"), None);
    assert_eq!(field(&gate, "permissions").unwrap(), "{}");
}

#[test]
fn any_doubt_about_the_changed_files_builds() {
    let changes = job("images-changes");
    assert!(changes.iter().any(|l| l.trim() == "fetch-depth: 2"));
    assert!(
        changes
            .iter()
            .any(|l| l.trim() == "run: sh .github/scripts/image-changes.sh")
    );
    assert!(
        changes
            .iter()
            .any(|l| l.trim() == "images: ${{ steps.changes.outputs.images }}")
    );
    let lines: Vec<&str> = changes.iter().map(String::as_str).collect();
    assert_eq!(block(&lines, "    permissions:"), ["      contents: read"]);

    for id in ["build", "toolchains"] {
        let build = job(id);
        assert_eq!(field(&build, "needs").unwrap(), "images-changes", "{id}");
        // Only a plain `false` skips, and `!cancelled()` keeps GitHub from adding `success()`,
        // which would skip the build when the look at the changes failed.
        assert_eq!(
            field(&build, "if").unwrap(),
            "\"!cancelled() && needs.images-changes.outputs.images != 'false' && \
             (github.event_name == 'pull_request' || github.ref != 'refs/heads/main')\"",
            "{id}"
        );
    }
}

#[test]
fn publishing_on_main_does_not_wait_for_the_look_at_the_changes() {
    for id in ["publish", "publish-toolchains"] {
        let publish = job(id);
        assert_eq!(field(&publish, "needs"), None, "{id}");
        assert_eq!(
            field(&publish, "if").unwrap(),
            "github.event_name != 'pull_request' && github.ref == 'refs/heads/main'",
            "{id}"
        );
    }
    let workflow = read(WORKFLOW);
    let lines: Vec<&str> = workflow.lines().collect();
    assert_eq!(
        block(&lines, "  push:"),
        [
            "    branches: [main]",
            "    paths:",
            "      - \"images/**\"",
            "      - \".gitattributes\"",
            "      - \".grype.yaml\"",
            "      - \".github/workflows/images.yml\"",
        ]
    );
}

#[test]
fn every_toolchain_bundle_is_built_on_pull_requests_and_published_on_main() {
    let mut bundles: Vec<String> = fs::read_dir(workspace_root().join("images/toolchains"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .map(|p| format!("- {}", p.file_name().unwrap().to_string_lossy()))
        .collect();
    bundles.sort();
    assert!(!bundles.is_empty());
    for id in ["toolchains", "publish-toolchains"] {
        let job = job(id);
        let lines: Vec<&str> = job.iter().map(String::as_str).collect();
        let mut matrix: Vec<&str> = block(&lines, "        bundle:")
            .iter()
            .map(|l| l.trim())
            .collect();
        matrix.sort();
        assert_eq!(matrix, bundles, "{id}");
        // A bundle is checked and scanned before anything is done with it.
        let steps = [
            "images/toolchains/check.sh ",
            "images/toolchains/scan.sh ",
            "docker push ",
            "cosign sign ",
        ];
        let steps = if id == "toolchains" {
            &steps[..2]
        } else {
            &steps
        };
        let order: Vec<usize> = steps
            .iter()
            .map(|step| {
                lines
                    .iter()
                    .position(|l| l.contains(step))
                    .unwrap_or_else(|| panic!("{id} does not run {step}"))
            })
            .collect();
        assert!(order.is_sorted(), "{id}: {steps:?} run in another order");
    }
}

#[test]
fn every_download_of_a_bundle_build_is_pinned_and_all_use_the_same_patchelf() {
    let mut patchelf = std::collections::BTreeMap::<String, Vec<String>>::new();
    for entry in fs::read_dir(workspace_root().join("images/toolchains")).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_dir() {
            continue;
        }
        let bundle = path.file_name().unwrap().to_string_lossy().to_string();
        let dockerfile = fs::read_to_string(path.join("Dockerfile")).unwrap();
        for step in dockerfile.replace("\\\n", " ").lines() {
            if let Some(image) = step.strip_prefix("FROM ") {
                assert!(
                    image == "scratch" || image.contains("@sha256:"),
                    "{bundle}: {step}"
                );
            }
            if step.contains("https://") && !step.starts_with('#') {
                assert!(
                    step.starts_with("ADD --checksum=sha256:"),
                    "{bundle}: {step}"
                );
            }
            if step.contains("/patchelf-") {
                patchelf
                    .entry(step.to_owned())
                    .or_default()
                    .push(bundle.clone());
            }
        }
        for tool in ["apt-get", "curl ", "wget "] {
            assert!(!dockerfile.contains(tool), "{bundle} downloads with {tool}");
        }
    }
    assert_eq!(patchelf.len(), 1, "one patchelf for all: {patchelf:#?}");
}

#[test]
fn a_job_that_runs_on_pull_requests_can_only_read_and_cannot_hide_a_failure() {
    for id in ["images-changes", "build", "toolchains"] {
        let job = job(id);
        let lines: Vec<&str> = job.iter().map(String::as_str).collect();
        assert_eq!(
            block(&lines, "    permissions:"),
            ["      contents: read"],
            "{id}"
        );
    }
    assert!(!read(WORKFLOW).contains("continue-on-error"));
}

#[test]
fn no_other_job_reports_under_the_name_of_the_check() {
    assert_eq!(workflows_that_report_as("images"), ["images.yml"]);
}
