//! Looks at the machine and says what `microbox` needs and does not find. It changes nothing. What
//! it cannot find out it calls unknown.

use std::fmt::Write as _;
use std::io::ErrorKind;

use serde_json::json;

use super::machine::{Machine, typed};
use super::{INSTALL_DOC, SetupRequest};
use crate::claude::{ClaudeKey, STORED_KEY};
use crate::events::EVENT_SCHEMA_VERSION;
use crate::limits::Limits;
use crate::outcome::ExitCode;
use crate::preflight::{PINNED_RUNTIME_VERSION, PreflightError, check_kvm, check_runtime_version};
use crate::runtime::BoxId;
use crate::secrets::NoAnswer;

/// The group whose members may use KVM, in every distribution that has one for it.
const KVM_GROUP: &str = "kvm";
/// The oldest glibc that a release is built and tested for.
const GLIBC: (u32, u32) = (2, 39);
/// Room for the images and Claude Code, beside a box's own disk.
const DOWNLOADS_MIB: u64 = 1024;
const LITE_MODE: &str = "https://github.com/pmkDev/agent-microbox-platform";
const LIVE_DEMO: &str = "https://amp-live-demo.philippkoulen.workers.dev";

/// What setup looks at, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingKind {
    System,
    Kvm,
    Runtime,
    HomeDirectory,
    Cosign,
    Git,
    Curl,
    Disk,
    Memory,
    CredentialStore,
    Key,
}

impl FindingKind {
    /// Stable machine-readable name, as in the `--json` report.
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Kvm => "kvm",
            Self::Runtime => "runtime",
            Self::HomeDirectory => "home_directory",
            Self::Cosign => "cosign",
            Self::Git => "git",
            Self::Curl => "curl",
            Self::Disk => "disk",
            Self::Memory => "memory",
            Self::CredentialStore => "credential_store",
            Self::Key => "key",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Kvm => "KVM",
            Self::Runtime => "Runtime",
            Self::HomeDirectory => "Home directory",
            Self::Cosign => "cosign",
            Self::Git => "git",
            Self::Curl => "curl",
            Self::Disk => "Disk",
            Self::Memory => "Memory",
            Self::CredentialStore => "Credential store",
            Self::Key => "Key for Claude Code",
        }
    }
}

/// How a finding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingState {
    Ok,
    /// Without it no box starts.
    Missing,
    /// It is right from the user's next login on. Until then no box starts.
    NewLogin,
    /// Boxes start without it, but something else does not work, or may not.
    Notice,
    /// It could not be found out.
    Unknown,
}

impl FindingState {
    /// Stable machine-readable name, as in the `--json` report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::NewLogin => "new_login",
            Self::Notice => "notice",
            Self::Unknown => "unknown",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "MISSING",
            Self::NewLogin => "NEW LOGIN",
            Self::Notice => "note",
            Self::Unknown => "unknown",
        }
    }
}

/// One thing that setup looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: FindingKind,
    pub state: FindingState,
    /// What was found.
    pub says: String,
    /// What the user can do about it.
    pub helps: Option<String>,
}

impl Finding {
    fn new(kind: FindingKind, state: FindingState, says: impl Into<String>) -> Self {
        Self {
            kind,
            state,
            says: says.into(),
            helps: None,
        }
    }

    fn helps(mut self, helps: impl Into<String>) -> Self {
        self.helps = Some(helps.into());
        self
    }

    /// Text for humans, without a line break at its end.
    pub(super) fn to_human(&self) -> String {
        let mut out = format!(
            "{:<9}  {}: {}",
            self.state.label(),
            self.kind.title(),
            self.says
        );
        for line in self.helps.iter().flat_map(|helps| helps.lines()) {
            let _ = write!(out, "\n{:<9}  {line}", "");
        }
        out
    }
}

/// Something that setup can do as root to get rid of findings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The findings that it is for.
    pub solves: Vec<FindingKind>,
    /// What it changes on the machine.
    pub changes: String,
    /// How the user takes it back.
    pub undo: String,
    /// The commands, each a program and its arguments.
    pub commands: Vec<Vec<String>>,
    /// Setup has no way to root here, so the user has to run the commands.
    pub by_hand: bool,
}

/// What [`check_machine`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupReport {
    pub findings: Vec<Finding>,
    pub steps: Vec<Step>,
}

impl SetupReport {
    pub fn finding(&self, kind: FindingKind) -> Option<&Finding> {
        self.findings.iter().find(|finding| finding.kind == kind)
    }

    /// What keeps a box from starting.
    pub(super) fn blocking(&self) -> impl Iterator<Item = &Finding> {
        use FindingState::{Missing, NewLogin};
        let findings = self.findings.iter();
        findings.filter(|finding| [Missing, NewLogin].contains(&finding.state))
    }

    /// Something is missing that no step of setup brings.
    pub(super) fn is_beyond_setup(&self) -> bool {
        self.blocking().any(|finding| {
            let solves = |step: &Step| step.solves.contains(&finding.kind);
            finding.state == FindingState::Missing && !self.steps.iter().any(solves)
        })
    }

    /// [`ExitCode::Success`] when nothing that was found keeps a box from starting.
    pub fn exit_code(&self) -> ExitCode {
        match self.blocking().next() {
            None => ExitCode::Success,
            Some(_) => ExitCode::PreflightFailed,
        }
    }

    /// Why no box starts here, in one line.
    pub fn error(&self) -> Option<String> {
        let names: Vec<_> = self.blocking().map(|f| f.kind.title()).collect();
        (!names.is_empty()).then(|| format!("no box can start here yet: {}", names.join(", ")))
    }

    /// One-line JSON for machine callers (`microbox setup --check --json`).
    pub fn to_json(&self) -> String {
        let findings = self.findings.iter().map(|finding| {
            json!({
                "finding": finding.kind.name(),
                "result": finding.state.name(),
                "says": finding.says,
                "helps": finding.helps,
            })
        });
        let steps = self.steps.iter().map(|step| {
            let commands = step.commands.iter().map(|argv| typed(argv).to_string());
            json!({
                "solves": step.solves.iter().map(|kind| kind.name()).collect::<Vec<_>>(),
                "changes": step.changes,
                "undo": step.undo,
                "commands": commands.collect::<Vec<_>>(),
                "by_hand": step.by_hand,
            })
        });
        json!({
            "schema_version": EVENT_SCHEMA_VERSION,
            "status": self.exit_code().name(),
            "exit_code": self.exit_code().code(),
            "error": self.error(),
            "findings": findings.collect::<Vec<_>>(),
            "steps": steps.collect::<Vec<_>>(),
        })
        .to_string()
    }

    /// Text for humans. Never parse it; use [`SetupReport::to_json`].
    pub fn to_human(&self) -> String {
        let findings: Vec<_> = self.findings.iter().map(Finding::to_human).collect();
        format!(
            "what a box needs, and what is here:\n{}",
            findings.join("\n")
        )
    }
}

/// Looks at everything that `microbox` needs on this machine. Changes nothing and asks nothing.
pub fn check_machine(request: &SetupRequest) -> SetupReport {
    use FindingKind::{Curl, Git};
    let look = Look::new(request);
    let (kvm, group) = look.kvm();
    let programs = [
        look.program(Git, "no box starts without it"),
        look.program(
            Curl,
            "`microbox claude` downloads Claude Code with it, and `microbox update` a release",
        ),
    ];
    let packages = look.packages(&programs);
    let (store, key) = look.credentials();
    let [git, curl] = programs;
    SetupReport {
        findings: vec![
            look.system(),
            kvm,
            look.runtime(),
            look.home_directory(),
            look.cosign(),
            git,
            curl,
            look.disk(),
            look.memory(),
            store,
            key,
        ],
        steps: group.into_iter().chain(packages).collect(),
    }
}

/// How setup gets the rights of root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Root {
    /// It has them.
    Already,
    Sudo,
    /// There is no `sudo`.
    No,
}

/// What more than one check needs to know.
struct Look<'a> {
    request: &'a SetupRequest<'a>,
    machine: &'a dyn Machine,
    /// The name of the user.
    user: Option<String>,
    root: Root,
    os_release: String,
    /// The release of the kernel.
    kernel: String,
}

impl<'a> Look<'a> {
    fn new(request: &'a SetupRequest<'a>) -> Self {
        let machine = request.machine;
        let said = |program: &str, args: &[&str]| -> Option<String> {
            let said = machine.output(program.as_ref(), args).ok()?;
            Some(said.trim().to_owned()).filter(|said| !said.is_empty())
        };
        let root = match said("id", &["-u"]).as_deref() {
            Some("0") => Root::Already,
            _ => match machine.output("sudo".as_ref(), &["--version"]) {
                Err(e) if e.kind() == ErrorKind::NotFound => Root::No,
                _ => Root::Sudo,
            },
        };
        Self {
            request,
            machine,
            user: said("id", &["-un"]),
            root,
            os_release: machine.read("/etc/os-release").unwrap_or_default(),
            kernel: machine
                .read("/proc/sys/kernel/osrelease")
                .unwrap_or_default(),
        }
    }

    fn output(&self, program: &str, args: &[&str]) -> std::io::Result<String> {
        let said = self.machine.output(program.as_ref(), args)?;
        Ok(said.trim().to_owned())
    }

    /// A value of `/etc/os-release`.
    fn os(&self, key: &str) -> Option<&str> {
        let mut lines = self.os_release.lines();
        let value = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix('='))?;
        Some(value.trim_matches(['"', '\'']))
    }

    fn has_apt(&self) -> bool {
        let families = [self.os("ID"), self.os("ID_LIKE")];
        let mut names = families
            .into_iter()
            .flatten()
            .flat_map(str::split_whitespace);
        names.any(|name| ["debian", "ubuntu"].contains(&name))
    }

    fn is_wsl(&self) -> bool {
        self.kernel.to_lowercase().contains("microsoft")
    }

    /// `argv` with the rights of root, as setup runs it. When nobody is there to type a password,
    /// `sudo` shall not wait for one.
    fn as_root(&self, argv: &[&str]) -> Vec<String> {
        let SetupRequest { yes, claude, .. } = self.request;
        let nobody = *yes && claude.secrets.terminal.is_none();
        let before: &[&str] = match self.root {
            Root::Sudo if nobody => &["sudo", "-n"],
            Root::Sudo => &["sudo"],
            Root::Already | Root::No => &[],
        };
        before.iter().chain(argv).map(|&s| s.to_owned()).collect()
    }

    /// The same for the user to type.
    fn for_root(&self, argv: &[&str]) -> String {
        let argv: Vec<_> = argv.iter().map(|&word| word.to_owned()).collect();
        let command = typed(&argv);
        match self.root {
            Root::Sudo => format!("`sudo {command}`"),
            Root::Already | Root::No => format!("`{command}`"),
        }
    }

    fn system(&self) -> Finding {
        use FindingState::{Missing, Notice, Ok as Fine, Unknown};
        let kind = FindingKind::System;
        let name = self.os("PRETTY_NAME").unwrap_or("Linux");
        let wsl = if self.is_wsl() { " in WSL" } else { "" };
        let user = match &self.user {
            Some(user) => format!("user {user}"),
            None => "user unknown".to_owned(),
        };
        let supported = format!(
            "microbox is made for x86_64 Linux with glibc {}.{} or newer, such as Ubuntu 24.04",
            GLIBC.0, GLIBC.1
        );
        let machine = self.output("uname", &["-m"]);
        let libc = self.output("getconf", &["GNU_LIBC_VERSION"]);
        let says = format!(
            "{name}{wsl}, {}, {}, {user}",
            machine.as_deref().unwrap_or("processor unknown"),
            libc.as_deref().unwrap_or("glibc unknown"),
        );
        let state = match (&machine, libc.as_deref().ok().and_then(glibc)) {
            (Ok(machine), _) if machine != "x86_64" => Missing,
            (Err(_), _) | (_, None) => Unknown,
            (Ok(_), Some(version)) if version < GLIBC => Notice,
            _ => Fine,
        };
        let finding = Finding::new(kind, state, says);
        match state {
            Fine => finding,
            Missing => finding.helps(format!(
                "{supported}. The live demo runs in a browser: {LIVE_DEMO}"
            )),
            _ => finding.helps(supported),
        }
    }

    fn kvm(&self) -> (Finding, Option<Step>) {
        let finding = |state, says| Finding::new(FindingKind::Kvm, state, says);
        let missing = |says| finding(FindingState::Missing, says);
        let probe = &self.request.claude.kvm;
        let device = probe.device().display();
        let reason = match check_kvm(probe) {
            Ok(()) => {
                let says = format!("you can use {device}");
                return (finding(FindingState::Ok, says), None);
            }
            Err(PreflightError::KvmMissing { .. }) => {
                let says = format!("there is no {device}");
                return (missing(says).helps(self.without_kvm()), None);
            }
            Err(PreflightError::KvmNotAccessible { reason, .. }) => reason,
            Err(other) => other.to_string(),
        };
        let says = format!("{device} is there, but you cannot open it: {reason}");
        match self.way_to_kvm() {
            WayToKvm::Join { user } => {
                let step = Step {
                    solves: vec![FindingKind::Kvm],
                    changes: format!(
                        "it adds the user {user} to the group {KVM_GROUP}, whose members may use \
                         KVM. That holds from your next login on"
                    ),
                    undo: format!(
                        "{}, then log in again",
                        self.for_root(&["gpasswd", "--delete", &user, KVM_GROUP])
                    ),
                    commands: vec![self.as_root(&["usermod", "-aG", KVM_GROUP, &user])],
                    by_hand: self.root == Root::No,
                };
                let helps = format!("It belongs to the group {KVM_GROUP}, and you are not in it.");
                (missing(says).helps(helps), Some(step))
            }
            WayToKvm::LogIn => {
                let says = format!(
                    "you are in the group {KVM_GROUP}, but were not yet when you logged in"
                );
                let finding = finding(FindingState::NewLogin, says)
                    .helps(format!("Log in again. {NEW_LOGIN}"));
                (finding, None)
            }
            // The group is not the reason.
            WayToKvm::Allowed => (missing(says).helps(self.without_kvm()), None),
            WayToKvm::Closed { group, mode } => {
                let helps = format!(
                    "It belongs to the group {group} with the mode {mode}. Most systems give it to \
                     the group {KVM_GROUP} with the mode 660 when they start, through udev. Restart \
                     the machine. In WSL that needs systemd: `systemd=true` below `[boot]` in \
                     /etc/wsl.conf, then `wsl --shutdown` in PowerShell. In a container it is up to \
                     whoever starts it."
                );
                (missing(says).helps(helps), None)
            }
            WayToKvm::Unknown(why) => {
                let helps = format!("Who may open it is unknown: {why}. See {INSTALL_DOC}#kvm");
                (missing(says).helps(helps), None)
            }
        }
    }

    /// Why the user cannot open the device, as far as its group and mode say.
    fn way_to_kvm(&self) -> WayToKvm {
        let unknown = |what: &str| WayToKvm::Unknown(format!("cannot find out {what}"));
        if self.root == Root::Already {
            return WayToKvm::Allowed;
        }
        let device = self.request.claude.kvm.device().to_string_lossy();
        let stat = self.output("stat", &["-c", "%a %g %G", "--", &device]);
        let stat = stat.unwrap_or_default();
        let [mode, id, group] = stat.split(' ').collect::<Vec<_>>()[..] else {
            return unknown("its group");
        };
        let group_may = u32::from_str_radix(mode, 8).is_ok_and(|mode| mode & 0o060 == 0o060);
        let has = |groups: &str| groups.split_whitespace().any(|group| group == id);
        match self.output("id", &["-G"]) {
            Err(_) => return unknown("your groups"),
            Ok(groups) if group_may && has(&groups) => return WayToKvm::Allowed,
            Ok(_) => {}
        }
        // Another group can open more than KVM to its members.
        if group != KVM_GROUP || !group_may {
            return WayToKvm::Closed {
                group: group.to_owned(),
                mode: mode.to_owned(),
            };
        }
        let Some(user) = self.user.clone() else {
            return unknown("your user name");
        };
        // The groups of the next login.
        match self.output("id", &["-G", "--", &user]) {
            Err(_) => unknown("the groups of your next login"),
            Ok(groups) if has(&groups) => WayToKvm::LogIn,
            Ok(_) => WayToKvm::Join { user },
        }
    }

    /// What helps on this machine when it has no KVM, and what remains if nothing does.
    fn without_kvm(&self) -> String {
        let is_there = |path: &str| self.machine.read(path).is_ok();
        // What systemd says it runs in. Started by WSL itself, it says `wsl`.
        let systemd_in = self.machine.read("/run/systemd/container");
        let is_container = ["/.dockerenv", "/run/.containerenv"]
            .into_iter()
            .any(is_there)
            || systemd_in.is_ok_and(|what| what.trim() != "wsl");
        let processor = self.machine.read("/proc/cpuinfo");
        let has = |flag: &str| {
            let text = processor.as_deref().unwrap_or_default();
            let flags = text.lines().find(|line| line.starts_with("flags"));
            flags.is_some_and(|flags| flags.split_whitespace().any(|f| f == flag))
        };
        let module = [("vmx", "kvm_intel"), ("svm", "kvm_amd")];
        let module = module.into_iter().find(|(flag, _)| has(flag));
        let helps = if is_container {
            "This is a container. Whoever starts it has to hand it /dev/kvm, with Docker \
             `--device /dev/kvm`, on a machine that has KVM."
                .to_owned()
        } else if self.kernel.trim_end().ends_with("-Microsoft") {
            "This is WSL1, which has no KVM. In PowerShell, `wsl --list --verbose` shows the name of \
             this distribution, and `wsl --set-version <name> 2` turns it into WSL2."
                .to_owned()
        } else if let Some((_, module)) = module {
            format!(
                "The processor can do it, but the kernel does not offer it. `sudo modprobe {module}` \
                 loads the part of the kernel that is missing, and says why if it cannot."
            )
        } else if self.is_wsl() {
            "This is WSL2 without nested virtualization, which needs Windows 11. It is on there \
             unless the file .wslconfig in your Windows user directory turns it off: below `[wsl2]` \
             put `nestedVirtualization=true`. Then `wsl --shutdown` in PowerShell, which ends \
             everything that runs in WSL.\n\
             If it was on already: `wsl --update` in PowerShell, look whether virtualization is on \
             in the firmware (BIOS or UEFI), and if Windows itself runs in a virtual machine, turn \
             on nested virtualization for that one."
                .to_owned()
        } else if processor.is_err() {
            "Why is unknown: /proc/cpuinfo cannot be read.".to_owned()
        } else if has("hypervisor") {
            "This is a virtual machine, and the machine below it does not pass virtualization on. \
             Turn on nested virtualization there. Many cloud servers do not offer it."
                .to_owned()
        } else {
            "Turn on virtualization in the firmware of this computer (BIOS or UEFI), where it is \
             called Intel VT-x, AMD-V or SVM. A processor without it cannot run boxes."
                .to_owned()
        };
        format!(
            "{helps}\n\
             Without KVM there is no box, and no weaker mode instead.\n\
             If nothing helps, the Agent Microbox Platform has a lite mode that runs agents in \
             containers. They share the kernel of this machine and isolate less than a box. It needs \
             about 24 GB of memory: {LITE_MODE}\n\
             The live demo runs in a browser: {LIVE_DEMO}"
        )
    }

    fn runtime(&self) -> Finding {
        let kind = FindingKind::Runtime;
        let error = match &self.request.runtime {
            Ok(runtime) => match check_runtime_version(*runtime) {
                Ok(()) => {
                    let says = format!("microsandbox {PINNED_RUNTIME_VERSION}");
                    return Finding::new(kind, FindingState::Ok, says);
                }
                Err(e) => e.to_string(),
            },
            Err(e) => e.clone(),
        };
        Finding::new(kind, FindingState::Missing, error).helps(comes_with_microbox())
    }

    fn home_directory(&self) -> Finding {
        let finding = |state, says: String| Finding::new(FindingKind::HomeDirectory, state, says);
        match &self.request.runtime {
            Err(_) => finding(
                FindingState::Unknown,
                "whether its path is short enough shows only with the runtime".to_owned(),
            ),
            Ok(runtime) => match runtime.check_host() {
                Ok(()) => finding(
                    FindingState::Ok,
                    "its path is short enough for the runtime".to_owned(),
                ),
                Err(e) => finding(FindingState::Missing, e.to_string())
                    .helps("Use a user whose home directory has a shorter path."),
            },
        }
    }

    fn cosign(&self) -> Finding {
        let missing = |says: String| Finding::new(FindingKind::Cosign, FindingState::Missing, says);
        let program = match &self.request.cosign {
            Ok(program) => program,
            Err(e) => return missing(e.clone()).helps(comes_with_microbox()),
        };
        match self.machine.output(program.as_os_str(), &["version"]) {
            Ok(said) => {
                let version = said
                    .lines()
                    .find_map(|line| line.strip_prefix("GitVersion:"));
                let says = version.map_or("its version is unknown", str::trim);
                Finding::new(FindingKind::Cosign, FindingState::Ok, says)
            }
            Err(e) => {
                let program = program.display();
                let says = format!("cannot start `{program}` ({e}). It checks every signature");
                missing(says).helps(comes_with_microbox())
            }
        }
    }

    /// A program of the system, of the same name as its package.
    fn program(&self, kind: FindingKind, needed: &str) -> Finding {
        let name = kind.name();
        match self.output(name, &["--version"]) {
            Ok(said) => {
                // `curl` names every library that it was built with.
                let version = said.lines().next().unwrap_or_default();
                let version = version.split(" (").next().unwrap_or_default();
                Finding::new(kind, FindingState::Ok, version)
            }
            Err(e) => {
                let state = match kind {
                    FindingKind::Curl => FindingState::Notice,
                    _ => FindingState::Missing,
                };
                let says = if e.kind() == ErrorKind::NotFound {
                    format!("it is not installed; {needed}")
                } else {
                    format!("it does not work ({e}); {needed}")
                };
                Finding::new(kind, state, says).helps(if self.has_apt() {
                    format!("The package {name} brings it.")
                } else {
                    format!("Install {name} with the package manager of your system.")
                })
            }
        }
    }

    /// Installs what is missing of `programs`, where setup knows how.
    fn packages(&self, programs: &[Finding]) -> Option<Step> {
        let missing = programs.iter().filter(|p| p.state != FindingState::Ok);
        let solves: Vec<_> = missing.map(|program| program.kind).collect();
        let names: Vec<_> = solves.iter().map(|kind| kind.name()).collect();
        self.install(solves, &names)
    }

    fn install(&self, solves: Vec<FindingKind>, packages: &[&str]) -> Option<Step> {
        if packages.is_empty() || !self.has_apt() {
            return None;
        }
        // Without a terminal of its own for dpkg, whose progress would fill the screen.
        let install = [
            &["apt-get", "install", "-y", "-o", "Dpkg::Use-Pty=0"],
            packages,
        ]
        .concat();
        Some(Step {
            solves,
            changes: format!(
                "it installs {} and what that needs, from the packages of your system",
                packages.join(" and ")
            ),
            undo: format!(
                "{}, unless something else needs it",
                self.for_root(&[&["apt-get", "remove"], packages].concat())
            ),
            commands: vec![self.as_root(&["apt-get", "update"]), self.as_root(&install)],
            by_hand: self.root == Root::No,
        })
    }

    fn disk(&self) -> Finding {
        let finding = |state, says| Finding::new(FindingKind::Disk, state, says);
        let unknown = |why: String| {
            let says = format!("cannot find out how much is free: {why}");
            finding(FindingState::Unknown, says)
        };
        let runtime = match &self.request.runtime {
            Ok(runtime) => runtime,
            Err(_) => return unknown("without the runtime it is open where boxes go".to_owned()),
        };
        // No box has this one. Only the directory that it would be in counts.
        let home = match runtime.box_home(&BoxId::new("microbox-00000000")) {
            Ok(home) => home,
            Err(e) => return unknown(e.to_string()),
        };
        let boxes = home.parent().unwrap_or(&home);
        let free = match self.machine.free_space(boxes) {
            Ok(free) => free,
            Err(e) => return unknown(e.to_string()),
        };
        let one_box = Limits::default().disk_mib;
        let says = format!("{} free for {}", gib(free), boxes.display());
        if free >= (one_box + DOWNLOADS_MIB) << 20 {
            return finding(FindingState::Ok, says);
        }
        finding(FindingState::Notice, says).helps(format!(
            "A box can take up to {}, and the images and Claude Code come on top. A run that finds \
             the disk full fails.",
            gib(one_box << 20)
        ))
    }

    fn memory(&self) -> Finding {
        let finding = |state, says| Finding::new(FindingKind::Memory, state, says);
        let kib = |name: &str| -> Option<u64> {
            let text = self.machine.read("/proc/meminfo").ok()?;
            let mut lines = text.lines();
            let value = lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
            value.trim().strip_suffix("kB")?.trim().parse().ok()
        };
        let (Some(free), Some(total)) = (kib("MemAvailable"), kib("MemTotal")) else {
            let says = "cannot find out how much is free: /proc/meminfo does not say it";
            return finding(FindingState::Unknown, says.to_owned());
        };
        let says = format!("{} free of {}", gib(free << 10), gib(total << 10));
        let one_box = Limits::default().memory_mib;
        if free >= one_box << 10 {
            return finding(FindingState::Ok, says);
        }
        let wsl = if self.is_wsl() {
            " WSL gets half of the computer's, or what `memory=` below `[wsl2]` in .wslconfig says."
        } else {
            ""
        };
        finding(FindingState::Notice, says).helps(format!(
            "A box can take up to {}. With less, Linux may end a run or another program.{wsl}",
            gib(one_box << 20)
        ))
    }

    /// The credential store, and the key that `microbox claude` would find.
    fn credentials(&self) -> (Finding, Finding) {
        let secrets = &self.request.claude.secrets;
        let store = |state, says: &str| Finding::new(FindingKind::CredentialStore, state, says);
        let key = |state, says: String| Finding::new(FindingKind::Key, state, says);
        let has = secrets.keyring.has(&secrets.env, STORED_KEY);
        let store = match &has {
            Ok(_) => store(FindingState::Ok, "it answers"),
            Err(NoAnswer::NoProgram(_)) => store(
                FindingState::Notice,
                "`secret-tool` is not installed, so no API key can be stored",
            )
            .helps(NO_STORE),
            Err(NoAnswer::Failed(why)) => {
                let says = format!("no API key can be stored: {why}");
                store(FindingState::Notice, &says).helps(NO_STORE)
            }
        };
        let key = match (ClaudeKey::in_environment(secrets), has) {
            (Some(found), _) => key(FindingState::Ok, found.describe(secrets)),
            (None, Ok(true)) => {
                let says = format!("{STORED_KEY} is in the credential store");
                key(FindingState::Ok, says)
            }
            (None, Ok(false) | Err(NoAnswer::NoProgram(_))) => {
                let says = "none here, so each `microbox claude` asks for one";
                key(FindingState::Notice, says.to_owned())
            }
            (None, Err(NoAnswer::Failed(_))) => {
                let says = "none in the environment. Whether one is stored is unknown";
                key(FindingState::Unknown, says.to_owned())
            }
        };
        (store, key)
    }
}

/// How the user gets a new login, and what comes then.
pub(super) const NEW_LOGIN: &str = "On a desktop, end the whole session or restart; over SSH, connect again; in WSL, close all \
     its windows and open a new one. Then type `microbox setup` again: it goes on from there.";
const NO_STORE: &str = "Only for an API key on a desktop. Without it, `microbox claude` asks for the \
                        key in each run or takes it from the environment.";

/// Who may open the device of KVM.
enum WayToKvm {
    /// The user, once in its group.
    Join {
        user: String,
    },
    /// The user, from the next login on.
    LogIn,
    /// The user: something else is the reason.
    Allowed,
    /// Nobody in a group that setup would add the user to.
    Closed {
        group: String,
        mode: String,
    },
    Unknown(String),
}

/// The step that brings the program for the credential store, where that makes sense: on a desktop.
/// WSL has windows, but no store.
pub(super) fn credential_store_step(request: &SetupRequest) -> Option<Step> {
    let look = Look::new(request);
    let env = &request.claude.secrets.env;
    let is_desktop = env.get("DISPLAY").is_some() || env.get("WAYLAND_DISPLAY").is_some();
    let missing = matches!(
        request.claude.secrets.keyring.has(env, STORED_KEY),
        Err(NoAnswer::NoProgram(_))
    );
    if !is_desktop || look.is_wsl() || !missing {
        return None;
    }
    look.install(vec![FindingKind::CredentialStore], &["libsecret-tools"])
}

/// Whether this is root only because another user called `sudo`.
pub(super) fn is_root_by_sudo(request: &SetupRequest) -> bool {
    let env = &request.claude.secrets.env;
    let caller = env.get("SUDO_UID").filter(|&uid| uid != "0");
    caller.is_some() && Look::new(request).root == Root::Already
}

fn comes_with_microbox() -> String {
    format!("The installation of microbox brings the right one: {INSTALL_DOC}")
}

/// The version in what `getconf GNU_LIBC_VERSION` prints: `glibc 2.39`.
fn glibc(said: &str) -> Option<(u32, u32)> {
    let mut parts = said.strip_prefix("glibc ")?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn gib(bytes: u64) -> String {
    let tenths = bytes / ((1 << 30) / 10);
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}
