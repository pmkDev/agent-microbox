//! L1: what the recorder makes of the kernel's audit records. The fixture holds records a real
//! kernel (6.18, x86_64) wrote for a script with nested commands; the edge cases a script cannot
//! provoke reliably are written out here in the same format.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox_recorder::{Outcome, Record, Recording};

/// The recorder's own pid in these tests, the parent of the agent's first program.
const RECORDER: u32 = 100;

/// Feeds `<type> <text>` lines and returns the records.
fn feed(recording: &mut Recording, lines: &str) -> Vec<Record> {
    let mut out = Vec::new();
    for line in lines.lines() {
        let (kind, text) = line.trim_start().split_once(' ').unwrap();
        out.extend(recording.feed(kind.parse().unwrap(), text.as_bytes(), &|_| None));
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

fn fork(serial: u32, parent: u32, child: u32) -> String {
    format!(
        "1300 audit(1.000:{serial}): arch=c000003e syscall=56 success=yes exit={child} a0=1200011 \
         ppid=1 pid={parent} uid=1000 comm=\"x\" exe=\"/bin/x\" key=(null)\n\
         1320 audit(1.000:{serial}): \n"
    )
}

#[test]
fn a_script_with_nested_commands_yields_exactly_its_starts_with_parents_and_exits() {
    let mut recording = Recording::new(20321);
    let records = feed(&mut recording, include_str!("fixtures/nested-script.audit"));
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
    let mut recording = Recording::new(20321);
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
    let records = feed(&mut Recording::new(RECORDER), &mixed);
    assert_eq!(
        starts(&records),
        [
            (1, Some(0), false, argv(&["a"])),
            (2, Some(0), false, argv(&["b"]))
        ]
    );
}

#[test]
fn a_child_that_started_before_its_fork_was_reported_keeps_its_parent() {
    // posix_spawn: the parent's clone returns only after the child's execve.
    let mut recording = Recording::new(RECORDER);
    let log = [
        exec(1, RECORDER, 200, "make"),
        exec(3, 200, 201, "cc"),
        fork(2, 200, 201),
        exec(4, 201, 202, "as"),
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
fn an_unreported_process_in_between_is_looked_up_and_an_unknown_parent_is_not_guessed() {
    let mut recording = Recording::new(RECORDER);
    feed(&mut recording, &exec(1, RECORDER, 200, "sh"));
    let parent_of = |pid| (pid == 300).then_some(200);
    let mut out = Vec::new();
    for line in [exec(2, 300, 301, "a"), exec(3, 999, 302, "b")]
        .concat()
        .lines()
    {
        let (kind, text) = line.split_once(' ').unwrap();
        out.extend(recording.feed(kind.parse().unwrap(), text.as_bytes(), &parent_of));
    }
    assert_eq!(
        starts(&out),
        [
            (2, Some(1), false, argv(&["a"])),
            (3, None, false, argv(&["b"]))
        ]
    );
}

#[test]
fn a_process_that_vanished_without_an_exit_call_ends_with_an_unknown_outcome() {
    let mut recording = Recording::new(RECORDER);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        exec(2, 200, 201, "sleep"),
        fork(3, 200, 202),
    ]
    .concat();
    feed(&mut recording, &log);
    let alive = |pid| pid == 200;
    // Its exit record may still be on the way: one look is not enough.
    assert_eq!(recording.sweep(5, &alive), []);
    let gone = recording.sweep(6, &alive);
    // The subshell 202 never started a program, so it ends none.
    assert_eq!(exits(&gone), [(2, Outcome::Unknown)]);
    assert_eq!(recording.sweep(7, &alive), []);
}

#[test]
fn a_reused_pid_starts_a_new_process() {
    let mut recording = Recording::new(RECORDER);
    let later = fork(3, 200, 201).replace("1.000", "9.000");
    let log = [
        exec(1, RECORDER, 200, "sh"),
        exec(2, 200, 201, "killed"),
        later,
        exec(4, 200, 201, "next").replace("1.000", "9.000"),
    ]
    .concat();
    let records = feed(&mut recording, &log);
    assert_eq!(exits(&records), [(2, Outcome::Unknown)]);
    let started = starts(&records);
    assert_eq!(started[2], (4, Some(1), false, argv(&["next"])));
}

/// The barrier with audit serial number `serial`.
fn barrier(serial: u32) -> String {
    format!("audit(5.000:{serial}): pid=100 uid=0 msg='microbox-barrier-1'")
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
    let mut recording = Recording::new(RECORDER);
    assert_eq!(recording.barrier(5, barrier(10).as_bytes(), 0), []);
    let log = [
        exec(11, RECORDER, 200, "a"),
        // 12 and 13 are missing. 14 is of no interest, but it is there.
        "1305 audit(1.000:14): op=x\n".to_owned(),
        exec(15, RECORDER, 201, "b"),
    ]
    .concat();
    assert_eq!(lost(&feed(&mut recording, &log)), 0);
    // An event numbered before a barrier may still arrive after it, so the next one tells.
    assert_eq!(recording.barrier(6, barrier(17).as_bytes(), 0), []);
    let late = feed(&mut recording, &exec(16, RECORDER, 202, "late"));
    assert_eq!(starts(&late).len(), 1);
    assert_eq!(lost(&recording.barrier(7, barrier(18).as_bytes(), 0)), 2);
    assert_eq!(lost(&recording.barrier(8, barrier(19).as_bytes(), 0)), 0);
}

#[test]
fn losses_the_kernel_counted_are_reported_once() {
    // It counts some drops before they get a number, others after.
    let mut recording = Recording::new(RECORDER);
    recording.barrier(5, barrier(10).as_bytes(), 0);
    recording.barrier(6, barrier(12).as_bytes(), 0);
    assert_eq!(lost(&recording.barrier(7, barrier(13).as_bytes(), 5)), 5);
}

#[test]
fn incomplete_events_and_unreadable_records_count_as_lost() {
    let mut recording = Recording::new(RECORDER);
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
    assert_eq!(
        lost(&recording.unfinished(9).into_iter().collect::<Vec<_>>()),
        1
    );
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
        let records = feed(&mut Recording::new(20321), &cut);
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
    let records = feed(&mut Recording::new(RECORDER), log);
    assert_eq!(starts(&records)[0].3, argv(&["a", "hello", ""]));
}

#[test]
fn a_process_from_clone3_is_known_by_its_parent() {
    let mut recording = Recording::new(RECORDER);
    let log = [
        exec(1, RECORDER, 200, "sh"),
        fork(2, 200, 201).replace("syscall=56", "syscall=435"),
        exec(3, 201, 202, "a"),
    ]
    .concat();
    assert_eq!(starts(&feed(&mut recording, &log))[1].1, Some(1));
}

#[test]
fn an_oversized_command_line_is_cut_and_marked() {
    let mut recording = Recording::new(RECORDER);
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
    let records = feed(&mut Recording::new(RECORDER), &log);
    assert!(serde_json::to_vec(&records[0]).unwrap().len() < 1024 * 1024);
}

#[test]
fn records_have_the_documented_json_form() {
    let mut recording = Recording::new(RECORDER);
    let records = feed(&mut recording, &exec(1, RECORDER, 200, "a"));
    assert_eq!(
        serde_json::to_value(&records[0]).unwrap(),
        serde_json::json!({
            "type": "start", "seq": 1, "time_ms": 1000, "pid": 200, "ppid": 100, "uid": 1000,
            "parent": 0, "replaced": false, "exe": "/bin/a", "argv": ["a"], "argv_truncated": false
        })
    );
    let gone = recording.sweep(5, &|_| false);
    assert!(gone.is_empty());
    let exit = &recording.sweep(6, &|_| false)[0];
    assert_eq!(
        serde_json::to_value(exit).unwrap(),
        serde_json::json!({"type": "exit", "seq": 2, "time_ms": 6, "start": 1, "outcome": "unknown"})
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
    let mut recording = Recording::new(RECORDER);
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
