//! L1: which `msb` and `cosign` belong to an installation (ADR-0018): only a directory beside the
//! program itself, and only when nobody but the owner of the program can have put it there.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};

use microbox::PrivateCopies;
use support::TempDir;

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// An installation as `install.sh` leaves it. Returns the program and the private directory.
fn installed(dir: &TempDir) -> (PathBuf, PathBuf) {
    let program = dir.path().join("1.0.0/microbox");
    let private = dir.path().join("1.0.0/microbox-private");
    fs::create_dir_all(&private).unwrap();
    mode(&private, 0o755);
    for (file, bits) in [
        (program.clone(), 0o755),
        (private.join("msb"), 0o755),
        (private.join("cosign"), 0o755),
        (private.join("libkrunfw.so.5.6.1"), 0o644),
    ] {
        fs::write(&file, "dummy").unwrap();
        mode(&file, bits);
    }
    (program, private)
}

fn refusal(program: &Path) -> String {
    PrivateCopies::beside(program).unwrap_err().to_string()
}

#[test]
fn the_copies_beside_the_program_are_its_own() {
    let dir = TempDir::new("private");
    let (program, private) = installed(&dir);

    let copies = PrivateCopies::beside(&program).unwrap().unwrap();

    assert_eq!(copies.msb(), private.join("msb"));
    assert_eq!(copies.cosign(), private.join("cosign"));
}

/// The CLI image and `cargo build`: there both programs come from the host, also when they lie in
/// the same directory as `microbox`.
#[test]
fn a_program_without_the_private_directory_has_none() {
    let dir = TempDir::new("private-none");
    for name in ["microbox", "msb", "cosign"] {
        fs::write(dir.path().join(name), "dummy").unwrap();
    }
    let found = PrivateCopies::beside(&dir.path().join("microbox")).unwrap();
    assert!(found.is_none(), "{found:?}");
}

/// Falling back to the host's programs would hide it.
#[test]
fn an_incomplete_directory_is_refused() {
    for missing in ["msb", "cosign"] {
        let dir = TempDir::new("private-missing");
        let (program, private) = installed(&dir);
        fs::remove_file(private.join(missing)).unwrap();
        let error = refusal(&program);
        assert!(error.contains(&format!("has no `{missing}`")), "{error}");
        assert!(error.contains(private.to_str().unwrap()), "{error}");
    }
}

#[test]
fn copies_that_others_can_write_to_are_refused() {
    for (entry, bits) in [
        ("", 0o775),
        ("", 0o1777),
        ("msb", 0o775),
        ("cosign", 0o757),
        ("libkrunfw.so.5.6.1", 0o666),
    ] {
        let dir = TempDir::new("private-writable");
        let (program, private) = installed(&dir);
        mode(&private.join(entry), bits);
        let error = refusal(&program);
        assert!(error.contains("can be written by other users"), "{error}");
        assert!(error.contains(entry), "{error}");
    }
}

#[test]
fn a_link_in_place_of_the_directory_or_of_a_copy_is_refused() {
    let dir = TempDir::new("private-link");
    let (program, private) = installed(&dir);
    let moved = dir.path().join("moved");
    fs::rename(&private, &moved).unwrap();
    symlink(&moved, &private).unwrap();
    let error = refusal(&program);
    assert!(error.contains("is not a directory"), "{error}");

    for entry in ["msb", "cosign", "libkrunfw.so.5.6.1"] {
        let dir = TempDir::new("private-link");
        let (program, private) = installed(&dir);
        let outside = dir.path().join("outside");
        fs::rename(private.join(entry), &outside).unwrap();
        symlink(&outside, private.join(entry)).unwrap();
        let error = refusal(&program);
        assert!(error.contains("is not a regular file"), "{error}");
    }
}

/// Whoever can only create files where the program lies, for example in `/tmp`, does not decide
/// what it starts.
#[test]
fn copies_of_another_user_are_refused() {
    let dir = TempDir::new("private-owner");
    let (program, private) = installed(&dir);
    let me = fs::metadata(&program).unwrap().uid();
    for entry in ["", "msb", "cosign", "libkrunfw.so.5.6.1"] {
        let entry = private.join(entry);
        if me == 0 {
            // Root gives a copy away ...
            chown(&entry, Some(65534), None).unwrap();
        } else {
            // ... and anyone else has copies beside a program of root.
            fs::remove_file(&program).unwrap();
            symlink("/bin/true", &program).unwrap();
        }
        let error = refusal(&program);
        assert!(error.contains("belongs to another user"), "{error}");
        if me == 0 {
            chown(&entry, Some(0), None).unwrap();
        }
    }
}
