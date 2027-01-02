//! Reads one file from the base commit object with git (INV-11, ADR-0004).
//!
//! Only plumbing commands that consult the object database are used (`rev-parse`, `ls-tree`,
//! `cat-file`); none of them looks at the working tree or the index.

use super::{BaseCommit, PolicyError};

/// Returns the resolved commit id and the file's content, or `None` if the commit has no such
/// file at its root.
pub(super) fn read_file(
    base: &BaseCommit,
    path: &str,
) -> Result<Option<(String, String)>, PolicyError> {
    let fail = |message: String| PolicyError::BaseCommit {
        rev: base.rev.clone(),
        message,
    };
    if base.rev.is_empty() || base.rev.starts_with('-') {
        return Err(fail("not a revision".to_owned()));
    }

    let commit = git(
        base,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{}^{{commit}}", base.rev),
        ],
    )
    .map_err(|e| fail(format!("not a commit ({e})")))?;
    let commit = commit.trim().to_owned();

    // `<mode> SP <type> SP <object> TAB <path> NUL`, or nothing if the path does not exist.
    // Without `--full-tree` git would look for the path below the directory `base.repo`, which can
    // be a subfolder of the checkout.
    let listing =
        git(base, &["ls-tree", "--full-tree", "-z", &commit, "--", path]).map_err(fail)?;
    let Some(record) = listing.split('\0').find(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let (meta, _) = record
        .split_once('\t')
        .ok_or_else(|| fail(format!("unexpected `git ls-tree` output: {record}")))?;
    let fields: Vec<&str> = meta.split(' ').collect();
    let [mode, kind, object] = fields[..] else {
        return Err(fail(format!("unexpected `git ls-tree` output: {record}")));
    };
    if kind != "blob" || !(mode == "100644" || mode == "100755") {
        return Err(fail(format!(
            "{path} must be a regular file in the commit (found mode {mode}, {kind})"
        )));
    }
    let text = git(base, &["cat-file", "blob", object]).map_err(fail)?;
    Ok(Some((commit, text)))
}

/// Runs git in the base repository and returns stdout as UTF-8.
fn git(base: &BaseCommit, args: &[&str]) -> Result<String, String> {
    let output = crate::child_env::command("git")
        .arg("-C")
        .arg(&base.repo)
        .args(args)
        // Replacement refs could swap the reviewed objects for others.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        // A partial clone would fetch a missing object with a program its config can name.
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "`git {}` failed: {}",
            args.first().copied().unwrap_or_default(),
            stderr.trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| "git output is not UTF-8".to_owned())
}
