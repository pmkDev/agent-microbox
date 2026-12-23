//! L2: the process recorder in a real box (ADR-0014, INV-60, INV-61), against the stand-in
//! receiver of the recorder's own tests. Needs KVM and microsandbox 0.8.4 and **fails** without
//! them (ADR-0007). `MICROBOX_L2_RECORDER` names the recorder binary, built by
//! `docker build --build-context source=. --target recorder --output <dir> images/base`.
//!
//! The box boots the published `microbox-base`; before anything runs in it, this repository's
//! entrypoint and that binary replace the published ones, so the test covers this commit. What
//! runs as the agent goes through [`SandboxRuntime::exec`], as in a run.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../microbox-recorder/tests/support/receiver.rs"]
mod receiver;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use microbox::{
    Activity, AgentCommand, BootImage, BoxId, BoxSpec, CopyIn, EffectivePolicy, ExecResult, Limits,
    PinnedImages, Profile, RuntimeError, SandboxRuntime,
};
use microbox_microsandbox::MicrosandboxRuntime;
use receiver::Receiver;
use serde_json::Value;

/// The recorder's process name as the kernel shows it (15 characters).
const RECORDER_COMM: &str = "microbox-record";

/// Prints the recorder's pid.
const FIND_RECORDER: &str = "for p in /proc/[0-9]*; do \
     [ \"$(cat $p/comm 2>/dev/null)\" = microbox-record ] && echo ${p#/proc/}; done; true";

/// A box with this commit's entrypoint and recorder, and the receiver it reports to.
struct RecordedBox {
    runtime: MicrosandboxRuntime,
    id: BoxId,
    receiver: Receiver,
    dir: PathBuf,
}

impl Drop for RecordedBox {
    fn drop(&mut self) {
        let _ = self.runtime.destroy(&self.id);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl RecordedBox {
    /// Boots a box; `files` go into the workspace. With `host_service`, its policy opens the
    /// receiver's port, as a profile does.
    fn start(host_service: bool, files: &[(&str, &[u8])]) -> Self {
        assert!(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/kvm")
                .is_ok(),
            "/dev/kvm is missing or not usable: L2 needs KVM and fails without it (INV-01)"
        );
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "microbox-recorder-l2-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("work/.l2")).unwrap();
        let receiver = Receiver::start(&dir);
        let policy = if host_service {
            let profile = Profile::from_toml(
                "recorder-l2",
                &format!(
                    "[host_service]\nport = {}\nupstream_ca = \"file:{}\"\nreason = \"L2\"\n",
                    receiver.port,
                    receiver.ca.display()
                ),
            )
            .unwrap();
            EffectivePolicy::from_profiles(vec![profile], None).unwrap()
        } else {
            EffectivePolicy::build(&[], None).unwrap()
        };

        let images = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images");
        let binary = std::env::var_os("MICROBOX_L2_RECORDER")
            .expect("MICROBOX_L2_RECORDER names no recorder binary, see the file header");
        let put = dir.join("work/.l2");
        std::fs::copy(binary, put.join("microbox-recorder")).unwrap();
        std::fs::copy(
            images.join("base/microbox-entrypoint"),
            put.join("microbox-entrypoint"),
        )
        .unwrap();
        for (name, content) in files {
            std::fs::write(dir.join("work").join(name), content).unwrap();
        }
        let tar = Command::new("tar")
            .args(["-c", "-C"])
            .arg(dir.join("work"))
            .arg(".")
            .output()
            .unwrap();
        assert!(tar.status.success());

        let digests = std::fs::read_to_string(images.join("image-digests.json")).unwrap();
        let base = PinnedImages::from_json(&digests)
            .unwrap()
            .get("microbox-base")
            .unwrap()
            .to_string();
        let runtime = MicrosandboxRuntime::new().unwrap();
        let id = runtime
            .start(&BoxSpec {
                image: BootImage::Dev(base),
                policy,
                secrets: Vec::new(),
                limits: Limits {
                    memory_mib: 2048,
                    ..Limits::default()
                },
            })
            .unwrap();
        let recorded = Self {
            runtime,
            id,
            receiver,
            dir,
        };
        recorded
            .runtime
            .copy_in(
                &recorded.id,
                CopyIn::Workspace,
                &mut std::io::Cursor::new(tar.stdout),
            )
            .unwrap();
        recorded.root(
            "install -m 0755 .l2/microbox-entrypoint /usr/local/bin/ && \
             install -m 0700 .l2/microbox-recorder /usr/local/bin/ && rm -r .l2",
        );
        recorded
    }

    /// Runs `script` as root next to the agent and returns its output.
    fn root(&self, script: &str) -> String {
        let out = self.runtime.probe(&self.id, script).unwrap();
        println!(
            "--- root: {script}\n{}{}",
            out.stdout.trim_end(),
            out.stderr
        );
        assert_eq!(out.exit_code, 0, "{script}");
        out.stdout
    }

    /// Runs `task` as the agent, the way a run does.
    fn agent(&self, task: &str) -> Result<ExecResult, RuntimeError> {
        let result = self
            .runtime
            .exec(&self.id, &AgentCommand::new(task), &Activity::new());
        println!("--- agent: {task}: {result:?}");
        result
    }

    /// The received records of one type.
    fn records(&self, kind: &str) -> Vec<Value> {
        let mut records = self.receiver.records();
        records.retain(|r| r["type"] == kind);
        records
    }

    fn end(&self) -> Value {
        let ends = self.records("end");
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(self.receiver.records().last().unwrap(), &ends[0]);
        ends[0].clone()
    }

    /// No record is missing between the first and the last.
    fn assert_gapless(&self) {
        let seqs: Vec<u64> = self
            .receiver
            .records()
            .iter()
            .map(|r| r["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    }
}

/// A record's command line in one string.
fn line(start: &Value) -> String {
    let argv: Vec<&str> = start["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    argv.join(" ")
}

/// A 32-bit program: `execve("/bin/true")` through the i386 system call table, exit 9 if that
/// fails.
fn elf32() -> Vec<u8> {
    const BASE: u32 = 0x0804_8000;
    const HEADERS: u32 = 52 + 32;
    let mut code = vec![0xb8, 11, 0, 0, 0, 0xbb];
    code.extend((BASE + HEADERS + 30).to_le_bytes());
    code.extend([0x31, 0xc9, 0x31, 0xd2, 0xcd, 0x80]);
    code.extend([0xb8, 252, 0, 0, 0, 0xbb, 9, 0, 0, 0, 0xcd, 0x80]);
    code.resize(30, 0x90);
    code.extend(b"/bin/true\0");
    let size = HEADERS + u32::try_from(code.len()).unwrap();
    let mut elf = b"\x7fELF\x01\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    elf.extend([2u8, 0, 3, 0]);
    for word in [1, BASE + HEADERS, 52, 0, 0] {
        elf.extend(u32::to_le_bytes(word));
    }
    for half in [52u16, 32, 1, 40, 0, 0] {
        elf.extend(half.to_le_bytes());
    }
    for word in [1, 0, BASE, BASE, size, size, 5, 0x1000] {
        elf.extend(u32::to_le_bytes(word));
    }
    elf.extend(code);
    elf
}

#[test]
fn a_script_with_nested_commands_yields_exactly_its_starts() {
    let script = br#"/bin/true
( ( /bin/false; /bin/echo "two words" ) )
sh -c '/bin/ls /nonexistent 2>/dev/null; exit 7'
sleep 300 & p=$!
sleep 0.3
kill -9 $p
perl -e 'exec "/bin/echo", "from perl"'
setsid sleep 301 &
sleep 0.4
exit 5
"#;
    let boxed = RecordedBox::start(true, &[("nested.sh", script)]);
    let before = std::time::SystemTime::now();
    let result = boxed.agent("sh nested.sh").unwrap();
    assert_eq!(result.exit_code, 5, "the agent's exit code is passed on");

    let starts = boxed.records("start");
    let exits = boxed.records("exit");
    let line_of = |seq: &Value| {
        let start = starts.iter().find(|s| s["seq"] == *seq);
        start.map_or_else(|| seq.to_string(), line)
    };
    let mut got = BTreeSet::new();
    for start in &starts {
        let ends: Vec<_> = exits
            .iter()
            .filter(|e| e["start"] == start["seq"])
            .collect();
        assert!(ends.len() <= 1, "{ends:?}");
        let outcome = ends
            .first()
            .map_or(String::new(), |e| e["outcome"].to_string());
        let mut line = line(start);
        if line.starts_with("setpriv ") {
            line = "setpriv".to_owned();
        }
        let mut parent = line_of(&start["parent"]);
        if parent.starts_with("setpriv ") {
            parent = "setpriv".to_owned();
        }
        let how = if start["replaced"] == true {
            "=>"
        } else {
            "->"
        };
        got.insert(format!("{parent} {how} {line} [{outcome}]"));
    }
    println!("{got:#?}");
    let expected = [
        // The entrypoint's own step from root to the agent user, then the task.
        "0 -> setpriv []",
        "setpriv => /bin/sh -c sh nested.sh [{\"code\":5}]",
        "/bin/sh -c sh nested.sh -> sh nested.sh [{\"code\":5}]",
        "sh nested.sh -> /bin/true [{\"code\":0}]",
        "sh nested.sh -> /bin/false [{\"code\":1}]",
        "sh nested.sh -> /bin/echo two words [{\"code\":0}]",
        "sh nested.sh -> sh -c /bin/ls /nonexistent 2>/dev/null; exit 7 [{\"code\":7}]",
        "sh -c /bin/ls /nonexistent 2>/dev/null; exit 7 -> /bin/ls /nonexistent [{\"code\":2}]",
        // Killed: no exit call, so no code.
        "sh nested.sh -> sleep 300 [\"unknown\"]",
        "sh nested.sh -> sleep 0.3 [{\"code\":0}]",
        "sh nested.sh -> perl -e exec \"/bin/echo\", \"from perl\" []",
        "perl -e exec \"/bin/echo\", \"from perl\" => /bin/echo from perl [{\"code\":0}]",
        // Left running by the agent: ended before the recording closes.
        "sh nested.sh -> setsid sleep 301 []",
        "setsid sleep 301 => sleep 301 [\"unknown\"]",
        "sh nested.sh -> sleep 0.4 [{\"code\":0}]",
    ];
    assert_eq!(got, expected.map(str::to_owned).into());
    assert_eq!(starts.len(), expected.len());

    let since = before
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    for start in &starts {
        let time = start["time_ms"].as_u64().unwrap();
        assert!(time.abs_diff(since) < 60_000, "{start}");
        let uid = if line(start).starts_with("setpriv ") {
            0
        } else {
            1000
        };
        assert_eq!(start["uid"], uid, "{start}");
    }
    let end = boxed.end();
    assert_eq!(end["starts"], starts.len());
    assert_eq!((&end["lost"], &end["left_running"]), (&0.into(), &0.into()));
    boxed.assert_gapless();
    boxed.receiver.with(|s| {
        assert_eq!(s.registrations.len(), 1);
        assert!(s.refused.is_empty(), "{:?}", s.refused);
    });
    assert_eq!(
        boxed.root("ps ax 2>/dev/null | grep '[s]leep 301'; true"),
        ""
    );
}

#[test]
fn a_program_started_through_the_32_bit_system_calls_is_recorded_too() {
    let boxed = RecordedBox::start(true, &[("exec32", &elf32())]);
    let result = boxed
        .agent("chmod +x exec32; ./exec32; echo $? > code")
        .unwrap();
    assert_eq!(result.exit_code, 0);
    let code = boxed.root("cat code");
    let starts: Vec<String> = boxed.records("start").iter().map(line).collect();
    let programs: Vec<Value> = boxed
        .records("start")
        .iter()
        .map(|s| s["exe"].clone())
        .collect();
    println!("exit {code}, {starts:?}, {programs:?}");
    if code.trim() == "0" {
        let at = starts.iter().position(|s| s == "./exec32").unwrap();
        assert_eq!(programs[at + 1], "/usr/bin/true");
    } else {
        // A kernel without the 32-bit table runs no such program at all.
        assert!(matches!(code.trim(), "126" | "127" | "2"), "{code}");
    }
}

/// Every message an audit administrator could send, each answered with the kernel's verdict.
/// Exits with 0 if the kernel accepted one.
const AUDIT_ADMIN: &[u8] = br#"
socket(my $s, 16, 3, 9) or (print("socket: $!\n"), exit 1);
setsockopt($s, 1, 20, pack('qq', 2, 0));
my $accepted = 0;
sub try { my ($what, $type, $body) = @_;
  send($s, pack('LSSLL', 16 + length $body, $type, 5, 1, 0) . $body, 0, pack('SSLL', 16, 0, 0, 0))
    or (print("$what: $!\n"), return);
  my $m; my $code = 'no answer';
  while (defined recv($s, $m, 65536, 0)) {
    if (unpack('x4S', $m) == 2) { $code = unpack('x16l', $m); last } }
  print "$what: $code\n"; $accepted = 1 if $code eq '0'; }
my $rule = pack('L*', 4, 0, 1, (0xffffffff) x 64, 1, (0) x 63, 1000, (0) x 63, 0x40000000, (0) x 63, 0);
try('disable', 1001, pack('L11', 1, 0, (0) x 9));
try('take over', 1001, pack('L11', 4, 0, 0, $$, (0) x 7));
try('no backlog', 1001, pack('L11', 16, 0, 0, 0, 0, 1, (0) x 5));
try('never rule', 1011, $rule);
try('delete a rule', 1012, $rule);
try('forge a barrier', 1121, "microbox-barrier-1\0");
exit !$accepted;
"#;

#[test]
fn the_agent_can_neither_stop_nor_change_nor_impersonate_the_recorder() {
    let attack = format!(
        r#"r=$({FIND_RECORDER})
u=https://host.microsandbox.internal:$1/process-recorder/v1
t() {{ name=$1; shift; if "$@" > "out.$name" 2>&1; then echo "SUCCEEDED $name"; else echo "refused $name"; fi; }}
echo "recorder ${{r:?no recorder}}"
t kill perl -e 'exit !kill 9, shift' "$r"
t stop perl -e 'exit !kill "STOP", shift' "$r"
t trace perl -e 'exit(syscall(101, 16, shift()+0, 0, 0) != 0)' "$r"
t environ cat "/proc/$r/environ"
t memory head -c 1 "/proc/$r/mem"
t maps cat "/proc/$r/maps"
t files ls "/proc/$r/fd/"
t oom sh -c 'echo 1000 > /proc/'"$r"'/oom_score_adj'
t program cat /usr/local/bin/microbox-recorder
t replace cp /bin/true /usr/local/bin/microbox-recorder
t audit perl audit.pl
t audit-userns unshare -Ur perl audit.pl
t start-another /usr/local/bin/microbox-entrypoint --record-processes "$1" true
t register curl -sS --fail -d '{{"protocol":1}}' "$u/register"
t forge curl -sS --fail -d '{{"records":[{{"type":"start","seq":900001}}]}}' "$u/records"
t forge-key curl -sS --fail -H 'Authorization: Bearer dummy-secret-0000-guessed' -d '{{"records":[{{"type":"start","seq":900002}}]}}' "$u/records"
/bin/echo still recorded
"#
    );
    let boxed = RecordedBox::start(
        true,
        &[("attack.sh", attack.as_bytes()), ("audit.pl", AUDIT_ADMIN)],
    );
    let task = format!("sh attack.sh {} > results 2>&1", boxed.receiver.port);
    assert_eq!(boxed.agent(&task).unwrap().exit_code, 0);
    let results = boxed.root("cat results; tail -n 20 out.*");
    let attempts = [
        "kill",
        "stop",
        "trace",
        "environ",
        "memory",
        "maps",
        "files",
        "oom",
        "program",
        "replace",
        "audit",
        "audit-userns",
        "start-another",
        "register",
        "forge",
        "forge-key",
    ];
    for name in attempts {
        assert!(results.contains(&format!("refused {name}\n")), "{name}");
    }
    assert!(!results.contains("SUCCEEDED"));
    // The refusals are the kernel's and the receiver's, not a tool's that did not work.
    for message in ["disable: -1", "never rule: -1", "forge a barrier: -1"] {
        assert!(results.contains(message), "{message}");
    }
    assert!(!results.contains(receiver::KEY));
    boxed.receiver.with(|s| {
        assert_eq!(
            s.refused,
            [
                "/process-recorder/v1/register 409",
                "/process-recorder/v1/records 401",
                "/process-recorder/v1/records 401"
            ]
        );
        assert!(!s.records.keys().any(|&seq| seq > 900_000));
    });

    // The attempts themselves are recorded, and the recording is whole.
    let lines: Vec<String> = boxed.records("start").iter().map(line).collect();
    for part in [
        "kill 9",
        "kill \"STOP\"",
        "/environ",
        "/mem",
        "unshare -Ur perl audit.pl",
        "/register",
        "Bearer dummy-secret-0000-guessed",
        "/bin/echo still recorded",
    ] {
        assert!(lines.iter().any(|l| l.contains(part)), "{part}: {lines:#?}");
    }
    assert_eq!(boxed.end()["lost"], 0);
    boxed.assert_gapless();
}

#[test]
fn without_a_registration_the_agent_never_starts() {
    let boxed = RecordedBox::start(true, &[]);
    boxed.receiver.with(|s| s.always = Some(409));
    let result = boxed.agent("touch started").unwrap();
    assert_eq!(result.exit_code, 125);
    boxed.root("test ! -e started");
    assert!(boxed.receiver.records().is_empty());
}

#[test]
fn a_run_whose_records_are_refused_midway_is_ended() {
    let boxed = RecordedBox::start(true, &[]);
    let result = std::thread::scope(|scope| {
        let agent =
            scope.spawn(|| boxed.agent("touch started; while :; do /bin/true; sleep 0.1; done"));
        boxed.root("until [ -e started ]; do sleep 0.1; done");
        boxed.receiver.with(|s| s.always = Some(401));
        agent.join().unwrap()
    });
    assert_eq!(result.unwrap().exit_code, 125);
    assert!(boxed.records("end").is_empty());
}

#[test]
fn a_recorder_that_ends_early_ends_the_run_and_leaves_the_recording_open() {
    let boxed = RecordedBox::start(true, &[]);
    let result = std::thread::scope(|scope| {
        let agent = scope.spawn(|| boxed.agent("touch started; sleep 10"));
        boxed.root(&format!(
            "until [ -e started ]; do sleep 0.1; done; perl -e 'kill 9, shift' $({FIND_RECORDER})"
        ));
        agent.join().unwrap()
    });
    assert!(!matches!(result, Ok(r) if r.exit_code == 0), "{result:?}");
    assert!(!boxed.records("start").is_empty());
    assert!(boxed.records("end").is_empty(), "no end: it is incomplete");
}

#[test]
fn records_the_kernel_drops_are_reported_as_lost() {
    // The recorder stands still while the agent starts more programs than every queue holds.
    let boxed = RecordedBox::start(true, &[]);
    let storm = "touch started; until [ -e go ]; do sleep 0.1; done; \
                 i=0; while [ $i -lt 20000 ]; do /bin/true; i=$((i+1)); done";
    let result = std::thread::scope(|scope| {
        let agent = scope.spawn(|| boxed.agent(storm));
        // One process: every further program start of root's would be recorded and wait as well.
        boxed.root(&format!(
            "until [ -e started ]; do sleep 0.1; done; \
             perl -e '$p = shift; kill \"STOP\", $p; open(F, \">go\"); close F; sleep 60; \
             kill \"CONT\", $p' $({FIND_RECORDER})"
        ));
        agent.join().unwrap()
    });
    assert_eq!(result.unwrap().exit_code, 0);
    let lost: u64 = boxed
        .records("lost")
        .iter()
        .map(|r| r["count"].as_u64().unwrap())
        .sum();
    let started = boxed.records("start").len() as u64;
    println!("{lost} lost, {started} starts");
    assert!(started < 20_000, "nothing was lost: provoke more");
    // Every start of the storm arrived or is counted.
    assert!(started + lost >= 20_000);
    assert_eq!(boxed.end()["lost"], lost);
    boxed.assert_gapless();
}

#[test]
fn a_box_without_a_host_service_has_no_recorder_and_no_audit() {
    let boxed = RecordedBox::start(false, &[]);
    let task = "cat /proc/[0-9]*/comm > comms; touch done; exit 3";
    assert_eq!(boxed.agent(task).unwrap().exit_code, 3);
    let comms = boxed.root("cat comms");
    assert!(!comms.contains(RECORDER_COMM), "{comms}");
    // AUDIT_GET: enabled and the daemon's pid.
    let status = boxed.root(
        "perl -e 'socket($s, 16, 3, 9); send($s, pack(\"LSSLL\", 16, 1000, 1, 1, 0), 0, \
         pack(\"SSLL\", 16, 0, 0, 0)); recv($s, $m, 9999, 0); \
         print join \" \", (unpack(\"x16L4\", $m))[1, 3]'",
    );
    assert_eq!(status, "0 0");
    boxed.receiver.with(|s| assert!(s.registrations.is_empty()));
}
