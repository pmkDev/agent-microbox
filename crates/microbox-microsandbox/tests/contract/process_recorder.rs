//! The process recorder in a real box (ADR-0014, INV-60, INV-61), against the stand-in receiver
//! of the recorder's own tests. Besides KVM and microsandbox it needs docker, which builds the
//! recorder the way the image is built.
//!
//! The box boots the published `microbox-base`; before anything runs in it, this repository's
//! entrypoint and that binary replace the published ones, so the test covers this commit. What
//! runs as the agent goes through [`SandboxRuntime::exec`], as in a run.

#[path = "../../../../images/base/recorder/tests/support/programs.rs"]
mod programs;
#[path = "../../../../images/base/recorder/tests/support/receiver.rs"]
mod receiver;
#[path = "../../../../images/base/recorder/tests/support/tree.rs"]
mod tree;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{MutexGuard, OnceLock};

use microbox::{
    Activity, AgentCommand, BootImage, BoxId, BoxSpec, CopyIn, EffectivePolicy, ExecResult, Limits,
    PinnedImages, Profile, RuntimeError, SandboxRuntime,
};
use microbox_microsandbox::MicrosandboxRuntime;
use receiver::Receiver;
use serde_json::Value;
use tree::{line, tree};

use super::{one_box_at_a_time, require_kvm};

/// The recorder's process name as the kernel shows it (15 characters).
const RECORDER_COMM: &str = "microbox-record";

/// Prints the recorder's pid.
const FIND_RECORDER: &str = "for p in /proc/[0-9]*; do \
     [ \"$(cat $p/comm 2>/dev/null)\" = microbox-record ] && echo ${p#/proc/}; done; true";

fn images() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images")
}

/// The recorder binary of this commit, from the image's own build stage.
fn recorder_binary() -> &'static Path {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("microbox-recorder-{}", std::process::id()));
        let built = Command::new("docker")
            .args(["build", "--quiet", "--target", "recorder", "--output"])
            .arg(format!("type=local,dest={}", dir.display()))
            .arg(images().join("base"))
            .status()
            .expect("this test needs docker to build the process recorder");
        assert!(built.success(), "the process recorder does not build");
        dir.join("microbox-recorder")
    })
}

/// A box with this commit's entrypoint and recorder, and the receiver it reports to.
struct RecordedBox {
    runtime: MicrosandboxRuntime,
    id: BoxId,
    receiver: Receiver,
    dir: PathBuf,
    _one_box: MutexGuard<'static, ()>,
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
        require_kvm();
        let binary = recorder_binary();
        let one_box = one_box_at_a_time();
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

        let put = dir.join("work/.l2");
        std::fs::copy(binary, put.join("microbox-recorder")).unwrap();
        std::fs::copy(
            images().join("base/microbox-entrypoint"),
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

        let digests = std::fs::read_to_string(images().join("image-digests.json")).unwrap();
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
            _one_box: one_box,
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
    let got = tree(&boxed.receiver.records());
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
fn the_pinned_kernel_runs_no_program_that_uses_the_32_bit_system_calls() {
    // The recorder's rules cover them, but nothing here can prove that. When a new runtime's
    // kernel runs this program (exit 9), it has to be proven.
    let exit_9 = [0xb8, 1, 0, 0, 0, 0xbb, 9, 0, 0, 0, 0xcd, 0x80];
    let boxed = RecordedBox::start(true, &[("exit32", &programs::elf(32, &exit_9))]);
    let task = "chmod +x exit32; ./exit32; echo $? > code";
    assert_eq!(boxed.agent(task).unwrap().exit_code, 0);
    assert_eq!(boxed.root("cat code").trim(), "126");
}

#[test]
fn a_program_lives_until_its_last_thread_ends() {
    // Its main thread ends at once, which makes the process look like a zombie; another thread
    // works for 3 more seconds. The recorder looks ten times a second.
    let boxed = RecordedBox::start(true, &[("leaderless", &programs::leaderless())]);
    let task = "chmod +x leaderless; ./leaderless; echo $? > code";
    assert_eq!(boxed.agent(task).unwrap().exit_code, 0);
    assert_eq!(boxed.root("cat code").trim(), "7");
    let starts = boxed.records("start");
    let start = starts.iter().find(|s| line(s) == "./leaderless").unwrap();
    let mut exits = boxed.records("exit");
    exits.retain(|e| e["start"] == start["seq"]);
    assert_eq!(exits.len(), 1, "{exits:?}");
    assert_eq!(exits[0]["outcome"]["code"], 7, "{exits:?}");
}

#[test]
fn an_end_and_its_code_are_true_when_two_threads_race() {
    // 500 runs each. The true end is what the shell sees.
    let files: [(&str, &[u8]); 2] = [
        ("two-exits", &programs::two_exits()),
        ("exit-or-exec", &programs::exit_or_exec()),
    ];
    let boxed = RecordedBox::start(true, &files);
    let task = "chmod +x two-exits exit-or-exec; for p in two-exits exit-or-exec; do i=0; \
                while [ $i -lt 500 ]; do ./$p; echo $?; i=$((i+1)); done > $p.status; done";
    assert_eq!(boxed.agent(task).unwrap().exit_code, 0);
    let (starts, exits) = (boxed.records("start"), boxed.records("exit"));
    let outcomes = |start: &Value| -> Vec<Value> {
        let of_it = exits.iter().filter(|e| e["start"] == start["seq"]);
        of_it.map(|e| e["outcome"].clone()).collect()
    };
    let all = boxed.receiver.records();
    println!("the last record: {}", all.last().unwrap());
    // What a failure has to show: the records of the processes started just before and after.
    let around = |run: &Value| {
        let at = starts.iter().position(|s| s["seq"] == run["seq"]).unwrap();
        let near = &starts[at.saturating_sub(3)..starts.len().min(at + 4)];
        let of_near = |r: &&Value| {
            near.iter()
                .any(|s| r["seq"] == s["seq"] || r["start"] == s["seq"])
        };
        let lines = all.iter().filter(of_near).map(|r| format!("\n{r}"));
        format!("{run}, among{}", lines.collect::<String>())
    };
    for (name, _) in files {
        let runs = starts.iter().filter(|s| line(s) == format!("./{name}"));
        let runs: Vec<&Value> = runs.collect();
        let status = boxed.root(&format!("cat {name}.status"));
        let status: Vec<u64> = status.lines().map(|l| l.parse().unwrap()).collect();
        assert_eq!((runs.len(), status.len()), (500, 500));
        let (mut seen, mut started_while_ending) = (BTreeSet::new(), 0);
        for (run, &status) in runs.iter().zip(&status) {
            seen.insert(status);
            let next = starts.iter().find(|s| s["parent"] == run["seq"]);
            if let Some(next) = next {
                // It went on as another program: no end of its own, and that one's parent.
                assert_eq!(outcomes(run).len(), 0, "{status}: {}", around(run));
                assert_eq!(
                    (line(next).as_str(), &next["replaced"]),
                    ("/bin/true", &true.into())
                );
            }
            let ends = outcomes(next.unwrap_or(run));
            assert_eq!(ends.len(), 1, "{status}: {}", around(run));
            let coded = ends[0]["code"] == status;
            let unknown = ends[0] == "unknown";
            let as_recorded = match (next.is_some(), status) {
                (true, 0) => coded,
                // The other thread's exit_group came first, but the kernel still started the
                // program, and ended the process with that thread's code before it ran. Too rare
                // to expect it here (#106); the recorder's own tests cover it.
                (true, _) => {
                    started_while_ending += 1;
                    unknown
                }
                (false, 0) => false,
                (false, _) => coded || unknown,
            };
            assert!(as_recorded, "{status}: {}", around(run));
        }
        // About one run in 4,000 was seen. Many would mean starts that did not happen.
        assert!(
            started_while_ending <= 5,
            "{name}: {started_while_ending} of 500 started while the process was ending"
        );
        assert_eq!(seen.len(), 2, "{name}: only {seen:?}, no race");
    }
    assert_eq!(boxed.end()["lost"], 0);
}

#[test]
fn the_agent_cannot_use_up_the_pids_and_hitting_the_limit_hides_nothing() {
    // It forks until the kernel refuses. The recorder has to look at thousands of processes
    // ten times a second then, and still record what the agent starts.
    let fill = br#"my $n = 0; my @children;
while (defined(my $p = fork)) { if (!$p) { exec './waiting'; exit 1 } push @children, $p; }
print scalar(@children), " processes, then: $!\n";
for (1..10) { my $p = pop @children; kill 9, $p; waitpid $p, 0; }
system('/bin/echo', "full $_") for 1..20;
kill 9, @children;
"#;
    let files: [(&str, &[u8]); 2] = [("fill.pl", fill), ("waiting", &programs::waiting())];
    let boxed = RecordedBox::start(true, &files);
    let task = "chmod +x waiting; prlimit --nproc --noheadings --output SOFT,HARD; \
                prlimit --nproc=8193:8193 true || echo cannot raise it; perl fill.pl; \
                /bin/echo after";
    let result = boxed.agent(&format!("({task}) > results 2>&1"));
    assert_eq!(result.unwrap().exit_code, 0);
    let results = boxed.root("cat results");
    let limits = results.lines().next().unwrap().split_whitespace();
    assert_eq!(limits.collect::<Vec<_>>(), ["8192", "8192"]);
    assert!(results.contains("cannot raise it"));
    let count = results
        .lines()
        .find_map(|l| l.split_once(" processes, then: "));
    let (count, why) = count.unwrap();
    assert_eq!(why, "Resource temporarily unavailable");
    let count: u32 = count.parse().unwrap();
    assert!((8_000..8_192).contains(&count), "{count}");

    let end = boxed.end();
    println!("{count} processes, {end}");
    let lines: Vec<String> = boxed.records("start").iter().map(line).collect();
    let while_full = lines.iter().filter(|l| l.starts_with("/bin/echo full"));
    assert_eq!(while_full.count(), 20);
    assert!(lines.iter().any(|l| l == "/bin/echo after"));
    assert_eq!((&end["lost"], &end["left_running"]), (&0.into(), &0.into()));
    boxed.assert_gapless();
}

#[test]
fn the_agent_cannot_forge_a_parent_or_an_exit_with_a_pid_namespace() {
    // In a namespace of its own the agent chooses which pid a fork reports: it forks until that
    // is the pid of another process, here one that is still running.
    let attack = br#"sh -c 'sleep 6; /usr/bin/id -u; exit 7' &
victim=$!
sleep 0.5
unshare -Urpf sh -c 'i=0; while [ $i -lt 3000 ]; do ( : ); i=$((i+1)); done; echo reached'
unshare -U true && echo "user namespaces work"
wait $victim
echo "victim $victim ended with $?"
"#;
    let boxed = RecordedBox::start(true, &[("attack.sh", attack)]);
    assert_eq!(
        boxed
            .agent("sh attack.sh > results 2>&1")
            .unwrap()
            .exit_code,
        0
    );
    let results = boxed.root("cat results");
    assert!(results.contains("ended with 7"));

    let starts = boxed.records("start");
    let find = |text: &str| starts.iter().find(|s| line(s).starts_with(text)).unwrap();
    let victim = find("sh -c sleep 6");
    assert_eq!(find("/usr/bin/id -u")["parent"], victim["seq"]);
    let exits = boxed.records("exit");
    let exit = exits.iter().find(|e| e["start"] == victim["seq"]).unwrap();
    assert_eq!(exit["outcome"]["code"], 7, "{exit}");
    assert_eq!(boxed.end()["lost"], 0);

    // The kernel would allow such namespaces; the recorder keeps it from doing so.
    assert!(!results.contains("reached") && !results.contains("user namespaces work"));
    assert_eq!(results.matches("No space left on device").count(), 2);
    let settings = boxed.root(
        "cat /proc/sys/user/max_user_namespaces /proc/sys/user/max_pid_namespaces \
         /proc/sys/kernel/pid_max",
    );
    // The most pids this kernel has; it starts with 4,096.
    assert_eq!(settings, "0\n0\n32768\n");
}

/// Every way the kernel has to change what a path means to a process, and to name another program
/// file for it. Prints `<name>: <errno, or 0 if it worked>`.
const REMAP: &[u8] = br#"
sub report { my ($name, $result) = @_; print "$name: ", ($result == -1 ? $! + 0 : 0), "\n"; }
my ($from, $to, $dir, $usr) = ("/workspace/other\0", "/usr/bin/ls\0", "/workspace\0", "/usr\0");
my ($none, $tmpfs) = ("none\0", "tmpfs\0");
report('unshare user', syscall(272, 0x10000000));
report('unshare user and mount', syscall(272, 0x10020000));
report('unshare mount', syscall(272, 0x20000));
my $child = syscall(56, 0x10000011, 0, 0, 0, 0); syscall(231, 0) if $child == 0;
report('clone user', $child);
report('bind mount', syscall(165, $from, $to, $none, 4096, 0));
report('new tmpfs', syscall(165, $none, $usr, $tmpfs, 0, 0));
report('open_tree', syscall(428, -100, $from, 1));
report('fsopen', syscall(430, $tmpfs, 0));
report('chroot', syscall(161, $dir));
report('pivot_root', syscall(155, $dir, $dir));
open(my $file, '<', '/usr/bin/ls'); report('set exe', syscall(157, 35, 13, fileno($file), 0, 0));
"#;

#[test]
fn the_agent_cannot_run_a_program_under_the_path_of_another() {
    let attack = br#"cp /usr/bin/id other
unshare -Urm sh -c 'mount --bind other /usr/bin/ls && /usr/bin/ls -u'
perl remap.pl > remapped
/usr/bin/ls / > /dev/null
"#;
    let boxed = RecordedBox::start(true, &[("attack.sh", attack), ("remap.pl", REMAP)]);
    let result = boxed.agent("sh attack.sh > results 2>&1").unwrap();
    assert_eq!(result.exit_code, 0);
    let results = boxed.root("cat results");

    // `ls -u` would have been `id -u`. The honest `ls` is the only one.
    let mut starts = boxed.records("start");
    starts.retain(|s| s["exe"] == "/usr/bin/ls");
    let ran: Vec<String> = starts.iter().map(line).collect();
    assert_eq!(ran, ["/usr/bin/ls /"]);
    assert!(results.contains("No space left on device"));

    // EPERM, or ENOSPC where a limit says no.
    let remapped = boxed.root("cat remapped");
    let refused = |l: &str| l.ends_with(": 1") || l.ends_with(": 28");
    assert_eq!(remapped.lines().count(), 11);
    assert!(remapped.lines().all(refused), "{remapped}");
}

#[test]
fn a_child_that_gives_itself_another_parent_is_still_its_makers() {
    // The kernel names the shell as the parent of each `/bin/true`, and reports the fork after
    // or before the start.
    let boxed = RecordedBox::start(true, &[("sibling", &programs::sibling())]);
    let task = "chmod +x sibling; i=0; while [ $i -lt 100 ]; do ./sibling; i=$((i+1)); done; \
                exec ./sibling";
    assert_eq!(boxed.agent(task).unwrap().exit_code, 0);
    let starts = boxed.records("start");
    let mut children = starts.clone();
    children.retain(|s| line(s) == "/bin/true");
    assert_eq!(children.len(), 101);
    for child in &children {
        let parent = starts.iter().find(|s| s["seq"] == child["parent"]);
        assert_eq!(parent.map(line).as_deref(), Some("./sibling"), "{child}");
    }
    assert_eq!(boxed.end()["lost"], 0);
}

#[test]
fn nothing_of_the_agent_outlives_the_end_of_the_recording() {
    // Each process of a chain forks and ends at once, so whoever looks for it by pid comes too
    // late. A race: several chains, several boxes. They hold no output open, or the exec would
    // wait for a survivor.
    let chain = [
        0xb8, 57, 0, 0, 0, // again: fork
        0x0f, 0x05, 0x85, 0xc0, 0x7e, 0xf5, // in the child, or on failure: again
        0xb8, 231, 0, 0, 0, 0x31, 0xff, 0x0f, 0x05, // in the parent: exit_group(0)
    ];
    let forks = "forks() { while read k v; do [ $k = processes ] && echo $v; done < /proc/stat; }";
    for round in 0..5 {
        let boxed = RecordedBox::start(true, &[("chain", &programs::elf(64, &chain))]);
        let task = format!(
            "{forks}; chmod +x chain; a=$(forks); \
             for i in 1 2 3 4; do ./chain > /dev/null 2>&1 & done; sleep 0.5; echo $(($(forks) - a)) > forked"
        );
        assert_eq!(boxed.agent(&task).unwrap().exit_code, 0);
        let count = |script: &str| boxed.root(script).trim().parse::<u64>().unwrap();
        let after = count(&format!(
            "{forks}; a=$(forks); sleep 1; echo $(($(forks) - a))"
        ));
        let during = count("cat forked");
        let end = boxed.end();
        println!("round {round}: {during} forks before the end, {after} after it, {end}");
        assert!(during > 1000, "the chains did not run");
        assert!(after < 50, "a chain survived the end of the recording");
        assert_eq!(end["left_running"], 0);
    }
}

/// Every message an audit administrator could send, each answered with the kernel's verdict.
/// Exits with 0 if the kernel accepted one. With the argument `rules` only those that change
/// rules or settings.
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
try('no backlog', 1001, pack('L11', 16, 0, 0, 0, 0, 1, (0) x 5));
try('never rule', 1011, $rule);
try('delete a rule', 1012, $rule);
exit !$accepted if @ARGV;
try('take over', 1001, pack('L11', 4, 0, 0, $$, (0) x 7));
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
fn not_even_root_can_change_the_rules_of_a_recording() {
    // The agent is refused for lack of a capability already; root is only by the lock.
    let boxed = RecordedBox::start(true, &[("audit.pl", AUDIT_ADMIN)]);
    let results = std::thread::scope(|scope| {
        let agent = scope.spawn(|| {
            boxed.agent("touch started; until [ -e go ]; do sleep 0.1; done; /bin/echo after")
        });
        let results = boxed.root(
            "until [ -e started ]; do sleep 0.1; done; perl audit.pl rules; echo \"rc $?\"; \
             touch go",
        );
        assert_eq!(agent.join().unwrap().unwrap().exit_code, 0);
        results
    });
    for refused in [
        "disable: -1",
        "no backlog: -1",
        "never rule: -1",
        "delete a rule: -1",
    ] {
        assert!(results.lines().any(|l| l == refused), "{refused}");
    }
    assert!(results.contains("rc 1"));
    let lines: Vec<String> = boxed.records("start").iter().map(line).collect();
    assert!(lines.iter().any(|l| l == "/bin/echo after"), "{lines:?}");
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
        // The first records are sent after at most 100 ms; they are to have arrived.
        boxed.root(&format!(
            "until [ -e started ]; do sleep 0.1; done; sleep 1; perl -e 'kill 9, shift' $({FIND_RECORDER})"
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
