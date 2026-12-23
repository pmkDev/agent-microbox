//! Turns the kernel's audit records into the records of the protocol: what started, as whose
//! child, and how it ended.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::audit::{Assembler, Event, serial};

/// The most argument bytes one start carries, each argument counted one longer than it is; the
/// rest is cut and marked.
const MAX_ARGV_BYTES: usize = 128 * 1024;
/// How every secret placeholder of microbox begins (`crates/microbox/src/secrets.rs`), and what
/// a record holds instead. The runtime blocks a request that carries a placeholder to the host
/// service (ADR-0012), so a command line with one would stop the recording.
const PLACEHOLDER: (&str, &str) = ("microbox-placeholder-", "microbox_placeholder_");
/// How far up an unreported process is looked up before its parent counts as unknown.
const MAX_LOOKUPS: usize = 64;

/// One record sent to the host service. `docs/process-recorder.md` specifies the JSON form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Record {
    Start(Start),
    Exit(Exit),
    Lost(Lost),
    End(End),
}

/// A program was started (a successful `execve`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Start {
    pub seq: u64,
    pub time_ms: u64,
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    /// The start this one was caused by; 0 is the recorder itself. `None`: not known.
    pub parent: Option<u64>,
    /// The program took over its parent's process (`exec`), which ends no more on its own.
    pub replaced: bool,
    pub exe: String,
    pub argv: Vec<String>,
    pub argv_truncated: bool,
}

/// The process of a start ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Exit {
    pub seq: u64,
    pub time_ms: u64,
    pub start: u64,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Code(u8),
    Signal(u32),
    /// The process is gone without a reported exit call, for example after `kill -9`.
    Unknown,
}

/// Events that never arrived or could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Lost {
    pub seq: u64,
    pub time_ms: u64,
    pub count: u64,
}

/// The last record of a complete recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct End {
    pub seq: u64,
    pub time_ms: u64,
    pub starts: u64,
    pub lost: u64,
    /// Processes of the agent that could not be ended and may start programs unrecorded.
    pub left_running: u64,
}

impl Record {
    pub fn seq(&self) -> u64 {
        match self {
            Self::Start(r) => r.seq,
            Self::Exit(r) => r.seq,
            Self::Lost(r) => r.seq,
            Self::End(r) => r.seq,
        }
    }
}

/// What is known about a live process.
#[derive(Debug, Clone, Copy)]
struct Process {
    /// The start whose program runs in it, or the one it was forked from.
    program: Option<u64>,
    /// It started a program itself; a mere fork (a subshell) did not.
    own: bool,
    since_ms: u64,
    /// It was gone at the last sweep.
    missing: bool,
}

/// Which of the kernel's events arrived. The kernel numbers every event it reports, without a
/// gap, but counts only some of those it drops afterwards: a missing number is a lost event.
#[derive(Debug, Default)]
struct Serials {
    seen: HashSet<u64>,
    /// The last two barriers' numbers. Events up to the older one have arrived by now.
    barriers: Option<(u64, u64)>,
}

impl Serials {
    /// Takes the next barrier and returns how many events before the last one are missing.
    fn barrier(&mut self, number: u64) -> u64 {
        self.seen.insert(number);
        let Some((checked, last)) = self.barriers else {
            self.barriers = Some((number, number));
            return 0;
        };
        let missing = (checked + 1..=last).filter(|n| !self.seen.contains(n));
        let missing = missing.count() as u64;
        self.seen.retain(|&n| n > last);
        self.barriers = Some((last, number));
        missing
    }
}

/// The recording of one run.
#[derive(Debug)]
pub struct Recording {
    assembler: Assembler,
    serials: Serials,
    processes: HashMap<u32, Process>,
    seq: u64,
    starts: u64,
    lost: u64,
}

impl Recording {
    /// A recording whose tree starts at the process `recorder`.
    pub fn new(recorder: u32) -> Self {
        let root = Process {
            program: Some(0),
            own: false,
            since_ms: 0,
            missing: false,
        };
        Self {
            assembler: Assembler::default(),
            serials: Serials::default(),
            processes: HashMap::from([(recorder, root)]),
            seq: 0,
            starts: 0,
            lost: 0,
        }
    }

    /// Takes one audit record of type `kind`. `parent_of` gives the current parent of a live
    /// process, for a fork that was not reported (yet).
    pub fn feed(
        &mut self,
        kind: u16,
        text: &[u8],
        parent_of: &dyn Fn(u32) -> Option<u32>,
    ) -> Vec<Record> {
        self.serials.seen.extend(serial(text));
        match self.assembler.add(kind, text) {
            Ok(None) => Vec::new(),
            Ok(Some((time_ms, event))) => self.apply(time_ms, event, parent_of),
            Err(time_ms) => vec![self.lost(time_ms, 1)],
        }
    }

    /// Looks for processes that ended without an exit call. One counts as gone when two sweeps
    /// in a row miss it: by then its exit record, if there is one, was read.
    pub fn sweep(&mut self, now_ms: u64, alive: &dyn Fn(u32) -> bool) -> Vec<Record> {
        let mut gone = Vec::new();
        for (&pid, process) in &mut self.processes {
            if process.program == Some(0) && !process.own || alive(pid) {
                process.missing = false;
            } else if process.missing {
                gone.push(pid);
            } else {
                process.missing = true;
            }
        }
        gone.sort_unstable();
        gone.into_iter()
            .filter_map(|pid| self.ended(now_ms, pid, Outcome::Unknown))
            .collect()
    }

    /// Reports at least `count` lost events.
    pub fn lost(&mut self, time_ms: u64, count: u64) -> Record {
        self.lost += count;
        Record::Lost(Lost {
            seq: self.next(),
            time_ms,
            count,
        })
    }

    /// Takes a barrier, a record the recorder queued itself, and reports the events that went
    /// missing before the previous one. `counted` is what the kernel says it lost since then.
    pub fn barrier(&mut self, now_ms: u64, text: &[u8], counted: u64) -> Vec<Record> {
        let missing = serial(text).map_or(1, |number| self.serials.barrier(number));
        // The kernel counts drops of numbered events and of others: the larger number is the
        // least that is missing.
        let count = missing.max(counted);
        (count > 0)
            .then(|| self.lost(now_ms, count))
            .into_iter()
            .collect()
    }

    /// Reports the events whose records did not all arrive. Only once everything was read.
    pub fn unfinished(&mut self, now_ms: u64) -> Option<Record> {
        let open = self.assembler.discard_open();
        (open > 0).then(|| self.lost(now_ms, open))
    }

    /// Closes the recording.
    pub fn end(&mut self, time_ms: u64, left_running: u64) -> Record {
        Record::End(End {
            seq: self.next(),
            time_ms,
            starts: self.starts,
            lost: self.lost,
            left_running,
        })
    }

    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn apply(
        &mut self,
        time_ms: u64,
        event: Event,
        parent_of: &dyn Fn(u32) -> Option<u32>,
    ) -> Vec<Record> {
        match event {
            Event::Exec {
                pid,
                ppid,
                uid,
                exe,
                argv,
            } => {
                let known = self.processes.get(&pid).copied();
                let parent = known
                    .and_then(|p| p.program)
                    .or_else(|| self.program_of(ppid, parent_of));
                let seq = self.next();
                self.starts += 1;
                self.processes.insert(
                    pid,
                    Process {
                        program: Some(seq),
                        own: true,
                        since_ms: time_ms,
                        missing: false,
                    },
                );
                let (argv, argv_truncated) = capped(argv);
                vec![Record::Start(Start {
                    seq,
                    time_ms,
                    pid,
                    ppid,
                    uid,
                    parent,
                    replaced: known.is_some_and(|p| p.own),
                    exe: printable(&exe),
                    argv,
                    argv_truncated,
                })]
            }
            Event::Fork { parent, child } => {
                // The parent's call returns after the child ran: the child may be known already.
                if self
                    .processes
                    .get(&child)
                    .is_some_and(|p| p.since_ms >= time_ms)
                {
                    return Vec::new();
                }
                // Otherwise an entry under this pid is an older process that vanished.
                let old = self.ended(time_ms, child, Outcome::Unknown);
                let program = self.program_of(parent, parent_of);
                self.processes.insert(
                    child,
                    Process {
                        program,
                        own: false,
                        since_ms: time_ms,
                        missing: false,
                    },
                );
                old.into_iter().collect()
            }
            Event::Exit { pid, code } => self
                .ended(time_ms, pid, Outcome::Code(code))
                .into_iter()
                .collect(),
            Event::Crash { pid, signal } => self
                .ended(time_ms, pid, Outcome::Signal(signal))
                .into_iter()
                .collect(),
        }
    }

    /// Forgets the process `pid`; an exit record if it ran a program of its own.
    fn ended(&mut self, time_ms: u64, pid: u32, outcome: Outcome) -> Option<Record> {
        let process = self.processes.remove(&pid)?;
        let start = process.program.filter(|_| process.own)?;
        Some(Record::Exit(Exit {
            seq: self.next(),
            time_ms,
            start,
            outcome,
        }))
    }

    /// The program running in `pid`, or in its nearest ancestor that is known.
    fn program_of(&self, pid: u32, parent_of: &dyn Fn(u32) -> Option<u32>) -> Option<u64> {
        let mut pid = pid;
        for _ in 0..MAX_LOOKUPS {
            if let Some(process) = self.processes.get(&pid) {
                return process.program;
            }
            pid = parent_of(pid).filter(|&p| p > 1)?;
        }
        None
    }
}

/// Text for a record: invalid UTF-8 replaced, no secret placeholder.
fn printable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace(PLACEHOLDER.0, PLACEHOLDER.1)
}

/// The arguments as text (invalid UTF-8 replaced), cut to [`MAX_ARGV_BYTES`].
fn capped(argv: Vec<Vec<u8>>) -> (Vec<String>, bool) {
    let mut left = MAX_ARGV_BYTES;
    let mut out = Vec::new();
    for arg in argv {
        let mut text = printable(&arg);
        if text.len() >= left {
            left = left.saturating_sub(1);
            while !text.is_char_boundary(left) {
                left -= 1;
            }
            text.truncate(left);
            out.push(text);
            return (out, true);
        }
        left -= text.len() + 1;
        out.push(text);
    }
    (out, false)
}
