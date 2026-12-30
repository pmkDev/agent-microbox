//! L1 checks of the supply chain around the published images and the CLI image (ADR-0008,
//! ticket #28): every Dockerfile builds only from images pinned by digest, the CLI image holds
//! only the binary and its third-party licences, every workflow action is pinned by commit, the
//! release workflow keeps its write permissions to one job each, and the signature identity
//! consumers verify is documented.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

// Shared with the checks of the other workflows; this file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{block, field, job};

const CLI_DOCKERFILE: &str = "images/cli/Dockerfile";
const RELEASE_WORKFLOW: &str = ".github/workflows/release.yml";
const RELEASE_IDENTITY: &str =
    "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace_root().join(relative))
        .unwrap_or_else(|e| panic!("cannot read {relative}: {e}"))
}

/// Dockerfile instructions with comments removed and continuation lines joined.
fn instructions(dockerfile: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for line in dockerfile.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(head) = line.strip_suffix('\\') {
            current.push_str(head);
            current.push(' ');
        } else {
            current.push_str(line);
            out.push(std::mem::take(&mut current));
        }
    }
    out
}

fn keyword(instruction: &str) -> String {
    instruction
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

/// Every Dockerfile below `images/`, relative to the repository's root.
fn dockerfiles() -> Vec<String> {
    fn walk(dir: &str, found: &mut Vec<String>) {
        for entry in fs::read_dir(workspace_root().join(dir)).unwrap() {
            let entry = entry.unwrap();
            let path = format!("{dir}/{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                walk(&path, found);
            } else if path.ends_with("/Dockerfile") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk("images", &mut found);
    found.sort();
    for expected in [CLI_DOCKERFILE, "images/toolchains/python-3.13/Dockerfile"] {
        assert!(
            found.iter().any(|f| f == expected),
            "expected {expected} among {found:?}"
        );
    }
    found
}

fn is_digest_pinned(image: &str) -> bool {
    image.split_once("@sha256:").is_some_and(|(name, hex)| {
        !name.is_empty()
            && hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// The build arguments a Dockerfile declares without a default: the workflow always passes a
/// digest reference for them (e.g. `BASE_IMAGE`), so a forgotten argument fails the build
/// instead of falling back to a tag.
fn args_without_default(instructions: &[String]) -> Vec<String> {
    instructions
        .iter()
        .filter(|i| keyword(i) == "ARG")
        .filter_map(|i| i.split_whitespace().nth(1))
        .filter(|a| !a.contains('='))
        .map(str::to_string)
        .collect()
}

#[test]
fn every_dockerfile_builds_only_from_pinned_digests() {
    for file in dockerfiles() {
        let instructions = instructions(&read(&file));
        let args = args_without_default(&instructions);
        let mut stages: Vec<String> = Vec::new();
        for from in instructions.iter().filter(|i| keyword(i) == "FROM") {
            let words: Vec<&str> = from
                .split_whitespace()
                .skip(1)
                .filter(|w| !w.starts_with("--"))
                .collect();
            let image = words.first().copied().unwrap_or_default();
            let from_arg = image
                .strip_prefix("${")
                .and_then(|a| a.strip_suffix('}'))
                .is_some_and(|a| args.iter().any(|d| d == a));
            assert!(
                image == "scratch"
                    || is_digest_pinned(image)
                    || from_arg
                    || stages.iter().any(|s| s == image),
                "{file}: `{from}` is not pinned by digest"
            );
            if let [_, as_kw, name] = words.as_slice()
                && as_kw.eq_ignore_ascii_case("as")
            {
                stages.push((*name).to_string());
            }
        }
    }
}

#[test]
fn the_cli_image_holds_only_the_binary_and_its_licences() {
    let instructions = instructions(&read(CLI_DOCKERFILE));
    let keywords: Vec<String> = instructions.iter().map(|i| keyword(i)).collect();
    assert_eq!(
        keywords,
        ["FROM", "COPY", "COPY"],
        "{CLI_DOCKERFILE} must be FROM scratch plus two COPY: {instructions:?}"
    );
    assert_eq!(instructions[0], "FROM scratch");
    assert_eq!(
        instructions[1],
        "COPY --chmod=0755 microbox /usr/local/bin/microbox"
    );
    assert_eq!(
        instructions[2],
        "COPY --chmod=0644 THIRD-PARTY-LICENSES.txt \
         /usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt"
    );
}

/// A licence that a pull request may bring in (`deny.toml`) must not stop the release, which
/// writes the notices with `images/cli/about.toml`.
#[test]
fn the_licence_notices_allow_what_cargo_deny_allows() {
    let deny: toml::Value = toml::from_str(&read("deny.toml")).unwrap();
    let mut about: toml::Table = toml::from_str(&read("images/cli/about.toml")).unwrap();
    assert_eq!(about.remove("accepted").unwrap(), deny["licenses"]["allow"]);

    let mut denied: Vec<(String, toml::Value)> = deny["licenses"]["exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["crate"].as_str().unwrap().to_owned(), e["allow"].clone()))
        .collect();
    denied.sort_by(|a, b| a.0.cmp(&b.0));
    let mut allowed: Vec<(String, toml::Value)> = about
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.get("accepted")?.clone())))
        .collect();
    allowed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(allowed, denied);
}

/// The notices link the source of every crate, which MPL-2.0 asks for, and pull requests write
/// them the same way as the release, which would otherwise be the first to fail.
#[test]
fn the_licence_notices_link_the_sources_and_are_tried_on_pull_requests() {
    let template = read("images/cli/about.hbs");
    assert!(template.contains(
        "{{{crate.name}}} {{{crate.version}}}  \
         https://crates.io/crates/{{{crate.name}}}/{{{crate.version}}}"
    ));
    for workflow in [RELEASE_WORKFLOW, ".github/workflows/deny.yml"] {
        assert!(
            read(workflow).contains("run: images/cli/third-party-licences.sh "),
            "{workflow} must write the third-party licences"
        );
    }
}

#[test]
fn every_workflow_action_is_pinned_by_commit() {
    let dir = workspace_root().join(".github/workflows");
    let mut checked = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "yml" && e != "yaml") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        for (n, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
            let Some(rest) = line.trim().trim_start_matches("- ").strip_prefix("uses:") else {
                continue;
            };
            let (action, comment) = rest.split_once('#').unwrap_or((rest, ""));
            let action = action.trim();
            let pinned = action.split_once('@').is_some_and(|(repo, sha)| {
                repo.contains('/') && sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
            });
            assert!(
                pinned && comment.trim().starts_with('v'),
                "{name}:{}: `{action}` must be pinned by full commit SHA with a version comment",
                n + 1
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "no `uses:` found in {}", dir.display());
}

#[test]
fn the_release_workflow_grants_each_write_permission_to_one_job() {
    let workflow = read(RELEASE_WORKFLOW);
    let lines: Vec<&str> = workflow.lines().map(str::trim_end).collect();
    assert!(
        lines.contains(&"permissions: {}"),
        "{RELEASE_WORKFLOW}: the workflow default must be `permissions: {{}}`"
    );
    for grant in [
        "id-token: write",
        "packages: write",
        "attestations: write",
        "contents: write",
    ] {
        let count = lines.iter().filter(|l| l.trim() == grant).count();
        assert_eq!(
            count, 1,
            "{RELEASE_WORKFLOW}: `{grant}` granted {count} times"
        );
    }
    assert!(
        !workflow.contains("secrets."),
        "{RELEASE_WORKFLOW}: signing is keyless, no secret is used"
    );
}

#[test]
fn the_release_signature_identity_is_documented() {
    for doc in ["images/README.md", "docs/architecture.md"] {
        assert!(
            read(doc).contains(RELEASE_IDENTITY),
            "{doc} must document the signature identity {RELEASE_IDENTITY}<tag>"
        );
        assert!(
            read(doc).contains("cosign verify-blob"),
            "{doc} must say how to verify the downloaded program"
        );
    }
}

/// The job's lines in one string, without comments.
fn release_job(id: &str) -> String {
    job(RELEASE_WORKFLOW, id).join("\n")
}

/// Where each of `steps` first appears in the job `id`; they must appear in this order.
fn in_order(id: &str, steps: &[&str]) {
    let job = release_job(id);
    let at: Vec<usize> = steps
        .iter()
        .map(|step| {
            job.find(step)
                .unwrap_or_else(|| panic!("{id} does not run `{step}`"))
        })
        .collect();
    assert!(at.is_sorted(), "{id}: {steps:?} run in another order");
}

#[test]
fn a_dry_run_builds_and_checks_everything_and_publishes_nothing() {
    // Only `build` runs on a manual dispatch, and it has nothing to publish with.
    for id in ["publish", "release"] {
        let job = job(RELEASE_WORKFLOW, id);
        let condition = field(&job, "if").unwrap_or_default();
        let needs = field(&job, "needs").unwrap();
        assert!(
            condition.starts_with("github.event_name == 'push' && ")
                || (condition.is_empty() && needs.contains("publish")),
            "{id} must not run on a manual dispatch: {condition}"
        );
    }
    let build = release_job("build");
    for publishing in ["cosign ", "docker push", "gh release", "actions/attest@"] {
        assert!(!build.contains(publishing), "build runs `{publishing}`");
    }
    let lines = job(RELEASE_WORKFLOW, "build");
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    assert_eq!(block(&lines, "    permissions:"), ["      contents: read"]);
    // What a release is made of is made here: missing notes fail before anything is published.
    for made in [
        "--version",
        "sha256sum microbox > microbox.sha256",
        "sh .github/scripts/release-notes.sh ",
        "images/check-cli-image.sh ",
    ] {
        assert!(build.contains(made), "build does not run `{made}`");
    }
}

#[test]
fn the_program_is_signed_and_compared_with_the_image_before_it_is_released() {
    in_order(
        "publish",
        &[
            // The bytes `build` made.
            "echo \"$SHA256  dist/microbox\" | sha256sum -c -",
            // Signed and verified, also without network, before anything is pushed.
            "cosign sign-blob --yes --bundle dist/microbox.sigstore.json dist/microbox",
            "cosign verify-blob",
            "unshare --net",
            "docker push",
            // The image in the registry holds the same bytes.
            "docker pull \"$IMAGE@$DIGEST\"",
            "cmp dist/microbox ",
        ],
    );
    in_order(
        "release",
        &[
            "echo \"$SHA256  dist/microbox\" | sha256sum -c -",
            "gh release create \"$TAG\"",
            "--draft ",
            "gh release download \"$TAG\"",
            "cmp dist/microbox ",
            "gh release edit \"$TAG\" --repo \"$GITHUB_REPOSITORY\" --draft=false",
        ],
    );
    let release = release_job("release");
    for asset in [
        "dist/microbox",
        "dist/microbox.sha256",
        "dist/microbox.sigstore.json",
        "dist/THIRD-PARTY-LICENSES.txt",
    ] {
        assert!(
            release.split_whitespace().any(|word| word == asset),
            "the release does not attach {asset}"
        );
    }
}

/// The job that can write the repository's releases runs none of its code.
#[test]
fn the_job_that_writes_the_release_runs_no_repository_code() {
    let release = release_job("release");
    for code in ["actions/checkout@", ".github/scripts/", "images/"] {
        assert!(!release.contains(code), "release uses `{code}`");
    }
}
