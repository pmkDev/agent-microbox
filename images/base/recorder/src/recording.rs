//! Turns the kernel's audit records into the records of the protocol: what started, as whose
//! child, and how it ended.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::Serialize;

use crate::audit::{Assembler, Event, stamp};

/// How many barriers later an event still counts as merely late: about a second for one whose
/// record is missing, two for the fork that another one waits for. A process that does not get
/// to run can hold up either.
const LATE_RECORD: usize = 10;
const LATE_FORK: usize = 20;
/// The most argument bytes one start carries, each argument counted one longer than it is; the
/// rest is cut and marked.
const MAX_ARGV_BYTES: usize = 128 * 1024;
/// How every secret placeholder of microbox begins (`crates/microbox/src/secrets.rs`), and what
/// a record holds instead. The runtime blocks a request that carries a placeholder to the host
/// service (ADR-0012), so a command line with one would stop the recording.
const PLACEHOLDER: (&str, &str) = ("microbox-placeholder-", "microbox_placeholder_");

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
    /// The process is gone and how is not known: without a reported exit call, for example after
    /// `kill -9`, or with one that does not settle it.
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
    /// The kernel's report of its fork was seen, so the next one with this pid is another
    /// process.
    forked: bool,
    /// How many barriers there were before it became known.
    round: usize,
    /// When and how it said that it ends. Not final before the process is gone: every thread
    /// that calls `exit_group` or crashes is reported, but the kernel keeps one code or signal,
    /// and it can keep none if another thread is starting a program just then.
    ending: Option<(u64, Outcome)>,
}

impl Process {
    /// One that runs `program`, or its maker's; nothing said about its end.
    fn new(program: Option<u64>, own: bool, round: usize) -> Self {
        Self {
            program,
            own,
            forked: true,
            round,
            ending: None,
        }
    }

    fn end(&mut self, time_ms: u64, outcome: Outcome) {
        let (first_ms, before) = self.ending.unwrap_or((time_ms, outcome));
        // Two threads said different things. The kernel keeps one and does not say which, not
        // even for a crash: it reports that before it looks whether an exit call came first.
        let outcome = if before == outcome {
            outcome
        } else {
            Outcome::Unknown
        };
        self.ending = Some((first_ms, outcome));
    }
}

/// Which of the kernel's events arrived. The kernel numbers every event it reports, without a
/// gap, but counts only some of those it drops afterwards: a missing number is a lost event.
#[derive(Debug, Default)]
struct Serials {
    seen: HashSet<u64>,
    /// Up to here every number was looked for. `None` before the first barrier.
    checked: Option<u64>,
    /// The numbers of the last barriers, the oldest first.
    barriers: VecDeque<u64>,
}

impl Serials {
    /// Takes the next barrier and returns how many events are missing that are not just late.
    fn barrier(&mut self, number: u64) -> u64 {
        self.seen.insert(number);
        self.barriers.push_back(number);
        if self.checked.is_none() {
            self.checked = Some(number);
        }
        if self.barriers.len() <= LATE_RECORD {
            return 0;
        }
        self.barriers.pop_front().map_or(0, |n| self.missing(n))
    }

    /// How many events up to the last barrier are missing, once nothing can be late any more.
    fn close(&mut self) -> u64 {
        self.barriers.back().copied().map_or(0, |n| self.missing(n))
    }

    fn missing(&mut self, until: u64) -> u64 {
        let checked = self.checked.unwrap_or(until);
        let missing = (checked + 1..=until).filter(|n| !self.seen.contains(n));
        let missing = missing.count() as u64;
        self.seen.retain(|&n| n > until);
        self.checked = Some(checked.max(until));
        missing
    }
}

/// Whether a pid can have been given out a second time. The kernel gives them out in a circle,
/// and every attempt to use one is reported. The limit is half a circle: one half for a fork
/// whose report comes late, one for the two barriers until a dead process is noticed.
#[derive(Debug)]
struct Pids {
    /// How many others are given out at least before one that has become free comes again.
    until_reuse: u64,
    /// How many were used since the last barrier.
    used: u64,
    /// The times of earlier barriers, the oldest first, and how many were used after each until
    /// the next.
    before: VecDeque<(u64, u64)>,
    /// A pid that was given out before this time can have been given out again.
    reused_since_ms: u64,
}

impl Pids {
    /// Takes the time of the next barrier. Returns whether a pid can have been used twice before
    /// its first process was noticed to be gone.
    fn barrier(&mut self, time_ms: u64) -> bool {
        let limit = self.until_reuse / 2;
        let used = std::mem::take(&mut self.used);
        if let Some(last) = self.before.back_mut() {
            last.1 = used;
        }
        let recent: u64 = self.before.iter().rev().take(2).map(|b| b.1).sum();
        self.before.push_back((time_ms, 0));
        let mut since: u64 = self.before.iter().map(|b| b.1).sum();
        while let Some(&(time_ms, used)) = self.before.front()
            && since >= limit
        {
            self.reused_since_ms = time_ms;
            since -= used;
            self.before.pop_front();
        }
        recent >= limit
    }
}

/// Events in the order they arrived, held back until the process they are about is known.
///
/// The kernel reports every fork, but when the call returns to the parent: the child may have
/// been reported by then. What the kernel says about a child's parent (`ppid`) is no substitute,
/// because the parent decides that (`CLONE_PARENT`). So the child waits, and with it everything
/// behind it, normally for less than a millisecond.
#[derive(Debug, Default)]
struct Waiting {
    events: VecDeque<Held>,
    /// The number of barriers so far.
    round: usize,
    /// The process whose fork the first event waits for.
    missing: Option<u32>,
}

#[derive(Debug)]
struct Held {
    time_ms: u64,
    what: What,
    round: usize,
}

#[derive(Debug)]
enum What {
    Event(Event),
    /// The processes that were alive shortly before a barrier was queued.
    Alive(HashSet<u32>),
}

impl Waiting {
    fn push(&mut self, time_ms: u64, what: What) {
        if matches!(what, What::Event(Event::Fork { child, .. }) if self.missing == Some(child)) {
            self.missing = None;
        }
        let round = self.round;
        self.events.push_back(Held {
            time_ms,
            what,
            round,
        });
    }

    /// The next one that can be recorded: the first, or the fork it waits for.
    fn next(&mut self, known: impl Fn(u32) -> bool) -> Option<Held> {
        if self.missing.is_some() {
            return None;
        }
        let mut at = 0;
        // A fork can itself wait for the fork of its parent.
        for _ in 0..=self.events.len() {
            let process = match &self.events.get(at)?.what {
                // Root's commands come from a process older than the recording, whose forks are
                // not reported. The agent cannot be root, so nothing of it is let through here.
                What::Event(Event::Exec { uid: 0, .. } | Event::Fork { uid: 0, .. }) => {
                    return self.take(at);
                }
                What::Event(event @ (Event::Exec { .. } | Event::Fork { .. })) => event.process(),
                // The exit of an unknown process ends no program: its start would come first.
                _ => return self.take(at),
            };
            if known(process) {
                return self.take(at);
            }
            let fork = self.events.iter().position(
                |h| matches!(h.what, What::Event(Event::Fork { child, .. }) if child == process),
            );
            match fork {
                Some(found) => at = found,
                None => {
                    self.missing = Some(process);
                    return None;
                }
            }
        }
        None
    }

    /// The first one if it has waited too long: what it waits for was lost, or its parent does
    /// not get to run.
    fn next_overdue(&mut self) -> Option<Held> {
        let first = self.events.front()?;
        (first.round + LATE_FORK <= self.round).then(|| self.take(0))?
    }

    fn take(&mut self, at: usize) -> Option<Held> {
        self.missing = None;
        self.events.remove(at)
    }
}

/// The recording of one run.
#[derive(Debug)]
pub struct Recording {
    assembler: Assembler,
    serials: Serials,
    waiting: Waiting,
    processes: HashMap<u32, Process>,
    pids: Pids,
    seq: u64,
    starts: u64,
    lost: u64,
}

impl Recording {
    /// An empty recording. After a process has ended, the kernel gives out at least
    /// `pids_until_reuse` other pids before it uses the same one again.
    pub fn new(pids_until_reuse: u64) -> Self {
        Self {
            assembler: Assembler::default(),
            serials: Serials::default(),
            waiting: Waiting::default(),
            processes: HashMap::new(),
            pids: Pids {
                until_reuse: pids_until_reuse,
                used: 0,
                before: VecDeque::new(),
                reused_since_ms: 0,
            },
            seq: 0,
            starts: 0,
            lost: 0,
        }
    }

    /// Tells that the recorder started the process `pid` itself: a root of the tree.
    pub fn begin(&mut self, pid: u32) {
        let process = Process::new(Some(0), false, self.waiting.round);
        self.processes.insert(pid, process);
    }

    /// Takes one audit record of type `kind`.
    pub fn feed(&mut self, kind: u16, text: &[u8]) -> Vec<Record> {
        self.serials
            .seen
            .extend(stamp(text).map(|(_, serial)| serial));
        match self.assembler.add(kind, text) {
            Ok(None) => Vec::new(),
            Ok(Some((time_ms, event))) => {
                match event {
                    Event::Fork { .. } | Event::FailedFork { .. } => self.pids.used += 1,
                    _ => {}
                }
                // Its child's pid can be another process's by now.
                let stale = time_ms < self.pids.reused_since_ms;
                if stale && matches!(event, Event::Fork { .. }) {
                    return Vec::new();
                }
                self.waiting.push(time_ms, What::Event(event));
                self.settle()
            }
            Err(time_ms) => vec![self.lost(time_ms, 1)],
        }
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

    /// Takes a barrier, a record the recorder queued itself, and reports what went missing.
    /// `alive` are the processes that ran at one moment between the last barrier and this one:
    /// any other one that began before the last barrier had ended by then, and everything it did
    /// was reported before this one. `counted` is what the
    /// kernel says it lost since it was last asked.
    pub fn barrier(
        &mut self,
        now_ms: u64,
        text: &[u8],
        alive: HashSet<u32>,
        counted: u64,
    ) -> Vec<Record> {
        let (missing, reused) = match stamp(text) {
            Some((time_ms, serial)) => (self.serials.barrier(serial), self.pids.barrier(time_ms)),
            None => (1, false),
        };
        // The kernel counts drops of numbered events and of others: the larger number is the
        // least that is missing.
        let mut lost = missing.max(counted);
        // A process may have ended unnoticed and another one have its pid.
        lost += u64::from(reused);
        self.waiting.round += 1;
        self.waiting.push(now_ms, What::Alive(alive));
        let mut records = self.settle();
        while let Some(held) = self.waiting.next_overdue() {
            records.extend(self.apply(held));
            records.extend(self.settle());
        }
        if lost > 0 {
            records.push(self.lost(now_ms, lost));
        }
        records
    }

    /// To be called after the last barrier, when nobody is left who could still report
    /// anything: records what waits and reports everything that did not arrive. `counted` as for
    /// [`Recording::barrier`].
    pub fn finish(&mut self, now_ms: u64, counted: u64) -> Vec<Record> {
        let mut records = self.settle();
        while let Some(held) = self.waiting.take(0) {
            records.extend(self.apply(held));
            records.extend(self.settle());
        }
        let missing = self.serials.close() + self.assembler.discard_open();
        let lost = missing.max(counted);
        if lost > 0 {
            records.push(self.lost(now_ms, lost));
        }
        records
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

    /// Records everything up to the first event that has to wait.
    fn settle(&mut self) -> Vec<Record> {
        let mut records = Vec::new();
        while let Some(held) = self.waiting.next(|pid| self.processes.contains_key(&pid)) {
            records.extend(self.apply(held));
        }
        records
    }

    fn apply(&mut self, held: Held) -> Vec<Record> {
        let time_ms = held.time_ms;
        match held.what {
            What::Event(event) => {
                let record = self.apply_event(time_ms, held.round, event);
                record.into_iter().collect()
            }
            What::Alive(alive) => {
                let judged = self
                    .processes
                    .iter()
                    .filter(|(_, p)| p.round + 2 <= held.round);
                let mut gone: Vec<u32> = judged
                    .map(|(&pid, _)| pid)
                    .filter(|pid| !alive.contains(pid))
                    .collect();
                gone.sort_unstable();
                gone.into_iter()
                    .filter_map(|pid| self.gone(time_ms, pid))
                    .collect()
            }
        }
    }

    /// Records one event. If its process is not known, its parent stays unknown.
    fn apply_event(&mut self, time_ms: u64, round: usize, event: Event) -> Option<Record> {
        match event {
            Event::Exec {
                pid,
                ppid,
                uid,
                exe,
                argv,
            } => {
                let before = self.processes.get(&pid).copied();
                let seq = self.next();
                self.starts += 1;
                // Whatever was said about its end was not about this program. If the process was
                // ending all the same, the program is gone before it runs: an unknown outcome.
                let process = Process {
                    forked: before.is_some_and(|p| p.forked),
                    ..Process::new(Some(seq), true, before.map_or(round, |p| p.round))
                };
                self.processes.insert(pid, process);
                let (argv, argv_truncated) = capped(argv);
                Some(Record::Start(Start {
                    seq,
                    time_ms,
                    pid,
                    ppid,
                    uid,
                    parent: before.and_then(|p| p.program),
                    replaced: before.is_some_and(|p| p.own),
                    exe: printable(&exe),
                    argv,
                    argv_truncated,
                }))
            }
            Event::Fork { parent, child, .. } => {
                if let Some(process) = self.processes.get_mut(&child).filter(|p| !p.forked) {
                    // Late: the child was recorded without it.
                    process.forked = true;
                    return None;
                }
                // Otherwise an entry under this pid is an older process that vanished.
                let old = self.gone(time_ms, child);
                let program = self.processes.get(&parent).and_then(|p| p.program);
                self.processes
                    .insert(child, Process::new(program, false, round));
                old
            }
            Event::FailedFork { .. } => None,
            Event::Exit { pid, code } => {
                let process = self.processes.get_mut(&pid)?;
                process.end(time_ms, Outcome::Code(code));
                None
            }
            Event::Crash { pid, signal } => {
                let process = self.processes.get_mut(&pid)?;
                process.end(time_ms, Outcome::Signal(signal));
                None
            }
        }
    }

    /// Forgets the process `pid`, which is gone by now; an exit record if it ran a program of
    /// its own.
    fn gone(&mut self, now_ms: u64, pid: u32) -> Option<Record> {
        let process = self.processes.remove(&pid)?;
        let start = process.program.filter(|_| process.own)?;
        let (time_ms, outcome) = process.ending.unwrap_or((now_ms, Outcome::Unknown));
        Some(Record::Exit(Exit {
            seq: self.next(),
            time_ms,
            start,
            outcome,
        }))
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
