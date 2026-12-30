//! L1 checks of `.github/scripts/release-notes.sh` (ticket #137): the notes of a release start
//! with what is new, what breaks and how to update, which a person writes in
//! `release-notes/<tag>.md`. The script adds the download of the program and the CLI image. The
//! workflow runs it in `build`, also in a dry run, so missing notes stop a release before
//! anything is published.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

// Shared with the checks of the other workflows; this file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{Scratch, read, workspace_root};

const SCRIPT: &str = ".github/scripts/release-notes.sh";
const DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const SHA256: &str = "2222222222222222222222222222222222222222222222222222222222222222";

const WRITTEN: &str = "\
## What is new

- A new thing.

## What breaks

Nothing.

## How to update

Download the new program.
";

/// A checkout with the notes `notes` for v9.9.9, removed on drop.
fn checkout_with(notes: Option<&str>) -> Scratch {
    let checkout = Scratch::new();
    checkout.write(
        "images/image-digests.json",
        "{\"marker\": \"agent images\"}\n",
    );
    checkout.write("release-notes/v1.0.0.md", "of another version");
    if let Some(notes) = notes {
        checkout.write("release-notes/v9.9.9.md", notes);
    }
    checkout
}

fn run(checkout: &Path, tag: &str, out: &Path) -> Output {
    Command::new("sh")
        .arg(workspace_root().join(SCRIPT))
        .arg(out)
        .current_dir(checkout)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("TAG", tag)
        .env("REPOSITORY", "pmkDev/agent-microbox")
        .env("IMAGE", "ghcr.io/pmkdev/microbox-cli")
        .env("DIGEST", DIGEST)
        .env("SHA256", SHA256)
        .env("GLIBC", "2.39")
        .env("RUSTC", "rustc 1.100.1")
        .output()
        .unwrap()
}

fn notes_for(written: &str) -> String {
    let checkout = checkout_with(Some(written));
    let out = checkout.path("notes.md");
    let done = run(&checkout.path(""), "v9.9.9", &out);
    assert!(done.status.success(), "{done:?}");
    fs::read_to_string(out).unwrap()
}

/// The lines of the `sh` blocks of `notes`, continuation lines joined.
fn commands(notes: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut inside = false;
    let mut current = String::new();
    for line in notes.lines() {
        if line == "```sh" {
            inside = true;
        } else if line == "```" {
            inside = false;
        } else if inside {
            if let Some(head) = line.strip_suffix('\\') {
                current.push_str(head.trim_start());
            } else {
                current.push_str(line.trim_start());
                commands.push(std::mem::take(&mut current));
            }
        }
    }
    commands
}

#[test]
fn the_notes_start_with_what_is_new_and_the_image_follows() {
    let notes = notes_for(WRITTEN);

    assert!(notes.starts_with("## What is new\n"), "{notes}");
    let headings: Vec<&str> = notes.lines().filter(|l| l.starts_with("## ")).collect();
    assert_eq!(
        headings,
        [
            "## What is new",
            "## What breaks",
            "## How to update",
            "## Install",
            "## The program",
            "## CLI image",
            "## Verify",
            "## Agent images pinned in this binary",
        ]
    );
    let update = notes.split("## The program").next().unwrap();
    assert!(update.contains("Download the new program."), "{notes}");
    assert!(
        update.contains("Only the newest 0.x release gets fixes."),
        "{notes}"
    );
}

/// What AMP and Renovate take from a release: the image by digest, how to copy the program out
/// of it, how to verify it and which agent images it boots.
#[test]
fn the_image_part_stays_as_the_platform_knows_it() {
    let notes = notes_for(WRITTEN);
    let reference = format!("ghcr.io/pmkdev/microbox-cli@{DIGEST}");
    let copy = format!("COPY --from=ghcr.io/pmkdev/microbox-cli:v9.9.9@{DIGEST} ");

    assert!(notes.contains(&format!("\n`{reference}`\n")), "{notes}");
    assert!(
        notes.contains(&format!(
            "{copy}/usr/local/bin/microbox /usr/local/bin/microbox\n"
        )),
        "{notes}"
    );
    assert!(
        notes.contains(&format!(
            "{copy}/usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt "
        )),
        "{notes}"
    );
    let commands = commands(&notes);
    assert!(
        commands.contains(&format!(
            "cosign verify {reference} --certificate-identity \
             https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v9.9.9 \
             --certificate-oidc-issuer https://token.actions.githubusercontent.com"
        )),
        "{commands:#?}"
    );
    assert!(notes.contains("{\"marker\": \"agent images\"}"), "{notes}");
    assert!(
        notes.contains(&format!("`msb` {}", microbox::PINNED_RUNTIME_VERSION)),
        "{notes}"
    );
}

#[test]
fn the_notes_install_this_version_in_one_line() {
    let commands = commands(&notes_for(WRITTEN));
    let line = "curl -fsSL https://github.com/pmkDev/agent-microbox/releases/download/v9.9.9/install.sh | sh";
    assert!(commands.iter().any(|c| c == line), "{commands:#?}");
}

/// The script for Windows installs the newest release, so the notes name the newest script and
/// not the one of their tag. It is the command that the script and `docs/install.md` name.
#[test]
fn the_notes_have_the_command_for_windows() {
    let notes = notes_for(WRITTEN);
    let command = "powershell -NoProfile -Command \"irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex\"";
    assert!(
        notes.contains(&format!("\n```powershell\n{command}\n```\n")),
        "{notes}"
    );
}

#[test]
fn the_notes_say_how_to_verify_the_program_with_and_without_network() {
    let notes = notes_for(WRITTEN);
    let commands = commands(&notes);
    let release = "https://github.com/pmkDev/agent-microbox/releases/download/v9.9.9";
    let identity = "--certificate-identity \
         https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v9.9.9 \
         --certificate-oidc-issuer https://token.actions.githubusercontent.com";

    for file in ["microbox", "microbox.sha256", "microbox.sigstore.json"] {
        assert!(
            commands.contains(&format!("curl -fLO {release}/{file}")),
            "{file}: {commands:#?}"
        );
    }
    for command in [
        "sha256sum -c microbox.sha256".to_owned(),
        format!("cosign verify-blob --bundle microbox.sigstore.json {identity} microbox"),
        format!(
            "cosign verify-blob --trusted-root trusted_root.json --bundle microbox.sigstore.json \
             {identity} microbox"
        ),
        "chmod +x microbox".to_owned(),
    ] {
        assert!(commands.contains(&command), "{command}: {commands:#?}");
    }
    assert!(notes.contains(SHA256), "{notes}");
}

#[test]
fn notes_that_are_missing_or_incomplete_stop_the_release() {
    let without = |heading: &str| WRITTEN.replace(heading, "");
    let cases: [(&str, Option<String>); 10] = [
        ("no file", None),
        ("empty", Some(String::new())),
        ("no what breaks", Some(without("## What breaks\n"))),
        ("no how to update", Some(without("## How to update\n"))),
        ("an empty section", Some(without("Nothing.\n"))),
        ("text before", Some(format!("Hello.\n\n{WRITTEN}"))),
        (
            "a code block before",
            Some(format!("```\nHello.\n```\n\n{WRITTEN}")),
        ),
        ("a title", Some(format!("# v9.9.9\n\n{WRITTEN}"))),
        (
            "another section",
            Some(format!("{WRITTEN}\n## More\n\nText.\n")),
        ),
        (
            "another order",
            Some(
                "## What breaks\n\nNothing.\n\n## What is new\n\nA.\n\n## How to update\n\nB.\n"
                    .to_owned(),
            ),
        ),
    ];
    for (case, written) in cases {
        let checkout = checkout_with(written.as_deref());
        let out = checkout.path("notes.md");
        let done = run(&checkout.path(""), "v9.9.9", &out);
        assert!(!done.status.success(), "{case}: {done:?}");
        assert!(!out.exists(), "{case}");
        let error = String::from_utf8_lossy(&done.stderr);
        assert!(error.contains("release-notes/v9.9.9.md"), "{case}: {error}");
    }
}

/// Notes show commands: a comment in a code block is no heading, whichever fence it has.
#[test]
fn a_comment_in_a_code_block_is_no_heading() {
    for block in [
        "```sh\n# install msb first\n## and then\nmicrobox --version\n```",
        "~~~\n# install msb first\n```\n# more\n~~~",
        "````md\n```\n## What is new\n```\n````",
        "- Do this:\n\n  ```sh\n  # install msb first\n  ```",
    ] {
        let written = WRITTEN.replace("Download the new program.", block);
        assert!(notes_for(&written).starts_with(&written), "{block}");
    }
}

/// What a reader would not see as text is none, and what would swallow the commands that follow
/// the written part is refused.
#[test]
fn a_section_needs_text_and_must_not_swallow_the_rest() {
    for (part, reason) in [
        ("### Nothing here", "'## How to update' has no text"),
        ("```sh\nmicrobox --version", "code block is not closed"),
        ("```sh\nmicrobox --version\n~~~", "code block is not closed"),
        ("Text.\n<!-- a comment", "HTML comment"),
        ("```\n```\n## More", "'## More' is not expected here"),
    ] {
        let checkout = checkout_with(Some(&WRITTEN.replace("Download the new program.", part)));
        let out = checkout.path("notes.md");
        let done = run(&checkout.path(""), "v9.9.9", &out);
        assert!(!done.status.success(), "{part}: {done:?}");
        assert!(!out.exists(), "{part}");
        let error = String::from_utf8_lossy(&done.stderr);
        assert!(error.contains(reason), "{part}: {error}");
    }
}

/// The version of the crates is the next tag or the last one: a pull request that raises it
/// brings its notes, instead of the release failing.
#[test]
fn the_crate_version_has_notes() {
    let tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let checkout = checkout_with(None);
    let out = checkout.path("notes.md");
    let done = run(&workspace_root(), &tag, &out);
    assert!(done.status.success(), "{done:?}");
    let written = read(&format!("release-notes/{tag}.md"));
    assert!(
        fs::read_to_string(out)
            .unwrap()
            .contains(written.lines().last().unwrap())
    );
}
