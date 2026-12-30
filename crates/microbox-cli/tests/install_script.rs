//! L1 checks of `install/install.sh` (ticket #143, ADR-0018), which a user pipes into `sh`. It
//! runs as the release has it, filled in by `.github/scripts/install-script.sh`, against a
//! stand-in for `curl` that serves files from a directory. Its programs are stand-ins too, so
//! their checksums are put in place of the pinned ones, and a file of the test in place of
//! `/dev/kvm`; nothing else in the script is changed. `install/test/run.sh` runs it unchanged
//! with the real programs in a fresh Ubuntu (CI: `install.yml`), and the release workflow with
//! the real signature.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// Shared with the checks of the workflows; this file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{Scratch, read, workspace_root};
// Shared with the tests of the update.
#[allow(dead_code)]
mod install_support;
use install_support::*;

const LIVE_DEMO: &str = "https://amp-live-demo.philippkoulen.workers.dev";
/// Everything it downloads, by the last part of the address.
const DOWNLOADS: [&str; 4] = [
    "microbox",
    "microbox.sigstore.json",
    "cosign-linux-amd64",
    "microsandbox-linux-x86_64.tar.gz",
];

const INSTALLED: [&str; 12] = [
    ".local",
    ".local/bin",
    ".local/bin/microbox",
    ".local/share",
    ".local/share/microbox",
    ".local/share/microbox/.lock",
    ".local/share/microbox/1.0.0",
    ".local/share/microbox/1.0.0/SHA256SUMS",
    ".local/share/microbox/1.0.0/microbox",
    ".local/share/microbox/1.0.0/microbox-private",
    ".local/share/microbox/1.0.0/microbox-private/cosign",
    ".local/share/microbox/1.0.0/microbox-private/libkrunfw.so.5.6.1",
];

#[test]
fn it_installs_microbox_its_runtime_and_cosign_in_the_home_directory() {
    let host = Host::new();

    let said = assert_done(&host.install());

    let mut expected: Vec<&str> = INSTALLED.to_vec();
    expected.push(".local/share/microbox/1.0.0/microbox-private/msb");
    assert_eq!(host.names(), expected);
    assert_eq!(host.installed_version(), "microbox 1.0.0\n");
    assert!(said.contains("microbox 1.0.0 is installed"), "{said}");
    // microbox takes them for its own.
    let program = host.home(".local/share/microbox/1.0.0/microbox");
    let copies = microbox::PrivateCopies::beside(&program).unwrap().unwrap();
    for program in [copies.msb(), copies.cosign()] {
        assert_eq!(program.metadata().unwrap().mode() & 0o777, 0o755);
    }
    assert_eq!(fs::read(copies.msb()).unwrap(), b"#!/bin/sh\necho msb\n");
}

#[test]
fn it_downloads_only_the_files_of_the_three_releases() {
    let host = Host::new();
    assert_done(&host.install());
    let release = "https://github.com/pmkDev/agent-microbox/releases/download/v1.0.0";
    let cosign = pinned("cosign_version");
    let runtime = pinned("runtime_version");
    assert_eq!(
        host.addresses(),
        [
            format!("{release}/microbox"),
            format!("{release}/microbox.sigstore.json"),
            format!(
                "https://github.com/sigstore/cosign/releases/download/{cosign}/cosign-linux-amd64"
            ),
            format!(
                "https://github.com/superradcompany/microsandbox/releases/download/v{runtime}/\
                 microsandbox-linux-x86_64.tar.gz"
            ),
        ]
    );
}

/// The identity is the one that the release workflow signs with and the documents name.
#[test]
fn the_signature_is_checked_for_the_release_workflow_on_this_tag() {
    let host = Host::new();
    assert_done(&host.install());

    let arguments = fs::read_to_string(host.path("cosign.arguments")).unwrap();
    let arguments: Vec<&str> = arguments.lines().collect();
    let [
        "verify-blob",
        "--trusted-root",
        _,
        "--bundle",
        _,
        "--certificate-identity",
        identity,
        "--certificate-oidc-issuer",
        issuer,
        program,
    ] = arguments[..]
    else {
        panic!("{arguments:?}")
    };
    assert_eq!(
        identity,
        "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v1.0.0"
    );
    assert_eq!(issuer, "https://token.actions.githubusercontent.com");
    assert!(program.ends_with("/1.0.0/microbox"), "{program}");
    assert_eq!(
        fs::read_to_string(host.path("cosign.keys")).unwrap().trim(),
        read("crates/microbox/src/image/sigstore-trusted-root.json").trim()
    );
    let environment = fs::read_to_string(host.path("cosign.environment")).unwrap();
    assert!(!environment.contains("COSIGN"), "{environment}");
    assert!(
        !environment.contains(&format!("HOME={}\n", host.path("home").display())),
        "cosign would write to the user's home: {environment}"
    );
}

/// Both with nothing installed and beside an older version, which stays the one that runs.
#[test]
fn one_changed_file_of_any_kind_is_refused_and_leaves_what_was_there() {
    for file in DOWNLOADS {
        for older in [false, true] {
            let host = Host::new();
            if older {
                assert_done(&host.install());
                host.serve("1.0.1");
                fs::remove_file(host.path("cosign.arguments")).unwrap();
            }
            let served = host.path("served").join(file);
            let mut bytes = fs::read(&served).unwrap();
            bytes.extend(b"\n");
            fs::write(&served, bytes).unwrap();
            let before = host.names();

            let done = host.install();

            assert_stopped(&done, "is not the file that this release was made with");
            assert_stopped(&done, &format!("/{file} "));
            // No program was started, not even to check another one.
            assert!(!host.path("cosign.arguments").exists(), "{file}");
            if older {
                assert_eq!(host.names(), before, "{file}");
                assert_eq!(host.installed_version(), "microbox 1.0.0\n");
            } else {
                assert!(!host.home(".local/bin/microbox").exists());
                assert!(!host.home(".local/share/microbox/1.0.0").exists());
            }
        }
    }
}

#[test]
fn a_signature_that_cosign_refuses_ends_the_installation() {
    let host = Host::new();
    assert_done(&host.install());
    host.serve("1.0.1");
    host.dir.write("cosign.refuses", "");
    let before = host.names();

    let done = host.install();

    assert_stopped(&done, "no matching signature");
    assert_stopped(
        &done,
        "the signature of microbox is not the one of its release workflow",
    );
    assert_eq!(host.names(), before);
    assert_eq!(host.installed_version(), "microbox 1.0.0\n");
}

#[test]
fn a_download_that_fails_leaves_what_was_there() {
    for file in DOWNLOADS {
        let host = Host::new();
        assert_done(&host.install());
        host.serve("1.0.1");
        fs::remove_file(host.path("served").join(file)).unwrap();
        let before = host.names();
        assert_stopped(&host.install(), "cannot download");
        assert_eq!(host.names(), before, "{file}");
        assert_eq!(host.installed_version(), "microbox 1.0.0\n");
    }
}

/// The real `curl`, with a server of this test in GitHub's place, and 1 second and 1 more try where
/// the script says more. `timeout` ends a download that the script would let stand still for good.
const REAL_CURL: &str = r#"#!/bin/sh
option=''
for argument; do
  shift
  case "$option" in
    --proto) set -- "$@" =http ;;
    --speed-time|--retry) set -- "$@" 1 ;;
    *) set -- "$@" "$argument" ;;
  esac
  option="$argument"
done
exec timeout 60 /usr/bin/curl --connect-to github.com:80:127.0.0.1:PORT "$@"
"#;

/// The connection stays, and nothing comes any more: before the answer, or in the middle of a file.
#[test]
fn a_download_that_stands_still_ends_with_an_error() {
    let answers = ["", "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\na part"];
    // Side by side, because each waits.
    std::thread::scope(|both| {
        for answer in answers {
            both.spawn(move || it_gives_up_after(answer));
        }
    });
}

/// The server sends `answer` and then nothing.
fn it_gives_up_after(answer: &'static str) {
    let host = Host::new();
    assert_done(&host.install());
    host.serve("1.0.1");
    let before = host.names();
    let github = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = github.local_addr().unwrap().port().to_string();
    let script = fs::read_to_string(host.path("install.sh")).unwrap();
    let script = script.replace("https://github.com/pmkDev", "http://github.com/pmkDev");
    host.dir.write("install.sh", &script);
    host.dir.program("curl", &REAL_CURL.replace("PORT", &port));
    let tries = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&tries);
    std::thread::spawn(move || {
        let mut open = Vec::new();
        for connection in github.incoming() {
            let mut connection = connection.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = connection.read(&mut [0; 4096]);
            let _ = connection.write_all(answer.as_bytes());
            open.push(connection);
        }
    });

    let done = host.install();

    assert_stopped(&done, "curl: (28) Operation too slow");
    assert_stopped(&done, "cannot download");
    assert_stopped(&done, "What was installed before is unchanged");
    assert_eq!(tries.load(Ordering::SeqCst), 2, "{answer:?}");
    assert_eq!(host.names(), before);
    assert_eq!(host.installed_version(), "microbox 1.0.0\n");
}

#[test]
fn a_program_that_does_not_start_here_is_not_installed() {
    let host = Host::new();
    assert_done(&host.install());
    host.dir.write("served/microbox", "#!/bin/sh\nexit 127\n");
    fs::copy(host.path("served/microbox"), host.path("dist/microbox")).unwrap();
    let script = fs::read_to_string(host.path("install.sh")).unwrap();
    let old = sha256(&host.home(".local/share/microbox/1.0.0/microbox"));
    let new = sha256(&host.path("served/microbox"));
    host.dir.write(
        "install.sh",
        &script
            .replace(&old, &new)
            .replace("version='1.0.0'", "version='1.0.1'"),
    );

    assert_stopped(&host.install(), "does not start on this system");
    assert_eq!(host.installed_version(), "microbox 1.0.0\n");
}

/// What `uname` and `getconf` say, and what is wrong with it, if anything.
#[test]
fn an_unsupported_system_is_refused_before_anything_changes() {
    let fine = ("Linux", "x86_64", "glibc 2.39", "64");
    for (system, wrong) in [
        (("Darwin", "x86_64", "", "64"), Some("not Linux")),
        (("Linux", "aarch64", "glibc 2.39", "64"), Some("aarch64")),
        (("Linux", "i686", "glibc 2.39", "32"), Some("i686")),
        (("Linux", "x86_64", "", "64"), Some("no glibc")),
        (("Linux", "x86_64", "glibc 2.38", "64"), Some("glibc 2.38")),
        (("Linux", "x86_64", "glibc 2.4", "64"), Some("glibc 2.4")),
        (("Linux", "x86_64", "glibc 1.99", "64"), Some("glibc 1.99")),
        (("Linux", "x86_64", "glibc 2.39", "32"), Some("32-bit")),
        (fine, None),
        (("Linux", "x86_64", "glibc 2.100", "64"), None),
        (("Linux", "x86_64", "glibc 2.40.9000", "64"), None),
        (("Linux", "x86_64", "glibc 3.0", "64"), None),
    ] {
        let host = Host::new();
        let (kernel, machine, libc, bits) = system;
        host.system(kernel, machine, libc, bits);
        let done = host.install();
        let Some(wrong) = wrong else {
            assert_done(&done);
            continue;
        };
        assert_stopped(&done, wrong);
        assert_stopped(&done, LIVE_DEMO);
        assert_stopped(&done, "Nothing was changed");
        assert_eq!(host.names(), Vec::<String>::new(), "{system:?}");
        assert_eq!(host.addresses(), Vec::<String>::new(), "{system:?}");
    }
}

/// The runtime's sockets are below it. The adapter has the same limit (`private_runtime`).
#[test]
fn a_home_directory_that_is_too_long_for_a_box_is_refused_before_anything_changes() {
    let host = Host::new();
    let script = fs::read(host.path("install.sh")).unwrap();
    for (bytes, letter, fits) in [
        (37, "m", false),
        (90, "m", false),
        (37, "ä", false),
        (36, "m", true),
    ] {
        let mut home = host.path("").display().to_string();
        while home.len() < bytes {
            home.push_str(letter);
        }
        fs::create_dir(&home).unwrap();

        let done = host.pipe_at(&script, &host.dir.search_path(), Path::new(&home));

        if fits {
            assert_done(&done);
            continue;
        }
        assert_stopped(&done, "at most 36 bytes");
        assert_stopped(&done, &home);
        assert_stopped(&done, "Nothing was changed");
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
        assert_eq!(host.addresses(), Vec::<String>::new());
        fs::remove_dir(&home).unwrap();
    }
}

/// A box needs KVM, the installation does not: it says so and goes on. `install/test/run.sh` has
/// the case that KVM is there but the user may not use it.
#[test]
fn a_machine_without_kvm_gets_a_notice_and_the_installation() {
    let host = Host::new();
    let notice = "microbox starts no box without it";
    let done = host.install();
    assert_done(&done);
    assert!(!String::from_utf8_lossy(&done.stderr).contains(notice));

    fs::remove_file(host.path("kvm")).unwrap();
    host.serve("1.0.1");
    let done = host.install();
    assert_done(&done);
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains(notice), "{said}");
    assert_eq!(host.installed_version(), "microbox 1.0.1\n");
}

#[test]
fn a_missing_tool_is_named_before_anything_changes() {
    let host = Host::new();
    // A `PATH` with everything the script needs but one program.
    let tools = "cat chmod cp env find flock grep gzip id ln mkdir mktemp mv readlink rm sh sha256sum tar wc";
    for tool in tools.split_whitespace() {
        let real = PathBuf::from("/usr/bin").join(tool);
        fs::create_dir_all(host.path("few")).unwrap();
        symlink(real, host.path("few").join(tool)).unwrap();
    }
    for tool in ["uname", "getconf"] {
        symlink(host.path("bin").join(tool), host.path("few").join(tool)).unwrap();
    }
    let script = fs::read(host.path("install.sh")).unwrap();
    let few = host.path("few").display().to_string();
    assert_stopped(&host.pipe(&script, &few), "the program `curl`");
    assert_eq!(host.names(), Vec::<String>::new());
    // The control: it is the only one missing.
    fs::copy(host.path("bin/curl"), host.path("few/curl")).unwrap();
    assert_done(&host.pipe(&script, &few));
}

#[test]
fn a_second_run_downloads_and_changes_nothing() {
    let host = Host::new();
    assert_done(&host.install());
    let before = host.everything();
    let addresses = host.addresses();

    let said = assert_done(&host.install());

    assert!(
        said.contains("microbox 1.0.0 is already installed"),
        "{said}"
    );
    assert_eq!(host.everything(), before);
    assert_eq!(host.addresses(), addresses);
}

#[test]
fn a_new_version_comes_beside_the_old_one_and_the_link_moves_to_it() {
    let host = Host::new();
    assert_done(&host.install());
    host.serve("1.0.1");
    assert_done(&host.install());
    assert_eq!(host.installed_version(), "microbox 1.0.1\n");
    // A run of the old one that is still going on keeps its programs.
    assert!(host.home(".local/share/microbox/1.0.0/microbox").exists());
}

/// A directory with a default ACL gives what is made in it the ACL's modes, whatever the umask is.
/// Here `mkdir` does. microbox refuses private copies that others can write to.
#[test]
fn modes_that_come_from_the_directory_above_do_not_count() {
    let host = Host::new();
    host.dir
        .program("mkdir", "#!/bin/sh\nexec /usr/bin/mkdir -m 0775 \"$@\"\n");
    assert_done(&host.install());
    let program = host.home(".local/share/microbox/1.0.0/microbox");
    microbox::PrivateCopies::beside(&program).unwrap().unwrap();
    // It does not count as damaged either.
    assert!(assert_done(&host.install()).contains("is already installed"));
}

/// Damaged, or with modes that microbox refuses: installing again repairs it.
#[test]
fn a_damaged_installation_is_replaced() {
    let version = ".local/share/microbox/1.0.0";
    type Damage<'a> = (&'a str, &'a dyn Fn(&Path));
    let damages: [Damage; 5] = [
        ("microbox", &|file| fs::write(file, "changed").unwrap()),
        ("microbox-private/msb", &|file| {
            fs::remove_file(file).unwrap()
        }),
        ("microbox-private/cosign", &|file| {
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }),
        ("microbox-private", &|file| {
            fs::set_permissions(file, fs::Permissions::from_mode(0o775)).unwrap();
        }),
        ("SHA256SUMS", &|file| fs::remove_file(file).unwrap()),
    ];
    for (file, damage) in damages {
        let host = Host::new();
        assert_done(&host.install());
        let names = host.names();
        damage(&host.home(version).join(file));

        assert_done(&host.install());

        assert_eq!(host.names(), names, "{file}");
        assert_eq!(host.installed_version(), "microbox 1.0.0\n", "{file}");
        let program = host.home(version).join("microbox");
        microbox::PrivateCopies::beside(&program).unwrap().unwrap();
        let before = host.everything();
        assert_done(&host.install());
        assert_eq!(host.everything(), before, "{file}: replaced once");
    }
}

/// Killed at any moment, which no trap sees: the version from before still runs, and running it
/// again finishes the installation and leaves nothing of the first attempt.
#[test]
fn an_installation_that_was_killed_can_be_repeated() {
    let mut moments = 0;
    for at in 1.. {
        let host = Host::new();
        assert_done(&host.install());
        host.serve("1.0.1");
        for tool in ["chmod", "ln", "mkdir", "mktemp", "mv", "rm", "tar"] {
            host.dir.program(tool, STEP);
        }
        host.dir.write("kill-at", &at.to_string());

        let done = host.install();

        let steps: u32 = fs::read_to_string(host.path("steps"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        if done.status.success() {
            assert!(steps < at, "step {at} killed nobody");
            break;
        }
        moments = at;
        let version = host.installed_version();
        assert!(
            ["microbox 1.0.0\n", "microbox 1.0.1\n"].contains(&version.as_str()),
            "killed at step {at}: {version:?}"
        );
        host.dir.write("kill-at", "0");
        assert_done(&host.install());
        assert_eq!(host.installed_version(), "microbox 1.0.1\n", "step {at}");
        let left: Vec<String> = host
            .names()
            .into_iter()
            .filter(|name| name.contains(".install-") || name.contains("microbox-new"))
            .collect();
        assert!(left.is_empty(), "step {at}: {left:?}");
    }
    assert!(moments >= 10, "only {moments} moments");
}

#[test]
fn two_installations_at_the_same_time_do_not_mix() {
    let host = Host::new();
    assert_done(&host.install());
    host.serve("1.0.1");
    let lock = fs::File::open(host.home(".local/share/microbox/.lock")).unwrap();
    lock.lock().unwrap();
    assert_stopped(&host.install(), "another installation is running");
    assert_eq!(host.installed_version(), "microbox 1.0.0\n");
    drop(lock);
    assert_done(&host.install());
}

/// A connection that breaks off gives `sh` the beginning of the script, wherever it ends.
#[test]
fn a_script_that_arrived_only_in_part_does_nothing() {
    let host = Host::new();
    let script = fs::read(host.path("install.sh")).unwrap();
    let last_line = script.len() - "main \"$@\" < /dev/null\n".len();
    assert!(script[last_line..].starts_with(b"main "));
    let line_ends = script[..last_line]
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(at, _)| at + 1);
    let ends: Vec<usize> = line_ends
        .chain((0..last_line).step_by(97))
        .chain(last_line..last_line + 4)
        .collect();
    for end in ends {
        host.pipe(&script[..end], &host.dir.search_path());
        assert_eq!(host.names(), Vec::<String>::new(), "after {end} bytes");
        assert_eq!(host.addresses(), Vec::<String>::new(), "after {end} bytes");
    }
}

#[test]
fn a_microbox_that_somebody_else_put_there_stays() {
    for link in [false, true] {
        let host = Host::new();
        fs::create_dir_all(host.home(".local/bin")).unwrap();
        let place = host.home(".local/bin/microbox");
        if link {
            symlink("/opt/microbox", &place).unwrap();
        } else {
            fs::write(&place, "my own").unwrap();
        }
        let before = host.everything();
        assert_stopped(&host.install(), "not from this script");
        assert_eq!(host.everything(), before);
    }
}

/// No shell profile is changed: the script only says what to do.
#[test]
fn it_says_when_the_directory_is_not_on_the_path_or_not_the_first() {
    let host = Host::new();
    let said = assert_done(&host.install());
    let hint = "export PATH=\"$HOME/.local/bin:$PATH\"";
    assert!(said.contains("is not on your PATH"), "{said}");
    assert!(said.contains(hint), "{said}");

    let script = fs::read(host.path("install.sh")).unwrap();
    let bin = host.home(".local/bin").display().to_string();
    let first = format!("{bin}:{}", host.dir.search_path());
    let said = assert_done(&host.pipe(&script, &first));
    assert!(!said.contains("PATH"), "{said}");

    host.dir.program("microbox", "#!/bin/sh\n");
    let last = format!("{}:{bin}", host.dir.search_path());
    let said = assert_done(&host.pipe(&script, &last));
    assert!(said.contains("Another microbox comes first"), "{said}");
}

/// Nobody can point the script of a release somewhere else, which is why the tests bring their
/// own `curl`: it knows no option and no variable for it.
#[test]
fn nothing_but_the_home_directory_comes_from_outside() {
    let template = read(TEMPLATE);
    let mut variables = BTreeSet::new();
    for line in template
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
    {
        for part in line.split('$').skip(1) {
            let name: String = part
                .trim_start_matches('{')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name.chars().any(|c| c.is_ascii_uppercase()) {
                variables.insert(name);
            }
        }
    }
    assert_eq!(
        variables.iter().map(String::as_str).collect::<Vec<_>>(),
        ["HOME", "PATH"]
    );

    let host = Host::new();
    let script = host.path("install.sh");
    let done = Command::new("sh")
        .arg(script)
        .arg("--prefix=/tmp")
        .env("HOME", host.path("home"))
        .output()
        .unwrap();
    assert_stopped(&done, "takes no options");
}

#[test]
fn the_template_on_main_installs_nothing() {
    let host = Host::new();
    let done = host.pipe(read(TEMPLATE).as_bytes(), &host.dir.search_path());
    assert_stopped(&done, "this is the template");
    assert_eq!(host.names(), Vec::<String>::new());
}

#[test]
fn the_script_of_a_release_is_not_made_from_half_of_its_files() {
    for (missing, tag) in [
        ("microbox", "v1.0.0"),
        ("microbox.sigstore.json", "v1.0.0"),
        ("", "1.0.0"),
        ("", "v1.0.0/x"),
        ("", "v1.0.0\nv1.0.0"),
    ] {
        let dir = Scratch::new();
        dir.write("microbox", "program");
        dir.write("microbox.sigstore.json", "signature");
        assert!(try_fill_in(&dir.path(""), "v1.0.0").status.success());
        // The one for Windows is beside it, as it is in the repository.
        assert_eq!(
            fs::read(dir.path("install.ps1")).unwrap(),
            fs::read(workspace_root().join("install/install.ps1")).unwrap()
        );
        fs::remove_file(dir.path("install.sh")).unwrap();
        if !missing.is_empty() {
            dir.write(missing, "");
        }
        let done = try_fill_in(&dir.path(""), tag);
        assert!(!done.status.success(), "{missing:?} {tag:?}");
        assert!(!dir.path("install.sh").exists(), "{missing:?} {tag:?}");
    }
}
