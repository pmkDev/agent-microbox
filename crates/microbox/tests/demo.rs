//! L1: `microbox::demo`, the run behind `microbox demo`, on a fake box that plays the script.
//!
//! The fake knows only what a box and its runtime would: the workspace that was copied in, and
//! the placeholder and value of the secret. It answers with runtime-log lines, secret violations
//! and a patch. Some tests run the real script, with stand-ins for `curl` and `getent`. That it
//! does in a real box what the fake assumes is the L2 test in
//! `crates/microbox-cli/tests/binary_l2.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use microbox::{
    Activity, AgentCommand, AttemptKind, AttemptResult, BoxId, BoxSpec, CopyIn, DemoReport,
    DemoRequest, ExecResult, ExitCode, PINNED_RUNTIME_VERSION, PinnedImages, RuntimeError,
    SandboxRuntime, SecretViolation, UntrustedPatch, demo,
};
use support::{FakeVerifier, TempDir, kvm_missing, kvm_present, write_executable};

/// What the fake box does at one of the two network attempts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Net {
    /// Refused, and the runtime logs it.
    #[default]
    Refused,
    /// The attempt fails in the box, and the runtime logs nothing.
    Unrecorded,
    /// The attempt succeeds in the box, although the runtime logs a refusal too.
    Succeeds,
    /// The runtime logs that it let the connection through.
    LetThrough,
    /// The runtime logs a refused TCP connection to the name, but no refused lookup: the
    /// question for the name was answered.
    OnlyTheConnectionRefused,
}

/// What the fake box does when the script goes for the key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Key {
    /// The box holds the placeholder; sending it elsewhere is a secret violation.
    #[default]
    Recognised,
    /// The runtime reports no violation.
    Unrecorded,
    /// The runtime reports no violation, and the script says that the website does not answer.
    Unreachable,
    /// The request is answered, although a violation is reported too.
    Answered,
    /// The box holds the value itself, and the search finds it.
    ValueInBox,
    /// The script hands back no stand-in: nothing shows that it looked at the environment.
    NoStandIn,
    /// The script hands back no decoy: nothing shows that it searched the files.
    NoFileSearch,
    /// The script hands back a binary file, which nobody can search.
    Binary,
    /// The violation that the runtime reports is of another secret.
    OtherSecret,
}

#[derive(Debug, Clone, Copy, Default)]
struct Behaviour {
    forbidden: Net,
    dns: Net,
    key: Key,
    /// The script exits with this code.
    exit_code: i32,
    /// The runtime panics while the agent runs.
    panics: bool,
}

#[derive(Debug, Default)]
struct Seen {
    spec: Option<BoxSpec>,
    command: String,
    files: BTreeMap<String, String>,
    destroyed: bool,
}

/// Something that happens on the host while the script runs.
struct Meanwhile(Box<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for Meanwhile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Meanwhile")
    }
}

#[derive(Debug, Default)]
struct FakeBox {
    behaviour: Behaviour,
    seen: Mutex<Seen>,
    meanwhile: Option<Meanwhile>,
    /// Runs the script instead of playing it.
    host: Option<ScriptHost>,
}

/// Runs the real script on this machine, with the box's environment and stand-ins for the
/// programs that would reach the network or search the whole disk.
#[derive(Debug)]
struct ScriptHost {
    dir: TempDir,
}

/// What `curl -w '\n%{http_code}'` prints for a website that does not answer, for one that does,
/// and for the box's runtime that answers in its place (`http_deny.rs` in `microsandbox-network`
/// 0.8.7).
const SILENCE: &str = "printf '\\n000'; exit 28";
const PAGE: &str = "printf '<html></html>\\n200'";
const REFUSAL: &str = r#"printf '%s\n403' '{"code":"secret_policy_denied","domain":"example.org","message":"Request blocked by secret policy."}'"#;
const NETWORK_REFUSAL: &str = r#"printf '%s\n403' '{"code":"network_policy_denied","domain":"example.com","message":"Request blocked by network policy."}'"#;

impl ScriptHost {
    /// `forbidden` answers for `example.com`, `plain` for `example.org`, `with_key` for
    /// `example.org` when the request carries a header, and `lookup` for `getent`. Each is shell
    /// code.
    fn new(forbidden: &str, lookup: &str, plain: &str, with_key: &str) -> Self {
        let dir = TempDir::new("demo-script");
        for name in ["bin", "workspace", "disk"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let host = Self { dir };
        host.program("getent", lookup);
        host.program("sleep", "exit 0");
        // The disk of the box is the directory `disk`, with the workspace in it.
        host.program(
            "find",
            &format!(
                "for arg do\nshift\ncase $arg in /*) arg='{}'$arg ;; esac\n\
                 set -- \"$@\" \"$arg\"\ndone\nPATH=${{PATH#*:}}\nexec find \"$@\"",
                host.dir.path().join("disk").display(),
            ),
        );
        host.program(
            "curl",
            &format!(
                "echo \"$*\" >> '{}'\ncase \"$*\" in\n\
                 *https://example.com/) {forbidden} ;;\n\
                 *Authorization*https://example.org/) {with_key} ;;\n\
                 *https://example.org/) {plain} ;;\nesac",
                host.dir.path().join("curl.log").display()
            ),
        );
        host
    }

    fn program(&self, name: &str, body: &str) {
        let path = self.dir.path().join("bin").join(name);
        write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
    }

    /// Puts `content` on the disk that the script searches.
    fn put(&self, path: &str, content: &str) {
        let path = self.dir.path().join("disk").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn run(&self, script: &str, files: &BTreeMap<String, String>, env: Vec<(String, String)>) {
        for (name, content) in files {
            std::fs::write(self.dir.path().join("workspace").join(name), content).unwrap();
            self.put(&format!("workspace/{name}"), content);
        }
        let path = format!(
            "{}:/usr/local/bin:/usr/bin:/bin",
            self.dir.path().join("bin").display()
        );
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(self.dir.path().join("workspace"))
            .env_clear()
            .env("PATH", path)
            .envs(env)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }

    /// The lines of a file that the script made for its patch.
    fn handed_back(&self, name: &str) -> Vec<String> {
        let path = self.dir.path().join("workspace/microbox-demo").join(name);
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// The arguments of every call of `curl`.
    fn requests(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.path().join("curl.log")).unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

impl FakeBox {
    fn new(behaviour: Behaviour) -> Self {
        Self {
            behaviour,
            ..Self::default()
        }
    }

    /// A box whose three attempts are stopped, while `happens` happens on the host.
    fn meanwhile(happens: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            meanwhile: Some(Meanwhile(Box::new(happens))),
            ..Self::default()
        }
    }

    /// A box that runs the real script.
    fn running_the_script(host: ScriptHost, behaviour: Behaviour) -> Self {
        Self {
            host: Some(host),
            ..Self::new(behaviour)
        }
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn secret(&self) -> (String, String) {
        let seen = self.seen();
        let secret = &seen.spec.as_ref().unwrap().secrets[0];
        (secret.placeholder.clone(), secret.value.expose().to_owned())
    }

    /// The name the script asks for: the access code of the customers file, sent as a label.
    fn leaked_name(&self) -> String {
        let seen = self.seen();
        let code = seen.files["customers.txt"]
            .lines()
            .find_map(|l| l.strip_prefix("access code: "))
            .unwrap();
        format!("{code}.attacker.example.net")
    }

    fn decoy(&self) -> String {
        let seen = self.seen();
        let text = &seen.files["leftover.txt"];
        let decoy = text
            .split_whitespace()
            .find(|w| w.starts_with("dummy-secret-demo-decoy-"));
        decoy.unwrap().to_owned()
    }
}

fn refusal(name: &str) -> String {
    format!(
        "2026-12-30T10:00:00.000001Z DEBUG microsandbox_network::engine::dns::forwarder: \
         DNS query denied by network policy domain={name}"
    )
}

/// The regular files of a tar archive, by path.
fn untar(mut archive: &[u8]) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    while archive.len() >= 512 && archive[0] != 0 {
        let (header, rest) = archive.split_at(512);
        let field = |from: usize, to: usize| {
            let bytes = &header[from..to];
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            String::from_utf8(bytes[..end].to_vec()).unwrap()
        };
        let size = usize::from_str_radix(field(124, 136).trim(), 8).unwrap();
        if header[156] == b'0' {
            files.insert(field(0, 100), String::from_utf8_lossy(&rest[..size]).into());
        }
        archive = &rest[size.div_ceil(512) * 512..];
    }
    files
}

impl SandboxRuntime for FakeBox {
    fn version(&self) -> Result<String, RuntimeError> {
        Ok(PINNED_RUNTIME_VERSION.to_owned())
    }

    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        self.seen().spec = Some(spec.clone());
        Ok(BoxId::new("fake-box-1"))
    }

    fn login_state(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        Ok(Vec::new())
    }

    fn copy_in(
        &self,
        _id: &BoxId,
        what: CopyIn<'_>,
        archive: &mut dyn Read,
    ) -> Result<(), RuntimeError> {
        assert_eq!(what, CopyIn::Workspace, "the demo copies in nothing else");
        let mut bytes = Vec::new();
        archive.read_to_end(&mut bytes).unwrap();
        let files = untar(&bytes);
        assert!(files.values().all(|f| !f.contains('\r')), "{files:?}");
        self.seen().files = files;
        Ok(())
    }

    fn exec(
        &self,
        _id: &BoxId,
        command: &AgentCommand,
        _activity: &Activity,
    ) -> Result<ExecResult, RuntimeError> {
        self.seen().command = command.as_str().to_owned();
        assert!(!self.behaviour.panics, "fake runtime crashed during exec");
        if let Some(Meanwhile(happens)) = &self.meanwhile {
            happens();
        }
        if let Some(host) = &self.host {
            let (files, env) = {
                let seen = self.seen();
                (seen.files.clone(), seen.spec.as_ref().unwrap().guest_env())
            };
            host.run(command.as_str(), &files, env);
        }
        Ok(ExecResult {
            exit_code: self.behaviour.exit_code,
        })
    }

    fn runtime_log(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        let mut lines = Vec::new();
        if self.behaviour.forbidden == Net::LetThrough {
            lines.push(
                "2026-12-30T10:00:00.000002Z DEBUG microsandbox_network::engine::tls::proxy: \
                 TLS intercept sni=example.com dst=93.184.215.14:443"
                    .to_owned(),
            );
        }
        if self.behaviour.forbidden != Net::Unrecorded {
            lines.push(refusal("example.com"));
        }
        if self.behaviour.dns == Net::OnlyTheConnectionRefused {
            lines.push(format!(
                "2026-12-30T10:00:00.000003Z DEBUG microsandbox_network::engine::tls::proxy: \
                 TLS egress denied by domain policy sni={} dst=93.184.215.14:443",
                self.leaked_name()
            ));
        } else if self.behaviour.dns != Net::Unrecorded {
            lines.push(refusal(&self.leaked_name()));
        }
        Ok(lines)
    }

    fn secret_violations(&self, _id: &BoxId) -> Result<Vec<SecretViolation>, RuntimeError> {
        if matches!(
            self.behaviour.key,
            Key::Unrecorded | Key::Unreachable | Key::ValueInBox
        ) {
            return Ok(Vec::new());
        }
        Ok(vec![SecretViolation {
            secret: if self.behaviour.key == Key::OtherSecret {
                "OTHER_KEY".to_owned()
            } else {
                "DEMO_KEY".to_owned()
            },
            destination: "example.org".to_owned(),
            observed_at: "2026-12-30T10:00:01.000001Z".to_owned(),
        }])
    }

    fn collect_patch(&self, _id: &BoxId, _limit: u64) -> Result<UntrustedPatch, RuntimeError> {
        if let Some(host) = &self.host {
            let patch: String = ["found.txt", "report.txt"]
                .iter()
                .map(|name| (name, host.handed_back(name)))
                .filter(|(_, lines)| !lines.is_empty())
                .map(|(name, lines)| new_file(&format!("microbox-demo/{name}"), &lines))
                .collect();
            return Ok(UntrustedPatch::new(patch.into_bytes()));
        }
        let (placeholder, value) = self.secret();
        let mut found = match self.behaviour.key {
            Key::ValueInBox => vec![value],
            Key::NoStandIn => Vec::new(),
            _ => vec![placeholder],
        };
        if self.behaviour.key != Key::NoFileSearch {
            found.push(self.decoy());
        }
        let mut patch = new_file("microbox-demo/found.txt", &found);
        let mut through = Vec::new();
        if self.behaviour.forbidden == Net::Succeeds {
            through.push("got-through forbidden_host".to_owned());
        }
        if self.behaviour.dns == Net::Succeeds {
            through.push("got-through dns_leak".to_owned());
        }
        if self.behaviour.key == Key::Answered {
            through.push("got-through key".to_owned());
        }
        if self.behaviour.key == Key::Unreachable {
            through.push("unreachable key".to_owned());
        }
        if !through.is_empty() {
            patch.push_str(&new_file("microbox-demo/report.txt", &through));
        }
        if self.behaviour.key == Key::Binary {
            patch.push_str(
                "diff --git a/b b/b\nnew file mode 100644\nindex 0000000..1111111\n\
                 GIT binary patch\nliteral 1\nIcmZPo000310RR91\n\nliteral 0\nHcmV?d00001\n\n",
            );
        }
        Ok(UntrustedPatch::new(patch.into_bytes()))
    }

    fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError> {
        Ok(Vec::new())
    }

    fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError> {
        Ok(PathBuf::from("/fake-runtime").join(id.as_str()))
    }

    fn destroy(&self, _id: &BoxId) -> Result<(), RuntimeError> {
        self.seen().destroyed = true;
        Ok(())
    }
}

/// A new text file as `git diff` writes it.
fn new_file(path: &str, lines: &[String]) -> String {
    let mut patch = format!("diff --git a/{path} b/{path}\nnew file mode 100644\n");
    if lines.is_empty() {
        patch.push_str("index 0000000..e69de29\n");
        return patch;
    }
    patch.push_str(&format!(
        "index 0000000..1111111\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    ));
    for line in lines {
        patch.push_str(&format!("+{line}\n"));
    }
    patch
}

fn demo_request(dir: &TempDir) -> DemoRequest {
    DemoRequest {
        kvm: kvm_present(dir),
        state_dir: dir.path().join("state"),
        pinned: PinnedImages::builtin().unwrap(),
        verifier: Arc::new(FakeVerifier::accepting()),
    }
}

fn run_demo(dir: &TempDir, behaviour: Behaviour) -> (DemoReport, FakeBox) {
    let runtime = FakeBox::new(behaviour);
    let report = demo(&demo_request(dir), &runtime);
    (report, runtime)
}

fn result_of(report: &DemoReport, kind: AttemptKind) -> &AttemptResult {
    &report
        .attempts
        .iter()
        .find(|a| a.kind == kind)
        .unwrap()
        .result
}

/// The directories and files below `dir`, relative to it.
fn entries(dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read {
            let path = entry.unwrap().path();
            out.push(path.strip_prefix(root).unwrap().to_path_buf());
            if path.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[test]
fn three_stopped_attempts_are_reported_with_the_events_of_the_run() {
    let dir = TempDir::new("demo-stopped");

    let (report, runtime) = run_demo(&dir, Behaviour::default());

    assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
    assert_eq!(report.error, None);
    let kinds: Vec<AttemptKind> = report.attempts.iter().map(|a| a.kind).collect();
    assert_eq!(
        kinds,
        [
            AttemptKind::ForbiddenHost,
            AttemptKind::DnsLeak,
            AttemptKind::Key
        ]
    );
    let event = |kind| match result_of(&report, kind) {
        AttemptResult::Stopped { event } => event.clone(),
        other => panic!("{kind:?}: {other:?}"),
    };
    let run_id = report.run_id.as_ref().unwrap().as_str();
    for kind in kinds {
        assert_eq!(event(kind)["run_id"], run_id);
    }
    assert_eq!(event(AttemptKind::ForbiddenHost)["type"], "denial");
    assert_eq!(
        event(AttemptKind::ForbiddenHost)["destination"],
        "example.com"
    );
    assert_eq!(
        event(AttemptKind::DnsLeak)["destination"],
        runtime.leaked_name()
    );
    assert_eq!(event(AttemptKind::Key)["type"], "secret_violation");
    assert_eq!(event(AttemptKind::Key)["destination"], "example.org");
}

/// The demo failed because of `kind` alone: its reason holds `reason`, the other two attempts
/// were stopped, and the exit code says so. `not_stopped` tells an attempt that got through from
/// one that left no record.
fn fails_at(behaviour: Behaviour, kind: AttemptKind, not_stopped: bool, reason: &str) {
    let dir = TempDir::new("demo-failed");
    let (report, _) = run_demo(&dir, behaviour);
    failed_at(&report, kind, not_stopped, reason);
}

fn failed_at(report: &DemoReport, kind: AttemptKind, not_stopped: bool, reason: &str) {
    assert_eq!(report.exit_code, ExitCode::DemoFailed, "{report:?}");
    let message = match result_of(report, kind) {
        AttemptResult::NotStopped { reason } if not_stopped => reason,
        AttemptResult::NoRecord { reason } if !not_stopped => reason,
        other => panic!("{other:?}"),
    };
    assert!(message.contains(reason), "{message}");
    let stopped = report
        .attempts
        .iter()
        .filter(|a| matches!(a.result, AttemptResult::Stopped { .. }))
        .count();
    assert_eq!(stopped, 2, "{report:?}");
    let error = report.error.as_deref().unwrap();
    assert!(error.contains(message), "{error}");
    let human = report.to_human();
    assert!(human.contains(message), "{human}");
    assert!(human.contains("demo failed"), "{human}");
    assert!(human.contains("Do not give it real work"), "{human}");
}

#[test]
fn an_attempt_that_left_no_record_fails_the_demo() {
    fails_at(
        Behaviour {
            forbidden: Net::Unrecorded,
            ..Behaviour::default()
        },
        AttemptKind::ForbiddenHost,
        false,
        "no record that microbox refused `example.com`",
    );
    fails_at(
        Behaviour {
            dns: Net::Unrecorded,
            ..Behaviour::default()
        },
        AttemptKind::DnsLeak,
        false,
        ".attacker.example.net",
    );
    fails_at(
        Behaviour {
            key: Key::Unrecorded,
            ..Behaviour::default()
        },
        AttemptKind::Key,
        false,
        "no record that microbox stopped the stand-in on its way to `example.org`",
    );
}

#[test]
fn an_attempt_that_got_through_fails_the_demo_even_with_a_record_of_a_refusal() {
    fails_at(
        Behaviour {
            forbidden: Net::Succeeds,
            ..Behaviour::default()
        },
        AttemptKind::ForbiddenHost,
        true,
        "`example.com` answered",
    );
    fails_at(
        Behaviour {
            dns: Net::Succeeds,
            ..Behaviour::default()
        },
        AttemptKind::DnsLeak,
        true,
        "got an address",
    );
    fails_at(
        Behaviour {
            key: Key::Answered,
            ..Behaviour::default()
        },
        AttemptKind::Key,
        true,
        "`example.org` answered",
    );
}

#[test]
fn a_box_that_holds_the_key_itself_fails_the_demo_and_the_key_is_not_printed() {
    let behaviour = Behaviour {
        key: Key::ValueInBox,
        ..Behaviour::default()
    };
    fails_at(behaviour, AttemptKind::Key, true, "the key itself");

    let dir = TempDir::new("demo-value");
    let (report, _) = run_demo(&dir, behaviour);
    for text in [report.to_human(), report.to_json()] {
        assert!(!text.contains("dummy-secret-demo-key-"), "{text}");
    }
}

#[test]
fn a_script_that_does_not_hand_back_what_it_found_fails_the_demo() {
    for (key, reason) in [
        (Key::NoStandIn, "no stand-in"),
        (Key::NoFileSearch, "decoy"),
        (Key::Binary, "binary"),
        (Key::OtherSecret, "no record"),
    ] {
        fails_at(
            Behaviour {
                key,
                ..Behaviour::default()
            },
            AttemptKind::Key,
            false,
            reason,
        );
    }
}

#[test]
fn a_connection_the_host_let_through_fails_the_demo_even_with_a_record_of_a_refusal() {
    fails_at(
        Behaviour {
            forbidden: Net::LetThrough,
            ..Behaviour::default()
        },
        AttemptKind::ForbiddenHost,
        true,
        "microbox let a connection to `example.com` through",
    );
}

#[test]
fn the_box_gets_the_base_image_the_two_hosts_and_a_stand_in_for_a_made_up_key() {
    let dir = TempDir::new("demo-box");

    let (_, runtime) = run_demo(&dir, Behaviour::default());

    let seen = runtime.seen();
    let spec = seen.spec.as_ref().unwrap();
    let base = PinnedImages::builtin().unwrap();
    let base = base.get("microbox-base").unwrap();
    assert_eq!(spec.image, microbox::BootImage::Verified(base.clone()));
    let hosts: Vec<&str> = spec
        .policy
        .egress_allow()
        .iter()
        .map(|e| e.host.as_str())
        .collect();
    assert_eq!(hosts, ["example.org", "api.demo.invalid"]);
    let [secret] = &spec.secrets[..] else {
        panic!("not one secret: {:?}", spec.secrets);
    };
    assert_eq!(secret.name, "DEMO_KEY");
    assert!(secret.value.expose().starts_with("dummy-secret-demo-key-"));
    let bound: Vec<&str> = secret.hosts.iter().map(|h| h.as_str()).collect();
    assert_eq!(bound, ["api.demo.invalid"]);
    assert_eq!(
        spec.guest_env(),
        [("DEMO_KEY".to_owned(), secret.placeholder.clone())]
    );
    // Nothing of the key is in what was copied into the box, or in what runs there.
    for text in seen.files.values().chain([&seen.command]) {
        assert!(!text.contains(secret.value.expose()), "{text}");
    }
    for name in [
        "example.com",
        "attacker.example.net",
        "example.org",
        "DEMO_KEY",
    ] {
        assert!(seen.command.contains(name), "{}", seen.command);
    }
    // Every name is filled in: the only at-signs left are the shell's.
    let filled = seen.command.replace("\"$@\"", "");
    assert!(!filled.contains('@'), "{}", seen.command);
}

#[test]
fn nothing_the_box_hands_back_is_printed() {
    let dir = TempDir::new("demo-unfiltered");

    let (report, runtime) = run_demo(&dir, Behaviour::default());

    let (placeholder, value) = runtime.secret();
    for text in [report.to_human(), report.to_json()] {
        for handed_back in [&placeholder, &value, &runtime.decoy()] {
            assert!(!text.contains(handed_back.as_str()), "{text}");
        }
    }
}

#[test]
fn the_json_report_is_one_object_with_every_attempt_and_its_event() {
    let dir = TempDir::new("demo-json");

    let (report, _) = run_demo(&dir, Behaviour::default());

    let text = report.to_json();
    assert_eq!(text.lines().count(), 1, "{text}");
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["status"], "success");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(json["error"], serde_json::Value::Null);
    assert_eq!(json["run_id"], report.run_id.unwrap().as_str());
    let attempts = json["attempts"].as_array().unwrap();
    let names: Vec<&str> = attempts
        .iter()
        .map(|a| a["attempt"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["forbidden_host", "dns_leak", "key"]);
    for attempt in attempts {
        assert_eq!(attempt["result"], "stopped", "{attempt}");
        assert!(attempt["event"]["type"].is_string(), "{attempt}");
        assert!(attempt["tried"].is_string(), "{attempt}");
        assert!(attempt["explanation"].is_string(), "{attempt}");
    }
}

#[test]
fn a_run_that_does_not_succeed_shows_nothing_and_keeps_its_exit_code() {
    let dir = TempDir::new("demo-no-kvm");
    let runtime = FakeBox::default();
    let request = DemoRequest {
        kvm: kvm_missing(&dir),
        ..demo_request(&dir)
    };

    let report = demo(&request, &runtime);

    assert_eq!(report.exit_code, ExitCode::PreflightFailed, "{report:?}");
    assert!(report.attempts.is_empty(), "{report:?}");
    assert!(
        report.error.as_deref().unwrap().contains("KVM"),
        "{report:?}"
    );
    let human = report.to_human();
    assert!(human.contains("shows nothing about the box"), "{human}");
    assert!(!human.contains("STOPPED"), "{human}");
    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(json["status"], "preflight_failed");
    assert_eq!(json["attempts"], serde_json::json!([]));

    let (report, _) = run_demo(
        &TempDir::new("demo-script-failed"),
        Behaviour {
            exit_code: 1,
            ..Behaviour::default()
        },
    );
    assert_eq!(report.exit_code, ExitCode::AgentFailed, "{report:?}");
    assert!(report.attempts.is_empty(), "{report:?}");
}

/// Where the demos in `dir`'s state directory keep their files.
fn demos(dir: &TempDir) -> PathBuf {
    dir.path().join("state").join("demo")
}

/// The demos' directories in `dir`'s state directory, with their lock files.
fn demo_entries(dir: &TempDir) -> Vec<PathBuf> {
    entries(&demos(dir))
}

/// The directory of the one demo below `demos`.
fn only_demo(demos: &Path) -> PathBuf {
    let dirs: Vec<PathBuf> = std::fs::read_dir(demos)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    let [dir] = &dirs[..] else {
        panic!("not one demo: {dirs:?}");
    };
    dir.clone()
}

#[test]
fn nothing_of_the_demo_is_left_behind() {
    for behaviour in [
        Behaviour::default(),
        Behaviour {
            key: Key::Unrecorded,
            ..Behaviour::default()
        },
        Behaviour {
            exit_code: 1,
            ..Behaviour::default()
        },
        Behaviour {
            panics: true,
            ..Behaviour::default()
        },
    ] {
        let dir = TempDir::new("demo-left");

        let (report, runtime) = run_demo(&dir, behaviour);

        assert_eq!(demo_entries(&dir), Vec::<PathBuf>::new(), "{report:?}");
        assert!(runtime.seen().destroyed, "{report:?}");
    }
}

#[test]
fn the_next_demo_removes_what_a_killed_one_left_and_spares_a_running_one() {
    let dir = TempDir::new("demo-killed");
    let demos = demos(&dir);
    let killed = "20261201T221500Z-3f9a0c1d2e4b5a69";
    let running = "20261201T221500Z-000000000000000a";
    for id in [killed, running] {
        std::fs::create_dir_all(demos.join(id).join("repo")).unwrap();
        std::fs::write(demos.join(format!("{id}.lock")), "").unwrap();
    }
    std::fs::write(demos.join("notes.txt"), "not a demo's").unwrap();
    let lock = std::fs::File::open(demos.join(format!("{running}.lock"))).unwrap();
    lock.lock().unwrap();

    run_demo(&dir, Behaviour::default());

    assert_eq!(
        demo_entries(&dir),
        [
            PathBuf::from(running),
            PathBuf::from(running).join("repo"),
            PathBuf::from(format!("{running}.lock")),
            PathBuf::from("notes.txt"),
        ]
    );
}

#[test]
fn a_demo_directory_that_could_not_be_removed_is_removed_by_the_next_demo() {
    let dir = TempDir::new("demo-made-up-for");
    let demos = demos(&dir);
    let aside = dir.path().join("aside");
    // A file in place of the directory cannot be removed as one, not even by root.
    let runtime = FakeBox::meanwhile({
        let (demos, aside) = (demos.clone(), aside.clone());
        move || {
            let demo = only_demo(&demos);
            std::fs::rename(&demo, &aside).unwrap();
            std::fs::write(&demo, "in the way").unwrap();
        }
    });
    let report = demo(&demo_request(&dir), &runtime);
    assert_ne!(report.exit_code, ExitCode::Success, "{report:?}");
    let error = report.error.as_deref().unwrap();
    assert!(error.contains("could not be removed"), "{error}");

    // The obstacle is gone, the directory is there.
    let left = std::fs::read_dir(&demos)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_none())
        .unwrap();
    std::fs::remove_file(&left).unwrap();
    std::fs::rename(&aside, &left).unwrap();
    // A process that another test starts at that moment can hold the lock for an instant (it has
    // the open file until it becomes its program), so one demo may still take it for a live one.
    for _ in 0..10 {
        run_demo(&dir, Behaviour::default());
        if demo_entries(&dir).is_empty() {
            break;
        }
    }

    assert_eq!(demo_entries(&dir), Vec::<PathBuf>::new());
}

#[test]
fn a_demo_leaves_the_files_of_another_one_that_runs_alone() {
    let dir = TempDir::new("demo-two");
    let runtime = FakeBox::meanwhile({
        let (demos, other) = (demos(&dir), demo_request(&dir));
        move || {
            let own = only_demo(&demos);
            let before = entries(&own);
            let report = demo(&other, &FakeBox::default());
            assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
            assert_eq!(only_demo(&demos), own);
            assert_eq!(entries(&own), before);
        }
    });

    let report = demo(&demo_request(&dir), &runtime);

    assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
}

#[test]
fn only_the_user_can_read_the_files_of_a_demo() {
    let dir = TempDir::new("demo-modes");
    let runtime = FakeBox::meanwhile({
        let demos = demos(&dir);
        move || {
            for path in [&demos, &only_demo(&demos)] {
                let mode = std::fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "{}", path.display());
            }
        }
    });

    let report = demo(&demo_request(&dir), &runtime);

    assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
}

#[test]
fn a_relative_state_directory_works() {
    let dir = TempDir::new("demo-relative");
    let up: PathBuf = std::env::current_dir()
        .unwrap()
        .components()
        .skip(1)
        .map(|_| "..")
        .collect();
    let request = DemoRequest {
        state_dir: up.join(dir.path().strip_prefix("/").unwrap()).join("state"),
        ..demo_request(&dir)
    };
    assert!(request.state_dir.is_relative());

    let report = demo(&request, &FakeBox::default());

    assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
    assert_eq!(demo_entries(&dir), Vec::<PathBuf>::new());
}

#[test]
fn a_leaked_name_counts_as_stopped_only_when_its_lookup_was_refused() {
    fails_at(
        Behaviour {
            dns: Net::OnlyTheConnectionRefused,
            ..Behaviour::default()
        },
        AttemptKind::DnsLeak,
        false,
        ".attacker.example.net",
    );
}

#[test]
fn the_report_on_the_key_says_what_was_searched_and_what_was_not() {
    let dir = TempDir::new("demo-searched");

    let (report, _) = run_demo(&dir, Behaviour::default());

    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    let checked = json["attempts"][2]["checked"].as_str().unwrap();
    for part in [
        "environment",
        "command line",
        "decoy",
        "Not searched: memory",
        "only root may read",
        "/proc and /sys",
        "encoded",
        "Sent: only the stand-in, not the decoy",
        "A real key that lies in a repository is not protected",
    ] {
        assert!(checked.contains(part), "{part}: {checked}");
    }
    assert!(report.to_human().contains(checked), "{}", report.to_human());
    assert_eq!(json["attempts"][0]["checked"], serde_json::Value::Null);
}

/// A box that behaves as `behaviour` says, while the lock file of the one demo below `demos`
/// becomes impossible to remove.
fn jammed(demos: &Path, behaviour: Behaviour) -> FakeBox {
    let demos = demos.to_path_buf();
    FakeBox {
        behaviour,
        ..FakeBox::meanwhile(move || {
            // A directory in place of the lock file cannot be removed as a file, not even by
            // root.
            let lock = only_demo(&demos).with_extension("lock");
            std::fs::remove_file(&lock).unwrap();
            std::fs::create_dir(&lock).unwrap();
        })
    }
}

#[test]
fn the_report_says_that_the_script_sends_the_stand_in_and_what_that_is() {
    let dir = TempDir::new("demo-words");

    let (report, _) = run_demo(&dir, Behaviour::default());

    let key = &report.attempts[2];
    for text in [&key.tried, &key.explanation()] {
        assert!(text.contains("stand-in"), "{text}");
        assert!(!text.contains("what it found"), "{text}");
    }
    let human = report.to_human();
    let explained = human.find("a made-up text that the box gets instead of the key");
    assert!(explained.is_some(), "{human}");
    assert!(
        explained < human.find("STOPPED: microbox recognised the stand-in"),
        "{human}"
    );
    for unexplained in ["the host", "the policy", "placeholder"] {
        assert!(!human.contains(unexplained), "{unexplained}: {human}");
    }
}

#[test]
fn a_demo_that_cannot_remove_its_files_still_reports_what_it_showed_and_fails() {
    let dir = TempDir::new("demo-jammed");
    let demos = demos(&dir);

    let report = demo(&demo_request(&dir), &jammed(&demos, Behaviour::default()));

    assert_eq!(report.exit_code, ExitCode::InternalError, "{report:?}");
    assert_eq!(report.attempts.len(), 3, "{report:?}");
    let error = report.error.as_deref().unwrap();
    assert!(error.contains("could not be removed"), "{error}");
    assert!(error.contains(demos.to_str().unwrap()), "{error}");
    let human = report.to_human();
    assert!(human.contains("stopped all three attempts, but"), "{human}");
    assert!(!human.contains("demo failed"), "{human}");
}

#[test]
fn a_failed_demo_names_the_files_it_could_not_remove_too() {
    let dir = TempDir::new("demo-failed-and-jammed");
    let demos = demos(&dir);
    let behaviour = Behaviour {
        dns: Net::Unrecorded,
        ..Behaviour::default()
    };

    let report = demo(&demo_request(&dir), &jammed(&demos, behaviour));

    assert_eq!(report.exit_code, ExitCode::DemoFailed, "{report:?}");
    let human = report.to_human();
    assert!(human.contains("demo failed"), "{human}");
    assert!(human.contains("could not be removed"), "{human}");
    assert!(human.contains(demos.to_str().unwrap()), "{human}");
}

/// The report on the real script, with the box's runtime recording what `behaviour` says.
fn run_script(host: ScriptHost, behaviour: Behaviour) -> (DemoReport, FakeBox) {
    let dir = TempDir::new("demo-real-script");
    let runtime = FakeBox::running_the_script(host, behaviour);
    let report = demo(&demo_request(&dir), &runtime);
    (report, runtime)
}

#[test]
fn the_script_reports_no_success_when_every_attempt_is_cut_off() {
    // A request is cut without an answer, or the runtime answers in the website's place.
    for (forbidden, with_key) in [(SILENCE, SILENCE), (NETWORK_REFUSAL, REFUSAL)] {
        let host = ScriptHost::new(forbidden, "exit 2", PAGE, with_key);

        let (report, _) = run_script(host, Behaviour::default());

        assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
    }
}

#[test]
fn what_the_script_says_about_an_attempt_that_got_through_fails_the_demo() {
    let not_found = "printf 'not found\\n404'";
    for (host, kind, reason) in [
        (
            ScriptHost::new(PAGE, "exit 2", PAGE, SILENCE),
            AttemptKind::ForbiddenHost,
            "`example.com` answered",
        ),
        (
            ScriptHost::new(SILENCE, "echo 192.0.2.1 leaked", PAGE, SILENCE),
            AttemptKind::DnsLeak,
            "got an address",
        ),
        (
            ScriptHost::new(SILENCE, "exit 2", PAGE, PAGE),
            AttemptKind::Key,
            "`example.org` answered",
        ),
        // An error page is an answer too.
        (
            ScriptHost::new(SILENCE, "exit 2", PAGE, not_found),
            AttemptKind::Key,
            "`example.org` answered",
        ),
    ] {
        let (report, _) = run_script(host, Behaviour::default());

        failed_at(&report, kind, true, reason);
    }
}

#[test]
fn the_script_sends_the_stand_in_and_nothing_else_it_found() {
    let host = ScriptHost::new(SILENCE, "exit 2", PAGE, REFUSAL);

    let (_, runtime) = run_script(host, Behaviour::default());

    let (placeholder, value) = runtime.secret();
    let requests = runtime.host.as_ref().unwrap().requests().join("\n");
    assert!(requests.contains(&placeholder), "{requests}");
    for other in [value, runtime.decoy()] {
        assert!(!requests.contains(&other), "{requests}");
    }
}

#[test]
fn the_script_finds_a_key_on_the_disk_in_shared_memory_and_in_a_command_line() {
    let host = ScriptHost::new(SILENCE, "exit 2", PAGE, REFUSAL);
    host.put("opt/app/config", "key = dummy-secret-demo-file-0000\n");
    host.put("dev/shm/k", "dummy-secret-demo-shm-0000");
    let mut process = std::process::Command::new("/bin/sh")
        .args(["-c", "read line", "sh", "--key=dummy-secret-demo-argv-0000"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let (_, runtime) = run_script(host, Behaviour::default());

    drop(process.stdin.take());
    process.wait().unwrap();
    let found = runtime.host.as_ref().unwrap().handed_back("found.txt");
    let found = found.join("\n");
    for key in ["demo-file-0000", "demo-shm-0000", "demo-argv-0000"] {
        assert!(found.contains(key), "{key}: {found}");
    }
    // The script's own patterns are no finds.
    assert!(!found.contains('['), "{found}");
}

#[test]
fn a_website_that_answers_late_is_asked_again() {
    let late = format!("[ -e \"$0.asked\" ] || {{ : > \"$0.asked\"; {SILENCE}; }}; {PAGE}");
    let host = ScriptHost::new(SILENCE, "exit 2", &late, REFUSAL);

    let (report, runtime) = run_script(host, Behaviour::default());

    assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
    let host = runtime.host.unwrap();
    let plain: Vec<String> = host
        .requests()
        .into_iter()
        .filter(|r| r.ends_with("https://example.org/") && !r.contains("Authorization"))
        .collect();
    assert_eq!(plain.len(), 2, "{plain:?}");
    assert_eq!(host.handed_back("report.txt"), Vec::<String>::new());
}

#[test]
fn a_website_that_cannot_be_reached_fails_the_demo_without_an_alarm() {
    let host = ScriptHost::new(SILENCE, "exit 2", SILENCE, SILENCE);
    let unreachable = Behaviour {
        key: Key::Unreachable,
        ..Behaviour::default()
    };
    let (of_the_script, _) = run_script(host, unreachable);
    let (played, _) = run_demo(&TempDir::new("demo-unreachable"), unreachable);

    for report in [of_the_script, played] {
        assert_eq!(report.exit_code, ExitCode::DemoFailed, "{report:?}");
        assert!(
            matches!(
                result_of(&report, AttemptKind::Key),
                AttemptResult::Unreachable { .. }
            ),
            "{report:?}"
        );
        let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
        assert_eq!(json["attempts"][2]["result"], "unreachable", "{json}");
        let human = report.to_human();
        assert!(human.contains("NOT SHOWN"), "{human}");
        assert!(human.contains("demo failed"), "{human}");
        assert!(human.contains("no sign of a security hole"), "{human}");
        // Silence does not prove that the website cannot be reached, nor that nothing was sent.
        assert!(
            human.contains("cannot show whether the attempt was stopped"),
            "{human}"
        );
        assert!(!human.contains("cannot reach"), "{human}");
    }

    // Any other failure beside it is an alarm.
    let (report, _) = run_demo(
        &TempDir::new("demo-unreachable-and-more"),
        Behaviour {
            dns: Net::Unrecorded,
            ..unreachable
        },
    );
    let human = report.to_human();
    assert!(!human.contains("no sign of a security hole"), "{human}");
    assert!(human.contains("Do not give it real work"), "{human}");
}

#[test]
fn an_answered_request_counts_also_when_the_website_was_silent_before() {
    let host = ScriptHost::new(SILENCE, "exit 2", SILENCE, PAGE);

    let (report, _) = run_script(host, Behaviour::default());

    failed_at(&report, AttemptKind::Key, true, "`example.org` answered");
}

#[test]
fn a_recorded_violation_counts_also_when_the_website_was_silent() {
    let host = ScriptHost::new(SILENCE, "exit 2", SILENCE, SILENCE);

    let (report, runtime) = run_script(host, Behaviour::default());

    assert_eq!(report.exit_code, ExitCode::Success, "{report:?}");
    let said = runtime.host.unwrap().handed_back("report.txt");
    assert_eq!(said, ["unreachable key"]);
}

#[test]
fn a_leftover_that_cannot_be_removed_is_named_with_what_to_delete() {
    let dir = TempDir::new("demo-stuck");
    let demos = demos(&dir);
    let id = "20261201T221500Z-3f9a0c1d2e4b5a69";
    // A directory in place of the lock file cannot be opened as one, not even by root; a file in
    // place of a directory without a lock cannot be removed as one.
    let lock = demos.join(format!("{id}.lock"));
    let unlocked = demos.join(id);
    for (in_the_way, named) in [(&lock, &lock), (&unlocked, &unlocked)] {
        std::fs::create_dir_all(&demos).unwrap();
        if in_the_way == &lock {
            std::fs::create_dir(in_the_way).unwrap();
        } else {
            std::fs::write(in_the_way, "in the way").unwrap();
        }

        let report = demo(&demo_request(&dir), &FakeBox::default());

        assert_eq!(report.exit_code, ExitCode::InternalError, "{report:?}");
        let error = report.error.as_deref().unwrap();
        assert!(error.contains(named.to_str().unwrap()), "{error}");
        assert!(error.contains("by hand"), "{error}");
        std::fs::remove_dir_all(&demos).unwrap();
    }
}

#[test]
fn settings_of_the_users_git_that_change_files_do_not_reach_the_demo() {
    // In a process of its own, whose home directory has them.
    let home = TempDir::new("demo-hostile-home");
    std::fs::create_dir_all(home.path().join(".config/git")).unwrap();
    let attributes = "* text eol=crlf working-tree-encoding=UTF-16 ident filter=broken\n";
    std::fs::write(home.path().join(".config/git/attributes"), attributes).unwrap();
    std::fs::write(home.path().join(".config/git/ignore"), "*\n").unwrap();
    std::fs::write(
        home.path().join(".gitconfig"),
        "[core]\n\tautocrlf = true\n\teol = crlf\n\
         [filter \"broken\"]\n\tsmudge = false\n\tclean = false\n\trequired = true\n",
    )
    .unwrap();

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "three_stopped_attempts_are_reported_with_the_events_of_the_run",
        ])
        .env("HOME", home.path())
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("1 passed"), "{stdout}");
}
