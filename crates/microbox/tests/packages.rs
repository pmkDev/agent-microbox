//! L1: a folder of prepared packages is copied into the box (INV-05), observed through the main
//! seam: what the run hands to the runtime, and how it ends.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use microbox::{
    ExitCode, HostEnv, Limits, PackagesRejection, RunOutcome, RunRequest, RunStatus, run,
};
use support::{
    Call, FakeRuntime, LONG_PATH, Script, SetupHang, TempDir, base_commit_with_policy, extract_tar,
    kvm_present, list_tree, read_events, request, set_executable,
};

/// A folder as a package fetch leaves it: 17 bytes in two files.
fn packages(dir: &TempDir) -> PathBuf {
    let folder = dir.path().join("packages");
    std::fs::create_dir_all(folder.join("wheels")).unwrap();
    std::fs::write(folder.join("wheels/six-1.17.0.whl"), "six wheel\n").unwrap();
    std::fs::write(folder.join("build.sh"), "#!/bin\n").unwrap();
    set_executable(&folder.join("build.sh"));
    folder
}

/// A request that hands `folder` to the box, on a host that can run boxes.
fn request_with(dir: &TempDir, folder: PathBuf) -> RunRequest {
    let mut req = request(dir, kvm_present(dir));
    req.packages = Some(folder);
    req
}

/// The run's own copy of the folder is gone from the state directory.
fn assert_no_copy_on_the_host(dir: &TempDir) {
    let state = dir.path().join("state");
    let left = if state.exists() {
        list_tree(&state)
    } else {
        Vec::new()
    };
    assert!(
        !left.iter().any(|path| path.contains("packages")),
        "{left:?}"
    );
}

/// The archive the box got, unless it got none.
fn copied(runtime: &FakeRuntime) -> Option<Vec<u8>> {
    runtime.calls().into_iter().find_map(|call| match call {
        Call::CopyInPackages(archive) => Some(archive),
        _ => None,
    })
}

#[test]
fn the_folder_is_copied_into_the_box_before_the_workspace_and_an_event_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("packages-ok");
    let runtime = FakeRuntime::new(Script::default());
    let folder = packages(&dir);

    let outcome = run(request_with(&dir, folder.clone()), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    let calls: Vec<String> = runtime.calls().iter().map(Call::short).collect();
    assert_eq!(
        calls[..5],
        [
            "start",
            "login_state",
            "copy_in packages",
            "copy_in",
            "exec"
        ]
    );
    let copy = extract_tar(&copied(&runtime).unwrap(), &dir.path().join("copy"));
    assert_eq!(
        list_tree(&copy),
        ["build.sh", "wheels", "wheels/six-1.17.0.whl"]
    );
    assert_eq!(
        std::fs::read(copy.join("wheels/six-1.17.0.whl")).unwrap(),
        b"six wheel\n"
    );
    let mode = |name: &str| copy.join(name).metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("build.sh"), 0o755);
    assert_eq!(mode("wheels/six-1.17.0.whl"), 0o644);

    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        [
            "run_started",
            "image_verified",
            "packages_copied",
            "run_finished"
        ]
    );
    assert_eq!(events[2]["files"], 2);
    assert_eq!(events[2]["bytes"], 17);
    assert!(events[2]["duration_ms"].is_u64());
    // The folder is the caller's: it stays as it was, and no copy stays on the host.
    assert_eq!(
        list_tree(&folder),
        ["build.sh", "wheels", "wheels/six-1.17.0.whl"]
    );
    assert_no_copy_on_the_host(&dir);
}

#[test]
fn a_run_without_a_folder_copies_no_packages() {
    let dir = TempDir::new("packages-none");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    assert_eq!(copied(&runtime), None);
    let events = std::fs::read_to_string(outcome.events_file.unwrap()).unwrap();
    assert!(!events.contains("packages_copied"), "{events}");
}

#[test]
fn names_are_copied_as_they_are() {
    let dir = TempDir::new("packages-names");
    let runtime = FakeRuntime::new(Script::default());
    let folder = dir.path().join("packages");
    let long = folder.join(LONG_PATH);
    std::fs::create_dir_all(long.parent().unwrap()).unwrap();
    std::fs::write(&long, "long\n").unwrap();
    std::fs::create_dir(folder.join("empty")).unwrap();
    for name in ["-rf", "..dots", "a b\nc", "\\101", ".hidden"] {
        std::fs::write(folder.join(name), name).unwrap();
    }

    let outcome = run(request_with(&dir, folder.clone()), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    let copy = extract_tar(&copied(&runtime).unwrap(), &dir.path().join("copy"));
    assert_eq!(list_tree(&copy), list_tree(&folder));
    assert_eq!(std::fs::read(copy.join("-rf")).unwrap(), b"-rf");
    assert_eq!(std::fs::read(copy.join(LONG_PATH)).unwrap(), b"long\n");
}

/// Runs with `folder` and expects it to be refused before a box starts; returns the reason, the
/// same in the outcome and in the `packages_rejected` event.
fn refused_with(dir: &TempDir, req: RunRequest) -> (PackagesRejection, String) {
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);
    assert_eq!(
        outcome.exit_code(),
        ExitCode::PackagesRejected,
        "{outcome:?}"
    );
    assert_eq!(outcome.exit_code().code(), 12);
    assert!(!runtime.started(), "a box was started");
    let events = read_events(outcome.events_file.as_ref().unwrap());
    let error = outcome.status.error().unwrap();
    assert_eq!(events[events.len() - 2]["type"], "packages_rejected");
    assert_eq!(events[events.len() - 2]["reason"], error);
    assert_eq!(events[events.len() - 1]["status"], "packages_rejected");
    assert_no_copy_on_the_host(dir);
    match outcome.status {
        RunStatus::PackagesRejected(rejection) => (rejection, error),
        other => panic!("{other:?}"),
    }
}

/// Puts one bad entry into an otherwise good folder and expects it to be named.
fn refused_entry(label: &str, path: &str, make: impl FnOnce(&Path)) -> String {
    let dir = TempDir::new(label);
    let folder = packages(&dir);
    make(&folder.join(path));
    let (rejection, error) = refused_with(&dir, request_with(&dir, folder));
    match rejection {
        PackagesRejection::EntryRefused { path: named, .. } => assert_eq!(named, path),
        other => panic!("{other:?}"),
    }
    error
}

#[test]
fn a_link_or_a_special_file_anywhere_in_the_folder_ends_the_run_before_a_box_starts() {
    let outside = TempDir::new("packages-outside");
    std::fs::write(outside.path().join("id"), "a file of the host\n").unwrap();

    for target in [
        outside.path().join("id"),    // a file outside
        outside.path().to_path_buf(), // a directory outside
        "../../../etc/passwd".into(),
        "six-1.17.0.whl".into(), // even a file next to it
        "no-such-file".into(),
    ] {
        let error = refused_entry("packages-link", "wheels/link", |path| {
            symlink(&target, path).unwrap();
        });
        assert!(error.contains("symbolic link"), "{target:?}: {error}");
    }

    let error = refused_entry("packages-hard-link", "wheels/hard", |path| {
        std::fs::hard_link(outside.path().join("id"), path).unwrap();
    });
    assert!(error.contains("hard link"), "{error}");

    // Opening a FIFO for reading would wait for a writer for ever.
    let error = refused_entry("packages-fifo", "wheels/pipe", |path| {
        let made = std::process::Command::new("mkfifo").arg(path).status();
        assert!(made.unwrap().success());
    });
    assert!(error.contains("neither a file nor a directory"), "{error}");

    let error = refused_entry("packages-socket", "wheels/socket", |path| {
        std::os::unix::net::UnixListener::bind(path).unwrap();
    });
    assert!(error.contains("neither a file nor a directory"), "{error}");
}

#[test]
fn a_folder_that_is_missing_a_file_or_a_link_is_refused() {
    let dir = TempDir::new("packages-folder");
    let folder = packages(&dir);
    let link = dir.path().join("link");
    symlink(&folder, &link).unwrap();
    // A trailing slash makes the system follow a link.
    let mut link_slash = link.clone().into_os_string();
    link_slash.push("/");

    for unusable in [
        dir.path().join("no-such-folder"),
        folder.join("build.sh"),
        link,
        link_slash.into(),
    ] {
        let (rejection, error) = refused_with(&dir, request_with(&dir, unusable.clone()));
        assert!(
            matches!(rejection, PackagesRejection::FolderUnusable { .. }),
            "{unusable:?}: {rejection:?}"
        );
        assert!(error.contains(unusable.to_str().unwrap()), "{error}");
    }
}

/// How long the slowest `change` that `copies_while` gets takes: one whole round of it.
const LONGEST_CHANGE_MS: u64 = 25;

/// Does `change` over and over, as fast as the system can, while `runs` runs copy `folder`. Returns
/// the archives of the runs that copied it and the reasons of those that refused it.
///
/// Each run starts a little later than the one before, up to `LONGEST_CHANGE_MS`. Without that, a
/// change that repeats in step with the runs meets all of them or none: a run waits in ticks of
/// 25 ms and until the folder's last change has settled.
fn copies_while(
    folder: &Path,
    runs: usize,
    change: impl Fn() + Sync,
) -> (Vec<Vec<u8>>, Vec<String>) {
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                change();
            }
        });
        let outcomes: Vec<_> = (0..runs)
            .map(|n| {
                std::thread::sleep(Duration::from_millis(n as u64 % LONGEST_CHANGE_MS));
                let dir = TempDir::new("packages-race");
                let runtime = FakeRuntime::new(Script::default());
                let outcome = run(request_with(&dir, folder.to_path_buf()), &runtime);
                (outcome.status, copied(&runtime))
            })
            .collect();
        stop.store(true, Ordering::Relaxed);
        let (mut copies, mut refusals) = (Vec::new(), Vec::new());
        for outcome in outcomes {
            match outcome {
                (RunStatus::Succeeded, Some(archive)) => copies.push(archive),
                (
                    status @ (RunStatus::PackagesRejected(_) | RunStatus::LoginStateFound { .. }),
                    None,
                ) => refusals.push(status.error().unwrap()),
                other => panic!("{other:?}"),
            }
        }
        println!("{} copied, {} refused", copies.len(), refusals.len());
        (copies, refusals)
    })
}

#[test]
fn an_entry_swapped_between_check_and_copy_is_copied_as_it_was_or_not_at_all() {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let dir = TempDir::new("packages-swap");
    let folder = packages(&dir);
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("six-1.17.0.whl"), "a file of the host\n").unwrap();
    let runtime = FakeRuntime::new(Script::default());
    let quiet = TempDir::new("packages-swap-quiet");
    run(request_with(&quiet, folder.clone()), &runtime);
    let untouched = copied(&runtime).unwrap();

    let intruder = dir.path().join("intruder");
    let link_to = |target: &Path| symlink(target, &intruder).unwrap();
    let fifo = || {
        let made = std::process::Command::new("mkfifo").arg(&intruder).status();
        assert!(made.unwrap().success());
    };
    let wheel = "wheels/six-1.17.0.whl";
    let cases: [(&str, &dyn Fn()); 3] = [
        (wheel, &|| link_to(&outside.join("six-1.17.0.whl"))),
        ("wheels", &|| link_to(&outside)),
        (wheel, &fifo),
    ];
    for (n, (name, make_intruder)) in cases.into_iter().enumerate() {
        make_intruder();
        let path = folder.join(name);
        let swap = || renameat_with(CWD, &path, CWD, &intruder, RenameFlags::EXCHANGE).unwrap();
        let (copies, refusals) = copies_while(&folder, 40, || {
            swap();
            swap();
        });
        assert!(!refusals.is_empty(), "case {n}: no run met the swap");
        assert!(
            copies.iter().all(|copy| *copy == untouched),
            "case {n}: something else than the folder's own file was copied"
        );
        std::fs::remove_file(&intruder).unwrap();
    }
}

#[test]
fn a_hard_link_that_comes_and_goes_during_the_copy_never_brings_in_the_file_behind_it() {
    // The link count alone does not show it: it is back to 1 once the name in the folder is gone,
    // and the file may be open by then.
    const OUTSIDE: &str = "a file of the host";
    let dir = TempDir::new("packages-hard-link-race");
    let folder = packages(&dir);
    let outside = dir.path().join("outside");
    std::fs::write(&outside, OUTSIDE).unwrap();
    let wheel = folder.join("wheels/six-1.17.0.whl");
    let beside = |name: &str| dir.path().join(name);

    // As a new name that is removed again, and as a file's name that is replaced again.
    let add_and_remove = || {
        std::fs::hard_link(&outside, folder.join("new")).unwrap();
        std::fs::remove_file(folder.join("new")).unwrap();
    };
    let replace = || {
        std::fs::hard_link(&outside, beside("link")).unwrap();
        std::fs::rename(beside("link"), &wheel).unwrap();
        std::fs::write(beside("own"), "six wheel\n").unwrap();
        std::fs::rename(beside("own"), &wheel).unwrap();
    };
    // Slow enough that the change is old when a run that met the link looks at the file again.
    let add_and_remove_slowly = || {
        std::fs::hard_link(&outside, folder.join("new")).unwrap();
        std::thread::sleep(Duration::from_millis(1));
        std::fs::remove_file(folder.join("new")).unwrap();
        std::thread::sleep(Duration::from_millis(24));
    };
    let attacks: [(&str, usize, &(dyn Fn() + Sync)); 3] = [
        ("add and remove", 150, &add_and_remove),
        ("add and remove slowly", 400, &add_and_remove_slowly),
        ("replace", 150, &replace),
    ];
    for (attack, runs, change) in attacks {
        let (copies, refusals) = copies_while(&folder, runs, change);
        assert!(!refusals.is_empty(), "{attack}");
        let leaks = |copy: &&Vec<u8>| copy.windows(OUTSIDE.len()).any(|w| w == OUTSIDE.as_bytes());
        let leaked = copies.iter().filter(leaks).count();
        assert_eq!(leaked, 0, "{attack}: the file outside got into the archive");
    }
}

#[test]
fn a_file_that_changes_its_size_while_it_is_copied_is_refused() {
    // The header with the size goes first: content of another size would shift what follows, and
    // the box would read content as the next header.
    const SIZE: u64 = 4 * 1024 * 1024;
    let dir = TempDir::new("packages-resize");
    let folder = packages(&dir);
    let wheel = std::fs::File::create(folder.join("wheels/six-1.17.0.whl")).unwrap();

    let (copies, refusals) = copies_while(&folder, 40, || {
        wheel.set_len(SIZE).unwrap();
        std::thread::sleep(Duration::from_millis(1));
        wheel.set_len(0).unwrap();
    });

    assert!(!refusals.is_empty());
    for refusal in refusals {
        assert!(refusal.contains("changed while"), "{refusal}");
    }
    for (n, archive) in copies.iter().enumerate() {
        let copy = extract_tar(archive, &dir.path().join(format!("copy-{n}")));
        let size = copy.join("wheels/six-1.17.0.whl").metadata().unwrap().len();
        assert!([0, SIZE].contains(&size), "{size}");
    }
}

#[test]
fn a_change_after_the_check_does_not_reach_the_box() {
    // The pre-start hook runs after the check and before the box starts.
    let dir = TempDir::new("packages-late");
    let runtime = FakeRuntime::new(Script::default());
    let folder = packages(&dir);
    let wheel = folder.join("wheels/six-1.17.0.whl");
    let mut req = request_with(&dir, folder);
    req.policy.base = Some(base_commit_with_policy(
        &dir,
        &format!(
            "[hooks]\npre_start = [{{ command = [\"cp\", \"/etc/hostname\", \"{}\"] }}]\n",
            wheel.display()
        ),
    ));

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    assert_ne!(std::fs::read(&wheel).unwrap(), b"six wheel\n");
    let copy = extract_tar(&copied(&runtime).unwrap(), &dir.path().join("copy"));
    assert_eq!(
        std::fs::read(copy.join("wheels/six-1.17.0.whl")).unwrap(),
        b"six wheel\n"
    );
}

#[test]
fn the_limit_is_the_size_of_the_archive_and_holds_for_any_kind_of_content() {
    assert_eq!(Limits::default().packages_bytes, 1024 * 1024 * 1024);
    let with_limit = |dir: &TempDir, folder: PathBuf, limit: u64| {
        let mut req = request_with(dir, folder);
        req.limits.packages_bytes = limit;
        req
    };
    let too_large = |dir: &TempDir, folder: PathBuf, limit: u64| {
        let (rejection, error) = refused_with(dir, with_limit(dir, folder, limit));
        assert_eq!(
            rejection,
            PackagesRejection::TooLarge { limit_bytes: limit }
        );
        assert!(error.contains("packages_bytes"), "{error}");
    };

    // Three entries with a header block each, two blocks of content, two at the end.
    let dir = TempDir::new("packages-limit");
    let folder = packages(&dir);
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(with_limit(&dir, folder.clone(), 7 * 512), &runtime);
    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    assert_eq!(copied(&runtime).unwrap().len(), 7 * 512);
    too_large(&dir, folder.clone(), 7 * 512 - 1);

    // A huge file that takes no space on the host is refused by its size, without reading it.
    let sparse = std::fs::File::create(folder.join("sparse")).unwrap();
    sparse.set_len(1 << 42).unwrap();
    too_large(&dir, folder.clone(), Limits::default().packages_bytes);
    std::fs::remove_file(folder.join("sparse")).unwrap();

    // Empty files and long names count too.
    for n in 0..100 {
        std::fs::write(folder.join(format!("empty-{n}")), "").unwrap();
    }
    too_large(&dir, folder.clone(), 100 * 512);
    let long = folder.join("x".repeat(250)).join("y".repeat(250));
    std::fs::create_dir_all(&long).unwrap();
    too_large(&dir, folder, 109 * 512);
}

#[test]
fn a_policy_sets_the_limit_but_cannot_name_a_folder() {
    let dir = TempDir::new("packages-policy");
    let mut req = request_with(&dir, packages(&dir));
    req.policy.base = Some(base_commit_with_policy(
        &dir,
        "[limits]\npackages_bytes = 1024\n",
    ));
    let (rejection, _) = refused_with(&dir, req);
    assert_eq!(rejection, PackagesRejection::TooLarge { limit_bytes: 1024 });

    let project = microbox::ProjectPolicy::from_toml("packages = \"/home\"\n");
    assert!(project.is_err(), "{project:?}");
    let profile = microbox::Profile::from_toml("p", "packages = \"/home\"\n");
    assert!(profile.is_err(), "{profile:?}");
}

#[test]
fn a_path_that_is_too_long_for_the_box_is_refused() {
    let dir = TempDir::new("packages-deep");
    let folder = packages(&dir);
    // The system takes no path this long in one call, so two halves are put together.
    let chain = |root: PathBuf, depth: usize| {
        let deepest = (0..depth).fold(root, |path, _| path.join("d".repeat(200)));
        std::fs::create_dir_all(&deepest).unwrap();
        deepest
    };
    let upper = chain(folder.join("upper"), 10);
    chain(dir.path().join("lower"), 11);
    std::fs::rename(dir.path().join("lower"), upper.join("lower")).unwrap();

    let (rejection, error) = refused_with(&dir, request_with(&dir, folder));

    assert!(
        matches!(rejection, PackagesRejection::EntryRefused { .. }),
        "{rejection:?}"
    );
    assert!(error.contains("path over 4000 bytes"), "{error}");
}

#[test]
fn a_secret_value_or_a_control_character_in_a_name_does_not_get_out() {
    // The quote and the backslash are escaped in a message.
    const DUMMY: &str = "dummy-secret'\\0000";
    let dir = TempDir::new("packages-redact");
    let folder = packages(&dir);
    symlink("x", folder.join(format!("{DUMMY}\u{1b}[2J"))).unwrap();
    let mut req = request_with(&dir, folder);
    req.policy.profiles = vec!["llm-anthropic".to_owned()];
    req.secrets.env = HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);
    let events_dir = req.events_dir.clone();

    let (_, error) = refused_with(&dir, req);

    assert!(!error.contains("dummy-secret"), "{error}");
    assert!(error.contains("[redacted:"), "{error}");
    assert!(!error.contains('\u{1b}'), "{error}");
    for file in list_tree(&events_dir) {
        let events = std::fs::read_to_string(events_dir.join(file)).unwrap();
        assert!(!events.contains("dummy-secret"), "{events}");
    }
}

/// Puts `files` (path, content) into an otherwise good folder and returns how the run ends.
fn run_with_files(dir: &TempDir, files: &[(&str, &str)]) -> (RunOutcome, FakeRuntime) {
    let folder = packages(dir);
    for (path, content) in files {
        let full = folder.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(request_with(dir, folder), &runtime);
    (outcome, runtime)
}

/// Expects the run to be refused for login state at `expected` in the folder before a box starts,
/// with the same refusal and event as for the workspace.
fn assert_login_state(
    dir: &TempDir,
    outcome: &RunOutcome,
    runtime: &FakeRuntime,
    expected: &[&str],
) {
    assert_eq!(
        outcome.exit_code(),
        ExitCode::LoginStateFound,
        "{outcome:?}"
    );
    assert!(
        matches!(&outcome.status, RunStatus::LoginStateFound { location, paths, .. }
            if location.as_str() == "packages" && paths == expected),
        "{:?}",
        outcome.status
    );
    assert!(!runtime.started(), "a box was started");
    let events = read_events(outcome.events_file.as_ref().unwrap());
    let found = &events[events.len() - 2];
    assert_eq!(found["type"], "login_state_found");
    assert_eq!(found["location"], "packages");
    assert_eq!(found["paths"], serde_json::json!(expected));
    assert_no_copy_on_the_host(dir);
}

#[test]
fn login_state_anywhere_in_the_folder_ends_the_run_before_a_box_starts() {
    // INV-24, by the rules of the workspace. The workspace skips its top-level `.git`, which is
    // not copied; here it is, so it is scanned.
    let dir = TempDir::new("packages-login");
    let (outcome, runtime) = run_with_files(
        &dir,
        &[
            (".claude/.credentials.json", "{}\n"),
            (".git/.netrc", "x\n"),
            ("wheels/.anthropic/keys/one", "x\n"),
        ],
    );
    assert_login_state(
        &dir,
        &outcome,
        &runtime,
        &[
            ".claude/.credentials.json",
            ".git/.netrc",
            "wheels/.anthropic/keys/one",
        ],
    );
}

#[test]
fn a_credential_directory_as_the_folder_ends_the_run_before_a_box_starts() {
    // INV-24: below such a folder, `credentials` is just a file name. The folder's own path says
    // what it is.
    for (folder, file) in [
        (".claude", ".credentials.json"),
        (".codex", "auth.json"),
        (".aws", "credentials"),
        (".docker", "config.json"),
        (".anthropic", "key"),
        // Not the credential directory itself, but part of its path.
        (".anthropic/keys/old", "one"),
        (".config", "gh/hosts.yml"),
        (".config/gcloud", "credentials.db"),
    ] {
        let dir = TempDir::new("packages-login-folder");
        let folder = dir.path().join("home").join(folder);
        let path = folder.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "dummy-secret-0000\n").unwrap();
        std::fs::write(folder.join("six-1.17.0.whl"), "six wheel\n").unwrap();
        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(request_with(&dir, folder.clone()), &runtime);
        // Below `.anthropic`, every file is login state.
        let expected: &[&str] = if folder.to_str().unwrap().contains(".anthropic") {
            &[file, "six-1.17.0.whl"]
        } else {
            &[file]
        };
        assert_login_state(&dir, &outcome, &runtime, expected);
        // Ordinary names alone would not say why.
        let error = outcome.status.error().unwrap();
        assert_eq!(
            error.contains("folder leads through `.anthropic`"),
            expected.len() == 2,
            "{error}"
        );
    }
}

#[test]
fn a_credential_directory_is_recognised_however_the_folder_is_written() {
    let dir = TempDir::new("packages-login-spelling");
    let folder = dir.path().join("home/.aws");
    std::fs::create_dir_all(folder.join("sso")).unwrap();
    std::fs::write(folder.join("credentials"), "dummy-secret-0000\n").unwrap();
    // A link on the way, whose name says nothing.
    symlink(&folder, dir.path().join("link")).unwrap();
    let absolute = folder.to_str().unwrap();
    let up = "../".repeat(std::env::current_dir().unwrap().components().count());
    for written in [
        format!("{absolute}/"),
        format!("{absolute}/."),
        format!("{absolute}/sso/.."),
        format!("{}/link/sso/..", dir.path().display()),
        format!("{up}{absolute}"),
    ] {
        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(request_with(&dir, PathBuf::from(&written)), &runtime);
        println!("{written}");
        assert_login_state(&dir, &outcome, &runtime, &["credentials"]);
    }
}

#[test]
fn a_folder_with_a_name_like_a_credential_directory_is_copied() {
    for folder in ["old.aws", ".aws/packages", ".aws-tools"] {
        let dir = TempDir::new("packages-lookalike");
        let folder = dir.path().join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("credentials"), "how to log in\n").unwrap();
        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(request_with(&dir, folder), &runtime);
        assert_eq!(outcome.status, RunStatus::Succeeded);
        assert!(copied(&runtime).is_some());
    }
}

#[test]
fn an_account_config_in_the_folder_counts_by_what_it_holds() {
    let dir = TempDir::new("packages-npmrc");
    // Longer than one read of the copy, with the entry across the end of the first.
    let split = format!(
        "{}\n_authToken=dummy-secret-0000\n",
        "#".repeat(64 * 1024 - 5)
    );
    let (outcome, runtime) = run_with_files(
        &dir,
        &[
            (".claude.json", "{ \"oauthAccount\": {} }\n"),
            ("a/.npmrc", "registry=https://registry.example/\n"),
            ("b/.npmrc", &split),
        ],
    );
    assert_login_state(&dir, &outcome, &runtime, &[".claude.json", "b/.npmrc"]);

    let dir = TempDir::new("packages-no-login");
    let (outcome, runtime) = run_with_files(
        &dir,
        &[
            (".claude.json", "{ \"theme\": \"dark\" }\n"),
            (".npmrc", "registry=https://registry.example/\n"),
            ("credentials", "how to log in\n"),
            (
                "netrc-1.0/src/netrc.rs",
                "// reads ~/.netrc, not _authToken\n",
            ),
        ],
    );
    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(copied(&runtime).is_some());
}

#[test]
fn login_state_that_comes_and_goes_during_the_copy_never_reaches_the_box() {
    // What is scanned is what is copied. A scan of the folder before the copy would miss a file
    // that is swapped in while the large one ahead of it is copied.
    const TOKEN: &str = "_authToken=dummy-secret-0000";
    let dir = TempDir::new("packages-login-race");
    let folder = packages(&dir);
    let large = std::fs::File::create(folder.join("a-large-one")).unwrap();
    large.set_len(6 * 1024 * 1024).unwrap();
    let npmrc = folder.join("wheels/.npmrc");
    std::fs::write(&npmrc, "registry=https://registry.example/\n").unwrap();
    let other = dir.path().join("other");
    std::fs::write(&other, TOKEN).unwrap();
    // Slow enough that the change is old when a run opens the file.
    let (copies, refusals) = copies_while(&folder, 60, || {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, &npmrc, CWD, &other, RenameFlags::EXCHANGE).unwrap();
        std::thread::sleep(Duration::from_millis(45));
    });
    let has_token = |copy: &&Vec<u8>| copy.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes());
    assert_eq!(copies.iter().filter(has_token).count(), 0);
    assert!(!copies.is_empty());
    assert!(
        refusals
            .iter()
            .any(|r| r.contains("login state in the packages")),
        "{refusals:?}"
    );
}

#[test]
fn a_control_character_in_the_path_of_login_state_does_not_get_out() {
    let dir = TempDir::new("packages-login-name");
    let (outcome, runtime) = run_with_files(&dir, &[("a\u{1b}[2J\nb/.netrc", "x\n")]);
    assert_login_state(&dir, &outcome, &runtime, &["a?[2J?b/.netrc"]);
}

#[test]
fn packages_wait_for_the_image_scan_and_count_towards_the_setup_limit() {
    // INV-24: nothing goes into a box whose image holds login state.
    let dir = TempDir::new("packages-login-state");
    let runtime = FakeRuntime::new(Script {
        login_state: Ok(vec!["/root/.claude/.credentials.json".to_owned()]),
        ..Script::default()
    });
    let outcome = run(request_with(&dir, packages(&dir)), &runtime);
    assert_eq!(outcome.exit_code(), ExitCode::LoginStateFound);
    assert_eq!(copied(&runtime), None);

    // INV-40: a copy that hangs ends with the setup limit, which destroys the box.
    let dir = TempDir::new("packages-hang");
    let runtime = FakeRuntime::new(Script {
        setup_hang: Some(SetupHang::CopyInPackages),
        ..Script::default()
    });
    let mut req = request_with(&dir, packages(&dir));
    req.limits.setup = Duration::from_millis(100);
    let outcome = run(req, &runtime);
    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert!(runtime.destroyed());
    let events = std::fs::read_to_string(outcome.events_file.unwrap()).unwrap();
    assert!(!events.contains("packages_copied"), "{events}");
}
