//! L1 with real git: the workspace is a clean checkout of the base commit, streamed as a tar
//! archive (INV-30), removed after use; patches are applied only in a separate clean checkout
//! with hooks disabled (INV-33).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::Read;
use std::os::unix::fs::PermissionsExt;

use microbox::{UntrustedPatch, Workspace, apply_in_clean_checkout, validate_patch};
use support::{
    LONG_PATH, TempDir, extract_tar, fixture_repo, git, install_hook, list_tree, worktree_count,
};

fn archive_bytes(ws: &Workspace) -> Vec<u8> {
    let mut bytes = Vec::new();
    ws.archive().unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn the_workspace_holds_the_base_commit_without_untracked_files_or_uncommitted_edits() {
    let dir = TempDir::new("ws-clean");
    let repo = fixture_repo(&dir);

    let ws = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();

    assert_eq!(
        ws.base().as_str(),
        git(&repo, &["rev-parse", "HEAD"]).trim()
    );
    assert!(!ws.path().join(".env").exists());
    assert_eq!(
        std::fs::read_to_string(ws.path().join("README.md")).unwrap(),
        "base readme\n"
    );
}

#[test]
fn the_archive_contains_exactly_the_tracked_files_and_no_git_metadata() {
    let dir = TempDir::new("ws-tar");
    let repo = fixture_repo(&dir);
    let ws = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();

    let out = extract_tar(&archive_bytes(&ws), &dir.path().join("box"));

    let files: Vec<String> = list_tree(&out)
        .into_iter()
        .filter(|p| !out.join(p).symlink_metadata().unwrap().is_dir())
        .collect();
    assert_eq!(
        files,
        ["README.md", LONG_PATH, "link", "run.sh", "src/lib.rs"]
    );
    assert_eq!(
        std::fs::read_to_string(out.join("README.md")).unwrap(),
        "base readme\n"
    );
    assert_eq!(
        std::fs::read_to_string(out.join(LONG_PATH)).unwrap(),
        "long\n"
    );
}

#[test]
fn the_archive_keeps_exec_bits_and_symlinks_as_symlinks() {
    let dir = TempDir::new("ws-modes");
    let repo = fixture_repo(&dir);
    let ws = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();

    let out = extract_tar(&archive_bytes(&ws), &dir.path().join("box"));

    let mode = |p: &str| out.join(p).metadata().unwrap().permissions().mode() & 0o111;
    assert_ne!(mode("run.sh"), 0);
    assert_eq!(mode("src/lib.rs"), 0);
    let link = out.join("link");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(
        std::fs::read_link(link).unwrap().to_str().unwrap(),
        "README.md"
    );
}

#[test]
fn the_archive_does_not_reveal_host_user_names_or_times() {
    let dir = TempDir::new("ws-owner");
    let repo = fixture_repo(&dir);
    let ws = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();
    let file = dir.path().join("a.tar");
    std::fs::write(&file, archive_bytes(&ws)).unwrap();

    let out = std::process::Command::new("tar")
        .args(["--numeric-owner", "--full-time", "-tvf"])
        .arg(&file)
        .output()
        .unwrap();
    let listing = String::from_utf8(out.stdout).unwrap();

    for line in listing.lines() {
        assert!(line.contains(" 0/0 "), "{line}");
        assert!(line.contains("1970-01-01"), "{line}");
    }
}

#[test]
fn removing_the_workspace_deletes_it_and_leaves_the_repository_as_it_was() {
    let dir = TempDir::new("ws-remove");
    let repo = fixture_repo(&dir);
    let before = list_tree(&repo.join(".git"));
    let path = dir.path().join("wt");
    let ws = Workspace::create(&repo, "HEAD", &path).unwrap();
    // Nothing is registered in the repository, not even while the workspace exists.
    assert_eq!(worktree_count(&repo), 1);
    assert_eq!(git(&path, &["status", "--porcelain"]), "");

    ws.remove().unwrap();

    assert!(!path.exists());
    assert_eq!(list_tree(&repo.join(".git")), before);
}

#[test]
fn a_dropped_workspace_is_removed_too() {
    let dir = TempDir::new("ws-drop");
    let repo = fixture_repo(&dir);
    let path = dir.path().join("wt");

    drop(Workspace::create(&repo, "HEAD", &path).unwrap());

    assert!(!path.exists());
    assert_eq!(worktree_count(&repo), 1);
}

#[test]
fn creating_the_workspace_runs_no_git_hooks() {
    let dir = TempDir::new("ws-hooks");
    let repo = fixture_repo(&dir);
    let marker = dir.path().join("hook-ran");
    install_hook(&repo, "post-checkout", &marker);

    let _ws = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();

    assert!(!marker.exists());
}

#[test]
fn an_unknown_base_or_an_option_shaped_base_is_refused() {
    let dir = TempDir::new("ws-badbase");
    let repo = fixture_repo(&dir);

    for base in ["no-such-branch", "--output=/tmp/x", "-h", ""] {
        assert!(
            Workspace::create(&repo, base, &dir.path().join("wt")).is_err(),
            "{base}"
        );
    }
    assert_eq!(worktree_count(&repo), 1);
}

#[test]
fn an_existing_target_directory_is_refused() {
    let dir = TempDir::new("ws-exists");
    let repo = fixture_repo(&dir);
    let path = dir.path().join("wt");
    std::fs::create_dir_all(&path).unwrap();

    assert!(Workspace::create(&repo, "HEAD", &path).is_err());
}

const MODIFY_LIB: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 422c2b7..0f7bc76 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
 a
-b
+c
";

// `printf '\0\001bin' > b.bin; git diff --binary`
const NEW_BINARY: &str = "\
diff --git a/b.bin b/b.bin
new file mode 100644
index 0000000000000000000000000000000000000000..88768efdf77ec78c9a995f94881793be6a41752b
GIT binary patch
literal 5
McmZQzOv=my00M6TI{*Lx

literal 0
HcmV?d00001

";

#[test]
fn a_validated_patch_is_applied_in_a_new_clean_checkout_of_the_base() {
    let dir = TempDir::new("apply-ok");
    let repo = fixture_repo(&dir);
    let base = Workspace::create(&repo, "HEAD", &dir.path().join("wt"))
        .unwrap()
        .base()
        .clone();
    let patch = validate_patch(
        UntrustedPatch::new(format!("{MODIFY_LIB}{NEW_BINARY}").into_bytes()),
        1 << 20,
    )
    .unwrap();
    let dest = dir.path().join("review");

    apply_in_clean_checkout(&repo, &base, &patch, &dest).unwrap();

    assert_eq!(
        std::fs::read_to_string(dest.join("src/lib.rs")).unwrap(),
        "a\nc\n"
    );
    assert_eq!(std::fs::read(dest.join("b.bin")).unwrap(), b"\0\x01bin");
    // Clean checkout of the base: none of the developer's local state.
    assert!(!dest.join(".env").exists());
    assert_eq!(
        std::fs::read_to_string(dest.join("README.md")).unwrap(),
        "base readme\n"
    );
    // The developer's checkout is untouched.
    assert_eq!(
        std::fs::read_to_string(repo.join("src/lib.rs")).unwrap(),
        "a\nb\n"
    );
}

#[test]
fn applying_runs_no_git_hooks() {
    let dir = TempDir::new("apply-hooks");
    let repo = fixture_repo(&dir);
    let marker = dir.path().join("hook-ran");
    for hook in [
        "post-checkout",
        "pre-applypatch",
        "post-applypatch",
        "post-index-change",
    ] {
        install_hook(&repo, hook, &marker);
    }
    let base = Workspace::create(&repo, "HEAD", &dir.path().join("wt"))
        .unwrap()
        .base()
        .clone();
    let patch =
        validate_patch(UntrustedPatch::new(MODIFY_LIB.as_bytes().to_vec()), 1 << 20).unwrap();

    apply_in_clean_checkout(&repo, &base, &patch, &dir.path().join("review")).unwrap();

    assert!(!marker.exists());
}

#[test]
fn an_empty_patch_yields_a_clean_checkout_of_the_base() {
    let dir = TempDir::new("apply-empty");
    let repo = fixture_repo(&dir);
    let base = Workspace::create(&repo, "HEAD", &dir.path().join("wt"))
        .unwrap()
        .base()
        .clone();
    let patch = validate_patch(UntrustedPatch::new(Vec::new()), 1 << 20).unwrap();
    let dest = dir.path().join("review");

    apply_in_clean_checkout(&repo, &base, &patch, &dest).unwrap();

    assert_eq!(git(&dest, &["status", "--porcelain"]), "");
}

#[test]
fn a_patch_that_does_not_apply_fails_and_leaves_no_checkout_behind() {
    let dir = TempDir::new("apply-fail");
    let repo = fixture_repo(&dir);
    let base = Workspace::create(&repo, "HEAD", &dir.path().join("wt"))
        .unwrap()
        .base()
        .clone();
    let stale = MODIFY_LIB.replace("-b\n", "-not-there\n");
    let patch = validate_patch(UntrustedPatch::new(stale.into_bytes()), 1 << 20).unwrap();
    let dest = dir.path().join("review");

    assert!(apply_in_clean_checkout(&repo, &base, &patch, &dest).is_err());

    assert!(!dest.exists());
    assert_eq!(worktree_count(&repo), 1);
}

#[test]
fn applying_into_an_existing_directory_is_refused() {
    let dir = TempDir::new("apply-exists");
    let repo = fixture_repo(&dir);
    let base = Workspace::create(&repo, "HEAD", &dir.path().join("wt"))
        .unwrap()
        .base()
        .clone();
    let patch = validate_patch(UntrustedPatch::new(Vec::new()), 1 << 20).unwrap();
    let dest = dir.path().join("review");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("keep"), "x").unwrap();

    assert!(apply_in_clean_checkout(&repo, &base, &patch, &dest).is_err());
    assert!(dest.join("keep").exists());
}

#[test]
fn a_sparse_checkout_gives_the_box_no_more_than_it_has_itself() {
    let dir = TempDir::new("ws-sparse");
    let repo = fixture_repo(&dir);
    git(&repo, &["checkout", "-q", "README.md"]);
    git(&repo, &["sparse-checkout", "set", "--cone", "deep"]);
    assert!(!repo.join("src/lib.rs").exists());

    let ws = Workspace::create(&repo, "HEAD", &dir.path().join("wt")).unwrap();

    assert!(ws.path().join("README.md").exists());
    assert!(ws.path().join(LONG_PATH).exists());
    assert!(!ws.path().join("src/lib.rs").exists());
}

#[test]
fn a_cleanup_by_git_in_the_clean_checkout_deletes_nothing_of_the_repository() {
    let dir = TempDir::new("apply-gc");
    let repo = fixture_repo(&dir);
    // A commit that only another branch leads to.
    git(&repo, &["checkout", "-q", "-b", "side"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "only here"]);
    let side = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);
    let base = Workspace::create(&repo, "HEAD", &dir.path().join("wt"))
        .unwrap()
        .base()
        .clone();
    let patch =
        validate_patch(UntrustedPatch::new(MODIFY_LIB.as_bytes().to_vec()), 1 << 20).unwrap();
    let dest = dir.path().join("review");
    let objects = list_tree(&repo.join(".git/objects"));

    apply_in_clean_checkout(&repo, &base, &patch, &dest).unwrap();
    git(&dest, &["gc", "-q", "--prune=now"]);

    assert_eq!(list_tree(&repo.join(".git/objects")), objects);
    git(&repo, &["cat-file", "-e", side.trim()]);
}
