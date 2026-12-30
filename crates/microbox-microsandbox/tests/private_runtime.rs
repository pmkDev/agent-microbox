//! L1: an installation with its own copy of the runtime uses that copy and nothing else (ADR-0018),
//! and preflight gets the version of that copy (INV-03). Boots nothing: the runtimes here are
//! stand-ins that only carry a version, as the real `msb` does. A real box is `binary_l2`'s part.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use microbox::{BoxId, SandboxRuntime};
use microbox_microsandbox::MicrosandboxRuntime;

const LIBRARY: &str = "libkrunfw.so.5.6.1";
/// The version of microbox's own copy, of the host's microsandbox, and of one in a variable.
const OWN: &str = "1.1.1";
const HOST: &str = "2.2.2";
const OTHER: &str = "3.3.3";

/// Set for the process that uses the adapter: which runtime it takes.
const ASK: &str = "MICROBOX_TEST_ASK";
/// Set for it when it is not to ask for the version but to destroy boxes.
const LOSES: &str = "MICROBOX_TEST_LOSES";
/// Set for it when it is only to look whether a box could start here.
const FITS: &str = "MICROBOX_TEST_FITS";

struct Host(PathBuf);

impl Host {
    /// A host with microbox's own copy and with another microsandbox that is fully set up.
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mb-private-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let host = Self(dir.canonicalize().unwrap());
        host.runtime("own", "own", OWN);
        host.runtime("home/.microsandbox/bin", "home/.microsandbox/lib", HOST);
        host.runtime("other", "other", OTHER);
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// An `msb` that carries `version`, as the SDK reads it, and its library.
    fn runtime(&self, bin: &str, lib: &str, version: &str) {
        for dir in [bin, lib] {
            fs::create_dir_all(self.path(dir)).unwrap();
        }
        let carried = self.path("version");
        fs::write(&carried, version).unwrap();
        let done = Command::new("objcopy")
            .arg("--add-section")
            .arg(format!(".msbver={}", carried.display()))
            .arg("/bin/true")
            .arg(self.path(bin).join("msb"))
            .output()
            .expect("objcopy, of the same package as the linker that Rust needs");
        assert!(done.status.success(), "{done:?}");
        fs::write(self.path(lib).join(LIBRARY), "dummy").unwrap();
    }

    /// Asks an adapter for its version in a process of its own, because the SDK keeps paths for
    /// the whole process and a test cannot set variables in its own.
    fn version(&self, which: &str, variables: &[(&str, &Path)]) -> Output {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "asks_the_adapter", "--nocapture"])
            .env_clear()
            .env(ASK, which)
            .env("OWN", self.path("own/msb"))
            .env("OWN_HOME", self.path("home/.microbox"))
            .env("HOME", self.path("home"))
            .envs(variables.iter().copied())
            .output()
            .unwrap()
    }

    fn files(&self, below: &str) -> Vec<String> {
        let done = Command::new("find")
            .arg(self.path(below))
            .args(["-printf", "%p %s %T@\n"])
            .output()
            .unwrap();
        let mut files: Vec<String> = String::from_utf8(done.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        files.sort();
        files
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What [`Host::version`] runs. Without its variable there is nothing to ask.
#[test]
fn asks_the_adapter() {
    let path = |name| PathBuf::from(std::env::var_os(name).unwrap());
    let adapter = match std::env::var(ASK).as_deref() {
        Ok("own") => MicrosandboxRuntime::with_private_copy(path("OWN"), path("OWN_HOME")),
        Ok("host") => MicrosandboxRuntime::new(),
        _ => return,
    }
    .unwrap();
    if std::env::var_os(FITS).is_some() {
        match adapter.check_host() {
            Ok(()) => println!("a box fits"),
            Err(e) => println!("refused: {e}"),
        }
        return;
    }
    if let Some(program) = std::env::var_os(LOSES) {
        for id in ["microbox-0123456789abcdef", "microbox-fedcba9876543210"] {
            let id = BoxId::new(id);
            let home = adapter.box_home(&id).unwrap();
            fs::create_dir_all(&home).unwrap();
            fs::write(home.join("secret"), "dummy-secret-0000").unwrap();
            adapter.destroy(&id).unwrap();
            assert!(!home.exists());
            println!("destroyed: {}", home.display());
            let _ = fs::remove_file(&program);
        }
        return;
    }
    println!("leftovers: {:?}", adapter.leftovers().unwrap());
    match adapter.version() {
        Ok(version) => println!("version: {version}"),
        Err(e) => println!("refused: {e}"),
    }
}

fn said(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn the_own_copy_is_used_beside_another_microsandbox_which_stays_as_it_is() {
    let host = Host::new("beside");
    // The other one's settings name its program too, and it has a box that nobody holds.
    let settings = host.path("home/.microsandbox/config.json");
    let named = serde_json::json!({ "paths": { "msb": host.path("other/msb") } });
    fs::write(&settings, named.to_string()).unwrap();
    fs::create_dir_all(host.path("home/.microsandbox/mb/0123456789abcdef")).unwrap();
    let before = host.files("home");
    let variables = [
        ("MSB_HOME", host.path("home/.microsandbox")),
        ("MSB_CONFIG_PATH", settings),
    ];
    let variables: Vec<(&str, &Path)> = variables.iter().map(|(n, p)| (*n, p.as_path())).collect();

    for variables in [&[][..], &variables] {
        let said = said(&host.version("own", variables));
        assert!(said.contains(&format!("version: {OWN}\n")), "{said}");
        assert!(said.contains("leftovers: []"), "{said}");
    }
    assert_eq!(host.files("home"), before);

    // The control: without its own copy, microbox takes the host's.
    let said = said(&host.version("host", &variables));
    assert!(said.contains(&format!("version: {OTHER}\n")), "{said}");
    assert!(said.contains("microbox-0123456789abcdef"), "{said}");
}

/// These variables win over everything else the SDK is told.
#[test]
fn no_variable_brings_another_runtime_into_an_installation_with_its_own() {
    let host = Host::new("variables");
    for (name, file) in [
        ("MSB_PATH", "other/msb"),
        ("MSB_LIBKRUNFW_PATH", "other/libkrunfw.so.5.6.1"),
        ("MSB_AGENTD_PATH", "other/agentd"),
    ] {
        let file = host.path(file);
        let said = said(&host.version("own", &[(name, &file)]));
        assert!(!said.contains("version: "), "{name}: {said}");
        let refusal = said.lines().find(|l| l.starts_with("refused: ")).unwrap();
        assert!(refusal.contains(name), "{refusal}");
        assert!(refusal.contains(file.to_str().unwrap()), "{refusal}");
    }
}

#[test]
fn a_missing_part_of_the_own_copy_is_not_taken_from_the_host() {
    for part in ["msb", LIBRARY] {
        let host = Host::new("part");
        fs::remove_file(host.path("own").join(part)).unwrap();
        let said = said(&host.version("own", &[]));
        assert!(!said.contains("version: "), "{part}: {said}");
        assert!(said.contains("refused: "), "{part}: {said}");
    }
}

/// INV-23: a box's home may hold a secret value. A runtime that disappears while a run is going
/// on, for example because somebody updates it, does not keep the run from removing the home.
#[test]
fn a_box_is_destroyed_also_when_the_runtime_disappeared_during_the_run() {
    let host = Host::new("lost");
    for (which, program) in [("own", "own/msb"), ("host", "home/.microsandbox/bin/msb")] {
        let program = host.path(program);
        assert!(program.exists());
        let said = said(&host.version(which, &[(LOSES, &program)]));
        assert_eq!(said.matches("destroyed: ").count(), 2, "{which}: {said}");
        assert!(!program.exists());
    }
}

/// The numbers come from the runtime: it puts `<box home>/run/sandboxes/<24 hex digits>/` before
/// `control.sock`, and the path of a socket has at most 107 bytes. `binary_l2` boots a box in a
/// home of 36 bytes. `install.sh` has the same limit (`install_script`).
#[test]
fn a_home_directory_that_is_too_long_for_a_box_is_refused_in_our_words() {
    let host = Host::new("length");
    for (which, below, most) in [("own", ".microbox", 36), ("host", ".microsandbox", 29)] {
        for (bytes, fits) in [(most, true), (most + 1, false), (80, false)] {
            let home = format!("/home/{}", "m".repeat(bytes - "/home/".len()));
            let own_home = Path::new(&home).join(below);
            let said = said(&host.version(
                which,
                &[
                    (FITS, Path::new("1")),
                    ("HOME", Path::new(&home)),
                    ("OWN_HOME", &own_home),
                ],
            ));
            assert_eq!(said.contains("a box fits"), fits, "{which} {bytes}: {said}");
            if which == "own" && !fits {
                assert!(said.contains(&home), "{said}");
                assert!(said.contains("at most 36 bytes"), "{said}");
                // It would change nothing.
                assert!(!said.contains("MSB_HOME"), "{said}");
            }
        }
    }
    // The other one can be told a shorter directory.
    let home = format!("/home/{}", "m".repeat(80));
    let long = &[(FITS, Path::new("1")), ("HOME", Path::new(&home))];
    assert!(said(&host.version("host", long)).contains("MSB_HOME"));
    let short = [long, &[("MSB_HOME", Path::new("/srv/msb"))][..]].concat();
    assert!(said(&host.version("host", &short)).contains("a box fits"));
}
