//! A machine on which `install/install.sh` runs as a release has it, with stand-ins for `curl`, for
//! what it says about itself and for the programs that are downloaded.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::workflow_support::{Scratch, read, workspace_root};

pub const TEMPLATE: &str = "install/install.sh";
pub const FILL_IN: &str = ".github/scripts/install-script.sh";
pub const LIBRARY: &str = "libkrunfw.so.5.6.1";

/// Serves `served/<last part of the address>`, and notes the address and what it was told. To the
/// question for the newest release it says what `served/latest` holds.
pub const CURL: &str = r#"#!/bin/sh
set -eu
HOST="${HOST:-${0%/bin/*}}"
[ -z "$(cat)" ] || { echo "curl got something to read" >&2; exit 90; }
out=/dev/stdout address='' proto=''
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) out="$2"; shift ;;
    --proto) proto="$2"; shift ;;
    --user-agent) echo "$2" >> "$HOST/agents"; shift ;;
    --connect-timeout|--speed-limit|--speed-time|--retry|--max-time) shift ;;
    --write-out) out=/dev/stdout; shift ;;
    -*) ;;
    *) address="$1" ;;
  esac
  shift
done
[ "$proto" = "=https" ]
echo "$address" >> "$HOST/addresses"
[ -e "$HOST/served/${address##*/}" ] || { echo "curl: (22) 404" >&2; exit 22; }
cat "$HOST/served/${address##*/}" > "$out"
"#;

/// A program that notes how it is started, for the tests that kill the installation at
/// each of these moments: `$HOST/kill-at` says at which.
pub const STEP: &str = r#"#!/bin/sh
HOST="${HOST:-${0%/bin/*}}"
n="$(($(cat "$HOST/steps") + 1))"
echo "$n" > "$HOST/steps"
if [ "$n" = "$(cat "$HOST/kill-at")" ]; then kill -9 "$PPID"; exit 1; fi
exec "/usr/bin/${0##*/}" "$@"
"#;

/// A machine with a user, and the files of the releases it downloads from.
pub struct Host {
    pub dir: Scratch,
}

impl Host {
    pub fn new() -> Self {
        let host = Self {
            dir: Scratch::new(),
        };
        fs::create_dir_all(host.path("home")).unwrap();
        host.dir.program("curl", CURL);
        host.system("Linux", "x86_64", "glibc 2.39", "64");
        host.dir.write("steps", "0");
        host.dir.write("kill-at", "0");
        host.dir.write("kvm", "");
        host.serve("1.0.0");
        host
    }

    /// What `uname` and `getconf` say. On a system without glibc, `getconf` knows no version.
    pub fn system(&self, kernel: &str, machine: &str, libc: &str, bits: &str) {
        self.dir.program(
            "uname",
            &format!("#!/bin/sh\n[ \"$1\" = -s ] && echo {kernel} || echo {machine}\n"),
        );
        self.dir.program(
            "getconf",
            &format!(
                "#!/bin/sh\n[ \"$1\" = LONG_BIT ] && echo {bits} && exit\n\
                 [ -n \"{libc}\" ] && echo \"{libc}\"\n"
            ),
        );
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path(name)
    }

    pub fn home(&self, name: &str) -> PathBuf {
        self.path("home").join(name)
    }

    /// Makes the release `version` with a stand-in for the program.
    pub fn serve(&self, version: &str) {
        self.dir.write(
            "served/microbox",
            &format!("#!/bin/sh\necho \"microbox {version}\"\n"),
        );
        self.release(version);
    }

    /// Makes the release `version` of the program that is served: its files, and `install.sh` as the
    /// release workflow does.
    pub fn release(&self, version: &str) {
        let log = self.path("cosign");
        self.dir
            .write("served/microbox.sigstore.json", &format!("of {version}\n"));
        // Notes its arguments, its environment and Sigstore's keys, and refuses when asked to.
        self.dir.write(
            "served/cosign-linux-amd64",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{log}.arguments'\nenv > '{log}.environment'\n\
                 cp \"$3\" '{log}.keys'\n[ ! -e '{log}.refuses' ] || {{ echo 'no matching \
                 signature' >&2; exit 1; }}\n",
                log = log.display()
            ),
        );
        self.dir.write("archive/msb", "#!/bin/sh\necho msb\n");
        self.dir.write(&format!("archive/{LIBRARY}"), "a library\n");
        let done = Command::new("tar")
            .args(["-czf", "../served/microsandbox-linux-x86_64.tar.gz"])
            .args(["msb", LIBRARY])
            .current_dir(self.path("archive"))
            .status()
            .unwrap();
        assert!(done.success());

        let dist = self.path("dist");
        fs::create_dir_all(&dist).unwrap();
        for file in ["microbox", "microbox.sigstore.json"] {
            fs::copy(self.path("served").join(file), dist.join(file)).unwrap();
        }
        fill_in(&dist, version);
        // Stand-ins instead of the pinned programs.
        let mut script = fs::read_to_string(dist.join("install.sh")).unwrap();
        for (pin, file) in [
            ("cosign_sha256", "cosign-linux-amd64"),
            ("runtime_sha256", "microsandbox-linux-x86_64.tar.gz"),
        ] {
            let sum = sha256(&self.path("served").join(file));
            script = script.replace(
                &format!("{pin}=\"{}\"", pinned(pin)),
                &format!("{pin}=\"{sum}\""),
            );
            assert!(script.contains(&sum), "{pin}");
        }
        assert!(script.contains("/dev/kvm"));
        let kvm = self.path("kvm").display().to_string();
        let script = script.replace("/dev/kvm", &kvm);
        for file in ["install.sh", "served/install.sh"] {
            self.dir.write(file, &script);
        }
        self.dir
            .write("served/install.sh.sigstore.json", "a signature\n");
        self.dir.write(
            "served/latest",
            &format!("https://github.com/pmkDev/agent-microbox/releases/tag/v{version}"),
        );
    }

    /// `curl ... | sh`, with `script` as what arrived.
    pub fn pipe(&self, script: &[u8], path: &str) -> Output {
        self.pipe_at(script, path, &self.path("home"))
    }

    /// The same for a user with this home directory.
    pub fn pipe_at(&self, script: &[u8], path: &str, home: &Path) -> Output {
        let mut shell = Command::new("sh")
            .env_clear()
            .env("PATH", path)
            .env("HOME", home)
            // One in which a character can have more than one byte.
            .env("LC_ALL", "C.UTF-8")
            .env("HOST", self.path(""))
            // It must not reach cosign.
            .env("COSIGN_EXPERIMENTAL", "1")
            .current_dir(self.path(""))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A shell that was killed or gave up reads no further.
        let _ = shell.stdin.take().unwrap().write_all(script);
        shell.wait_with_output().unwrap()
    }

    pub fn install(&self) -> Output {
        let script = fs::read(self.path("install.sh")).unwrap();
        self.pipe(&script, &self.dir.search_path())
    }

    /// What the user gets when typing `microbox --version` afterwards.
    pub fn installed_version(&self) -> String {
        let done = Command::new(self.home(".local/bin/microbox"))
            .arg("--version")
            .output()
            .unwrap();
        String::from_utf8(done.stdout).unwrap()
    }

    /// Every file below the home directory with kind, mode, size and time, contents included.
    pub fn everything(&self) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        walk(&self.path("home"), &mut |path| {
            let meta = fs::symlink_metadata(path).unwrap();
            let content = if meta.is_file() {
                sha256(path)
            } else {
                fs::read_link(path)
                    .map(|to| to.display().to_string())
                    .unwrap_or_default()
            };
            found.insert(format!(
                "{} {:o} {}.{} {content}",
                path.strip_prefix(self.path("home")).unwrap().display(),
                meta.mode(),
                meta.mtime(),
                meta.mtime_nsec()
            ));
        });
        found
    }

    pub fn names(&self) -> Vec<String> {
        let mut names = Vec::new();
        walk(&self.path("home"), &mut |path| {
            let name = path.strip_prefix(self.path("home")).unwrap();
            names.push(name.display().to_string());
        });
        names.sort();
        names
    }

    pub fn addresses(&self) -> Vec<String> {
        fs::read_to_string(self.path("addresses"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

pub fn walk(dir: &Path, see: &mut impl FnMut(&Path)) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        see(&path);
        if fs::symlink_metadata(&path).unwrap().is_dir() {
            walk(&path, see);
        }
    }
}

pub fn sha256(file: &Path) -> String {
    let done = Command::new("sha256sum").arg(file).output().unwrap();
    String::from_utf8(done.stdout).unwrap()[..64].to_owned()
}

/// The value of `name="..."` in the template.
pub fn pinned(name: &str) -> String {
    let template = read(TEMPLATE);
    let mut values = template
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{name}=\""))?.strip_suffix('"'));
    let value = values.next().expect(name).to_owned();
    assert_eq!(values.next(), None, "{name}");
    value
}

pub fn try_fill_in(dist: &Path, tag: &str) -> Output {
    Command::new("sh")
        .arg(FILL_IN)
        .arg(dist)
        .current_dir(workspace_root())
        .env("TAG", tag)
        .output()
        .unwrap()
}

pub fn fill_in(dist: &Path, version: &str) {
    let done = try_fill_in(dist, &format!("v{version}"));
    assert!(done.status.success(), "{done:?}");
}

pub fn assert_done(done: &Output) -> String {
    assert!(done.status.success(), "{done:?}");
    String::from_utf8(done.stdout.clone()).unwrap()
}

pub fn assert_stopped(done: &Output, reason: &str) {
    assert!(!done.status.success(), "{done:?}");
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains(reason), "{reason}: {said}");
}
