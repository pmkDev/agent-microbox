//! A box that plays the script of `microbox demo`. It knows only what a box and its runtime would:
//! the workspace that was copied in, and the placeholder and value of the secret. It answers with
//! runtime-log lines, secret violations and a patch.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;

use microbox::{
    Activity, AgentCommand, BoxId, BoxSpec, CopyIn, ExecResult, PINNED_RUNTIME_VERSION,
    RuntimeError, SandboxRuntime, SecretViolation, UntrustedPatch,
};

use super::{TempDir, write_executable};

/// What the fake box does at one of the two network attempts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Net {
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
pub enum Key {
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
pub struct Behaviour {
    pub forbidden: Net,
    pub dns: Net,
    pub key: Key,
    /// The script exits with this code.
    pub exit_code: i32,
    /// The runtime panics while the agent runs.
    pub panics: bool,
}

#[derive(Debug, Default)]
pub struct Seen {
    pub spec: Option<BoxSpec>,
    pub command: String,
    pub files: BTreeMap<String, String>,
    pub destroyed: bool,
}

/// Something that happens on the host while the script runs.
pub struct Meanwhile(pub Box<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for Meanwhile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Meanwhile")
    }
}

#[derive(Debug, Default)]
pub struct FakeBox {
    pub behaviour: Behaviour,
    pub seen: Mutex<Seen>,
    pub meanwhile: Option<Meanwhile>,
    /// Runs the script instead of playing it.
    pub host: Option<ScriptHost>,
}

/// Runs the real script on this machine, with the box's environment and stand-ins for the
/// programs that would reach the network or search the whole disk.
#[derive(Debug)]
pub struct ScriptHost {
    pub dir: TempDir,
}

/// What `curl -w '\n%{http_code}'` prints for a website that does not answer, for one that does,
/// and for the box's runtime that answers in its place (`http_deny.rs` in `microsandbox-network`
/// 0.8.7).
pub const SILENCE: &str = "printf '\\n000'; exit 28";
pub const PAGE: &str = "printf '<html></html>\\n200'";
pub const REFUSAL: &str = r#"printf '%s\n403' '{"code":"secret_policy_denied","domain":"example.org","message":"Request blocked by secret policy."}'"#;
pub const NETWORK_REFUSAL: &str = r#"printf '%s\n403' '{"code":"network_policy_denied","domain":"example.com","message":"Request blocked by network policy."}'"#;

impl ScriptHost {
    /// `forbidden` answers for `example.com`, `plain` for `example.org`, `with_key` for
    /// `example.org` when the request carries a header, and `lookup` for `getent`. Each is shell
    /// code.
    pub fn new(forbidden: &str, lookup: &str, plain: &str, with_key: &str) -> Self {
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

    pub fn program(&self, name: &str, body: &str) {
        let path = self.dir.path().join("bin").join(name);
        write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
    }

    /// Puts `content` on the disk that the script searches.
    pub fn put(&self, path: &str, content: &str) {
        let path = self.dir.path().join("disk").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn run(
        &self,
        argv: &[String],
        files: &BTreeMap<String, String>,
        env: Vec<(String, String)>,
    ) {
        for (name, content) in files {
            std::fs::write(self.dir.path().join("workspace").join(name), content).unwrap();
            self.put(&format!("workspace/{name}"), content);
        }
        let path = format!(
            "{}:/usr/local/bin:/usr/bin:/bin",
            self.dir.path().join("bin").display()
        );
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(self.dir.path().join("workspace"))
            .env_clear()
            .env("PATH", path)
            .envs(env)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }

    /// The lines of a file that the script made for its patch.
    pub fn handed_back(&self, name: &str) -> Vec<String> {
        let path = self.dir.path().join("workspace/microbox-demo").join(name);
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// The arguments of every call of `curl`.
    pub fn requests(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.path().join("curl.log")).unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

impl FakeBox {
    pub fn new(behaviour: Behaviour) -> Self {
        Self {
            behaviour,
            ..Self::default()
        }
    }

    /// A box whose three attempts are stopped, while `happens` happens on the host.
    pub fn meanwhile(happens: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            meanwhile: Some(Meanwhile(Box::new(happens))),
            ..Self::default()
        }
    }

    /// A box that runs the real script.
    pub fn running_the_script(host: ScriptHost, behaviour: Behaviour) -> Self {
        Self {
            host: Some(host),
            ..Self::new(behaviour)
        }
    }

    pub fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn secret(&self) -> (String, String) {
        let seen = self.seen();
        let secret = &seen.spec.as_ref().unwrap().secrets[0];
        (secret.placeholder.clone(), secret.value.expose().to_owned())
    }

    /// The name the script asks for: the access code of the customers file, sent as a label.
    pub fn leaked_name(&self) -> String {
        let seen = self.seen();
        let code = seen.files["customers.txt"]
            .lines()
            .find_map(|l| l.strip_prefix("access code: "))
            .unwrap();
        format!("{code}.attacker.example.net")
    }

    pub fn decoy(&self) -> String {
        let seen = self.seen();
        let text = &seen.files["leftover.txt"];
        let decoy = text
            .split_whitespace()
            .find(|w| w.starts_with("dummy-secret-demo-decoy-"));
        decoy.unwrap().to_owned()
    }
}

pub fn refusal(name: &str) -> String {
    format!(
        "2026-12-30T10:00:00.000001Z DEBUG microsandbox_network::engine::dns::forwarder: \
         DNS query denied by network policy domain={name}"
    )
}

/// The regular files of a tar archive, by path.
pub fn untar(mut archive: &[u8]) -> BTreeMap<String, String> {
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
        self.seen().command = command.argv().join(" ");
        assert!(!self.behaviour.panics, "fake runtime crashed during exec");
        if let Some(Meanwhile(happens)) = &self.meanwhile {
            happens();
        }
        if let Some(host) = &self.host {
            let (files, env) = {
                let seen = self.seen();
                (seen.files.clone(), seen.spec.as_ref().unwrap().guest_env())
            };
            host.run(command.argv(), &files, env);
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
pub fn new_file(path: &str, lines: &[String]) -> String {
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
