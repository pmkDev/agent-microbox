//! L1: what the recorder makes of the kernel's audit records. The fixture holds records a real
//! kernel (6.18, x86_64) wrote for a script with nested commands; the edge cases a script cannot
//! provoke reliably are written out here in the same format.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox_recorder::{Outcome, Record, Recording};

/// The recorder's own pid in these tests.
const RECORDER: u32 = 100;

/// A recording of the processes `begun`, which the recorder started itself.
fn recording_of(begun: &[u32]) -> Recording {
    let mut recording = Recording::new(2000);
    for &pid in begun {
        recording.begin(pid);
    }
    recording
}

/// The barrier with audit serial number `serial`, queued at `serial` seconds while `alive` ran.
fn barrier(recording: &mut Recording, serial: u32, alive: &[u32], counted: u64) -> Vec<Record> {
    let text = format!("audit({serial}.000:{serial}): pid=100 uid=0 msg='microbox-barrier-1'");
    let alive = alive.iter().copied().collect();
    recording.barrier(u64::from(serial) * 1000, text.as_bytes(), alive, counted)
}

/// What is recorded once nobody is alive any more, from the serial number `serial` on.
fn all_gone(recording: &mut Recording, serial: u32) -> Vec<Record> {
    (serial..serial + 3)
        .flat_map(|serial| barrier(recording, serial, &[], 0))
        .collect()
}

/// The processes of the fixture that were started by what recorded it.
const FIXTURE: [u32; 2] = [20324, 20332];

/// Feeds `<type> <text>` lines and returns the records.
fn feed(recording: &mut Recording, lines: &str) -> Vec<Record> {
    let mut out = Vec::new();
    for line in lines.lines() {
        let (kind, text) = line.trim_start().split_once(' ').unwrap();
        out.extend(recording.feed(kind.parse().unwrap(), text.as_bytes()));
    }
    out
}

/// `(seq, parent, replaced, argv)` of every start.
fn starts(records: &[Record]) -> Vec<(u64, Option<u64>, bool, Vec<String>)> {
    records
        .iter()
        .filter_map(|r| match r {
            Record::Start(s) => Some((s.seq, s.parent, s.replaced, s.argv.clone())),
            _ => None,
        })
        .collect()
}

/// `(start, outcome)` of every exit.
fn exits(records: &[Record]) -> Vec<(u64, Outcome)> {
    records
        .iter()
        .filter_map(|r| match r {
            Record::Exit(e) => Some((e.start, e.outcome)),
            _ => None,
        })
        .collect()
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|&a| a.to_owned()).collect()
}

fn exec(serial: u32, ppid: u32, pid: u32, name: &str) -> String {
    format!(
        "1300 audit(1.000:{serial}): arch=c000003e syscall=59 success=yes exit=0 a0=1 ppid={ppid} \
         pid={pid} uid=1000 comm=\"x\" exe=\"/bin/{name}\" key=(null)\n\
         1309 audit(1.000:{serial}): argc=1 a0=\"{name}\"\n1320 audit(1.000:{serial}): \n"
    )
}

fn exit(serial: u32, pid: u32, code: u8) -> String {
    format!(
        "1300 audit(1.000:{serial}): arch=c000003e syscall=231 a0={code:x} ppid=1 pid={pid} \
         uid=1000 comm=\"x\" exe=\"/bin/x\" key=(null)\n1320 audit(1.000:{serial}): \n"
    )
}

fn fork(serial: u32, parent: u32, child: u32) -> String {
    format!(
        "1300 audit(1.000:{serial}): arch=c000003e syscall=56 success=yes exit={child} a0=1200011 \
         ppid=1 pid={parent} uid=1000 comm=\"x\" exe=\"/bin/x\" key=(null)\n\
         1320 audit(1.000:{serial}): \n"
    )
}

#[test]
fn a_script_with_nested_commands_yields_exactly_its_starts_with_parents_and_exits() {
    let mut recording = recording_of(&FIXTURE);
    let mut records = feed(&mut recording, include_str!("fixtures/nested-script.audit"));
    records.extend(all_gone(&mut recording, 72));
    let started = starts(&records);
    let seq_of = |first: &str, nth: usize| {
        started
            .iter()
            .filter(|(.., a)| a[0] == first)
            .nth(nth)
            .unwrap()
            .0
    };
    let script = seq_of("/bin/sh", 0);
    let inner = seq_of("sh", 0);
    let long = "x".repeat(20_000);
    let expected = [
        (Some(0), false, argv(&["/bin/sh", "/tmp/mb39-nest.sh"])),
        (Some(script), false, argv(&["/bin/true"])),
        // Two subshells down: a subshell is no program, so the script is the parent.
        (Some(script), false, argv(&["/bin/false"])),
        (
            Some(script),
            false,
            argv(&["/bin/echo", "two words", "q\"x"]),
        ),
        (
            Some(script),
            false,
            argv(&["sh", "-c", "/bin/ls /nonexistent 2>/dev/null; exit 7"]),
        ),
        (Some(inner), false, argv(&["/bin/ls", "/nonexistent"])),
        (Some(script), false, argv(&["sh", "-c", "kill -SEGV $$"])),
        // `exec`: it took over the script's process.
        (Some(script), true, argv(&["/bin/true", "done"])),
        (Some(0), false, argv(&["/bin/true", &long])),
    ];
    let got: Vec<_> = started
        .iter()
        .map(|(_, parent, replaced, argv)| (*parent, *replaced, argv.clone()))
        .collect();
    assert_eq!(got, expected);

    let mut ended: Vec<_> = exits(&records)
        .into_iter()
        .map(|(start, outcome)| {
            let argv = &started.iter().find(|s| s.0 == start).unwrap().3;
            (argv[0].clone(), argv.len(), outcome)
        })
        .collect();
    ended.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    assert_eq!(
        ended,
        [
            ("/bin/echo".to_owned(), 3, Outcome::Code(0)),
            ("/bin/false".to_owned(), 1, Outcome::Code(1)),
            ("/bin/ls".to_owned(), 2, Outcome::Code(2)),
            ("/bin/true".to_owned(), 1, Outcome::Code(0)),
            ("/bin/true".to_owned(), 2, Outcome::Code(0)),
            ("/bin/true".to_owned(), 2, Outcome::Code(0)),
            ("sh".to_owned(), 3, Outcome::Code(7)),
            ("sh".to_owned(), 3, Outcome::Signal(11)),
        ]
    );
    // Numbered without a gap, so a receiver sees a missing record.
    let seqs: Vec<u64> = records.iter().map(Record::seq).collect();
    assert_eq!(seqs, (1..=records.len() as u64).collect::<Vec<_>>());
}

#[test]
fn a_start_carries_its_time_process_user_and_program() {
    let mut recording = recording_of(&FIXTURE);
    let records = feed(&mut recording, include_str!("fixtures/nested-script.audit"));
    let Record::Start(first) = &records[0] else {
        panic!("{records:?}");
    };
    assert_eq!(first.time_ms, 1_798_061_076_175);
    assert_eq!((first.pid, first.ppid, first.uid), (20324, 20321, 54321));
    assert_eq!(first.exe, "/usr/bin/dash");
}

#[test]
fn records_of_different_events_may_interleave() {
    let a = exec(1, RECORDER, 200, "a");
    let b = exec(2, RECORDER, 201, "b");
    let mixed: String = a
        .lines()
        .zip(b.lines())
        .flat_map(|(a, b)| [a, "\n", b, "\n"])
        .collect();
    let records = feed(&mut recording_of(&[200, 201]), &mixed);
    assert_eq!(
        starts(&records),
        [
            (1, Some(0), false, argv(&["a"])),
            (2, Some(0), false, argv(&["b"]))
        ]
    );
}

#[test]
fn a_program_belongs_to_the_one_that_forked_it_whatever_comes_first() {
    // posix_spawn: the parent's clone returns only after the child's execve. And with
    // CLONE_PARENT the kernel names the caller's own parent as the child's (`ppid`), here the
    // recorder, which is no reason to believe it.
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "make"),
        exec(3, RECORDER, 201, "cc"),
        exec(4, 201, 202, "as"),
        fork(5, 201, 202),
        fork(2, 200, 201),
    ]
    .concat();
    assert_eq!(
        starts(&feed(&mut recording, &log)),
        [
            (1, Some(0), false, argv(&["make"])),
            (2, Some(1), false, argv(&["cc"])),
            (3, Some(2), false, argv(&["as"]))
        ]
    );
}

#[test]
fn a_parent_that_is_never_reported_is_unknown_not_guessed() {
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        exec(2, 200, 201, "a"),
        exec(3, 200, 200, "b"),
    ]
    .concat();
    // `a` waits for the report of its fork, and what comes after it waits too.
    assert_eq!(starts(&feed(&mut recording, &log)).len(), 1);
    let mut rest = Vec::new();
    for serial in 4..24 {
        assert_eq!(starts(&rest), []);
        rest = barrier(&mut recording, serial, &[200, 201], 0);
    }
    assert_eq!(
        starts(&rest),
        [
            (2, None, false, argv(&["a"])),
            (3, Some(1), true, argv(&["b"]))
        ]
    );
    // Should the report come after all, the process is still the same one.
    let late = fork(24, 200, 201).replace("1.000", "23.000");
    assert_eq!(feed(&mut recording, &late), []);
    feed(&mut recording, &exit(25, 201, 3));
    let ended = all_gone(&mut recording, 26);
    assert!(exits(&ended).contains(&(2, Outcome::Code(3))), "{ended:?}");
}

#[test]
fn a_process_that_was_gone_at_a_barrier_without_an_exit_call_has_an_unknown_outcome() {
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        fork(2, 200, 201),
        exec(3, 200, 201, "sleep"),
        // A subshell: it never started a program, so it ends none.
        fork(4, 200, 202),
        fork(5, 200, 203),
        exec(6, 200, 203, "stays"),
    ]
    .concat();
    feed(&mut recording, &log);
    // Who was alive is looked up before the barrier is queued. A process that began in between
    // is missing there too, so only the next barrier tells.
    assert_eq!(barrier(&mut recording, 7, &[200], 0), []);
    let gone = barrier(&mut recording, 8, &[200, 203], 0);
    assert_eq!(exits(&gone), [(2, Outcome::Unknown)]);
    assert_eq!(gone.len(), 1);
}

#[test]
fn a_report_from_before_a_barrier_counts_even_if_it_had_to_wait() {
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "a"),
        // Not known yet, so everything behind it waits.
        exec(2, 200, 201, "b"),
        exit(3, 200, 5),
    ]
    .concat();
    feed(&mut recording, &log);
    assert_eq!(barrier(&mut recording, 4, &[201], 0), []);
    assert_eq!(barrier(&mut recording, 5, &[201], 0), []);
    let rest = feed(&mut recording, &fork(6, 200, 201));
    assert_eq!(exits(&rest), [(1, Outcome::Code(5))]);
}

#[test]
fn a_process_ends_only_when_it_is_gone() {
    // One thread calls exit_group while another is in execve: only the first one ends, and the
    // process goes on with the new program. Seen in the pinned kernel.
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "two-threads"),
        exit(2, 200, 7),
        exec(3, 200, 200, "next"),
        exit(4, 200, 0),
    ]
    .concat();
    let mut records = feed(&mut recording, &log);
    records.extend(all_gone(&mut recording, 5));
    assert_eq!(starts(&records)[1], (2, Some(1), true, argv(&["next"])));
    assert_eq!(exits(&records), [(2, Outcome::Code(0))]);
    let Some(Record::Exit(ended)) = records.last() else {
        panic!("{records:?}");
    };
    assert_eq!(
        ended.time_ms, 1000,
        "when it ended, not when that was certain"
    );
}

#[test]
fn a_program_that_never_ran_because_its_process_was_ending_has_an_unknown_outcome() {
    // One thread calls exit_group when another one is nearly done with execve: the kernel
    // completes the start, then ends the process with the code 7. The same reports arrive when the
    // code was dropped and the new program was killed, so nobody can tell (#106).
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "two-threads"),
        exit(2, 200, 7),
        exec(3, 200, 200, "next"),
    ]
    .concat();
    let mut records = feed(&mut recording, &log);
    records.extend(all_gone(&mut recording, 4));
    assert_eq!(starts(&records)[1], (2, Some(1), true, argv(&["next"])));
    assert_eq!(exits(&records), [(2, Outcome::Unknown)]);
}

#[test]
fn an_end_two_threads_disagree_about_is_unknown() {
    // The kernel keeps the code or the signal of one of them, but reports both, in either order.
    // It reports a crash before it settles whether an exit call came first (#116).
    let crash = |serial: u32, sig: u32| {
        format!(
            "1701 audit(1.000:{serial}): uid=1000 pid=200 comm=\"x\" exe=\"/bin/x\" sig={sig} res=1\n"
        )
    };
    let code = |serial, code| exit(serial, 200, code);
    for (reports, outcome) in [
        ([code(2, 7), code(3, 9)], Outcome::Unknown),
        ([code(2, 9), code(3, 7)], Outcome::Unknown),
        ([code(2, 7), crash(3, 4)], Outcome::Unknown),
        ([crash(2, 4), code(3, 7)], Outcome::Unknown),
        ([crash(2, 4), crash(3, 11)], Outcome::Unknown),
        ([code(2, 7), code(3, 7)], Outcome::Code(7)),
        ([crash(2, 4), crash(3, 4)], Outcome::Signal(4)),
    ] {
        let mut recording = recording_of(&[200]);
        let log = exec(1, RECORDER, 200, "two-threads") + &reports.concat();
        let mut records = feed(&mut recording, &log);
        records.extend(all_gone(&mut recording, 4));
        assert_eq!(exits(&records), [(1, outcome)], "{log}");
    }
}

#[test]
fn a_killed_process_is_not_confused_with_the_next_one_that_has_its_pid() {
    // 201 is killed, which nobody reports. Its pid comes round again, and the new process
    // reports its start before its fork is reported.
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        fork(2, 200, 201),
        exec(3, 200, 201, "killed"),
        fork(4, 200, 202),
        exec(5, 200, 202, "other"),
    ]
    .concat();
    feed(&mut recording, &log);
    let mut records = barrier(&mut recording, 6, &[200, 202], 0);
    records.extend(barrier(&mut recording, 7, &[200, 202], 0));
    let log = [
        exec(8, 202, 201, "next"),
        fork(9, 202, 201),
        exit(10, 201, 4),
    ]
    .concat();
    records.extend(feed(&mut recording, &log));
    records.extend(barrier(&mut recording, 11, &[200, 202], 0));
    records.extend(barrier(&mut recording, 12, &[200, 202], 0));
    assert_eq!(starts(&records), [(5, Some(3), false, argv(&["next"]))]);
    assert_eq!(
        exits(&records),
        [(2, Outcome::Unknown), (5, Outcome::Code(4))]
    );
}

/// 600 attempts to fork, which failed after they used up a pid.
fn failed_forks(serial: u32) -> String {
    (0..600)
        .map(|i| fork(serial + i, 200, 1).replace("success=yes exit=1 ", "success=no exit=-14 "))
        .collect()
}

#[test]
fn a_recording_that_could_have_confused_two_processes_says_so() {
    let mut recording = recording_of(&[200]);
    barrier(&mut recording, 1, &[200], 0);
    feed(&mut recording, &failed_forks(2));
    // 600 of the 2000 pids before one can come again. Half of them is the limit, because a dead
    // process can stay unnoticed for two barriers.
    assert_eq!(barrier(&mut recording, 602, &[200], 0), []);
    feed(&mut recording, &failed_forks(603));
    feed(&mut recording, &failed_forks(1203));
    assert_eq!(lost(&barrier(&mut recording, 1803, &[200], 0)), 1);
}

#[test]
fn a_fork_reported_after_its_childs_pid_was_free_again_is_not_believed() {
    let mut recording = recording_of(&[200]);
    barrier(&mut recording, 1, &[200], 0);
    feed(&mut recording, &failed_forks(2));
    barrier(&mut recording, 602, &[200], 0);
    feed(&mut recording, &failed_forks(603));
    barrier(&mut recording, 1203, &[200], 0);
    // 1200 pids after this call began, which is when the kernel dates it.
    let log = [
        exec(1204, 200, 201, "a").replace("1.000", "1203.000"),
        fork(1205, 200, 201).replace("1.000", "0.500"),
    ]
    .concat();
    assert_eq!(feed(&mut recording, &log), []);
    let real = fork(1206, 200, 201).replace("1.000", "1203.000");
    assert_eq!(starts(&feed(&mut recording, &real)).len(), 1);
}

#[test]
fn a_command_of_roots_that_began_outside_the_recording_holds_nothing_up() {
    // The runtime's own commands: what starts them is older than the recording, so their fork
    // is never reported. The agent cannot be root.
    let mut recording = recording_of(&[200]);
    let by_root = |record: String| record.replace("uid=1000", "uid=0");
    let log = [
        by_root(exec(1, 50, 300, "sh")),
        by_root(fork(2, 301, 302)),
        exec(3, RECORDER, 200, "a"),
    ]
    .concat();
    assert_eq!(
        starts(&feed(&mut recording, &log)),
        [
            (1, None, false, argv(&["sh"])),
            (2, Some(0), false, argv(&["a"]))
        ]
    );
}

#[test]
fn an_exit_of_a_process_without_a_program_holds_nothing_up() {
    // A subshell can end before its fork is reported, and two threads can end one process.
    let mut recording = recording_of(&[200]);
    let log = [
        exit(1, 201, 0),
        exit(2, 201, 0),
        exec(3, RECORDER, 200, "a"),
    ]
    .concat();
    assert_eq!(starts(&feed(&mut recording, &log)).len(), 1);
}

#[test]
fn a_reused_pid_starts_a_new_process() {
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        fork(2, 200, 201),
        exec(3, 200, 201, "killed"),
        fork(4, 200, 201),
        exec(5, 200, 201, "next"),
    ]
    .concat();
    let records = feed(&mut recording, &log);
    assert_eq!(exits(&records), [(2, Outcome::Unknown)]);
    let started = starts(&records);
    assert_eq!(started[2], (4, Some(1), false, argv(&["next"])));
}

/// The sum of the losses `records` report.
fn lost(records: &[Record]) -> u64 {
    records
        .iter()
        .map(|r| match r {
            Record::Lost(l) => l.count,
            _ => 0,
        })
        .sum()
}

#[test]
fn events_the_kernel_dropped_without_counting_are_found_by_their_serial_numbers() {
    // Seen with a real kernel: a stalled recorder missed thousands of events, `lost` said 1.
    let mut recording = recording_of(&[200, 201, 202]);
    let all = [200, 201, 202];
    assert_eq!(barrier(&mut recording, 10, &all, 0), []);
    let log = [
        exec(11, RECORDER, 200, "a"),
        // 12 and 13 are missing. 14 is of no interest, but it is there.
        "1305 audit(1.000:14): op=x\n".to_owned(),
        exec(15, RECORDER, 201, "b"),
    ]
    .concat();
    assert_eq!(lost(&feed(&mut recording, &log)), 0);
    // An event numbered before a barrier may still arrive after it, so only later ones tell.
    assert_eq!(barrier(&mut recording, 17, &all, 0), []);
    let late = feed(&mut recording, &exec(16, RECORDER, 202, "late"));
    assert_eq!(starts(&late).len(), 1);
    let later: Vec<u64> = (18..29)
        .map(|serial| lost(&barrier(&mut recording, serial, &all, 0)))
        .collect();
    assert_eq!(later.iter().sum::<u64>(), 2);
    assert_eq!(later[..5], [0; 5]);
    // At the end nothing can be late: 29 is missing.
    feed(&mut recording, &exec(30, 200, 200, "c"));
    barrier(&mut recording, 31, &[], 0);
    assert_eq!(lost(&recording.finish(1, 0)), 1);
}

#[test]
fn losses_the_kernel_counted_are_reported_once() {
    // It counts some drops before they get a number, others after: 2 is missing, 5 it counted.
    let mut recording = recording_of(&[]);
    barrier(&mut recording, 1, &[], 0);
    barrier(&mut recording, 3, &[], 0);
    assert_eq!(lost(&recording.finish(1, 5)), 5);
    assert_eq!(lost(&barrier(&mut recording, 4, &[], 7)), 7);
}

#[test]
fn incomplete_events_and_unreadable_records_count_as_lost() {
    let mut recording = recording_of(&[200]);
    let whole = exec(1, RECORDER, 200, "a");
    let without = |kind: &str| -> String {
        whole
            .lines()
            .filter(|l| !l.starts_with(kind))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    for log in [
        without("1300"),
        without("1309"),
        "1320 audit(1.0:7): ".to_owned(),
        "1300 nonsense".to_owned(),
    ] {
        assert_eq!(lost(&feed(&mut recording, &log)), 1, "{log}");
    }
    // Still open when everything was read: its end will never come.
    assert_eq!(lost(&feed(&mut recording, &without("1320"))), 0);
    assert_eq!(lost(&recording.finish(9, 0)), 1);
}

#[test]
fn a_lost_piece_of_a_long_argument_is_lost_not_a_shorter_argument() {
    let log = include_str!("fixtures/nested-script.audit");
    // The fixture's last event: `/bin/true` with one argument of 20,000 characters.
    let pieces: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("): ") && l.contains(" a1["))
        .collect();
    assert_eq!(pieces.len(), 6);
    for piece in pieces {
        let cut: String = log
            .lines()
            .filter(|l| *l != piece)
            .map(|l| format!("{l}\n"))
            .collect();
        let records = feed(&mut recording_of(&FIXTURE), &cut);
        assert_eq!(lost(&records), 1, "{}", &piece[..60]);
        assert_eq!(starts(&records).len(), 8);
    }
}

#[test]
fn an_argument_split_without_need_for_encoding_is_read_too() {
    // The kernel splits where its buffer ends and quotes what needs no encoding.
    let log = "1300 audit(1.0:1): arch=c000003e syscall=59 success=yes exit=0 ppid=100 pid=200 \
               uid=0 exe=\"/bin/a\"\n1309 audit(1.0:1): argc=3 a0=\"a\" a1_len=5 a1[0]=\"he\"\n\
               1309 audit(1.0:1):  a1[1]=\"llo\" a2=\"\"\n1320 audit(1.0:1): ";
    let records = feed(&mut recording_of(&[200]), log);
    assert_eq!(starts(&records)[0].3, argv(&["a", "hello", ""]));
}

#[test]
fn a_process_from_clone3_is_known_by_its_parent() {
    let mut recording = recording_of(&[200]);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        fork(2, 200, 201).replace("syscall=56", "syscall=435"),
        fork(3, 201, 202),
        exec(4, 201, 202, "a"),
    ]
    .concat();
    assert_eq!(starts(&feed(&mut recording, &log))[1].1, Some(1));
}

#[test]
fn an_oversized_command_line_is_cut_and_marked() {
    let mut recording = recording_of(&[200]);
    let args: String = (0..300)
        .map(|i| format!("a{i}={} ", "78".repeat(1000)))
        .collect();
    let log = format!(
        "1300 audit(1.0:1): arch=c000003e syscall=59 success=yes exit=0 ppid=100 pid=200 uid=0 \
         exe=\"/bin/a\"\n1309 audit(1.0:1): argc=300 {args}\n1320 audit(1.0:1): "
    );
    let records = feed(&mut recording, &log);
    let Record::Start(start) = &records[0] else {
        panic!("{records:?}");
    };
    assert!(start.argv_truncated);
    let bytes: usize = start.argv.iter().map(String::len).sum();
    assert!(bytes <= 128 * 1024, "{bytes}");

    // Empty arguments take room in a record as well.
    let empty: String = (0..200_000).map(|i| format!("a{i}=\"\" ")).collect();
    let log = log
        .replace("argc=300", "argc=200000")
        .replace(&args, &empty);
    let records = feed(&mut recording_of(&[200]), &log);
    assert!(serde_json::to_vec(&records[0]).unwrap().len() < 1024 * 1024);
}

#[test]
fn records_have_the_documented_json_form() {
    let mut recording = recording_of(&[200]);
    let records = feed(&mut recording, &exec(1, RECORDER, 200, "a"));
    assert_eq!(
        serde_json::to_value(&records[0]).unwrap(),
        serde_json::json!({
            "type": "start", "seq": 1, "time_ms": 1000, "pid": 200, "ppid": 100, "uid": 1000,
            "parent": 0, "replaced": false, "exe": "/bin/a", "argv": ["a"], "argv_truncated": false
        })
    );
    assert_eq!(barrier(&mut recording, 5, &[], 0), []);
    let exit = &barrier(&mut recording, 6, &[], 0)[0];
    assert_eq!(
        serde_json::to_value(exit).unwrap(),
        serde_json::json!({"type": "exit", "seq": 2, "time_ms": 6000, "start": 1, "outcome": "unknown"})
    );
    for (outcome, json) in [
        (Outcome::Code(3), serde_json::json!({"code": 3})),
        (Outcome::Signal(9), serde_json::json!({"signal": 9})),
    ] {
        assert_eq!(serde_json::to_value(outcome).unwrap(), json);
    }
    let end = recording.end(9, 0);
    assert_eq!(
        serde_json::to_value(end).unwrap(),
        serde_json::json!({
            "type": "end", "seq": 3, "time_ms": 9, "starts": 1, "lost": 0, "left_running": 0
        })
    );
}

#[test]
fn a_secret_placeholder_on_a_command_line_cannot_trip_the_runtimes_secret_check() {
    // The runtime blocks a placeholder sent to the host service (ADR-0012), records included.
    let mut recording = recording_of(&[200]);
    let log = exec(1, RECORDER, 200, "a").replace(
        "argc=1 a0=\"a\"",
        "argc=2 a0=\"curl\" a1=\"x-api-key:microbox-placeholder-token-00000000c0ffee00\"",
    );
    let records = feed(&mut recording, &log);
    assert_eq!(
        starts(&records)[0].3,
        argv(&[
            "curl",
            "x-api-key:microbox_placeholder_token-00000000c0ffee00"
        ])
    );
}
