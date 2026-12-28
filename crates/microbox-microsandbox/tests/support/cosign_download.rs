//! A pinned cosign for L2 tests that need another version than the host's, or one without the
//! host's registry logins.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Downloads cosign to `$1/real` and writes `$1/bin/cosign`, which runs it in an empty home. A
/// shell does all the writing: a test thread that forks while this process still has a program
/// open for writing would make starting that program fail.
const FETCH: &str = r#"
rm -rf "$1" && mkdir -p "$1/home" "$1/bin" && cd "$1"
curl --fail --silent --show-error --location --retry 3 --output real \
    "https://github.com/sigstore/cosign/releases/download/$2/cosign-linux-amd64"
echo "$3  real" | sha256sum --check --strict
printf '#!/bin/sh\nHOME="%s/home" exec "%s/real" "$@"\n' "$1" "$1" > bin/cosign
chmod +x real bin/cosign
"#;

/// The directory of a `cosign` of `version`, whose `cosign-linux-amd64` has `sha256`. Downloads
/// it again on every call, to one place per version below `target/`.
pub fn fetch_cosign(version: &str, sha256: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cosign-{version}"));
    let fetched = Command::new("sh")
        .args(["-euc", FETCH, "sh"])
        .arg(&dir)
        .args([version, sha256])
        .status()
        .unwrap();
    assert!(fetched.success(), "cannot fetch cosign {version}");
    dir.join("bin")
}
