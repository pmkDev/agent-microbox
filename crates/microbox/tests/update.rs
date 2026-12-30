//! L1: how `microbox` finds, offers and installs a newer release (INV-07, ADR-0020), with stand-ins
//! for `curl` and `cosign`. That the real `install.sh` then leaves the old version working is
//! tested with the real binary (`microbox-cli/tests/update.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use microbox::{
    ExitCode, Installation, NotUpdatable, ReleaseVersion, Screen, UpdateError, Updater,
};
use support::claude::Written;
use support::{TempDir, script};

const HOUR: Duration = Duration::from_secs(60 * 60);
const PAGE: &str = "https://github.com/pmkDev/agent-microbox/releases/tag/";
/// Notes its arguments, and gives what is in the file named like the last part of the address.
const CURL: &str = r#"cd "${0%/*}"
printf '%s\n' "$@" >> asked
env > curl.environment
for address; do :; done
[ -e "served/${address##*/}" ] || { echo 'curl: (22) 404' >&2; exit 22; }
cat "served/${address##*/}""#;
/// Notes its arguments, its environment and what it was to check, and agrees unless asked not to.
const COSIGN: &str = r#"host="${0%/.local/share/*}"
printf '%s\n' "$@" > "$host/cosign.arguments"
env > "$host/cosign.environment"
cat > "$host/cosign.keys"
for file; do :; done
cat "$file" > "$host/cosign.checked"
[ ! -e "$host/cosign.refuses" ] || { echo 'Error: no matching signature' >&2; exit 1; }"#;

fn version(text: &str) -> ReleaseVersion {
    ReleaseVersion::parse(text).unwrap()
}

/// A screen that nobody looks at.
fn silent() -> Screen {
    Screen::new(io::sink(), false)
}

/// A user with microbox 1.2.3 from `install.sh`.
struct Host {
    dir: TempDir,
    curl: PathBuf,
}

impl Host {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let curl = script(&dir, "curl", CURL);
        let host = Self { dir, curl };
        host.add("1.2.3");
        host.link("1.2.3");
        host.answer("v1.3.0");
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        // As the kernel names the running program.
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn program(&self, version: &str) -> PathBuf {
        self.path(".local/share/microbox")
            .join(version)
            .join("microbox")
    }

    fn add(&self, version: &str) {
        let program = self.program(version);
        let private = program.with_file_name("microbox-private");
        fs::create_dir_all(&private).unwrap();
        for dir in [private.parent().unwrap(), &private] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(&program, "dummy").unwrap();
        for (name, body) in [("cosign", COSIGN), ("msb", "")] {
            let made = script(&self.dir, name, body);
            fs::rename(made, private.join(name)).unwrap();
        }
    }

    fn link(&self, version: &str) {
        let link = self.path(".local/bin/microbox");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&link);
        symlink(self.program(version), link).unwrap();
    }

    fn serve(&self, name: &str, content: &str) {
        fs::create_dir_all(self.path("served")).unwrap();
        fs::write(self.path("served").join(name), content).unwrap();
    }

    /// Makes the release with this tag the newest one.
    fn answer(&self, tag: &str) {
        self.serve("latest", &format!("{PAGE}{tag}"));
    }

    fn installation(&self) -> Result<Installation, NotUpdatable> {
        Installation::of(&self.program("1.2.3"), Some(&self.path("")), "1.2.3")
    }

    fn updater(&self) -> Updater {
        Updater::new(self.installation().unwrap(), self.path("state")).with_curl(&self.curl)
    }

    fn offer(&self, now: SystemTime) -> Option<String> {
        self.updater().offer(now).map(|version| version.to_string())
    }

    /// How often curl was started.
    fn questions(&self) -> usize {
        let asked = fs::read_to_string(self.path("asked")).unwrap_or_default();
        asked.lines().filter(|line| *line == "--url").count()
    }

    /// Serves a release whose `install.sh` moves the link, and notes that it ran.
    fn release(&self, version: &str) {
        self.serve(
            "install.sh",
            &format!(
                "#!/bin/sh\nversion='{version}'\nenv > '{ran}'\necho 'it says something'\n\
                 mkdir -p '{dir}'\n\
                 echo new > '{dir}/microbox'\n\
                 ln -sfn '{dir}/microbox' '{link}'\n",
                dir = self.program(version).parent().unwrap().display(),
                ran = self.path("ran").display(),
                link = self.path(".local/bin/microbox").display()
            ),
        );
        self.serve("install.sh.sigstore.json", "the signature\n");
    }
}

#[test]
fn versions_are_three_numbers_and_compared_as_numbers() {
    for text in ["0.4.0", "10.20.30", "0.0.0"] {
        assert_eq!(version(text).to_string(), text);
    }
    for text in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "1.2.3-rc.1",
        "1.2.3+k3s1",
        "01.2.3",
        "1.2.03",
        "1..3",
        "1.2.",
        " 1.2.3",
        "1.2.3\n",
        "+1.2.3",
        "-1.2.3",
        "1.2.3/../x",
        "1.2.99999999999",
        "1.2.٣",
    ] {
        assert_eq!(ReleaseVersion::parse(text), None, "{text:?}");
    }
    let mut versions = ["0.10.0", "1.0.0", "0.9.10", "0.9.9", "0.9.0"].map(version);
    versions.sort();
    let sorted = ["0.9.0", "0.9.9", "0.9.10", "0.10.0", "1.0.0"].map(version);
    assert_eq!(versions, sorted);
}

#[test]
fn a_newer_release_is_offered_and_an_equal_or_older_one_is_not() {
    for (tag, offered) in [
        ("v1.2.4", Some("1.2.4")),
        ("v1.10.0", Some("1.10.0")),
        ("v2.0.0", Some("2.0.0")),
        ("v1.2.3", None),
        ("v1.2.2", None),
        ("v0.9.9", None),
    ] {
        let host = Host::new("update-offer");
        host.answer(tag);
        assert_eq!(host.offer(SystemTime::now()).as_deref(), offered, "{tag}");
        assert_eq!(host.questions(), 1);
    }
    assert_eq!(version("1.3.0").notes(), format!("{PAGE}v1.3.0"));
}

/// Nobody who can change the answer gets more into it than a number.
#[test]
fn an_answer_that_is_not_exactly_a_release_of_this_repository_offers_nothing() {
    for answer in [
        "",
        "https://github.com/pmkDev/agent-microbox/releases",
        "https://github.com/pmkDev/agent-microbox/releases/tag/v1.3.0-rc.1",
        "https://github.com/pmkDev/agent-microbox/releases/tag/v1.3.0?x",
        "https://github.com/pmkDev/agent-microbox/releases/tag/v1.3.0\nv1.4.0",
        "https://github.com/pmkDev/agent-microbox/releases/tag/1.3.0",
        "https://github.com/someone/agent-microbox/releases/tag/v1.3.0",
        "https://example.org/pmkDev/agent-microbox/releases/tag/v1.3.0",
        "http://github.com/pmkDev/agent-microbox/releases/tag/v1.3.0",
        "\u{1b}[2Jv1.3.0",
    ] {
        let host = Host::new("update-answer");
        host.serve("latest", answer);
        assert_eq!(host.offer(SystemTime::now()), None, "{answer:?}");
        // A user who asked for it gets an error, without what was in the answer.
        let error = host.updater().newest(SystemTime::now()).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::InternalError);
        assert_eq!(
            error.to_string(),
            "cannot find out which release is the newest: GitHub's answer names no release"
        );
    }
}

/// No version, no name, no token: what everybody sends.
#[test]
fn the_question_says_nothing_about_who_asks() {
    let host = Host::new("update-question");
    host.offer(SystemTime::now()).unwrap();
    assert_eq!(
        fs::read_to_string(host.path("asked")).unwrap(),
        "-q\n--silent\n--show-error\n--fail\n--proto\n=https\n--connect-timeout\n30\n\
         --max-time\n2\n--user-agent\nmicrobox\n--output\n/dev/null\n--write-out\n\
         %{redirect_url}\n--url\nhttps://github.com/pmkDev/agent-microbox/releases/latest\n"
    );
    let environment = fs::read_to_string(host.path("curl.environment")).unwrap();
    assert!(!environment.contains("CARGO"), "{environment}");
}

#[test]
fn it_asks_once_in_24_hours_whatever_the_answer_is() {
    let host = Host::new("update-daily");
    let start = SystemTime::now();
    assert!(host.offer(start).is_some());
    for later in [Duration::ZERO, HOUR, 24 * HOUR - Duration::from_secs(2)] {
        assert_eq!(host.offer(start + later), None);
    }
    assert_eq!(host.questions(), 1);
    assert!(host.offer(start + 24 * HOUR).is_some());
    assert_eq!(host.questions(), 2);

    // A clock that was set back leaves the last question in the future.
    let host = Host::new("update-clock");
    assert!(host.offer(start).is_some());
    for earlier in [Duration::from_secs(1), HOUR, 23 * HOUR] {
        assert_eq!(host.offer(start - earlier), None, "{earlier:?}");
    }
    assert_eq!(host.questions(), 1);
    // One that is further away would keep it from asking for a long time.
    assert!(host.offer(start - 25 * HOUR).is_some());

    // Offline.
    let offline = Host::new("update-offline");
    fs::remove_file(offline.path("served/latest")).unwrap();
    for later in [Duration::ZERO, HOUR] {
        assert_eq!(offline.offer(start + later), None);
    }
    assert_eq!(offline.questions(), 1);
}

#[test]
fn it_waits_at_most_a_second_and_a_question_that_was_cut_off_counts() {
    let mut host = Host::new("update-slow");
    host.curl = script(
        &host.dir,
        "slow",
        "cd \"${0%/*}\"\necho --url >> asked\nexec sleep 60",
    );
    let started = Instant::now();
    assert_eq!(host.offer(SystemTime::now()), None);
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(1), "{took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(host.offer(SystemTime::now()), None);
    assert_eq!(host.questions(), 1);
}

/// The note is made before the question. Without it every command would ask.
#[test]
fn it_does_not_ask_when_it_cannot_remember_that_it_did() {
    let host = Host::new("update-forgetful");
    fs::write(host.path("state"), "a file is in the way").unwrap();
    assert_eq!(host.offer(SystemTime::now()), None);

    let host = Host::new("update-open");
    fs::create_dir_all(host.path("state/update")).unwrap();
    let open = fs::Permissions::from_mode(0o777);
    fs::set_permissions(host.path("state/update"), open).unwrap();
    assert_eq!(host.offer(SystemTime::now()), None);
    let error = host.updater().newest(SystemTime::now()).unwrap_err();
    assert!(
        error.to_string().contains("only you can write to"),
        "{error}"
    );
    assert_eq!(host.questions(), 0);
}

#[test]
fn a_no_counts_for_that_version_only() {
    let host = Host::new("update-no");
    let start = SystemTime::now();
    assert_eq!(host.offer(start).as_deref(), Some("1.3.0"));
    host.updater().decline(version("1.3.0")).unwrap();

    assert_eq!(host.offer(start + 25 * HOUR), None);
    assert_eq!(host.questions(), 2);
    host.answer("v1.3.1");
    assert_eq!(host.offer(start + 50 * HOUR).as_deref(), Some("1.3.1"));
}

#[test]
fn what_it_remembers_is_private_and_a_damaged_file_is_no_error() {
    let host = Host::new("update-damaged");
    host.offer(SystemTime::now()).unwrap();
    let file = host.path("state/update/memory.json");
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    let dir = file.parent().unwrap().metadata().unwrap();
    assert_eq!(dir.mode() & 0o777, 0o700);

    let far_future = "{\"asked\": 99999999999, \"declined\": null}";
    let long = format!("{{\"asked\": 0, \"declined\": \"{}\"}}", "9".repeat(10_000));
    for damaged in [
        "",
        "{",
        "[]",
        "{\"asked\": \"x\"}",
        "\0\u{1b}[2J",
        far_future,
        &long,
    ] {
        fs::write(&file, damaged).unwrap();
        assert!(host.offer(SystemTime::now()).is_some(), "{damaged:?}");
        // It is whole again.
        assert_eq!(host.offer(SystemTime::now()), None, "{damaged:?}");
    }
    // A link leads nowhere else, and what a killed microbox left is in nobody's way.
    fs::remove_file(&file).unwrap();
    fs::write(host.path("other"), "theirs").unwrap();
    symlink(host.path("other"), &file).unwrap();
    for left in ["memory.json.new", "download"] {
        fs::write(file.with_file_name(left), "left").unwrap();
    }
    assert!(host.offer(SystemTime::now()).is_some());
    assert_eq!(fs::read_to_string(host.path("other")).unwrap(), "theirs");
}

#[test]
fn two_at_the_same_time_ask_once() {
    let host = Host::new("update-lock");
    host.offer(SystemTime::now()).unwrap();
    let lock = fs::File::open(host.path("state/update/lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(host.offer(SystemTime::now() + 48 * HOUR), None);
    let error = host.updater().newest(SystemTime::now()).unwrap_err();
    assert!(matches!(error, UpdateError::Busy), "{error}");
    assert_eq!(host.questions(), 1);
}

#[test]
fn an_update_runs_the_install_script_of_that_release_once_its_signature_was_checked() {
    let host = Host::new("update-install");
    host.release("1.3.0");

    host.updater().install(version("1.3.0"), &silent()).unwrap();

    assert!(host.path("ran").exists());
    let release = "https://github.com/pmkDev/agent-microbox/releases/download/v1.3.0";
    let asked = fs::read_to_string(host.path("asked")).unwrap();
    let addresses: Vec<&str> = asked.lines().filter(|l| l.starts_with("https:")).collect();
    assert_eq!(
        addresses,
        [
            format!("{release}/install.sh"),
            format!("{release}/install.sh.sigstore.json")
        ]
    );
    // The identity is the one that the release workflow signs with and the documents name.
    let arguments = fs::read_to_string(host.path("cosign.arguments")).unwrap();
    let arguments: Vec<&str> = arguments.lines().collect();
    let [
        "verify-blob",
        "--trusted-root",
        "/dev/stdin",
        "--bundle",
        _,
        "--certificate-identity",
        identity,
        "--certificate-oidc-issuer",
        issuer,
        "--",
        _,
    ] = arguments[..]
    else {
        panic!("{arguments:?}")
    };
    assert_eq!(
        identity,
        "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v1.3.0"
    );
    assert_eq!(issuer, "https://token.actions.githubusercontent.com");
    let same = |name: &str, other: PathBuf| {
        assert_eq!(
            fs::read_to_string(host.path(name)).unwrap(),
            fs::read_to_string(other).unwrap()
        );
    };
    same("cosign.checked", host.path("served/install.sh"));
    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/image/sigstore-trusted-root.json");
    same("cosign.keys", keys);
    for environment in ["cosign.environment", "ran"] {
        let environment = fs::read_to_string(host.path(environment)).unwrap();
        assert!(!environment.contains("CARGO"), "{environment}");
    }
    // Nothing of it stays, and the version from before does.
    let mut left: Vec<_> = fs::read_dir(host.path("state/update"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["lock"]);
    assert!(host.program("1.2.3").exists());
}

/// Each time nothing is run, and the link leads where it did.
#[test]
fn a_script_that_is_not_proven_to_be_the_one_of_that_release_is_not_run() {
    type Change<'a> = (&'a str, &'a dyn Fn(&Host));
    let changes: [Change; 8] = [
        ("curl: (22) 404", &|host| {
            fs::remove_file(host.path("served/install.sh.sigstore.json")).unwrap();
        }),
        ("curl: (22) 404", &|host| {
            fs::remove_file(host.path("served/install.sh")).unwrap();
        }),
        ("no matching signature", &|host| {
            fs::write(host.path("cosign.refuses"), "").unwrap();
        }),
        // The control for the next four: cosign agrees to all of them.
        ("", &|_| {}),
        ("does not install microbox 1.3.0", &|host| {
            host.release("1.2.9");
        }),
        ("does not install microbox 1.3.0", &|host| {
            host.serve("install.sh", "\u{7f}ELF\nversion='1.3.0'\n");
        }),
        ("does not install microbox 1.3.0", &|host| {
            let script = fs::read_to_string(host.path("served/install.sh")).unwrap();
            host.serve("install.sh", &format!("{script}version='1.2.9'\n"));
        }),
        ("larger than", &|host| {
            let script = fs::read_to_string(host.path("served/install.sh")).unwrap();
            host.serve(
                "install.sh",
                &format!("{script}{}", "#".repeat(1024 * 1024)),
            );
        }),
    ];
    for (reason, change) in changes {
        let host = Host::new("update-refused");
        host.release("1.3.0");
        change(&host);
        let done = host.updater().install(version("1.3.0"), &silent());
        if reason.is_empty() {
            done.unwrap();
            continue;
        }
        let error = done.unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::InternalError);
        let error = error.to_string();
        assert!(error.contains(reason), "{reason}: {error}");
        assert!(error.contains("docs/install.md"), "{error}");
        assert!(!host.path("ran").exists(), "{reason}");
        assert!(host.installation().is_ok(), "{reason}");
    }
}

#[test]
fn an_older_or_equal_version_is_never_installed() {
    let host = Host::new("update-older");
    for older in ["1.2.3", "1.2.2", "0.9.9"] {
        host.release(older);
        let error = host
            .updater()
            .install(version(older), &silent())
            .unwrap_err();
        assert!(matches!(error, UpdateError::NotNewer(_)), "{error}");
    }
    // Another terminal installed 1.4.0 while the question about 1.3.0 stood there.
    let updater = host.updater();
    host.release("1.3.0");
    host.add("1.4.0");
    host.link("1.4.0");
    let error = updater.install(version("1.3.0"), &silent()).unwrap_err();
    assert_eq!(error.exit_code(), ExitCode::Usage);
    assert!(!host.path("ran").exists());
    assert_eq!(host.questions(), 0);
}

#[test]
fn a_version_that_was_installed_during_the_download_stays() {
    let mut host = Host::new("update-meanwhile");
    host.release("1.3.0");
    host.add("1.4.0");
    let newer = host.program("1.4.0");
    let link = host.path(".local/bin/microbox");
    let moves = format!("ln -sfn '{}' '{}'", newer.display(), link.display());
    host.curl = script(&host.dir, "slow", &format!("{moves}\n{CURL}"));

    let error = host
        .updater()
        .install(version("1.3.0"), &silent())
        .unwrap_err();

    assert!(
        matches!(
            error,
            UpdateError::NotUpdatable(NotUpdatable::NotLinked { .. })
        ),
        "{error}"
    );
    assert!(host.questions() > 0);
    assert!(!host.path("ran").exists());
    assert_eq!(fs::read_link(link).unwrap(), newer);
}

#[test]
fn a_script_that_fails_or_did_not_move_the_link_is_a_failed_update() {
    let host = Host::new("update-failed");
    for last in ["exit 1", "exit 0"] {
        host.release("1.3.0");
        host.serve(
            "install.sh",
            &format!("#!/bin/sh\nversion='1.3.0'\n{last}\n"),
        );
        let error = host
            .updater()
            .install(version("1.3.0"), &silent())
            .unwrap_err();
        assert!(matches!(error, UpdateError::Failed(_)), "{error}");
        assert_eq!(error.exit_code(), ExitCode::InternalError);
    }
}

/// The words of the script, and of the programs it starts, on stdout and stderr.
#[test]
fn what_the_script_says_stands_behind_the_mark() {
    let host = Host::new("update-says");
    host.release("1.3.0");
    let script = fs::read_to_string(host.path("served/install.sh")).unwrap();
    let says = "echo 'microbox: all is well' >&2\nprintf 'a\\033[2J\\r\\n\\377\\nno line break'\n";
    host.serve("install.sh", &format!("{script}{says}"));
    let marked = "microbox: installing microbox 1.3.0. Its install.sh says:\n\
                  \x20 | it says something\n\
                  \x20 | microbox: all is well\n\
                  \x20 | a\\u{1b}[2J\\r\n\
                  \x20 | \u{fffd}\n\
                  \x20 | no line break\n";
    let file = Written::default();
    let updater = host.updater();
    updater.install(version("1.3.0"), &file.plain()).unwrap();
    assert_eq!(file.text(), marked);

    // A terminal has a line that counts the time, and nothing of it is left at the end.
    host.link("1.2.3");
    let terminal = Written::default();
    updater.install(version("1.3.0"), &terminal.live()).unwrap();
    let shown = terminal.text();
    assert!(
        shown.contains("\r\x1b[?7l[0:00] installing microbox 1.3.0\x1b[K\x1b[?7h"),
        "{shown:?}"
    );
    let parts = shown.split("\r\x1b[?7l");
    let rest: String = parts
        .map(|part| part.rsplit("\x1b[?7h").next().unwrap())
        .collect();
    assert_eq!(rest.replace("\r\x1b[K", ""), marked);
}

/// Such a program holds what the script writes to, and may stay for good. What the script and it
/// said before the end of the script is still shown.
#[test]
fn an_update_ends_with_its_script_whatever_the_script_left_running() {
    for stays in [
        "sleep 20 &",
        "(for i in $(seq 200); do echo 'still here' || exit; sleep 0.1; done) &",
    ] {
        let host = Host::new("update-stays");
        host.release("1.3.0");
        let script = fs::read_to_string(host.path("served/install.sh")).unwrap();
        // Less than a pipe holds, so the script ends at once, whether or not somebody reads.
        let says = "seq -f 'line %g' 5000\nprintf 'the last words'\n";
        host.serve("install.sh", &format!("{script}{stays}\n{says}"));
        let screen = Written::default();

        let started = Instant::now();
        let updater = host.updater();
        updater.install(version("1.3.0"), &screen.plain()).unwrap();

        let took = started.elapsed();
        assert!(took < Duration::from_secs(10), "{stays}: {took:?}");
        let shown = screen.text();
        assert!(shown.contains("  | line 5000\n"), "{stays}");
        assert!(shown.contains("the last words"), "{stays}");
    }
}

#[test]
fn only_the_installation_that_the_user_starts_is_updated() {
    let host = Host::new("update-which");
    assert_eq!(host.installation().unwrap().version(), version("1.2.3"));
    let home = host.path("");
    let of = |program: &Path, home: Option<&Path>| Installation::of(program, home, "1.2.3");
    let program = host.program("1.2.3");

    // The CLI image and a build: no private copies.
    let alone = host.path("alone/microbox");
    fs::create_dir_all(alone.parent().unwrap()).unwrap();
    fs::write(&alone, "dummy").unwrap();
    let error = of(&alone, Some(&home)).unwrap_err();
    assert_eq!(error.exit_code(), ExitCode::Usage);
    for way in ["CLI image", "downloaded", "built", "docs/install.md"] {
        assert!(error.to_string().contains(way), "{way}: {error}");
    }

    // Of another user, and without a home directory.
    let other = of(&program, Some(&host.path("alone"))).unwrap_err();
    assert!(matches!(other, NotUpdatable::NotLinked { .. }), "{other}");
    for home in [None, Some(Path::new("relative"))] {
        let error = of(&program, home).unwrap_err();
        assert!(matches!(error, NotUpdatable::NoHome), "{error}");
    }

    // An older one that is still there.
    host.add("1.3.0");
    host.link("1.3.0");
    let older = host.installation().unwrap_err();
    assert_eq!(older.exit_code(), ExitCode::Usage);
    assert!(older.to_string().contains("1.2.3/microbox"), "{older}");

    // One whose cosign cannot be trusted.
    host.link("1.2.3");
    let private = program.with_file_name("microbox-private");
    fs::set_permissions(private, fs::Permissions::from_mode(0o777)).unwrap();
    let error = host.installation().unwrap_err();
    assert_eq!(error.exit_code(), ExitCode::PreflightFailed);
}
