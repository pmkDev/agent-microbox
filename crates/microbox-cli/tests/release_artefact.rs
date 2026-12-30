//! L1 checks of the supply chain around the published images and the CLI image (ADR-0008,
//! ticket #28): every Dockerfile builds only from images pinned by digest, the CLI image holds
//! only the binary and its third-party licences, every workflow action is pinned by commit, the
//! release workflow keeps its write permissions to one job each, and the signature identity
//! consumers verify is documented.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::process::{Command, Output};

// Shared with the checks of the other workflows; this file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{Scratch, block, field, job, read, run_script, step, workspace_root};

const CLI_DOCKERFILE: &str = "images/cli/Dockerfile";
const RELEASE_WORKFLOW: &str = ".github/workflows/release.yml";
const RELEASE_IDENTITY: &str =
    "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/";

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
fn job_text(id: &str) -> String {
    job(RELEASE_WORKFLOW, id).join("\n")
}

/// A failure ends the job it happens in, and only what `needs` allows runs after it.
#[test]
fn nothing_in_the_release_workflow_passes_over_a_failure() {
    let workflow = read(RELEASE_WORKFLOW);
    for pass in [
        "|| true",
        "|| :",
        "set +e",
        "continue-on-error",
        "always()",
        "failure()",
        "cancelled()",
    ] {
        assert!(!workflow.contains(pass), "{RELEASE_WORKFLOW} has `{pass}`");
    }
}

#[test]
fn a_dry_run_builds_and_checks_everything_and_publishes_nothing() {
    // Only `build` runs on a manual dispatch, and it has nothing to publish with.
    let publish = job(RELEASE_WORKFLOW, "publish");
    let condition = field(&publish, "if").unwrap();
    assert!(
        condition.starts_with("github.event_name == 'push' && "),
        "publish must not run on a manual dispatch: {condition}"
    );
    // Skipped with `publish`.
    let release = job(RELEASE_WORKFLOW, "release");
    assert_eq!(field(&release, "if"), None);
    assert_eq!(
        field(&release, "needs").unwrap(),
        "[build, publish, installation]"
    );
    let installation = job(RELEASE_WORKFLOW, "installation");
    assert_eq!(field(&installation, "if"), None);
    assert_eq!(field(&installation, "needs").unwrap(), "publish");

    let build = job_text("build");
    for publishing in [
        "cosign ",
        "docker push",
        "release.sh publish",
        "actions/attest@",
    ] {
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
        "install/test/run.sh built dist/microbox",
    ] {
        assert!(build.contains(made), "build does not run `{made}`");
    }
}

/// Stands in for a program: notes how it was called, and fails if that holds `$FAILS`.
const NOTED: &str = r#"#!/bin/sh
echo "${0##*/} $*" >> "$CALLS"
case "${0##*/} $*" in *"$FAILS"*) exit 1 ;; esac
"#;

/// Runs the step `name` of the job `publish` as GitHub does, with stand-ins for the programs in
/// `programs`, of which the call that holds `fails` fails. Returns the calls too.
fn run_publish_step(
    dir: &Scratch,
    name: &str,
    env: &[(&str, &str)],
    fails: &str,
) -> (Output, Vec<String>) {
    let calls = dir.path("calls");
    let _ = fs::remove_file(&calls);
    let done = Command::new("bash")
        .args([
            "-e",
            "-c",
            &run_script(&step(&job(RELEASE_WORKFLOW, "publish"), name)),
        ])
        .current_dir(dir.path(""))
        .env_clear()
        .env("PATH", dir.search_path())
        .env("HOME", "/home/runner")
        .env("RUNNER_TEMP", dir.path(""))
        .env("GITHUB_STEP_SUMMARY", dir.path("summary"))
        .env("CALLS", &calls)
        .env("FAILS", fails)
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let calls = fs::read_to_string(calls).unwrap_or_default();
    (done, calls.lines().map(str::to_owned).collect())
}

/// The identity that `publish` proves, for the tag v9.9.9 of this repository.
fn proven_identity() -> String {
    let publish = job(RELEASE_WORKFLOW, "publish");
    let identities: Vec<&str> = publish
        .iter()
        .filter_map(|line| line.trim().strip_prefix("IDENTITY: "))
        .collect();
    let [identity] = identities[..] else {
        panic!("{identities:?}")
    };
    let identity = identity
        .replace("${{ github.server_url }}", "https://github.com")
        .replace("${{ github.repository }}", "pmkDev/agent-microbox")
        .replace("${{ github.ref }}", "refs/tags/v9.9.9");
    assert_eq!(identity, format!("{RELEASE_IDENTITY}v9.9.9"));
    identity
}

/// Runs the step with every call allowed, expects exactly `expected`, and then lets each of the
/// calls fail: the step must fail with it.
fn assert_runs_exactly(name: &str, env: &[(&str, &str)], expected: &[String]) {
    let dir = Scratch::new();
    dir.program("cosign", NOTED);
    // `sudo unshare --net -- <program> <arguments>`
    dir.program(
        "sudo",
        "#!/bin/sh\nshift 3\necho 'without network:' >> \"$CALLS\"\nexec \"$@\"\n",
    );
    let (done, calls) = run_publish_step(&dir, name, env, "no call has this");
    assert!(done.status.success(), "{done:?}");
    assert_eq!(calls, expected, "{name}");
    for call in expected.iter().filter(|call| call.starts_with("cosign ")) {
        let (done, _) = run_publish_step(&dir, name, env, call);
        assert!(!done.status.success(), "passes although `{call}` failed");
    }
}

/// The program is signed, and its signature proven to be the one of this workflow on this tag,
/// before anything is pushed. A verification that accepts another identity, or whose failure is
/// passed over, fails here.
#[test]
fn the_program_is_released_only_with_the_signature_of_this_workflow_on_the_tag() {
    let identity = proven_identity();
    let signer = format!(
        "--bundle dist/microbox.sigstore.json --certificate-identity {identity} \
         --certificate-oidc-issuer https://token.actions.githubusercontent.com"
    );
    assert_runs_exactly(
        "Sign the program (keyless), and verify it as the release notes say",
        &[("IDENTITY", &identity)],
        &[
            "cosign sign-blob --yes --bundle dist/microbox.sigstore.json dist/microbox".to_owned(),
            format!("cosign verify-blob {signer} dist/microbox"),
            "cosign initialize".to_owned(),
            "without network:".to_owned(),
            format!(
                "cosign verify-blob --trusted-root /home/runner/.sigstore/root/\
                 tuf-repo-cdn.sigstore.dev/targets/trusted_root.json {signer} dist/microbox"
            ),
        ],
    );
    // As `microbox update` checks it (`microbox/tests/update.rs`): the same identity and issuer, and
    // the keys that are compiled into microbox.
    assert_runs_exactly(
        "Sign install.sh (keyless), and verify it as microbox update does",
        &[("IDENTITY", &identity)],
        &[
            "cosign sign-blob --yes --bundle dist/install.sh.sigstore.json dist/install.sh"
                .to_owned(),
            "without network:".to_owned(),
            format!(
                "cosign verify-blob --trusted-root \
                 crates/microbox/src/image/sigstore-trusted-root.json --bundle \
                 dist/install.sh.sigstore.json --certificate-identity {identity} \
                 --certificate-oidc-issuer https://token.actions.githubusercontent.com \
                 dist/install.sh"
            ),
        ],
    );
    assert_runs_exactly(
        "Sign install.ps1 (keyless), and verify it",
        &[("IDENTITY", &identity)],
        &[
            "cosign sign-blob --yes --bundle dist/install.ps1.sigstore.json dist/install.ps1"
                .to_owned(),
            format!(
                "cosign verify-blob --bundle dist/install.ps1.sigstore.json \
                 --certificate-identity {identity} \
                 --certificate-oidc-issuer https://token.actions.githubusercontent.com \
                 dist/install.ps1"
            ),
        ],
    );
    let image = "ghcr.io/pmkdev/microbox-cli@sha256:0000";
    assert_runs_exactly(
        "Sign with cosign (keyless) and verify the identity",
        &[("IDENTITY", &identity), ("REF", image)],
        &[
            format!("cosign sign --yes {image}"),
            format!(
                "cosign verify {image} --certificate-identity {identity} \
                 --certificate-oidc-issuer https://token.actions.githubusercontent.com"
            ),
        ],
    );
}

#[test]
fn the_image_in_the_registry_must_hold_the_program_byte_for_byte() {
    let dir = Scratch::new();
    dir.write("dist/microbox", "the program\n");
    // `docker cp <container>:<path> <file>` gives what the image holds.
    dir.program(
        "docker",
        &format!("{NOTED}\nif [ \"$1\" = cp ]; then cp image \"$3\"; fi\n"),
    );
    let name = "The CLI image holds the program of the release, byte for byte";
    let env = [
        ("IMAGE", "registry.invalid/cli"),
        ("TAG", "v9.9.9"),
        ("GITHUB_SHA", "0000"),
        ("DIGEST", "sha256:1111"),
    ];
    for (image, passes) in [
        ("the program\n", true),
        ("the program?", false),
        ("the program", false),
        ("", false),
    ] {
        dir.write("image", image);
        let (done, calls) = run_publish_step(&dir, name, &env, "no call has this");
        assert_eq!(done.status.success(), passes, "{image:?}: {done:?}");
        // By digest, after the local copy is gone.
        assert_eq!(
            calls[..2],
            [
                "docker rmi registry.invalid/cli:v9.9.9 registry.invalid/cli:sha-0000",
                "docker pull registry.invalid/cli@sha256:1111",
            ]
        );
    }
}

#[test]
fn the_program_is_checked_and_signed_before_anything_is_pushed_and_then_released() {
    let publish = job_text("publish");
    let steps = [
        "echo \"$SHA256  dist/microbox\" | sha256sum -c -",
        "- name: Sign the program (keyless), and verify it as the release notes say",
        "sh .github/scripts/install-script.sh dist",
        "- name: Sign install.sh (keyless), and verify it as microbox update does",
        "- name: Sign install.ps1 (keyless), and verify it",
        "docker push",
        "- name: The CLI image holds the program of the release, byte for byte",
        "- name: Keep what the release is made of",
    ];
    let at: Vec<usize> = steps
        .iter()
        .map(|step| {
            publish
                .find(step)
                .unwrap_or_else(|| panic!("publish does not run `{step}`"))
        })
        .collect();
    assert!(at.is_sorted(), "publish: {steps:?} run in another order");

    // What `release` gets. That it attaches these files, compares them and only then publishes
    // is tested in `release_publish.rs`.
    let kept = step(
        &job(RELEASE_WORKFLOW, "publish"),
        "Keep what the release is made of",
    );
    let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
    assert_eq!(
        block(&kept, "          path: |")
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>(),
        [
            "dist/install.ps1",
            "dist/install.ps1.sigstore.json",
            "dist/install.sh",
            "dist/install.sh.sigstore.json",
            "dist/microbox",
            "dist/microbox.sha256",
            "dist/microbox.sigstore.json",
            "dist/THIRD-PARTY-LICENSES.txt",
            "dist/notes.md",
        ]
    );
}

/// The commands of the job `id`, one entry per `run:`.
fn commands(id: &str) -> Vec<String> {
    job(RELEASE_WORKFLOW, id)
        .iter()
        .filter_map(|line| line.trim().trim_start_matches("- ").strip_prefix("run: "))
        .map(str::to_owned)
        .collect()
}

/// The signature of a release exists only in the release itself, so this is where the installation
/// is tried with the real one, by a job that can write nothing.
#[test]
fn a_release_is_installed_before_it_is_published() {
    assert_eq!(
        commands("installation"),
        ["install/test/run.sh released dist"]
    );
    let lines = job(RELEASE_WORKFLOW, "installation");
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    assert_eq!(block(&lines, "    permissions:"), ["      contents: read"]);
    // What `release` attaches: the same artefact.
    for id in ["installation", "release"] {
        assert!(job_text(id).contains("          name: release\n"), "{id}");
    }
}

/// Of the repository's code, the job that can write releases runs only the script that makes one.
#[test]
fn the_job_that_writes_the_release_runs_only_the_release_script() {
    assert_eq!(
        commands("release"),
        ["sh .github/scripts/release.sh publish dist"]
    );
    // And a tag that has its release is stopped before anything is compiled, signed or pushed.
    let build = job_text("build");
    let check = build
        .find("run: sh .github/scripts/release.sh check")
        .unwrap();
    assert!(check < build.find("cargo build").unwrap());
    // GitHub can run `publish` alone again, without `build`.
    let publish = job_text("publish");
    let check = publish
        .find("run: sh .github/scripts/release.sh check")
        .unwrap();
    assert!(check < publish.find("cosign sign-blob").unwrap());
    assert!(check < publish.find("docker push").unwrap());
}
