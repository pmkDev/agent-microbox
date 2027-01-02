//! L1: `microbox setup`, through [`microbox::setup`] and [`microbox::check_machine`] with a machine
//! that does not exist, a fake runtime, a fake credential store and a pseudo terminal. Only obvious
//! dummies are used as keys.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::time::Duration;

use microbox::{
    Activity, AgentCommand, BoxId, BoxSpec, CopyIn, ExecResult, ExitCode, FindingKind,
    FindingState, HostEnv, ImageChoice, Keyring, KvmProbe, Machine, PinnedImages, RuntimeError,
    SandboxRuntime, Screen, SecretViolation, SetupReport, SetupRequest, Terminal, ThisMachine,
    UntrustedPatch, check_machine, setup,
};
use support::claude::{Written, claude_request};
use support::demo_box::{Behaviour, FakeBox, Net};
use support::pty::Pty;
use support::secret_tool::FakeSecretTool;
use support::{Call, FakeRuntime, Script, TempDir, git};

const DUMMY: &str = "dummy-secret-0000";
const API_KEY: &str = "ANTHROPIC_API_KEY";
const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const JOIN: &str = "sudo usermod -aG kvm dev";
const INSTALL: &str = "sudo apt-get install -y -o Dpkg::Use-Pty=0 git curl";
const GIB: u64 = 1 << 30;

const UBUNTU: &str =
    "PRETTY_NAME=\"Ubuntu 24.04.2 LTS\"\nNAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n";
const FEDORA: &str = "PRETTY_NAME=\"Fedora Linux 43\"\nID=fedora\n";
const WSL2: &str = "6.6.87.2-microsoft-standard-WSL2\n";

/// A computer that has everything, with the user `dev`. Its device for KVM is a file that can be
/// opened, or a directory, which cannot: that holds for root too, as whom these tests can run.
struct FakeMachine {
    dir: TempDir,
    /// The project, and what runs write.
    desk: TempDir,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    files: BTreeMap<String, String>,
    /// What a program prints with its arguments. One that is not here is not installed.
    programs: BTreeMap<String, String>,
    /// Programs that are there and fail.
    broken: BTreeSet<String>,
    free: Option<u64>,
    /// The user is in the group from the next login on.
    joined: bool,
    /// The commands that were run to change something.
    changes: Vec<String>,
    /// Commands with this in them fail.
    refuses: Option<String>,
}

impl FakeMachine {
    fn ready() -> Self {
        let dir = TempDir::new("setup");
        std::fs::write(dir.path().join("kvm"), "").unwrap();
        let mut now = Now {
            free: Some(100 * GIB),
            ..Now::default()
        };
        for (path, text) in [
            ("/etc/os-release", UBUNTU),
            ("/proc/sys/kernel/osrelease", "6.8.0-60-generic\n"),
            (
                "/proc/meminfo",
                "MemTotal:       16777216 kB\nMemFree:          262144 kB\n\
                 MemAvailable:   12582912 kB\n",
            ),
            ("/proc/cpuinfo", "processor\t: 0\nflags\t\t: fpu vmx sse2\n"),
        ] {
            now.files.insert(path.to_owned(), text.to_owned());
        }
        for (call, says) in [
            ("id -u", "1000\n"),
            ("id -un", "dev\n"),
            ("id -G", "1000 27\n"),
            ("uname -m", "x86_64\n"),
            ("getconf GNU_LIBC_VERSION", "glibc 2.39\n"),
            ("sudo --version", "Sudo version 1.9.15p5\n"),
            ("git --version", "git version 2.43.0\n"),
            (
                "curl --version",
                "curl 8.5.0 (x86_64-pc-linux-gnu)\nRelease-Date: x\n",
            ),
            (
                "cosign version",
                "  cosign: a tool\n\nGitVersion:    v3.0.4\nGitCommit: x\n",
            ),
        ] {
            now.programs.insert(call.to_owned(), says.to_owned());
        }
        Self {
            dir,
            desk: TempDir::new("setup-desk"),
            now: Mutex::new(now),
        }
    }

    fn with(self, change: impl FnOnce(&mut Now)) -> Self {
        change(&mut self.now.lock().unwrap());
        self
    }

    fn without(self, program: &str) -> Self {
        self.with(|now| now.programs.retain(|call, _| !call.starts_with(program)))
    }

    fn file(self, path: &str, text: &str) -> Self {
        self.with(|now| {
            now.files.insert(path.to_owned(), text.to_owned());
        })
    }

    fn program(self, call: &str, says: &str) -> Self {
        self.with(|now| {
            now.programs.insert(call.to_owned(), says.to_owned());
        })
    }

    fn device(&self) -> PathBuf {
        self.dir.path().join("kvm")
    }

    fn without_kvm(self) -> Self {
        std::fs::remove_file(self.device()).unwrap();
        self
    }

    /// The device is there, and nobody can open it.
    fn closed(self) -> Self {
        let machine = self.without_kvm();
        std::fs::create_dir(machine.device()).unwrap();
        machine
    }

    /// The device belongs to a group that `dev` is not in, and nobody can open it.
    fn of_group(self, group: &str, mode: &str) -> Self {
        let machine = self.closed();
        let stat = format!("stat -c %a %g %G -- {}", machine.device().display());
        machine
            .program(&stat, &format!("{mode} 993 {group}\n"))
            .program("id -G -- dev", "1000 27\n")
    }

    /// The next login: it knows the new group, and then the device can be opened.
    fn log_in_again(&self) {
        let mut now = self.now.lock().unwrap();
        assert!(now.joined);
        now.programs
            .insert("id -G".to_owned(), "1000 27 993\n".to_owned());
        std::fs::remove_dir(self.device()).unwrap();
        std::fs::write(self.device(), "").unwrap();
    }

    fn changes(&self) -> Vec<String> {
        self.now.lock().unwrap().changes.clone()
    }
}

impl Machine for FakeMachine {
    fn read(&self, path: &str) -> io::Result<String> {
        let now = self.now.lock().unwrap();
        let text = now.files.get(path).cloned();
        text.ok_or(io::Error::from(io::ErrorKind::NotFound))
    }

    fn output(&self, program: &OsStr, args: &[&str]) -> io::Result<String> {
        let now = self.now.lock().unwrap();
        let call = [&[program.to_str().unwrap()], args].concat().join(" ");
        if now.broken.contains(&call) {
            return Err(io::Error::other("exit status: 1: broken"));
        }
        let says = now.programs.get(&call).cloned();
        says.ok_or(io::Error::from(io::ErrorKind::NotFound))
    }

    fn free_space(&self, _dir: &Path) -> io::Result<u64> {
        let free = self.now.lock().unwrap().free;
        free.ok_or(io::Error::from(io::ErrorKind::PermissionDenied))
    }

    fn change(&self, argv: &[String], _screen: &Screen) -> Result<(), String> {
        let mut now = self.now.lock().unwrap();
        let command = argv.join(" ");
        now.changes.push(command.clone());
        if now
            .refuses
            .as_ref()
            .is_some_and(|part| command.contains(part))
        {
            return Err("`sudo` failed. What went wrong is above".to_owned());
        }
        if command.contains("usermod -aG kvm dev") {
            now.joined = true;
            now.programs
                .insert("id -G -- dev".to_owned(), "1000 27 993\n".to_owned());
        }
        if command.contains("apt-get install") {
            for name in ["git", "curl"] {
                if argv.iter().any(|arg| arg == name) {
                    let says = format!("{name} 9\n");
                    now.programs.insert(format!("{name} --version"), says);
                }
            }
            if command.contains("libsecret-tools") {
                FakeSecretTool::new(self.dir.path());
            }
        }
        Ok(())
    }
}

/// A box that plays the demo, and afterwards one that plays Claude Code.
#[derive(Debug)]
struct DemoThenClaude {
    demo: FakeBox,
    claude: FakeRuntime,
}

impl DemoThenClaude {
    fn new(behaviour: Behaviour) -> Self {
        Self {
            demo: FakeBox::new(behaviour),
            claude: FakeRuntime::new(Script::default()),
        }
    }

    fn now(&self) -> &dyn SandboxRuntime {
        if self.demo.seen().destroyed {
            &self.claude
        } else {
            &self.demo
        }
    }

    fn demo_ran(&self) -> bool {
        self.demo.seen().spec.is_some()
    }
}

impl SandboxRuntime for DemoThenClaude {
    fn version(&self) -> Result<String, RuntimeError> {
        self.now().version()
    }
    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        self.now().start(spec)
    }
    fn login_state(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.now().login_state(id)
    }
    fn copy_in(
        &self,
        id: &BoxId,
        what: CopyIn<'_>,
        archive: &mut dyn io::Read,
    ) -> Result<(), RuntimeError> {
        self.now().copy_in(id, what, archive)
    }
    fn exec(
        &self,
        id: &BoxId,
        command: &AgentCommand,
        activity: &Activity,
    ) -> Result<ExecResult, RuntimeError> {
        self.now().exec(id, command, activity)
    }
    fn runtime_log(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.now().runtime_log(id)
    }
    fn secret_violations(&self, id: &BoxId) -> Result<Vec<SecretViolation>, RuntimeError> {
        self.now().secret_violations(id)
    }
    fn collect_patch(&self, id: &BoxId, limit: u64) -> Result<UntrustedPatch, RuntimeError> {
        self.now().collect_patch(id, limit)
    }
    fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError> {
        self.now().leftovers()
    }
    fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError> {
        self.now().box_home(id)
    }
    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError> {
        self.now().destroy(id)
    }
}

/// What a caller hands to setup on `machine`. Its environment has a key, and the credential store is
/// in the machine's directory if there is one. Nobody is there to be asked.
fn request_on<'a>(machine: &'a FakeMachine, runtime: &'a dyn SandboxRuntime) -> SetupRequest<'a> {
    let mut claude = claude_request(&machine.desk, "", [(API_KEY, DUMMY)]);
    claude.kvm = KvmProbe::at(machine.device());
    // As in the CLI: the demo boots the same image.
    claude.image.choice = ImageChoice::Pinned("microbox-base".to_owned());
    claude.image.pinned = PinnedImages::builtin().unwrap();
    claude.secrets.keyring = Keyring::with_program(machine.dir.path().join("bin/secret-tool"));
    SetupRequest {
        machine,
        runtime: Ok(runtime),
        cosign: Ok("cosign".into()),
        yes: false,
        claude,
    }
}

fn check(machine: &FakeMachine) -> SetupReport {
    check_machine(&request_on(machine, &FakeRuntime::new(Script::default())))
}

/// How `kind` is, and everything that is said about it.
fn about(report: &SetupReport, kind: FindingKind) -> (FindingState, String) {
    let finding = report.finding(kind).unwrap();
    let helps = finding.helps.as_deref().unwrap_or_default();
    (finding.state, format!("{}\n{helps}", finding.says))
}

/// Runs setup while `user` sits at the terminal. Returns its code and what the user read. A question
/// that `user` does not expect fails the test.
fn sit_at(request: &mut SetupRequest, user: impl FnOnce(&Pty) + Send) -> (ExitCode, String) {
    let pty = Pty::new();
    request.claude.secrets.terminal = Some(Terminal::at(&pty.device));
    let written = Written::default();
    let (over, is_over) = std::sync::mpsc::channel::<()>();
    let code = std::thread::scope(|scope| {
        let screen = written.plain();
        // `dyn` references in the request cannot go to another thread, so the user does.
        let pty = &pty;
        let user = scope.spawn(move || {
            user(pty);
            let waits =
                is_over.recv_timeout(Duration::from_secs(20)) == Err(RecvTimeoutError::Timeout);
            while waits && is_over.try_recv() == Err(TryRecvError::Empty) {
                pty.typed("\n");
                std::thread::sleep(Duration::from_millis(100));
            }
            assert!(!waits, "it asked something else: {}", pty.screen());
        });
        let code = setup(&*request, &screen);
        drop(over);
        user.join().unwrap();
        code
    });
    (code, written.text())
}

const DO_IT: &str = "Do it now? [y/N] ";
const DEMO: &str = "Run the demo now? [y/N] ";
const WHICH: &str = "Which one? [1/2, Enter for later] ";
const TASK: &str = "What shall Claude Code do? [Enter for nothing] ";
const START: &str = "Start it now? [y/N] ";

#[test]
fn a_machine_that_has_everything_shows_every_finding_and_no_step() {
    let machine = FakeMachine::ready();
    FakeSecretTool::new(machine.dir.path());
    let report = check(&machine);

    let kinds: Vec<_> = report.findings.iter().map(|f| f.kind.name()).collect();
    assert_eq!(
        kinds,
        [
            "system",
            "kvm",
            "runtime",
            "home_directory",
            "cosign",
            "git",
            "curl",
            "disk",
            "memory",
            "credential_store",
            "key"
        ]
    );
    for finding in &report.findings {
        assert_eq!(finding.state, FindingState::Ok, "{finding:?}");
    }
    assert!(report.steps.is_empty());
    assert_eq!(report.error(), None);
    assert_eq!(report.exit_code(), ExitCode::Success);
    let (_, system) = about(&report, FindingKind::System);
    assert!(system.contains("Ubuntu 24.04.2 LTS, x86_64, glibc 2.39, user dev"));
    let (_, cosign) = about(&report, FindingKind::Cosign);
    assert_eq!(cosign.trim(), "v3.0.4");
    assert!(machine.changes().is_empty());
}

#[test]
fn each_finding_says_how_it_is_and_what_helps() {
    use FindingKind::{Cosign, Curl, Disk, Git, Memory, System};
    use FindingState::{Missing, Notice, Ok, Unknown};
    let ready = FakeMachine::ready;
    let little = "MemTotal:  4194304 kB\nMemAvailable:  1048576 kB\n";
    for (machine, kind, state, says) in [
        (
            ready().program("uname -m", "aarch64\n"),
            System,
            Missing,
            "aarch64",
        ),
        (
            ready().without("uname"),
            System,
            Unknown,
            "processor unknown",
        ),
        (
            ready().program("getconf GNU_LIBC_VERSION", "glibc 2.35\n"),
            System,
            Notice,
            "2.39",
        ),
        // musl has no such variable.
        (ready().without("getconf"), System, Unknown, "glibc unknown"),
        (ready().without("id -un"), System, Ok, "user unknown"),
        (
            ready().file("/proc/sys/kernel/osrelease", WSL2),
            System,
            Ok,
            "LTS in WSL,",
        ),
        (
            ready().without("cosign"),
            Cosign,
            Missing,
            "docs/install.md",
        ),
        (
            ready().program("cosign version", "x\n"),
            Cosign,
            Ok,
            "version is unknown",
        ),
        (ready().without("git"), Git, Missing, "it is not installed"),
        (ready().without("curl"), Curl, Notice, "microbox update"),
        (
            ready().with(|now| now.free = Some(3 * GIB)),
            Disk,
            Notice,
            "3.0 GiB free",
        ),
        (
            ready().with(|now| now.free = None),
            Disk,
            Unknown,
            "cannot find out",
        ),
        (
            ready().file("/proc/meminfo", little),
            Memory,
            Notice,
            "1.0 GiB free of 4.0",
        ),
        (
            ready().file("/proc/meminfo", "MemTotal: x\n"),
            Memory,
            Unknown,
            "cannot find out",
        ),
        (
            ready()
                .file("/proc/meminfo", little)
                .file("/proc/sys/kernel/osrelease", WSL2),
            Memory,
            Notice,
            ".wslconfig",
        ),
        (
            ready().with(|now| now.broken.extend(["git --version".to_owned()])),
            Git,
            Missing,
            "it does not work",
        ),
    ] {
        let report = check(&machine);
        let (is, text) = about(&report, kind);
        assert_eq!(is, state, "{text}");
        assert!(text.contains(says), "{says}: {text}");
        assert_eq!(
            report.exit_code(),
            if state == Missing {
                ExitCode::PreflightFailed
            } else {
                ExitCode::Success
            }
        );
        assert!(report.to_human().contains(text.lines().next().unwrap()));
    }
}

#[test]
fn a_runtime_that_starts_no_box_is_a_finding() {
    use FindingKind::{Disk, HomeDirectory, Runtime};
    use FindingState::{Missing, Unknown};
    let machine = FakeMachine::ready();
    let long = "the home directory has too long a path";
    for (script, kind, says) in [
        (
            Script {
                version: Ok("0.8.5".into()),
                ..Script::default()
            },
            Runtime,
            "0.8.5",
        ),
        (
            Script {
                version: Err("no msb".into()),
                ..Script::default()
            },
            Runtime,
            "no msb",
        ),
        (
            Script {
                check_host: Err(long.into()),
                ..Script::default()
            },
            HomeDirectory,
            long,
        ),
    ] {
        let runtime = FakeRuntime::new(script);
        let report = check_machine(&request_on(&machine, &runtime));
        let (state, text) = about(&report, kind);
        assert_eq!(state, Missing);
        assert!(text.contains(says), "{text}");
        assert_eq!(report.exit_code(), ExitCode::PreflightFailed);
        assert!(runtime.calls().is_empty(), "looking starts no box");
    }

    let runtime = FakeRuntime::new(Script::default());
    let refused = SetupRequest {
        runtime: Err("others can write".to_owned()),
        cosign: Err("others can write".to_owned()),
        ..request_on(&machine, &runtime)
    };
    let report = check_machine(&refused);
    for (kind, state) in [
        (Runtime, Missing),
        (FindingKind::Cosign, Missing),
        (HomeDirectory, Unknown),
        (Disk, Unknown),
    ] {
        assert_eq!(about(&report, kind).0, state);
    }
    assert!(about(&report, Runtime).1.contains("others can write"));
}

#[test]
fn a_device_for_kvm_that_the_user_cannot_open_says_why() {
    use FindingState::{Missing, NewLogin};
    let closed = || FakeMachine::ready().of_group("kvm", "660");
    let stat = |now: &mut Now| now.programs.retain(|call, _| !call.starts_with("stat"));
    for (machine, state, says, has_step) in [
        (closed(), Missing, "you are not in it", true),
        (
            closed().program("id -G -- dev", "1000 993\n"),
            NewLogin,
            "Log in again",
            false,
        ),
        (
            FakeMachine::ready().of_group("root", "600"),
            Missing,
            "group root with the mode 600",
            false,
        ),
        // Another group can open more than KVM, and this one opens nothing.
        (
            FakeMachine::ready().of_group("disk", "660"),
            Missing,
            "group disk",
            false,
        ),
        (
            FakeMachine::ready().of_group("kvm", "600"),
            Missing,
            "the mode 600",
            false,
        ),
        // The group is not the reason.
        (
            closed().program("id -G", "1000 993\n"),
            Missing,
            "no weaker mode",
            false,
        ),
        (
            closed().program("id -u", "0\n"),
            Missing,
            "no weaker mode",
            false,
        ),
        (
            closed().with(stat),
            Missing,
            "unknown: cannot find out its group",
            false,
        ),
        (
            closed().without("id -G"),
            Missing,
            "unknown: cannot find out your groups",
            false,
        ),
        (
            closed().without("id -un"),
            Missing,
            "cannot find out your user name",
            false,
        ),
        (
            closed().without("id -G --"),
            Missing,
            "cannot find out the groups of your",
            false,
        ),
    ] {
        let report = check(&machine);
        let (is, text) = about(&report, FindingKind::Kvm);
        assert_eq!(is, state, "{text}");
        assert!(text.contains(says), "{says}: {text}");
        assert_eq!(report.exit_code(), ExitCode::PreflightFailed);
        assert_eq!(report.steps.len(), usize::from(has_step), "{text}");
    }
    let step = &check(&closed()).steps[0];
    assert_eq!(step.commands, [JOIN.split(' ').collect::<Vec<_>>()]);
    assert!(step.changes.contains("adds the user dev to the group kvm"));
    assert!(
        step.undo.contains("`sudo gpasswd --delete dev kvm"),
        "{}",
        step.undo
    );
    // The name of a user of a Windows domain, as a shell must get it.
    let domain = closed()
        .program("id -un", "CORP\\dev\n")
        .program("id -G -- CORP\\dev", "1000 27\n");
    let undo = &check(&domain).steps[0].undo;
    assert!(
        undo.contains(r"`sudo gpasswd --delete 'CORP\dev' kvm`"),
        "{undo}"
    );
}

#[test]
fn without_kvm_it_says_what_helps_here_and_that_there_is_no_weaker_mode() {
    let bare = || {
        FakeMachine::ready()
            .without_kvm()
            .file("/proc/cpuinfo", "flags : fpu sse2\n")
    };
    let guest = "flags : fpu hypervisor\n";
    let release = "/proc/sys/kernel/osrelease";
    let container = "/run/systemd/container";
    for (machine, helps) in [
        (
            FakeMachine::ready().without_kvm(),
            "sudo modprobe kvm_intel",
        ),
        (
            bare().file("/proc/cpuinfo", "flags : fpu svm\n"),
            "sudo modprobe kvm_amd",
        ),
        (bare(), "BIOS or UEFI"),
        (
            bare().file("/proc/cpuinfo", guest),
            "nested virtualization there",
        ),
        (bare().file("/.dockerenv", ""), "--device /dev/kvm"),
        (bare().file("/run/.containerenv", ""), "--device /dev/kvm"),
        (
            bare().file("/proc/cpuinfo", guest).file(release, WSL2),
            "nestedVirtualization=true",
        ),
        // systemd notes there what it runs in. WSL gives it the name `wsl`.
        (
            bare().file(release, WSL2).file(container, "wsl\n"),
            "nestedVirtualization=true",
        ),
        // Containers in WSL2.
        (
            bare().file(release, WSL2).file(container, "lxc\n"),
            "--device /dev/kvm",
        ),
        (
            bare()
                .file(release, WSL2)
                .file(container, "wsl\n")
                .file("/.dockerenv", ""),
            "--device /dev/kvm",
        ),
        (
            bare().file(release, "4.4.0-26100-Microsoft\n"),
            "wsl --set-version <name> 2",
        ),
        // It is on by default, so there has to be more to look at.
        (
            bare().file(release, WSL2),
            "If it was on already: `wsl --update`",
        ),
        (
            bare().with(|now| drop(now.files.remove("/proc/cpuinfo"))),
            "Why is unknown",
        ),
    ] {
        let report = check(&machine);
        let (state, text) = about(&report, FindingKind::Kvm);
        assert_eq!(state, FindingState::Missing);
        for part in [
            "there is no ",
            helps,
            "no weaker mode instead",
            "https://github.com/pmkDev/agent-microbox-platform",
            "lite mode",
            "isolate less than a box",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(report.steps.is_empty());
        assert_eq!(report.exit_code(), ExitCode::PreflightFailed);
    }
}

#[test]
fn the_store_and_the_key_are_found_without_unlocking_or_showing_anything() {
    use FindingKind::{CredentialStore, Key};
    use FindingState::{Notice, Ok, Unknown};
    for (vars, states, store, key) in [
        (vec![], &["stored"][..], Ok, (Ok, "in the credential store")),
        (
            vec![],
            &["stored", "locked"],
            Ok,
            (Ok, "in the credential store"),
        ),
        (vec![], &[], Ok, (Notice, "asks for one")),
        (vec![], &["no-bus"], Notice, (Unknown, "unknown")),
        (vec![(TOKEN, DUMMY)], &["no-bus"], Notice, (Ok, TOKEN)),
        (
            vec![(API_KEY, DUMMY)],
            &["stored"],
            Ok,
            (Ok, "in the environment"),
        ),
        (vec![(API_KEY, "")], &[], Ok, (Notice, "asks for one")),
    ] {
        let machine = FakeMachine::ready();
        let tool = FakeSecretTool::new(machine.dir.path());
        for state in states {
            match *state {
                "stored" => tool.put(API_KEY, DUMMY),
                state => tool.set(state),
            }
        }
        let runtime = FakeRuntime::new(Script::default());
        let mut request = request_on(&machine, &runtime);
        request.claude.secrets.env = HostEnv::from_vars(vars);

        let report = check_machine(&request);

        assert_eq!(about(&report, CredentialStore).0, store);
        let (is, text) = about(&report, Key);
        assert_eq!(is, key.0, "{text}");
        assert!(text.contains(key.1), "{text}");
        assert_eq!(report.exit_code(), ExitCode::Success);
        assert!(!report.to_human().contains(DUMMY));
        assert!(!report.to_json().contains(DUMMY));
        assert_eq!(
            tool.arguments(),
            format!("search service microbox name {API_KEY}\n")
        );
    }
    // No `secret-tool` at all.
    let report = check(&FakeMachine::ready());
    let (state, text) = about(&report, CredentialStore);
    assert_eq!(state, Notice);
    assert!(text.contains("`secret-tool` is not installed"), "{text}");
}

#[test]
fn the_json_has_every_finding_and_step() {
    let machine = FakeMachine::ready().of_group("kvm", "660").without("git");
    let json: serde_json::Value = serde_json::from_str(&check(&machine).to_json()).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["status"], "preflight_failed");
    assert_eq!(json["exit_code"], 3);
    assert_eq!(json["error"], "no box can start here yet: KVM, git");
    let findings = json["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 11);
    assert_eq!(findings[1]["finding"], "kvm");
    assert_eq!(findings[1]["result"], "missing");
    assert_eq!(findings[0]["helps"], serde_json::Value::Null);
    let steps = json["steps"].as_array().unwrap();
    assert_eq!(steps[0]["solves"], serde_json::json!(["kvm"]));
    assert_eq!(
        steps[0]["commands"],
        serde_json::json!(["sudo usermod -aG kvm dev"])
    );
    assert_eq!(steps[0]["by_hand"], false);
    assert_eq!(steps[1]["solves"], serde_json::json!(["git"]));
    assert_eq!(steps[1]["commands"].as_array().unwrap().len(), 2);
    assert!(
        steps[1]["undo"]
            .as_str()
            .unwrap()
            .contains("apt-get remove git")
    );

    let json = check(&FakeMachine::ready()).to_json();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["status"], "success");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(json["error"], serde_json::Value::Null);
    assert_eq!(json["steps"], serde_json::json!([]));
    assert!(machine.changes().is_empty());
}

#[test]
fn nothing_changes_before_a_yes() {
    for answer in ["\n", "n\n", "no\n", "maybe\n", "1\n", "\x04"] {
        let machine = FakeMachine::ready().of_group("kvm", "660").without("curl");
        let runtime = DemoThenClaude::new(Behaviour::default());
        let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
            pty.wait_for(DO_IT);
            assert!(machine.changes().is_empty());
            pty.typed(answer);
            pty.wait_until(DO_IT, 2);
            pty.typed(answer);
        });

        assert_eq!(code, ExitCode::PreflightFailed);
        assert!(
            machine.changes().is_empty(),
            "{answer:?}: {:?}",
            machine.changes()
        );
        // All findings stand there before the first question, and what each step would do.
        for part in [
            "KVM: ",
            "Key for Claude Code: ",
            "adds the user dev to the group kvm",
            "To undo it: `sudo gpasswd --delete dev kvm`",
            &format!("microbox: command: {JOIN}\n"),
            "it installs curl",
            "microbox: command: sudo apt-get install -y -o Dpkg::Use-Pty=0 curl\n",
            "not done, nothing was changed",
            "no box can start here yet: KVM.",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!runtime.demo_ran());
    }
}

#[test]
fn a_needed_new_login_is_said_and_the_next_start_goes_on() {
    let machine = FakeMachine::ready().of_group("kvm", "660");
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DO_IT, "y\n");
    });
    assert_eq!(code, ExitCode::PreflightFailed);
    assert_eq!(machine.changes(), [JOIN]);
    assert!(
        text.contains("YOU HAVE TO LOG IN AGAIN before a box can start"),
        "{text}"
    );
    assert!(
        text.contains("NEW LOGIN  KVM: you are in the group kvm"),
        "{text}"
    );
    assert!(text.contains("Then type `microbox setup` again"), "{text}");
    assert!(!runtime.demo_ran());

    // Too early: it says so again, asks nothing and changes nothing.
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |_| {});
    assert_eq!(code, ExitCode::PreflightFailed);
    assert!(text.contains("YOU HAVE TO LOG IN AGAIN"), "{text}");

    machine.log_in_again();
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DEMO, "y\n");
        pty.answer(TASK, "\n");
    });
    assert_eq!(code, ExitCode::Success, "{text}");
    assert_eq!(machine.changes(), [JOIN], "a second run changes nothing");
    assert!(text.contains("this machine is ready"), "{text}");
    assert!(
        text.contains("The box stopped all three attempts"),
        "{text}"
    );
}

#[test]
fn what_is_missing_is_installed_after_one_yes_and_looked_at_again() {
    let machine = FakeMachine::ready().without("git").without("curl");
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DO_IT, "yes\n");
        pty.answer(DEMO, "\n");
        pty.answer(TASK, "\n");
    });
    assert_eq!(code, ExitCode::Success, "{text}");
    let changes = ["sudo apt-get update", INSTALL];
    assert_eq!(machine.changes(), changes);
    assert!(text.contains("microbox: ok         git: git 9"), "{text}");
    assert!(text.contains("microbox: ok         curl: curl 9"), "{text}");
    assert!(!runtime.demo_ran(), "a no to the demo");

    let (code, _) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DEMO, "\n");
        pty.answer(TASK, "\n");
        assert!(!pty.screen().contains(DO_IT));
    });
    assert_eq!(code, ExitCode::Success);
    assert_eq!(machine.changes(), changes, "a second run changes nothing");
}

#[test]
fn a_step_that_fails_stops_there_and_its_finding_stays() {
    let machine = FakeMachine::ready()
        .without("git")
        .with(|now| now.refuses = Some("apt-get update".to_owned()));
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DO_IT, "y\n");
    });
    assert_eq!(code, ExitCode::PreflightFailed);
    assert_eq!(machine.changes(), ["sudo apt-get update"]);
    assert!(text.contains("What went wrong is above"), "{text}");
    assert!(text.contains("microbox: MISSING    git: "), "{text}");
}

#[test]
fn yes_says_yes_to_every_step_and_asks_nothing() {
    // With a terminal, `sudo` may ask for a password on it.
    for (at_terminal, sudo) in [(true, "sudo"), (false, "sudo -n")] {
        let machine = FakeMachine::ready().without("git").without("curl");
        let runtime = DemoThenClaude::new(Behaviour::default());
        let mut request = request_on(&machine, &runtime);
        request.yes = true;
        request.claude.secrets.env = HostEnv::default();
        let (code, text) = if at_terminal {
            sit_at(&mut request, |_| {})
        } else {
            let written = Written::default();
            (setup(&request, &written.plain()), written.text())
        };
        assert_eq!(code, ExitCode::Success, "{text}");
        assert_eq!(
            machine.changes(),
            [
                format!("{sudo} apt-get update"),
                format!("{sudo} apt-get install -y -o Dpkg::Use-Pty=0 git curl")
            ]
        );
        assert!(text.contains("it installs git and curl"), "{text}");
        assert!(runtime.demo_ran());
        assert!(
            text.contains("The box stopped all three attempts"),
            "{text}"
        );
        // Neither a key nor a task is made up.
        assert!(text.contains("a key is never chosen for you"), "{text}");
        assert!(!runtime.claude.started());
        assert!(
            text.contains("microbox claude \"Fix the failing test\""),
            "{text}"
        );
    }
}

#[test]
fn without_anybody_to_ask_it_ends_and_names_the_options() {
    let machine = FakeMachine::ready().without("git");
    let runtime = DemoThenClaude::new(Behaviour::default());
    let written = Written::default();
    let code = setup(&request_on(&machine, &runtime), &written.plain());
    assert_eq!(code, ExitCode::Usage);
    let text = written.text();
    assert!(text.contains("`microbox setup --yes`"), "{text}");
    assert!(text.contains("--check"), "{text}");
    assert!(machine.changes().is_empty());
    assert!(!runtime.demo_ran());
}

#[test]
fn when_something_is_missing_that_setup_cannot_bring_it_changes_nothing() {
    let not_debian = || FakeMachine::ready().file("/etc/os-release", FEDORA);
    for (machine, says) in [
        (
            FakeMachine::ready().without_kvm().without("git"),
            "KVM, git",
        ),
        (
            FakeMachine::ready().without("cosign").without("curl"),
            "cosign",
        ),
        (
            not_debian().without("git"),
            "with the package manager of your system",
        ),
        (
            not_debian().file("/etc/os-release", "").without("git"),
            "Install git",
        ),
    ] {
        for yes in [false, true] {
            let runtime = DemoThenClaude::new(Behaviour::default());
            let mut request = request_on(&machine, &runtime);
            request.yes = yes;
            let (code, text) = sit_at(&mut request, |_| {});
            assert_eq!(code, ExitCode::PreflightFailed);
            assert!(text.contains(says), "{text}");
            assert!(text.contains("so it changed nothing"), "{text}");
            assert!(machine.changes().is_empty());
            assert!(!runtime.demo_ran());
        }
    }
    // A derivative of Debian is one, too.
    let mint = FakeMachine::ready().file(
        "/etc/os-release",
        "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n",
    );
    assert_eq!(check(&mint.without("git")).steps.len(), 1);
}

#[test]
fn root_needs_no_sudo_and_without_sudo_the_user_runs_the_command() {
    let machine = FakeMachine::ready().without("git").program("id -u", "0\n");
    let step = &check(&machine).steps[0];
    assert_eq!(
        step.commands[1].join(" "),
        "apt-get install -y -o Dpkg::Use-Pty=0 git"
    );
    assert!(!step.by_hand);

    let machine = FakeMachine::ready().without("git").without("sudo");
    let runtime = DemoThenClaude::new(Behaviour::default());
    for yes in [false, true] {
        let mut request = request_on(&machine, &runtime);
        request.yes = yes;
        let (code, text) = sit_at(&mut request, |_| {});
        assert_eq!(code, ExitCode::PreflightFailed);
        assert!(
            text.contains("command: apt-get install -y -o Dpkg::Use-Pty=0 git\n"),
            "{text}"
        );
        assert!(text.contains("run it as root yourself"), "{text}");
        assert!(machine.changes().is_empty());
    }
}

/// What it writes into the user's home directory would belong to root.
#[test]
fn started_with_sudo_it_says_to_start_it_as_the_user_and_changes_nothing() {
    let start = |uid: &str, sudo_uid: Option<&str>, yes| {
        let runtime = DemoThenClaude::new(Behaviour::default());
        let machine = FakeMachine::ready()
            .without("git")
            .program("id -u", &format!("{uid}\n"));
        let mut request = request_on(&machine, &runtime);
        request.yes = yes;
        request.claude.secrets.env = HostEnv::from_vars(sudo_uid.map(|uid| ("SUDO_UID", uid)));
        let (code, text) = sit_at(&mut request, |_| {});
        (code, text, machine.changes(), runtime.demo_ran())
    };
    for yes in [false, true] {
        let (code, text, changes, demo_ran) = start("0", Some("1000"), yes);
        assert_eq!(code, ExitCode::Usage);
        assert!(text.contains("`microbox setup` without `sudo`"), "{text}");
        assert!(text.contains("Nothing was changed"), "{text}");
        // `SUDO_UID` stays set in the shell of `sudo -i`.
        assert!(text.contains("leave it with `exit` first"), "{text}");
        assert!(changes.is_empty());
        assert!(!demo_ran);
    }
    for (uid, sudo_uid) in [
        // Root's own login, also with a `sudo` that it did not need.
        ("0", None),
        ("0", Some("0")),
        // `sudo -u dev`, by root or by another user.
        ("1000", Some("0")),
        ("1000", Some("1001")),
    ] {
        let (code, text, changes, demo_ran) = start(uid, sudo_uid, true);
        assert_eq!(code, ExitCode::Success, "{text}");
        assert!(!changes.is_empty());
        assert!(demo_ran);
    }
}

/// A request without a key in its environment.
fn keyless<'a>(machine: &'a FakeMachine, runtime: &'a dyn SandboxRuntime) -> SetupRequest<'a> {
    let mut request = request_on(machine, runtime);
    request.claude.secrets.env = HostEnv::from_vars([("DISPLAY", ":0")]);
    request
}

/// Says no to the demo and to a first run.
fn no_more(pty: &Pty) {
    pty.answer(DEMO, "\n");
    pty.answer(TASK, "\n");
}

#[test]
fn an_api_key_is_stored_and_the_next_start_does_not_ask_for_it() {
    let machine = FakeMachine::ready();
    let tool = FakeSecretTool::new(machine.dir.path());
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut keyless(&machine, &runtime), |pty| {
        pty.answer(WHICH, "1\n");
        pty.wait_for("(not shown while you type)");
        assert_eq!(tool.stored(API_KEY), None);
        pty.typed(&format!("{DUMMY}\n"));
        no_more(pty);
        assert!(!pty.screen().contains(DUMMY));
    });
    assert_eq!(code, ExitCode::Success, "{text}");
    assert_eq!(tool.stored(API_KEY).as_deref(), Some(DUMMY));
    assert!(
        text.contains("To undo it: `microbox key remove ANTHROPIC_API_KEY`"),
        "{text}"
    );
    assert!(text.contains("is in the credential store"), "{text}");
    assert!(!text.contains(DUMMY));
    assert!(!tool.arguments().contains(DUMMY));

    let (code, _) = sit_at(&mut keyless(&machine, &runtime), |pty| {
        no_more(pty);
        assert!(!pty.screen().contains(WHICH));
    });
    assert_eq!(code, ExitCode::Success);
}

#[test]
fn for_a_subscription_it_stores_nothing_and_says_how_a_run_gets_the_token() {
    let machine = FakeMachine::ready();
    let tool = FakeSecretTool::new(machine.dir.path());
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut keyless(&machine, &runtime), |pty| {
        pty.answer(WHICH, "2\n");
        no_more(pty);
        assert!(!pty.screen().contains("not shown while you type"));
    });
    assert_eq!(code, ExitCode::Success);
    for part in [
        "`claude setup-token`",
        "asks for it in each run",
        TOKEN,
        "Never write it into a command",
        "your own",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!tool.arguments().contains("store "), "{}", tool.arguments());

    // The token of a subscription, typed where an API key belongs, is refused.
    let token = format!("sk-ant-{}-{DUMMY}", "oat01");
    let (code, text) = sit_at(&mut keyless(&machine, &runtime), |pty| {
        pty.answer(WHICH, "1\n");
        pty.answer("(not shown while you type)", &format!("{token}\n"));
        no_more(pty);
    });
    assert_eq!(code, ExitCode::Success);
    assert!(text.contains("nothing stored"), "{text}");
    assert!(!text.contains(&token));
    assert!(!tool.arguments().contains("store "), "{}", tool.arguments());
}

#[test]
fn without_a_credential_store_nobody_types_a_key_for_nothing() {
    let runtime = DemoThenClaude::new(Behaviour::default());
    // The program is there but no store, and no program where its package would not help.
    let no_bus = FakeMachine::ready();
    FakeSecretTool::new(no_bus.dir.path()).set("no-bus");
    let wsl = FakeMachine::ready().file("/proc/sys/kernel/osrelease", WSL2);
    for machine in [no_bus, wsl] {
        let (code, text) = sit_at(&mut keyless(&machine, &runtime), |pty| {
            pty.answer(WHICH, "1\n");
            no_more(pty);
            assert!(!pty.screen().contains("not shown while you type"));
        });
        assert_eq!(code, ExitCode::Success);
        assert!(text.contains("no credential store to keep it in"), "{text}");
        assert!(text.contains("nothing can be stored here"), "{text}");
        assert!(text.contains("asks for the key in each run"), "{text}");
        assert!(machine.changes().is_empty());
    }
}

#[test]
fn on_a_desktop_it_offers_the_program_for_the_credential_store() {
    let machine = FakeMachine::ready();
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut keyless(&machine, &runtime), |pty| {
        pty.answer(WHICH, "1\n");
        pty.wait_for(DO_IT);
        assert!(machine.changes().is_empty());
        pty.typed("y\n");
        pty.answer("(not shown while you type)", &format!("{DUMMY}\n"));
        no_more(pty);
    });
    assert_eq!(code, ExitCode::Success);
    assert_eq!(
        machine.changes(),
        [
            "sudo apt-get update",
            "sudo apt-get install -y -o Dpkg::Use-Pty=0 libsecret-tools"
        ]
    );
    let stored = std::fs::read_to_string(machine.dir.path().join("store").join(API_KEY));
    assert_eq!(stored.unwrap(), DUMMY);
    assert!(
        text.contains("sudo apt-get remove libsecret-tools"),
        "{text}"
    );
}

#[test]
fn ctrl_c_at_the_key_ends_setup() {
    let machine = FakeMachine::ready();
    let tool = FakeSecretTool::new(machine.dir.path());
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (code, text) = sit_at(&mut keyless(&machine, &runtime), |pty| {
        pty.answer(WHICH, "1\n");
        pty.answer("(not shown while you type)", "dummy\x03");
    });
    assert_eq!(code, ExitCode::InternalError);
    assert!(text.ends_with("microbox: interrupted\n"), "{text}");
    assert_eq!(tool.stored(API_KEY), None);
}

#[test]
fn a_demo_that_fails_ends_setup_with_its_code() {
    let machine = FakeMachine::ready();
    let runtime = DemoThenClaude::new(Behaviour {
        forbidden: Net::Succeeds,
        ..Behaviour::default()
    });
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DEMO, "y\n");
    });
    assert_eq!(code, ExitCode::DemoFailed);
    assert!(text.contains("NOT STOPPED"), "{text}");
    assert!(!text.contains("your first run"), "{text}");
}

#[test]
fn the_first_run_has_the_task_that_the_user_typed() {
    let machine = FakeMachine::ready();
    let runtime = DemoThenClaude::new(Behaviour::default());
    let task = "Fix the \"failing\" test; $(id)";
    let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DEMO, "y\n");
        pty.answer(TASK, &format!("{task}\n"));
        pty.wait_for(START);
        assert!(!runtime.claude.started());
        pty.typed("y\n");
    });
    assert_eq!(code, ExitCode::Success, "{text}");
    for part in ["uses your key", "can cost money", &format!("  | {task}\n")] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let calls = runtime.claude.calls();
    let command = calls.iter().find_map(|call| match call {
        Call::Exec(command) => Some(command),
        _ => None,
    });
    assert_eq!(command.unwrap().argv(), ["test-agent", "--print", task]);
    assert!(machine.changes().is_empty());
}

/// The questions before take a `y`, `n`, `1` or `2`, a press of Enter and a key.
#[test]
fn an_answer_to_an_earlier_question_is_no_task() {
    for answer in [
        "1", "2", "", "n", "No", "y", "yes", "3", "q", "ja", " 1 ", "Refactor", DUMMY,
    ] {
        let machine = FakeMachine::ready();
        let runtime = DemoThenClaude::new(Behaviour::default());
        let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
            pty.answer(DEMO, "y\n");
            pty.answer(TASK, &format!("{answer}\n"));
        });
        assert_eq!(code, ExitCode::Success);
        assert!(!runtime.claude.started(), "{answer:?}");
        assert!(
            text.contains("microbox claude \"Fix the failing test\""),
            "{text}"
        );
        assert_eq!(
            text.contains("one word is no task"),
            !answer.is_empty(),
            "{text}"
        );
        assert!(!text.contains(DUMMY), "{text}");
    }
}

#[test]
fn a_task_without_spaces_can_be_in_a_language_that_has_none() {
    let machine = FakeMachine::ready();
    let runtime = DemoThenClaude::new(Behaviour::default());
    let (_, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
        pty.answer(DEMO, "y\n");
        pty.answer(TASK, "修复失败的测试\n");
        pty.answer(START, "y\n");
    });
    assert!(runtime.claude.started(), "{text}");
}

#[test]
fn a_first_run_starts_only_after_a_yes_to_the_task_that_is_shown() {
    for answer in ["\n", "n\n", "fix it\n"] {
        let machine = FakeMachine::ready();
        let runtime = DemoThenClaude::new(Behaviour::default());
        let (code, text) = sit_at(&mut request_on(&machine, &runtime), |pty| {
            pty.answer(DEMO, "y\n");
            pty.answer(TASK, "Fix teh test\n");
            pty.answer(START, answer);
        });
        assert_eq!(code, ExitCode::Success);
        assert!(!runtime.claude.started(), "{answer:?}");
        assert!(text.contains("  | Fix teh test\n"), "{text}");
        assert!(text.contains("not started"), "{text}");
    }
}

#[test]
fn outside_of_a_project_the_first_run_is_a_command_to_type() {
    let machine = FakeMachine::ready();
    let runtime = DemoThenClaude::new(Behaviour::default());
    let mut request = request_on(&machine, &runtime);
    request.claude.repo = machine.dir.path().to_path_buf();
    let (code, text) = sit_at(&mut request, |pty| {
        pty.answer(DEMO, "\n");
    });
    assert_eq!(code, ExitCode::Success);
    assert!(
        text.contains("microbox claude \"Fix the failing test\""),
        "{text}"
    );
    assert!(!text.contains("no commit"), "{text}");
    assert!(!runtime.claude.started());
}

#[test]
fn in_a_repository_without_a_commit_it_says_why_it_asks_for_no_task() {
    let machine = FakeMachine::ready();
    let runtime = DemoThenClaude::new(Behaviour::default());
    let empty = machine.dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    let mut request = request_on(&machine, &runtime);
    request.claude.repo = empty;
    let (code, text) = sit_at(&mut request, |pty| {
        pty.answer(DEMO, "\n");
    });
    assert_eq!(code, ExitCode::Success);
    assert!(text.contains("this repository has no commit yet"), "{text}");
    assert!(
        text.contains("microbox claude \"Fix the failing test\""),
        "{text}"
    );
    assert!(!runtime.claude.started());
}

#[test]
fn this_machine_reads_runs_and_quotes() {
    let dir = TempDir::new("this-machine");
    let file = dir.path().join("file");
    std::fs::write(&file, "text").unwrap();
    let machine = ThisMachine;
    assert_eq!(machine.read(file.to_str().unwrap()).unwrap(), "text");
    assert_eq!(machine.output("echo".as_ref(), &["a b"]).unwrap(), "a b\n");
    let missing = machine
        .output("no-such-program-0".as_ref(), &[])
        .unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    let failed = machine.output("sh".as_ref(), &["-c", "echo why >&2; exit 3"]);
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("exit status: 3: why")
    );
    let deep = dir.path().join("not/yet/there");
    assert!(machine.free_space(&deep).unwrap() > 0);
    assert!(!deep.exists());

    let written = Written::default();
    let argv = |script: &str| ["sh", "-c", script].map(str::to_owned);
    let screen = written.plain();
    machine
        .change(&argv("echo 'microbox: ok'; echo two >&2"), &screen)
        .unwrap();
    assert_eq!(written.text(), "  | microbox: ok\n  | two\n");
    let error = machine.change(&argv("exit 1"), &screen).unwrap_err();
    assert!(error.contains("`sh` failed"), "{error}");
    let error = machine.change(&["no-such-program-0".to_owned()], &screen);
    assert!(
        error
            .unwrap_err()
            .contains("cannot run `no-such-program-0`")
    );
}
